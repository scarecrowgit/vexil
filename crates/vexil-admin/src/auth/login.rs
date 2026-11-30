//! Sign-in, second factor, sign-out and invite acceptance (05 §4, 06 §8).

use axum::Json;
use axum::extract::{Path, State};
use axum::response::{IntoResponse, Response};
use axum_extra::extract::cookie::CookieJar;
use chrono::Utc;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{PgConnection, Row};

use super::{
    Auth, Credential, USER_COLS, UserRow, clear_cookies, create_session, load_user, user_from_row,
};
use crate::audit::{self, Actor, Extra, Obj};
use crate::crypto;
use crate::error::{ApiError, ApiResult};
use crate::http::{Body, RequestMeta};
use crate::rbac::Role;
use crate::state::{AdminConfig, AppState};

const BAD_CREDENTIALS: &str = "email or password is wrong";

pub fn user_actor(u: &UserRow, meta: &RequestMeta) -> Actor {
    Actor {
        kind: "user",
        user_id: Some(u.id),
        token_id: None,
        label: u.label(),
        meta: meta.clone(),
    }
}

fn user_obj(u: &UserRow) -> Obj {
    Obj {
        kind: "user",
        id: Some(u.id),
        name: Some(u.email.clone().unwrap_or_else(|| u.name.clone())),
        ..Default::default()
    }
}

pub async fn audit_auth(
    conn: &mut PgConnection,
    u: &UserRow,
    meta: &RequestMeta,
    action: &str,
    after: Option<Value>,
) -> ApiResult<()> {
    audit::record(
        conn,
        &user_actor(u, meta),
        action,
        &user_obj(u),
        None,
        after.or(Some(json!({}))),
        &Extra::default(),
    )
    .await?;
    Ok(())
}

pub fn validate_password(p: &str) -> ApiResult<()> {
    let n = p.chars().count();
    if !(12..=256).contains(&n) {
        return Err(ApiError::validation_at(
            "/password",
            "must be 12 to 256 characters",
        ));
    }
    const COMMON: &[&str] = &[
        "123456789012",
        "passwordpassword",
        "qwertyuiopas",
        "password1234",
        "changemechangeme",
    ];
    if COMMON.contains(&p.to_ascii_lowercase().as_str()) {
        return Err(ApiError::validation_at(
            "/password",
            "this password is too common",
        ));
    }
    Ok(())
}

#[derive(Deserialize)]
pub struct LoginBody {
    pub email: String,
    pub password: String,
}

fn throttle(state: &AppState, meta: &RequestMeta) -> ApiResult<()> {
    if let Some(wait) = state.auth_throttle(meta.ip.as_deref().unwrap_or("unknown")) {
        return Err(ApiError::rate_limited(wait));
    }
    Ok(())
}

/// Records a failed attempt and locks the account at the threshold (D12.9).
async fn register_failure(
    conn: &mut PgConnection,
    u: &UserRow,
    meta: &RequestMeta,
    what: &str,
) -> ApiResult<()> {
    let row = sqlx::query(
        "UPDATE app_user u SET
            failed_login_count = CASE WHEN u.failed_login_count + 1 >= o.lockout_threshold THEN 0 ELSE u.failed_login_count + 1 END,
            locked_until = CASE WHEN u.failed_login_count + 1 >= o.lockout_threshold THEN now() + o.lockout_duration ELSE u.locked_until END
           FROM organisation o WHERE u.id = $1
         RETURNING locked_until > now() AS locked",
    )
    .bind(u.id)
    .fetch_one(&mut *conn)
    .await?;
    audit_auth(
        conn,
        u,
        meta,
        "auth.login_failed",
        Some(json!({ "reason": what })),
    )
    .await?;
    if row.get::<Option<bool>, _>("locked") == Some(true) {
        audit_auth(conn, u, meta, "auth.locked", None).await?;
    }
    Ok(())
}

pub async fn me_json(state: &AppState, auth: &Auth) -> ApiResult<Value> {
    let (kind, token, session_expires_at) = match &auth.cred {
        Credential::Session { expires_at, .. } => ("user", Value::Null, Some(*expires_at)),
        Credential::Token { id, .. } => {
            let t = crate::api::tokens::token_json_by_id(&state.pool, *id).await?;
            ("token", t, None)
        }
    };
    Ok(json!({
        "kind": kind, "user": auth.user.user_ref(), "token": token, "org_role": auth.user.org_role,
        "totp_enabled": auth.user.totp_enabled, "session_expires_at": session_expires_at,
        "version": auth.user.version,
    }))
}

