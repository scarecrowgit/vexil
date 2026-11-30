//! API tokens (05 §20, 06 §5): scoped, expiring, never more than their owner.

use std::collections::HashMap;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool, Row};

use crate::audit::{self, Extra, Obj};
use crate::auth::{Auth, build_authz, load_user};
use crate::crypto;
use crate::error::{ApiError, ApiResult};
use crate::http::{Body, if_match, json_etag, no_content};
use crate::rbac::{Access, Authz, OrgScope, PERMISSIONS, Role, TokenAuthz, TokenScope, role_has};
use crate::state::AppState;

const TOKEN_SELECT: &str = "SELECT t.id, t.name, t.kind, t.prefix, t.scope, t.created_at, t.expires_at, t.last_used_at,
        host(t.last_used_ip) AS last_used_ip, t.revoked_at, t.owner_user_id,
        o.email AS o_email, o.name AS o_name, c.id AS c_id, c.email AS c_email, c.name AS c_name
   FROM api_token t JOIN app_user o ON o.id = t.owner_user_id LEFT JOIN app_user c ON c.id = t.created_by";

/// Stored scope (ids) → API scope (slugs).
async fn scope_api(conn: &mut PgConnection, s: &Value) -> ApiResult<Value> {
    let scope: TokenScope = serde_json::from_value(s.clone()).map_err(ApiError::internal)?;
    let projects = match &scope.project_ids {
        Some(ids) => Some(
            sqlx::query_scalar::<_, String>(
                "SELECT slug FROM project WHERE id = ANY($1) ORDER BY slug",
            )
            .bind(ids)
            .fetch_all(&mut *conn)
            .await?,
        ),
        None => None,
    };
    let environments = match &scope.environment_ids {
        Some(ids) => Some(
            sqlx::query("SELECT p.slug AS p, e.slug AS e FROM environment e JOIN project p ON p.id = e.project_id WHERE e.id = ANY($1) ORDER BY 1, 2")
                .bind(ids)
                .fetch_all(&mut *conn)
                .await?
                .iter()
                .map(|r| json!({ "project": r.get::<String, _>("p"), "environment": r.get::<String, _>("e") }))
                .collect::<Vec<_>>(),
        ),
        None => None,
    };
    Ok(
        json!({ "access": scope.access, "max_role": scope.max_role, "projects": projects, "environments": environments, "org": scope.org }),
    )
}

async fn token_json(conn: &mut PgConnection, r: &sqlx::postgres::PgRow) -> ApiResult<Value> {
    Ok(json!({
        "id": r.get::<i64, _>("id"), "name": r.get::<String, _>("name"), "kind": r.get::<String, _>("kind"),
        "prefix": r.get::<String, _>("prefix"), "scope": scope_api(conn, &r.get::<Value, _>("scope")).await?,
        "owner": { "id": r.get::<i64, _>("owner_user_id"), "email": r.get::<Option<String>, _>("o_email"), "name": r.get::<String, _>("o_name") },
        "created_by": r.get::<Option<i64>, _>("c_id").map(|id| json!({ "id": id, "email": r.get::<Option<String>, _>("c_email"), "name": r.get::<Option<String>, _>("c_name") })),
        "created_at": r.get::<DateTime<Utc>, _>("created_at"), "expires_at": r.get::<Option<DateTime<Utc>>, _>("expires_at"),
        "last_used_at": r.get::<Option<DateTime<Utc>>, _>("last_used_at"), "last_used_ip": r.get::<Option<String>, _>("last_used_ip"),
        "revoked_at": r.get::<Option<DateTime<Utc>>, _>("revoked_at"), "version": 1,
    }))
}

pub async fn token_json_by_id(pool: &PgPool, id: i64) -> ApiResult<Value> {
    let mut conn = pool.acquire().await?;
    let r = sqlx::query(sql!("{TOKEN_SELECT} WHERE t.id = $1"))
        .bind(id)
        .fetch_one(&mut *conn)
        .await?;
    token_json(&mut conn, &r).await
}

#[derive(Deserialize)]
pub struct ListQuery {
    kind: Option<String>,
    all: Option<bool>,
    include_revoked: Option<bool>,
}

