//! Features, feature states, segment and identity overrides (05 §8, §9, §13, §14).

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{PgConnection, Row};

use crate::audit::{self, Obj};
use crate::auth::Auth;
use crate::error::{ApiError, ApiResult};
use crate::http::{
    Body, check_version, clamp_limit, decode_cursor, if_match, if_match_opt, json_etag, no_content,
    page, with_group, with_revisions,
};
use crate::model::{self, EnvRow, FeatureRow, ProjectRow};
use crate::ops::{self, FeatureCreate, IdentityOverrideInput, WriteCtx};
use crate::state::AppState;
use crate::validate;

fn feature_obj(p: &ProjectRow, f: &FeatureRow) -> Obj {
    Obj {
        kind: "feature",
        id: Some(f.id),
        project: Some(p.slug.clone()),
        feature: Some(f.name.clone()),
        project_id: Some(p.id),
        feature_id: Some(f.id),
        ..Default::default()
    }
}

/// Write response: body + ETag + audit group + revisions.
async fn write_response(
    conn: &mut PgConnection,
    status: StatusCode,
    body: &Value,
    version: i64,
    env_ids: &[i64],
) -> ApiResult<(Response, String)> {
    let group = audit::group_id(conn).await?;
    let revs = model::revisions(conn, env_ids).await?;
    let r = with_revisions(
        with_group(json_etag(status, body, version), Some(&group)),
        &revs,
    );
    Ok((r, group))
}

// ---------------------------------------------------------------------------------------------
// Features
// ---------------------------------------------------------------------------------------------

#[derive(Deserialize, Default)]
pub struct FeatureFilter {
    pub q: Option<String>,
    pub owner: Option<String>,
    pub value_kind: Option<String>,
    pub archived: Option<String>,
    pub unchanged_days: Option<i32>,
    pub on_everywhere: Option<bool>,
    pub include: Option<String>,
    pub cursor: Option<String>,
    pub limit: Option<i64>,
    pub environments: Option<String>,
}

/// Features of a project matching the list filters (05 §8), ordered by name, `limit + 1` rows.
pub async fn filtered_features(
    conn: &mut PgConnection,
    auth: &Auth,
    p: &ProjectRow,
    q: &FeatureFilter,
    limit: i64,
) -> ApiResult<Vec<FeatureRow>> {
    let after = decode_cursor(q.cursor.as_deref())?
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default();
    let owner: Option<i64> = match q.owner.as_deref() {
        None | Some("") => None,
        Some("me") => Some(auth.user.id),
        Some(s) => Some(
            s.parse()
                .map_err(|_| ApiError::validation_at("owner", "user id or me"))?,
        ),
    };
    let archived = match q.archived.as_deref() {
        None | Some("false") => Some(false),
        Some("true") => Some(true),
        Some("all") => None,
        Some(_) => return Err(ApiError::validation_at("archived", "false, true or all")),
    };
    let rows = sqlx::query(sql!(
        "SELECT {} FROM feature f
          WHERE f.project_id = $1 AND f.name > $2
            AND ($3::boolean IS NULL OR (f.archived_at IS NOT NULL) = $3)
            AND ($4::text IS NULL OR f.name ILIKE '%' || $4 || '%' OR f.description ILIKE '%' || $4 || '%')
            AND ($5::bigint IS NULL OR EXISTS (SELECT 1 FROM feature_owner o WHERE o.feature_id = f.id AND o.user_id = $5))
            AND ($6::text IS NULL OR f.value_kind = $6)
            AND ($7::int IS NULL OR (SELECT v.last_changed_at FROM v_feature_last_change v WHERE v.feature_id = f.id) < now() - make_interval(days => $7))
            AND (NOT $8 OR NOT EXISTS (SELECT 1 FROM feature_state s WHERE s.feature_id = f.id
                     AND (NOT s.enabled OR (f.value_kind = 'percent' AND s.value IS DISTINCT FROM '100'::jsonb))))
          ORDER BY f.name LIMIT $9",
        model::FEATURE_COLS
    ))
    .bind(p.id)
    .bind(&after)
    .bind(archived)
    .bind(q.q.as_deref().filter(|s| !s.is_empty()))
    .bind(owner)
    .bind(q.value_kind.as_deref())
    .bind(q.unchanged_days)
    .bind(q.on_everywhere.unwrap_or(false))
    .bind(limit + 1)
    .fetch_all(&mut *conn)
    .await?;
    Ok(rows.iter().map(model::feature_from).collect())
}

