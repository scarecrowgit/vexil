//! Test harness: a fresh database per test, the real router, and small HTTP helpers.
#![allow(dead_code, clippy::too_many_arguments)]

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sqlx::PgPool;
use tower::ServiceExt;
use vexil_admin::AdminConfig;
use vexil_store::testdb::TestDbGuard;

pub struct App {
    pub router: Router,
    pub pool: PgPool,
    _guard: TestDbGuard,
}

#[derive(Clone, Debug)]
pub enum Cred {
    None,
    Session { sid: String, csrf: String },
    Token(String),
}

pub struct Resp {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Value,
}

impl Resp {
    pub fn etag(&self) -> String {
        self.headers
            .get(header::ETAG)
            .map(|v| v.to_str().unwrap().to_owned())
            .unwrap_or_default()
    }
    pub fn kind(&self) -> &str {
        self.body["type"]
            .as_str()
            .and_then(|t| t.rsplit('/').next())
            .unwrap_or("")
    }
    #[track_caller]
    pub fn ok(&self, status: u16) -> &Value {
        assert_eq!(
            self.status.as_u16(),
            status,
            "unexpected status, body: {}",
            self.body
        );
        &self.body
    }
}

pub fn cfg() -> AdminConfig {
    AdminConfig {
        public_url: "http://admin.test".into(),
        auth_ip_limit_per_minute: 0,
        ..AdminConfig::default()
    }
}

impl App {
    pub async fn new(tag: &str) -> App {
        let (pool, guard) = vexil_store::testdb::fresh_for(tag)
            .await
            .expect("test database");
        App {
            router: vexil_admin::router(pool.clone(), cfg()),
            pool,
            _guard: guard,
        }
    }

