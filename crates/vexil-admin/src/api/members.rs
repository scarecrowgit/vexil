//! Members, invites, role bindings and service accounts (05 §5, §20).

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{PgConnection, Row};

use crate::audit::{self, Extra, Obj};
use crate::auth::{Auth, USER_COLS, user_from_row};
use crate::crypto;
use crate::error::{ApiError, ApiResult};
use crate::http::{
    Body, check_version, clamp_limit, decode_cursor, if_match, json_etag, no_content, page,
};
use crate::model;
use crate::rbac::{OrgRole, Role};
use crate::state::AppState;

const MEMBER_SELECT: &str = "SELECT u.id, u.kind, u.email, u.name, u.org_role, u.disabled_at IS NOT NULL AS disabled,
        u.totp_enabled_at IS NOT NULL AS totp_enabled, u.password_hash IS NOT NULL AS has_password,
        u.last_login_at, u.created_at, u.version,
        coalesce((SELECT array_agg(provider ORDER BY provider) FROM user_identity i WHERE i.user_id = u.id), '{}') AS providers,
        (SELECT count(*) FROM api_token t WHERE t.owner_user_id = u.id AND t.revoked_at IS NULL) AS tokens_count
   FROM app_user u";

fn member_json(r: &sqlx::postgres::PgRow) -> Value {
    let mut methods: Vec<String> = Vec::new();
    if r.get::<bool, _>("has_password") {
        methods.push("password".into());
    }
    methods.extend(r.get::<Vec<String>, _>("providers"));
    json!({
        "id": r.get::<i64, _>("id"), "kind": r.get::<String, _>("kind"), "email": r.get::<Option<String>, _>("email"),
        "name": r.get::<String, _>("name"), "org_role": r.get::<String, _>("org_role"), "disabled": r.get::<bool, _>("disabled"),
        "totp_enabled": r.get::<bool, _>("totp_enabled"), "auth_methods": methods,
        "last_login_at": r.get::<Option<DateTime<Utc>>, _>("last_login_at"), "created_at": r.get::<DateTime<Utc>, _>("created_at"),
        "version": r.get::<i64, _>("version"),
    })
}

fn service_json(r: &sqlx::postgres::PgRow) -> Value {
    json!({
        "id": r.get::<i64, _>("id"), "name": r.get::<String, _>("name"), "description": null,
        "org_role": r.get::<String, _>("org_role"), "disabled": r.get::<bool, _>("disabled"),
        "tokens_count": r.get::<i64, _>("tokens_count"), "created_at": r.get::<DateTime<Utc>, _>("created_at"),
        "version": r.get::<i64, _>("version"),
    })
}

#[derive(Deserialize)]
pub struct ListQuery {
    cursor: Option<String>,
    limit: Option<i64>,
    q: Option<String>,
}

pub async fn list_members(
    State(state): State<AppState>,
    auth: Auth,
    Query(q): Query<ListQuery>,
) -> ApiResult<Json<Value>> {
    let full = auth.authz.org_has("member.read");
    if !full {
        auth.authz.require_org("org.read")?;
    }
    let limit = clamp_limit(q.limit);
    let after = decode_cursor(q.cursor.as_deref())?
        .and_then(|v| v.as_i64())
        .unwrap_or(0);
    let rows = sqlx::query(sql!(
        "{MEMBER_SELECT} WHERE u.kind = 'human' AND u.id > $1
            AND ($2::text IS NULL OR u.name ILIKE '%' || $2 || '%' OR u.email ILIKE '%' || $2 || '%')
          ORDER BY u.id LIMIT $3"
    ))
    .bind(after)
    .bind(q.q.as_deref())
    .bind(limit + 1)
    .fetch_all(&state.pool)
    .await?;
    let items: Vec<Value> = rows
        .iter()
        .map(|r| {
            if full {
                member_json(r)
            } else {
                json!({ "id": r.get::<i64, _>("id"), "email": r.get::<Option<String>, _>("email"), "name": r.get::<String, _>("name") })
            }
        })
        .collect();
    Ok(Json(page(items, limit, |m| m["id"].clone())))
}

