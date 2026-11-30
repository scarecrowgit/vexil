//! Runtime integration tests: a real Postgres (vexil_store::testdb), the snapshot sync, and the
//! router driven with `oneshot`. Wire bodies are compared with the examples in
//! docs/design/04-runtime-api.md.

use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sqlx::PgPool;
use tower::ServiceExt;
use vexil_runtime::{RateSpec, RuntimeConfig, SnapshotHandle, router, start_sync};

const DEV: &str = "client_key_dev_000";
const PROD: &str = "client_key_prod_00";

async fn seed(pool: &PgPool) {
    sqlx::raw_sql(
        r#"
        INSERT INTO project (id, slug, name) VALUES (1, 'site', 'Site');
        INSERT INTO environment (id, project_id, slug, name, client_key, server_key_hash, server_key_prefix, trait_allowlist)
        VALUES (1, 1, 'dev',  'Development', 'client_key_dev_000', NULL, NULL, NULL),
               (2, 1, 'prod', 'Production',  'client_key_prod_00', sha256('server-key-prod'::bytea), 'vx_s_ab', NULL);
        INSERT INTO feature (id, project_id, name, value_kind) VALUES
               (101, 1, 'wallet_credit_exchange', 'boolean_only'),
               (102, 1, 'checkout_ab', 'percent'),
               (103, 1, 'promo_video_url', 'string'),
               (104, 1, 'new_locales', 'string'),
               (105, 1, 'plan_weights', 'json');
        INSERT INTO feature_state (id, project_id, feature_id, environment_id, enabled, value) VALUES
               (1, 1, 101, 2, true,  NULL),
               (2, 1, 102, 2, true,  '30'),
               (3, 1, 103, 2, false, '"https://cdn.example.com/promo.mp4"'),
               (4, 1, 104, 2, true,  '"de,fr,pt-BR"'),
               (5, 1, 105, 2, true,  '{"year_1":0,"month_1":0,"month_3":100}'),
               (6, 1, 101, 1, false, NULL);
        INSERT INTO segment (id, project_id, name, rules) VALUES
               (7, 1, 'brand-a', '{"type":"ALL","conditions":[],"rules":[{"type":"ANY","rules":[],"conditions":[{"property":"brand","operator":"EQUAL","value":"a"}]}]}');
        INSERT INTO segment_override (id, project_id, feature_id, environment_id, segment_id, enabled, value, priority) VALUES
               (20, 1, 102, 2, 7, true, '50', 1);
        INSERT INTO identity_override (id, project_id, feature_id, environment_id, identifier, enabled, value, comment, expires_at) VALUES
               (30, 1, 102, 2, 'user:42', true, '100', 'QA', now() + interval '7 days'),
               (31, 1, 102, 2, 'user:43', true, '99',  'expired', now() - interval '1 minute');
        "#,
    )
    .execute(pool)
    .await
    .expect("seed");
}

struct Ctx {
    pool: PgPool,
    guard: Option<vexil_store::testdb::TestDbGuard>,
    handle: SnapshotHandle,
    app: Router,
}

fn test_cfg() -> RuntimeConfig {
    RuntimeConfig {
        poll_interval: Duration::from_millis(200),
        rate_limit_ip: RateSpec::DISABLED,
        ..RuntimeConfig::default()
    }
}

async fn setup_with(tag: &str, cfg: RuntimeConfig) -> Ctx {
    let (pool, guard) = vexil_store::testdb::fresh_for(tag).await.expect("test db");
    seed(&pool).await;
    let handle = start_sync(pool.clone(), &cfg).await.expect("sync");
    let app = router(handle.clone(), cfg);
    Ctx {
        pool,
        guard: Some(guard),
        handle,
        app,
    }
}

async fn setup(tag: &str) -> Ctx {
    setup_with(tag, test_cfg()).await
}

struct Resp {
    status: StatusCode,
    headers: axum::http::HeaderMap,
    body: Vec<u8>,
}

impl Resp {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body)
            .unwrap_or_else(|e| panic!("not JSON ({e}): {}", String::from_utf8_lossy(&self.body)))
    }
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|v| v.to_str().ok())
    }
}