    pub async fn call(
        &self,
        method: Method,
        path: &str,
        cred: &Cred,
        body: Option<Value>,
        extra: &[(&str, &str)],
    ) -> Resp {
        let uri = if path.starts_with("/admin") {
            path.to_owned()
        } else {
            format!("/admin/api/v1{path}")
        };
        let mut b = Request::builder()
            .method(method)
            .uri(uri)
            .header("user-agent", "vexil-tests");
        match cred {
            Cred::None => {}
            Cred::Session { sid, csrf } => {
                b = b
                    .header(
                        header::COOKIE,
                        format!("vexil_session={sid}; vexil_csrf={csrf}"),
                    )
                    .header("x-vexil-csrf", csrf.as_str());
            }
            Cred::Token(t) => b = b.header(header::AUTHORIZATION, format!("Bearer {t}")),
        }
        for (k, v) in extra {
            b = b.header(*k, *v);
        }
        let req = match body {
            Some(v) => b
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(v.to_string()))
                .unwrap(),
            None => b.body(Body::empty()).unwrap(),
        };
        let resp = self.router.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let headers = resp.headers().clone();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        let body = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes)
                .unwrap_or(Value::String(String::from_utf8_lossy(&bytes).into()))
        };
        Resp {
            status,
            headers,
            body,
        }
    }

    pub async fn get(&self, path: &str, c: &Cred) -> Resp {
        self.call(Method::GET, path, c, None, &[]).await
    }
    pub async fn post(&self, path: &str, c: &Cred, body: Value) -> Resp {
        self.call(Method::POST, path, c, Some(body), &[]).await
    }
    pub async fn put(&self, path: &str, c: &Cred, body: Value, if_match: Option<&str>) -> Resp {
        let h: Vec<(&str, &str)> = if_match.map(|v| vec![("if-match", v)]).unwrap_or_default();
        self.call(Method::PUT, path, c, Some(body), &h).await
    }
    pub async fn patch(&self, path: &str, c: &Cred, body: Value, if_match: Option<&str>) -> Resp {
        let h: Vec<(&str, &str)> = if_match.map(|v| vec![("if-match", v)]).unwrap_or_default();
        self.call(Method::PATCH, path, c, Some(body), &h).await
    }
    pub async fn delete(&self, path: &str, c: &Cred, if_match: Option<&str>) -> Resp {
        let h: Vec<(&str, &str)> = if_match.map(|v| vec![("if-match", v)]).unwrap_or_default();
        self.call(Method::DELETE, path, c, None, &h).await
    }

    /// Creates the first owner via the bootstrap link and signs in.
    pub async fn owner(&self) -> Cred {
        let link = vexil_admin::bootstrap::create_owner_invite(
            &self.pool,
            "owner@example.com",
            std::time::Duration::from_secs(3600),
        )
        .await
        .unwrap();
        let token = link.trim_start_matches("/invite/");
        let r = self
            .post(
                &format!("/invites/{token}/accept"),
                &Cred::None,
                json!({ "name": "Owner", "password": "correct horse battery staple" }),
            )
            .await;
        r.ok(200);
        session_from(&r.headers)
    }

    pub async fn login(&self, email: &str, password: &str) -> Resp {
        self.post(
            "/auth/login",
            &Cred::None,
            json!({ "email": email, "password": password }),
        )
        .await
    }

    /// Invites a person (as `by`) and signs them in.
    pub async fn person(&self, by: &Cred, email: &str, org_role: &str, grants: Value) -> Cred {
        let inv = self
            .post(
                "/invites",
                by,
                json!({ "email": email, "org_role": org_role, "grants": grants }),
            )
            .await;
        let token = inv.ok(201)["token"].as_str().unwrap().to_owned();
        let r = self
            .post(
                &format!("/invites/{token}/accept"),
                &Cred::None,
                json!({ "name": email, "password": "correct horse battery staple" }),
            )
            .await;
        r.ok(200);
        session_from(&r.headers)
    }

    /// A service account with bindings and a token (`max_role`, all envs of the given projects).
    pub async fn agent(
        &self,
        owner: &Cred,
        name: &str,
        org_role: &str,
        bindings: &[(&str, Option<&str>, &str)],
        max_role: &str,
        access: &str,
        projects: Value,
    ) -> Cred {
        let sa = self
            .post(
                "/service-accounts",
                owner,
                json!({ "name": name, "org_role": org_role }),
            )
            .await;
        let id = sa.ok(201)["id"].as_i64().unwrap();
        for (p, e, role) in bindings {
            let path = match e {
                Some(e) => format!("/projects/{p}/environments/{e}/role-bindings/{id}"),
                None => format!("/projects/{p}/role-bindings/{id}"),
            };
            self.put(&path, owner, json!({ "role": role }), None)
                .await
                .ok(200);
        }
        let exp = (chrono::Utc::now() + chrono::Duration::days(30)).to_rfc3339();
        let t = self
            .post("/tokens", owner, json!({ "name": name, "kind": "service", "owner_user_id": id, "expires_at": exp,
                "scope": { "access": access, "max_role": max_role, "projects": projects, "environments": null, "org": "none" } }))
            .await;
        Cred::Token(t.ok(201)["token"].as_str().unwrap().to_owned())
    }

    /// Project `site` with `dev` and protected `prod`, a segment and a percent flag.
    pub async fn seed(&self, owner: &Cred) {
        self.post(
            "/projects",
            owner,
            json!({ "slug": "site", "name": "Site" }),
        )
        .await
        .ok(201);
        self.post(
            "/projects/site/environments",
            owner,
            json!({ "slug": "dev", "name": "Dev" }),
        )
        .await
        .ok(201);
        self.post(
            "/projects/site/environments",
            owner,
            json!({ "slug": "prod", "name": "Prod", "protected": true }),
        )
        .await
        .ok(201);
        self.post("/projects/site/segments", owner, json!({ "name": "brand-a", "rules": { "type": "ALL", "rules": [
            { "type": "ANY", "conditions": [{ "trait": "brand", "operator": "EQUAL", "value": "a" }] }] } })).await.ok(201);
        self.post(
            "/projects/site/features",
            owner,
            json!({ "name": "checkout_ab", "value_kind": "percent", "description": "A/B",
            "initial_states": { "dev": { "enabled": true, "value": 50 } } }),
        )
        .await
        .ok(201);
    }

    pub async fn audit_count(&self, action: &str) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM audit_event WHERE action = $1")
            .bind(action)
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }
}

pub fn session_from(h: &HeaderMap) -> Cred {
    let mut sid = String::new();
    let mut csrf = String::new();
    for v in h.get_all(header::SET_COOKIE) {
        let v = v.to_str().unwrap();
        let kv = v.split(';').next().unwrap();
        if let Some(x) = kv.strip_prefix("vexil_session=") {
            sid = x.to_owned();
        }
        if let Some(x) = kv.strip_prefix("vexil_csrf=") {
            csrf = x.to_owned();
        }
    }
    assert!(!sid.is_empty(), "no session cookie in {h:?}");
    Cred::Session { sid, csrf }
}
