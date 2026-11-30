//! Organisation settings and ownership transfer (05 §5).

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{PgConnection, Row};

use crate::audit::{self, Obj};
use crate::auth::Auth;
use crate::error::{ApiError, ApiResult};
use crate::http::{Body, check_version, if_match, json_etag, no_content};
use crate::rbac::OrgRole;
use crate::state::AppState;

pub async fn org_json(conn: &mut PgConnection) -> ApiResult<Value> {
    let r = sqlx::query(
        "SELECT name, allow_password_login, require_2fa, oidc_allowed_domains,
                extract(epoch FROM session_idle_ttl)::bigint AS idle, extract(epoch FROM session_absolute_ttl)::bigint AS abs,
                lockout_threshold, extract(epoch FROM lockout_duration)::bigint AS lock,
                extract(epoch FROM invite_default_ttl)::bigint AS invite,
                (extract(epoch FROM audit_retention) / 86400)::bigint AS retention, archive_min_days, version
           FROM organisation",
    )
    .fetch_one(&mut *conn)
    .await?;
    Ok(json!({
        "name": r.get::<String, _>("name"), "allow_password_login": r.get::<bool, _>("allow_password_login"),
        "require_2fa": r.get::<bool, _>("require_2fa"), "oidc_allowed_domains": r.get::<Vec<String>, _>("oidc_allowed_domains"),
        "session_idle_ttl_seconds": r.get::<i64, _>("idle"), "session_absolute_ttl_seconds": r.get::<i64, _>("abs"),
        "lockout_threshold": r.get::<i32, _>("lockout_threshold"), "lockout_duration_seconds": r.get::<i64, _>("lock"),
        "invite_default_ttl_seconds": r.get::<i64, _>("invite"), "audit_retention_days": r.get::<Option<i64>, _>("retention"),
        "archive_min_days": r.get::<i32, _>("archive_min_days"), "version": r.get::<i64, _>("version"),
    }))
}