pub async fn list_features(
    State(state): State<AppState>,
    auth: Auth,
    Path(project): Path<String>,
    Query(q): Query<FeatureFilter>,
) -> ApiResult<Json<Value>> {
    let mut conn = state.pool.acquire().await?;
    let p = model::project(&mut conn, &auth, &project).await?;
    auth.authz.require_project("project.read", p.id, &p.slug)?;
    let limit = clamp_limit(q.limit);
    let feats = filtered_features(&mut conn, &auth, &p, &q, limit).await?;
    let with_states = q
        .include
        .as_deref()
        .is_some_and(|i| i.split(',').any(|x| x == "states"));
    let envs = if with_states {
        model::envs(&mut conn, &auth, &p).await?
    } else {
        vec![]
    };
    let mut items = Vec::with_capacity(feats.len());
    for f in &feats {
        let mut j = model::feature_json(&mut conn, &p, f).await?;
        if with_states {
            j["states"] = states_map(&mut conn, &p, f, &envs).await?;
        }
        items.push(j);
    }
    Ok(Json(page(items, limit, |f| f["name"].clone())))
}

/// `states`: one full `FeatureState` per readable environment, in environment order
/// (05 §8 / openapi `getFeature`).
async fn states_map(
    conn: &mut PgConnection,
    p: &ProjectRow,
    f: &FeatureRow,
    envs: &[EnvRow],
) -> ApiResult<Value> {
    let rows = sqlx::query(sql!("{} WHERE fs.feature_id = $1", ops::STATE_SELECT))
        .bind(f.id)
        .fetch_all(&mut *conn)
        .await?;
    let mut out = Vec::with_capacity(envs.len());
    for e in envs {
        let eid = e.id;
        if let Some(r) = rows
            .iter()
            .find(|r| r.get::<i64, _>("environment_id") == eid)
        {
            out.push(ops::state_json(&p.slug, &f.name, &e.slug, r));
        }
    }
    Ok(Value::Array(out))
}

#[derive(Deserialize)]
pub struct CreateBody {
    #[serde(flatten)]
    feature: FeatureCreate,
    #[serde(default)]
    comment: Option<String>,
}

pub async fn create_feature(
    State(state): State<AppState>,
    auth: Auth,
    Path(project): Path<String>,
    Body(b): Body<CreateBody>,
) -> ApiResult<Response> {
    validate::comment(&b.comment)?;
    let mut tx = state.pool.begin().await?;
    let p = model::project(&mut tx, &auth, &project).await?;
    let ctx = WriteCtx::new(&auth, &state.cfg, b.comment.clone());
    let (f, out) = ops::create_feature(&mut tx, &ctx, &p, &b.feature).await?;
    let (resp, _) = write_response(
        &mut tx,
        StatusCode::CREATED,
        &out.object,
        f.version,
        &out.env_ids,
    )
    .await?;
    tx.commit().await?;
    Ok(resp)
}

pub async fn get_feature(
    State(state): State<AppState>,
    auth: Auth,
    Path((project, feature)): Path<(String, String)>,
) -> ApiResult<Response> {
    let mut conn = state.pool.acquire().await?;
    let p = model::project(&mut conn, &auth, &project).await?;
    auth.authz.require_project("project.read", p.id, &p.slug)?;
    let f = model::feature(&mut conn, &p, &feature).await?;
    let envs = model::envs(&mut conn, &auth, &p).await?;
    let mut j = model::feature_json(&mut conn, &p, &f).await?;
    j["states"] = states_map(&mut conn, &p, &f, &envs).await?;
    Ok(json_etag(StatusCode::OK, &j, f.version))
}

#[derive(Deserialize)]
pub struct FeaturePatch {
    name: Option<String>,
    #[serde(default, deserialize_with = "ops::double_option")]
    description: Option<Option<Value>>,
    owners: Option<Vec<i64>>,
    value_kind: Option<String>,
    #[serde(default, deserialize_with = "ops::double_option")]
    value_schema: Option<Option<Value>>,
    comment: Option<String>,
}

/// Every stored value of a feature, for value_kind/schema changes: (environment, scope, value).
async fn all_values(
    conn: &mut PgConnection,
    f: &FeatureRow,
) -> ApiResult<Vec<(String, String, Option<Value>)>> {
    let rows = sqlx::query(
        "SELECT e.slug, 'state' AS scope, s.value FROM feature_state s JOIN environment e ON e.id = s.environment_id WHERE s.feature_id = $1
         UNION ALL SELECT e.slug, 'segment:' || g.name, o.value FROM segment_override o JOIN environment e ON e.id = o.environment_id
               JOIN segment g ON g.id = o.segment_id WHERE o.feature_id = $1
         UNION ALL SELECT e.slug, 'identity:' || i.identifier, i.value FROM identity_override i JOIN environment e ON e.id = i.environment_id
               WHERE i.feature_id = $1",
    )
    .bind(f.id)
    .fetch_all(&mut *conn)
    .await?;
    Ok(rows
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect())
}

