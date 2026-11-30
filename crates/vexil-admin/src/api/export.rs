//! Project export/import in the `vexil.project/v1` format (05 §18).

use std::collections::{BTreeMap, BTreeSet};

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{PgConnection, Row};

use crate::audit::{self, Extra, Obj};
use crate::auth::Auth;
use crate::crypto;
use crate::error::{ApiError, ApiResult};
use crate::http::Body;
use crate::model::{self, ProjectRow};
use crate::state::AppState;
use crate::validate;

pub const FORMAT: &str = "vexil.project/v1";

#[derive(Deserialize)]
pub struct ExportQuery {
    include_keys: Option<bool>,
    include: Option<String>,
}

pub async fn export_doc(
    conn: &mut PgConnection,
    p: &ProjectRow,
    envs: &[model::EnvRow],
    include_keys: bool,
    with_identities: bool,
) -> ApiResult<Value> {
    let env_json: Vec<Value> = envs
        .iter()
        .map(|e| {
            let mut j = json!({ "slug": e.slug, "name": e.name, "protected": e.protected, "approval_required": e.approval_required,
                                "trait_allowlist": e.trait_allowlist, "ui_group": e.ui_group, "sort_order": e.sort_order });
            if include_keys {
                j["client_key"] = json!(e.client_key);
            }
            j
        })
        .collect();
    let segs = sqlx::query(
        "SELECT name, description, rules FROM segment WHERE project_id = $1 ORDER BY name",
    )
    .bind(p.id)
    .fetch_all(&mut *conn)
    .await?;
    let segments: Vec<Value> = segs
        .iter()
        .map(|r| json!({ "name": r.get::<String, _>("name"), "description": r.get::<String, _>("description"), "rules": validate::rules_to_api(&r.get::<Value, _>("rules")) }))
        .collect();
    let feats = sqlx::query(sql!(
        "SELECT {} FROM feature WHERE project_id = $1 ORDER BY name",
        model::FEATURE_COLS
    ))
    .bind(p.id)
    .fetch_all(&mut *conn)
    .await?;
    let mut features = Vec::new();
    for fr in &feats {
        let f = model::feature_from(fr);
        let owners: Vec<String> = sqlx::query_scalar("SELECT u.email FROM feature_owner o JOIN app_user u ON u.id = o.user_id WHERE o.feature_id = $1 AND u.email IS NOT NULL ORDER BY u.email")
            .bind(f.id)
            .fetch_all(&mut *conn)
            .await?;
        let mut states = BTreeMap::new();
        for e in envs {
            let s = sqlx::query("SELECT enabled, value FROM feature_state WHERE feature_id = $1 AND environment_id = $2").bind(f.id).bind(e.id).fetch_optional(&mut *conn).await?;
            let Some(s) = s else { continue };
            let sos = sqlx::query("SELECT g.name, so.priority, so.enabled, so.value FROM segment_override so JOIN segment g ON g.id = so.segment_id WHERE so.feature_id = $1 AND so.environment_id = $2 ORDER BY so.priority")
                .bind(f.id)
                .bind(e.id)
                .fetch_all(&mut *conn)
                .await?;
            let ios = if with_identities {
                sqlx::query("SELECT identifier, enabled, value, comment, expires_at FROM identity_override WHERE feature_id = $1 AND environment_id = $2 AND (expires_at IS NULL OR expires_at > now()) ORDER BY identifier")
                    .bind(f.id)
                    .bind(e.id)
                    .fetch_all(&mut *conn)
                    .await?
            } else {
                vec![]
            };
            states.insert(
                e.slug.clone(),
                json!({
                    "enabled": s.get::<bool, _>("enabled"), "value": s.get::<Option<Value>, _>("value"),
                    "segment_overrides": sos.iter().map(|r| json!({ "segment": r.get::<String, _>("name"), "priority": r.get::<i32, _>("priority"), "enabled": r.get::<bool, _>("enabled"), "value": r.get::<Option<Value>, _>("value") })).collect::<Vec<_>>(),
                    "identity_overrides": ios.iter().map(|r| json!({ "identifier": r.get::<String, _>("identifier"), "enabled": r.get::<bool, _>("enabled"), "value": r.get::<Option<Value>, _>("value"), "comment": r.get::<String, _>("comment"), "expires_at": r.get::<Option<DateTime<Utc>>, _>("expires_at") })).collect::<Vec<_>>(),
                }),
            );
        }
        features.push(json!({
            "name": f.name, "description": f.description, "value_kind": f.value_kind, "value_schema": f.value_schema,
            "archived": f.archived_at.is_some(), "owners": owners, "states": states,
        }));
    }
    Ok(json!({
        "format": FORMAT, "exported_at": Utc::now(),
        "source": { "vexil_version": env!("CARGO_PKG_VERSION"), "instance": null },
        "project": { "slug": p.slug, "name": p.name, "description": p.description },
        "environments": env_json, "segments": segments, "features": features,
    }))
}

