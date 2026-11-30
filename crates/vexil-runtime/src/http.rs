//! The Flagsmith-compatible HTTP API (04-runtime-api.md). Handlers touch only the in-memory
//! snapshot: no database, no locks, no awaits after the body is read.

// Error responses are the cold path; boxing them would only add an allocation.
#![allow(clippy::result_large_err)]

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::num::NonZeroU32;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::body::{Body, Bytes};
use axum::extract::{ConnectInfo, Query, Request, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use governor::clock::{Clock, DefaultClock};
use governor::{DefaultKeyedRateLimiter, Quota, RateLimiter};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use vexil_core::EnvironmentDocument;
use vexil_core::eval::{self, Reason};
use vexil_core::traits::{Trait, TraitValue};
use vexil_core::wire::{self, TraitJson};

use crate::config::{RateSpec, RuntimeConfig, canonical};
use crate::state::{Endpoint, EnvCounters, KeyKind, SnapshotHandle};

const X_ENVIRONMENT_KEY: &str = "x-environment-key";
const UPDATED_AT: &str = "x-flagsmith-document-updated-at";
const SDK_HEADERS: [&str; 6] = [
    "x-environment-key",
    "content-type",
    "flagsmith-sdk-user-agent",
    "flagsmith-application-name",
    "flagsmith-application-version",
    "if-none-match",
];

struct AppState {
    handle: SnapshotHandle,
    cfg: RuntimeConfig,
    cors: Cors,
    ip_limiter: Option<DefaultKeyedRateLimiter<IpAddr>>,
    key_limiter: Option<DefaultKeyedRateLimiter<i64>>,
    unknown_limiter: Option<DefaultKeyedRateLimiter<IpAddr>>,
    started: Instant,
    last_prune_s: AtomicU64,
    log_seq: AtomicU64,
    log_every: u64,
    env_doc_cache: Mutex<HashMap<i64, (i64, Bytes)>>,
}

type St = State<Arc<AppState>>;

/// Builds the runtime router: `/api/v1/*` (configurable prefix), `/health`, `/ready`.
///
/// Serve it with `into_make_service_with_connect_info::<SocketAddr>()` so rate limiting sees
/// the peer address.
pub fn router(handle: SnapshotHandle, cfg: RuntimeConfig) -> Router {
    let st = Arc::new(AppState {
        cors: Cors::new(&cfg),
        ip_limiter: limiter(cfg.rate_limit_ip),
        key_limiter: limiter(cfg.rate_limit_key),
        unknown_limiter: limiter(cfg.rate_limit_unknown_key),
        started: Instant::now(),
        last_prune_s: AtomicU64::new(0),
        log_seq: AtomicU64::new(0),
        log_every: if cfg.access_log_sample <= 0.0 {
            0
        } else {
            (1.0 / cfg.access_log_sample.min(1.0)).round().max(1.0) as u64
        },
        env_doc_cache: Mutex::new(HashMap::new()),
        handle,
        cfg,
    });
    let base = st.cfg.base_path.trim_end_matches('/').to_owned();
    let both = |p: &str| [format!("{base}/{p}/"), format!("{base}/{p}")];

    let mut api = Router::new();
    for p in both("flags") {
        api = api.route(&p, get(get_flags));
    }
    for p in both("identities") {
        api = api.route(&p, get(get_identities).post(post_identities));
    }
    for p in both("analytics/flags") {
        api = api.route(&p, post(post_analytics));
    }
    for p in both("environment-document") {
        api = api.route(&p, get(get_environment_document));
    }
    let api = api
        .layer(middleware::from_fn_with_state(st.clone(), cors_mw))
        .layer(middleware::from_fn_with_state(st.clone(), ip_limit_mw));

    Router::new()
        .merge(api)
        .route("/health", get(health))
        .route("/ready", get(ready))
        .fallback(not_found)
        .layer(middleware::from_fn_with_state(st.clone(), observe_mw))
        .with_state(st)
}

fn limiter<K: std::hash::Hash + Eq + Clone>(spec: RateSpec) -> Option<DefaultKeyedRateLimiter<K>> {
    let rate = NonZeroU32::new(spec.per_second)?;
    let burst = NonZeroU32::new(spec.burst.max(spec.per_second)).unwrap_or(rate);
    Some(RateLimiter::keyed(
        Quota::per_second(rate).allow_burst(burst),
    ))
}

// ---- responses ---------------------------------------------------------------------------------

fn json_response(status: StatusCode, body: Value) -> Response {
    (status, Json(body)).into_response()
}

fn detail(status: StatusCode, msg: impl Into<String>) -> Response {
    json_response(status, json!({ "detail": msg.into() }))
}

fn forbidden() -> Response {
    metrics::counter!("vexil_runtime_rejected_total", "reason" => "unknown_key").increment(1);
    detail(StatusCode::FORBIDDEN, "Invalid or missing Environment Key")
}

fn warming_up() -> Response {
    let mut r = detail(StatusCode::SERVICE_UNAVAILABLE, "Service warming up");
    r.headers_mut()
        .insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
    r
}

fn throttled(wait: Duration, reason: &'static str) -> Response {
    metrics::counter!("vexil_runtime_rejected_total", "reason" => reason).increment(1);
    let secs = wait.as_secs() + u64::from(wait.subsec_nanos() > 0);
    let secs = secs.max(1);
    let mut r = detail(
        StatusCode::TOO_MANY_REQUESTS,
        format!("Request was throttled. Expected available in {secs} seconds."),
    );
    r.headers_mut()
        .insert(header::RETRY_AFTER, HeaderValue::from(secs));
    r
}

fn rejected(reason: &'static str, status: StatusCode, body: Value) -> Response {
    metrics::counter!("vexil_runtime_rejected_total", "reason" => reason).increment(1);
    json_response(status, body)
}

async fn not_found() -> Response {
    detail(StatusCode::NOT_FOUND, "Not found.")
}

// ---- client IP ---------------------------------------------------------------------------------

fn client_ip(cfg: &RuntimeConfig, req_peer: Option<SocketAddr>, headers: &HeaderMap) -> IpAddr {
    let peer = req_peer.map_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED), |a| canonical(a.ip()));
    if cfg.trusted_proxies.is_empty() || !cfg.trusted_proxies.iter().any(|c| c.contains(peer)) {
        return peer;
    }
    if let Some(ip) = headers
        .get("cf-connecting-ip")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<IpAddr>().ok())
    {
        return canonical(ip);
    }
    // Right-most X-Forwarded-For entry that is not a trusted proxy.
    if let Some(xff) = headers.get("x-forwarded-for").and_then(|v| v.to_str().ok()) {
        for part in xff.rsplit(',') {
            if let Ok(ip) = part.trim().parse::<IpAddr>() {
                let ip = canonical(ip);
                if !cfg.trusted_proxies.iter().any(|c| c.contains(ip)) {
                    return ip;
                }
            }
        }
    }
    peer
}

