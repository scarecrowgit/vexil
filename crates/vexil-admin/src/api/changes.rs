//! `POST /changes` (atomic multi-object writes, 05 §10) and change requests (4-eyes, 05 §15).

use std::collections::{BTreeMap, BTreeSet};

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{PgConnection, Row};

use crate::audit::{self, Extra, Obj};
use crate::auth::Auth;
use crate::error::{ApiError, ApiResult};
use crate::http::{Body, check_version, if_match, json_etag, no_content, with_group};
use crate::model;
use crate::ops::{self, FeatureCreate, IdentityOverrideInput, WriteCtx};
use crate::state::AppState;
use crate::validate;

pub const MAX_OPS: usize = 200;

fn s<'a>(op: &'a Value, k: &str) -> ApiResult<&'a str> {
    op.get(k)
        .and_then(Value::as_str)
        .ok_or_else(|| ApiError::validation_at(&format!("/{k}"), "required string"))
}

fn opt_i64(op: &Value, k: &str) -> ApiResult<Option<i64>> {
    match op.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_i64()
            .map(Some)
            .ok_or_else(|| ApiError::validation_at(&format!("/{k}"), "integer")),
    }
}

fn expected(op: &Value) -> ApiResult<i64> {
    opt_i64(op, "expected_version")?.ok_or_else(|| {
        ApiError::new(
            StatusCode::PRECONDITION_REQUIRED,
            "precondition-required",
            "Precondition required",
            "expected_version is required for ops on existing objects",
        )
    })
}

/// Runs one op; returns its outcome.
pub async fn run_op(
    conn: &mut PgConnection,
    ctx: &WriteCtx<'_>,
    op: &Value,
) -> ApiResult<ops::OpOutcome> {
    let kind = s(op, "op")?;
    let p = model::project(conn, ctx.auth, s(op, "project")?).await?;
    if kind == "create_feature" {
        let body: FeatureCreate = serde_json::from_value(op.clone())?;
        return Ok(ops::create_feature(conn, ctx, &p, &body).await?.1);
    }
    let e = model::env(conn, ctx.auth, &p, s(op, "environment")?).await?;
    let f = model::feature(conn, &p, s(op, "feature")?).await?;
    match kind {
        "set_state" => {
            let enabled = match op.get("enabled") {
                None | Some(Value::Null) => None,
                Some(v) => Some(
                    v.as_bool()
                        .ok_or_else(|| ApiError::validation_at("/enabled", "boolean"))?,
                ),
            };
            let value = op.get("value").map(|v| (!v.is_null()).then(|| v.clone()));
            ops::set_state(conn, ctx, &p, &f, &e, enabled, value, expected(op)?).await
        }
        "set_segment_override" => {
            let enabled = op
                .get("enabled")
                .and_then(Value::as_bool)
                .ok_or_else(|| ApiError::validation_at("/enabled", "required boolean"))?;
            let value = op.get("value").filter(|v| !v.is_null()).cloned();
            let priority = opt_i64(op, "priority")?.map(|p| p as i32);
            ops::put_segment_override(
                conn,
                ctx,
                &p,
                &f,
                &e,
                s(op, "segment")?,
                enabled,
                value,
                priority,
                opt_i64(op, "expected_version")?,
            )
            .await
        }
        "delete_segment_override" => {
            ops::delete_segment_override(conn, ctx, &p, &f, &e, s(op, "segment")?, expected(op)?)
                .await
        }
        "set_identity_override" => {
            let input: IdentityOverrideInput = serde_json::from_value(op.clone())?;
            ops::put_identity_override(
                conn,
                ctx,
                &p,
                &f,
                &e,
                s(op, "identifier")?,
                &input,
                opt_i64(op, "expected_version")?,
            )
            .await
        }
        "delete_identity_override" => {
            ops::delete_identity_override(
                conn,
                ctx,
                &p,
                &f,
                &e,
                s(op, "identifier")?,
                Some(expected(op)?),
            )
            .await
        }
        other => Err(ApiError::validation_at(
            "/op",
            format!("unknown op {other}"),
        )),
    }
}

