//! Segments and the segment tester (05 §12, 06 §3.3).

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{PgConnection, Row};

use crate::audit::{self, Obj};
use crate::auth::Auth;
use crate::error::{ApiError, ApiResult};
use crate::http::{Body, check_version, if_match, json_etag, no_content, with_group};
use crate::model::{self, ProjectRow};
use crate::ops::WriteCtx;
use crate::state::AppState;
use crate::validate;

struct SegRow {
    id: i64,
    name: String,
    description: String,
    rules: Value,
    updated_at: DateTime<Utc>,
    version: i64,
}

async fn load(
    conn: &mut PgConnection,
    p: &ProjectRow,
    name: &str,
    lock: bool,
) -> ApiResult<SegRow> {
    let lock = if lock { " FOR UPDATE" } else { "" };
    let r = sqlx::query(sql!("SELECT id, name, description, rules, updated_at, version FROM segment WHERE project_id = $1 AND name = $2{lock}"))
        .bind(p.id)
        .bind(name)
        .fetch_optional(&mut *conn)
        .await?
        .ok_or_else(|| ApiError::not_found(format!("segment {}/{name}", p.slug)))?;
    Ok(SegRow {
        id: r.get("id"),
        name: r.get("name"),
        description: r.get("description"),
        rules: r.get("rules"),
        updated_at: r.get("updated_at"),
        version: r.get("version"),
    })
}

/// Overrides using a segment, in environments the caller can see: (env id, env slug, feature, priority, protected, approval).
async fn used_by(
    conn: &mut PgConnection,
    segment_id: i64,
) -> ApiResult<Vec<(i64, String, String, i32, bool, bool)>> {
    let rows = sqlx::query(
        "SELECT e.id, e.slug, f.name, so.priority, e.protected, e.approval_required FROM segment_override so
           JOIN environment e ON e.id = so.environment_id JOIN feature f ON f.id = so.feature_id
          WHERE so.segment_id = $1 ORDER BY f.name, e.slug",
    )
    .bind(segment_id)
    .fetch_all(&mut *conn)
    .await?;
    Ok(rows
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4), r.get(5)))
        .collect())
}

fn seg_json(p: &ProjectRow, s: &SegRow, used: Option<Value>) -> Value {
    json!({
        "id": s.id, "project": p.slug, "name": s.name, "description": s.description,
        "rules": validate::rules_to_api(&s.rules), "used_by": used, "updated_at": s.updated_at, "version": s.version,
    })
}

fn audit_json(s: &SegRow) -> Value {
    json!({ "name": s.name, "description": s.description, "rules": s.rules, "version": s.version })
}

fn seg_obj(p: &ProjectRow, s: &SegRow) -> Obj {
    Obj {
        kind: "segment",
        id: Some(s.id),
        project: Some(p.slug.clone()),
        segment: Some(s.name.clone()),
        project_id: Some(p.id),
        ..Default::default()
    }
}

pub async fn list(
    State(state): State<AppState>,
    auth: Auth,
    Path(project): Path<String>,
) -> ApiResult<Json<Value>> {
    let mut conn = state.pool.acquire().await?;
    let p = model::project(&mut conn, &auth, &project).await?;
    auth.authz.require_project("project.read", p.id, &p.slug)?;
    let rows = sqlx::query(
        "SELECT s.id, s.name, s.description, s.rules, s.updated_at, s.version,
                (SELECT count(*) FROM segment_override so WHERE so.segment_id = s.id) AS used
           FROM segment s WHERE s.project_id = $1 ORDER BY s.name",
    )
    .bind(p.id)
    .fetch_all(&mut *conn)
    .await?;
    // All overrides of the project's segments in one query (Segment.used_by, openapi).
    let uses = sqlx::query(
        "SELECT so.segment_id, f.name AS feature, e.slug AS environment, so.priority
           FROM segment_override so
           JOIN environment e ON e.id = so.environment_id JOIN feature f ON f.id = so.feature_id
          WHERE e.project_id = $1 ORDER BY f.name, e.slug",
    )
    .bind(p.id)
    .fetch_all(&mut *conn)
    .await?;
    let items: Vec<Value> = rows
        .iter()
        .map(|r| {
            let s = SegRow {
                id: r.get("id"),
                name: r.get("name"),
                description: r.get("description"),
                rules: r.get("rules"),
                updated_at: r.get("updated_at"),
                version: r.get("version"),
            };
            let used: Vec<Value> = uses
                .iter()
                .filter(|u| u.get::<i64, _>("segment_id") == s.id)
                .map(|u| {
                    json!({
                        "feature": u.get::<String, _>("feature"),
                        "environment": u.get::<String, _>("environment"),
                        "priority": u.get::<i32, _>("priority"),
                    })
                })
                .collect();
            let mut j = seg_json(&p, &s, Some(Value::Array(used)));
            j["used_by_count"] = json!(r.get::<i64, _>("used"));
            j
        })
        .collect();
    Ok(Json(json!({ "items": items, "next_cursor": null })))
}