pub async fn export(
    State(state): State<AppState>,
    auth: Auth,
    Path(project): Path<String>,
    Query(q): Query<ExportQuery>,
) -> ApiResult<Json<Value>> {
    let mut tx = state.pool.begin().await?;
    let p = model::project(&mut tx, &auth, &project).await?;
    auth.authz.require_project("export.read", p.id, &p.slug)?;
    let include_keys = q.include_keys.unwrap_or(false);
    if include_keys {
        for e in model::envs(&mut tx, &auth, &p).await? {
            auth.authz.require_env(
                "key.read_client",
                p.id,
                e.id,
                &format!("{}/{}", p.slug, e.slug),
            )?;
        }
    }
    let with_ids = q
        .include
        .as_deref()
        .is_none_or(|i| i.contains("identity_overrides"));
    let envs = model::envs(&mut tx, &auth, &p).await?;
    let doc = export_doc(&mut tx, &p, &envs, include_keys, with_ids).await?;
    let obj = Obj {
        kind: "project",
        id: Some(p.id),
        project: Some(p.slug.clone()),
        project_id: Some(p.id),
        ..Default::default()
    };
    audit::record(
        &mut tx,
        &auth.actor(),
        "project.export",
        &obj,
        None,
        Some(json!({ "include_keys": include_keys })),
        &Extra::default(),
    )
    .await?;
    tx.commit().await?;
    Ok(Json(doc))
}

#[derive(Default, Debug)]
struct Report {
    created: BTreeMap<&'static str, i64>,
    updated: BTreeMap<&'static str, i64>,
    deleted: BTreeMap<&'static str, i64>,
    warnings: Vec<String>,
}

impl Report {
    fn json(&self, dry_run: bool, group: Option<String>) -> Value {
        json!({ "dry_run": dry_run, "group_id": group, "created": self.created, "updated": self.updated, "deleted": self.deleted, "warnings": self.warnings, "errors": [] })
    }
}

fn arr<'a>(v: &'a Value, k: &str) -> &'a [Value] {
    v.get(k)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

fn str_of<'a>(v: &'a Value, k: &str) -> ApiResult<&'a str> {
    v.get(k)
        .and_then(Value::as_str)
        .ok_or_else(|| ApiError::validation_at(&format!("/{k}"), "required string"))
}

fn opt_value(v: &Value, k: &str) -> Option<Value> {
    v.get(k).cloned().filter(|x| !x.is_null())
}