/// Runs all ops in order inside the caller's transaction (all-or-nothing).
pub async fn run_ops(
    conn: &mut PgConnection,
    ctx: &WriteCtx<'_>,
    list: &[Value],
) -> ApiResult<(Vec<Value>, Vec<i64>)> {
    if list.is_empty() || list.len() > MAX_OPS {
        return Err(ApiError::validation_at("/ops", format!("1..{MAX_OPS} ops")));
    }
    let mut results = Vec::with_capacity(list.len());
    let mut envs = BTreeSet::new();
    for (i, op) in list.iter().enumerate() {
        let out = run_op(conn, ctx, op).await.map_err(|e| e.at_op(i))?;
        envs.extend(out.env_ids.iter().copied());
        results.push(out.result_json(i));
    }
    Ok((results, envs.into_iter().collect()))
}

#[derive(Deserialize)]
pub struct ChangeSet {
    #[serde(default)]
    comment: Option<String>,
    #[serde(default)]
    dry_run: bool,
    ops: Vec<Value>,
}

pub async fn apply_changes(
    State(state): State<AppState>,
    auth: Auth,
    Body(b): Body<ChangeSet>,
) -> ApiResult<Response> {
    validate::comment(&b.comment)?;
    let mut tx = state.pool.begin().await?;
    let ctx = WriteCtx::new(&auth, &state.cfg, b.comment);
    let (results, env_ids) = run_ops(&mut tx, &ctx, &b.ops).await?;
    let revs: BTreeMap<String, i64> = model::revisions(&mut tx, &env_ids)
        .await?
        .into_iter()
        .collect();
    if b.dry_run {
        tx.rollback().await?;
        return Ok(Json(
            json!({ "group_id": null, "applied": false, "results": results, "revisions": revs }),
        )
        .into_response());
    }
    let group = audit::group_id(&mut tx).await?;
    tx.commit().await?;
    let body = json!({ "group_id": group, "applied": true, "results": results, "revisions": revs });
    Ok(with_group(Json(body).into_response(), Some(&group)))
}

// ---------------------------------------------------------------------------------------------
// Change requests
// ---------------------------------------------------------------------------------------------

fn api_status(db: &str) -> &str {
    match db {
        "cancelled" => "withdrawn",
        "conflicted" => "stale",
        other => other,
    }
}

fn db_status(api: &str) -> Option<&'static str> {
    Some(match api {
        "open" => "open",
        "approved" => "approved",
        "applied" => "applied",
        "rejected" => "rejected",
        "withdrawn" => "cancelled",
        "stale" => "conflicted",
        _ => return None,
    })
}

const CR_SELECT: &str = "SELECT c.*, u.name AS author_name, t.name AS token_name, d.name AS decider_name,
        (SELECT a.xact_id::text FROM audit_event a WHERE a.change_request_id = c.id AND a.action = 'change_request.apply' LIMIT 1) AS group_id
   FROM change_request c LEFT JOIN app_user u ON u.id = c.created_by_user LEFT JOIN api_token t ON t.id = c.created_by_token
   LEFT JOIN app_user d ON d.id = c.decided_by";

fn cr_json(r: &sqlx::postgres::PgRow) -> Value {
    let status: String = r.get("status");
    let changes: Value = r.get("changes");
    let approvals = match (r.get::<Option<i64>, _>("decided_by"), status.as_str()) {
        (Some(id), "approved" | "applied" | "conflicted") => json!([{
            "by": { "kind": "user", "id": id, "name": r.get::<Option<String>, _>("decider_name") },
            "at": r.get::<Option<DateTime<Utc>>, _>("decided_at"), "comment": r.get::<Option<String>, _>("decision_comment"),
        }]),
        _ => json!([]),
    };
    json!({
        "id": r.get::<i64, _>("id"), "title": r.get::<String, _>("title"), "comment": r.get::<String, _>("comment"),
        "status": api_status(&status), "stale": status == "conflicted", "ops": changes.get("ops").cloned().unwrap_or(json!([])),
        "author": model::actor_json(r.get("created_by_user"), r.get("author_name"), r.get("created_by_token"), r.get("token_name")),
        "approvals": approvals, "decision_comment": r.get::<Option<String>, _>("decision_comment"),
        "created_at": r.get::<DateTime<Utc>, _>("created_at"), "applied_at": r.get::<Option<DateTime<Utc>>, _>("applied_at"),
        "group_id": r.get::<Option<String>, _>("group_id"), "version": r.get::<i64, _>("version"),
    })
}

