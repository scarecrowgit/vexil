//! Projects, environments and keys (05 §6, §7).

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgConnection;

use crate::audit::{self, Extra, Obj};
use crate::auth::Auth;
use crate::crypto;
use crate::error::{ApiError, ApiResult};
use crate::http::{
    Body, check_version, clamp_limit, decode_cursor, if_match, json_etag, no_content, page,
    with_group,
};
use crate::model::{self, EnvRow, ProjectRow};
use crate::rbac::OrgRole;
use crate::state::AppState;
use crate::validate;

fn env_obj(p: &ProjectRow, e: &EnvRow) -> Obj {
    Obj {
        kind: "environment",
        id: Some(e.id),
        project: Some(p.slug.clone()),
        environment: Some(e.slug.clone()),
        project_id: Some(p.id),
        environment_id: Some(e.id),
        ..Default::default()
    }
}

fn project_obj(p: &ProjectRow) -> Obj {
    Obj {
        kind: "project",
        id: Some(p.id),
        project: Some(p.slug.clone()),
        project_id: Some(p.id),
        ..Default::default()
    }
}

async fn project_with_envs(
    conn: &mut PgConnection,
    auth: &Auth,
    p: &ProjectRow,
) -> ApiResult<Value> {
    let envs = model::envs(conn, auth, p).await?;
    let mut j = p.json();
    j["environments"] = Value::Array(envs.iter().map(|e| e.json(&p.slug)).collect());
    Ok(j)
}

#[derive(Deserialize)]
pub struct ListQuery {
    cursor: Option<String>,
    limit: Option<i64>,
}

pub async fn list_projects(
    State(state): State<AppState>,
    auth: Auth,
    Query(q): Query<ListQuery>,
) -> ApiResult<Json<Value>> {
    let limit = clamp_limit(q.limit);
    let after = decode_cursor(q.cursor.as_deref())?
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default();
    let mut conn = state.pool.acquire().await?;
    let rows = sqlx::query(sql!(
        "SELECT {} FROM project WHERE slug > $1 ORDER BY slug",
        model::PROJECT_COLS
    ))
    .bind(&after)
    .fetch_all(&mut *conn)
    .await?;
    let mut items = Vec::new();
    for r in rows {
        let p = model::project_from(&r);
        if auth.authz.can_see_project(p.id) {
            items.push(project_with_envs(&mut conn, &auth, &p).await?);
            if items.len() as i64 > limit {
                break;
            }
        }
    }
    Ok(Json(page(items, limit, |p| p["slug"].clone())))
}

#[derive(Deserialize)]
pub struct ProjectCreate {
    slug: String,
    name: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    comment: Option<String>,
}

pub async fn create_project(
    State(state): State<AppState>,
    auth: Auth,
    Body(b): Body<ProjectCreate>,
) -> ApiResult<Response> {
    auth.authz.require_org("project.create")?;
    validate::slug(&b.slug, "project slug")?;
    if b.name.trim().is_empty() || b.name.chars().count() > 200 {
        return Err(ApiError::validation_at("/name", "1..200 characters"));
    }
    let mut tx = state.pool.begin().await?;
    let row = sqlx::query(sql!(
        "INSERT INTO project (slug, name, description, created_by) VALUES ($1, $2, $3, $4) RETURNING {}",
        model::PROJECT_COLS
    ))
    .bind(&b.slug)
    .bind(b.name.trim())
    .bind(b.description.clone().unwrap_or_default())
    .bind(auth.user.id)
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| match ApiError::from(e) {
        err if err.kind == "already-exists" => ApiError::already_exists(format!("project {} already exists", b.slug)),
        err => err,
    })?;
    let p = model::project_from(&row);
    if !matches!(auth.user.org_role, OrgRole::Owner | OrgRole::Admin) {
        sqlx::query("INSERT INTO role_binding (user_id, project_id, role, created_by) VALUES ($1, $2, 'admin', $1)")
            .bind(auth.user.id)
            .bind(p.id)
            .execute(&mut *tx)
            .await?;
    }
    audit::record(
        &mut tx,
        &auth.actor(),
        "project.create",
        &project_obj(&p),
        None,
        Some(p.json()),
        &Extra {
            comment: b.comment,
            ..Default::default()
        },
    )
    .await?;
    tx.commit().await?;
    let mut body = p.json();
    body["environments"] = json!([]);
    Ok(json_etag(StatusCode::CREATED, &body, p.version))
}

