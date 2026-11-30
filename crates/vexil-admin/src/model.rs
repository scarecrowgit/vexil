//! Row types, lookups by slug/name with visibility checks, and JSON renderers.

use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sqlx::postgres::PgRow;
use sqlx::{PgConnection, Row};
use vexil_core::value::ValueKind;

use crate::auth::Auth;
use crate::error::{ApiError, ApiResult};
use crate::validate;

#[derive(Clone, Debug)]
pub struct ProjectRow {
    pub id: i64,
    pub slug: String,
    pub name: String,
    pub description: String,
    pub created_at: DateTime<Utc>,
    pub version: i64,
}

pub const PROJECT_COLS: &str = "id, slug, name, description, created_at, version";

pub fn project_from(r: &PgRow) -> ProjectRow {
    ProjectRow {
        id: r.get("id"),
        slug: r.get("slug"),
        name: r.get("name"),
        description: r.get("description"),
        created_at: r.get("created_at"),
        version: r.get("version"),
    }
}

impl ProjectRow {
    pub fn json(&self) -> Value {
        json!({
            "id": self.id, "slug": self.slug, "name": self.name,
            "description": self.description, "created_at": self.created_at, "version": self.version,
        })
    }
}

#[derive(Clone, Debug)]
pub struct EnvRow {
    pub id: i64,
    pub project_id: i64,
    pub slug: String,
    pub name: String,
    pub description: String,
    pub ui_group: Option<String>,
    pub sort_order: i32,
    pub protected: bool,
    pub approval_required: bool,
    pub trait_allowlist: Option<Vec<String>>,
    pub revision: i64,
    pub client_key: String,
    pub previous_client_key: Option<String>,
    pub previous_client_key_expires_at: Option<DateTime<Utc>>,
    pub server_key_prefix: Option<String>,
    pub created_at: DateTime<Utc>,
    pub version: i64,
}

pub const ENV_COLS: &str = "id, project_id, slug, name, description, ui_group, sort_order, protected, \
    approval_required, trait_allowlist, revision, client_key, previous_client_key, previous_client_key_expires_at, \
    server_key_prefix, created_at, version";

pub fn env_from(r: &PgRow) -> EnvRow {
    EnvRow {
        id: r.get("id"),
        project_id: r.get("project_id"),
        slug: r.get("slug"),
        name: r.get("name"),
        description: r.get("description"),
        ui_group: r.get("ui_group"),
        sort_order: r.get("sort_order"),
        protected: r.get("protected"),
        approval_required: r.get("approval_required"),
        trait_allowlist: r.get("trait_allowlist"),
        revision: r.get("revision"),
        client_key: r.get("client_key"),
        previous_client_key: r.get("previous_client_key"),
        previous_client_key_expires_at: r.get("previous_client_key_expires_at"),
        server_key_prefix: r.get("server_key_prefix"),
        created_at: r.get("created_at"),
        version: r.get("version"),
    }
}

impl EnvRow {
    pub fn json(&self, project: &str) -> Value {
        json!({
            "id": self.id, "project": project, "slug": self.slug, "name": self.name,
            "description": self.description, "ui_group": self.ui_group, "sort_order": self.sort_order,
            "protected": self.protected, "approval_required": self.approval_required,
            "trait_allowlist": self.trait_allowlist, "revision": self.revision,
            "created_at": self.created_at, "version": self.version,
        })
    }
}

#[derive(Clone, Debug)]
pub struct FeatureRow {
    pub id: i64,
    pub project_id: i64,
    pub name: String,
    pub description: String,
    pub value_kind: ValueKind,
    pub value_schema: Option<Value>,
    pub legacy_name: bool,
    pub archived_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub created_by: Option<i64>,
    pub updated_at: DateTime<Utc>,
    pub version: i64,
}

pub const FEATURE_COLS: &str = "id, project_id, name, description, value_kind, value_schema, legacy_name, \
    archived_at, created_at, created_by, updated_at, version";

pub fn feature_from(r: &PgRow) -> FeatureRow {
    FeatureRow {
        id: r.get("id"),
        project_id: r.get("project_id"),
        name: r.get("name"),
        description: r.get("description"),
        value_kind: r
            .get::<&str, _>("value_kind")
            .parse()
            .unwrap_or(ValueKind::BooleanOnly),
        value_schema: r.get("value_schema"),
        legacy_name: r.get("legacy_name"),
        archived_at: r.get("archived_at"),
        created_at: r.get("created_at"),
        created_by: r.get("created_by"),
        updated_at: r.get("updated_at"),
        version: r.get("version"),
    }
}