async fn load_member(
    conn: &mut PgConnection,
    id: i64,
    kind: &str,
) -> ApiResult<sqlx::postgres::PgRow> {
    sqlx::query(sql!("{MEMBER_SELECT} WHERE u.id = $1 AND u.kind = $2"))
        .bind(id)
        .bind(kind)
        .fetch_optional(&mut *conn)
        .await?
        .ok_or_else(|| {
            ApiError::not_found(if kind == "human" {
                "member"
            } else {
                "service account"
            })
        })
}

pub async fn get_member(
    State(state): State<AppState>,
    auth: Auth,
    Path(id): Path<i64>,
) -> ApiResult<Response> {
    auth.authz.require_org("member.read")?;
    let mut conn = state.pool.acquire().await?;
    let r = load_member(&mut conn, id, "human").await?;
    Ok(json_etag(
        StatusCode::OK,
        &member_json(&r),
        r.get("version"),
    ))
}

#[derive(Deserialize)]
pub struct MemberPatch {
    org_role: Option<String>,
    disabled: Option<bool>,
    name: Option<String>,
    comment: Option<String>,
}

async fn owners_left(conn: &mut PgConnection, excluding: i64) -> ApiResult<i64> {
    Ok(sqlx::query_scalar("SELECT count(*) FROM app_user WHERE org_role = 'owner' AND disabled_at IS NULL AND id <> $1")
        .bind(excluding)
        .fetch_one(&mut *conn)
        .await?)
}