pub async fn list_tokens(
    State(state): State<AppState>,
    auth: Auth,
    Query(q): Query<ListQuery>,
) -> ApiResult<Json<Value>> {
    let filter = if q.all == Some(true) {
        auth.authz.require_org("token.manage_all")?;
        "TRUE".to_owned()
    } else if q.kind.as_deref() == Some("service") {
        auth.authz.require_org("token.manage_service")?;
        "t.kind = 'service'".to_owned()
    } else {
        auth.authz.require_org("token.manage_own")?;
        format!("t.owner_user_id = {}", auth.user.id)
    };
    let revoked = if q.include_revoked == Some(true) {
        ""
    } else {
        " AND t.revoked_at IS NULL"
    };
    let mut conn = state.pool.acquire().await?;
    let rows = sqlx::query(sql!(
        "{TOKEN_SELECT} WHERE {filter}{revoked} ORDER BY t.id DESC"
    ))
    .fetch_all(&mut *conn)
    .await?;
    let mut items = Vec::with_capacity(rows.len());
    for r in &rows {
        items.push(token_json(&mut conn, r).await?);
    }
    Ok(Json(json!({ "items": items, "next_cursor": null })))
}

async fn load_visible(state: &AppState, auth: &Auth, id: i64) -> ApiResult<sqlx::postgres::PgRow> {
    let r = sqlx::query(sql!("{TOKEN_SELECT} WHERE t.id = $1"))
        .bind(id)
        .fetch_optional(&state.pool)
        .await?
        .ok_or_else(|| ApiError::not_found("token"))?;
    let own =
        r.get::<i64, _>("owner_user_id") == auth.user.id && auth.authz.org_has("token.manage_own");
    let service =
        r.get::<String, _>("kind") == "service" && auth.authz.org_has("token.manage_service");
    if own || service || auth.authz.org_has("token.manage_all") {
        Ok(r)
    } else {
        Err(ApiError::not_found("token"))
    }
}

pub async fn get_token(
    State(state): State<AppState>,
    auth: Auth,
    Path(id): Path<i64>,
) -> ApiResult<Response> {
    let r = load_visible(&state, &auth, id).await?;
    let mut conn = state.pool.acquire().await?;
    Ok(json_etag(
        StatusCode::OK,
        &token_json(&mut conn, &r).await?,
        1,
    ))
}

#[derive(Deserialize)]
pub struct EnvRef {
    project: String,
    environment: String,
}

#[derive(Deserialize)]
pub struct ScopeIn {
    access: Access,
    max_role: Role,
    #[serde(default)]
    projects: Option<Vec<String>>,
    #[serde(default)]
    environments: Option<Vec<EnvRef>>,
    #[serde(default)]
    org: Option<OrgScope>,
}

#[derive(Deserialize)]
pub struct TokenCreate {
    name: String,
    kind: String,
    #[serde(default)]
    owner_user_id: Option<i64>,
    #[serde(default)]
    expires_at: Option<DateTime<Utc>>,
    scope: ScopeIn,
}

/// All (project, env ids) pairs in the installation.
async fn project_envs(conn: &mut PgConnection) -> ApiResult<Vec<(i64, Vec<i64>)>> {
    let rows = sqlx::query("SELECT p.id, coalesce(array_agg(e.id) FILTER (WHERE e.id IS NOT NULL), '{}') AS envs FROM project p LEFT JOIN environment e ON e.project_id = p.id GROUP BY p.id")
        .fetch_all(&mut *conn)
        .await?;
    Ok(rows
        .iter()
        .map(|r| (r.get::<i64, _>("id"), r.get::<Vec<i64>, _>("envs")))
        .collect())
}

