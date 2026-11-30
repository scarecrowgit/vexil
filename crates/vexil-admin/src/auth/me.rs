//! `/me`: the current principal, effective permissions, password, TOTP and sessions (05 §4).

use std::collections::BTreeMap;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;

use super::login::{audit_auth, me_json, totp, validate_password, verify_second_factor};
use super::{Auth, Credential, load_user};
use crate::crypto;
use crate::error::{ApiError, ApiResult};
use crate::http::{Body, check_version, if_match, json_etag, no_content};
use crate::model;
use crate::state::AppState;

fn require_session(auth: &Auth) -> ApiResult<()> {
    if auth.is_token() {
        return Err(ApiError::forbidden_msg(
            "this endpoint needs a signed-in user, not a token",
        ));
    }
    Ok(())
}

pub async fn get_me(State(state): State<AppState>, auth: Auth) -> ApiResult<Response> {
    let body = me_json(&state, &auth).await?;
    Ok(json_etag(
        axum::http::StatusCode::OK,
        &body,
        auth.user.version,
    ))
}

#[derive(Deserialize)]
pub struct PatchMe {
    pub name: String,
}

pub async fn patch_me(
    State(state): State<AppState>,
    auth: Auth,
    headers: HeaderMap,
    Body(b): Body<PatchMe>,
) -> ApiResult<Response> {
    require_session(&auth)?;
    let expected = if_match(&headers)?;
    let name = b.name.trim();
    if name.is_empty() || name.chars().count() > 200 {
        return Err(ApiError::validation_at("/name", "1..200 characters"));
    }
    let mut tx = state.pool.begin().await?;
    let cur: i64 = sqlx::query_scalar("SELECT version FROM app_user WHERE id = $1 FOR UPDATE")
        .bind(auth.user.id)
        .fetch_one(&mut *tx)
        .await?;
    check_version(expected, cur, "user", || auth.user.user_ref())?;
    sqlx::query("UPDATE app_user SET name = $2, version = version + 1 WHERE id = $1")
        .bind(auth.user.id)
        .bind(name)
        .execute(&mut *tx)
        .await?;
    audit_auth(
        &mut tx,
        &auth.user,
        &auth.meta,
        "member.update",
        Some(json!({ "name": name })),
    )
    .await?;
    tx.commit().await?;
    let u = load_user(&state.pool, auth.user.id)
        .await?
        .ok_or_else(|| ApiError::not_found("user"))?;
    let auth = Auth { user: u, ..auth };
    let body = me_json(&state, &auth).await?;
    Ok(json_etag(
        axum::http::StatusCode::OK,
        &body,
        auth.user.version,
    ))
}

#[derive(Deserialize)]
pub struct PermQuery {
    pub project: Option<String>,
}

/// Effective roles and permissions (05 §4). For tokens: scope ∩ owner's current rights.
pub async fn permissions(
    State(state): State<AppState>,
    auth: Auth,
    Query(q): Query<PermQuery>,
) -> ApiResult<Json<Value>> {
    let rows = match &q.project {
        Some(slug) => {
            sqlx::query(sql!(
                "SELECT {} FROM project WHERE slug = $1",
                model::PROJECT_COLS
            ))
            .bind(slug)
            .fetch_all(&state.pool)
            .await?
        }
        None => {
            sqlx::query(sql!(
                "SELECT {} FROM project ORDER BY slug",
                model::PROJECT_COLS
            ))
            .fetch_all(&state.pool)
            .await?
        }
    };
    let mut projects = BTreeMap::new();
    for r in rows {
        let p = model::project_from(&r);
        let Some(role) = auth.authz.project_role(p.id) else {
            continue;
        };
        let envs = sqlx::query(
            "SELECT id, slug FROM environment WHERE project_id = $1 ORDER BY sort_order, id",
        )
        .bind(p.id)
        .fetch_all(&state.pool)
        .await?;
        let mut env_map = BTreeMap::new();
        for e in envs {
            let eid: i64 = e.get("id");
            if let Some(er) = auth.authz.env_role(p.id, eid) {
                env_map.insert(
                    e.get::<String, _>("slug"),
                    json!({ "role": er, "permissions": auth.authz.env_perms(p.id, eid) }),
                );
            }
        }
        projects.insert(p.slug.clone(), json!({ "role": role, "project": auth.authz.project_perms(p.id), "environments": env_map }));
    }
    if q.project.is_some() && projects.is_empty() {
        return Err(ApiError::not_found(format!(
            "project {}",
            q.project.unwrap_or_default()
        )));
    }
    Ok(Json(
        json!({ "org_role": auth.user.org_role, "org": auth.authz.org_perms(), "projects": projects }),
    ))
}