pub async fn get_project(
    State(state): State<AppState>,
    auth: Auth,
    Path(project): Path<String>,
) -> ApiResult<Response> {
    let mut conn = state.pool.acquire().await?;
    let p = model::project(&mut conn, &auth, &project).await?;
    auth.authz.require_project("project.read", p.id, &p.slug)?;
    let body = project_with_envs(&mut conn, &auth, &p).await?;
    Ok(json_etag(StatusCode::OK, &body, p.version))
}

#[derive(Deserialize)]
pub struct ProjectPatch {
    name: Option<String>,
    description: Option<String>,
    comment: Option<String>,
}

pub async fn patch_project(
    State(state): State<AppState>,
    auth: Auth,
    headers: HeaderMap,
    Path(project): Path<String>,
    Body(b): Body<ProjectPatch>,
) -> ApiResult<Response> {
    let expected = if_match(&headers)?;
    let mut tx = state.pool.begin().await?;
    let p = model::project(&mut tx, &auth, &project).await?;
    auth.authz
        .require_project("project.manage", p.id, &p.slug)?;
    let locked: i64 = sqlx::query_scalar("SELECT version FROM project WHERE id = $1 FOR UPDATE")
        .bind(p.id)
        .fetch_one(&mut *tx)
        .await?;
    check_version(expected, locked, "project", || p.json())?;
    if b.name
        .as_ref()
        .is_some_and(|n| n.trim().is_empty() || n.chars().count() > 200)
    {
        return Err(ApiError::validation_at("/name", "1..200 characters"));
    }
    let row = sqlx::query(sql!(
        "UPDATE project SET name = coalesce($2, name), description = coalesce($3, description), version = version + 1, updated_at = now()
          WHERE id = $1 RETURNING {}",
        model::PROJECT_COLS
    ))
    .bind(p.id)
    .bind(b.name.as_deref().map(str::trim))
    .bind(&b.description)
    .fetch_one(&mut *tx)
    .await?;
    let np = model::project_from(&row);
    audit::record(
        &mut tx,
        &auth.actor(),
        "project.update",
        &project_obj(&p),
        Some(p.json()),
        Some(np.json()),
        &Extra {
            comment: b.comment,
            ..Default::default()
        },
    )
    .await?;
    let body = project_with_envs(&mut tx, &auth, &np).await?;
    tx.commit().await?;
    Ok(json_etag(StatusCode::OK, &body, np.version))
}

#[derive(Deserialize)]
pub struct ConfirmQuery {
    confirm: Option<String>,
}