/// Environments an op list touches, checked against `perm`. Returns env ids.
async fn touched_envs(
    conn: &mut PgConnection,
    auth: &Auth,
    list: &[Value],
    perm: &str,
) -> ApiResult<Vec<i64>> {
    let mut ids = BTreeSet::new();
    for (i, op) in list.iter().enumerate() {
        let p = model::project(conn, auth, s(op, "project").map_err(|e| e.at_op(i))?)
            .await
            .map_err(|e| e.at_op(i))?;
        if let Some(env) = op.get("environment").and_then(Value::as_str) {
            let e = model::env(conn, auth, &p, env)
                .await
                .map_err(|e| e.at_op(i))?;
            auth.authz
                .require_env(perm, p.id, e.id, &format!("{}/{}", p.slug, e.slug))
                .map_err(|e| e.at_op(i))?;
            ids.insert(e.id);
        }
    }
    if ids.is_empty() {
        return Err(ApiError::validation_at(
            "/ops",
            "a change request must touch at least one environment",
        ));
    }
    Ok(ids.into_iter().collect())
}

async fn load_cr(
    conn: &mut PgConnection,
    auth: &Auth,
    id: i64,
    lock: bool,
) -> ApiResult<sqlx::postgres::PgRow> {
    let lock = if lock { " FOR UPDATE OF c" } else { "" };
    let r = sqlx::query(sql!("{CR_SELECT} WHERE c.id = $1{lock}"))
        .bind(id)
        .fetch_optional(&mut *conn)
        .await?
        .ok_or_else(|| ApiError::not_found("change request"))?;
    let envs: Vec<i64> = r.get("environment_ids");
    let visible = sqlx::query("SELECT id, project_id FROM environment WHERE id = ANY($1)")
        .bind(&envs)
        .fetch_all(&mut *conn)
        .await?
        .iter()
        .all(|e| {
            auth.authz
                .env_role(e.get("project_id"), e.get("id"))
                .is_some()
        });
    if !visible {
        return Err(ApiError::not_found("change request"));
    }
    Ok(r)
}

fn cr_obj(id: i64, title: &str) -> Obj {
    Obj {
        kind: "change_request",
        id: Some(id),
        name: Some(title.to_owned()),
        ..Default::default()
    }
}

#[derive(Deserialize)]
pub struct CrCreate {
    title: String,
    comment: String,
    ops: Vec<Value>,
}

pub async fn create_cr(
    State(state): State<AppState>,
    auth: Auth,
    Body(b): Body<CrCreate>,
) -> ApiResult<Response> {
    if b.title.trim().is_empty() || b.title.chars().count() > 200 {
        return Err(ApiError::validation_at("/title", "1..200 characters"));
    }
    if b.comment.trim().is_empty() || b.comment.chars().count() > 4000 {
        return Err(ApiError::validation_at("/comment", "1..4000 characters"));
    }
    if b.ops.is_empty() || b.ops.len() > MAX_OPS {
        return Err(ApiError::validation_at("/ops", format!("1..{MAX_OPS} ops")));
    }
    let mut tx = state.pool.begin().await?;
    let envs = touched_envs(&mut tx, &auth, &b.ops, "change_request.create").await?;
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO change_request (title, comment, changes, environment_ids, created_by_user, created_by_token)
         VALUES ($1, $2, $3, $4, $5, $6) RETURNING id",
    )
    .bind(b.title.trim())
    .bind(&b.comment)
    .bind(json!({ "ops": b.ops }))
    .bind(&envs)
    .bind(auth.user.id)
    .bind(auth.token_id())
    .fetch_one(&mut *tx)
    .await?;
    let extra = Extra {
        comment: Some(b.comment.clone()),
        change_request_id: Some(id),
        ..Default::default()
    };
    audit::record(
        &mut tx,
        &auth.actor(),
        "change_request.open",
        &cr_obj(id, &b.title),
        None,
        Some(json!({ "title": b.title, "ops": b.ops })),
        &extra,
    )
    .await?;
    let r = load_cr(&mut tx, &auth, id, false).await?;
    tx.commit().await?;
    Ok(json_etag(StatusCode::CREATED, &cr_json(&r), 1))
}