#[derive(Deserialize)]
pub struct PasswordBody {
    pub current_password: String,
    pub new_password: String,
}

pub async fn change_password(
    State(state): State<AppState>,
    auth: Auth,
    Body(b): Body<PasswordBody>,
) -> ApiResult<Response> {
    require_session(&auth)?;
    let mut tx = state.pool.begin().await?;
    let hash: Option<String> =
        sqlx::query_scalar("SELECT password_hash FROM app_user WHERE id = $1 FOR UPDATE")
            .bind(auth.user.id)
            .fetch_one(&mut *tx)
            .await?;
    if !hash
        .as_deref()
        .is_some_and(|h| crypto::verify_password(&b.current_password, h))
    {
        return Err(ApiError::validation_at(
            "/current_password",
            "wrong password",
        ));
    }
    validate_password(&b.new_password)?;
    sqlx::query("UPDATE app_user SET password_hash = $2, version = version + 1 WHERE id = $1")
        .bind(auth.user.id)
        .bind(crypto::hash_password(&b.new_password)?)
        .execute(&mut *tx)
        .await?;
    if let Credential::Session { id_hash, .. } = &auth.cred {
        sqlx::query("DELETE FROM user_session WHERE user_id = $1 AND id_hash <> $2")
            .bind(auth.user.id)
            .bind(id_hash)
            .execute(&mut *tx)
            .await?;
    }
    audit_auth(
        &mut tx,
        &auth.user,
        &auth.meta,
        "member.update",
        Some(json!({ "password_changed": true })),
    )
    .await?;
    tx.commit().await?;
    Ok(no_content())
}