pub async fn get_org(State(state): State<AppState>, auth: Auth) -> ApiResult<Response> {
    auth.authz.require_org("org.read")?;
    let mut conn = state.pool.acquire().await?;
    let body = org_json(&mut conn).await?;
    let v = body["version"].as_i64().unwrap_or(1);
    Ok(json_etag(StatusCode::OK, &body, v))
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct OrgPatch {
    name: Option<String>,
    allow_password_login: Option<bool>,
    require_2fa: Option<bool>,
    oidc_allowed_domains: Option<Vec<String>>,
    session_idle_ttl_seconds: Option<i64>,
    session_absolute_ttl_seconds: Option<i64>,
    lockout_threshold: Option<i32>,
    lockout_duration_seconds: Option<i64>,
    invite_default_ttl_seconds: Option<i64>,
    #[serde(default, deserialize_with = "crate::ops::double_option")]
    audit_retention_days: Option<Option<Value>>,
    archive_min_days: Option<i32>,
    comment: Option<String>,
    #[serde(rename = "version")]
    _version: Option<i64>,
}

pub async fn patch_org(
    State(state): State<AppState>,
    auth: Auth,
    headers: HeaderMap,
    Body(b): Body<OrgPatch>,
) -> ApiResult<Response> {
    auth.authz.require_org("org.manage")?;
    let expected = if_match(&headers)?;
    let mut tx = state.pool.begin().await?;
    let before = org_json(&mut tx).await?;
    sqlx::query("SELECT 1 FROM organisation FOR UPDATE")
        .execute(&mut *tx)
        .await?;
    check_version(
        expected,
        before["version"].as_i64().unwrap_or(0),
        "organisation",
        || before.clone(),
    )?;
    let pos = |v: Option<i64>, path: &str| -> ApiResult<Option<i64>> {
        match v {
            Some(s) if s <= 0 => Err(ApiError::validation_at(path, "must be positive")),
            other => Ok(other),
        }
    };
    let idle = pos(b.session_idle_ttl_seconds, "/session_idle_ttl_seconds")?;
    let abs = pos(
        b.session_absolute_ttl_seconds,
        "/session_absolute_ttl_seconds",
    )?;
    let lock = pos(b.lockout_duration_seconds, "/lockout_duration_seconds")?;
    let invite = pos(b.invite_default_ttl_seconds, "/invite_default_ttl_seconds")?;
    let retention: Option<Option<i64>> = match b.audit_retention_days {
        None => None,
        Some(None) => Some(None),
        Some(Some(v)) => Some(Some(v.as_i64().filter(|d| *d > 0).ok_or_else(|| {
            ApiError::validation_at("/audit_retention_days", "positive integer or null")
        })?)),
    };
    if let Some(d) = &b.oidc_allowed_domains
        && d.iter().any(|x| x.is_empty() || x.contains('@'))
    {
        return Err(ApiError::validation_at(
            "/oidc_allowed_domains",
            "domains only, e.g. example.com",
        ));
    }
    sqlx::query(
        "UPDATE organisation SET
            name = coalesce($1, name), allow_password_login = coalesce($2, allow_password_login),
            require_2fa = coalesce($3, require_2fa), oidc_allowed_domains = coalesce($4, oidc_allowed_domains),
            session_idle_ttl = coalesce(make_interval(secs => $5), session_idle_ttl),
            session_absolute_ttl = coalesce(make_interval(secs => $6), session_absolute_ttl),
            lockout_threshold = coalesce($7, lockout_threshold),
            lockout_duration = coalesce(make_interval(secs => $8), lockout_duration),
            invite_default_ttl = coalesce(make_interval(secs => $9), invite_default_ttl),
            audit_retention = CASE WHEN $10 THEN make_interval(days => $11::int) ELSE audit_retention END,
            archive_min_days = coalesce($12, archive_min_days),
            version = version + 1, updated_at = now()",
    )
    .bind(&b.name)
    .bind(b.allow_password_login)
    .bind(b.require_2fa)
    .bind(&b.oidc_allowed_domains)
    .bind(idle.map(|v| v as f64))
    .bind(abs.map(|v| v as f64))
    .bind(b.lockout_threshold)
    .bind(lock.map(|v| v as f64))
    .bind(invite.map(|v| v as f64))
    .bind(retention.is_some())
    .bind(retention.flatten().map(|d| d as i32))
    .bind(b.archive_min_days)
    .execute(&mut *tx)
    .await?;
    let after = org_json(&mut tx).await?;
    let extra = crate::audit::Extra {
        comment: b.comment.clone(),
        ..Default::default()
    };
    audit::record(
        &mut tx,
        &auth.actor(),
        "organisation.update",
        &Obj {
            kind: "organisation",
            ..Default::default()
        },
        Some(before),
        Some(after.clone()),
        &extra,
    )
    .await?;
    tx.commit().await?;
    let v = after["version"].as_i64().unwrap_or(1);
    Ok(json_etag(StatusCode::OK, &after, v))
}

#[derive(Deserialize)]
pub struct Transfer {
    user_id: i64,
    demote_self_to: String,
    #[serde(default)]
    comment: Option<String>,
}

pub async fn transfer_ownership(
    State(state): State<AppState>,
    auth: Auth,
    Body(b): Body<Transfer>,
) -> ApiResult<Response> {
    auth.authz.require_org("org.transfer_ownership")?;
    let demote = OrgRole::parse(&b.demote_self_to)
        .filter(|r| matches!(r, OrgRole::Admin | OrgRole::Member))
        .ok_or_else(|| ApiError::validation_at("/demote_self_to", "admin or member"))?;
    if b.user_id == auth.user.id {
        return Err(ApiError::validation_at("/user_id", "pick another member"));
    }
    let mut tx = state.pool.begin().await?;
    let target = sqlx::query("SELECT kind, disabled_at IS NOT NULL AS disabled, org_role FROM app_user WHERE id = $1 FOR UPDATE")
        .bind(b.user_id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| ApiError::not_found("member"))?;
    if target.get::<String, _>("kind") != "human" || target.get::<bool, _>("disabled") {
        return Err(ApiError::invalid_state(
            "ownership can only go to an active person",
        ));
    }
    sqlx::query("UPDATE app_user SET org_role = 'owner', version = version + 1 WHERE id = $1")
        .bind(b.user_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("UPDATE app_user SET org_role = $2, version = version + 1 WHERE id = $1")
        .bind(auth.user.id)
        .bind(demote.as_str())
        .execute(&mut *tx)
        .await?;
    let extra = crate::audit::Extra {
        comment: b.comment,
        ..Default::default()
    };
    audit::record(
        &mut tx,
        &auth.actor(),
        "organisation.transfer_ownership",
        &Obj {
            kind: "organisation",
            ..Default::default()
        },
        Some(
            json!({ "owner": auth.user.id, "new_owner_role": target.get::<String, _>("org_role") }),
        ),
        Some(json!({ "owner": b.user_id, "previous_owner_role": demote.as_str() })),
        &extra,
    )
    .await?;
    tx.commit().await?;
    Ok(no_content())
}