async fn signed_in(state: &AppState, u: &UserRow, meta: &RequestMeta) -> ApiResult<Response> {
    let (jar, expires_at) = create_session(state, u.id, meta).await?;
    let mut conn = state.pool.acquire().await?;
    audit_auth(&mut conn, u, meta, "auth.login", None).await?;
    let require_2fa: bool = sqlx::query_scalar("SELECT require_2fa FROM organisation")
        .fetch_one(&mut *conn)
        .await?;
    let me = json!({
        "kind": "user", "user": u.user_ref(), "org_role": u.org_role, "totp_enabled": u.totp_enabled,
        "session_expires_at": expires_at, "version": u.version,
    });
    let body = json!({ "status": "ok", "me": me, "totp_enrolment_required": require_2fa && !u.totp_enabled });
    Ok((jar, Json(body)).into_response())
}

pub async fn login(
    State(state): State<AppState>,
    meta: RequestMeta,
    Body(b): Body<LoginBody>,
) -> ApiResult<Response> {
    throttle(&state, &meta)?;
    let mut conn = state.pool.acquire().await?;
    let email = b.email.trim().to_lowercase();
    let row = sqlx::query(sql!(
        "SELECT {USER_COLS}, password_hash, locked_until > now() AS locked FROM app_user WHERE email = $1 AND kind = 'human'"
    ))
    .bind(&email)
    .fetch_optional(&mut *conn)
    .await?;
    let Some(row) = row else {
        crypto::dummy_verify(&b.password);
        return Err(ApiError::unauthenticated(BAD_CREDENTIALS));
    };
    let u = user_from_row(&row);
    let hash: Option<String> = row.get("password_hash");
    let ok = hash
        .as_deref()
        .is_some_and(|h| crypto::verify_password(&b.password, h));
    if hash.is_none() {
        crypto::dummy_verify(&b.password);
    }
    if row.get::<Option<bool>, _>("locked") == Some(true) {
        audit_auth(
            &mut conn,
            &u,
            &meta,
            "auth.login_failed",
            Some(json!({ "reason": "locked" })),
        )
        .await?;
        return Err(ApiError::unauthenticated(BAD_CREDENTIALS));
    }
    if !ok {
        register_failure(&mut conn, &u, &meta, "password").await?;
        return Err(ApiError::unauthenticated(BAD_CREDENTIALS));
    }
    if u.disabled {
        return Err(ApiError::unauthenticated(BAD_CREDENTIALS));
    }
    let allow_password: bool = sqlx::query_scalar("SELECT allow_password_login FROM organisation")
        .fetch_one(&mut *conn)
        .await?;
    if !allow_password && u.org_role != crate::rbac::OrgRole::Owner {
        return Err(ApiError::forbidden_msg(
            "password sign-in is disabled; use single sign-on",
        ));
    }
    if u.totp_enabled {
        let (challenge, hash) = crypto::new_opaque();
        sqlx::query(
            "INSERT INTO user_session (id_hash, user_id, mfa_passed, expires_at, ip, user_agent)
             VALUES ($1, $2, false, now() + interval '5 minutes', $3::text::inet, $4)",
        )
        .bind(hash.as_slice())
        .bind(u.id)
        .bind(meta.ip.as_deref())
        .bind(meta.user_agent.as_deref())
        .execute(&mut *conn)
        .await?;
        return Ok(
            Json(json!({ "status": "totp_required", "challenge": challenge })).into_response(),
        );
    }
    drop(conn);
    signed_in(&state, &u, &meta).await
}

#[derive(Deserialize)]
pub struct TotpLoginBody {
    pub challenge: String,
    pub code: String,
}

/// Verifies a TOTP code (no replay) or consumes a recovery code. Returns false on mismatch.
pub async fn verify_second_factor(
    conn: &mut PgConnection,
    cfg: &AdminConfig,
    user_id: i64,
    code: &str,
) -> ApiResult<bool> {
    let code = code.trim();
    let row =
        sqlx::query("SELECT totp_secret_enc, totp_last_step, email FROM app_user WHERE id = $1")
            .bind(user_id)
            .fetch_one(&mut *conn)
            .await?;
    let Some(enc) = row.get::<Option<Vec<u8>>, _>("totp_secret_enc") else {
        return Ok(false);
    };
    if code.len() == 6 && code.bytes().all(|c| c.is_ascii_digit()) {
        let secret = crypto::decrypt(&cfg.secret_key, &enc)
            .ok_or_else(|| ApiError::internal("cannot decrypt TOTP secret"))?;
        let totp = totp(
            secret,
            row.get::<Option<String>, _>("email").unwrap_or_default(),
        )?;
        let now = Utc::now().timestamp() as u64;
        if let Some(step) = totp.check(code, now) {
            let last: Option<i64> = row.get("totp_last_step");
            if last.is_some_and(|l| step as i64 <= l) {
                return Ok(false);
            }
            sqlx::query("UPDATE app_user SET totp_last_step = $2 WHERE id = $1")
                .bind(user_id)
                .bind(step as i64)
                .execute(&mut *conn)
                .await?;
            return Ok(true);
        }
        return Ok(false);
    }
    let normalized: String = code
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>()
        .to_ascii_lowercase();
    let used = sqlx::query(
        "UPDATE user_recovery_code SET used_at = now() WHERE user_id = $1 AND code_hash = $2 AND used_at IS NULL RETURNING id",
    )
    .bind(user_id)
    .bind(crypto::sha256(normalized.as_bytes()).as_slice())
    .fetch_optional(&mut *conn)
    .await?;
    Ok(used.is_some())
}