fn peer_of(req: &Request) -> Option<SocketAddr> {
    req.extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|c| c.0)
}

// ---- middleware ----------------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct ClientIp(IpAddr);

fn route_label(path: &str, base: &str) -> &'static str {
    let rest = path.strip_prefix(base).unwrap_or(path).trim_matches('/');
    match rest {
        "flags" => "/api/v1/flags/",
        "identities" => "/api/v1/identities/",
        "analytics/flags" => "/api/v1/analytics/flags/",
        "environment-document" => "/api/v1/environment-document/",
        _ => match path {
            "/health" => "/health",
            "/ready" => "/ready",
            _ => "other",
        },
    }
}

fn method_label(m: &Method) -> &'static str {
    match *m {
        Method::GET => "GET",
        Method::POST => "POST",
        Method::OPTIONS => "OPTIONS",
        Method::HEAD => "HEAD",
        Method::PUT => "PUT",
        Method::DELETE => "DELETE",
        Method::PATCH => "PATCH",
        _ => "other",
    }
}

fn status_class(s: StatusCode) -> &'static str {
    match s.as_u16() {
        100..=199 => "1xx",
        200..=299 => "2xx",
        300..=399 => "3xx",
        400..=499 => "4xx",
        _ => "5xx",
    }
}

/// Outermost: client IP, metrics, sampled access log, DRF-style 405 bodies.
async fn observe_mw(State(st): St, mut req: Request, next: Next) -> Response {
    let ip = client_ip(&st.cfg, peer_of(&req), req.headers());
    req.extensions_mut().insert(ClientIp(ip));
    let method = req.method().clone();
    let route = route_label(req.uri().path(), st.cfg.base_path.trim_end_matches('/'));
    let started = Instant::now();
    metrics::gauge!("vexil_http_in_flight_requests", "listener" => "runtime").increment(1.0);

    let mut res = next.run(req).await;

    metrics::gauge!("vexil_http_in_flight_requests", "listener" => "runtime").decrement(1.0);
    if res.status() == StatusCode::METHOD_NOT_ALLOWED {
        let allow = res.headers().get(header::ALLOW).cloned();
        res = detail(
            StatusCode::METHOD_NOT_ALLOWED,
            format!("Method \"{method}\" not allowed."),
        );
        if let Some(a) = allow {
            res.headers_mut().insert(header::ALLOW, a);
        }
    }
    let elapsed = started.elapsed();
    let status = res.status();
    let m = method_label(&method);
    metrics::counter!("vexil_http_requests_total", "listener" => "runtime", "route" => route, "method" => m, "status_class" => status_class(status)).increment(1);
    metrics::histogram!("vexil_http_request_duration_seconds", "listener" => "runtime", "route" => route).record(elapsed.as_secs_f64());

    let latency_ms = elapsed.as_secs_f64() * 1000.0;
    if status.is_server_error() {
        tracing::warn!(
            listener = "runtime",
            route,
            method = m,
            status = status.as_u16(),
            latency_ms,
            "request failed"
        );
    } else if st.log_every > 0 && st.log_seq.fetch_add(1, Ordering::Relaxed) % st.log_every == 0 {
        tracing::info!(
            listener = "runtime",
            route,
            method = m,
            status = status.as_u16(),
            latency_ms,
            "request"
        );
    }
    res
}