/// Shared by members and service accounts.
async fn patch_user(
    state: &AppState,
    auth: &Auth,
    headers: &HeaderMap,
    id: i64,
    kind: &str,
    b: MemberPatch,
) -> ApiResult<Response> {
    auth.authz.require_org("member.manage")?;
    let expected = if_match(headers)?;
    let mut tx = state.pool.begin().await?;
    sqlx::query("SELECT 1 FROM app_user WHERE id = $1 FOR UPDATE")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    let cur = load_member(&mut tx, id, kind).await?;
    check_version(expected, cur.get("version"), kind, || member_json(&cur))?;
    let cur_role = OrgRole::parse(cur.get::<&str, _>("org_role")).unwrap_or(OrgRole::Viewer);
    let new_role = match &b.org_role {
        Some(r) => Some(OrgRole::parse(r).ok_or_else(|| {
            ApiError::validation_at("/org_role", "owner, admin, member or viewer")
        })?),
        None => None,
    };
    if kind == "service" && new_role.is_some_and(|r| r > OrgRole::Member) {
        return Err(ApiError::validation_at(
            "/org_role",
            "service accounts are member or viewer",
        ));
    }
    let touches_owner = cur_role == OrgRole::Owner || new_role == Some(OrgRole::Owner);
    if touches_owner && !auth.authz.org_has("org.transfer_ownership") {
        return Err(ApiError::forbidden(
            "org.transfer_ownership",
            "organisation",
        ));
    }
    if new_role.is_some_and(|r| r > auth.user.org_role) {
        return Err(ApiError::forbidden_msg(
            "you cannot grant a role above your own",
        ));
    }
    let demoting_owner = cur_role == OrgRole::Owner
        && (new_role.is_some_and(|r| r != OrgRole::Owner) || b.disabled == Some(true));
    if demoting_owner && owners_left(&mut tx, id).await? == 0 {
        return Err(ApiError::invalid_state(
            "the last owner cannot be demoted or disabled",
        ));
    }
    if let Some(n) = &b.name
        && (n.trim().is_empty() || n.chars().count() > 200)
    {
        return Err(ApiError::validation_at("/name", "1..200 characters"));
    }
    sqlx::query(
        "UPDATE app_user SET org_role = coalesce($2, org_role), name = coalesce($3, name),
                disabled_at = CASE WHEN $4 IS NULL THEN disabled_at WHEN $4 THEN coalesce(disabled_at, now()) ELSE NULL END,
                version = version + 1
          WHERE id = $1",
    )
    .bind(id)
    .bind(new_role.map(OrgRole::as_str))
    .bind(b.name.as_deref().map(str::trim))
    .bind(b.disabled)
    .execute(&mut *tx)
    .await?;
    if b.disabled == Some(true) {
        sqlx::query("DELETE FROM user_session WHERE user_id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
    }
    let after = load_member(&mut tx, id, kind).await?;
    let obj = Obj {
        kind: if kind == "human" {
            "member"
        } else {
            "service_account"
        },
        id: Some(id),
        name: Some(cur.get("name")),
        ..Default::default()
    };
    let action = if kind == "human" {
        "member.update"
    } else {
        "service_account.update"
    };
    audit::record(
        &mut tx,
        &auth.actor(),
        action,
        &obj,
        Some(member_json(&cur)),
        Some(member_json(&after)),
        &Extra {
            comment: b.comment,
            ..Default::default()
        },
    )
    .await?;
    tx.commit().await?;
    let body = if kind == "human" {
        member_json(&after)
    } else {
        service_json(&after)
    };
    Ok(json_etag(StatusCode::OK, &body, after.get("version")))
}

async fn delete_user(
    state: &AppState,
    auth: &Auth,
    headers: &HeaderMap,
    id: i64,
    kind: &str,
) -> ApiResult<Response> {
    auth.authz.require_org("member.manage")?;
    let expected = if_match(headers)?;
    if id == auth.user.id {
        return Err(ApiError::invalid_state("you cannot remove yourself"));
    }
    let mut tx = state.pool.begin().await?;
    sqlx::query("SELECT 1 FROM app_user WHERE id = $1 FOR UPDATE")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    let cur = load_member(&mut tx, id, kind).await?;
    check_version(expected, cur.get("version"), kind, || member_json(&cur))?;
    if cur.get::<&str, _>("org_role") == "owner" {
        if !auth.authz.org_has("org.transfer_ownership") {
            return Err(ApiError::forbidden(
                "org.transfer_ownership",
                "organisation",
            ));
        }
        if owners_left(&mut tx, id).await? == 0 {
            return Err(ApiError::invalid_state("the last owner cannot be removed"));
        }
    }
    sqlx::query("DELETE FROM app_user WHERE id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    let obj = Obj {
        kind: if kind == "human" {
            "member"
        } else {
            "service_account"
        },
        id: Some(id),
        name: Some(cur.get("name")),
        ..Default::default()
    };
    let action = if kind == "human" {
        "member.remove"
    } else {
        "service_account.delete"
    };
    audit::record(
        &mut tx,
        &auth.actor(),
        action,
        &obj,
        Some(member_json(&cur)),
        None,
        &Extra::default(),
    )
    .await?;
    tx.commit().await?;
    Ok(no_content())
}

pub async fn patch_member(
    State(state): State<AppState>,
    auth: Auth,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Body(b): Body<MemberPatch>,
) -> ApiResult<Response> {
    patch_user(&state, &auth, &headers, id, "human", b).await
}

pub async fn delete_member(
    State(state): State<AppState>,
    auth: Auth,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> ApiResult<Response> {
    delete_user(&state, &auth, &headers, id, "human").await
}

// ---------------------------------------------------------------------------------------------
// Invites
// ---------------------------------------------------------------------------------------------

pub async fn list_invites(State(state): State<AppState>, auth: Auth) -> ApiResult<Json<Value>> {
    auth.authz.require_org("member.read")?;
    let rows = sqlx::query(
        "SELECT i.id, i.email, i.org_role, i.grants, i.expires_at, i.created_at, u.id AS uid, u.email AS uemail, u.name AS uname
           FROM invite i LEFT JOIN app_user u ON u.id = i.created_by
          WHERE i.accepted_at IS NULL AND i.revoked_at IS NULL AND i.expires_at > now() ORDER BY i.id DESC",
    )
    .fetch_all(&state.pool)
    .await?;
    let items: Vec<Value> = rows
        .iter()
        .map(|r| {
            json!({
                "id": r.get::<i64, _>("id"), "email": r.get::<Option<String>, _>("email"), "org_role": r.get::<String, _>("org_role"),
                "grants": r.get::<Value, _>("grants"), "expires_at": r.get::<DateTime<Utc>, _>("expires_at"),
                "created_by": json!({ "id": r.get::<Option<i64>, _>("uid"), "email": r.get::<Option<String>, _>("uemail"), "name": r.get::<Option<String>, _>("uname") }),
            })
        })
        .collect();
    Ok(Json(json!({ "items": items, "next_cursor": null })))
}

#[derive(Deserialize)]
pub struct GrantIn {
    project: String,
    #[serde(default)]
    environment: Option<String>,
    role: String,
}

#[derive(Deserialize)]
pub struct InviteCreate {
    #[serde(default)]
    email: Option<String>,
    org_role: String,
    #[serde(default)]
    grants: Vec<GrantIn>,
    #[serde(default)]
    ttl_hours: Option<i64>,
}

pub async fn create_invite(
    State(state): State<AppState>,
    auth: Auth,
    Body(b): Body<InviteCreate>,
) -> ApiResult<Response> {
    auth.authz.require_org("member.manage")?;
    let role = OrgRole::parse(&b.org_role)
        .filter(|r| *r != OrgRole::Owner)
        .ok_or_else(|| ApiError::validation_at("/org_role", "admin, member or viewer"))?;
    if role > auth.user.org_role {
        return Err(ApiError::forbidden_msg(
            "you cannot invite with a role above your own",
        ));
    }
    let ttl = b.ttl_hours.unwrap_or(72);
    if !(1..=168).contains(&ttl) {
        return Err(ApiError::validation_at("/ttl_hours", "1..168"));
    }
    let email = b
        .email
        .as_deref()
        .map(|e| e.trim().to_lowercase())
        .filter(|e| !e.is_empty());
    if email
        .as_ref()
        .is_some_and(|e| !e.contains('@') || e.len() > 320)
    {
        return Err(ApiError::validation_at("/email", "not an e-mail address"));
    }
    let mut tx = state.pool.begin().await?;
    let mut grants = Vec::new();
    for g in &b.grants {
        let p = model::project(&mut tx, &auth, &g.project).await?;
        let r = Role::parse(&g.role).ok_or_else(|| {
            ApiError::validation_at("/grants", "role must be admin, editor, toggler or viewer")
        })?;
        let eid = match &g.environment {
            Some(e) => Some(model::env(&mut tx, &auth, &p, e).await?.id),
            None => None,
        };
        grants.push(json!({ "project_id": p.id, "environment_id": eid, "role": r }));
    }
    let (token, hash) = crypto::new_opaque();
    let row = sqlx::query(
        "INSERT INTO invite (token_hash, email, org_role, grants, expires_at, created_by)
         VALUES ($1, $2, $3, $4, now() + make_interval(hours => $5::int), $6) RETURNING id, expires_at",
    )
    .bind(hash.as_slice())
    .bind(&email)
    .bind(role.as_str())
    .bind(Value::Array(grants.clone()))
    .bind(ttl as i32)
    .bind(auth.user.id)
    .fetch_one(&mut *tx)
    .await?;
    let id: i64 = row.get("id");
    let obj = Obj {
        kind: "invite",
        id: Some(id),
        name: email.clone(),
        ..Default::default()
    };
    audit::record(
        &mut tx,
        &auth.actor(),
        "invite.create",
        &obj,
        None,
        Some(json!({ "email": email, "org_role": role, "grants": grants })),
        &Extra::default(),
    )
    .await?;
    tx.commit().await?;
    let url = format!(
        "{}/invite/{token}",
        state.cfg.public_url.trim_end_matches('/')
    );
    Ok((StatusCode::CREATED, Json(json!({ "id": id, "url": url, "token": token, "expires_at": row.get::<DateTime<Utc>, _>("expires_at") }))).into_response())
}

pub async fn revoke_invite(
    State(state): State<AppState>,
    auth: Auth,
    Path(id): Path<i64>,
) -> ApiResult<Response> {
    auth.authz.require_org("member.manage")?;
    let mut tx = state.pool.begin().await?;
    let n = sqlx::query("UPDATE invite SET revoked_at = now() WHERE id = $1 AND accepted_at IS NULL AND revoked_at IS NULL RETURNING email")
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| ApiError::not_found("invite"))?;
    let obj = Obj {
        kind: "invite",
        id: Some(id),
        name: n.get::<Option<String>, _>("email"),
        ..Default::default()
    };
    audit::record(
        &mut tx,
        &auth.actor(),
        "invite.revoke",
        &obj,
        Some(json!({ "revoked": false })),
        Some(json!({ "revoked": true })),
        &Extra::default(),
    )
    .await?;
    tx.commit().await?;
    Ok(no_content())
}

// ---------------------------------------------------------------------------------------------
// Role bindings
// ---------------------------------------------------------------------------------------------

pub async fn list_bindings(
    State(state): State<AppState>,
    auth: Auth,
    Path(project): Path<String>,
) -> ApiResult<Json<Value>> {
    auth.authz.require_org("member.read")?;
    let mut conn = state.pool.acquire().await?;
    let p = model::project(&mut conn, &auth, &project).await?;
    let rows = sqlx::query(
        "SELECT b.role, e.slug AS env, u.id, u.email, u.name FROM role_binding b
           JOIN app_user u ON u.id = b.user_id LEFT JOIN environment e ON e.id = b.environment_id
          WHERE b.project_id = $1 ORDER BY u.name, u.id, e.slug NULLS FIRST",
    )
    .bind(p.id)
    .fetch_all(&mut *conn)
    .await?;
    let items: Vec<Value> = rows
        .iter()
        .map(|r| {
            json!({
                "user": { "id": r.get::<i64, _>("id"), "email": r.get::<Option<String>, _>("email"), "name": r.get::<String, _>("name") },
                "project": p.slug, "environment": r.get::<Option<String>, _>("env"), "role": r.get::<String, _>("role"), "version": 1,
            })
        })
        .collect();
    Ok(Json(json!({ "items": items, "next_cursor": null })))
}

#[derive(Deserialize)]
pub struct BindingBody {
    role: String,
    #[serde(default)]
    comment: Option<String>,
}

async fn set_binding(
    state: &AppState,
    auth: &Auth,
    project: &str,
    env: Option<&str>,
    user_id: i64,
    role: Option<&str>,
    comment: Option<String>,
) -> ApiResult<Response> {
    auth.authz.require_org("member.manage")?;
    let mut tx = state.pool.begin().await?;
    let p = model::project(&mut tx, auth, project).await?;
    let e = match env {
        Some(s) => Some(model::env(&mut tx, auth, &p, s).await?),
        None => None,
    };
    let user = sqlx::query(sql!("SELECT {USER_COLS} FROM app_user WHERE id = $1"))
        .bind(user_id)
        .fetch_optional(&mut *tx)
        .await?
        .map(|r| user_from_row(&r))
        .ok_or_else(|| ApiError::not_found("member"))?;
    let eid = e.as_ref().map(|e| e.id);
    let before: Option<String> = sqlx::query_scalar(
        "SELECT role FROM role_binding WHERE user_id = $1 AND project_id = $2 AND environment_id IS NOT DISTINCT FROM $3",
    )
    .bind(user_id)
    .bind(p.id)
    .bind(eid)
    .fetch_optional(&mut *tx)
    .await?;
    let obj = Obj {
        kind: "role_binding",
        id: Some(user_id),
        project: Some(p.slug.clone()),
        environment: e.as_ref().map(|e| e.slug.clone()),
        name: Some(user.label()),
        project_id: Some(p.id),
        environment_id: eid,
        ..Default::default()
    };
    let extra = Extra {
        comment,
        ..Default::default()
    };
    match role {
        Some(r) => {
            let role = Role::parse(r).ok_or_else(|| {
                ApiError::validation_at("/role", "admin, editor, toggler or viewer")
            })?;
            sqlx::query(
                "INSERT INTO role_binding (user_id, project_id, environment_id, role, created_by) VALUES ($1, $2, $3, $4, $5)
                 ON CONFLICT (user_id, project_id, environment_id) DO UPDATE SET role = EXCLUDED.role",
            )
            .bind(user_id)
            .bind(p.id)
            .bind(eid)
            .bind(role.as_str())
            .bind(auth.user.id)
            .execute(&mut *tx)
            .await?;
            audit::record(
                &mut tx,
                &auth.actor(),
                "role_binding.set",
                &obj,
                before.map(|b| json!({ "role": b })),
                Some(json!({ "role": role })),
                &extra,
            )
            .await?;
            tx.commit().await?;
            Ok(Json(json!({ "user": user.user_ref(), "project": p.slug, "environment": e.map(|e| e.slug), "role": role, "version": 1 })).into_response())
        }
        None => {
            if before.is_none() {
                return Err(ApiError::not_found("role binding"));
            }
            sqlx::query("DELETE FROM role_binding WHERE user_id = $1 AND project_id = $2 AND environment_id IS NOT DISTINCT FROM $3")
                .bind(user_id)
                .bind(p.id)
                .bind(eid)
                .execute(&mut *tx)
                .await?;
            audit::record(
                &mut tx,
                &auth.actor(),
                "role_binding.remove",
                &obj,
                before.map(|b| json!({ "role": b })),
                None,
                &extra,
            )
            .await?;
            tx.commit().await?;
            Ok(no_content())
        }
    }
}

pub async fn put_project_binding(
    State(state): State<AppState>,
    auth: Auth,
    Path((project, user_id)): Path<(String, i64)>,
    Body(b): Body<BindingBody>,
) -> ApiResult<Response> {
    set_binding(
        &state,
        &auth,
        &project,
        None,
        user_id,
        Some(&b.role),
        b.comment,
    )
    .await
}
pub async fn delete_project_binding(
    State(state): State<AppState>,
    auth: Auth,
    Path((project, user_id)): Path<(String, i64)>,
) -> ApiResult<Response> {
    set_binding(&state, &auth, &project, None, user_id, None, None).await
}
pub async fn put_env_binding(
    State(state): State<AppState>,
    auth: Auth,
    Path((project, env, user_id)): Path<(String, String, i64)>,
    Body(b): Body<BindingBody>,
) -> ApiResult<Response> {
    set_binding(
        &state,
        &auth,
        &project,
        Some(&env),
        user_id,
        Some(&b.role),
        b.comment,
    )
    .await
}
pub async fn delete_env_binding(
    State(state): State<AppState>,
    auth: Auth,
    Path((project, env, user_id)): Path<(String, String, i64)>,
) -> ApiResult<Response> {
    set_binding(&state, &auth, &project, Some(&env), user_id, None, None).await
}

// ---------------------------------------------------------------------------------------------
// Service accounts
// ---------------------------------------------------------------------------------------------

pub async fn list_service_accounts(
    State(state): State<AppState>,
    auth: Auth,
) -> ApiResult<Json<Value>> {
    auth.authz.require_org("member.read")?;
    let rows = sqlx::query(sql!(
        "{MEMBER_SELECT} WHERE u.kind = 'service' ORDER BY u.name"
    ))
    .fetch_all(&state.pool)
    .await?;
    Ok(Json(
        json!({ "items": rows.iter().map(service_json).collect::<Vec<_>>(), "next_cursor": null }),
    ))
}

#[derive(Deserialize)]
pub struct ServiceCreate {
    name: String,
    #[serde(default)]
    org_role: Option<String>,
    #[serde(default)]
    #[allow(dead_code)]
    description: Option<String>,
}

pub async fn create_service_account(
    State(state): State<AppState>,
    auth: Auth,
    Body(b): Body<ServiceCreate>,
) -> ApiResult<Response> {
    auth.authz.require_org("member.manage")?;
    let name = b.name.trim();
    if name.is_empty() || name.chars().count() > 200 {
        return Err(ApiError::validation_at("/name", "1..200 characters"));
    }
    let role = OrgRole::parse(b.org_role.as_deref().unwrap_or("member"))
        .filter(|r| matches!(r, OrgRole::Member | OrgRole::Viewer))
        .ok_or_else(|| ApiError::validation_at("/org_role", "member or viewer"))?;
    let mut tx = state.pool.begin().await?;
    let id: i64 = sqlx::query_scalar("INSERT INTO app_user (kind, name, org_role, created_by) VALUES ('service', $1, $2, $3) RETURNING id")
        .bind(name)
        .bind(role.as_str())
        .bind(auth.user.id)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| match ApiError::from(e) {
            err if err.kind == "already-exists" => ApiError::already_exists(format!("service account {name} already exists")),
            err => err,
        })?;
    let row = load_member(&mut tx, id, "service").await?;
    let obj = Obj {
        kind: "service_account",
        id: Some(id),
        name: Some(name.to_owned()),
        ..Default::default()
    };
    audit::record(
        &mut tx,
        &auth.actor(),
        "service_account.create",
        &obj,
        None,
        Some(member_json(&row)),
        &Extra::default(),
    )
    .await?;
    tx.commit().await?;
    let mut r = json_etag(StatusCode::CREATED, &service_json(&row), 1);
    *r.status_mut() = StatusCode::CREATED;
    Ok(r)
}

pub async fn patch_service_account(
    State(state): State<AppState>,
    auth: Auth,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Body(b): Body<MemberPatch>,
) -> ApiResult<Response> {
    patch_user(&state, &auth, &headers, id, "service", b).await
}

pub async fn delete_service_account(
    State(state): State<AppState>,
    auth: Auth,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> ApiResult<Response> {
    delete_user(&state, &auth, &headers, id, "service").await
}