#[derive(Deserialize)]
pub struct CrQuery {
    status: Option<String>,
    project: Option<String>,
    environment: Option<String>,
    author: Option<i64>,
}

pub async fn list_crs(
    State(state): State<AppState>,
    auth: Auth,
    Query(q): Query<CrQuery>,
) -> ApiResult<Json<Value>> {
    let status = match &q.status {
        Some(s) => Some(db_status(s).ok_or_else(|| {
            ApiError::validation_at(
                "status",
                "open, approved, applied, rejected, withdrawn or stale",
            )
        })?),
        None => None,
    };
    let mut conn = state.pool.acquire().await?;
    let rows = sqlx::query(sql!("{CR_SELECT} WHERE ($1::text IS NULL OR c.status = $1) AND ($2::bigint IS NULL OR c.created_by_user = $2) ORDER BY c.id DESC LIMIT 500"))
        .bind(status)
        .bind(q.author)
        .fetch_all(&mut *conn)
        .await?;
    let env_rows = sqlx::query("SELECT e.id, e.project_id, e.slug, p.slug AS pslug FROM environment e JOIN project p ON p.id = e.project_id")
        .fetch_all(&mut *conn)
        .await?;
    let items: Vec<Value> = rows
        .iter()
        .filter(|r| {
            let ids: Vec<i64> = r.get("environment_ids");
            let envs: Vec<&sqlx::postgres::PgRow> = env_rows
                .iter()
                .filter(|e| ids.contains(&e.get::<i64, _>("id")))
                .collect();
            envs.len() == ids.len()
                && envs.iter().all(|e| {
                    auth.authz
                        .env_role(e.get("project_id"), e.get("id"))
                        .is_some()
                })
                && q.project
                    .as_ref()
                    .is_none_or(|p| envs.iter().any(|e| e.get::<String, _>("pslug") == *p))
                && q.environment
                    .as_ref()
                    .is_none_or(|x| envs.iter().any(|e| e.get::<String, _>("slug") == *x))
        })
        .map(cr_json)
        .collect();
    Ok(Json(json!({ "items": items, "next_cursor": null })))
}

pub async fn get_cr(
    State(state): State<AppState>,
    auth: Auth,
    Path(id): Path<i64>,
) -> ApiResult<Response> {
    let mut conn = state.pool.acquire().await?;
    let r = load_cr(&mut conn, &auth, id, false).await?;
    Ok(json_etag(StatusCode::OK, &cr_json(&r), r.get("version")))
}

#[derive(Deserialize)]
pub struct CrPatch {
    title: Option<String>,
    comment: Option<String>,
    ops: Option<Vec<Value>>,
}

fn require_author(auth: &Auth, r: &sqlx::postgres::PgRow) -> ApiResult<()> {
    if r.get::<Option<i64>, _>("created_by_user") != Some(auth.user.id) {
        return Err(ApiError::forbidden_msg("only the author can do this"));
    }
    Ok(())
}