/// Per-IP limit on every API route, including preflight (not `/health`, `/ready`).
async fn ip_limit_mw(State(st): St, req: Request, next: Next) -> Response {
    st.maybe_prune();
    if let Some(l) = &st.ip_limiter {
        let ip = req
            .extensions()
            .get::<ClientIp>()
            .map_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED), |c| c.0);
        if !st.cfg.rl_ip_exempt.iter().any(|c| c.contains(ip))
            && let Err(nu) = l.check_key(&ip)
        {
            return throttled(
                nu.wait_time_from(DefaultClock::default().now()),
                "rate_limited_ip",
            );
        }
    }
    next.run(req).await
}

/// CORS (04 §6): preflight answered from the installation-wide policy; actual responses get
/// `Access-Control-Allow-Origin` when the origin is allowed.
async fn cors_mw(State(st): St, req: Request, next: Next) -> Response {
    let origin = req.headers().get(header::ORIGIN).cloned();
    if req.method() == Method::OPTIONS
        && req
            .headers()
            .contains_key(header::ACCESS_CONTROL_REQUEST_METHOD)
    {
        return st.cors.preflight(origin.as_ref(), req.headers());
    }
    let mut res = next.run(req).await;
    if let Some(o) = origin {
        st.cors.decorate(&o, res.headers_mut());
    }
    res
}

struct Cors {
    any: bool,
    origins: Vec<String>,
    allow_headers: HeaderValue,
    allowed_lower: Vec<String>,
}

impl Cors {
    fn new(cfg: &RuntimeConfig) -> Cors {
        let any = cfg.cors_origins.is_empty() || cfg.cors_origins.iter().any(|o| o.trim() == "*");
        let mut allowed: Vec<String> = SDK_HEADERS.iter().map(|s| s.to_string()).collect();
        for h in &cfg.cors_extra_headers {
            let h = h.trim().to_ascii_lowercase();
            if !h.is_empty() && !allowed.contains(&h) {
                allowed.push(h);
            }
        }
        let display = [
            "X-Environment-Key",
            "Content-Type",
            "Flagsmith-SDK-User-Agent",
            "Flagsmith-Application-Name",
            "Flagsmith-Application-Version",
            "If-None-Match",
        ]
        .iter()
        .map(|s| s.to_string())
        .chain(allowed[SDK_HEADERS.len()..].iter().cloned())
        .collect::<Vec<_>>()
        .join(", ");
        Cors {
            any,
            origins: cfg
                .cors_origins
                .iter()
                .map(|o| o.trim().trim_end_matches('/').to_owned())
                .filter(|o| !o.is_empty() && o != "*")
                .collect(),
            allow_headers: HeaderValue::from_str(&display)
                .unwrap_or(HeaderValue::from_static("X-Environment-Key, Content-Type")),
            allowed_lower: allowed,
        }
    }