pub fn totp(secret: Vec<u8>, account: String) -> ApiResult<totp_rs::Totp> {
    totp_rs::Builder::new()
        .with_secret(secret)
        .with_account_name(account)
        .with_issuer(Some("Vexil"))
        .build()
        .map_err(|e| ApiError::internal(format!("totp: {e}")))
}

pub async fn login_totp(
    State(state): State<AppState>,
    meta: RequestMeta,
    Body(b): Body<TotpLoginBody>,
) -> ApiResult<Response> {
    throttle(&state, &meta)?;
    let mut conn = state.pool.acquire().await?;
    let hash = crypto::sha256(b.challenge.as_bytes());
    let user_id: Option<i64> = sqlx::query_scalar(
        "SELECT user_id FROM user_session WHERE id_hash = $1 AND NOT mfa_passed AND expires_at > now()",
    )
    .bind(hash.as_slice())
    .fetch_optional(&mut *conn)
    .await?;
    let Some(user_id) = user_id else {
        return Err(ApiError::unauthenticated(
            "challenge expired; sign in again",
        ));
    };
    let u = load_user(&state.pool, user_id)
        .await?
        .ok_or_else(|| ApiError::unauthenticated("user missing"))?;
    let locked: bool = sqlx::query_scalar(
        "SELECT coalesce(locked_until > now(), false) FROM app_user WHERE id = $1",
    )
    .bind(user_id)
    .fetch_one(&mut *conn)
    .await?;
    if locked || u.disabled {
        sqlx::query("DELETE FROM user_session WHERE id_hash = $1")
            .bind(hash.as_slice())
            .execute(&mut *conn)
            .await?;
        return Err(ApiError::unauthenticated("account locked; try again later"));
    }
    if !verify_second_factor(&mut conn, &state.cfg, user_id, &b.code).await? {
        register_failure(&mut conn, &u, &meta, "totp").await?;
        return Err(ApiError::unauthenticated("wrong code"));
    }
    sqlx::query("DELETE FROM user_session WHERE id_hash = $1")
        .bind(hash.as_slice())
        .execute(&mut *conn)
        .await?;
    drop(conn);
    signed_in(&state, &u, &meta).await
}

pub async fn logout(State(state): State<AppState>, auth: Auth) -> ApiResult<Response> {
    let Credential::Session { id_hash, .. } = &auth.cred else {
        return Err(ApiError::forbidden_msg(
            "tokens have no session; revoke the token instead",
        ));
    };
    let mut conn = state.pool.acquire().await?;
    sqlx::query("DELETE FROM user_session WHERE id_hash = $1")
        .bind(id_hash)
        .execute(&mut *conn)
        .await?;
    audit_auth(&mut conn, &auth.user, &auth.meta, "auth.logout", None).await?;
    Ok((clear_cookies(), axum::http::StatusCode::NO_CONTENT).into_response())
}

pub async fn logout_everywhere(State(state): State<AppState>, auth: Auth) -> ApiResult<Response> {
    if auth.is_token() {
        return Err(ApiError::forbidden_msg(
            "tokens have no session; revoke the token instead",
        ));
    }
    let mut conn = state.pool.acquire().await?;
    let n = sqlx::query("DELETE FROM user_session WHERE user_id = $1")
        .bind(auth.user.id)
        .execute(&mut *conn)
        .await?;
    audit_auth(
        &mut conn,
        &auth.user,
        &auth.meta,
        "auth.logout",
        Some(json!({ "everywhere": true, "sessions": n.rows_affected() })),
    )
    .await?;
    Ok((clear_cookies(), axum::http::StatusCode::NO_CONTENT).into_response())
}

#[derive(Deserialize)]
pub struct AcceptBody {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub password: Option<String>,
    /// Required when the invite has no e-mail.
    #[serde(default)]
    pub email: Option<String>,
}