pub async fn patch_cr(
    State(state): State<AppState>,
    auth: Auth,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Body(b): Body<CrPatch>,
) -> ApiResult<Response> {
    let expected = if_match(&headers)?;
    let mut tx = state.pool.begin().await?;
    let r = load_cr(&mut tx, &auth, id, true).await?;
    require_author(&auth, &r)?;
    check_version(expected, r.get("version"), "change request", || cr_json(&r))?;
    if r.get::<String, _>("status") != "open" {
        return Err(ApiError::invalid_state(
            "only open change requests can be edited",
        ));
    }
    let ops = match &b.ops {
        Some(o) => Some(
            touched_envs(&mut tx, &auth, o, "change_request.create")
                .await
                .map(|envs| (o.clone(), envs))?,
        ),
        None => None,
    };
    sqlx::query(
        "UPDATE change_request SET title = coalesce($2, title), comment = coalesce($3, comment),
                changes = coalesce($4, changes), environment_ids = coalesce($5, environment_ids),
                decided_by = NULL, decided_at = NULL, decision_comment = NULL, version = version + 1 WHERE id = $1",
    )
    .bind(id)
    .bind(b.title.as_deref())
    .bind(b.comment.as_deref())
    .bind(ops.as_ref().map(|(o, _)| json!({ "ops": o })))
    .bind(ops.as_ref().map(|(_, e)| e.clone()))
    .execute(&mut *tx)
    .await?;
    let nr = load_cr(&mut tx, &auth, id, false).await?;
    let extra = Extra {
        change_request_id: Some(id),
        ..Default::default()
    };
    audit::record(
        &mut tx,
        &auth.actor(),
        "change_request.open",
        &cr_obj(id, &nr.get::<String, _>("title")),
        Some(cr_json(&r)),
        Some(cr_json(&nr)),
        &extra,
    )
    .await?;
    tx.commit().await?;
    Ok(json_etag(StatusCode::OK, &cr_json(&nr), nr.get("version")))
}

pub async fn withdraw_cr(
    State(state): State<AppState>,
    auth: Auth,
    Path(id): Path<i64>,
) -> ApiResult<Response> {
    let mut tx = state.pool.begin().await?;
    let r = load_cr(&mut tx, &auth, id, true).await?;
    require_author(&auth, &r)?;
    if !matches!(r.get::<String, _>("status").as_str(), "open" | "approved") {
        return Err(ApiError::invalid_state(
            "only open or approved change requests can be withdrawn",
        ));
    }
    sqlx::query(
        "UPDATE change_request SET status = 'cancelled', version = version + 1 WHERE id = $1",
    )
    .bind(id)
    .execute(&mut *tx)
    .await?;
    let extra = Extra {
        change_request_id: Some(id),
        ..Default::default()
    };
    audit::record(
        &mut tx,
        &auth.actor(),
        "change_request.withdraw",
        &cr_obj(id, &r.get::<String, _>("title")),
        None,
        Some(json!({ "status": "withdrawn" })),
        &extra,
    )
    .await?;
    tx.commit().await?;
    Ok(no_content())
}

#[derive(Deserialize, Default)]
pub struct DecisionBody {
    #[serde(default)]
    comment: Option<String>,
}

async fn decide(
    state: &AppState,
    auth: &Auth,
    id: i64,
    approve: bool,
    comment: Option<String>,
) -> ApiResult<Response> {
    if auth.is_token() {
        return Err(ApiError::forbidden(
            "change_request.approve",
            "approvals need a person, not a token",
        ));
    }
    let mut tx = state.pool.begin().await?;
    let r = load_cr(&mut tx, auth, id, true).await?;
    let envs: Vec<i64> = r.get("environment_ids");
    for e in sqlx::query("SELECT e.id, e.project_id, e.slug, p.slug AS p FROM environment e JOIN project p ON p.id = e.project_id WHERE e.id = ANY($1)")
        .bind(&envs)
        .fetch_all(&mut *tx)
        .await?
    {
        auth.authz.require_env("change_request.approve", e.get("project_id"), e.get("id"), &format!("{}/{}", e.get::<String, _>("p"), e.get::<String, _>("slug")))?;
    }
    if r.get::<Option<i64>, _>("created_by_user") == Some(auth.user.id) {
        return Err(ApiError::forbidden_msg(
            "you cannot approve or reject your own change request",
        ));
    }
    let status: String = r.get("status");
    let ok = if approve {
        status == "open"
    } else {
        matches!(status.as_str(), "open" | "approved")
    };
    if !ok {
        return Err(ApiError::invalid_state(format!(
            "change request is {}",
            api_status(&status)
        )));
    }
    if !approve && !validate::has_comment(&comment) {
        return Err(ApiError::validation_at(
            "/comment",
            "a reason is required to reject",
        ));
    }
    sqlx::query("UPDATE change_request SET status = $2, decided_by = $3, decided_at = now(), decision_comment = $4, version = version + 1 WHERE id = $1")
        .bind(id)
        .bind(if approve { "approved" } else { "rejected" })
        .bind(auth.user.id)
        .bind(&comment)
        .execute(&mut *tx)
        .await?;
    let extra = Extra {
        comment,
        change_request_id: Some(id),
        ..Default::default()
    };
    let action = if approve {
        "change_request.approve"
    } else {
        "change_request.reject"
    };
    audit::record(
        &mut tx,
        &auth.actor(),
        action,
        &cr_obj(id, &r.get::<String, _>("title")),
        Some(json!({ "status": api_status(&status) })),
        Some(json!({ "status": if approve { "approved" } else { "rejected" } })),
        &extra,
    )
    .await?;
    let nr = load_cr(&mut tx, auth, id, false).await?;
    tx.commit().await?;
    Ok(json_etag(StatusCode::OK, &cr_json(&nr), nr.get("version")))
}