async fn send(app: &Router, req: Request<Body>) -> Resp {
    let res = app.clone().oneshot(req).await.expect("infallible");
    let status = res.status();
    let headers = res.headers().clone();
    let body = res.into_body().collect().await.unwrap().to_bytes().to_vec();
    Resp {
        status,
        headers,
        body,
    }
}

fn get(path: &str, key: Option<&str>) -> Request<Body> {
    let mut b = Request::get(path);
    if let Some(k) = key {
        b = b.header("X-Environment-Key", k);
    }
    b.body(Body::empty()).unwrap()
}

fn post(path: &str, key: &str, body: Value) -> Request<Body> {
    Request::post(path)
        .header("X-Environment-Key", key)
        .header(header::CONTENT_TYPE, "application/json; charset=utf-8")
        .body(Body::from(body.to_string()))
        .unwrap()
}

fn flag(json: &Value, name: &str) -> Value {
    json.as_array()
        .expect("flags array")
        .iter()
        .find(|f| f["feature"]["name"] == name)
        .cloned()
        .unwrap_or_else(|| panic!("flag {name} missing"))
}

async fn eventually<F, Fut>(timeout: Duration, mut f: F) -> bool
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let start = Instant::now();
    while start.elapsed() < timeout {
        if f().await {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
}

// ---- /flags/ ----------------------------------------------------------------------------------

#[tokio::test]
async fn flags_wire_format_matches_spec() {
    let c = setup("rt_flags").await;
    let r = send(&c.app, get("/api/v1/flags/", Some(PROD))).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.header("content-type"), Some("application/json"));
    // 04 §2 example, sorted by feature name as the response is.
    let mut expected = json!([
      { "feature": { "id": 101, "name": "wallet_credit_exchange", "type": "STANDARD" }, "enabled": true, "feature_state_value": null },
      { "feature": { "id": 102, "name": "checkout_ab", "type": "STANDARD" }, "enabled": true, "feature_state_value": 30 },
      { "feature": { "id": 103, "name": "promo_video_url", "type": "STANDARD" }, "enabled": false, "feature_state_value": "https://cdn.example.com/promo.mp4" },
      { "feature": { "id": 104, "name": "new_locales", "type": "STANDARD" }, "enabled": true, "feature_state_value": "de,fr,pt-BR" },
      { "feature": { "id": 105, "name": "plan_weights", "type": "STANDARD" }, "enabled": true, "feature_state_value": "{\"year_1\":0,\"month_1\":0,\"month_3\":100}" }
    ]);
    expected.as_array_mut().unwrap().sort_by(|a, b| {
        a["feature"]["name"]
            .as_str()
            .cmp(&b["feature"]["name"].as_str())
    });
    assert_eq!(r.json(), expected);
    // Byte-exact field order.
    assert!(
        String::from_utf8_lossy(&r.body).starts_with(
            r#"[{"feature":{"id":102,"name":"checkout_ab","type":"STANDARD"},"enabled":true,"feature_state_value":30},"#
        ),
        "{}",
        String::from_utf8_lossy(&r.body)
    );

    let rev = c.handle.load().revision_of(2).unwrap();
    assert_eq!(r.header("etag"), Some(format!("\"2.{rev}\"").as_str()));
    assert_eq!(r.header("cache-control"), Some("private, no-cache"));
    assert!(r.header("vary").unwrap().contains("X-Environment-Key"));
    let ts: f64 = r
        .header("x-flagsmith-document-updated-at")
        .unwrap()
        .parse()
        .expect("parseFloat-able");
    assert!(ts > 1_700_000_000.0);

    // Revalidation.
    let req = Request::get("/api/v1/flags/")
        .header("X-Environment-Key", PROD)
        .header("If-None-Match", r.header("etag").unwrap())
        .body(Body::empty())
        .unwrap();
    let r304 = send(&c.app, req).await;
    assert_eq!(r304.status, StatusCode::NOT_MODIFIED);
    assert!(r304.body.is_empty());
    assert!(r304.header("etag").is_some());

    // Without trailing slash; and an environment with a missing state row reads as off.
    let r = send(&c.app, get("/api/v1/flags", Some(DEV))).await;
    assert_eq!(r.status, StatusCode::OK);
    let j = r.json();
    assert_eq!(flag(&j, "checkout_ab")["enabled"], false);
    assert_eq!(flag(&j, "checkout_ab")["feature_state_value"], Value::Null);
}