/// Grants stored on an invite: `[{project_id, environment_id, role}]`.
pub async fn apply_grants(
    conn: &mut PgConnection,
    user_id: i64,
    grants: &Value,
    by: Option<i64>,
) -> ApiResult<()> {
    for g in grants.as_array().into_iter().flatten() {
        let (Some(pid), Some(role)) = (
            g.get("project_id").and_then(Value::as_i64),
            g.get("role").and_then(Value::as_str),
        ) else {
            continue;
        };
        if Role::parse(role).is_none() {
            continue;
        }
        let eid = g.get("environment_id").and_then(Value::as_i64);
        sqlx::query(
            "INSERT INTO role_binding (user_id, project_id, environment_id, role, created_by)
             SELECT $1, $2, $3, $4, $5 WHERE EXISTS (SELECT 1 FROM project WHERE id = $2)
             ON CONFLICT (user_id, project_id, environment_id) DO UPDATE SET role = EXCLUDED.role",
        )
        .bind(user_id)
        .bind(pid)
        .bind(eid)
        .bind(role)
        .bind(by)
        .execute(&mut *conn)
        .await?;
    }
    Ok(())
}

pub async fn accept_invite(
    State(state): State<AppState>,
    meta: RequestMeta,
    Path(token): Path<String>,
    Body(b): Body<AcceptBody>,
) -> ApiResult<Response> {
    throttle(&state, &meta)?;
    let mut tx = state.pool.begin().await?;
    let inv = sqlx::query(
        "SELECT id, email, org_role, grants, created_by FROM invite
          WHERE token_hash = $1 AND accepted_at IS NULL AND revoked_at IS NULL AND expires_at > now() FOR UPDATE",
    )
    .bind(crypto::sha256(token.as_bytes()).as_slice())
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| ApiError::not_found("invite (expired, used or revoked)"))?;
    let password = b
        .password
        .as_deref()
        .ok_or_else(|| ApiError::validation_at("/password", "required"))?;
    validate_password(password)?;
    let email = match inv.get::<Option<String>, _>("email") {
        Some(e) => e,
        None => b
            .email
            .as_deref()
            .map(|e| e.trim().to_lowercase())
            .filter(|e| e.contains('@') && e.len() <= 320)
            .ok_or_else(|| ApiError::validation_at("/email", "required for this invite"))?,
    };
    let hash = crypto::hash_password(password)?;
    let existing = sqlx::query(sql!(
        "SELECT {USER_COLS}, password_hash FROM app_user WHERE email = $1"
    ))
    .bind(&email)
    .fetch_optional(&mut *tx)
    .await?;
    let user_id: i64 = match existing {
        // A setup link for a user created without a password (bootstrap owner).
        Some(r) if r.get::<Option<String>, _>("password_hash").is_none() => {
            let id: i64 = r.get("id");
            sqlx::query("UPDATE app_user SET password_hash = $2, name = coalesce($3, name), version = version + 1 WHERE id = $1")
                .bind(id)
                .bind(&hash)
                .bind(b.name.as_deref().filter(|n| !n.trim().is_empty()))
                .execute(&mut *tx)
                .await?;
            id
        }
        Some(_) => {
            return Err(ApiError::already_exists(
                "a member with this e-mail already exists; sign in instead",
            ));
        }
        None => {
            let name = b
                .name
                .as_deref()
                .map(str::trim)
                .filter(|n| !n.is_empty() && n.chars().count() <= 200);
            let name = name
                .ok_or_else(|| ApiError::validation_at("/name", "required (1..200 characters)"))?;
            sqlx::query_scalar(
                "INSERT INTO app_user (kind, email, name, org_role, password_hash, created_by)
                 VALUES ('human', $1, $2, $3, $4, $5) RETURNING id",
            )
            .bind(&email)
            .bind(name)
            .bind(inv.get::<String, _>("org_role"))
            .bind(&hash)
            .bind(inv.get::<Option<i64>, _>("created_by"))
            .fetch_one(&mut *tx)
            .await?
        }
    };
    apply_grants(&mut tx, user_id, &inv.get("grants"), inv.get("created_by")).await?;
    sqlx::query("UPDATE invite SET accepted_at = now(), accepted_by = $2 WHERE id = $1")
        .bind(inv.get::<i64, _>("id"))
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
    let u = user_from_row(
        &sqlx::query(sql!("SELECT {USER_COLS} FROM app_user WHERE id = $1"))
            .bind(user_id)
            .fetch_one(&mut *tx)
            .await?,
    );
    let obj = Obj {
        kind: "invite",
        id: Some(inv.get("id")),
        name: Some(email.clone()),
        ..Default::default()
    };
    audit::record(
        &mut tx,
        &user_actor(&u, &meta),
        "invite.accept",
        &obj,
        None,
        Some(json!({ "user_id": user_id, "email": email })),
        &Extra::default(),
    )
    .await?;
    tx.commit().await?;
    signed_in(&state, &u, &meta).await
}

/// Cookie jar helper re-exported for OIDC.
pub fn jar_response(jar: CookieJar, body: Value) -> Response {
    (jar, Json(body)).into_response()
}
