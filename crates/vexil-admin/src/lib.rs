//! Vexil Admin API (`/admin/api/v1`): the only write path, used by people, the UI and agents.
//! See docs/design/05-admin-api.md, 06-rbac-security.md and docs/dev/crates.md.

/// `format!` for SQL built only from compile-time column lists and validated identifiers (never
/// raw user input).
#[macro_export]
macro_rules! sql {
    ($($t:tt)*) => { sqlx::AssertSqlSafe(format!($($t)*)) };
}

pub mod api;
pub mod audit;
pub mod auth;
pub mod crypto;
pub mod error;
pub mod http;
pub mod maintenance;
pub mod model;
pub mod ops;
pub mod rbac;
pub mod state;
pub mod validate;

use std::sync::OnceLock;

use axum::Router;
use axum::http::{HeaderName, HeaderValue, header};
use axum::response::IntoResponse;
use serde_json::Value;
use sqlx::PgPool;
use tower_http::limit::RequestBodyLimitLayer;
use tower_http::request_id::{MakeRequestUuid, PropagateRequestIdLayer, SetRequestIdLayer};
use tower_http::set_header::SetResponseHeaderLayer;
use utoipa_scalar::{Scalar, Servable};

pub use api::export::{export_project, import_project};
pub use api::tokens::create_service_token;
pub use error::{ApiError, ApiResult};
pub use state::{AdminConfig, AppState, OidcKind, OidcProvider};

/// The committed contract (`openapi/admin.yaml`), embedded at build time.
const ADMIN_YAML: &str = include_str!("../../../openapi/admin.yaml");

/// The Admin API contract as JSON (served at `/admin/openapi.json`).
pub fn openapi_json() -> &'static Value {
    static SPEC: OnceLock<Value> = OnceLock::new();
    SPEC.get_or_init(|| {
        let mut v: Value =
            serde_norway::from_str(ADMIN_YAML).expect("openapi/admin.yaml is valid YAML");
        v["servers"] = serde_json::json!([{ "url": "/admin/api/v1" }]);
        v
    })
}

/// The Admin API contract as a `utoipa` document. OpenAPI 3.1 constructs that `utoipa`'s typed
/// model does not cover (`const`, `propertyNames`, untyped schemas, implicit `required: false`)
/// are normalised first; `/admin/openapi.json` serves the contract verbatim.
pub fn openapi() -> utoipa::openapi::OpenApi {
    let mut v = openapi_json().clone();
    normalise(&mut v, false);
    serde_json::from_value(v)
        .expect("openapi/admin.yaml deserialises into utoipa::openapi::OpenApi")
}

fn normalise(v: &mut Value, schema_pos: bool) {
    match v {
        Value::Object(m) => {
            m.remove("propertyNames");
            if let Some(c) = m.remove("const") {
                m.insert("enum".into(), Value::Array(vec![c]));
                m.entry("type").or_insert(Value::String("string".into()));
            }
            if m.contains_key("in") && m.contains_key("name") && !m.contains_key("required") {
                m.insert("required".into(), Value::Bool(false));
            }
            if schema_pos
                && !["type", "$ref", "oneOf", "allOf", "anyOf"]
                    .iter()
                    .any(|k| m.contains_key(*k))
            {
                m.insert(
                    "type".into(),
                    serde_json::json!([
                        "string", "integer", "number", "boolean", "object", "array", "null"
                    ]),
                );
            }
            for (k, child) in m.iter_mut() {
                match k.as_str() {
                    "schema" | "items" => normalise(child, child.is_object()),
                    "additionalProperties" => normalise(child, child.is_object()),
                    "properties" | "schemas" => {
                        if let Value::Object(props) = child {
                            for p in props.values_mut() {
                                normalise(p, true);
                            }
                        }
                    }
                    "oneOf" | "allOf" | "anyOf" => {
                        if let Value::Array(a) = child {
                            for x in a {
                                normalise(x, true);
                            }
                        }
                    }
                    _ => normalise(child, false),
                }
            }
        }
        Value::Array(a) => a.iter_mut().for_each(|x| normalise(x, false)),
        _ => {}
    }
}