#[derive(Deserialize)]
pub struct SegCreate {
    name: String,
    #[serde(default)]
    description: Option<String>,
    rules: Value,
    #[serde(default)]
    comment: Option<String>,
}

pub async fn create(
    State(state): State<AppState>,
    auth: Auth,
    Path(project): Path<String>,
    Body(b): Body<SegCreate>,
) -> ApiResult<Response> {
    validate::segment_name(&b.name)?;
    let rules = validate::rules_to_storage(&b.rules)?;
    let mut tx = state.pool.begin().await?;
    let p = model::project(&mut tx, &auth, &project).await?;
    auth.authz.require_project("segment.write", p.id, &p.slug)?;
    sqlx::query("INSERT INTO segment (project_id, name, description, rules, created_by) VALUES ($1, $2, $3, $4, $5)")
        .bind(p.id)
        .bind(&b.name)
        .bind(b.description.clone().unwrap_or_default())
        .bind(&rules)
        .bind(auth.user.id)
        .execute(&mut *tx)
        .await
        .map_err(|e| match ApiError::from(e) {
            err if err.kind == "already-exists" => ApiError::already_exists(format!("segment {}/{} already exists", p.slug, b.name)),
            err => err,
        })?;
    let s = load(&mut tx, &p, &b.name, false).await?;
    let ctx = WriteCtx::new(&auth, &state.cfg, b.comment);
    audit::record(
        &mut tx,
        &ctx.actor,
        "segment.create",
        &seg_obj(&p, &s),
        None,
        Some(audit_json(&s)),
        &ctx.extra(),
    )
    .await?;
    let group = audit::group_id(&mut tx).await?;
    tx.commit().await?;
    Ok(with_group(
        json_etag(
            StatusCode::CREATED,
            &seg_json(&p, &s, Some(json!([]))),
            s.version,
        ),
        Some(&group),
    ))
}

fn used_json(used: &[(i64, String, String, i32, bool, bool)]) -> Value {
    Value::Array(
        used.iter()
            .map(|u| json!({ "feature": u.2, "environment": u.1, "priority": u.3 }))
            .collect(),
    )
}

pub async fn get_one(
    State(state): State<AppState>,
    auth: Auth,
    Path((project, segment)): Path<(String, String)>,
) -> ApiResult<Response> {
    let mut conn = state.pool.acquire().await?;
    let p = model::project(&mut conn, &auth, &project).await?;
    auth.authz.require_project("project.read", p.id, &p.slug)?;
    let s = load(&mut conn, &p, &segment, false).await?;
    let used: Vec<_> = used_by(&mut conn, s.id)
        .await?
        .into_iter()
        .filter(|u| auth.authz.env_role(p.id, u.0).is_some())
        .collect();
    Ok(json_etag(
        StatusCode::OK,
        &seg_json(&p, &s, Some(used_json(&used))),
        s.version,
    ))
}

#[derive(Deserialize)]
pub struct SegPatch {
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    rules: Option<Value>,
    #[serde(default)]
    comment: Option<String>,
}