/// Starts TOTP enrolment: secret + otpauth URI + 10 recovery codes, shown once.
pub async fn totp_enroll(State(state): State<AppState>, auth: Auth) -> ApiResult<Response> {
    require_session(&auth)?;
    if auth.user.totp_enabled {
        return Err(ApiError::invalid_state(
            "two-factor authentication is already on; turn it off first",
        ));
    }
    let secret: [u8; 20] = crypto::random_bytes();
    let t = totp(secret.to_vec(), auth.user.email.clone().unwrap_or_default())?;
    let uri = t
        .to_url()
        .map_err(|e| ApiError::internal(format!("otpauth: {e}")))?;
    let base32 = t.secret().to_base32();
    let codes: Vec<String> = (0..10)
        .map(|_| {
            let c = crypto::random_base62(10).to_ascii_lowercase();
            format!("{}-{}", &c[..5], &c[5..])
        })
        .collect();
    let mut tx = state.pool.begin().await?;
    sqlx::query("UPDATE app_user SET totp_secret_enc = $2, totp_enabled_at = NULL, totp_last_step = NULL WHERE id = $1")
        .bind(auth.user.id)
        .bind(crypto::encrypt(&state.cfg.secret_key, &secret))
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM user_recovery_code WHERE user_id = $1")
        .bind(auth.user.id)
        .execute(&mut *tx)
        .await?;
    for c in &codes {
        let norm: String = c.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
        sqlx::query("INSERT INTO user_recovery_code (user_id, code_hash) VALUES ($1, $2)")
            .bind(auth.user.id)
            .bind(crypto::sha256(norm.as_bytes()).as_slice())
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(
        Json(json!({ "secret": base32, "otpauth_uri": uri, "recovery_codes": codes }))
            .into_response(),
    )
}

#[derive(Deserialize)]
pub struct CodeBody {
    #[serde(default)]
    pub code: Option<String>,
    #[serde(default)]
    pub password: Option<String>,
}

pub async fn totp_confirm(
    State(state): State<AppState>,
    auth: Auth,
    Body(b): Body<CodeBody>,
) -> ApiResult<Response> {
    require_session(&auth)?;
    let mut tx = state.pool.begin().await?;
    let pending: bool = sqlx::query_scalar(
        "SELECT totp_secret_enc IS NOT NULL AND totp_enabled_at IS NULL FROM app_user WHERE id = $1 FOR UPDATE",
    )
    .bind(auth.user.id)
    .fetch_one(&mut *tx)
    .await?;
    if !pending {
        return Err(ApiError::invalid_state(
            "no TOTP enrolment in progress (POST /me/totp first)",
        ));
    }
    let code = b.code.unwrap_or_default();
    if code.len() != 6 || !verify_second_factor(&mut tx, &state.cfg, auth.user.id, &code).await? {
        return Err(ApiError::validation_at("/code", "wrong code"));
    }
    sqlx::query("UPDATE app_user SET totp_enabled_at = now(), version = version + 1 WHERE id = $1")
        .bind(auth.user.id)
        .execute(&mut *tx)
        .await?;
    audit_auth(&mut tx, &auth.user, &auth.meta, "auth.totp_enable", None).await?;
    tx.commit().await?;
    Ok(no_content())
}

pub async fn totp_disable(
    State(state): State<AppState>,
    auth: Auth,
    Body(b): Body<CodeBody>,
) -> ApiResult<Response> {
    require_session(&auth)?;
    let mut tx = state.pool.begin().await?;
    let required: bool = sqlx::query_scalar("SELECT require_2fa FROM organisation")
        .fetch_one(&mut *tx)
        .await?;
    if required {
        return Err(ApiError::invalid_state(
            "the organisation requires two-factor authentication",
        ));
    }
    let ok = match (&b.code, &b.password) {
        (Some(c), _) => verify_second_factor(&mut tx, &state.cfg, auth.user.id, c).await?,
        (None, Some(p)) => {
            let h: Option<String> =
                sqlx::query_scalar("SELECT password_hash FROM app_user WHERE id = $1")
                    .bind(auth.user.id)
                    .fetch_one(&mut *tx)
                    .await?;
            h.as_deref().is_some_and(|h| crypto::verify_password(p, h))
        }
        _ => false,
    };
    if !ok {
        return Err(ApiError::validation("send a current code or your password"));
    }
    sqlx::query("UPDATE app_user SET totp_secret_enc = NULL, totp_enabled_at = NULL, totp_last_step = NULL, version = version + 1 WHERE id = $1")
        .bind(auth.user.id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM user_recovery_code WHERE user_id = $1")
        .bind(auth.user.id)
        .execute(&mut *tx)
        .await?;
    audit_auth(&mut tx, &auth.user, &auth.meta, "auth.totp_disable", None).await?;
    tx.commit().await?;
    Ok(no_content())
}

pub async fn sessions(State(state): State<AppState>, auth: Auth) -> ApiResult<Json<Value>> {
    require_session(&auth)?;
    let current = match &auth.cred {
        Credential::Session { id_hash, .. } => hex::encode(id_hash),
        _ => String::new(),
    };
    let rows = sqlx::query(
        "SELECT encode(id_hash, 'hex') AS h, created_at, last_seen_at, expires_at, host(ip) AS ip, user_agent
           FROM user_session WHERE user_id = $1 AND mfa_passed AND expires_at > now() ORDER BY last_seen_at DESC",
    )
    .bind(auth.user.id)
    .fetch_all(&state.pool)
    .await?;
    let items: Vec<Value> = rows
        .iter()
        .map(|r| {
            let h: String = r.get("h");
            json!({
                "id": &h[..16], "created_at": r.get::<DateTime<Utc>, _>("created_at"),
                "last_seen_at": r.get::<DateTime<Utc>, _>("last_seen_at"), "expires_at": r.get::<DateTime<Utc>, _>("expires_at"),
                "ip": r.get::<Option<String>, _>("ip"), "user_agent": r.get::<Option<String>, _>("user_agent"),
                "current": h == current,
            })
        })
        .collect();
    Ok(Json(json!({ "items": items, "next_cursor": null })))
}

pub async fn delete_session(
    State(state): State<AppState>,
    auth: Auth,
    Path(id): Path<String>,
) -> ApiResult<Response> {
    require_session(&auth)?;
    if id.len() != 16 || !id.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err(ApiError::not_found("session"));
    }
    let n = sqlx::query(
        "DELETE FROM user_session WHERE user_id = $1 AND encode(id_hash, 'hex') LIKE $2 || '%'",
    )
    .bind(auth.user.id)
    .bind(id.to_ascii_lowercase())
    .execute(&state.pool)
    .await?;
    if n.rows_affected() == 0 {
        return Err(ApiError::not_found("session"));
    }
    Ok(no_content())
}
