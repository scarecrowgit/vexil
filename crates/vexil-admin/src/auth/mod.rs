//! Authentication: session cookies and API tokens → [`Auth`] (06 §5, §8, §9).

pub mod login;
pub mod me;
pub mod oidc;

use std::collections::HashMap;

use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use axum::http::{Method, header};
use axum_extra::extract::cookie::{Cookie, CookieJar, SameSite};
use chrono::{DateTime, Utc};
use sqlx::{PgPool, Row};

use crate::audit::Actor;
use crate::crypto;
use crate::error::ApiError;
use crate::http::{RequestMeta, meta_from_parts};
use crate::rbac::{Authz, OrgRole, Role, TokenAuthz, TokenScope};
use crate::state::{AdminConfig, AppState};

pub const SESSION_COOKIE: &str = "vexil_session";
pub const CSRF_COOKIE: &str = "vexil_csrf";
pub const CSRF_HEADER: &str = "x-vexil-csrf";

#[derive(Clone, Debug)]
pub struct UserRow {
    pub id: i64,
    pub kind: String,
    pub email: Option<String>,
    pub name: String,
    pub org_role: OrgRole,
    pub disabled: bool,
    pub totp_enabled: bool,
    pub version: i64,
}

impl UserRow {
    pub fn label(&self) -> String {
        match &self.email {
            Some(e) => format!("{} <{}>", self.name, e),
            None => format!("{} (service account)", self.name),
        }
    }
    pub fn user_ref(&self) -> serde_json::Value {
        serde_json::json!({ "id": self.id, "email": self.email, "name": self.name })
    }
}

pub const USER_COLS: &str = "id, kind, email, name, org_role, disabled_at IS NOT NULL AS disabled, \
                             totp_enabled_at IS NOT NULL AS totp_enabled, version";

pub fn user_from_row(r: &sqlx::postgres::PgRow) -> UserRow {
    UserRow {
        id: r.get("id"),
        kind: r.get("kind"),
        email: r.get("email"),
        name: r.get("name"),
        org_role: OrgRole::parse(r.get::<&str, _>("org_role")).unwrap_or(OrgRole::Viewer),
        disabled: r.get("disabled"),
        totp_enabled: r.get("totp_enabled"),
        version: r.get("version"),
    }
}

pub async fn load_user(pool: &PgPool, id: i64) -> Result<Option<UserRow>, ApiError> {
    let row = sqlx::query(sql!("SELECT {USER_COLS} FROM app_user WHERE id = $1"))
        .bind(id)
        .fetch_optional(pool)
        .await?;
    Ok(row.as_ref().map(user_from_row))
}

#[derive(Clone, Debug)]
pub enum Credential {
    Session {
        id_hash: Vec<u8>,
        expires_at: DateTime<Utc>,
    },
    Token {
        id: i64,
        name: String,
        prefix: String,
        kind: String,
        scope: TokenScope,
    },
}

/// An authenticated principal plus its resolved permissions and request metadata.
#[derive(Clone, Debug)]
pub struct Auth {
    /// The human, the service account, or the token's owner.
    pub user: UserRow,
    pub cred: Credential,
    pub authz: Authz,
    pub meta: RequestMeta,
}

impl Auth {
    pub fn token_id(&self) -> Option<i64> {
        match &self.cred {
            Credential::Token { id, .. } => Some(*id),
            Credential::Session { .. } => None,
        }
    }

    pub fn is_token(&self) -> bool {
        self.token_id().is_some()
    }

    pub fn actor(&self) -> Actor {
        match &self.cred {
            Credential::Session { .. } => Actor {
                kind: "user",
                user_id: Some(self.user.id),
                token_id: None,
                label: self.user.label(),
                meta: self.meta.clone(),
            },
            Credential::Token {
                id, name, prefix, ..
            } => Actor {
                kind: "token",
                user_id: Some(self.user.id),
                token_id: Some(*id),
                label: format!("token {name} (vx_t_{prefix})"),
                meta: self.meta.clone(),
            },
        }
    }

    /// JSON actor reference used in `updated_by` fields.
    pub fn actor_ref(&self) -> serde_json::Value {
        match &self.cred {
            Credential::Session { .. } => {
                serde_json::json!({ "kind": "user", "id": self.user.id, "name": self.user.name })
            }
            Credential::Token { id, name, .. } => {
                serde_json::json!({ "kind": "token", "id": id, "name": name })
            }
        }
    }
}

