//! Feature × environment matrix (05 §11) and the stale-flag report (05 §19).

use std::collections::{BTreeMap, HashMap};

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;

use super::features::{FeatureFilter, filtered_features};
use crate::auth::Auth;
use crate::error::{ApiError, ApiResult};
use crate::http::{clamp_limit, encode_cursor};
use crate::model::{self, EnvRow};
use crate::state::AppState;

fn pick_envs(all: Vec<EnvRow>, wanted: &Option<String>) -> ApiResult<Vec<EnvRow>> {
    match wanted.as_deref().filter(|s| !s.is_empty()) {
        None => Ok(all),
        Some(list) => {
            let mut out = Vec::new();
            for slug in list.split(',') {
                let e = all.iter().find(|e| e.slug == slug).ok_or_else(|| {
                    ApiError::validation_at("environments", format!("unknown environment {slug}"))
                })?;
                out.push(e.clone());
            }
            Ok(out)
        }
    }
}

pub async fn matrix(
    State(state): State<AppState>,
    auth: Auth,
    headers: HeaderMap,
    Path(project): Path<String>,
    Query(q): Query<FeatureFilter>,
) -> ApiResult<Response> {
    let mut conn = state.pool.acquire().await?;
    let p = model::project(&mut conn, &auth, &project).await?;
    auth.authz.require_project("report.read", p.id, &p.slug)?;
    let envs = pick_envs(model::envs(&mut conn, &auth, &p).await?, &q.environments)?;
    let stamp: Option<String> = sqlx::query_scalar(
        "SELECT string_agg(id || ':' || revision, ',' ORDER BY id) || '|' || coalesce((SELECT max(updated_at)::text || count(*) FROM feature WHERE project_id = $1), '')
           FROM environment WHERE project_id = $1",
    )
    .bind(p.id)
    .fetch_one(&mut *conn)
    .await?;
    let etag = format!(
        "\"m-{}\"",
        &hex::encode(crate::crypto::sha256(
            format!(
                "{}|{}|{:?}|{}",
                stamp.unwrap_or_default(),
                auth.user.id,
                q.environments,
                q.cursor.clone().unwrap_or_default()
            )
            .as_bytes()
        ))[..20]
    );
    if headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        == Some(etag.as_str())
    {
        return Ok((StatusCode::NOT_MODIFIED, [(header::ETAG, etag)]).into_response());
    }
    let limit = clamp_limit(Some(q.limit.unwrap_or(500)));
    let mut feats = filtered_features(&mut conn, &auth, &p, &q, limit).await?;
    let next = if feats.len() as i64 > limit {
        feats.truncate(limit as usize);
        feats.last().map(|f| encode_cursor(&json!(f.name)))
    } else {
        None
    };
    let fids: Vec<i64> = feats.iter().map(|f| f.id).collect();
    let eids: Vec<i64> = envs.iter().map(|e| e.id).collect();
    let rows = sqlx::query(
        "SELECT s.feature_id, s.environment_id, s.enabled, s.value, s.version,
                (SELECT count(*) FROM segment_override o WHERE o.feature_id = s.feature_id AND o.environment_id = s.environment_id) AS so,
                (SELECT count(*) FROM identity_override i WHERE i.feature_id = s.feature_id AND i.environment_id = s.environment_id
                    AND (i.expires_at IS NULL OR i.expires_at > now())) AS io
           FROM feature_state s WHERE s.feature_id = ANY($1) AND s.environment_id = ANY($2)",
    )
    .bind(&fids)
    .bind(&eids)
    .fetch_all(&mut *conn)
    .await?;
    let mut cells: HashMap<i64, BTreeMap<String, Value>> = HashMap::new();
    for r in rows {
        let eid: i64 = r.get("environment_id");
        let Some(e) = envs.iter().find(|e| e.id == eid) else {
            continue;
        };
        cells.entry(r.get("feature_id")).or_default().insert(
            e.slug.clone(),
            json!({ "enabled": r.get::<bool, _>("enabled"), "value": r.get::<Option<Value>, _>("value"), "version": r.get::<i64, _>("version"),
                    "segment_overrides": r.get::<i64, _>("so"), "identity_overrides": r.get::<i64, _>("io") }),
        );
    }
    let owners = sqlx::query("SELECT feature_id, array_agg(user_id ORDER BY user_id) AS o FROM feature_owner WHERE feature_id = ANY($1) GROUP BY feature_id")
        .bind(&fids)
        .fetch_all(&mut *conn)
        .await?;
    let owners: HashMap<i64, Vec<i64>> = owners
        .iter()
        .map(|r| (r.get("feature_id"), r.get("o")))
        .collect();
    let changed = sqlx::query(
        "SELECT feature_id, last_changed_at FROM v_feature_last_change WHERE feature_id = ANY($1)",
    )
    .bind(&fids)
    .fetch_all(&mut *conn)
    .await?;
    let changed: HashMap<i64, Option<DateTime<Utc>>> = changed
        .iter()
        .map(|r| (r.get("feature_id"), r.get("last_changed_at")))
        .collect();
    let features: Vec<Value> = feats
        .iter()
        .map(|f| {
            json!({
                "name": f.name, "description": f.description, "value_kind": f.value_kind, "legacy_name": f.legacy_name,
                "owners": owners.get(&f.id).cloned().unwrap_or_default(), "archived": f.archived_at.is_some(),
                "last_changed_at": changed.get(&f.id).cloned().flatten(), "version": f.version,
                "cells": cells.remove(&f.id).unwrap_or_default(),
            })
        })
        .collect();
    let body = json!({
        "project": p.slug,
        "environments": envs.iter().map(|e| json!({ "slug": e.slug, "name": e.name, "protected": e.protected,
            "approval_required": e.approval_required, "ui_group": e.ui_group, "revision": e.revision,
            "role": auth.authz.env_role(p.id, e.id), "permissions": auth.authz.env_perms(p.id, e.id) })).collect::<Vec<_>>(),
        "features": features,
        "next_cursor": next,
    });
    Ok(([(header::ETAG, etag)], Json(body)).into_response())
}