pub async fn delete_project(
    State(state): State<AppState>,
    auth: Auth,
    headers: HeaderMap,
    Path(project): Path<String>,
    Query(q): Query<ConfirmQuery>,
) -> ApiResult<Response> {
    let expected = if_match(&headers)?;
    let mut tx = state.pool.begin().await?;
    let p = model::project(&mut tx, &auth, &project).await?;
    auth.authz
        .require_project("project.manage", p.id, &p.slug)?;
    if q.confirm.as_deref() != Some(p.slug.as_str()) {
        return Err(ApiError::validation_at(
            "confirm",
            format!("pass ?confirm={} to delete the project", p.slug),
        ));
    }
    let locked: i64 = sqlx::query_scalar("SELECT version FROM project WHERE id = $1 FOR UPDATE")
        .bind(p.id)
        .fetch_one(&mut *tx)
        .await?;
    check_version(expected, locked, "project", || p.json())?;
    // A used segment cannot be deleted (FK); drop overrides first so the cascade is clean.
    sqlx::query("DELETE FROM segment_override WHERE project_id = $1")
        .bind(p.id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM project WHERE id = $1")
        .bind(p.id)
        .execute(&mut *tx)
        .await?;
    audit::record(
        &mut tx,
        &auth.actor(),
        "project.delete",
        &project_obj(&p),
        Some(p.json()),
        None,
        &Extra::default(),
    )
    .await?;
    tx.commit().await?;
    Ok(no_content())
}

// ---------------------------------------------------------------------------------------------
// Environments
// ---------------------------------------------------------------------------------------------

pub async fn list_envs(
    State(state): State<AppState>,
    auth: Auth,
    Path(project): Path<String>,
) -> ApiResult<Json<Value>> {
    let mut conn = state.pool.acquire().await?;
    let p = model::project(&mut conn, &auth, &project).await?;
    let envs = model::envs(&mut conn, &auth, &p).await?;
    Ok(Json(
        json!({ "items": envs.iter().map(|e| e.json(&p.slug)).collect::<Vec<_>>(), "next_cursor": null }),
    ))
}

#[derive(Deserialize)]
pub struct EnvCreate {
    slug: String,
    name: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    protected: Option<bool>,
    #[serde(default)]
    approval_required: Option<bool>,
    #[serde(default)]
    client_key: Option<String>,
    #[serde(default)]
    ui_group: Option<String>,
    #[serde(default)]
    sort_order: Option<i32>,
    #[serde(default)]
    trait_allowlist: Option<Vec<String>>,
    #[serde(default)]
    comment: Option<String>,
}

pub async fn create_env(
    State(state): State<AppState>,
    auth: Auth,
    Path(project): Path<String>,
    Body(b): Body<EnvCreate>,
) -> ApiResult<Response> {
    let mut tx = state.pool.begin().await?;
    let p = model::project(&mut tx, &auth, &project).await?;
    auth.authz
        .require_project("environment.manage", p.id, &p.slug)?;
    validate::slug(&b.slug, "environment slug")?;
    if b.client_key.is_some() && !auth.authz.org_has("project.create") {
        return Err(ApiError::forbidden(
            "project.create",
            "organisation (setting an explicit client_key)",
        ));
    }
    let key = b.client_key.clone().unwrap_or_else(crypto::new_client_key);
    let row = sqlx::query(sql!(
        "INSERT INTO environment (project_id, slug, name, description, protected, approval_required, client_key, ui_group,
                                  sort_order, trait_allowlist, created_by)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, coalesce($9, (SELECT coalesce(max(sort_order) + 1, 0) FROM environment WHERE project_id = $1)), $10, $11)
         RETURNING {}",
        model::ENV_COLS
    ))
    .bind(p.id)
    .bind(&b.slug)
    .bind(b.name.trim())
    .bind(b.description.clone().unwrap_or_default())
    .bind(b.protected.unwrap_or(false))
    .bind(b.approval_required.unwrap_or(false))
    .bind(&key)
    .bind(&b.ui_group)
    .bind(b.sort_order)
    .bind(&b.trait_allowlist)
    .bind(auth.user.id)
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| match ApiError::from(e) {
        err if err.kind == "already-exists" => ApiError::already_exists(format!("environment {}/{} (or its client key) already exists", p.slug, b.slug)),
        err => err,
    })?;
    let e = model::env_from(&row);
    sqlx::query(
        "INSERT INTO feature_state (project_id, feature_id, environment_id, enabled, value, updated_by_user, updated_by_token)
         SELECT $1, f.id, $2, false, NULL, $3, $4 FROM feature f WHERE f.project_id = $1",
    )
    .bind(p.id)
    .bind(e.id)
    .bind(auth.actor().user_id)
    .bind(auth.token_id())
    .execute(&mut *tx)
    .await?;
    audit::record(
        &mut tx,
        &auth.actor(),
        "environment.create",
        &env_obj(&p, &e),
        None,
        Some(e.json(&p.slug)),
        &Extra {
            comment: b.comment,
            ..Default::default()
        },
    )
    .await?;
    tx.commit().await?;
    Ok(json_etag(StatusCode::CREATED, &e.json(&p.slug), e.version))
}

pub async fn get_env(
    State(state): State<AppState>,
    auth: Auth,
    Path((project, env)): Path<(String, String)>,
) -> ApiResult<Response> {
    let mut conn = state.pool.acquire().await?;
    let p = model::project(&mut conn, &auth, &project).await?;
    let e = model::env(&mut conn, &auth, &p, &env).await?;
    Ok(json_etag(StatusCode::OK, &e.json(&p.slug), e.version))
}

#[derive(Deserialize)]
pub struct EnvPatch {
    name: Option<String>,
    description: Option<String>,
    #[serde(default, deserialize_with = "crate::ops::double_option")]
    ui_group: Option<Option<Value>>,
    sort_order: Option<i32>,
    protected: Option<bool>,
    approval_required: Option<bool>,
    #[serde(default, deserialize_with = "crate::ops::double_option")]
    trait_allowlist: Option<Option<Value>>,
    comment: Option<String>,
}