impl FeatureRow {
    /// The audited snapshot of a feature (owners included by the caller).
    pub fn audit_json(&self, owners: &[i64]) -> Value {
        json!({
            "name": self.name, "description": self.description, "value_kind": self.value_kind,
            "value_schema": self.value_schema, "owners": owners, "archived": self.archived_at.is_some(),
            "legacy_name": self.legacy_name, "version": self.version,
        })
    }
}

/// A project the caller can see, or 404.
pub async fn project(conn: &mut PgConnection, auth: &Auth, slug: &str) -> ApiResult<ProjectRow> {
    let row = sqlx::query(sql!("SELECT {PROJECT_COLS} FROM project WHERE slug = $1"))
        .bind(slug)
        .fetch_optional(&mut *conn)
        .await?
        .map(|r| project_from(&r));
    match row {
        Some(p) if auth.authz.can_see_project(p.id) => Ok(p),
        _ => Err(ApiError::not_found(format!("project {slug}"))),
    }
}

/// An environment the caller can see, or 404.
pub async fn env(
    conn: &mut PgConnection,
    auth: &Auth,
    p: &ProjectRow,
    slug: &str,
) -> ApiResult<EnvRow> {
    let row = sqlx::query(sql!(
        "SELECT {ENV_COLS} FROM environment WHERE project_id = $1 AND slug = $2"
    ))
    .bind(p.id)
    .bind(slug)
    .fetch_optional(&mut *conn)
    .await?
    .map(|r| env_from(&r));
    match row {
        Some(e) if auth.authz.env_role(p.id, e.id).is_some() => Ok(e),
        _ => Err(ApiError::not_found(format!(
            "environment {}/{slug}",
            p.slug
        ))),
    }
}

/// Same as [`env`] but locks the row (writes to keys and settings).
pub async fn env_for_update(
    conn: &mut PgConnection,
    auth: &Auth,
    p: &ProjectRow,
    slug: &str,
) -> ApiResult<EnvRow> {
    let row = sqlx::query(sql!(
        "SELECT {ENV_COLS} FROM environment WHERE project_id = $1 AND slug = $2 FOR UPDATE"
    ))
    .bind(p.id)
    .bind(slug)
    .fetch_optional(&mut *conn)
    .await?
    .map(|r| env_from(&r));
    match row {
        Some(e) if auth.authz.env_role(p.id, e.id).is_some() => Ok(e),
        _ => Err(ApiError::not_found(format!(
            "environment {}/{slug}",
            p.slug
        ))),
    }
}

/// All environments of a project visible to the caller, in display order.
pub async fn envs(conn: &mut PgConnection, auth: &Auth, p: &ProjectRow) -> ApiResult<Vec<EnvRow>> {
    let rows = sqlx::query(sql!(
        "SELECT {ENV_COLS} FROM environment WHERE project_id = $1 ORDER BY sort_order, id"
    ))
    .bind(p.id)
    .fetch_all(&mut *conn)
    .await?;
    Ok(rows
        .iter()
        .map(env_from)
        .filter(|e| auth.authz.env_role(p.id, e.id).is_some())
        .collect())
}

pub async fn feature(conn: &mut PgConnection, p: &ProjectRow, name: &str) -> ApiResult<FeatureRow> {
    sqlx::query(sql!(
        "SELECT {FEATURE_COLS} FROM feature WHERE project_id = $1 AND name = $2"
    ))
    .bind(p.id)
    .bind(name)
    .fetch_optional(&mut *conn)
    .await?
    .map(|r| feature_from(&r))
    .ok_or_else(|| ApiError::not_found(format!("feature {}/{name}", p.slug)))
}

pub async fn feature_for_update(
    conn: &mut PgConnection,
    p: &ProjectRow,
    name: &str,
) -> ApiResult<FeatureRow> {
    sqlx::query(sql!(
        "SELECT {FEATURE_COLS} FROM feature WHERE project_id = $1 AND name = $2 FOR UPDATE"
    ))
    .bind(p.id)
    .bind(name)
    .fetch_optional(&mut *conn)
    .await?
    .map(|r| feature_from(&r))
    .ok_or_else(|| ApiError::not_found(format!("feature {}/{name}", p.slug)))
}