pub async fn approve_cr(
    State(state): State<AppState>,
    auth: Auth,
    Path(id): Path<i64>,
    Body(b): Body<DecisionBody>,
) -> ApiResult<Response> {
    decide(&state, &auth, id, true, b.comment).await
}

pub async fn reject_cr(
    State(state): State<AppState>,
    auth: Auth,
    Path(id): Path<i64>,
    Body(b): Body<DecisionBody>,
) -> ApiResult<Response> {
    decide(&state, &auth, id, false, b.comment).await
}

pub async fn apply_cr(
    State(state): State<AppState>,
    auth: Auth,
    Path(id): Path<i64>,
) -> ApiResult<Response> {
    let mut tx = state.pool.begin().await?;
    let r = load_cr(&mut tx, &auth, id, true).await?;
    let is_author = r.get::<Option<i64>, _>("created_by_user") == Some(auth.user.id);
    let is_approver = r.get::<Option<i64>, _>("decided_by") == Some(auth.user.id);
    if !is_author && !is_approver {
        return Err(ApiError::forbidden_msg(
            "only the author or the approver can apply",
        ));
    }
    if r.get::<String, _>("status") != "approved" {
        return Err(ApiError::invalid_state(format!(
            "change request is {}, not approved",
            api_status(&r.get::<String, _>("status"))
        )));
    }
    let list: Vec<Value> = r
        .get::<Value, _>("changes")
        .get("ops")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut ctx = WriteCtx::new(&auth, &state.cfg, Some(r.get::<String, _>("comment")));
    ctx.change_request_id = Some(id);
    match run_ops(&mut tx, &ctx, &list).await {
        Ok((results, env_ids)) => {
            sqlx::query("UPDATE change_request SET status = 'applied', applied_at = now(), version = version + 1 WHERE id = $1").bind(id).execute(&mut *tx).await?;
            let extra = Extra {
                change_request_id: Some(id),
                comment: Some(r.get::<String, _>("comment")),
                ..Default::default()
            };
            audit::record(&mut tx, &auth.actor(), "change_request.apply", &cr_obj(id, &r.get::<String, _>("title")), Some(json!({ "status": "approved" })), Some(json!({ "status": "applied", "approved_by": r.get::<Option<i64>, _>("decided_by") })), &extra).await?;
            let revs: BTreeMap<String, i64> = model::revisions(&mut tx, &env_ids)
                .await?
                .into_iter()
                .collect();
            let group = audit::group_id(&mut tx).await?;
            tx.commit().await?;
            Ok(with_group(Json(json!({ "group_id": group, "applied": true, "results": results, "revisions": revs })).into_response(), Some(&group)))
        }
        Err(e) => {
            tx.rollback().await?;
            if e.kind == "version-mismatch" {
                sqlx::query("UPDATE change_request SET status = 'conflicted', version = version + 1 WHERE id = $1").bind(id).execute(&state.pool).await?;
            }
            Err(e)
        }
    }
}