    fn allow_origin(&self, origin: &HeaderValue) -> Option<HeaderValue> {
        if self.any {
            return Some(HeaderValue::from_static("*"));
        }
        let o = origin.to_str().ok()?;
        self.origins
            .iter()
            .any(|a| a.eq_ignore_ascii_case(o))
            .then(|| origin.clone())
    }

    fn decorate(&self, origin: &HeaderValue, h: &mut HeaderMap) {
        if let Some(v) = self.allow_origin(origin) {
            h.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, v);
            h.insert(
                header::ACCESS_CONTROL_EXPOSE_HEADERS,
                HeaderValue::from_static("ETag, X-Flagsmith-Document-Updated-At"),
            );
        }
        if !self.any {
            h.append(header::VARY, HeaderValue::from_static("Origin"));
        }
    }

    fn preflight(&self, origin: Option<&HeaderValue>, req: &HeaderMap) -> Response {
        let mut res = StatusCode::NO_CONTENT.into_response();
        let h = res.headers_mut();
        if !self.any {
            h.insert(header::VARY, HeaderValue::from_static("Origin"));
        }
        let Some(allow) = origin.and_then(|o| self.allow_origin(o)) else {
            return res;
        };
        // Only allow the requested headers if all of them are known.
        let requested_ok = req
            .get(header::ACCESS_CONTROL_REQUEST_HEADERS)
            .and_then(|v| v.to_str().ok())
            .is_none_or(|v| {
                v.split(',')
                    .map(|s| s.trim().to_ascii_lowercase())
                    .filter(|s| !s.is_empty())
                    .all(|s| self.allowed_lower.contains(&s))
            });
        h.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, allow);
        h.insert(
            header::ACCESS_CONTROL_ALLOW_METHODS,
            HeaderValue::from_static("GET, POST, OPTIONS"),
        );
        if requested_ok {
            h.insert(
                header::ACCESS_CONTROL_ALLOW_HEADERS,
                self.allow_headers.clone(),
            );
        }
        h.insert(
            header::ACCESS_CONTROL_MAX_AGE,
            HeaderValue::from_static("7200"),
        );
        res
    }
}

// ---- authentication --------------------------------------------------------------------------------

struct Authed {
    doc: Arc<EnvironmentDocument>,
    counters: Option<Arc<EnvCounters>>,
    key: KeyKind,
}

impl AppState {
    fn maybe_prune(&self) {
        let now = self.started.elapsed().as_secs();
        let last = self.last_prune_s.load(Ordering::Relaxed);
        if now >= last + 60
            && self
                .last_prune_s
                .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
        {
            for l in [&self.ip_limiter, &self.unknown_limiter]
                .into_iter()
                .flatten()
            {
                l.retain_recent();
                l.shrink_to_fit();
            }
            if let Some(l) = &self.key_limiter {
                l.retain_recent();
            }
        }
    }

    /// Resolves `X-Environment-Key` and applies the per-key limit.
    fn authorize(
        &self,
        headers: &HeaderMap,
        ip: IpAddr,
        server_only: bool,
    ) -> Result<Authed, Response> {
        if !self.handle.is_loaded() {
            return Err(warming_up());
        }
        let key = headers
            .get(X_ENVIRONMENT_KEY)
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|k| !k.is_empty() && k.len() <= 256);
        let found = key.and_then(|key| {
            let snap = self.handle.load();
            if !server_only
                && let Some(e) = snap.by_client_key.get(key)
                && e.expires_at.is_none_or(|t| t > chrono::Utc::now())
            {
                let kind = if e.expires_at.is_some() {
                    KeyKind::Previous
                } else {
                    KeyKind::Current
                };
                return Some((
                    e.doc.clone(),
                    snap.counters(e.doc.environment_id).cloned(),
                    kind,
                ));
            }
            let hash: [u8; 32] = Sha256::digest(key.as_bytes()).into();
            snap.server_key(&hash).map(|d| {
                (
                    d.clone(),
                    snap.counters(d.environment_id).cloned(),
                    KeyKind::Server,
                )
            })
        });
        let Some((doc, counters, kind)) = found else {
            if let Some(l) = &self.unknown_limiter
                && let Err(nu) = l.check_key(&ip)
            {
                return Err(throttled(
                    nu.wait_time_from(DefaultClock::default().now()),
                    "rate_limited_key",
                ));
            }
            return Err(forbidden());
        };
        if let Some(l) = &self.key_limiter
            && let Err(nu) = l.check_key(&doc.environment_id)
        {
            return Err(throttled(
                nu.wait_time_from(DefaultClock::default().now()),
                "rate_limited_key",
            ));
        }
        Ok(Authed {
            doc,
            counters,
            key: kind,
        })
    }

    fn ip(req_ext: Option<&ClientIp>) -> IpAddr {
        req_ext.map_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED), |c| c.0)
    }
}