pub async fn patch_feature(
    State(state): State<AppState>,
    auth: Auth,
    headers: HeaderMap,
    Path((project, feature)): Path<(String, String)>,
    Body(b): Body<FeaturePatch>,
) -> ApiResult<Response> {
    let expected = if_match(&headers)?;
    validate::comment(&b.comment)?;
    let mut tx = state.pool.begin().await?;
    let p = model::project(&mut tx, &auth, &project).await?;
    auth.authz.require_project("feature.edit", p.id, &p.slug)?;
    let f = model::feature_for_update(&mut tx, &p, &feature).await?;
    let owners_before = model::owner_ids(&mut tx, f.id).await?;
    check_version(expected, f.version, "feature", || {
        f.audit_json(&owners_before)
    })?;
    if f.archived_at.is_some() {
        return Err(ApiError::invalid_state(format!(
            "feature {} is archived (read-only until unarchived)",
            f.name
        )));
    }
    let all_envs: Vec<EnvRow> = sqlx::query(sql!(
        "SELECT {} FROM environment WHERE project_id = $1",
        model::ENV_COLS
    ))
    .bind(p.id)
    .fetch_all(&mut *tx)
    .await?
    .iter()
    .map(model::env_from)
    .collect();
    let mut new_name = f.name.clone();
    let mut legacy = f.legacy_name;
    if let Some(n) = &b.name
        && n != &f.name
    {
        if !f.legacy_name {
            return Err(ApiError::validation_at(
                "/name",
                "names are immutable; only imported legacy names can be fixed",
            ));
        }
        validate::feature_name(n)?;
        for e in &all_envs {
            auth.authz.require_env(
                "state.toggle",
                p.id,
                e.id,
                &format!("{}/{}", p.slug, e.slug),
            )?;
            model::require_comment(e, &p.slug, &b.comment)?;
        }
        new_name = n.clone();
        legacy = false;
    }
    let kind = match &b.value_kind {
        Some(k) => validate::value_kind(k)?,
        None => f.value_kind,
    };
    let schema = match &b.value_schema {
        Some(s) => s.clone(),
        None if kind.allows_schema() => f.value_schema.clone(),
        None => None,
    };
    validate::value_schema(kind, &schema)?;
    if kind != f.value_kind || schema != f.value_schema {
        let mut bad = Vec::new();
        for (env, scope, v) in all_values(&mut tx, &f).await? {
            if let Err(e) = validate::value(kind, schema.as_ref(), &v) {
                bad.push(
                    json!({ "environment": env, "scope": scope, "value": v, "message": e.detail }),
                );
            }
        }
        if !bad.is_empty() {
            return Err(ApiError::value_invalid(
                "existing values do not fit the new value kind or schema",
            )
            .with("errors", bad));
        }
    }
    let description = match &b.description {
        Some(Some(Value::String(s))) => s.clone(),
        Some(None) => String::new(),
        Some(Some(_)) => return Err(ApiError::validation_at("/description", "string or null")),
        None => f.description.clone(),
    };
    if description.chars().count() > 2000 {
        return Err(ApiError::validation_at(
            "/description",
            "at most 2000 characters",
        ));
    }
    if let Some(o) = &b.owners {
        ops::check_owners(&mut tx, o).await?;
        ops::set_owners(&mut tx, f.id, o).await?;
    }
    let row = sqlx::query(sql!(
        "UPDATE feature SET name = $2, legacy_name = $3, description = $4, value_kind = $5, value_schema = $6,
                version = version + 1, updated_at = now() WHERE id = $1 RETURNING {}",
        model::FEATURE_COLS
    ))
    .bind(f.id)
    .bind(&new_name)
    .bind(legacy)
    .bind(&description)
    .bind(kind.as_str())
    .bind(&schema)
    .fetch_one(&mut *tx)
    .await?;
    let nf = model::feature_from(&row);
    let owners_after = model::owner_ids(&mut tx, f.id).await?;
    let ctx = WriteCtx::new(&auth, &state.cfg, b.comment.clone());
    audit::record(
        &mut tx,
        &ctx.actor,
        "feature.update",
        &feature_obj(&p, &f),
        Some(f.audit_json(&owners_before)),
        Some(nf.audit_json(&owners_after)),
        &ctx.extra(),
    )
    .await?;
    let body = model::feature_json(&mut tx, &p, &nf).await?;
    let env_ids: Vec<i64> = if new_name != f.name || kind != f.value_kind {
        all_envs.iter().map(|e| e.id).collect()
    } else {
        vec![]
    };
    let (resp, _) = write_response(&mut tx, StatusCode::OK, &body, nf.version, &env_ids).await?;
    tx.commit().await?;
    Ok(resp)
}