pub async fn patch_env(
    State(state): State<AppState>,
    auth: Auth,
    headers: HeaderMap,
    Path((project, env)): Path<(String, String)>,
    Body(b): Body<EnvPatch>,
) -> ApiResult<Response> {
    let expected = if_match(&headers)?;
    let mut tx = state.pool.begin().await?;
    let p = model::project(&mut tx, &auth, &project).await?;
    let e = model::env_for_update(&mut tx, &auth, &p, &env).await?;
    auth.authz
        .require_project("environment.manage", p.id, &p.slug)?;
    check_version(expected, e.version, "environment", || e.json(&p.slug))?;
    if (b.protected == Some(false) && e.protected) && !validate::has_comment(&b.comment) {
        return Err(ApiError::comment_required(&format!(
            "{}/{}",
            p.slug, e.slug
        )));
    }
    let allowlist: Option<Option<Vec<String>>> = match b.trait_allowlist {
        None => None,
        Some(None) => Some(None),
        Some(Some(v)) => Some(Some(serde_json::from_value(v).map_err(|_| {
            ApiError::validation_at("/trait_allowlist", "array of strings or null")
        })?)),
    };
    let ui_group: Option<Option<String>> = match b.ui_group {
        None => None,
        Some(None) => Some(None),
        Some(Some(Value::String(s))) => Some(Some(s)),
        Some(Some(_)) => return Err(ApiError::validation_at("/ui_group", "string or null")),
    };
    let protected = b.protected.unwrap_or(e.protected);
    let approval = if protected {
        b.approval_required.unwrap_or(e.approval_required)
    } else {
        false
    };
    if b.approval_required == Some(true) && !protected {
        return Err(ApiError::validation_at(
            "/approval_required",
            "only protected environments can require approval",
        ));
    }
    let row = sqlx::query(sql!(
        "UPDATE environment SET name = coalesce($2, name), description = coalesce($3, description),
                ui_group = CASE WHEN $4 THEN $5 ELSE ui_group END, sort_order = coalesce($6, sort_order),
                protected = $7, approval_required = $8,
                trait_allowlist = CASE WHEN $9 THEN $10 ELSE trait_allowlist END,
                version = version + 1, updated_at = now()
          WHERE id = $1 RETURNING {}",
        model::ENV_COLS
    ))
    .bind(e.id)
    .bind(b.name.as_deref().map(str::trim))
    .bind(&b.description)
    .bind(ui_group.is_some())
    .bind(ui_group.flatten())
    .bind(b.sort_order)
    .bind(protected)
    .bind(approval)
    .bind(allowlist.is_some())
    .bind(allowlist.flatten())
    .fetch_one(&mut *tx)
    .await?;
    let ne = model::env_from(&row);
    audit::record(
        &mut tx,
        &auth.actor(),
        "environment.update",
        &env_obj(&p, &e),
        Some(e.json(&p.slug)),
        Some(ne.json(&p.slug)),
        &Extra {
            comment: b.comment,
            ..Default::default()
        },
    )
    .await?;
    tx.commit().await?;
    Ok(json_etag(StatusCode::OK, &ne.json(&p.slug), ne.version))
}

pub async fn delete_env(
    State(state): State<AppState>,
    auth: Auth,
    headers: HeaderMap,
    Path((project, env)): Path<(String, String)>,
    Query(q): Query<ConfirmQuery>,
) -> ApiResult<Response> {
    let expected = if_match(&headers)?;
    let mut tx = state.pool.begin().await?;
    let p = model::project(&mut tx, &auth, &project).await?;
    let e = model::env_for_update(&mut tx, &auth, &p, &env).await?;
    auth.authz
        .require_project("environment.manage", p.id, &p.slug)?;
    check_version(expected, e.version, "environment", || e.json(&p.slug))?;
    if q.confirm.as_deref() != Some(e.slug.as_str()) {
        return Err(ApiError::validation_at(
            "confirm",
            format!("pass ?confirm={} to delete the environment", e.slug),
        ));
    }
    if e.protected {
        return Err(ApiError::invalid_state(
            "protected environments cannot be deleted; unprotect first",
        ));
    }
    sqlx::query("DELETE FROM environment WHERE id = $1")
        .bind(e.id)
        .execute(&mut *tx)
        .await?;
    audit::record(
        &mut tx,
        &auth.actor(),
        "environment.delete",
        &env_obj(&p, &e),
        Some(e.json(&p.slug)),
        None,
        &Extra::default(),
    )
    .await?;
    tx.commit().await?;
    Ok(no_content())
}