fn updated_at(doc: &EnvironmentDocument) -> HeaderValue {
    HeaderValue::from_str(&doc.updated_at_header).unwrap_or(HeaderValue::from_static("0"))
}

fn json_bytes(status: StatusCode, body: Bytes) -> Response {
    let mut r = Response::new(Body::from(body));
    *r.status_mut() = status;
    r.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    r
}

// ---- /flags/ ------------------------------------------------------------------------------------------

fn etag_matches(inm: &HeaderValue, etag: &str) -> bool {
    let Ok(s) = inm.to_str() else { return false };
    s.split(',')
        .map(str::trim)
        .any(|t| t == "*" || t.strip_prefix("W/").unwrap_or(t) == etag)
}

async fn get_flags(
    State(st): St,
    ext: Option<axum::Extension<ClientIp>>,
    headers: HeaderMap,
) -> Response {
    let ip = AppState::ip(ext.as_deref());
    let a = match st.authorize(&headers, ip, false) {
        Ok(a) => a,
        Err(r) => return r,
    };
    let doc = &a.doc;
    if let Some(c) = &a.counters {
        c.requests.inc(Endpoint::Flags, false, a.key);
        for f in c.features.iter() {
            f.evaluations.fetch_add(1, Ordering::Relaxed);
        }
    }
    let etag = HeaderValue::from_str(&doc.flags_etag).ok();
    let not_modified = etag.as_ref().is_some_and(|_| {
        headers
            .get(header::IF_NONE_MATCH)
            .is_some_and(|v| etag_matches(v, &doc.flags_etag))
    });
    let mut res = if not_modified {
        let mut r = Response::new(Body::empty());
        *r.status_mut() = StatusCode::NOT_MODIFIED;
        r
    } else {
        json_bytes(StatusCode::OK, Bytes::from_owner(doc.flags_body.clone()))
    };
    let h = res.headers_mut();
    if let Some(e) = etag {
        h.insert(header::ETAG, e);
    }
    let cc = if st.cfg.flags_cache_max_age > 0 {
        HeaderValue::from_str(&format!("private, max-age={}", st.cfg.flags_cache_max_age))
            .unwrap_or(HeaderValue::from_static("private, no-cache"))
    } else {
        HeaderValue::from_static("private, no-cache")
    };
    h.insert(header::CACHE_CONTROL, cc);
    h.insert(header::VARY, HeaderValue::from_static("X-Environment-Key"));
    h.insert(HeaderName::from_static(UPDATED_AT), updated_at(doc));
    res
}

// ---- /identities/ -------------------------------------------------------------------------------------

#[derive(Deserialize)]
struct IdentityBody {
    #[serde(default)]
    identifier: Option<String>,
    #[serde(default)]
    traits: Option<Vec<TraitIn>>,
}

#[derive(Deserialize)]
struct TraitIn {
    #[serde(default)]
    trait_key: Option<String>,
    #[serde(default)]
    trait_value: Value,
    #[serde(default)]
    transient: Option<bool>,
}

#[derive(Deserialize)]
struct IdentityQuery {
    identifier: Option<String>,
}

const MSG_BLANK: &str = "This field may not be blank.";

fn too_long(n: usize) -> String {
    format!("Ensure this field has no more than {n} characters.")
}

fn identifier_error(st: &AppState, id: &str) -> Option<Response> {
    let max = st.cfg.limits.max_identifier_chars;
    let msg = if id.is_empty() {
        MSG_BLANK.to_owned()
    } else if id.chars().count() > max || id.chars().any(char::is_control) {
        too_long(max)
    } else {
        return None;
    };
    Some(rejected(
        "invalid_identifier",
        StatusCode::BAD_REQUEST,
        json!({ "identifier": [msg] }),
    ))
}