async fn set_archived(
    state: &AppState,
    auth: &Auth,
    headers: &HeaderMap,
    project: &str,
    feature: &str,
    archive: bool,
    comment: Option<String>,
) -> ApiResult<Response> {
    let expected = if_match(headers)?;
    let mut tx = state.pool.begin().await?;
    let p = model::project(&mut tx, auth, project).await?;
    auth.authz
        .require_project("feature.archive", p.id, &p.slug)?;
    let f = model::feature_for_update(&mut tx, &p, feature).await?;
    let owners = model::owner_ids(&mut tx, f.id).await?;
    check_version(expected, f.version, "feature", || f.audit_json(&owners))?;
    if f.archived_at.is_some() == archive {
        return Err(ApiError::invalid_state(if archive {
            "already archived"
        } else {
            "not archived"
        }));
    }
    let row = sqlx::query(sql!(
        "UPDATE feature SET archived_at = CASE WHEN $2 THEN now() END, archived_by = CASE WHEN $2 THEN $3 END,
                version = version + 1, updated_at = now() WHERE id = $1 RETURNING {}",
        model::FEATURE_COLS
    ))
    .bind(f.id)
    .bind(archive)
    .bind(auth.user.id)
    .fetch_one(&mut *tx)
    .await?;
    let nf = model::feature_from(&row);
    let ctx = WriteCtx::new(auth, &state.cfg, comment);
    let action = if archive {
        "feature.archive"
    } else {
        "feature.unarchive"
    };
    audit::record(
        &mut tx,
        &ctx.actor,
        action,
        &feature_obj(&p, &f),
        Some(f.audit_json(&owners)),
        Some(nf.audit_json(&owners)),
        &ctx.extra(),
    )
    .await?;
    let body = model::feature_json(&mut tx, &p, &nf).await?;
    let (resp, _) = write_response(&mut tx, StatusCode::OK, &body, nf.version, &[]).await?;
    tx.commit().await?;
    Ok(resp)
}

#[derive(Deserialize, Default)]
pub struct CommentBody {
    #[serde(default)]
    comment: Option<String>,
}

pub async fn archive(
    State(state): State<AppState>,
    auth: Auth,
    headers: HeaderMap,
    Path((project, feature)): Path<(String, String)>,
    Body(b): Body<CommentBody>,
) -> ApiResult<Response> {
    set_archived(&state, &auth, &headers, &project, &feature, true, b.comment).await
}

pub async fn unarchive(
    State(state): State<AppState>,
    auth: Auth,
    headers: HeaderMap,
    Path((project, feature)): Path<(String, String)>,
    Body(b): Body<CommentBody>,
) -> ApiResult<Response> {
    set_archived(
        &state, &auth, &headers, &project, &feature, false, b.comment,
    )
    .await
}

pub async fn delete_feature(
    State(state): State<AppState>,
    auth: Auth,
    headers: HeaderMap,
    Path((project, feature)): Path<(String, String)>,
    Body(b): Body<CommentBody>,
) -> ApiResult<Response> {
    let expected = if_match(&headers)?;
    let mut tx = state.pool.begin().await?;
    let p = model::project(&mut tx, &auth, &project).await?;
    auth.authz
        .require_project("feature.delete", p.id, &p.slug)?;
    let f = model::feature_for_update(&mut tx, &p, &feature).await?;
    let owners = model::owner_ids(&mut tx, f.id).await?;
    check_version(expected, f.version, "feature", || f.audit_json(&owners))?;
    let min_days = model::archive_min_days(&mut tx).await?;
    let Some(archived_at) = f.archived_at else {
        return Err(ApiError::invalid_state(
            "archive the feature first; it can be deleted after archive_min_days",
        ));
    };
    let deletable_after = archived_at + chrono::Duration::days(min_days as i64);
    if deletable_after > Utc::now() {
        return Err(ApiError::invalid_state(format!(
            "the feature can be deleted after {deletable_after}"
        ))
        .with("deletable_after", deletable_after.to_rfc3339()));
    }
    let envs: Vec<EnvRow> = sqlx::query(sql!(
        "SELECT {} FROM environment WHERE project_id = $1",
        model::ENV_COLS
    ))
    .bind(p.id)
    .fetch_all(&mut *tx)
    .await?
    .iter()
    .map(model::env_from)
    .collect();
    for e in &envs {
        model::require_comment(e, &p.slug, &b.comment)?;
    }
    sqlx::query("DELETE FROM feature WHERE id = $1")
        .bind(f.id)
        .execute(&mut *tx)
        .await?;
    let ctx = WriteCtx::new(&auth, &state.cfg, b.comment);
    audit::record(
        &mut tx,
        &ctx.actor,
        "feature.delete",
        &feature_obj(&p, &f),
        Some(f.audit_json(&owners)),
        None,
        &ctx.extra(),
    )
    .await?;
    tx.commit().await?;
    Ok(no_content())
}

// ---------------------------------------------------------------------------------------------
// States
// ---------------------------------------------------------------------------------------------

