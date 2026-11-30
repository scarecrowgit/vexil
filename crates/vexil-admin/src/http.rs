//! HTTP helpers: request metadata, JSON bodies with problem errors, If-Match, ETags, cursors.

use std::net::SocketAddr;

use axum::extract::{ConnectInfo, FromRequest, FromRequestParts, Request};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::error::ApiError;
use crate::state::AppState;

/// Who/where a request comes from (audit fields).
#[derive(Clone, Debug, Default)]
pub struct RequestMeta {
    pub ip: Option<String>,
    pub user_agent: Option<String>,
    pub request_id: Option<String>,
}

impl FromRequestParts<AppState> for RequestMeta {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        Ok(meta_from_parts(parts, state))
    }
}

pub fn meta_from_parts(parts: &Parts, state: &AppState) -> RequestMeta {
    let mut ip = None;
    if state.cfg.trust_proxy
        && let Some(xff) = parts
            .headers
            .get("x-forwarded-for")
            .and_then(|v| v.to_str().ok())
    {
        ip = xff
            .split(',')
            .next()
            .map(|s| s.trim().to_owned())
            .filter(|s| s.parse::<std::net::IpAddr>().is_ok());
    }
    if ip.is_none() {
        ip = parts
            .extensions
            .get::<ConnectInfo<SocketAddr>>()
            .map(|c| c.0.ip().to_string());
    }
    let user_agent = parts
        .headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.chars().take(512).collect());
    let request_id = parts
        .headers
        .get("x-request-id")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.chars().take(64).collect());
    RequestMeta {
        ip,
        user_agent,
        request_id,
    }
}

/// JSON body extractor whose rejections are problem+json (422/400/415).
pub struct Body<T>(pub T);

impl<T: DeserializeOwned, S: Send + Sync> FromRequest<S> for Body<T> {
    type Rejection = ApiError;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        let bytes = axum::body::Bytes::from_request(req, state)
            .await
            .map_err(|e| ApiError::validation(format!("cannot read body: {e}")))?;
        let slice: &[u8] = if bytes.iter().all(|b| b.is_ascii_whitespace()) {
            b"{}"
        } else {
            &bytes
        };
        let de = &mut serde_json::Deserializer::from_slice(slice);
        serde_path_to_error_lite(de).map(Body)
    }
}

fn serde_path_to_error_lite<T: DeserializeOwned>(
    de: &mut serde_json::Deserializer<serde_json::de::SliceRead<'_>>,
) -> Result<T, ApiError> {
    T::deserialize(de).map_err(|e| {
        let msg = e.to_string();
        ApiError::validation(format!("invalid request body: {msg}")).with(
            "errors",
            serde_json::json!([{ "path": "", "message": msg }]),
        )
    })
}

/// Parses `If-Match: "7"` (or `W/"7"`, or a bare `7`). Missing → 428, `*` → 422.
pub fn if_match(headers: &HeaderMap) -> Result<i64, ApiError> {
    match if_match_opt(headers)? {
        Some(v) => Ok(v),
        None => Err(ApiError::precondition_required()),
    }
}

pub fn if_match_opt(headers: &HeaderMap) -> Result<Option<i64>, ApiError> {
    let Some(v) = headers.get(header::IF_MATCH) else {
        return Ok(None);
    };
    let s = v
        .to_str()
        .map_err(|_| ApiError::validation("If-Match is not ASCII"))?
        .trim();
    if s == "*" {
        return Err(ApiError::validation(
            "If-Match: * is not accepted; send the version you read",
        ));
    }
    let s = s.strip_prefix("W/").unwrap_or(s).trim_matches('"');
    s.parse::<i64>()
        .map(Some)
        .map_err(|_| ApiError::validation(format!("If-Match must be a quoted version, got {s}")))
}

/// Checks an expected version against the current one; 412 with the current object on mismatch.
pub fn check_version(
    expected: i64,
    current: i64,
    what: &str,
    current_obj: impl FnOnce() -> Value,
) -> Result<(), ApiError> {
    if expected == current {
        Ok(())
    } else {
        Err(ApiError::version_mismatch(
            format!("{what} is at version {current}, If-Match was {expected}"),
            current_obj(),
        ))
    }
}