/// Validated traits for evaluation and the echo for the response (request order, last value
/// for a duplicate key wins at the key's first position).
fn validate_traits(
    st: &AppState,
    doc: &EnvironmentDocument,
    counters: Option<&EnvCounters>,
    input: Vec<TraitIn>,
) -> Result<(Vec<Trait>, Vec<TraitJson>), Response> {
    let lim = &st.cfg.limits;
    let mut traits: Vec<Trait> = Vec::with_capacity(input.len());
    let mut echo: Vec<TraitJson> = Vec::with_capacity(input.len());
    let key_err = |msg: String| {
        rejected(
            "invalid_trait",
            StatusCode::BAD_REQUEST,
            json!({ "traits": [{ "trait_key": [msg] }] }),
        )
    };
    let value_err = || {
        rejected(
            "invalid_trait",
            StatusCode::BAD_REQUEST,
            json!({ "traits": [{ "trait_value": ["Invalid trait value."] }] }),
        )
    };
    for t in input {
        let key = t.trait_key.unwrap_or_default();
        if key.is_empty() {
            return Err(key_err(MSG_BLANK.into()));
        }
        if key.chars().count() > lim.max_trait_key_chars || key.chars().any(char::is_control) {
            return Err(key_err(too_long(lim.max_trait_key_chars)));
        }
        let value = match &t.trait_value {
            Value::Null => TraitValue::Null,
            Value::Bool(b) => TraitValue::Bool(*b),
            Value::Number(n) => match n.as_i64() {
                Some(i) => TraitValue::Int(i),
                None => TraitValue::Float(n.as_f64().ok_or_else(value_err)?),
            },
            Value::String(s) if s.len() <= lim.max_trait_value_bytes => {
                TraitValue::String(s.clone())
            }
            _ => return Err(value_err()),
        };
        if !doc.trait_allowed(&key) {
            if let Some(c) = counters {
                c.traits_dropped.fetch_add(1, Ordering::Relaxed);
            }
            continue;
        }
        let transient = t.transient.filter(|t| *t);
        match traits.iter().position(|x| x.key == key) {
            Some(i) => {
                traits[i].value = value;
                echo[i].trait_value = t.trait_value;
                echo[i].transient = transient;
            }
            None => {
                echo.push(TraitJson {
                    trait_key: key.clone(),
                    trait_value: t.trait_value,
                    transient,
                });
                traits.push(Trait { key, value });
            }
        }
    }
    if traits.len() > lim.max_traits {
        return Err(rejected(
            "too_many_traits",
            StatusCode::BAD_REQUEST,
            json!({ "traits": [format!("Ensure this field has no more than {} elements.", lim.max_traits)] }),
        ));
    }
    Ok((traits, echo))
}