/// Every permission the scope grants on its own (max_role, access), over the covered objects.
fn scope_grants(
    scope: &TokenScope,
    env_projects: &HashMap<i64, i64>,
    all: &[(i64, Vec<i64>)],
) -> Vec<(String, i64, i64)> {
    let probe = Authz {
        org_role: crate::rbac::OrgRole::Owner,
        bindings: HashMap::new(),
        token: Some(TokenAuthz {
            scope: scope.clone(),
            env_projects: env_projects.clone(),
        }),
    };
    let mut out = Vec::new();
    for (pid, envs) in all {
        if probe.project_role(*pid).is_none() {
            continue;
        }
        for (perm, level, min) in PERMISSIONS {
            let Some(min) = min else { continue };
            if !role_has(scope.max_role, perm) || *min > scope.max_role {
                continue;
            }
            match level {
                crate::rbac::Level::Project if probe.project_has(perm, *pid) => {
                    out.push((perm.to_string(), *pid, 0))
                }
                crate::rbac::Level::Env => {
                    for e in envs {
                        if probe.env_has(perm, *pid, *e) {
                            out.push((perm.to_string(), *pid, *e));
                        }
                    }
                }
                _ => {}
            }
        }
    }
    let org: &[&str] = match scope.org {
        OrgScope::None => &[],
        OrgScope::Read => &["org.read", "member.read"],
        OrgScope::Write if scope.access == Access::Write => {
            &["org.read", "member.read", "project.create"]
        }
        OrgScope::Write => &["org.read", "member.read"],
    };
    out.extend(org.iter().map(|p| (p.to_string(), 0, 0)));
    out
}

pub async fn create_token(
    State(state): State<AppState>,
    auth: Auth,
    Body(b): Body<TokenCreate>,
) -> ApiResult<Response> {
    let name = b.name.trim().to_owned();
    if name.is_empty() || name.chars().count() > 200 {
        return Err(ApiError::validation_at("/name", "1..200 characters"));
    }
    let mut tx = state.pool.begin().await?;
    let owner = match b.kind.as_str() {
        "personal" => {
            auth.authz.require_org("token.manage_own")?;
            if b.owner_user_id.is_some_and(|o| o != auth.user.id) {
                return Err(ApiError::validation_at(
                    "/owner_user_id",
                    "personal tokens belong to you",
                ));
            }
            auth.user.clone()
        }
        "service" => {
            auth.authz.require_org("token.manage_service")?;
            let id = b.owner_user_id.ok_or_else(|| {
                ApiError::validation_at("/owner_user_id", "required for service tokens")
            })?;
            let u = load_user(&state.pool, id)
                .await?
                .filter(|u| u.kind == "service")
                .ok_or_else(|| {
                    ApiError::validation_at("/owner_user_id", "not a service account")
                })?;
            if u.disabled {
                return Err(ApiError::invalid_state("the service account is disabled"));
            }
            u
        }
        _ => return Err(ApiError::validation_at("/kind", "personal or service")),
    };
    let expires_at = b
        .expires_at
        .ok_or_else(|| ApiError::validation_at("/expires_at", "required"))?;
    let max = Utc::now() + chrono::Duration::from_std(state.cfg.token_max_ttl).unwrap_or_default();
    if expires_at <= Utc::now() || expires_at > max {
        return Err(ApiError::validation_at(
            "/expires_at",
            format!(
                "must be in the future and at most {} days ahead",
                state.cfg.token_max_ttl.as_secs() / 86400
            ),
        ));
    }
    // Resolve slugs to ids.
    let project_ids = match &b.scope.projects {
        Some(slugs) => {
            let mut ids = Vec::new();
            for s in slugs {
                let id: i64 = sqlx::query_scalar("SELECT id FROM project WHERE slug = $1")
                    .bind(s)
                    .fetch_optional(&mut *tx)
                    .await?
                    .ok_or_else(|| {
                        ApiError::validation_at("/scope/projects", format!("unknown project {s}"))
                    })?;
                ids.push(id);
            }
            Some(ids)
        }
        None => None,
    };
    let mut env_projects = HashMap::new();
    let environment_ids = match &b.scope.environments {
        Some(list) => {
            let mut ids = Vec::new();
            for e in list {
                let r = sqlx::query("SELECT e.id, e.project_id FROM environment e JOIN project p ON p.id = e.project_id WHERE p.slug = $1 AND e.slug = $2")
                    .bind(&e.project)
                    .bind(&e.environment)
                    .fetch_optional(&mut *tx)
                    .await?
                    .ok_or_else(|| ApiError::validation_at("/scope/environments", format!("unknown environment {}/{}", e.project, e.environment)))?;
                ids.push(r.get::<i64, _>("id"));
                env_projects.insert(r.get::<i64, _>("id"), r.get::<i64, _>("project_id"));
            }
            Some(ids)
        }
        None => None,
    };
    let scope = TokenScope {
        access: b.scope.access,
        max_role: b.scope.max_role,
        project_ids,
        environment_ids,
        org: b.scope.org.unwrap_or(OrgScope::None),
    };
    // Ceiling (05 §20): at use time the token gets min(scope, owner's current rights); at creation
    // a scope that grants nothing the owner holds is rejected, and a caller can mint a service token
    // only for a service account whose permissions are a subset of the caller's own.
    let all = project_envs(&mut tx).await?;
    let owner_authz = build_authz(&state.pool, &owner, None).await?;
    let owner_perms = owner_authz.all_perms(&all);
    let grants = scope_grants(&scope, &env_projects, &all);
    if !grants.iter().any(|g| owner_perms.contains(g)) {
        return Err(ApiError::validation_at(
            "/scope",
            "the scope grants nothing the owner holds",
        ));
    }
    if owner.id != auth.user.id {
        let mine = auth.authz.all_perms(&all);
        if let Some((perm, _, _)) = owner_perms.iter().find(|p| !mine.contains(*p)) {
            return Err(ApiError::forbidden(
                perm,
                "service account holds a permission you do not have",
            ));
        }
    }
    let (token, prefix, hash) = crypto::new_api_token();
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO api_token (owner_user_id, kind, name, prefix, secret_hash, scope, expires_at, created_by)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8) RETURNING id",
    )
    .bind(owner.id)
    .bind(&b.kind)
    .bind(&name)
    .bind(&prefix)
    .bind(hash.as_slice())
    .bind(serde_json::to_value(&scope)?)
    .bind(expires_at)
    .bind(auth.user.id)
    .fetch_one(&mut *tx)
    .await?;
    let r = sqlx::query(sql!("{TOKEN_SELECT} WHERE t.id = $1"))
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
    let mut body = token_json(&mut tx, &r).await?;
    let obj = Obj {
        kind: "api_token",
        id: Some(id),
        name: Some(format!("{name} (vx_t_{prefix})")),
        ..Default::default()
    };
    audit::record(
        &mut tx,
        &auth.actor(),
        "api_token.create",
        &obj,
        None,
        Some(body.clone()),
        &Extra::default(),
    )
    .await?;
    tx.commit().await?;
    body["token"] = Value::String(token);
    Ok((StatusCode::CREATED, Json(body)).into_response())
}