/// Applies a document to an existing project (all-or-nothing: the caller owns the transaction).
async fn apply_doc(
    conn: &mut PgConnection,
    (uid, tid): (Option<i64>, Option<i64>),
    p: &ProjectRow,
    doc: &Value,
    replace: bool,
    allow_keys: bool,
) -> ApiResult<Report> {
    let mut rep = Report::default();
    // Environments
    let mut env_ids: BTreeMap<String, i64> = BTreeMap::new();
    for e in arr(doc, "environments") {
        let slug = str_of(e, "slug")?;
        validate::slug(slug, "environment slug")?;
        let existing: Option<i64> =
            sqlx::query_scalar("SELECT id FROM environment WHERE project_id = $1 AND slug = $2")
                .bind(p.id)
                .bind(slug)
                .fetch_optional(&mut *conn)
                .await?;
        let protected = e.get("protected").and_then(Value::as_bool).unwrap_or(false);
        let approval = protected
            && e.get("approval_required")
                .and_then(Value::as_bool)
                .unwrap_or(false);
        let allow: Option<Vec<String>> = e
            .get("trait_allowlist")
            .and_then(|v| serde_json::from_value(v.clone()).ok());
        let id = match existing {
            Some(id) => {
                sqlx::query("UPDATE environment SET name = $2, protected = $3, approval_required = $4, trait_allowlist = $5, version = version + 1, updated_at = now() WHERE id = $1")
                    .bind(id)
                    .bind(e.get("name").and_then(Value::as_str).unwrap_or(slug))
                    .bind(protected)
                    .bind(approval)
                    .bind(&allow)
                    .execute(&mut *conn)
                    .await?;
                *rep.updated.entry("environments").or_default() += 1;
                id
            }
            None => {
                let key = match e.get("client_key").and_then(Value::as_str) {
                    Some(k) if allow_keys => k.to_owned(),
                    Some(_) => {
                        rep.warnings.push(format!(
                            "environment {slug}: client_key ignored (needs project.create)"
                        ));
                        crypto::new_client_key()
                    }
                    None => crypto::new_client_key(),
                };
                let id: i64 = sqlx::query_scalar(
                    "INSERT INTO environment (project_id, slug, name, protected, approval_required, trait_allowlist, client_key, created_by)
                     VALUES ($1, $2, $3, $4, $5, $6, $7, $8) RETURNING id",
                )
                .bind(p.id)
                .bind(slug)
                .bind(e.get("name").and_then(Value::as_str).unwrap_or(slug))
                .bind(protected)
                .bind(approval)
                .bind(&allow)
                .bind(&key)
                .bind(uid)
                .fetch_one(&mut *conn)
                .await?;
                sqlx::query("INSERT INTO feature_state (project_id, feature_id, environment_id, updated_by_user, updated_by_token) SELECT $1, id, $2, $3, $4 FROM feature WHERE project_id = $1")
                    .bind(p.id)
                    .bind(id)
                    .bind(uid)
                    .bind(tid)
                    .execute(&mut *conn)
                    .await?;
                *rep.created.entry("environments").or_default() += 1;
                id
            }
        };
        env_ids.insert(slug.to_owned(), id);
    }
    for (slug, id) in sqlx::query("SELECT slug, id FROM environment WHERE project_id = $1")
        .bind(p.id)
        .fetch_all(&mut *conn)
        .await?
        .iter()
        .map(|r| (r.get::<String, _>(0), r.get::<i64, _>(1)))
    {
        env_ids.entry(slug).or_insert(id);
    }
    // Segments
    let mut seg_names = BTreeSet::new();
    for s in arr(doc, "segments") {
        let name = str_of(s, "name")?;
        validate::segment_name(name)?;
        let rules =
            validate::rules_to_storage(s.get("rules").unwrap_or(&json!({ "type": "ALL" })))?;
        let n = sqlx::query("UPDATE segment SET description = $3, rules = $4, version = version + 1, updated_at = now() WHERE project_id = $1 AND name = $2 AND (rules <> $4 OR description <> $3)")
            .bind(p.id)
            .bind(name)
            .bind(s.get("description").and_then(Value::as_str).unwrap_or(""))
            .bind(&rules)
            .execute(&mut *conn)
            .await?;
        if n.rows_affected() > 0 {
            *rep.updated.entry("segments").or_default() += 1;
        } else {
            let ins = sqlx::query("INSERT INTO segment (project_id, name, description, rules, created_by) VALUES ($1, $2, $3, $4, $5) ON CONFLICT (project_id, name) DO NOTHING")
                .bind(p.id)
                .bind(name)
                .bind(s.get("description").and_then(Value::as_str).unwrap_or(""))
                .bind(&rules)
                .bind(uid)
                .execute(&mut *conn)
                .await?;
            if ins.rows_affected() > 0 {
                *rep.created.entry("segments").or_default() += 1;
            }
        }
        seg_names.insert(name.to_owned());
    }
    // Features, states, overrides
    let mut feat_names = BTreeSet::new();
    for f in arr(doc, "features") {
        let name = str_of(f, "name")?;
        let kind = validate::value_kind(str_of(f, "value_kind")?)?;
        let schema = opt_value(f, "value_schema");
        validate::value_schema(kind, &schema)?;
        let archived = f.get("archived").and_then(Value::as_bool).unwrap_or(false);
        let existing: Option<i64> =
            sqlx::query_scalar("SELECT id FROM feature WHERE project_id = $1 AND name = $2")
                .bind(p.id)
                .bind(name)
                .fetch_optional(&mut *conn)
                .await?;
        let fid = match existing {
            Some(id) => {
                sqlx::query("UPDATE feature SET description = $2, value_kind = $3, value_schema = $4,
                                    archived_at = CASE WHEN $5 THEN coalesce(archived_at, now()) END, version = version + 1, updated_at = now() WHERE id = $1")
                    .bind(id)
                    .bind(f.get("description").and_then(Value::as_str).unwrap_or(""))
                    .bind(kind.as_str())
                    .bind(&schema)
                    .bind(archived)
                    .execute(&mut *conn)
                    .await?;
                *rep.updated.entry("features").or_default() += 1;
                id
            }
            None => {
                validate::feature_name(name)?;
                let id: i64 = sqlx::query_scalar(
                    "INSERT INTO feature (project_id, name, description, value_kind, value_schema, archived_at, created_by)
                     VALUES ($1, $2, $3, $4, $5, CASE WHEN $6 THEN now() END, $7) RETURNING id",
                )
                .bind(p.id)
                .bind(name)
                .bind(f.get("description").and_then(Value::as_str).unwrap_or(""))
                .bind(kind.as_str())
                .bind(&schema)
                .bind(archived)
                .bind(uid)
                .fetch_one(&mut *conn)
                .await?;
                sqlx::query("INSERT INTO feature_state (project_id, feature_id, environment_id, updated_by_user, updated_by_token) SELECT $1, $2, id, $3, $4 FROM environment WHERE project_id = $1")
                    .bind(p.id)
                    .bind(id)
                    .bind(uid)
                    .bind(tid)
                    .execute(&mut *conn)
                    .await?;
                *rep.created.entry("features").or_default() += 1;
                id
            }
        };
        feat_names.insert(name.to_owned());
        let emails: Vec<String> = arr(f, "owners")
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_lowercase)
            .collect();
        if !emails.is_empty() {
            let ids: Vec<i64> = sqlx::query_scalar("SELECT id FROM app_user WHERE email = ANY($1)")
                .bind(&emails)
                .fetch_all(&mut *conn)
                .await?;
            if ids.len() < emails.len() {
                rep.warnings.push(format!(
                    "feature {name}: {} owner e-mail(s) unknown, dropped",
                    emails.len() - ids.len()
                ));
            }
            crate::ops::set_owners(conn, fid, &ids).await?;
        }
        let Some(states) = f.get("states").and_then(Value::as_object) else {
            continue;
        };
        for (env_slug, st) in states {
            let Some(&eid) = env_ids.get(env_slug) else {
                rep.warnings.push(format!(
                    "feature {name}: unknown environment {env_slug}, skipped"
                ));
                continue;
            };
            let value = opt_value(st, "value");
            validate::value(kind, schema.as_ref(), &value)
                .map_err(|e| ApiError::value_invalid(format!("{name}/{env_slug}: {}", e.detail)))?;
            sqlx::query("UPDATE feature_state SET enabled = $3, value = $4, version = version + 1, updated_at = now(), updated_by_user = $5, updated_by_token = $6
                          WHERE feature_id = $1 AND environment_id = $2 AND (enabled IS DISTINCT FROM $3 OR value IS DISTINCT FROM $4)")
                .bind(fid)
                .bind(eid)
                .bind(st.get("enabled").and_then(Value::as_bool).unwrap_or(false))
                .bind(&value)
                .bind(uid)
                .bind(tid)
                .execute(&mut *conn)
                .await?;
            if st.get("segment_overrides").is_some() || replace {
                sqlx::query(
                    "DELETE FROM segment_override WHERE feature_id = $1 AND environment_id = $2",
                )
                .bind(fid)
                .bind(eid)
                .execute(&mut *conn)
                .await?;
                for (i, so) in arr(st, "segment_overrides").iter().enumerate() {
                    let seg = str_of(so, "segment")?;
                    let v = opt_value(so, "value");
                    validate::value(kind, schema.as_ref(), &v)?;
                    let sid: i64 = sqlx::query_scalar(
                        "SELECT id FROM segment WHERE project_id = $1 AND name = $2",
                    )
                    .bind(p.id)
                    .bind(seg)
                    .fetch_optional(&mut *conn)
                    .await?
                    .ok_or_else(|| {
                        ApiError::validation(format!(
                            "feature {name}/{env_slug}: unknown segment {seg}"
                        ))
                    })?;
                    sqlx::query("INSERT INTO segment_override (project_id, feature_id, environment_id, segment_id, enabled, value, priority, created_by_user, created_by_token)
                                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)")
                        .bind(p.id)
                        .bind(fid)
                        .bind(eid)
                        .bind(sid)
                        .bind(so.get("enabled").and_then(Value::as_bool).unwrap_or(false))
                        .bind(&v)
                        .bind(so.get("priority").and_then(Value::as_i64).map(|x| x as i32).unwrap_or(i as i32 + 1))
                        .bind(uid)
                        .bind(tid)
                        .execute(&mut *conn)
                        .await?;
                    *rep.created.entry("segment_overrides").or_default() += 1;
                }
            }
            if replace {
                sqlx::query(
                    "DELETE FROM identity_override WHERE feature_id = $1 AND environment_id = $2",
                )
                .bind(fid)
                .bind(eid)
                .execute(&mut *conn)
                .await?;
            }
            for io in arr(st, "identity_overrides") {
                let ident = str_of(io, "identifier")?;
                validate::identifier(ident)?;
                let v = opt_value(io, "value");
                validate::value(kind, schema.as_ref(), &v)?;
                let expires: Option<DateTime<Utc>> = io
                    .get("expires_at")
                    .and_then(|x| serde_json::from_value(x.clone()).ok());
                if expires.is_some_and(|t| t <= Utc::now()) {
                    continue;
                }
                sqlx::query("INSERT INTO identity_override (project_id, feature_id, environment_id, identifier, enabled, value, comment, expires_at, created_by_user, created_by_token)
                             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)
                             ON CONFLICT (feature_id, environment_id, identifier) DO UPDATE SET enabled = EXCLUDED.enabled, value = EXCLUDED.value,
                                comment = EXCLUDED.comment, expires_at = EXCLUDED.expires_at, version = identity_override.version + 1, updated_at = now()")
                    .bind(p.id)
                    .bind(fid)
                    .bind(eid)
                    .bind(ident)
                    .bind(io.get("enabled").and_then(Value::as_bool).unwrap_or(false))
                    .bind(&v)
                    .bind(io.get("comment").and_then(Value::as_str).unwrap_or(""))
                    .bind(expires)
                    .bind(uid)
                    .bind(tid)
                    .execute(&mut *conn)
                    .await?;
                *rep.created.entry("identity_overrides").or_default() += 1;
            }
        }
    }
    if replace {
        let names: Vec<String> = feat_names.into_iter().collect();
        let n = sqlx::query("DELETE FROM feature WHERE project_id = $1 AND NOT (name = ANY($2))")
            .bind(p.id)
            .bind(&names)
            .execute(&mut *conn)
            .await?;
        rep.deleted.insert("features", n.rows_affected() as i64);
        let segs: Vec<String> = seg_names.into_iter().collect();
        sqlx::query("DELETE FROM segment_override so USING segment s WHERE s.id = so.segment_id AND s.project_id = $1 AND NOT (s.name = ANY($2))").bind(p.id).bind(&segs).execute(&mut *conn).await?;
        let n = sqlx::query("DELETE FROM segment WHERE project_id = $1 AND NOT (name = ANY($2))")
            .bind(p.id)
            .bind(&segs)
            .execute(&mut *conn)
            .await?;
        rep.deleted.insert("segments", n.rows_affected() as i64);
    }
    Ok(rep)
}

fn check_format(doc: &Value) -> ApiResult<()> {
    match doc.get("format").and_then(Value::as_str) {
        Some(f) if f.starts_with("vexil.project/v1") => Ok(()),
        Some(f) => Err(ApiError::validation_at(
            "/format",
            format!("unsupported format {f}"),
        )),
        None => Err(ApiError::validation_at(
            "/format",
            "missing; expected vexil.project/v1",
        )),
    }
}

#[derive(Deserialize)]
pub struct ImportBody {
    #[serde(default)]
    mode: Option<String>,
    document: Value,
    #[serde(default)]
    dry_run: bool,
    #[serde(default)]
    comment: Option<String>,
}

pub async fn import_into(
    State(state): State<AppState>,
    auth: Auth,
    Path(project): Path<String>,
    Body(b): Body<ImportBody>,
) -> ApiResult<Response> {
    check_format(&b.document)?;
    let replace = match b.mode.as_deref().unwrap_or("merge") {
        "merge" => false,
        "replace" => true,
        _ => return Err(ApiError::validation_at("/mode", "merge or replace")),
    };
    let mut tx = state.pool.begin().await?;
    let p = model::project(&mut tx, &auth, &project).await?;
    auth.authz
        .require_project("project.manage", p.id, &p.slug)?;
    let rep = apply_doc(
        &mut tx,
        (Some(auth.user.id), auth.token_id()),
        &p,
        &b.document,
        replace,
        auth.authz.org_has("project.create"),
    )
    .await?;
    if b.dry_run {
        tx.rollback().await?;
        return Ok(Json(rep.json(true, None)).into_response());
    }
    let obj = Obj {
        kind: "project",
        id: Some(p.id),
        project: Some(p.slug.clone()),
        project_id: Some(p.id),
        ..Default::default()
    };
    let summary = rep.json(false, None);
    audit::record(
        &mut tx,
        &auth.actor(),
        "project.import",
        &obj,
        None,
        Some(json!({ "mode": if replace { "replace" } else { "merge" }, "report": summary })),
        &Extra {
            comment: b.comment,
            ..Default::default()
        },
    )
    .await?;
    let group = audit::group_id(&mut tx).await?;
    tx.commit().await?;
    Ok(Json(rep.json(false, Some(group))).into_response())
}

#[derive(Deserialize)]
pub struct NewQuery {
    dry_run: Option<bool>,
}

pub async fn import_new(
    State(state): State<AppState>,
    auth: Auth,
    Query(q): Query<NewQuery>,
    Body(doc): Body<Value>,
) -> ApiResult<Response> {
    auth.authz.require_org("project.create")?;
    let doc = doc.get("document").cloned().unwrap_or(doc);
    check_format(&doc)?;
    let slug = doc
        .pointer("/project/slug")
        .and_then(Value::as_str)
        .ok_or_else(|| ApiError::validation_at("/project/slug", "required"))?;
    validate::slug(slug, "project slug")?;
    let name = doc
        .pointer("/project/name")
        .and_then(Value::as_str)
        .unwrap_or(slug);
    let mut tx = state.pool.begin().await?;
    let row = sqlx::query(sql!("INSERT INTO project (slug, name, description, created_by) VALUES ($1, $2, $3, $4) RETURNING {}", model::PROJECT_COLS))
        .bind(slug)
        .bind(name)
        .bind(doc.pointer("/project/description").and_then(Value::as_str).unwrap_or(""))
        .bind(auth.user.id)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| match ApiError::from(e) {
            err if err.kind == "already-exists" => ApiError::already_exists(format!("project {slug} already exists; import into it instead")),
            err => err,
        })?;
    let p = model::project_from(&row);
    let rep = apply_doc(
        &mut tx,
        (Some(auth.user.id), auth.token_id()),
        &p,
        &doc,
        false,
        true,
    )
    .await?;
    if q.dry_run == Some(true) {
        tx.rollback().await?;
        return Ok(Json(rep.json(true, None)).into_response());
    }
    let obj = Obj {
        kind: "project",
        id: Some(p.id),
        project: Some(p.slug.clone()),
        project_id: Some(p.id),
        ..Default::default()
    };
    audit::record(
        &mut tx,
        &auth.actor(),
        "project.import",
        &obj,
        None,
        Some(json!({ "mode": "new", "report": rep.json(false, None) })),
        &Extra::default(),
    )
    .await?;
    let group = audit::group_id(&mut tx).await?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(rep.json(false, Some(group)))).into_response())
}