pub async fn owners(conn: &mut PgConnection, feature_id: i64) -> ApiResult<Vec<Value>> {
    let rows = sqlx::query(
        "SELECT u.id, u.email, u.name FROM feature_owner o JOIN app_user u ON u.id = o.user_id
          WHERE o.feature_id = $1 ORDER BY u.name, u.id",
    )
    .bind(feature_id)
    .fetch_all(&mut *conn)
    .await?;
    Ok(rows
        .iter()
        .map(|r| json!({ "id": r.get::<i64, _>("id"), "email": r.get::<Option<String>, _>("email"), "name": r.get::<String, _>("name") }))
        .collect())
}

pub async fn owner_ids(conn: &mut PgConnection, feature_id: i64) -> ApiResult<Vec<i64>> {
    Ok(sqlx::query_scalar(
        "SELECT user_id FROM feature_owner WHERE feature_id = $1 ORDER BY user_id",
    )
    .bind(feature_id)
    .fetch_all(&mut *conn)
    .await?)
}

pub async fn archive_min_days(conn: &mut PgConnection) -> ApiResult<i32> {
    Ok(
        sqlx::query_scalar("SELECT archive_min_days FROM organisation")
            .fetch_one(&mut *conn)
            .await?,
    )
}

pub async fn feature_json(
    conn: &mut PgConnection,
    p: &ProjectRow,
    f: &FeatureRow,
) -> ApiResult<Value> {
    let owners = owners(conn, f.id).await?;
    let min_days = archive_min_days(conn).await?;
    let created_by = match f.created_by {
        Some(uid) => sqlx::query("SELECT id, name FROM app_user WHERE id = $1")
            .bind(uid)
            .fetch_optional(&mut *conn)
            .await?
            .map(|r| json!({ "kind": "user", "id": r.get::<i64, _>("id"), "name": r.get::<String, _>("name") })),
        None => None,
    };
    let last_changed_at: Option<DateTime<Utc>> = sqlx::query_scalar(
        "SELECT last_changed_at FROM v_feature_last_change WHERE feature_id = $1",
    )
    .bind(f.id)
    .fetch_optional(&mut *conn)
    .await?
    .flatten();
    Ok(json!({
        "id": f.id, "project": p.slug, "name": f.name, "description": f.description, "owners": owners,
        "value_kind": f.value_kind, "value_schema": f.value_schema, "legacy_name": f.legacy_name,
        "archived": f.archived_at.is_some(), "archived_at": f.archived_at,
        "deletable_after": f.archived_at.map(|a| a + chrono::Duration::days(min_days as i64)),
        "created_at": f.created_at, "created_by": created_by, "updated_at": f.updated_at,
        "last_changed_at": last_changed_at, "version": f.version,
    }))
}

/// Requires a comment on protected environments (05 §2).
pub fn require_comment(env: &EnvRow, project: &str, comment: &Option<String>) -> ApiResult<()> {
    if env.protected && !validate::has_comment(comment) {
        return Err(ApiError::comment_required(&format!(
            "{project}/{}",
            env.slug
        )));
    }
    Ok(())
}

/// Direct writes to an environment with 4-eyes on are refused (05 §15).
pub fn require_no_approval(env: &EnvRow, project: &str, via_change_request: bool) -> ApiResult<()> {
    if env.approval_required && !via_change_request {
        return Err(ApiError::approval_required(&format!(
            "{project}/{}",
            env.slug
        )));
    }
    Ok(())
}

pub fn actor_json(
    user_id: Option<i64>,
    user_name: Option<String>,
    token_id: Option<i64>,
    token_name: Option<String>,
) -> Value {
    match (token_id, user_id) {
        (Some(t), _) => json!({ "kind": "token", "id": t, "name": token_name }),
        (None, Some(u)) => json!({ "kind": "user", "id": u, "name": user_name }),
        _ => json!({ "kind": "system", "id": null, "name": "system" }),
    }
}

/// Current revisions of the given environments, as `project/env=rev` pairs.
pub async fn revisions(conn: &mut PgConnection, env_ids: &[i64]) -> ApiResult<Vec<(String, i64)>> {
    let rows = sqlx::query(
        "SELECT p.slug || '/' || e.slug AS k, e.revision FROM environment e JOIN project p ON p.id = e.project_id
          WHERE e.id = ANY($1) ORDER BY 1",
    )
    .bind(env_ids)
    .fetch_all(&mut *conn)
    .await?;
    Ok(rows
        .iter()
        .map(|r| (r.get::<String, _>("k"), r.get::<i64, _>("revision")))
        .collect())
}