/// A rule change reaches every environment using the segment (06 §3.3).
fn check_reach(
    auth: &Auth,
    p: &ProjectRow,
    used: &[(i64, String, String, i32, bool, bool)],
    comment: &Option<String>,
) -> ApiResult<()> {
    let restricted: Vec<&String> = used
        .iter()
        .filter(|u| !auth.authz.env_has("segment_override.write", p.id, u.0))
        .map(|u| &u.1)
        .collect();
    if !restricted.is_empty() {
        let mut envs: Vec<&String> = restricted;
        envs.dedup();
        return Err(ApiError::forbidden(
            "segment_override.write",
            "environments using this segment",
        )
        .with("reason", "segment_in_use_in_restricted_env")
        .with("environments", json!(envs)));
    }
    if let Some(u) = used.iter().find(|u| u.5) {
        return Err(ApiError::approval_required(&format!("{}/{}", p.slug, u.1)));
    }
    if used.iter().any(|u| u.4) && !validate::has_comment(comment) {
        return Err(ApiError::comment_required(
            "used by a protected environment",
        ));
    }
    Ok(())
}

pub async fn patch(
    State(state): State<AppState>,
    auth: Auth,
    headers: HeaderMap,
    Path((project, segment)): Path<(String, String)>,
    Body(b): Body<SegPatch>,
) -> ApiResult<Response> {
    let expected = if_match(&headers)?;
    let mut tx = state.pool.begin().await?;
    let p = model::project(&mut tx, &auth, &project).await?;
    auth.authz.require_project("segment.write", p.id, &p.slug)?;
    let s = load(&mut tx, &p, &segment, true).await?;
    check_version(expected, s.version, "segment", || seg_json(&p, &s, None))?;
    let rules = match &b.rules {
        Some(r) => validate::rules_to_storage(r)?,
        None => s.rules.clone(),
    };
    if rules != s.rules {
        let used = used_by(&mut tx, s.id).await?;
        check_reach(&auth, &p, &used, &b.comment)?;
    }
    sqlx::query("UPDATE segment SET description = coalesce($2, description), rules = $3, version = version + 1, updated_at = now() WHERE id = $1")
        .bind(s.id)
        .bind(&b.description)
        .bind(&rules)
        .execute(&mut *tx)
        .await?;
    let ns = load(&mut tx, &p, &segment, false).await?;
    let ctx = WriteCtx::new(&auth, &state.cfg, b.comment);
    audit::record(
        &mut tx,
        &ctx.actor,
        "segment.update",
        &seg_obj(&p, &s),
        Some(audit_json(&s)),
        Some(audit_json(&ns)),
        &ctx.extra(),
    )
    .await?;
    let used = used_by(&mut tx, s.id).await?;
    let group = audit::group_id(&mut tx).await?;
    tx.commit().await?;
    Ok(with_group(
        json_etag(
            StatusCode::OK,
            &seg_json(&p, &ns, Some(used_json(&used))),
            ns.version,
        ),
        Some(&group),
    ))
}

#[derive(Deserialize)]
pub struct DeleteQuery {
    cascade: Option<bool>,
}

#[derive(Deserialize, Default)]
pub struct CommentBody {
    #[serde(default)]
    comment: Option<String>,
}

