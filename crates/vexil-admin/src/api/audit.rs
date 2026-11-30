//! Audit log query and reverts (05 §17).

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::postgres::PgRow;
use sqlx::{PgConnection, Postgres, QueryBuilder, Row};

use crate::audit;
use crate::auth::Auth;
use crate::error::{ApiError, ApiResult};
use crate::http::{Body, clamp_limit, decode_cursor, page, with_group};
use crate::model::{self, EnvRow, FeatureRow, ProjectRow};
use crate::ops::{self, IdentityOverrideInput, WriteCtx};
use crate::state::AppState;

const SELECT: &str = "SELECT a.id, a.occurred_at, a.xact_id::text AS group_id, a.actor_kind, a.actor_user_id, a.actor_token_id,
        a.actor_label, a.action, a.object_type, a.object_id, a.object_label, a.project_id, a.environment_id, a.feature_id,
        a.change_request_id, a.before, a.after, a.comment, host(a.ip) AS ip, a.user_agent,
        u.email AS owner_email, u.name AS owner_name
   FROM audit_event a LEFT JOIN app_user u ON u.id = a.actor_user_id";

pub fn event_json(r: &PgRow) -> Value {
    let kind: String = r.get("actor_kind");
    let after: Option<Value> = r.get("after");
    let before: Option<Value> = r.get("before");
    let meta = audit::meta_of(&after);
    let public_after = audit::public_after(&after);
    let mut object = meta.get("object").cloned().unwrap_or_else(|| json!({}));
    if object.get("kind").is_none() {
        object = json!({ "kind": r.get::<String, _>("object_type"), "id": r.get::<Option<i64>, _>("object_id"), "name": r.get::<String, _>("object_label") });
    }
    let actor = match kind.as_str() {
        "token" => json!({
            "kind": "token", "id": r.get::<Option<i64>, _>("actor_token_id"), "name": r.get::<String, _>("actor_label"),
            "owner": { "id": r.get::<Option<i64>, _>("actor_user_id"), "email": r.get::<Option<String>, _>("owner_email"), "name": r.get::<Option<String>, _>("owner_name") },
        }),
        "user" => {
            json!({ "kind": "user", "id": r.get::<Option<i64>, _>("actor_user_id"), "name": r.get::<String, _>("actor_label") })
        }
        other => json!({ "kind": other, "id": null, "name": r.get::<String, _>("actor_label") }),
    };
    json!({
        "id": r.get::<i64, _>("id"), "at": r.get::<DateTime<Utc>, _>("occurred_at"), "group_id": r.get::<String, _>("group_id"),
        "actor": actor, "action": r.get::<String, _>("action"), "object": object,
        "before": before, "after": public_after, "diff": audit::diff(&before, &public_after),
        "comment": r.get::<Option<String>, _>("comment"), "ip": r.get::<Option<String>, _>("ip"),
        "user_agent": r.get::<Option<String>, _>("user_agent"), "revert_of": meta.get("revert_of").cloned().unwrap_or(Value::Null),
        "change_request_id": r.get::<Option<i64>, _>("change_request_id"),
    })
}

#[derive(Deserialize, Default)]
pub struct AuditQuery {
    actor: Option<String>,
    actor_kind: Option<String>,
    project: Option<String>,
    environment: Option<String>,
    feature: Option<String>,
    segment: Option<String>,
    identifier: Option<String>,
    group_id: Option<String>,
    from: Option<DateTime<Utc>>,
    to: Option<DateTime<Utc>>,
    q: Option<String>,
    cursor: Option<String>,
    limit: Option<i64>,
}

/// Projects/environments whose audit events the caller may read.
async fn visibility(conn: &mut PgConnection, auth: &Auth) -> ApiResult<(Vec<i64>, Vec<i64>)> {
    let rows = sqlx::query("SELECT p.id AS pid, e.id AS eid FROM project p LEFT JOIN environment e ON e.project_id = p.id").fetch_all(&mut *conn).await?;
    let mut ps = Vec::new();
    let mut es = Vec::new();
    for r in rows {
        let pid: i64 = r.get("pid");
        if !auth.authz.project_has("audit.read", pid) {
            continue;
        }
        if !ps.contains(&pid) {
            ps.push(pid);
        }
        if let Some(eid) = r.get::<Option<i64>, _>("eid")
            && auth.authz.env_role(pid, eid).is_some()
        {
            es.push(eid);
        }
    }
    Ok((ps, es))
}