#[derive(Deserialize)]
pub struct CloneBody {
    slug: String,
    name: String,
    #[serde(default)]
    include: Vec<String>,
    #[serde(default)]
    comment: Option<String>,
}

pub async fn clone_env(
    State(state): State<AppState>,
    auth: Auth,
    Path((project, env)): Path<(String, String)>,
    Body(b): Body<CloneBody>,
) -> ApiResult<Response> {
    let mut tx = state.pool.begin().await?;
    let p = model::project(&mut tx, &auth, &project).await?;
    let src = model::env(&mut tx, &auth, &p, &env).await?;
    auth.authz
        .require_project("environment.manage", p.id, &p.slug)?;
    validate::slug(&b.slug, "environment slug")?;
    for i in &b.include {
        if !matches!(
            i.as_str(),
            "states" | "segment_overrides" | "identity_overrides"
        ) {
            return Err(ApiError::validation_at(
                "/include",
                "states, segment_overrides, identity_overrides",
            ));
        }
    }
    let row = sqlx::query(sql!(
        "INSERT INTO environment (project_id, slug, name, description, ui_group, sort_order, trait_allowlist, client_key, created_by)
         SELECT project_id, $2, $3, description, ui_group, (SELECT max(sort_order) + 1 FROM environment WHERE project_id = $4), trait_allowlist, $5, $6
           FROM environment WHERE id = $1 RETURNING {}",
        model::ENV_COLS
    ))
    .bind(src.id)
    .bind(&b.slug)
    .bind(b.name.trim())
    .bind(p.id)
    .bind(crypto::new_client_key())
    .bind(auth.user.id)
    .fetch_one(&mut *tx)
    .await?;
    let e = model::env_from(&row);
    let with_states = b.include.iter().any(|i| i == "states");
    sqlx::query(
        "INSERT INTO feature_state (project_id, feature_id, environment_id, enabled, value, updated_by_user, updated_by_token)
         SELECT project_id, feature_id, $2, CASE WHEN $3 THEN enabled ELSE false END, CASE WHEN $3 THEN value END, $4, $5
           FROM feature_state WHERE environment_id = $1",
    )
    .bind(src.id)
    .bind(e.id)
    .bind(with_states)
    .bind(auth.actor().user_id)
    .bind(auth.token_id())
    .execute(&mut *tx)
    .await?;
    if b.include.iter().any(|i| i == "segment_overrides") {
        sqlx::query(
            "INSERT INTO segment_override (project_id, feature_id, environment_id, segment_id, enabled, value, priority, created_by_user, created_by_token)
             SELECT project_id, feature_id, $2, segment_id, enabled, value, priority, $3, $4 FROM segment_override WHERE environment_id = $1",
        )
        .bind(src.id)
        .bind(e.id)
        .bind(auth.actor().user_id)
        .bind(auth.token_id())
        .execute(&mut *tx)
        .await?;
    }
    if b.include.iter().any(|i| i == "identity_overrides") {
        sqlx::query(
            "INSERT INTO identity_override (project_id, feature_id, environment_id, identifier, enabled, value, comment, expires_at, created_by_user, created_by_token)
             SELECT project_id, feature_id, $2, identifier, enabled, value, comment, expires_at, $3, $4 FROM identity_override
              WHERE environment_id = $1 AND (expires_at IS NULL OR expires_at > now())",
        )
        .bind(src.id)
        .bind(e.id)
        .bind(auth.actor().user_id)
        .bind(auth.token_id())
        .execute(&mut *tx)
        .await?;
    }
    let mut after = e.json(&p.slug);
    after["cloned_from"] = json!(src.slug);
    after["include"] = json!(b.include);
    audit::record(
        &mut tx,
        &auth.actor(),
        "environment.clone",
        &env_obj(&p, &e),
        None,
        Some(after),
        &Extra {
            comment: b.comment,
            ..Default::default()
        },
    )
    .await?;
    tx.commit().await?;
    Ok(json_etag(StatusCode::CREATED, &e.json(&p.slug), e.version))
}

// ---------------------------------------------------------------------------------------------
// Keys
// ---------------------------------------------------------------------------------------------