/// The Flagsmith importer runs from the CLI (`vexil import flagsmith`, 08-migration.md).
pub async fn flagsmith_not_here(auth: Auth) -> ApiResult<Response> {
    auth.authz.require_org("project.create")?;
    Err(ApiError::new(
        StatusCode::NOT_IMPLEMENTED,
        "not-implemented",
        "Not implemented",
        "run the Flagsmith importer with the CLI: vexil import flagsmith --source <postgres-url> (see docs/design/08-migration.md)",
    ))
}

fn cli_actor() -> crate::audit::Actor {
    crate::audit::Actor {
        kind: "system",
        user_id: None,
        token_id: None,
        label: "vexil cli".into(),
        meta: Default::default(),
    }
}

/// `vexil export`: the project as a `vexil.project/v1` document, client keys included.
pub async fn export_project(pool: &sqlx::PgPool, project_slug: &str) -> anyhow::Result<Value> {
    let mut conn = pool.acquire().await?;
    let row = sqlx::query(sql!(
        "SELECT {} FROM project WHERE slug = $1",
        model::PROJECT_COLS
    ))
    .bind(project_slug)
    .fetch_optional(&mut *conn)
    .await?
    .ok_or_else(|| anyhow::anyhow!("project {project_slug} not found"))?;
    let p = model::project_from(&row);
    let envs: Vec<model::EnvRow> = sqlx::query(sql!(
        "SELECT {} FROM environment WHERE project_id = $1 ORDER BY sort_order, id",
        model::ENV_COLS
    ))
    .bind(p.id)
    .fetch_all(&mut *conn)
    .await?
    .iter()
    .map(model::env_from)
    .collect();
    Ok(export_doc(&mut conn, &p, &envs, true, true).await?)
}