pub fn etag(version: i64) -> HeaderValue {
    HeaderValue::from_str(&format!("\"{version}\"")).expect("ascii")
}

/// 200 JSON with `ETag: "<version>"`.
pub fn json_etag<T: Serialize>(status: StatusCode, body: &T, version: i64) -> Response {
    let mut r = (status, axum::Json(body)).into_response();
    r.headers_mut().insert(header::ETAG, etag(version));
    r
}

/// Adds the audit group header (05 §2) to a response.
pub fn with_group(mut r: Response, group: Option<&str>) -> Response {
    if let Some(g) = group
        && let Ok(v) = HeaderValue::from_str(g)
    {
        r.headers_mut().insert("vexil-audit-group", v);
    }
    r
}

pub fn with_revisions(mut r: Response, revisions: &[(String, i64)]) -> Response {
    if !revisions.is_empty() {
        let s = revisions
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join(",");
        if let Ok(v) = HeaderValue::from_str(&s) {
            r.headers_mut().insert("vexil-revision", v);
        }
    }
    r
}

pub fn no_content() -> Response {
    StatusCode::NO_CONTENT.into_response()
}

/// Opaque cursor encoding of a keyset position.
pub fn encode_cursor(v: &Value) -> String {
    crate::crypto::b64url(v.to_string().as_bytes())
}

pub fn decode_cursor(s: Option<&str>) -> Result<Option<Value>, ApiError> {
    match s {
        None | Some("") => Ok(None),
        Some(s) => crate::crypto::b64url_decode(s)
            .and_then(|b| serde_json::from_slice(&b).ok())
            .map(Some)
            .ok_or_else(|| ApiError::validation("invalid cursor")),
    }
}

pub fn clamp_limit(limit: Option<i64>) -> i64 {
    limit.unwrap_or(100).clamp(1, 500)
}

/// `{ "items": [...], "next_cursor": ... }` for a page fetched with `limit + 1` rows.
pub fn page<T: Serialize>(mut items: Vec<T>, limit: i64, cursor_of: impl Fn(&T) -> Value) -> Value {
    let next = if items.len() as i64 > limit {
        items.truncate(limit as usize);
        items.last().map(|i| encode_cursor(&cursor_of(i)))
    } else {
        None
    };
    serde_json::json!({ "items": items, "next_cursor": next })
}

/// Percent-decodes a path segment such as `user%3A42` (axum already decodes; this handles double-encoding).
pub fn decode_identifier(s: &str) -> String {
    percent_encoding::percent_decode_str(s)
        .decode_utf8_lossy()
        .into_owned()
}

/// Access log + metrics for the admin listener: method, route *template* (never the concrete
/// path, which may hold identifiers), status and latency. No bodies, headers or PII.
/// Installed with `route_layer`, so `MatchedPath` is set; unmatched paths are logged by the
/// 404 fallback.
pub async fn access_log(req: Request, next: axum::middleware::Next) -> Response {
    let route = req
        .extensions()
        .get::<axum::extract::MatchedPath>()
        .map_or_else(|| "unmatched".to_string(), |m| m.as_str().to_string());
    let method = req.method().as_str().to_string();
    let started = std::time::Instant::now();
    let res = next.run(req).await;
    let status = res.status().as_u16();
    let elapsed = started.elapsed().as_secs_f64();
    let class = match status {
        100..=199 => "1xx",
        200..=299 => "2xx",
        300..=399 => "3xx",
        400..=499 => "4xx",
        _ => "5xx",
    };
    metrics::counter!("vexil_http_requests_total", "listener" => "admin", "route" => route.clone(), "method" => method.clone(), "status_class" => class).increment(1);
    metrics::histogram!("vexil_http_request_duration_seconds", "listener" => "admin", "route" => route.clone()).record(elapsed);
    let latency_ms = elapsed * 1000.0;
    if status >= 500 {
        tracing::warn!(
            listener = "admin",
            route,
            method,
            status,
            latency_ms,
            "request failed"
        );
    } else {
        tracing::info!(
            listener = "admin",
            route,
            method,
            status,
            latency_ms,
            "request"
        );
    }
    res
}