fn keys_json(auth: &Auth, p: &ProjectRow, e: &EnvRow) -> Value {
    let mut j = json!({
        "client_key": e.client_key, "previous_client_key": e.previous_client_key,
        "previous_client_key_expires_at": e.previous_client_key_expires_at, "server_key": null,
    });
    if auth.authz.env_has("key.manage_server", p.id, e.id) {
        j["server_key"] = e.server_key_prefix.as_ref().map_or(
            Value::Null,
            |pfx| json!({ "prefix": pfx, "created_at": null }),
        );
    }
    j
}

pub async fn get_keys(
    State(state): State<AppState>,
    auth: Auth,
    Path((project, env)): Path<(String, String)>,
) -> ApiResult<Response> {
    let mut tx = state.pool.begin().await?;
    let p = model::project(&mut tx, &auth, &project).await?;
    let e = model::env(&mut tx, &auth, &p, &env).await?;
    let label = format!("{}/{}", p.slug, e.slug);
    auth.authz
        .require_env("key.read_client", p.id, e.id, &label)?;
    audit::record(
        &mut tx,
        &auth.actor(),
        "environment_key.view",
        &env_obj(&p, &e),
        None,
        Some(json!({ "key": "client" })),
        &Extra::default(),
    )
    .await?;
    tx.commit().await?;
    let mut body = keys_json(&auth, &p, &e);
    body["runtime_url"] = json!(
        state
            .cfg
            .runtime_public_url
            .as_deref()
            .map(|u| format!("{}/api/v1/", u.trim_end_matches('/')))
    );
    Ok(json_etag(StatusCode::OK, &body, e.version))
}

#[derive(Deserialize)]
pub struct RotateBody {
    #[serde(default)]
    grace_hours: Option<i64>,
    #[serde(default)]
    force: bool,
    #[serde(default)]
    comment: Option<String>,
}

pub async fn rotate_client_key(
    State(state): State<AppState>,
    auth: Auth,
    Path((project, env)): Path<(String, String)>,
    Body(b): Body<RotateBody>,
) -> ApiResult<Response> {
    let mut tx = state.pool.begin().await?;
    let p = model::project(&mut tx, &auth, &project).await?;
    let e = model::env_for_update(&mut tx, &auth, &p, &env).await?;
    auth.authz.require_env(
        "key.rotate_client",
        p.id,
        e.id,
        &format!("{}/{}", p.slug, e.slug),
    )?;
    if !validate::has_comment(&b.comment) {
        return Err(ApiError::comment_required(&format!(
            "{}/{}",
            p.slug, e.slug
        )));
    }
    let grace = b.grace_hours.unwrap_or(168);
    if !(0..=720).contains(&grace) {
        return Err(ApiError::validation_at("/grace_hours", "0..720"));
    }
    if e.previous_client_key_expires_at
        .is_some_and(|t| t > chrono::Utc::now())
        && !b.force
    {
        return Err(ApiError::invalid_state(
            "a previous key is still in its grace period; pass force: true to replace it",
        ));
    }
    let new_key = crypto::new_client_key();
    let row = sqlx::query(sql!(
        "UPDATE environment SET client_key = $2,
                previous_client_key = CASE WHEN $3 > 0 THEN client_key END,
                previous_client_key_expires_at = CASE WHEN $3 > 0 THEN now() + make_interval(hours => $3::int) END,
                version = version + 1, updated_at = now()
          WHERE id = $1 RETURNING {}",
        model::ENV_COLS
    ))
    .bind(e.id)
    .bind(&new_key)
    .bind(grace as i32)
    .fetch_one(&mut *tx)
    .await?;
    let ne = model::env_from(&row);
    let short = |k: &Option<String>| k.as_ref().map(|k| format!("{}…", &k[..k.len().min(9)]));
    audit::record(
        &mut tx,
        &auth.actor(),
        "environment_key.rotate",
        &env_obj(&p, &e),
        Some(json!({ "kind": "client", "client_key": short(&Some(e.client_key.clone())), "version": e.version })),
        Some(json!({ "kind": "client", "client_key": short(&Some(ne.client_key.clone())), "previous_until": ne.previous_client_key_expires_at, "version": ne.version })),
        &Extra { comment: b.comment, ..Default::default() },
    )
    .await?;
    let group = audit::group_id(&mut tx).await?;
    tx.commit().await?;
    Ok(with_group(
        json_etag(StatusCode::OK, &keys_json(&auth, &p, &ne), ne.version),
        Some(&group),
    ))
}