#[derive(Deserialize)]
pub struct StaleQuery {
    days: Option<i32>,
    environments: Option<String>,
    include_archived: Option<bool>,
}

/// `last requested` per environment for the project's features, from Prometheus (D12.1).
async fn last_requested(
    state: &AppState,
    project: &str,
    days: i32,
) -> Option<HashMap<String, BTreeMap<String, DateTime<Utc>>>> {
    let base = state.cfg.prometheus_url.as_ref()?;
    let query = format!(
        "max by (environment, feature) (last_over_time(timestamp(increase(vexil_runtime_flag_reads_total{{project=\"{project}\"}}[1h]) > 0)[{days}d:1h]))"
    );
    let resp: Value = state
        .http
        .get(format!(
            "{}/api/v1/query?query={}",
            base.trim_end_matches('/'),
            percent_encoding::utf8_percent_encode(&query, percent_encoding::NON_ALPHANUMERIC)
        ))
        .send()
        .await
        .ok()?
        .json()
        .await
        .ok()?;
    let mut out: HashMap<String, BTreeMap<String, DateTime<Utc>>> = HashMap::new();
    for r in resp.pointer("/data/result")?.as_array()? {
        let feature = r.pointer("/metric/feature")?.as_str()?.to_owned();
        let env = r.pointer("/metric/environment")?.as_str()?.to_owned();
        let ts: f64 = r.pointer("/value/1")?.as_str()?.parse().ok()?;
        let t = DateTime::from_timestamp(ts as i64, 0)?;
        out.entry(feature).or_default().insert(env, t);
    }
    Some(out)
}