fn identity_response(
    a: &Authed,
    identifier: &str,
    traits: &[Trait],
    echo: &[TraitJson],
) -> Response {
    let doc = &a.doc;
    let resolved = eval::resolve(doc, Some(identifier), traits, chrono::Utc::now());
    if let Some(c) = &a.counters {
        c.requests.inc(Endpoint::Identities, true, a.key);
        for (r, f) in resolved.iter().zip(c.features.iter()) {
            f.evaluations.fetch_add(1, Ordering::Relaxed);
            match r.reason {
                Reason::Default => {}
                Reason::Segment { .. } => {
                    f.segment_hits.fetch_add(1, Ordering::Relaxed);
                }
                Reason::Identity { .. } => {
                    f.identity_hits.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
    }
    let mut buf =
        Vec::with_capacity(doc.flags_body.len() + identifier.len() + 64 + echo.len() * 48);
    wire::write_identity_response(identifier, &resolved, echo, &mut buf);
    let mut res = json_bytes(StatusCode::OK, Bytes::from(buf));
    let h = res.headers_mut();
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(HeaderName::from_static(UPDATED_AT), updated_at(doc));
    res
}

async fn get_identities(
    State(st): St,
    ext: Option<axum::Extension<ClientIp>>,
    headers: HeaderMap,
    Query(q): Query<IdentityQuery>,
) -> Response {
    let a = match st.authorize(&headers, AppState::ip(ext.as_deref()), false) {
        Ok(a) => a,
        Err(r) => return r,
    };
    let Some(identifier) = q.identifier else {
        return rejected(
            "invalid_identifier",
            StatusCode::BAD_REQUEST,
            json!({ "detail": "Missing identifier" }),
        );
    };
    if let Some(r) = identifier_error(&st, &identifier) {
        return r;
    }
    identity_response(&a, &identifier, &[], &[])
}

/// Reads the body under the size limit and the body timeout; 413 / 408 as JSON.
async fn read_body(st: &AppState, headers: &HeaderMap, body: Body) -> Result<Bytes, Response> {
    let max = st.cfg.limits.max_body_bytes;
    let too_large = || {
        rejected(
            "body_too_large",
            StatusCode::PAYLOAD_TOO_LARGE,
            json!({ "detail": format!("Request body too large (max {max} bytes).") }),
        )
    };
    if headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<usize>().ok())
        .is_some_and(|n| n > max)
    {
        return Err(too_large());
    }
    match tokio::time::timeout(st.cfg.body_timeout, axum::body::to_bytes(body, max)).await {
        Ok(Ok(b)) => Ok(b),
        Ok(Err(_)) => Err(too_large()),
        Err(_) => Err(detail(StatusCode::REQUEST_TIMEOUT, "Request timeout.")),
    }
}

fn parse_error(e: serde_json::Error) -> Response {
    rejected(
        "invalid_body",
        StatusCode::BAD_REQUEST,
        json!({ "detail": format!("JSON parse error - {e}") }),
    )
}

async fn post_identities(
    State(st): St,
    ext: Option<axum::Extension<ClientIp>>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let a = match st.authorize(&headers, AppState::ip(ext.as_deref()), false) {
        Ok(a) => a,
        Err(r) => return r,
    };
    let bytes = match read_body(&st, &headers, body).await {
        Ok(b) => b,
        Err(r) => return r,
    };
    let req: IdentityBody = match serde_json::from_slice(&bytes) {
        Ok(r) => r,
        Err(e) => return parse_error(e),
    };
    let identifier = match req.identifier {
        Some(id) => {
            if let Some(r) = identifier_error(&st, &id) {
                return r;
            }
            id
        }
        // The SDK POSTs traits without an identifier; Flagsmith answers with a generated one.
        None => uuid::Uuid::new_v4().to_string(),
    };
    let (traits, echo) = match validate_traits(
        &st,
        &a.doc,
        a.counters.as_deref(),
        req.traits.unwrap_or_default(),
    ) {
        Ok(t) => t,
        Err(r) => return r,
    };
    identity_response(&a, &identifier, &traits, &echo)
}

// ---- /analytics/flags/ ---------------------------------------------------------------------------------

async fn post_analytics(
    State(st): St,
    ext: Option<axum::Extension<ClientIp>>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let a = match st.authorize(&headers, AppState::ip(ext.as_deref()), false) {
        Ok(a) => a,
        Err(r) => return r,
    };
    let bytes = match read_body(&st, &headers, body).await {
        Ok(b) => b,
        Err(r) => return r,
    };
    let counts: HashMap<String, Value> = match serde_json::from_slice(&bytes) {
        Ok(c) => c,
        Err(e) => return parse_error(e),
    };
    if let Some(c) = &a.counters {
        c.requests.inc(Endpoint::Analytics, false, a.key);
        for (name, v) in counts {
            let (Some(n), Some(i)) = (v.as_u64(), a.doc.feature_index(&name)) else {
                continue;
            };
            if let Some(f) = c.features.get(i) {
                f.reads.fetch_add(n, Ordering::Relaxed);
            }
        }
    }
    json_bytes(StatusCode::OK, Bytes::from_static(b"{}"))
}

// ---- /environment-document/ -----------------------------------------------------------------------------

async fn get_environment_document(
    State(st): St,
    ext: Option<axum::Extension<ClientIp>>,
    headers: HeaderMap,
) -> Response {
    if !st.cfg.env_document {
        return not_found().await;
    }
    let a = match st.authorize(&headers, AppState::ip(ext.as_deref()), true) {
        Ok(a) => a,
        Err(r) => return r,
    };
    let doc = &a.doc;
    if let Some(c) = &a.counters {
        c.requests.inc(Endpoint::EnvironmentDocument, false, a.key);
    }
    let not_modified = headers
        .get(header::IF_NONE_MATCH)
        .is_some_and(|v| etag_matches(v, &doc.flags_etag));
    let mut res = if not_modified {
        let mut r = Response::new(Body::empty());
        *r.status_mut() = StatusCode::NOT_MODIFIED;
        r
    } else {
        let cached = {
            let cache = st.env_doc_cache.lock().unwrap_or_else(|e| e.into_inner());
            cache
                .get(&doc.environment_id)
                .filter(|(rev, _)| *rev == doc.revision)
                .map(|(_, b)| b.clone())
        };
        let body = match cached {
            Some(b) => b,
            None => {
                let b = Bytes::from(crate::envdoc::build(doc, chrono::Utc::now()));
                st.env_doc_cache
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(doc.environment_id, (doc.revision, b.clone()));
                b
            }
        };
        json_bytes(StatusCode::OK, body)
    };
    let h = res.headers_mut();
    if let Ok(e) = HeaderValue::from_str(&doc.flags_etag) {
        h.insert(header::ETAG, e);
    }
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-cache"),
    );
    h.insert(HeaderName::from_static(UPDATED_AT), updated_at(doc));
    res
}

// ---- health -------------------------------------------------------------------------------------------------

async fn health() -> Response {
    json_response(StatusCode::OK, json!({ "status": "ok" }))
}

async fn ready(State(st): St) -> Response {
    let h = &st.handle;
    let not_ready = |reason: &str| {
        json_response(
            StatusCode::SERVICE_UNAVAILABLE,
            json!({ "status": "not_ready", "reason": reason }),
        )
    };
    if h.is_draining() {
        return not_ready("shutting down");
    }
    if !h.is_loaded() {
        return not_ready("snapshot not loaded");
    }
    let age = h.age();
    if let (Some(max), Some(age)) = (st.cfg.snapshot_max_age, age)
        && age > max
    {
        return not_ready("snapshot too old");
    }
    let age_s = age.map_or(0.0, |a| (a.as_secs_f64() * 10.0).round() / 10.0);
    json_response(
        StatusCode::OK,
        json!({
            "status": "ready",
            "environments": h.load().len(),
            "snapshot_age_seconds": age_s,
            "db": if h.db_up() { "up" } else { "down" },
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn etag_matching() {
        let e = "\"1.5\"";
        assert!(etag_matches(&HeaderValue::from_static("\"1.5\""), e));
        assert!(etag_matches(&HeaderValue::from_static("W/\"1.5\""), e));
        assert!(etag_matches(
            &HeaderValue::from_static("\"1.4\", \"1.5\""),
            e
        ));
        assert!(etag_matches(&HeaderValue::from_static("*"), e));
        assert!(!etag_matches(&HeaderValue::from_static("\"1.4\""), e));
    }

    #[test]
    fn client_ip_trusts_only_configured_proxies() {
        let mut cfg = RuntimeConfig::default();
        let mut h = HeaderMap::new();
        h.insert(
            "x-forwarded-for",
            HeaderValue::from_static("203.0.113.9, 10.0.0.2"),
        );
        let peer: SocketAddr = "10.0.0.1:1234".parse().unwrap();
        assert_eq!(
            client_ip(&cfg, Some(peer), &h),
            "10.0.0.1".parse::<IpAddr>().unwrap()
        );
        cfg.trusted_proxies = crate::config::parse_cidrs("10.0.0.0/8").unwrap();
        assert_eq!(
            client_ip(&cfg, Some(peer), &h),
            "203.0.113.9".parse::<IpAddr>().unwrap()
        );
        h.insert("cf-connecting-ip", HeaderValue::from_static("198.51.100.7"));
        assert_eq!(
            client_ip(&cfg, Some(peer), &h),
            "198.51.100.7".parse::<IpAddr>().unwrap()
        );
    }

    #[test]
    fn route_labels() {
        assert_eq!(route_label("/api/v1/flags/", "/api/v1"), "/api/v1/flags/");
        assert_eq!(
            route_label("/api/v1/identities", "/api/v1"),
            "/api/v1/identities/"
        );
        assert_eq!(route_label("/ready", "/api/v1"), "/ready");
        assert_eq!(route_label("/x", "/api/v1"), "other");
    }
}