#[derive(Deserialize)]
pub struct TokenPatch {
    name: String,
}

pub async fn patch_token(
    State(state): State<AppState>,
    auth: Auth,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Body(b): Body<TokenPatch>,
) -> ApiResult<Response> {
    let _ = if_match(&headers)?;
    let r = load_visible(&state, &auth, id).await?;
    let name = b.name.trim();
    if name.is_empty() || name.chars().count() > 200 {
        return Err(ApiError::validation_at("/name", "1..200 characters"));
    }
    let mut tx = state.pool.begin().await?;
    sqlx::query("UPDATE api_token SET name = $2 WHERE id = $1")
        .bind(id)
        .bind(name)
        .execute(&mut *tx)
        .await?;
    let obj = Obj {
        kind: "api_token",
        id: Some(id),
        name: Some(name.to_owned()),
        ..Default::default()
    };
    audit::record(
        &mut tx,
        &auth.actor(),
        "api_token.update",
        &obj,
        Some(json!({ "name": r.get::<String, _>("name") })),
        Some(json!({ "name": name })),
        &Extra::default(),
    )
    .await?;
    let r = sqlx::query(sql!("{TOKEN_SELECT} WHERE t.id = $1"))
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
    let body = token_json(&mut tx, &r).await?;
    tx.commit().await?;
    Ok(json_etag(StatusCode::OK, &body, 1))
}