/// Mounts `/admin/api/v1/*`, `/admin/openapi.json` and `/admin/docs`.
pub fn router(pool: PgPool, cfg: AdminConfig) -> Router {
    let state = AppState::new(pool, cfg);
    let request_id = HeaderName::from_static("x-request-id");
    Router::new()
        .nest(
            "/admin/api/v1",
            api::routes()
                .route_layer(axum::middleware::from_fn(http::access_log))
                .fallback(not_found),
        )
        .route(
            "/admin/openapi.json",
            axum::routing::get(|| async { axum::Json(openapi_json().clone()) }),
        )
        .merge(Scalar::with_url("/admin/docs", openapi_json().clone()))
        .with_state(state)
        .layer(RequestBodyLimitLayer::new(1024 * 1024))
        .layer(SetResponseHeaderLayer::if_not_present(
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        ))
        .layer(SetResponseHeaderLayer::if_not_present(
            header::REFERRER_POLICY,
            HeaderValue::from_static("same-origin"),
        ))
        .layer(SetResponseHeaderLayer::if_not_present(
            header::X_FRAME_OPTIONS,
            HeaderValue::from_static("DENY"),
        ))
        .layer(SetResponseHeaderLayer::if_not_present(
            header::CACHE_CONTROL,
            HeaderValue::from_static("no-store"),
        ))
        .layer(PropagateRequestIdLayer::new(request_id.clone()))
        .layer(SetRequestIdLayer::new(request_id, MakeRequestUuid))
}

async fn not_found(method: axum::http::Method) -> impl IntoResponse {
    tracing::info!(
        listener = "admin",
        route = "unmatched",
        method = method.as_str(),
        status = 404u16,
        "request"
    );
    ApiError::not_found("route")
}

/// First-run helpers for the CLI.
pub mod bootstrap {
    use std::time::Duration;

    use sqlx::PgPool;

    use crate::audit::{self, Actor, Extra, Obj};
    use crate::crypto;

    /// Creates the first owner (without a password) and a setup invite; returns `/invite/<token>`.
    /// Fails if a user with that e-mail already has a password.
    pub async fn create_owner_invite(
        pool: &PgPool,
        email: &str,
        ttl: Duration,
    ) -> anyhow::Result<String> {
        let email = email.trim().to_lowercase();
        anyhow::ensure!(email.contains('@'), "not an e-mail address: {email}");
        let mut tx = pool.begin().await?;
        let existing: Option<(i64, bool)> =
            sqlx::query_as("SELECT id, password_hash IS NOT NULL FROM app_user WHERE email = $1")
                .bind(&email)
                .fetch_optional(&mut *tx)
                .await?;
        let user_id = match existing {
            Some((_, true)) => anyhow::bail!("{email} already has a password; sign in instead"),
            Some((id, false)) => {
                sqlx::query("UPDATE app_user SET org_role = 'owner', disabled_at = NULL WHERE id = $1").bind(id).execute(&mut *tx).await?;
                id
            }
            None => sqlx::query_scalar("INSERT INTO app_user (kind, email, name, org_role) VALUES ('human', $1, $2, 'owner') RETURNING id")
                .bind(&email)
                .bind(email.split('@').next().unwrap_or("owner"))
                .fetch_one(&mut *tx)
                .await?,
        };
        let (token, hash) = crypto::new_opaque();
        sqlx::query(
            "INSERT INTO invite (token_hash, email, org_role, expires_at) VALUES ($1, $2, 'admin', now() + make_interval(secs => $3))",
        )
        .bind(hash.as_slice())
        .bind(&email)
        .bind(ttl.as_secs_f64())
        .execute(&mut *tx)
        .await?;
        let actor = Actor {
            kind: "system",
            user_id: None,
            token_id: None,
            label: "vexil bootstrap".into(),
            meta: Default::default(),
        };
        let obj = Obj {
            kind: "member",
            id: Some(user_id),
            name: Some(email.clone()),
            ..Default::default()
        };
        audit::record(
            &mut tx,
            &actor,
            "invite.create",
            &obj,
            None,
            Some(serde_json::json!({ "email": email, "org_role": "owner", "bootstrap": true })),
            &Extra::default(),
        )
        .await
        .map_err(|e| anyhow::anyhow!("{e}"))?;
        tx.commit().await?;
        Ok(format!("/invite/{token}"))
    }
}

/// Token helpers for the CLI.
pub mod tokens {
    pub use crate::api::tokens::create_service_token;
    pub use crate::rbac::{Access, OrgScope, Role, TokenScope};
}