#[tokio::test]
async fn auth_errors_and_routing() {
    let c = setup("rt_auth").await;
    for key in [None, Some("nope")] {
        let r = send(&c.app, get("/api/v1/flags/", key)).await;
        assert_eq!(r.status, StatusCode::FORBIDDEN);
        assert_eq!(
            r.json(),
            json!({"detail": "Invalid or missing Environment Key"})
        );
    }
    let r = send(&c.app, get("/api/v1/nothing/", Some(PROD))).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert_eq!(r.json(), json!({"detail": "Not found."}));

    let req = Request::put("/api/v1/flags/")
        .header("X-Environment-Key", PROD)
        .body(Body::empty())
        .unwrap();
    let r = send(&c.app, req).await;
    assert_eq!(r.status, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(r.json(), json!({"detail": "Method \"PUT\" not allowed."}));
    assert!(r.header("allow").unwrap().contains("GET"));

    // A server key works on client endpoints too.
    let r = send(&c.app, get("/api/v1/flags/", Some("server-key-prod"))).await;
    assert_eq!(r.status, StatusCode::OK);
}

// ---- /identities/ -----------------------------------------------------------------------------

#[tokio::test]
async fn identities_post_evaluates_and_echoes_traits() {
    let c = setup("rt_ident").await;
    let r = send(
        &c.app,
        post(
            "/api/v1/identities/",
            PROD,
            json!({
                "identifier": "user:7",
                "transient": false,
                "traits": [
                    { "trait_key": "brand", "trait_value": "a" },
                    { "trait_key": "plan", "trait_value": 3, "transient": true }
                ]
            }),
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.header("cache-control"), Some("no-store"));
    assert!(r.header("x-flagsmith-document-updated-at").is_some());
    let j = r.json();
    assert_eq!(j["identifier"], "user:7");
    assert_eq!(flag(&j["flags"], "checkout_ab")["feature_state_value"], 50);
    assert_eq!(flag(&j["flags"], "wallet_credit_exchange")["enabled"], true);
    assert_eq!(j["flags"].as_array().unwrap().len(), 5);
    assert_eq!(
        j["traits"],
        json!([
            { "trait_key": "brand", "trait_value": "a" },
            { "trait_key": "plan", "trait_value": 3, "transient": true }
        ])
    );
    let text = String::from_utf8_lossy(&r.body);
    assert!(
        text.starts_with(r#"{"identifier":"user:7","flags":[{"feature""#),
        "{text}"
    );

    // Identity override beats the segment; expired override is ignored.
    let body = |id: &str| json!({ "identifier": id, "traits": [{ "trait_key": "brand", "trait_value": "a" }] });
    let j = send(&c.app, post("/api/v1/identities/", PROD, body("user:42")))
        .await
        .json();
    assert_eq!(flag(&j["flags"], "checkout_ab")["feature_state_value"], 100);
    let j = send(&c.app, post("/api/v1/identities/", PROD, body("user:43")))
        .await
        .json();
    assert_eq!(flag(&j["flags"], "checkout_ab")["feature_state_value"], 50);

    // Duplicate keys: last value wins at the first position.
    let j = send(
        &c.app,
        post(
            "/api/v1/identities",
            PROD,
            json!({ "identifier": "u", "traits": [
                { "trait_key": "brand", "trait_value": "b" },
                { "trait_key": "x", "trait_value": true },
                { "trait_key": "brand", "trait_value": "a" } ] }),
        ),
    )
    .await
    .json();
    assert_eq!(
        j["traits"],
        json!([{ "trait_key": "brand", "trait_value": "a" }, { "trait_key": "x", "trait_value": true }])
    );
    assert_eq!(flag(&j["flags"], "checkout_ab")["feature_state_value"], 50);

    // No identifier: a generated one is returned.
    let j = send(
        &c.app,
        post(
            "/api/v1/identities/",
            PROD,
            json!({ "traits": [{ "trait_key": "brand", "trait_value": "a" }] }),
        ),
    )
    .await
    .json();
    let id = j["identifier"].as_str().unwrap();
    assert_eq!(id.len(), 36, "uuid: {id}");

    // Missing Content-Type is tolerated.
    let req = Request::post("/api/v1/identities/")
        .header("X-Environment-Key", PROD)
        .body(Body::from(r#"{"identifier":"plain"}"#))
        .unwrap();
    assert_eq!(send(&c.app, req).await.status, StatusCode::OK);
}

#[tokio::test]
async fn identities_get() {
    let c = setup("rt_ident_get").await;
    let r = send(
        &c.app,
        get(
            "/api/v1/identities/?identifier=user%3A42&transient=true",
            Some(PROD),
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    let j = r.json();
    assert_eq!(j["identifier"], "user:42");
    assert_eq!(j["traits"], json!([]));
    assert_eq!(flag(&j["flags"], "checkout_ab")["feature_state_value"], 100);

    // No traits → segments do not match.
    let j = send(
        &c.app,
        get("/api/v1/identities/?identifier=user:1", Some(PROD)),
    )
    .await
    .json();
    assert_eq!(flag(&j["flags"], "checkout_ab")["feature_state_value"], 30);

    let r = send(&c.app, get("/api/v1/identities/", Some(PROD))).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert_eq!(r.json(), json!({"detail": "Missing identifier"}));
}

#[tokio::test]
async fn identities_input_limits() {
    let c = setup("rt_limits").await;
    let traits: Vec<Value> = (0..21)
        .map(|i| json!({ "trait_key": format!("k{i}"), "trait_value": i }))
        .collect();
    let r = send(
        &c.app,
        post(
            "/api/v1/identities/",
            PROD,
            json!({ "identifier": "u", "traits": traits }),
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        r.json(),
        json!({"traits": ["Ensure this field has no more than 20 elements."]})
    );

    let r = send(
        &c.app,
        post(
            "/api/v1/identities/",
            PROD,
            json!({ "identifier": "x".repeat(201) }),
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        r.json(),
        json!({"identifier": ["Ensure this field has no more than 200 characters."]})
    );

    let r = send(
        &c.app,
        post("/api/v1/identities/", PROD, json!({ "identifier": "u", "traits": [{ "trait_key": "k".repeat(65), "trait_value": 1 }] })),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        r.json(),
        json!({"traits": [{"trait_key": ["Ensure this field has no more than 64 characters."]}]})
    );

    for bad in [json!({"a": 1}), json!([1]), json!("v".repeat(1025))] {
        let r = send(
            &c.app,
            post(
                "/api/v1/identities/",
                PROD,
                json!({ "identifier": "u", "traits": [{ "trait_key": "k", "trait_value": bad }] }),
            ),
        )
        .await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST);
        assert_eq!(
            r.json(),
            json!({"traits": [{"trait_value": ["Invalid trait value."]}]})
        );
    }

    let big = json!({ "identifier": "u", "pad": "p".repeat(17 * 1024) });
    let r = send(&c.app, post("/api/v1/identities/", PROD, big)).await;
    assert_eq!(r.status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(
        r.json(),
        json!({"detail": "Request body too large (max 16384 bytes)."})
    );

    let req = Request::post("/api/v1/identities/")
        .header("X-Environment-Key", PROD)
        .body(Body::from("{not json"))
        .unwrap();
    let r = send(&c.app, req).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert!(
        r.json()["detail"]
            .as_str()
            .unwrap()
            .starts_with("JSON parse error - ")
    );
}

#[tokio::test]
async fn trait_allowlist_drops_unknown_traits() {
    let c = setup("rt_allow").await;
    sqlx::query("UPDATE environment SET trait_allowlist = ARRAY['brand'] WHERE id = 2")
        .execute(&c.pool)
        .await
        .unwrap();
    let h = c.handle.clone();
    assert!(
        eventually(Duration::from_secs(5), || {
            let h = h.clone();
            async move { h.load().by_env[&2].trait_allowlist.is_some() }
        })
        .await
    );
    let j = send(
        &c.app,
        post("/api/v1/identities/", PROD, json!({ "identifier": "u", "traits": [
            { "trait_key": "brand", "trait_value": "a" }, { "trait_key": "secret", "trait_value": "x" } ] })),
    )
    .await
    .json();
    assert_eq!(
        j["traits"],
        json!([{ "trait_key": "brand", "trait_value": "a" }])
    );
    assert_eq!(flag(&j["flags"], "checkout_ab")["feature_state_value"], 50);
}

// ---- CORS, rate limits ------------------------------------------------------------------------

#[tokio::test]
async fn cors_preflight_and_actual() {
    let c = setup("rt_cors").await;
    let req = Request::options("/api/v1/identities/")
        .header("Origin", "https://site.example.com")
        .header("Access-Control-Request-Method", "POST")
        .header(
            "Access-Control-Request-Headers",
            "x-environment-key, content-type, flagsmith-sdk-user-agent",
        )
        .body(Body::empty())
        .unwrap();
    let r = send(&c.app, req).await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert_eq!(r.header("access-control-allow-origin"), Some("*"));
    assert_eq!(
        r.header("access-control-allow-methods"),
        Some("GET, POST, OPTIONS")
    );
    let allow = r
        .header("access-control-allow-headers")
        .unwrap()
        .to_ascii_lowercase();
    for h in [
        "x-environment-key",
        "content-type",
        "flagsmith-sdk-user-agent",
        "flagsmith-application-name",
    ] {
        assert!(allow.contains(h), "{allow}");
    }
    assert_eq!(r.header("access-control-max-age"), Some("7200"));
    assert!(r.header("access-control-allow-credentials").is_none());

    let req = Request::get("/api/v1/flags/")
        .header("X-Environment-Key", PROD)
        .header("Origin", "https://site.example.com")
        .body(Body::empty())
        .unwrap();
    let r = send(&c.app, req).await;
    assert_eq!(r.header("access-control-allow-origin"), Some("*"));
    assert!(
        r.header("access-control-expose-headers")
            .unwrap()
            .contains("ETag")
    );
}

#[tokio::test]
async fn cors_origin_allow_list() {
    let cfg = RuntimeConfig {
        cors_origins: vec!["https://ok.example.com".into()],
        ..test_cfg()
    };
    let c = setup_with("rt_cors_list", cfg).await;
    let call = |origin: &'static str| {
        Request::get("/api/v1/flags/")
            .header("X-Environment-Key", PROD)
            .header("Origin", origin)
            .body(Body::empty())
            .unwrap()
    };
    let r = send(&c.app, call("https://ok.example.com")).await;
    assert_eq!(
        r.header("access-control-allow-origin"),
        Some("https://ok.example.com")
    );
    let r = send(&c.app, call("https://evil.example.com")).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.header("access-control-allow-origin").is_none());
}

#[tokio::test]
async fn rate_limits_return_429() {
    let cfg = RuntimeConfig {
        rate_limit_key: RateSpec::new(1, 2),
        ..test_cfg()
    };
    let c = setup_with("rt_rl", cfg).await;
    for _ in 0..2 {
        assert_eq!(
            send(&c.app, get("/api/v1/flags/", Some(PROD))).await.status,
            StatusCode::OK
        );
    }
    let r = send(&c.app, get("/api/v1/flags/", Some(PROD))).await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS);
    assert!(r.header("retry-after").is_some());
    assert!(
        r.json()["detail"]
            .as_str()
            .unwrap()
            .starts_with("Request was throttled. Expected available in ")
    );
    // Another environment has its own bucket.
    assert_eq!(
        send(&c.app, get("/api/v1/flags/", Some(DEV))).await.status,
        StatusCode::OK
    );

    let cfg = RuntimeConfig {
        rate_limit_ip: RateSpec::new(1, 1),
        ..test_cfg()
    };
    let app = router(c.handle.clone(), cfg);
    assert_eq!(
        send(&app, get("/api/v1/flags/", Some(DEV))).await.status,
        StatusCode::OK
    );
    assert_eq!(
        send(&app, get("/api/v1/flags/", Some(DEV))).await.status,
        StatusCode::TOO_MANY_REQUESTS
    );
    // Health is never limited.
    assert_eq!(
        send(&app, get("/health", None)).await.status,
        StatusCode::OK
    );
}

// ---- analytics, environment document, health ----------------------------------------------------

#[tokio::test]
async fn analytics_counts_reads() {
    let c = setup("rt_analytics").await;
    let r = send(
        &c.app,
        post(
            "/api/v1/analytics/flags/",
            PROD,
            json!({ "checkout_ab": 5, "not_a_feature": 9 }),
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json(), json!({}));
    let snap = c.handle.load();
    let counters = snap.counters(2).unwrap();
    let f = counters
        .features
        .iter()
        .find(|f| &*f.name == "checkout_ab")
        .unwrap();
    assert_eq!(f.reads.load(std::sync::atomic::Ordering::Relaxed), 5);
}

#[tokio::test]
async fn environment_document() {
    let cfg = RuntimeConfig {
        env_document: true,
        ..test_cfg()
    };
    let c = setup_with("rt_envdoc", cfg).await;
    let r = send(&c.app, get("/api/v1/environment-document/", Some(PROD))).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let r = send(
        &c.app,
        get("/api/v1/environment-document/", Some("server-key-prod")),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    let j = r.json();
    assert_eq!(j["api_key"], PROD);
    assert_eq!(j["feature_states"].as_array().unwrap().len(), 5);
    assert_eq!(j["project"]["segments"][0]["name"], "brand-a");
    assert_eq!(
        j["project"]["segments"][0]["feature_states"][0]["feature_segment"]["priority"],
        1
    );
    assert_eq!(
        j["project"]["segments"][0]["rules"][0]["rules"][0]["conditions"][0]["property_"],
        "brand"
    );
    let ids: Vec<&str> = j["identity_overrides"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["identifier"].as_str().unwrap())
        .collect();
    assert_eq!(ids, vec!["user:42"], "expired override left out");

    // Off by default.
    let app = router(c.handle.clone(), test_cfg());
    let r = send(
        &app,
        get("/api/v1/environment-document/", Some("server-key-prod")),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn health_and_ready() {
    let empty = SnapshotHandle::new();
    let app = router(empty.clone(), test_cfg());
    assert_eq!(
        send(&app, get("/health", None)).await.json(),
        json!({"status": "ok"})
    );
    let r = send(&app, get("/ready", None)).await;
    assert_eq!(r.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(r.json()["reason"], "snapshot not loaded");
    let r = send(&app, get("/api/v1/flags/", Some(PROD))).await;
    assert_eq!(r.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(r.header("retry-after"), Some("1"));
    assert_eq!(r.json(), json!({"detail": "Service warming up"}));

    let c = setup("rt_ready").await;
    let r = send(&c.app, get("/ready", None)).await;
    assert_eq!(r.status, StatusCode::OK);
    let j = r.json();
    assert_eq!(j["status"], "ready");
    assert_eq!(j["environments"], 2);
    assert_eq!(j["db"], "up");
    c.handle.set_draining(true);
    assert_eq!(
        send(&c.app, get("/ready", None)).await.status,
        StatusCode::SERVICE_UNAVAILABLE
    );
}

// ---- propagation and degradation -----------------------------------------------------------------

async fn checkout_ab(app: &Router) -> Value {
    flag(
        &send(app, get("/api/v1/flags/", Some(PROD))).await.json(),
        "checkout_ab",
    )["feature_state_value"]
        .clone()
}

#[tokio::test]
async fn change_propagates_via_notify() {
    // Poll far in the future so only LISTEN/NOTIFY can deliver the change.
    let cfg = RuntimeConfig {
        poll_interval: Duration::from_secs(3600),
        ..test_cfg()
    };
    let c = setup_with("rt_notify", cfg).await;
    let h = c.handle.clone();
    assert!(
        eventually(Duration::from_secs(5), || {
            let h = h.clone();
            async move { h.listener_connected() }
        })
        .await
    );
    assert_eq!(checkout_ab(&c.app).await, 30);
    let started = Instant::now();
    sqlx::query("UPDATE feature_state SET value = '77' WHERE id = 2")
        .execute(&c.pool)
        .await
        .unwrap();
    let app = c.app.clone();
    assert!(
        eventually(Duration::from_secs(5), || {
            let app = app.clone();
            async move { checkout_ab(&app).await == 77 }
        })
        .await,
        "change not visible within 5 s"
    );
    eprintln!("notify propagation: {:?}", started.elapsed());

    // A deleted environment disappears.
    sqlx::query("DELETE FROM environment WHERE id = 1")
        .execute(&c.pool)
        .await
        .unwrap();
    let app = c.app.clone();
    assert!(
        eventually(Duration::from_secs(5), || {
            let app = app.clone();
            async move {
                send(&app, get("/api/v1/flags/", Some(DEV))).await.status == StatusCode::FORBIDDEN
            }
        })
        .await
    );
}

#[tokio::test]
async fn change_propagates_via_poll_without_listener() {
    let cfg = RuntimeConfig {
        listen_notifications: false,
        poll_interval: Duration::from_millis(200),
        ..test_cfg()
    };
    let c = setup_with("rt_poll", cfg).await;
    assert!(!c.handle.listener_connected());
    sqlx::query("UPDATE feature_state SET value = '12' WHERE id = 2")
        .execute(&c.pool)
        .await
        .unwrap();
    let app = c.app.clone();
    assert!(
        eventually(Duration::from_secs(5), || {
            let app = app.clone();
            async move { checkout_ab(&app).await == 12 }
        })
        .await
    );
}

#[tokio::test]
async fn serves_last_snapshot_when_db_is_down() {
    let dir = std::env::temp_dir().join(format!("vexil-rt-snap-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let cfg = RuntimeConfig {
        snapshot_dir: Some(dir.clone()),
        ..test_cfg()
    };
    let mut c = setup_with("rt_down", cfg.clone()).await;
    assert_eq!(checkout_ab(&c.app).await, 30);
    assert!(
        dir.join("snapshot.json").exists(),
        "snapshot written to disk"
    );

    // Kill the database (drops with FORCE: every connection is terminated).
    drop(c.guard.take());
    let h = c.handle.clone();
    assert!(
        eventually(Duration::from_secs(10), || {
            let h = h.clone();
            async move { !h.db_up() }
        })
        .await,
        "db outage noticed"
    );
    assert_eq!(checkout_ab(&c.app).await, 30);
    let r = send(&c.app, get("/ready", None)).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json()["db"], "down");
    let j = send(
        &c.app,
        post(
            "/api/v1/identities/",
            PROD,
            json!({"identifier": "user:42"}),
        ),
    )
    .await
    .json();
    assert_eq!(flag(&j["flags"], "checkout_ab")["feature_state_value"], 100);

    // A cold start with the DB down restores from disk.
    let restored = vexil_runtime::restore_from_disk(&dir)
        .await
        .unwrap()
        .expect("restored");
    let app = router(restored, test_cfg());
    assert_eq!(checkout_ab(&app).await, 30);

    // `/ready` honours the max age.
    let strict = RuntimeConfig {
        snapshot_max_age: Some(Duration::from_millis(1)),
        ..test_cfg()
    };
    tokio::time::sleep(Duration::from_millis(5)).await;
    let app = router(c.handle.clone(), strict);
    assert_eq!(
        send(&app, get("/ready", None)).await.status,
        StatusCode::SERVICE_UNAVAILABLE
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn expired_identity_override_is_dropped_from_the_document() {
    let c = setup("rt_expiry").await;
    sqlx::query(
        "INSERT INTO identity_override (id, project_id, feature_id, environment_id, identifier, enabled, value, comment, expires_at) \
         VALUES (32, 1, 102, 2, 'user:44', true, '1', 'short', now() + interval '1500 milliseconds')",
    )
    .execute(&c.pool)
    .await
    .unwrap();
    let app = c.app.clone();
    let ident = |app: Router| async move {
        let j = send(
            &app,
            post(
                "/api/v1/identities/",
                PROD,
                json!({"identifier": "user:44"}),
            ),
        )
        .await
        .json();
        flag(&j["flags"], "checkout_ab")["feature_state_value"].clone()
    };
    assert!(
        eventually(Duration::from_secs(5), || {
            let app = app.clone();
            async move { ident(app).await == 1 }
        })
        .await
    );
    // After expiry the per-request check hides it at once; the ticker rebuilds the document.
    let h = c.handle.clone();
    assert!(
        eventually(Duration::from_secs(6), || {
            let h = h.clone();
            async move {
                !h.load().by_env[&2]
                    .identity_overrides
                    .contains_key("user:44")
            }
        })
        .await
    );
    assert_eq!(ident(c.app.clone()).await, 30);
}