pub async fn delete_one(
    State(state): State<AppState>,
    auth: Auth,
    headers: HeaderMap,
    Path((project, segment)): Path<(String, String)>,
    Query(q): Query<DeleteQuery>,
    Body(b): Body<CommentBody>,
) -> ApiResult<Response> {
    let expected = if_match(&headers)?;
    let mut tx = state.pool.begin().await?;
    let p = model::project(&mut tx, &auth, &project).await?;
    auth.authz.require_project("segment.write", p.id, &p.slug)?;
    let s = load(&mut tx, &p, &segment, true).await?;
    check_version(expected, s.version, "segment", || seg_json(&p, &s, None))?;
    let used = used_by(&mut tx, s.id).await?;
    let ctx = WriteCtx::new(&auth, &state.cfg, b.comment.clone());
    if !used.is_empty() {
        if q.cascade != Some(true) {
            return Err(ApiError::invalid_state(
                "the segment is used by overrides; delete them first or pass ?cascade=true",
            )
            .with("used_by", used_json(&used)));
        }
        check_reach(&auth, &p, &used, &b.comment)?;
        let rows = sqlx::query(
            "DELETE FROM segment_override so USING environment e, feature f
              WHERE so.segment_id = $1 AND e.id = so.environment_id AND f.id = so.feature_id
          RETURNING so.id, so.enabled, so.value, so.priority, so.version, e.id AS eid, e.slug, f.id AS fid, f.name",
        )
        .bind(s.id)
        .fetch_all(&mut *tx)
        .await?;
        for r in rows {
            let obj = Obj {
                kind: "segment_override",
                id: Some(r.get("id")),
                project: Some(p.slug.clone()),
                environment: Some(r.get("slug")),
                feature: Some(r.get("name")),
                segment: Some(s.name.clone()),
                project_id: Some(p.id),
                environment_id: Some(r.get("eid")),
                feature_id: Some(r.get("fid")),
                ..Default::default()
            };
            let before = json!({ "enabled": r.get::<bool, _>("enabled"), "value": r.get::<Option<Value>, _>("value"), "priority": r.get::<i32, _>("priority"), "version": r.get::<i64, _>("version") });
            audit::record(
                &mut tx,
                &ctx.actor,
                "segment_override.delete",
                &obj,
                Some(before),
                None,
                &ctx.extra(),
            )
            .await?;
        }
    }
    sqlx::query("DELETE FROM segment WHERE id = $1")
        .bind(s.id)
        .execute(&mut *tx)
        .await?;
    audit::record(
        &mut tx,
        &ctx.actor,
        "segment.delete",
        &seg_obj(&p, &s),
        Some(audit_json(&s)),
        None,
        &ctx.extra(),
    )
    .await?;
    let group = audit::group_id(&mut tx).await?;
    tx.commit().await?;
    Ok(with_group(no_content(), Some(&group)))
}

#[derive(Deserialize)]
pub struct TestBody {
    #[serde(default)]
    identifier: Option<String>,
    #[serde(default)]
    traits: Option<Value>,
    /// Environment whose client key seeds PERCENTAGE_SPLIT (optional).
    #[serde(default)]
    environment: Option<String>,
    /// Draft rules (segment-test only).
    #[serde(default)]
    rules: Option<Value>,
}

async fn env_key(
    conn: &mut PgConnection,
    auth: &Auth,
    p: &ProjectRow,
    env: &Option<String>,
) -> ApiResult<String> {
    match env {
        Some(e) => Ok(model::env(conn, auth, p, e).await?.client_key),
        None => Ok(String::new()),
    }
}

pub async fn test(
    State(state): State<AppState>,
    auth: Auth,
    Path((project, segment)): Path<(String, String)>,
    Body(b): Body<TestBody>,
) -> ApiResult<Json<Value>> {
    let mut conn = state.pool.acquire().await?;
    let p = model::project(&mut conn, &auth, &project).await?;
    auth.authz.require_project("project.read", p.id, &p.slug)?;
    let s = load(&mut conn, &p, &segment, false).await?;
    if let Some(id) = &b.identifier {
        validate::identifier(id)?;
    }
    let traits = validate::traits(&b.traits)?;
    let key = env_key(&mut conn, &auth, &p, &b.environment).await?;
    Ok(Json(validate::test_segment(
        s.id,
        &s.rules,
        b.identifier.as_deref(),
        &key,
        &traits,
    )?))
}

pub async fn test_draft(
    State(state): State<AppState>,
    auth: Auth,
    Path(project): Path<String>,
    Body(b): Body<TestBody>,
) -> ApiResult<Json<Value>> {
    let mut conn = state.pool.acquire().await?;
    let p = model::project(&mut conn, &auth, &project).await?;
    auth.authz.require_project("project.read", p.id, &p.slug)?;
    let rules = validate::rules_to_storage(
        b.rules
            .as_ref()
            .ok_or_else(|| ApiError::validation_at("/rules", "required"))?,
    )?;
    if let Some(id) = &b.identifier {
        validate::identifier(id)?;
    }
    let traits = validate::traits(&b.traits)?;
    let key = env_key(&mut conn, &auth, &p, &b.environment).await?;
    Ok(Json(validate::test_segment(
        0,
        &rules,
        b.identifier.as_deref(),
        &key,
        &traits,
    )?))
}