/// Loads role bindings (and token env→project map) into an [`Authz`].
pub async fn build_authz(
    pool: &PgPool,
    user: &UserRow,
    scope: Option<&TokenScope>,
) -> Result<Authz, ApiError> {
    let rows =
        sqlx::query("SELECT project_id, environment_id, role FROM role_binding WHERE user_id = $1")
            .bind(user.id)
            .fetch_all(pool)
            .await?;
    let mut bindings = HashMap::new();
    for r in rows {
        if let Some(role) = Role::parse(r.get::<&str, _>("role")) {
            bindings.insert(
                (
                    r.get::<i64, _>("project_id"),
                    r.get::<Option<i64>, _>("environment_id"),
                ),
                role,
            );
        }
    }
    let token = match scope {
        None => None,
        Some(s) => {
            let mut env_projects = HashMap::new();
            if let Some(ids) = &s.environment_ids {
                for r in sqlx::query("SELECT id, project_id FROM environment WHERE id = ANY($1)")
                    .bind(ids)
                    .fetch_all(pool)
                    .await?
                {
                    env_projects.insert(r.get::<i64, _>("id"), r.get::<i64, _>("project_id"));
                }
            }
            Some(TokenAuthz {
                scope: s.clone(),
                env_projects,
            })
        }
    };
    Ok(Authz {
        org_role: user.org_role,
        bindings,
        token,
    })
}

impl FromRequestParts<AppState> for Auth {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let meta = meta_from_parts(parts, state);
        if let Some(authz) = parts.headers.get(header::AUTHORIZATION) {
            let v = authz
                .to_str()
                .map_err(|_| ApiError::unauthenticated("malformed Authorization header"))?;
            let tok = v
                .strip_prefix("Bearer ")
                .or_else(|| v.strip_prefix("bearer "))
                .ok_or_else(|| ApiError::unauthenticated("expected Authorization: Bearer vx_t_…"))?
                .trim();
            return token_auth(state, tok, meta).await;
        }
        if parts.headers.contains_key("x-environment-key") {
            return Err(ApiError::unauthenticated(
                "environment keys are not accepted by the Admin API",
            ));
        }
        let jar = CookieJar::from_headers(&parts.headers);
        let Some(sid) = jar.get(SESSION_COOKIE).map(|c| c.value().to_owned()) else {
            return Err(ApiError::unauthenticated("sign in or send a Bearer token"));
        };
        let auth = session_auth(state, &sid, meta).await?;
        if is_unsafe(&parts.method) {
            check_csrf(&state.cfg, parts, &sid)?;
        }
        Ok(auth)
    }
}

pub fn is_unsafe(m: &Method) -> bool {
    !matches!(*m, Method::GET | Method::HEAD | Method::OPTIONS)
}

pub fn csrf_value(cfg: &AdminConfig, session_id: &str) -> String {
    hex::encode(crypto::hmac_sha256(&cfg.secret_key, session_id.as_bytes()))
}

fn check_csrf(cfg: &AdminConfig, parts: &Parts, sid: &str) -> Result<(), ApiError> {
    let header_val = parts
        .headers
        .get(CSRF_HEADER)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if !crypto::ct_eq(header_val.as_bytes(), csrf_value(cfg, sid).as_bytes()) {
        return Err(ApiError::forbidden_msg(
            "missing or invalid X-Vexil-CSRF header",
        ));
    }
    if let Some(origin) = parts
        .headers
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
    {
        let expected = origin_of(&cfg.public_url);
        if origin != "null" && origin_of(origin) != expected {
            return Err(ApiError::forbidden_msg("cross-origin request refused"));
        }
    }
    Ok(())
}

fn origin_of(url: &str) -> String {
    let (scheme, rest) = url.split_once("://").unwrap_or(("", url));
    let host = rest.split('/').next().unwrap_or("");
    format!("{scheme}://{host}").to_ascii_lowercase()
}

async fn token_auth(state: &AppState, tok: &str, meta: RequestMeta) -> Result<Auth, ApiError> {
    let Some(prefix) = crypto::api_token_prefix(tok) else {
        return Err(ApiError::unauthenticated("not a Vexil API token"));
    };
    let row = sqlx::query(
        "SELECT id, owner_user_id, kind, name, secret_hash, scope, expires_at, revoked_at
           FROM api_token WHERE prefix = $1",
    )
    .bind(prefix)
    .fetch_optional(&state.pool)
    .await?;
    let Some(row) = row else {
        return Err(ApiError::unauthenticated("unknown token"));
    };
    let hash: Vec<u8> = row.get("secret_hash");
    if !crypto::ct_eq(&hash, &crypto::sha256(tok.as_bytes())) {
        return Err(ApiError::unauthenticated("unknown token"));
    }
    if row.get::<Option<DateTime<Utc>>, _>("revoked_at").is_some() {
        return Err(ApiError::unauthenticated("token revoked"));
    }
    if row
        .get::<Option<DateTime<Utc>>, _>("expires_at")
        .is_some_and(|e| e <= Utc::now())
    {
        return Err(ApiError::unauthenticated("token expired"));
    }
    let scope: TokenScope = serde_json::from_value(row.get("scope"))
        .map_err(|e| ApiError::internal(format!("bad token scope: {e}")))?;
    let id: i64 = row.get("id");
    let user = load_user(&state.pool, row.get("owner_user_id"))
        .await?
        .ok_or_else(|| ApiError::unauthenticated("token owner missing"))?;
    if user.disabled {
        return Err(ApiError::unauthenticated("token owner is disabled")
            .with("reason", "token_owner_inactive"));
    }
    sqlx::query(
        "UPDATE api_token SET last_used_at = now(), last_used_ip = $2::text::inet
          WHERE id = $1 AND (last_used_at IS NULL OR last_used_at < now() - interval '1 minute')",
    )
    .bind(id)
    .bind(meta.ip.as_deref())
    .execute(&state.pool)
    .await?;
    let authz = build_authz(&state.pool, &user, Some(&scope)).await?;
    Ok(Auth {
        cred: Credential::Token {
            id,
            name: row.get("name"),
            prefix: prefix.to_owned(),
            kind: row.get("kind"),
            scope,
        },
        user,
        authz,
        meta,
    })
}