/// `vexil import-json`: applies a `vexil.project/v1` document. `mode` is `merge` or `replace`;
/// the project is created when it does not exist. Returns the import report. One audit event
/// (`project.import`, actor `system`) in the same transaction.
pub async fn import_project(pool: &sqlx::PgPool, doc: &Value, mode: &str) -> anyhow::Result<Value> {
    check_format(doc)?;
    let replace = match mode {
        "merge" => false,
        "replace" => true,
        other => anyhow::bail!("mode must be merge or replace, got {other}"),
    };
    let slug = doc
        .pointer("/project/slug")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow::anyhow!("/project/slug is required"))?;
    validate::slug(slug, "project slug")?;
    let mut tx = pool.begin().await?;
    let existing = sqlx::query(sql!(
        "SELECT {} FROM project WHERE slug = $1",
        model::PROJECT_COLS
    ))
    .bind(slug)
    .fetch_optional(&mut *tx)
    .await?;
    let (p, created) = match existing {
        Some(r) => (model::project_from(&r), false),
        None => {
            let r = sqlx::query(sql!(
                "INSERT INTO project (slug, name, description) VALUES ($1, $2, $3) RETURNING {}",
                model::PROJECT_COLS
            ))
            .bind(slug)
            .bind(
                doc.pointer("/project/name")
                    .and_then(Value::as_str)
                    .unwrap_or(slug),
            )
            .bind(
                doc.pointer("/project/description")
                    .and_then(Value::as_str)
                    .unwrap_or(""),
            )
            .fetch_one(&mut *tx)
            .await?;
            (model::project_from(&r), true)
        }
    };
    let rep = apply_doc(&mut tx, (None, None), &p, doc, replace && !created, true).await?;
    let obj = Obj {
        kind: "project",
        id: Some(p.id),
        project: Some(p.slug.clone()),
        project_id: Some(p.id),
        ..Default::default()
    };
    let mode = if created { "new" } else { mode };
    audit::record(
        &mut tx,
        &cli_actor(),
        "project.import",
        &obj,
        None,
        Some(json!({ "mode": mode, "report": rep.json(false, None) })),
        &Extra::default(),
    )
    .await?;
    let group = audit::group_id(&mut tx).await?;
    tx.commit().await?;
    Ok(rep.json(false, Some(group)))
}