pub async fn feature_states(
    State(state): State<AppState>,
    auth: Auth,
    Path((project, feature)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    let mut conn = state.pool.acquire().await?;
    let p = model::project(&mut conn, &auth, &project).await?;
    let f = model::feature(&mut conn, &p, &feature).await?;
    let mut items = Vec::new();
    for e in model::envs(&mut conn, &auth, &p).await? {
        let r = ops::load_state(&mut conn, &p, &f, &e, false).await?;
        items.push(ops::state_json(&p.slug, &f.name, &e.slug, &r));
    }
    Ok(Json(json!({ "items": items, "next_cursor": null })))
}

async fn resolve(
    conn: &mut PgConnection,
    auth: &Auth,
    project: &str,
    feature: &str,
    env: &str,
) -> ApiResult<(ProjectRow, FeatureRow, EnvRow)> {
    let p = model::project(conn, auth, project).await?;
    let e = model::env(conn, auth, &p, env).await?;
    let f = model::feature(conn, &p, feature).await?;
    Ok((p, f, e))
}

pub async fn get_state(
    State(state): State<AppState>,
    auth: Auth,
    Path((project, feature, env)): Path<(String, String, String)>,
) -> ApiResult<Response> {
    let mut conn = state.pool.acquire().await?;
    let (p, f, e) = resolve(&mut conn, &auth, &project, &feature, &env).await?;
    let r = ops::load_state(&mut conn, &p, &f, &e, false).await?;
    let mut j = ops::state_json(&p.slug, &f.name, &e.slug, &r);
    let sos = sqlx::query(sql!(
        "{} WHERE so.feature_id = $1 AND so.environment_id = $2 ORDER BY so.priority, so.id",
        ops::SO_SELECT
    ))
    .bind(f.id)
    .bind(e.id)
    .fetch_all(&mut *conn)
    .await?;
    j["segment_overrides"] = Value::Array(sos.iter().map(ops::so_json).collect());
    Ok(json_etag(StatusCode::OK, &j, r.get("version")))
}

#[derive(Deserialize)]
pub struct StatePatch {
    #[serde(default)]
    enabled: Option<bool>,
    #[serde(default, deserialize_with = "ops::double_option")]
    value: Option<Option<Value>>,
    #[serde(default)]
    comment: Option<String>,
}

pub async fn patch_state(
    State(state): State<AppState>,
    auth: Auth,
    headers: HeaderMap,
    Path((project, feature, env)): Path<(String, String, String)>,
    Body(b): Body<StatePatch>,
) -> ApiResult<Response> {
    let expected = if_match(&headers)?;
    validate::comment(&b.comment)?;
    let mut tx = state.pool.begin().await?;
    let (p, f, e) = resolve(&mut tx, &auth, &project, &feature, &env).await?;
    let ctx = WriteCtx::new(&auth, &state.cfg, b.comment);
    let out = ops::set_state(&mut tx, &ctx, &p, &f, &e, b.enabled, b.value, expected).await?;
    let (resp, _) = write_response(
        &mut tx,
        StatusCode::OK,
        &out.object,
        out.version.unwrap_or(expected),
        &out.env_ids,
    )
    .await?;
    tx.commit().await?;
    Ok(resp)
}

#[derive(Deserialize)]
pub struct EnvStatesQuery {
    archived: Option<String>,
    format: Option<String>,
    include: Option<String>,
    limit: Option<i64>,
    cursor: Option<String>,
}

pub async fn env_states(
    State(state): State<AppState>,
    auth: Auth,
    Path((project, env)): Path<(String, String)>,
    Query(q): Query<EnvStatesQuery>,
) -> ApiResult<Response> {
    let mut conn = state.pool.acquire().await?;
    let p = model::project(&mut conn, &auth, &project).await?;
    let e = model::env(&mut conn, &auth, &p, &env).await?;
    auth.authz.require_project("project.read", p.id, &p.slug)?;
    if q.format.as_deref() == Some("flagsmith") {
        let rows = sqlx::query(
            "SELECT f.id, f.name, f.value_kind, s.enabled, s.value FROM feature f JOIN feature_state s ON s.feature_id = f.id
              WHERE s.environment_id = $1 ORDER BY f.name",
        )
        .bind(e.id)
        .fetch_all(&mut *conn)
        .await?;
        let flags: Vec<Value> = rows
            .iter()
            .map(|r| {
                let kind = r.get::<&str, _>("value_kind").parse().unwrap_or(vexil_core::ValueKind::BooleanOnly);
                json!({
                    "feature": { "id": r.get::<i64, _>("id"), "name": r.get::<String, _>("name"), "type": "STANDARD" },
                    "enabled": r.get::<bool, _>("enabled"),
                    "feature_state_value": vexil_core::value::to_wire(kind, &r.get::<Option<Value>, _>("value")),
                })
            })
            .collect();
        return Ok(Json(flags).into_response());
    }
    let ff = FeatureFilter {
        archived: q.archived.clone(),
        cursor: q.cursor.clone(),
        ..Default::default()
    };
    let limit = clamp_limit(q.limit);
    let feats = filtered_features(&mut conn, &auth, &p, &ff, limit).await?;
    let with_overrides = q
        .include
        .as_deref()
        .is_some_and(|i| i.contains("overrides"));
    let mut items = Vec::with_capacity(feats.len());
    for f in &feats {
        let r = ops::load_state(&mut conn, &p, f, &e, false).await?;
        let mut j = ops::state_json(&p.slug, &f.name, &e.slug, &r);
        j["value_kind"] = json!(f.value_kind);
        j["archived"] = json!(f.archived_at.is_some());
        if with_overrides {
            let sos = sqlx::query(sql!(
                "{} WHERE so.feature_id = $1 AND so.environment_id = $2 ORDER BY so.priority",
                ops::SO_SELECT
            ))
            .bind(f.id)
            .bind(e.id)
            .fetch_all(&mut *conn)
            .await?;
            let ios = sqlx::query(sql!(
                "{} WHERE io.feature_id = $1 AND io.environment_id = $2 ORDER BY io.identifier",
                ops::IO_SELECT
            ))
            .bind(f.id)
            .bind(e.id)
            .fetch_all(&mut *conn)
            .await?;
            j["segment_overrides"] = Value::Array(sos.iter().map(ops::so_json).collect());
            j["identity_overrides"] = Value::Array(
                ios.iter()
                    .map(|r| ops::io_json(&f.name, &e.slug, r))
                    .collect(),
            );
        }
        items.push(j);
    }
    Ok(Json(page(items, limit, |s| s["feature"].clone())).into_response())
}

// ---------------------------------------------------------------------------------------------
// Segment overrides
// ---------------------------------------------------------------------------------------------

pub async fn list_segment_overrides(
    State(state): State<AppState>,
    auth: Auth,
    Path((project, feature, env)): Path<(String, String, String)>,
) -> ApiResult<Json<Value>> {
    let mut conn = state.pool.acquire().await?;
    let (_p, f, e) = resolve(&mut conn, &auth, &project, &feature, &env).await?;
    let rows = sqlx::query(sql!(
        "{} WHERE so.feature_id = $1 AND so.environment_id = $2 ORDER BY so.priority, so.id",
        ops::SO_SELECT
    ))
    .bind(f.id)
    .bind(e.id)
    .fetch_all(&mut *conn)
    .await?;
    Ok(Json(
        json!({ "items": rows.iter().map(ops::so_json).collect::<Vec<_>>(), "next_cursor": null }),
    ))
}

#[derive(Deserialize)]
pub struct SoBody {
    enabled: bool,
    #[serde(default)]
    value: Option<Value>,
    #[serde(default)]
    priority: Option<i32>,
    #[serde(default)]
    comment: Option<String>,
}

pub async fn put_segment_override(
    State(state): State<AppState>,
    auth: Auth,
    headers: HeaderMap,
    Path((project, feature, env, segment)): Path<(String, String, String, String)>,
    Body(b): Body<SoBody>,
) -> ApiResult<Response> {
    let expected = if_match_opt(&headers)?;
    let mut tx = state.pool.begin().await?;
    let (p, f, e) = resolve(&mut tx, &auth, &project, &feature, &env).await?;
    let ctx = WriteCtx::new(&auth, &state.cfg, b.comment);
    let out = ops::put_segment_override(
        &mut tx, &ctx, &p, &f, &e, &segment, b.enabled, b.value, b.priority, expected,
    )
    .await?;
    let status = if out.created {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    let (resp, _) = write_response(
        &mut tx,
        status,
        &out.object,
        out.version.unwrap_or(1),
        &out.env_ids,
    )
    .await?;
    tx.commit().await?;
    Ok(resp)
}

pub async fn delete_segment_override(
    State(state): State<AppState>,
    auth: Auth,
    headers: HeaderMap,
    Path((project, feature, env, segment)): Path<(String, String, String, String)>,
    Body(b): Body<CommentBody>,
) -> ApiResult<Response> {
    let expected = if_match(&headers)?;
    let mut tx = state.pool.begin().await?;
    let (p, f, e) = resolve(&mut tx, &auth, &project, &feature, &env).await?;
    let ctx = WriteCtx::new(&auth, &state.cfg, b.comment);
    ops::delete_segment_override(&mut tx, &ctx, &p, &f, &e, &segment, expected).await?;
    let group = audit::group_id(&mut tx).await?;
    tx.commit().await?;
    Ok(with_group(no_content(), Some(&group)))
}

#[derive(Deserialize)]
pub struct ReorderBody {
    order: Vec<String>,
    #[serde(default)]
    expected_state_version: Option<i64>,
    #[serde(default)]
    comment: Option<String>,
}

pub async fn reorder_segment_overrides(
    State(state): State<AppState>,
    auth: Auth,
    Path((project, feature, env)): Path<(String, String, String)>,
    Body(b): Body<ReorderBody>,
) -> ApiResult<Response> {
    let mut tx = state.pool.begin().await?;
    let (p, f, e) = resolve(&mut tx, &auth, &project, &feature, &env).await?;
    auth.authz.require_env(
        "segment_override.write",
        p.id,
        e.id,
        &format!("{}/{}", p.slug, e.slug),
    )?;
    let ctx = WriteCtx::new(&auth, &state.cfg, b.comment);
    ctx.guard_env(&p, &e)?;
    let state_row = ops::load_state(&mut tx, &p, &f, &e, true).await?;
    let expected = b
        .expected_state_version
        .ok_or_else(ApiError::precondition_required)?;
    check_version(expected, state_row.get("version"), "feature state", || {
        ops::state_json(&p.slug, &f.name, &e.slug, &state_row)
    })?;
    let cur = sqlx::query(
        "SELECT so.id, s.name, so.priority FROM segment_override so JOIN segment s ON s.id = so.segment_id
          WHERE so.feature_id = $1 AND so.environment_id = $2 ORDER BY so.priority, so.id FOR UPDATE OF so",
    )
    .bind(f.id)
    .bind(e.id)
    .fetch_all(&mut *tx)
    .await?;
    let mut names: Vec<String> = cur.iter().map(|r| r.get("name")).collect();
    let before: Vec<String> = names.clone();
    names.sort();
    let mut wanted = b.order.clone();
    wanted.sort();
    if names != wanted {
        return Err(ApiError::validation_at(
            "/order",
            "must list every segment override of this state exactly once",
        ));
    }
    for (i, name) in b.order.iter().enumerate() {
        let id: i64 = cur
            .iter()
            .find(|r| r.get::<String, _>("name") == *name)
            .map(|r| r.get("id"))
            .unwrap_or_default();
        sqlx::query("UPDATE segment_override SET priority = $2, version = version + 1, updated_at = now() WHERE id = $1")
            .bind(id)
            .bind(i as i32 + 1)
            .execute(&mut *tx)
            .await?;
    }
    let obj = Obj {
        kind: "segment_override",
        project: Some(p.slug.clone()),
        environment: Some(e.slug.clone()),
        feature: Some(f.name.clone()),
        project_id: Some(p.id),
        environment_id: Some(e.id),
        feature_id: Some(f.id),
        ..Default::default()
    };
    audit::record(
        &mut tx,
        &ctx.actor,
        "segment_override.reorder",
        &obj,
        Some(json!({ "order": before })),
        Some(json!({ "order": b.order })),
        &ctx.extra(),
    )
    .await?;
    let rows = sqlx::query(sql!(
        "{} WHERE so.feature_id = $1 AND so.environment_id = $2 ORDER BY so.priority",
        ops::SO_SELECT
    ))
    .bind(f.id)
    .bind(e.id)
    .fetch_all(&mut *tx)
    .await?;
    let body =
        json!({ "items": rows.iter().map(ops::so_json).collect::<Vec<_>>(), "next_cursor": null });
    let (resp, _) = write_response(
        &mut tx,
        StatusCode::OK,
        &body,
        state_row.get("version"),
        &[e.id],
    )
    .await?;
    tx.commit().await?;
    Ok(resp)
}

// ---------------------------------------------------------------------------------------------
// Identity overrides
// ---------------------------------------------------------------------------------------------

pub async fn list_identity_overrides(
    State(state): State<AppState>,
    auth: Auth,
    Path((project, feature, env)): Path<(String, String, String)>,
) -> ApiResult<Json<Value>> {
    let mut conn = state.pool.acquire().await?;
    let (_p, f, e) = resolve(&mut conn, &auth, &project, &feature, &env).await?;
    let rows = sqlx::query(sql!(
        "{} WHERE io.feature_id = $1 AND io.environment_id = $2 ORDER BY io.identifier",
        ops::IO_SELECT
    ))
    .bind(f.id)
    .bind(e.id)
    .fetch_all(&mut *conn)
    .await?;
    Ok(Json(
        json!({ "items": rows.iter().map(|r| ops::io_json(&f.name, &e.slug, r)).collect::<Vec<_>>(), "next_cursor": null }),
    ))
}

pub async fn put_identity_override(
    State(state): State<AppState>,
    auth: Auth,
    headers: HeaderMap,
    Path((project, feature, env, identifier)): Path<(String, String, String, String)>,
    Body(b): Body<IdentityOverrideInput>,
) -> ApiResult<Response> {
    let expected = if_match_opt(&headers)?;
    let mut tx = state.pool.begin().await?;
    let (p, f, e) = resolve(&mut tx, &auth, &project, &feature, &env).await?;
    let ctx = WriteCtx::new(&auth, &state.cfg, None);
    let out =
        ops::put_identity_override(&mut tx, &ctx, &p, &f, &e, &identifier, &b, expected).await?;
    let status = if out.created {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    let (resp, _) = write_response(
        &mut tx,
        status,
        &out.object,
        out.version.unwrap_or(1),
        &out.env_ids,
    )
    .await?;
    tx.commit().await?;
    Ok(resp)
}

pub async fn delete_identity_override(
    State(state): State<AppState>,
    auth: Auth,
    headers: HeaderMap,
    Path((project, feature, env, identifier)): Path<(String, String, String, String)>,
    Body(b): Body<CommentBody>,
) -> ApiResult<Response> {
    let expected = if_match(&headers)?;
    let mut tx = state.pool.begin().await?;
    let (p, f, e) = resolve(&mut tx, &auth, &project, &feature, &env).await?;
    let ctx = WriteCtx::new(&auth, &state.cfg, b.comment);
    ops::delete_identity_override(&mut tx, &ctx, &p, &f, &e, &identifier, Some(expected)).await?;
    let group = audit::group_id(&mut tx).await?;
    tx.commit().await?;
    Ok(with_group(no_content(), Some(&group)))
}

#[derive(Deserialize)]
pub struct IdentitiesQuery {
    q: Option<String>,
    limit: Option<i64>,
    cursor: Option<String>,
}

pub async fn list_identities(
    State(state): State<AppState>,
    auth: Auth,
    Path((project, env)): Path<(String, String)>,
    Query(q): Query<IdentitiesQuery>,
) -> ApiResult<Json<Value>> {
    let mut conn = state.pool.acquire().await?;
    let p = model::project(&mut conn, &auth, &project).await?;
    let e = model::env(&mut conn, &auth, &p, &env).await?;
    let limit = clamp_limit(q.limit);
    let after = decode_cursor(q.cursor.as_deref())?
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default();
    let rows = sqlx::query(
        "SELECT identifier, count(*) AS overrides, min(expires_at) AS nearest_expiry FROM identity_override
          WHERE environment_id = $1 AND identifier > $2 AND ($3::text IS NULL OR identifier LIKE $3 || '%')
            AND (expires_at IS NULL OR expires_at > now())
          GROUP BY identifier ORDER BY identifier LIMIT $4",
    )
    .bind(e.id)
    .bind(&after)
    .bind(q.q.as_deref().filter(|s| !s.is_empty()))
    .bind(limit + 1)
    .fetch_all(&mut *conn)
    .await?;
    let items: Vec<Value> = rows
        .iter()
        .map(|r| json!({ "identifier": r.get::<String, _>("identifier"), "overrides": r.get::<i64, _>("overrides"), "nearest_expiry": r.get::<Option<DateTime<Utc>>, _>("nearest_expiry") }))
        .collect();
    Ok(Json(page(items, limit, |i| i["identifier"].clone())))
}

pub async fn get_identity(
    State(state): State<AppState>,
    auth: Auth,
    Path((project, env, identifier)): Path<(String, String, String)>,
) -> ApiResult<Json<Value>> {
    let mut conn = state.pool.acquire().await?;
    let p = model::project(&mut conn, &auth, &project).await?;
    let e = model::env(&mut conn, &auth, &p, &env).await?;
    let rows = sqlx::query(sql!(
        "SELECT q.*, f.name AS feature_name FROM ({} WHERE io.environment_id = $1 AND io.identifier = $2) q
           JOIN identity_override io2 ON io2.id = q.id JOIN feature f ON f.id = io2.feature_id ORDER BY f.name",
        ops::IO_SELECT
    ))
    .bind(e.id)
    .bind(&identifier)
    .fetch_all(&mut *conn)
    .await?;
    if rows.is_empty() {
        return Err(ApiError::not_found(format!(
            "identity {identifier} (no overrides)"
        )));
    }
    let overrides: Vec<Value> = rows
        .iter()
        .map(|r| ops::io_json(&r.get::<String, _>("feature_name"), &e.slug, r))
        .collect();
    Ok(Json(
        json!({ "identifier": identifier, "environment": e.slug, "overrides": overrides }),
    ))
}

pub async fn delete_identity(
    State(state): State<AppState>,
    auth: Auth,
    Path((project, env, identifier)): Path<(String, String, String)>,
    Body(b): Body<CommentBody>,
) -> ApiResult<Response> {
    let mut tx = state.pool.begin().await?;
    let p = model::project(&mut tx, &auth, &project).await?;
    let e = model::env(&mut tx, &auth, &p, &env).await?;
    let names: Vec<String> = sqlx::query_scalar(
        "SELECT f.name FROM identity_override io JOIN feature f ON f.id = io.feature_id WHERE io.environment_id = $1 AND io.identifier = $2 ORDER BY f.name",
    )
    .bind(e.id)
    .bind(&identifier)
    .fetch_all(&mut *tx)
    .await?;
    if names.is_empty() {
        return Err(ApiError::not_found(format!(
            "identity {identifier} (no overrides)"
        )));
    }
    let ctx = WriteCtx::new(&auth, &state.cfg, b.comment);
    for n in names {
        let f = model::feature(&mut tx, &p, &n).await?;
        ops::delete_identity_override(&mut tx, &ctx, &p, &f, &e, &identifier, None).await?;
    }
    let group = audit::group_id(&mut tx).await?;
    tx.commit().await?;
    Ok(with_group(no_content(), Some(&group)))
}