pub async fn list(
    State(state): State<AppState>,
    auth: Auth,
    raw: axum::extract::RawQuery,
) -> ApiResult<Json<Value>> {
    // `action` may repeat, which serde_urlencoded rejects: parse it separately.
    let rest: Vec<&str> = raw
        .0
        .as_deref()
        .unwrap_or("")
        .split('&')
        .filter(|kv| !kv.is_empty() && !kv.starts_with("action="))
        .collect();
    let uri: axum::http::Uri = format!("/?{}", rest.join("&"))
        .parse()
        .map_err(|_| ApiError::validation("invalid query string"))?;
    let Query(q) =
        Query::<AuditQuery>::try_from_uri(&uri).map_err(|e| ApiError::validation(e.body_text()))?;
    let mut conn = state.pool.acquire().await?;
    let (ps, es) = visibility(&mut conn, &auth).await?;
    let org_ok = auth.authz.org_has("member.read");
    if ps.is_empty() && !org_ok {
        return Err(ApiError::forbidden("audit.read", "any project"));
    }
    let limit = clamp_limit(q.limit);
    let mut b: QueryBuilder<Postgres> = QueryBuilder::new(SELECT);
    b.push(" WHERE ((a.project_id = ANY(")
        .push_bind(ps.clone())
        .push(") AND (a.environment_id IS NULL OR a.environment_id = ANY(")
        .push_bind(es.clone())
        .push(")))");
    if org_ok {
        b.push(" OR a.project_id IS NULL");
    }
    b.push(")");
    if let Some(c) = decode_cursor(q.cursor.as_deref())?.and_then(|v| v.as_i64()) {
        b.push(" AND a.id < ").push_bind(c);
    }
    if let Some(a) = &q.actor {
        match a.as_str() {
            "system" | "import" => {
                b.push(" AND a.actor_kind = ").push_bind(a.clone());
            }
            t if t.starts_with("token:") => {
                let id: i64 = t[6..]
                    .parse()
                    .map_err(|_| ApiError::validation_at("actor", "token:<id>"))?;
                b.push(" AND a.actor_token_id = ").push_bind(id);
            }
            u => {
                let id: i64 = u.parse().map_err(|_| {
                    ApiError::validation_at("actor", "user id, token:<id>, system or import")
                })?;
                b.push(" AND a.actor_user_id = ").push_bind(id);
            }
        }
    }
    if let Some(k) = &q.actor_kind {
        b.push(" AND a.actor_kind = ").push_bind(k.clone());
    }
    let mut project_id = None;
    if let Some(p) = &q.project {
        let pr = model::project(&mut conn, &auth, p).await?;
        b.push(" AND a.project_id = ").push_bind(pr.id);
        project_id = Some(pr);
    }
    if let Some(e) = &q.environment {
        match &project_id {
            Some(p) => {
                let env = model::env(&mut conn, &auth, p, e).await?;
                b.push(" AND a.environment_id = ").push_bind(env.id);
            }
            None => {
                b.push(" AND a.after->'_meta'->'object'->>'environment' = ")
                    .push_bind(e.clone());
            }
        }
    }
    for (key, val) in [
        ("feature", &q.feature),
        ("segment", &q.segment),
        ("identifier", &q.identifier),
    ] {
        if let Some(v) = val {
            b.push(format!(" AND (a.after->'_meta'->'object'->>'{key}') = "))
                .push_bind(v.clone());
        }
    }
    // `action` is repeatable; prefix match when it ends with '.'.
    let actions: Vec<String> = raw
        .0
        .as_deref()
        .unwrap_or("")
        .split('&')
        .filter_map(|kv| kv.strip_prefix("action="))
        .map(|v| {
            percent_encoding::percent_decode_str(v)
                .decode_utf8_lossy()
                .into_owned()
        })
        .collect();
    if !actions.is_empty() {
        b.push(" AND (");
        for (i, a) in actions.iter().enumerate() {
            if i > 0 {
                b.push(" OR ");
            }
            if a.ends_with('.') {
                b.push("a.action LIKE ").push_bind(format!("{a}%"));
            } else {
                b.push("a.action = ").push_bind(a.clone());
            }
        }
        b.push(")");
    }
    if let Some(g) = &q.group_id {
        b.push(" AND a.xact_id::text = ").push_bind(g.clone());
    }
    if let Some(f) = q.from {
        b.push(" AND a.occurred_at >= ").push_bind(f);
    }
    if let Some(t) = q.to {
        b.push(" AND a.occurred_at < ").push_bind(t);
    }
    if let Some(text) = &q.q {
        b.push(" AND a.comment ILIKE ")
            .push_bind(format!("%{text}%"));
    }
    b.push(" ORDER BY a.id DESC LIMIT ").push_bind(limit + 1);
    let rows = b.build().fetch_all(&mut *conn).await?;
    let items: Vec<Value> = rows.iter().map(event_json).collect();
    Ok(Json(page(items, limit, |e| e["id"].clone())))
}