async fn session_auth(state: &AppState, sid: &str, meta: RequestMeta) -> Result<Auth, ApiError> {
    let id_hash = crypto::sha256(sid.as_bytes()).to_vec();
    let row = sqlx::query(
        "SELECT s.user_id, s.expires_at, s.mfa_passed,
                (s.last_seen_at + o.session_idle_ttl) > now() AS fresh,
                s.last_seen_at < now() - interval '1 minute' AS touch
           FROM user_session s, organisation o
          WHERE s.id_hash = $1 AND s.expires_at > now()",
    )
    .bind(&id_hash)
    .fetch_optional(&state.pool)
    .await?;
    let Some(row) = row else {
        return Err(ApiError::unauthenticated("session expired"));
    };
    if !row.get::<bool, _>("mfa_passed") {
        return Err(ApiError::unauthenticated("second factor pending"));
    }
    if !row.get::<bool, _>("fresh") {
        sqlx::query("DELETE FROM user_session WHERE id_hash = $1")
            .bind(&id_hash)
            .execute(&state.pool)
            .await?;
        return Err(ApiError::unauthenticated("session expired (idle)"));
    }
    let user = load_user(&state.pool, row.get("user_id"))
        .await?
        .ok_or_else(|| ApiError::unauthenticated("user missing"))?;
    if user.disabled || user.kind != "human" {
        return Err(ApiError::unauthenticated("user disabled"));
    }
    if row.get::<bool, _>("touch") {
        sqlx::query("UPDATE user_session SET last_seen_at = now() WHERE id_hash = $1")
            .bind(&id_hash)
            .execute(&state.pool)
            .await?;
    }
    let authz = build_authz(&state.pool, &user, None).await?;
    Ok(Auth {
        user,
        cred: Credential::Session {
            id_hash,
            expires_at: row.get("expires_at"),
        },
        authz,
        meta,
    })
}

/// Creates a fully signed-in session and returns the cookies to set.
pub async fn create_session(
    state: &AppState,
    user_id: i64,
    meta: &RequestMeta,
) -> Result<(CookieJar, DateTime<Utc>), ApiError> {
    let (sid, hash) = crypto::new_opaque();
    let expires_at: DateTime<Utc> = sqlx::query_scalar(
        "INSERT INTO user_session (id_hash, user_id, mfa_passed, expires_at, ip, user_agent)
         SELECT $1, $2, true, now() + session_absolute_ttl, $3::text::inet, $4 FROM organisation
         RETURNING expires_at",
    )
    .bind(hash.as_slice())
    .bind(user_id)
    .bind(meta.ip.as_deref())
    .bind(meta.user_agent.as_deref())
    .fetch_one(&state.pool)
    .await?;
    sqlx::query("UPDATE app_user SET last_login_at = now(), failed_login_count = 0, locked_until = NULL WHERE id = $1")
        .bind(user_id)
        .execute(&state.pool)
        .await?;
    Ok((session_cookies(&state.cfg, &sid), expires_at))
}

pub fn session_cookies(cfg: &AdminConfig, sid: &str) -> CookieJar {
    let session = Cookie::build((SESSION_COOKIE, sid.to_owned()))
        .http_only(true)
        .secure(cfg.cookie_secure)
        .same_site(SameSite::Strict)
        .path("/")
        .build();
    let csrf = Cookie::build((CSRF_COOKIE, csrf_value(cfg, sid)))
        .http_only(false)
        .secure(cfg.cookie_secure)
        .same_site(SameSite::Strict)
        .path("/")
        .build();
    CookieJar::new().add(session).add(csrf)
}

pub fn clear_cookies() -> CookieJar {
    let mut a = Cookie::from(SESSION_COOKIE);
    a.set_path("/");
    a.make_removal();
    let mut b = Cookie::from(CSRF_COOKIE);
    b.set_path("/");
    b.make_removal();
    CookieJar::new().add(a).add(b)
}