pub async fn stale(
    State(state): State<AppState>,
    auth: Auth,
    Path(project): Path<String>,
    Query(q): Query<StaleQuery>,
) -> ApiResult<Json<Value>> {
    let mut conn = state.pool.acquire().await?;
    let p = model::project(&mut conn, &auth, &project).await?;
    auth.authz.require_project("report.read", p.id, &p.slug)?;
    let days = q.days.unwrap_or(30).clamp(1, 3650);
    let all = model::envs(&mut conn, &auth, &p).await?;
    let envs: Vec<EnvRow> = match q.environments.as_deref().filter(|s| !s.is_empty()) {
        Some(_) => pick_envs(all, &q.environments)?,
        None => all.into_iter().filter(|e| e.protected).collect(),
    };
    if envs.is_empty() {
        return Ok(Json(
            json!({ "days": days, "environments": [], "items": [] }),
        ));
    }
    let eids: Vec<i64> = envs.iter().map(|e| e.id).collect();
    let rows = sqlx::query(
        "SELECT f.id, f.name, f.value_kind, v.last_changed_at,
                (SELECT array_agg(user_id ORDER BY user_id) FROM feature_owner o WHERE o.feature_id = f.id) AS owners,
                (SELECT count(DISTINCT (s.enabled, s.value)) FROM feature_state s WHERE s.feature_id = f.id AND s.environment_id = ANY($2)) AS variants,
                (SELECT bool_and(s.enabled) FROM feature_state s WHERE s.feature_id = f.id AND s.environment_id = ANY($2)) AS enabled,
                (SELECT s.value FROM feature_state s WHERE s.feature_id = f.id AND s.environment_id = ANY($2) LIMIT 1) AS value,
                (SELECT count(*) FROM segment_override o WHERE o.feature_id = f.id AND o.environment_id = ANY($2))
              + (SELECT count(*) FROM identity_override i WHERE i.feature_id = f.id AND i.environment_id = ANY($2)
                    AND (i.expires_at IS NULL OR i.expires_at > now())) AS overrides
           FROM feature f JOIN v_feature_last_change v ON v.feature_id = f.id
          WHERE f.project_id = $1 AND ($3 OR f.archived_at IS NULL)
            AND v.last_changed_at < now() - make_interval(days => $4)
          ORDER BY v.last_changed_at",
    )
    .bind(p.id)
    .bind(&eids)
    .bind(q.include_archived.unwrap_or(false))
    .bind(days)
    .fetch_all(&mut *conn)
    .await?;
    let requested = last_requested(&state, &p.slug, days).await;
    let now = Utc::now();
    let items: Vec<Value> = rows
        .iter()
        .filter(|r| r.get::<i64, _>("variants") == 1 && r.get::<i64, _>("overrides") == 0)
        .map(|r| {
            let name: String = r.get("name");
            let enabled = r.get::<Option<bool>, _>("enabled").unwrap_or(false);
            let kind: String = r.get("value_kind");
            let value: Option<Value> = r.get("value");
            let suggestion = if !enabled {
                "remove_flag_and_dead_code"
            } else if kind == "boolean_only" || kind == "bool" || (kind == "percent" && value == Some(json!(100))) {
                "remove_flag_keep_code_path_on"
            } else {
                "review_value"
            };
            let changed: Option<DateTime<Utc>> = r.get("last_changed_at");
            let lr = requested.as_ref().map(|m| {
                let per = m.get(&name).cloned().unwrap_or_default();
                json!(envs.iter().filter_map(|e| per.get(&e.slug).map(|t| (e.slug.clone(), *t))).collect::<BTreeMap<_, _>>())
            });
            json!({
                "feature": name, "owners": r.get::<Option<Vec<i64>>, _>("owners").unwrap_or_default(), "value_kind": kind,
                "last_changed_at": changed, "days_unchanged": changed.map(|c| (now - c).num_days()),
                "state": { "enabled": enabled, "value": value }, "last_requested_at": lr, "suggestion": suggestion,
            })
        })
        .collect();
    Ok(Json(
        json!({ "days": days, "environments": envs.iter().map(|e| e.slug.clone()).collect::<Vec<_>>(), "items": items }),
    ))
}