pub async fn revoke_token(
    State(state): State<AppState>,
    auth: Auth,
    Path(id): Path<i64>,
) -> ApiResult<Response> {
    let r = load_visible(&state, &auth, id).await?;
    if r.get::<Option<DateTime<Utc>>, _>("revoked_at").is_some() {
        return Ok(no_content());
    }
    let mut tx = state.pool.begin().await?;
    sqlx::query("UPDATE api_token SET revoked_at = now(), revoked_by = $2 WHERE id = $1 AND revoked_at IS NULL")
        .bind(id)
        .bind(auth.user.id)
        .execute(&mut *tx)
        .await?;
    let obj = Obj {
        kind: "api_token",
        id: Some(id),
        name: Some(format!(
            "{} (vx_t_{})",
            r.get::<String, _>("name"),
            r.get::<String, _>("prefix")
        )),
        ..Default::default()
    };
    audit::record(
        &mut tx,
        &auth.actor(),
        "api_token.revoke",
        &obj,
        Some(json!({ "revoked": false })),
        Some(json!({ "revoked": true })),
        &Extra::default(),
    )
    .await?;
    tx.commit().await?;
    Ok(no_content())
}

/// Creates a service token from the CLI (`vexil token create-service`), bypassing HTTP auth.
/// The service account is created if missing; its org role follows `max_role` (admin → org admin,
/// editor/toggler → member, viewer → viewer). An org `admin` service account is project admin
/// everywhere, so with `scope.org = write` its token can create projects (contract-test seeding).
/// The token is still capped by the account's current rights at every request.
pub async fn create_service_token(
    pool: &PgPool,
    service_account_name: &str,
    max_role: Role,
    scope: TokenScope,
) -> anyhow::Result<String> {
    let org_role = match max_role {
        Role::Admin => crate::rbac::OrgRole::Admin,
        Role::Editor | Role::Toggler => crate::rbac::OrgRole::Member,
        Role::Viewer => crate::rbac::OrgRole::Viewer,
    };
    let mut tx = pool.begin().await?;
    let owner: i64 = match sqlx::query_scalar::<_, i64>(
        "SELECT id FROM app_user WHERE kind = 'service' AND name = $1",
    )
    .bind(service_account_name)
    .fetch_optional(&mut *tx)
    .await?
    {
        Some(id) => id,
        None => sqlx::query_scalar(
            "INSERT INTO app_user (kind, name, org_role) VALUES ('service', $1, $2) RETURNING id",
        )
        .bind(service_account_name)
        .bind(org_role.as_str())
        .fetch_one(&mut *tx)
        .await?,
    };
    // The service account's org role follows --max-role, so the token's ceiling is real.
    sqlx::query("UPDATE app_user SET org_role = $2, disabled_at = NULL, version = version + 1 WHERE id = $1")
        .bind(owner)
        .bind(org_role.as_str())
        .execute(&mut *tx)
        .await?;
    let scope = TokenScope { max_role, ..scope };
    let (token, prefix, hash) = crypto::new_api_token();
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO api_token (owner_user_id, kind, name, prefix, secret_hash, scope, expires_at)
         VALUES ($1, 'service', $2, $3, $4, $5, now() + interval '365 days') RETURNING id",
    )
    .bind(owner)
    .bind(service_account_name)
    .bind(&prefix)
    .bind(hash.as_slice())
    .bind(serde_json::to_value(&scope)?)
    .fetch_one(&mut *tx)
    .await?;
    let actor = crate::audit::Actor {
        kind: "system",
        user_id: None,
        token_id: None,
        label: "vexil cli".into(),
        meta: Default::default(),
    };
    let obj = Obj {
        kind: "api_token",
        id: Some(id),
        name: Some(format!("{service_account_name} (vx_t_{prefix})")),
        ..Default::default()
    };
    audit::record(
        &mut tx,
        &actor,
        "api_token.create",
        &obj,
        None,
        Some(serde_json::to_value(&scope)?),
        &Extra::default(),
    )
    .await?;
    tx.commit().await?;
    Ok(token)
}