async fn load_event(conn: &mut PgConnection, auth: &Auth, id: i64) -> ApiResult<PgRow> {
    let r = sqlx::query(sql!("{SELECT} WHERE a.id = $1"))
        .bind(id)
        .fetch_optional(&mut *conn)
        .await?
        .ok_or_else(|| ApiError::not_found("audit event"))?;
    let visible = match r.get::<Option<i64>, _>("project_id") {
        Some(pid) => {
            auth.authz.project_has("audit.read", pid)
                && r.get::<Option<i64>, _>("environment_id")
                    .is_none_or(|e| auth.authz.env_role(pid, e).is_some())
        }
        None => auth.authz.org_has("member.read"),
    };
    if visible {
        Ok(r)
    } else {
        Err(ApiError::not_found("audit event"))
    }
}

pub async fn get_one(
    State(state): State<AppState>,
    auth: Auth,
    Path(id): Path<i64>,
) -> ApiResult<Json<Value>> {
    let mut conn = state.pool.acquire().await?;
    Ok(Json(event_json(&load_event(&mut conn, &auth, id).await?)))
}

async fn by_ids(
    conn: &mut PgConnection,
    auth: &Auth,
    r: &PgRow,
) -> ApiResult<(ProjectRow, Option<EnvRow>, Option<FeatureRow>)> {
    let pid: i64 = r
        .get::<Option<i64>, _>("project_id")
        .ok_or_else(|| ApiError::invalid_state("event has no project"))?;
    let p = sqlx::query(sql!(
        "SELECT {} FROM project WHERE id = $1",
        model::PROJECT_COLS
    ))
    .bind(pid)
    .fetch_optional(&mut *conn)
    .await?
    .map(|r| model::project_from(&r))
    .filter(|p| auth.authz.can_see_project(p.id))
    .ok_or_else(|| ApiError::invalid_state("the project no longer exists"))?;
    let e = match r.get::<Option<i64>, _>("environment_id") {
        Some(eid) => Some(
            sqlx::query(sql!(
                "SELECT {} FROM environment WHERE id = $1",
                model::ENV_COLS
            ))
            .bind(eid)
            .fetch_optional(&mut *conn)
            .await?
            .map(|r| model::env_from(&r))
            .ok_or_else(|| ApiError::invalid_state("the environment no longer exists"))?,
        ),
        None => None,
    };
    let f = match r.get::<Option<i64>, _>("feature_id") {
        Some(fid) => Some(
            sqlx::query(sql!(
                "SELECT {} FROM feature WHERE id = $1",
                model::FEATURE_COLS
            ))
            .bind(fid)
            .fetch_optional(&mut *conn)
            .await?
            .map(|r| model::feature_from(&r))
            .ok_or_else(|| ApiError::invalid_state("the feature no longer exists"))?,
        ),
        None => None,
    };
    Ok((p, e, f))
}

fn version_of(v: &Option<Value>) -> Option<i64> {
    v.as_ref()
        .and_then(|v| v.get("version"))
        .and_then(Value::as_i64)
}

/// Picks the version to write against: the event's `after` version unless the caller overrides
/// (`expected_version`) or forces; a later change → 409 so nothing is silently clobbered.
fn pick_version(
    current: i64,
    after: Option<i64>,
    expected: Option<i64>,
    force: bool,
) -> ApiResult<i64> {
    if force {
        return Ok(current);
    }
    let want = expected.or(after).unwrap_or(current);
    if want != current {
        return Err(ApiError::invalid_state(format!("the object changed since (now at version {current}); review and pass expected_version or force")).with("current_version", current));
    }
    Ok(current)
}