#[derive(Deserialize, Default)]
pub struct CommentBody {
    #[serde(default)]
    pub comment: Option<String>,
}

pub async fn expire_previous_key(
    State(state): State<AppState>,
    auth: Auth,
    headers: HeaderMap,
    Path((project, env)): Path<(String, String)>,
    Body(body): Body<CommentBody>,
) -> ApiResult<Response> {
    let expected = if_match(&headers)?;
    let comment = body.comment;
    let mut tx = state.pool.begin().await?;
    let p = model::project(&mut tx, &auth, &project).await?;
    let e = model::env_for_update(&mut tx, &auth, &p, &env).await?;
    auth.authz.require_env(
        "key.rotate_client",
        p.id,
        e.id,
        &format!("{}/{}", p.slug, e.slug),
    )?;
    check_version(expected, e.version, "environment", || e.json(&p.slug))?;
    if e.previous_client_key.is_none() {
        return Err(ApiError::not_found("previous client key"));
    }
    sqlx::query("UPDATE environment SET previous_client_key = NULL, previous_client_key_expires_at = NULL, version = version + 1, updated_at = now() WHERE id = $1")
        .bind(e.id)
        .execute(&mut *tx)
        .await?;
    audit::record(
        &mut tx,
        &auth.actor(),
        "environment_key.expire_previous",
        &env_obj(&p, &e),
        Some(json!({ "previous_until": e.previous_client_key_expires_at })),
        Some(json!({ "previous_until": null })),
        &Extra {
            comment,
            ..Default::default()
        },
    )
    .await?;
    tx.commit().await?;
    Ok(no_content())
}

pub async fn rotate_server_key(
    State(state): State<AppState>,
    auth: Auth,
    Path((project, env)): Path<(String, String)>,
    Body(body): Body<CommentBody>,
) -> ApiResult<Response> {
    let comment = body.comment;
    let mut tx = state.pool.begin().await?;
    let p = model::project(&mut tx, &auth, &project).await?;
    let e = model::env_for_update(&mut tx, &auth, &p, &env).await?;
    auth.authz.require_env(
        "key.manage_server",
        p.id,
        e.id,
        &format!("{}/{}", p.slug, e.slug),
    )?;
    let (key, prefix, hash) = crypto::new_server_key();
    sqlx::query("UPDATE environment SET server_key_hash = $2, server_key_prefix = $3, version = version + 1, updated_at = now() WHERE id = $1")
        .bind(e.id)
        .bind(hash.as_slice())
        .bind(&prefix)
        .execute(&mut *tx)
        .await?;
    audit::record(
        &mut tx,
        &auth.actor(),
        "environment_key.rotate",
        &env_obj(&p, &e),
        Some(json!({ "kind": "server", "prefix": e.server_key_prefix })),
        Some(json!({ "kind": "server", "prefix": prefix })),
        &Extra {
            comment,
            ..Default::default()
        },
    )
    .await?;
    tx.commit().await?;
    Ok((
        StatusCode::OK,
        Json(json!({ "server_key": key, "prefix": prefix })),
    )
        .into_response())
}

pub async fn delete_server_key(
    State(state): State<AppState>,
    auth: Auth,
    Path((project, env)): Path<(String, String)>,
) -> ApiResult<Response> {
    let mut tx = state.pool.begin().await?;
    let p = model::project(&mut tx, &auth, &project).await?;
    let e = model::env_for_update(&mut tx, &auth, &p, &env).await?;
    auth.authz.require_env(
        "key.manage_server",
        p.id,
        e.id,
        &format!("{}/{}", p.slug, e.slug),
    )?;
    if e.server_key_prefix.is_none() {
        return Err(ApiError::not_found("server key"));
    }
    sqlx::query("UPDATE environment SET server_key_hash = NULL, server_key_prefix = NULL, version = version + 1, updated_at = now() WHERE id = $1")
        .bind(e.id)
        .execute(&mut *tx)
        .await?;
    audit::record(
        &mut tx,
        &auth.actor(),
        "environment_key.rotate",
        &env_obj(&p, &e),
        Some(json!({ "kind": "server", "prefix": e.server_key_prefix })),
        Some(json!({ "kind": "server", "prefix": null })),
        &Extra::default(),
    )
    .await?;
    tx.commit().await?;
    Ok(no_content())
}