/// Reverts one event inside the caller's transaction.
async fn revert_event(
    conn: &mut PgConnection,
    ctx: &WriteCtx<'_>,
    r: &PgRow,
    expected: Option<i64>,
    force: bool,
) -> ApiResult<()> {
    let action: String = r.get("action");
    let before: Option<Value> = r.get("before");
    let after_raw: Option<Value> = r.get("after");
    let meta = audit::meta_of(&after_raw);
    let after = audit::public_after(&after_raw);
    let obj = meta.get("object").cloned().unwrap_or(Value::Null);
    let auth = ctx.auth;
    let (p, e, f) = match action.as_str() {
        "feature_state.update"
        | "segment_override.create"
        | "segment_override.update"
        | "segment_override.delete"
        | "identity_override.create"
        | "identity_override.update"
        | "identity_override.delete"
        | "feature.archive"
        | "feature.unarchive" => by_ids(conn, auth, r).await?,
        other => {
            return Err(ApiError::invalid_state(format!(
                "{other} events cannot be reverted automatically"
            )));
        }
    };
    let f = f.ok_or_else(|| ApiError::invalid_state("event has no feature"))?;
    let b = before.clone().unwrap_or(Value::Null);
    match action.as_str() {
        "feature_state.update" => {
            let e = e.ok_or_else(|| ApiError::invalid_state("event has no environment"))?;
            let cur = ops::load_state(conn, &p, &f, &e, true).await?;
            let v = pick_version(cur.get("version"), version_of(&after), expected, force)?;
            let enabled = b.get("enabled").and_then(Value::as_bool);
            let value = Some(b.get("value").cloned().filter(|v| !v.is_null()));
            ops::set_state(conn, ctx, &p, &f, &e, enabled, value, v).await?;
        }
        a if a.starts_with("segment_override.") => {
            let e = e.ok_or_else(|| ApiError::invalid_state("event has no environment"))?;
            let seg = obj
                .get("segment")
                .and_then(Value::as_str)
                .ok_or_else(|| ApiError::invalid_state("event has no segment"))?
                .to_owned();
            let current: Option<i64> = sqlx::query_scalar(
                "SELECT so.version FROM segment_override so JOIN segment s ON s.id = so.segment_id
                  WHERE so.feature_id = $1 AND so.environment_id = $2 AND s.name = $3",
            )
            .bind(f.id)
            .bind(e.id)
            .bind(&seg)
            .fetch_optional(&mut *conn)
            .await?;
            match (a, current) {
                ("segment_override.create", Some(cur)) => {
                    let v = pick_version(cur, version_of(&after), expected, force)?;
                    ops::delete_segment_override(conn, ctx, &p, &f, &e, &seg, v).await?;
                }
                ("segment_override.update", Some(cur)) => {
                    let v = pick_version(cur, version_of(&after), expected, force)?;
                    let enabled = b.get("enabled").and_then(Value::as_bool).unwrap_or(false);
                    let priority = b.get("priority").and_then(Value::as_i64).map(|p| p as i32);
                    ops::put_segment_override(
                        conn,
                        ctx,
                        &p,
                        &f,
                        &e,
                        &seg,
                        enabled,
                        b.get("value").cloned().filter(|v| !v.is_null()),
                        priority,
                        Some(v),
                    )
                    .await?;
                }
                ("segment_override.delete", None) => {
                    let enabled = b.get("enabled").and_then(Value::as_bool).unwrap_or(false);
                    let priority = b.get("priority").and_then(Value::as_i64).map(|p| p as i32);
                    ops::put_segment_override(
                        conn,
                        ctx,
                        &p,
                        &f,
                        &e,
                        &seg,
                        enabled,
                        b.get("value").cloned().filter(|v| !v.is_null()),
                        priority,
                        None,
                    )
                    .await?;
                }
                _ => {
                    return Err(ApiError::invalid_state(
                        "the segment override changed since this event",
                    ));
                }
            }
        }
        a if a.starts_with("identity_override.") => {
            let e = e.ok_or_else(|| ApiError::invalid_state("event has no environment"))?;
            let ident = obj
                .get("identifier")
                .and_then(Value::as_str)
                .ok_or_else(|| ApiError::invalid_state("event has no identifier"))?
                .to_owned();
            let current: Option<i64> = sqlx::query_scalar("SELECT version FROM identity_override WHERE feature_id = $1 AND environment_id = $2 AND identifier = $3")
                .bind(f.id)
                .bind(e.id)
                .bind(&ident)
                .fetch_optional(&mut *conn)
                .await?;
            let input = || IdentityOverrideInput {
                enabled: b.get("enabled").and_then(Value::as_bool).unwrap_or(false),
                value: b.get("value").cloned().filter(|v| !v.is_null()),
                comment: b.get("comment").and_then(Value::as_str).map(str::to_owned),
                expires_at: b
                    .get("expires_at")
                    .and_then(|v| serde_json::from_value(v.clone()).ok())
                    .filter(|t: &DateTime<Utc>| *t > Utc::now()),
            };
            match (a, current) {
                ("identity_override.create", Some(cur)) => {
                    let v = pick_version(cur, version_of(&after), expected, force)?;
                    ops::delete_identity_override(conn, ctx, &p, &f, &e, &ident, Some(v)).await?;
                }
                ("identity_override.update", Some(cur)) => {
                    let v = pick_version(cur, version_of(&after), expected, force)?;
                    ops::put_identity_override(conn, ctx, &p, &f, &e, &ident, &input(), Some(v))
                        .await?;
                }
                ("identity_override.delete", None) => {
                    ops::put_identity_override(conn, ctx, &p, &f, &e, &ident, &input(), None)
                        .await?;
                }
                _ => {
                    return Err(ApiError::invalid_state(
                        "the identity override changed since this event",
                    ));
                }
            }
        }
        "feature.archive" | "feature.unarchive" => {
            auth.authz
                .require_project("feature.archive", p.id, &p.slug)?;
            let v = pick_version(f.version, version_of(&after), expected, force)?;
            let archive = action == "feature.unarchive";
            let owners = model::owner_ids(conn, f.id).await?;
            let row = sqlx::query(sql!(
                "UPDATE feature SET archived_at = CASE WHEN $2 THEN now() END, archived_by = CASE WHEN $2 THEN $3 END,
                        version = version + 1, updated_at = now() WHERE id = $1 AND version = $4 RETURNING {}",
                model::FEATURE_COLS
            ))
            .bind(f.id)
            .bind(archive)
            .bind(auth.user.id)
            .bind(v)
            .fetch_optional(&mut *conn)
            .await?
            .ok_or_else(|| ApiError::invalid_state("the feature changed since"))?;
            let nf = model::feature_from(&row);
            let o = audit::Obj {
                kind: "feature",
                id: Some(f.id),
                project: Some(p.slug.clone()),
                feature: Some(f.name.clone()),
                project_id: Some(p.id),
                feature_id: Some(f.id),
                ..Default::default()
            };
            audit::record(
                conn,
                &ctx.actor,
                if archive {
                    "feature.archive"
                } else {
                    "feature.unarchive"
                },
                &o,
                Some(f.audit_json(&owners)),
                Some(nf.audit_json(&owners)),
                &ctx.extra(),
            )
            .await?;
        }
        _ => unreachable!(),
    }
    Ok(())
}

#[derive(Deserialize, Default)]
pub struct RevertBody {
    #[serde(default)]
    comment: Option<String>,
    #[serde(default)]
    expected_version: Option<i64>,
    #[serde(default)]
    force: bool,
}

pub async fn revert_one(
    State(state): State<AppState>,
    auth: Auth,
    Path(id): Path<i64>,
    Body(b): Body<RevertBody>,
) -> ApiResult<Response> {
    let mut tx = state.pool.begin().await?;
    let r = load_event(&mut tx, &auth, id).await?;
    let mut ctx = WriteCtx::new(&auth, &state.cfg, b.comment);
    ctx.revert_of = Some(id);
    revert_event(&mut tx, &ctx, &r, b.expected_version, b.force).await?;
    let group = audit::group_id(&mut tx).await?;
    tx.commit().await?;
    Ok(with_group(
        (
            StatusCode::OK,
            Json(json!({ "reverted": [id], "group_id": group })),
        )
            .into_response(),
        Some(&group),
    ))
}

pub async fn revert_group(
    State(state): State<AppState>,
    auth: Auth,
    Path(group_id): Path<String>,
    Body(b): Body<RevertBody>,
) -> ApiResult<Response> {
    if group_id.is_empty() || !group_id.bytes().all(|c| c.is_ascii_digit()) {
        return Err(ApiError::not_found("audit group"));
    }
    let mut tx = state.pool.begin().await?;
    let ids: Vec<i64> = sqlx::query_scalar(
        "SELECT id FROM audit_event WHERE xact_id::text = $1 AND action NOT LIKE 'change_request.%' AND action <> 'environment_key.view' ORDER BY id DESC",
    )
    .bind(&group_id)
    .fetch_all(&mut *tx)
    .await?;
    if ids.is_empty() {
        return Err(ApiError::not_found("audit group"));
    }
    let mut done = Vec::new();
    for id in ids {
        let r = load_event(&mut tx, &auth, id).await?;
        let mut ctx = WriteCtx::new(&auth, &state.cfg, b.comment.clone());
        ctx.revert_of = Some(id);
        revert_event(&mut tx, &ctx, &r, None, b.force)
            .await
            .map_err(|e| e.with("event_id", id))?;
        done.push(id);
    }
    let group = audit::group_id(&mut tx).await?;
    tx.commit().await?;
    Ok(with_group(
        (
            StatusCode::OK,
            Json(json!({ "reverted": done, "group_id": group })),
        )
            .into_response(),
        Some(&group),
    ))
}
