//! Write operations shared by the single-object endpoints, `POST /changes`, change requests and
//! audit reverts. Each op checks permissions, protection, versions and values, writes, and
//! appends its audit event — all inside the caller's transaction.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Deserializer};
use serde_json::{Value, json};
use sqlx::{PgConnection, Row};

use crate::audit::{self, Actor, Extra, Obj};
use crate::auth::Auth;
use crate::error::{ApiError, ApiResult};
use crate::http::check_version;
use crate::model::{self, EnvRow, FeatureRow, ProjectRow};
use crate::state::AdminConfig;
use crate::validate;

/// Deserialises a field that may be absent (`None`), `null` (`Some(None)`) or a value.
pub fn double_option<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Option<Value>>, D::Error> {
    Ok(Some(match Value::deserialize(d)? {
        Value::Null => None,
        v => Some(v),
    }))
}

/// Everything a write needs to know about who writes and why.
pub struct WriteCtx<'a> {
    pub auth: &'a Auth,
    pub cfg: &'a AdminConfig,
    pub actor: Actor,
    pub comment: Option<String>,
    pub change_request_id: Option<i64>,
    pub revert_of: Option<i64>,
}

impl<'a> WriteCtx<'a> {
    pub fn new(auth: &'a Auth, cfg: &'a AdminConfig, comment: Option<String>) -> Self {
        Self {
            auth,
            cfg,
            actor: auth.actor(),
            comment,
            change_request_id: None,
            revert_of: None,
        }
    }

    pub fn extra(&self) -> Extra {
        Extra {
            comment: self.comment.clone(),
            change_request_id: self.change_request_id,
            revert_of: self.revert_of,
        }
    }

    fn user_id(&self) -> Option<i64> {
        self.actor.user_id
    }

    fn token_id(&self) -> Option<i64> {
        self.actor.token_id
    }

    /// Protected → comment; approval_required → 409 unless applying a change request.
    pub fn guard_env(&self, p: &ProjectRow, e: &EnvRow) -> ApiResult<()> {
        model::require_no_approval(e, &p.slug, self.change_request_id.is_some())?;
        model::require_comment(e, &p.slug, &self.comment)
    }
}

/// Result of one op (05 §10 `results[]`).
#[derive(Debug, Clone, Default)]
pub struct OpOutcome {
    pub version: Option<i64>,
    pub before: Option<Value>,
    pub after: Option<Value>,
    pub env_ids: Vec<i64>,
    /// The resulting object in its API shape (for single-object endpoints).
    pub object: Value,
    pub created: bool,
}

impl OpOutcome {
    pub fn result_json(&self, index: usize) -> Value {
        json!({ "op_index": index, "version": self.version, "before": self.before, "after": self.after })
    }
}

// ---------------------------------------------------------------------------------------------
// Feature states
// ---------------------------------------------------------------------------------------------

pub const STATE_SELECT: &str = "SELECT fs.id, fs.environment_id, fs.enabled, fs.value, fs.updated_at, fs.version,
        fs.updated_by_user, u.name AS user_name, fs.updated_by_token, t.name AS token_name,
        (SELECT count(*) FROM segment_override so WHERE so.feature_id = fs.feature_id AND so.environment_id = fs.environment_id) AS so_count,
        (SELECT count(*) FROM identity_override io WHERE io.feature_id = fs.feature_id AND io.environment_id = fs.environment_id
            AND (io.expires_at IS NULL OR io.expires_at > now())) AS io_count
   FROM feature_state fs
   LEFT JOIN app_user u ON u.id = fs.updated_by_user
   LEFT JOIN api_token t ON t.id = fs.updated_by_token";

pub fn state_json(p: &str, f: &str, e: &str, r: &sqlx::postgres::PgRow) -> Value {
    json!({
        "project": p, "feature": f, "environment": e,
        "enabled": r.get::<bool, _>("enabled"), "value": r.get::<Option<Value>, _>("value"),
        "segment_overrides_count": r.get::<i64, _>("so_count"),
        "identity_overrides_count": r.get::<i64, _>("io_count"),
        "updated_at": r.get::<DateTime<Utc>, _>("updated_at"),
        "updated_by": model::actor_json(r.get("updated_by_user"), r.get("user_name"), r.get("updated_by_token"), r.get("token_name")),
        "version": r.get::<i64, _>("version"),
    })
}

pub async fn load_state(
    conn: &mut PgConnection,
    p: &ProjectRow,
    f: &FeatureRow,
    e: &EnvRow,
    lock: bool,
) -> ApiResult<sqlx::postgres::PgRow> {
    if lock {
        sqlx::query(
            "SELECT 1 FROM feature_state WHERE feature_id = $1 AND environment_id = $2 FOR UPDATE",
        )
        .bind(f.id)
        .bind(e.id)
        .fetch_optional(&mut *conn)
        .await?;
    }
    sqlx::query(sql!(
        "{STATE_SELECT} WHERE fs.feature_id = $1 AND fs.environment_id = $2"
    ))
    .bind(f.id)
    .bind(e.id)
    .fetch_optional(&mut *conn)
    .await?
    .ok_or_else(|| ApiError::not_found(format!("feature state {}/{}/{}", p.slug, f.name, e.slug)))
}

fn state_snapshot(enabled: bool, value: &Option<Value>, version: i64) -> Value {
    json!({ "enabled": enabled, "value": value, "version": version })
}

#[allow(clippy::too_many_arguments)]
pub async fn set_state(
    conn: &mut PgConnection,
    ctx: &WriteCtx<'_>,
    p: &ProjectRow,
    f: &FeatureRow,
    e: &EnvRow,
    enabled: Option<bool>,
    value: Option<Option<Value>>,
    expected: i64,
) -> ApiResult<OpOutcome> {
    let label = format!("{}/{}", p.slug, e.slug);
    if enabled.is_none() && value.is_none() {
        return Err(ApiError::validation("send enabled and/or value"));
    }
    if enabled.is_some() {
        ctx.auth
            .authz
            .require_env("state.toggle", p.id, e.id, &label)?;
    }
    if value.is_some() {
        ctx.auth
            .authz
            .require_env("state.edit_value", p.id, e.id, &label)?;
    }
    if f.archived_at.is_some() {
        return Err(ApiError::invalid_state(format!(
            "feature {} is archived (read-only until unarchived)",
            f.name
        )));
    }
    let row = load_state(conn, p, f, e, true).await?;
    let cur_enabled: bool = row.get("enabled");
    let cur_value: Option<Value> = row.get("value");
    let cur_version: i64 = row.get("version");
    check_version(
        expected,
        cur_version,
        &format!("feature state {}/{}/{}", p.slug, f.name, e.slug),
        || state_json(&p.slug, &f.name, &e.slug, &row),
    )?;
    let new_enabled = enabled.unwrap_or(cur_enabled);
    let new_value = match &value {
        Some(v) => v.clone(),
        None => cur_value.clone(),
    };
    if new_enabled == cur_enabled && new_value == cur_value {
        return Ok(OpOutcome {
            version: Some(cur_version),
            before: Some(state_snapshot(cur_enabled, &cur_value, cur_version)),
            after: Some(state_snapshot(cur_enabled, &cur_value, cur_version)),
            env_ids: vec![],
            object: state_json(&p.slug, &f.name, &e.slug, &row),
            created: false,
        });
    }
    ctx.guard_env(p, e)?;
    if value.is_some() {
        validate::value(f.value_kind, f.value_schema.as_ref(), &new_value)?;
    }
    let version: i64 = sqlx::query_scalar(
        "UPDATE feature_state SET enabled = $3, value = $4, version = version + 1, updated_at = now(),
                updated_by_user = $5, updated_by_token = $6
          WHERE feature_id = $1 AND environment_id = $2 RETURNING version",
    )
    .bind(f.id)
    .bind(e.id)
    .bind(new_enabled)
    .bind(&new_value)
    .bind(ctx.user_id())
    .bind(ctx.token_id())
    .fetch_one(&mut *conn)
    .await?;
    let before = state_snapshot(cur_enabled, &cur_value, cur_version);
    let after = state_snapshot(new_enabled, &new_value, version);
    let obj = Obj {
        kind: "feature_state",
        id: Some(row.get("id")),
        project: Some(p.slug.clone()),
        environment: Some(e.slug.clone()),
        feature: Some(f.name.clone()),
        project_id: Some(p.id),
        environment_id: Some(e.id),
        feature_id: Some(f.id),
        ..Default::default()
    };
    audit::record(
        conn,
        &ctx.actor,
        "feature_state.update",
        &obj,
        Some(before.clone()),
        Some(after.clone()),
        &ctx.extra(),
    )
    .await?;
    let row = load_state(conn, p, f, e, false).await?;
    Ok(OpOutcome {
        version: Some(version),
        before: Some(before),
        after: Some(after),
        env_ids: vec![e.id],
        object: state_json(&p.slug, &f.name, &e.slug, &row),
        created: false,
    })
}

// ---------------------------------------------------------------------------------------------
// Features
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize)]
pub struct InitialState {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default, deserialize_with = "double_option")]
    pub value: Option<Option<Value>>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct FeatureCreate {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub owners: Vec<i64>,
    pub value_kind: String,
    #[serde(default)]
    pub value_schema: Option<Value>,
    #[serde(default)]
    pub initial_states: std::collections::BTreeMap<String, InitialState>,
}

pub async fn check_owners(conn: &mut PgConnection, owners: &[i64]) -> ApiResult<()> {
    if owners.is_empty() {
        return Ok(());
    }
    let found: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM app_user WHERE id = ANY($1) AND disabled_at IS NULL",
    )
    .bind(owners)
    .fetch_one(&mut *conn)
    .await?;
    let mut uniq = owners.to_vec();
    uniq.sort_unstable();
    uniq.dedup();
    if found != uniq.len() as i64 {
        return Err(ApiError::validation_at(
            "/owners",
            "unknown or disabled user id",
        ));
    }
    Ok(())
}

pub async fn set_owners(conn: &mut PgConnection, feature_id: i64, owners: &[i64]) -> ApiResult<()> {
    sqlx::query("DELETE FROM feature_owner WHERE feature_id = $1")
        .bind(feature_id)
        .execute(&mut *conn)
        .await?;
    sqlx::query("INSERT INTO feature_owner (feature_id, user_id) SELECT $1, u FROM unnest($2::bigint[]) u ON CONFLICT DO NOTHING")
        .bind(feature_id)
        .bind(owners)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

pub async fn create_feature(
    conn: &mut PgConnection,
    ctx: &WriteCtx<'_>,
    p: &ProjectRow,
    body: &FeatureCreate,
) -> ApiResult<(FeatureRow, OpOutcome)> {
    ctx.auth
        .authz
        .require_project("feature.create", p.id, &p.slug)?;
    validate::feature_name(&body.name)?;
    let kind = validate::value_kind(&body.value_kind)?;
    validate::value_schema(kind, &body.value_schema)?;
    let description = body.description.clone().unwrap_or_default();
    if description.chars().count() > 2000 {
        return Err(ApiError::validation_at(
            "/description",
            "at most 2000 characters",
        ));
    }
    check_owners(conn, &body.owners).await?;
    let all_envs = sqlx::query(sql!(
        "SELECT {} FROM environment WHERE project_id = $1 ORDER BY id",
        model::ENV_COLS
    ))
    .bind(p.id)
    .fetch_all(&mut *conn)
    .await?
    .iter()
    .map(model::env_from)
    .collect::<Vec<_>>();
    for (slug, st) in &body.initial_states {
        let e = all_envs
            .iter()
            .find(|e| &e.slug == slug && ctx.auth.authz.env_role(p.id, e.id).is_some())
            .ok_or_else(|| {
                ApiError::validation_at(&format!("/initial_states/{slug}"), "unknown environment")
            })?;
        let label = format!("{}/{}", p.slug, e.slug);
        if st.enabled == Some(true) {
            ctx.auth
                .authz
                .require_env("state.toggle", p.id, e.id, &label)?;
        }
        if let Some(v) = &st.value {
            if v.is_some() {
                ctx.auth
                    .authz
                    .require_env("state.edit_value", p.id, e.id, &label)?;
            }
            validate::value(kind, body.value_schema.as_ref(), v)?;
        }
        if st.enabled == Some(true) || st.value.as_ref().is_some_and(Option::is_some) {
            ctx.guard_env(p, e)?;
        }
    }
    let row = sqlx::query(sql!(
        "INSERT INTO feature (project_id, name, description, value_kind, value_schema, created_by)
         VALUES ($1, $2, $3, $4, $5, $6) RETURNING {}",
        model::FEATURE_COLS
    ))
    .bind(p.id)
    .bind(&body.name)
    .bind(&description)
    .bind(kind.as_str())
    .bind(&body.value_schema)
    .bind(ctx.user_id())
    .fetch_optional(&mut *conn)
    .await
    .map_err(|e| match ApiError::from(e) {
        err if err.kind == "already-exists" => {
            ApiError::already_exists(format!("feature {}/{} already exists", p.slug, body.name))
        }
        err => err,
    })?
    .ok_or_else(|| ApiError::internal("insert returned nothing"))?;
    let f = model::feature_from(&row);
    set_owners(conn, f.id, &body.owners).await?;
    let mut env_ids = Vec::new();
    for e in &all_envs {
        let st = body.initial_states.get(&e.slug);
        let enabled = st.and_then(|s| s.enabled).unwrap_or(false);
        let value = st.and_then(|s| s.value.clone()).flatten();
        sqlx::query(
            "INSERT INTO feature_state (project_id, feature_id, environment_id, enabled, value, updated_by_user, updated_by_token)
             VALUES ($1, $2, $3, $4, $5, $6, $7)",
        )
        .bind(p.id)
        .bind(f.id)
        .bind(e.id)
        .bind(enabled)
        .bind(&value)
        .bind(ctx.user_id())
        .bind(ctx.token_id())
        .execute(&mut *conn)
        .await?;
        env_ids.push(e.id);
    }
    let mut owners = body.owners.clone();
    owners.sort_unstable();
    owners.dedup();
    let after = {
        let mut a = f.audit_json(&owners);
        a["initial_states"] = serde_json::to_value(
            body.initial_states
                .iter()
                .map(|(k, v)| (k.clone(), json!({ "enabled": v.enabled.unwrap_or(false), "value": v.value.clone().flatten() })))
                .collect::<std::collections::BTreeMap<_, _>>(),
        )?;
        a
    };
    let obj = Obj {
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
        "feature.create",
        &obj,
        None,
        Some(after.clone()),
        &ctx.extra(),
    )
    .await?;
    let object = model::feature_json(conn, p, &f).await?;
    Ok((
        f.clone(),
        OpOutcome {
            version: Some(f.version),
            before: None,
            after: Some(after),
            env_ids,
            object,
            created: true,
        },
    ))
}

// ---------------------------------------------------------------------------------------------
// Segment overrides
// ---------------------------------------------------------------------------------------------

pub const SO_SELECT: &str =
    "SELECT so.id, s.name AS segment, so.enabled, so.value, so.priority, so.updated_at, so.version,
        so.created_by_user, u.name AS user_name, so.created_by_token, t.name AS token_name
   FROM segment_override so JOIN segment s ON s.id = so.segment_id
   LEFT JOIN app_user u ON u.id = so.created_by_user
   LEFT JOIN api_token t ON t.id = so.created_by_token";

pub fn so_json(r: &sqlx::postgres::PgRow) -> Value {
    json!({
        "segment": r.get::<String, _>("segment"), "enabled": r.get::<bool, _>("enabled"),
        "value": r.get::<Option<Value>, _>("value"), "priority": r.get::<i32, _>("priority"),
        "updated_at": r.get::<DateTime<Utc>, _>("updated_at"),
        "updated_by": model::actor_json(r.get("created_by_user"), r.get("user_name"), r.get("created_by_token"), r.get("token_name")),
        "version": r.get::<i64, _>("version"),
    })
}

fn so_snapshot(r: &sqlx::postgres::PgRow) -> Value {
    json!({ "enabled": r.get::<bool, _>("enabled"), "value": r.get::<Option<Value>, _>("value"),
            "priority": r.get::<i32, _>("priority"), "version": r.get::<i64, _>("version") })
}

async fn segment_id(conn: &mut PgConnection, p: &ProjectRow, name: &str) -> ApiResult<i64> {
    sqlx::query_scalar("SELECT id FROM segment WHERE project_id = $1 AND name = $2")
        .bind(p.id)
        .bind(name)
        .fetch_optional(&mut *conn)
        .await?
        .ok_or_else(|| ApiError::not_found(format!("segment {}/{name}", p.slug)))
}

fn so_obj(p: &ProjectRow, f: &FeatureRow, e: &EnvRow, segment: &str, id: i64) -> Obj {
    Obj {
        kind: "segment_override",
        id: Some(id),
        project: Some(p.slug.clone()),
        environment: Some(e.slug.clone()),
        feature: Some(f.name.clone()),
        segment: Some(segment.to_owned()),
        project_id: Some(p.id),
        environment_id: Some(e.id),
        feature_id: Some(f.id),
        ..Default::default()
    }
}

#[allow(clippy::too_many_arguments)]
pub async fn put_segment_override(
    conn: &mut PgConnection,
    ctx: &WriteCtx<'_>,
    p: &ProjectRow,
    f: &FeatureRow,
    e: &EnvRow,
    segment: &str,
    enabled: bool,
    value: Option<Value>,
    priority: Option<i32>,
    expected: Option<i64>,
) -> ApiResult<OpOutcome> {
    ctx.auth.authz.require_env(
        "segment_override.write",
        p.id,
        e.id,
        &format!("{}/{}", p.slug, e.slug),
    )?;
    if f.archived_at.is_some() {
        return Err(ApiError::invalid_state(format!(
            "feature {} is archived",
            f.name
        )));
    }
    if priority.is_some_and(|p| p < 0) {
        return Err(ApiError::validation_at("/priority", "must be >= 0"));
    }
    let sid = segment_id(conn, p, segment).await?;
    validate::value(f.value_kind, f.value_schema.as_ref(), &value)?;
    ctx.guard_env(p, e)?;
    let existing = sqlx::query(sql!(
        "{SO_SELECT} WHERE so.feature_id = $1 AND so.environment_id = $2 AND so.segment_id = $3 FOR UPDATE OF so"
    ))
    .bind(f.id)
    .bind(e.id)
    .bind(sid)
    .fetch_optional(&mut *conn)
    .await?;
    match existing {
        Some(row) => {
            let expected = expected.ok_or_else(ApiError::precondition_required)?;
            check_version(expected, row.get("version"), "segment override", || {
                so_json(&row)
            })?;
            let before = so_snapshot(&row);
            sqlx::query(
                "UPDATE segment_override SET enabled = $2, value = $3, priority = coalesce($4, priority),
                        version = version + 1, updated_at = now() WHERE id = $1",
            )
            .bind(row.get::<i64, _>("id"))
            .bind(enabled)
            .bind(&value)
            .bind(priority)
            .execute(&mut *conn)
            .await?;
            let new = sqlx::query(sql!("{SO_SELECT} WHERE so.id = $1"))
                .bind(row.get::<i64, _>("id"))
                .fetch_one(&mut *conn)
                .await?;
            let after = so_snapshot(&new);
            audit::record(
                conn,
                &ctx.actor,
                "segment_override.update",
                &so_obj(p, f, e, segment, new.get("id")),
                Some(before.clone()),
                Some(after.clone()),
                &ctx.extra(),
            )
            .await?;
            Ok(OpOutcome {
                version: Some(new.get("version")),
                before: Some(before),
                after: Some(after),
                env_ids: vec![e.id],
                object: so_json(&new),
                created: false,
            })
        }
        None => {
            if expected.is_some() {
                return Err(ApiError::not_found(format!(
                    "segment override {segment} on {}/{}/{}",
                    p.slug, f.name, e.slug
                )));
            }
            let priority = match priority {
                Some(p) => p,
                None => sqlx::query_scalar::<_, i32>(
                    "SELECT coalesce(max(priority) + 1, 1) FROM segment_override WHERE feature_id = $1 AND environment_id = $2",
                )
                .bind(f.id)
                .bind(e.id)
                .fetch_one(&mut *conn)
                .await?,
            };
            let id: i64 = sqlx::query_scalar(
                "INSERT INTO segment_override (project_id, feature_id, environment_id, segment_id, enabled, value, priority,
                                               created_by_user, created_by_token)
                 VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9) RETURNING id",
            )
            .bind(p.id)
            .bind(f.id)
            .bind(e.id)
            .bind(sid)
            .bind(enabled)
            .bind(&value)
            .bind(priority)
            .bind(ctx.user_id())
            .bind(ctx.token_id())
            .fetch_one(&mut *conn)
            .await?;
            // The priority uniqueness is deferred; check it now for a clean 409.
            let clash: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM segment_override WHERE feature_id = $1 AND environment_id = $2 AND priority = $3",
            )
            .bind(f.id)
            .bind(e.id)
            .bind(priority)
            .fetch_one(&mut *conn)
            .await?;
            if clash > 1 {
                return Err(ApiError::already_exists(format!(
                    "priority {priority} is already used; reorder first"
                )));
            }
            let new = sqlx::query(sql!("{SO_SELECT} WHERE so.id = $1"))
                .bind(id)
                .fetch_one(&mut *conn)
                .await?;
            let after = so_snapshot(&new);
            audit::record(
                conn,
                &ctx.actor,
                "segment_override.create",
                &so_obj(p, f, e, segment, id),
                None,
                Some(after.clone()),
                &ctx.extra(),
            )
            .await?;
            Ok(OpOutcome {
                version: Some(1),
                before: None,
                after: Some(after),
                env_ids: vec![e.id],
                object: so_json(&new),
                created: true,
            })
        }
    }
}

pub async fn delete_segment_override(
    conn: &mut PgConnection,
    ctx: &WriteCtx<'_>,
    p: &ProjectRow,
    f: &FeatureRow,
    e: &EnvRow,
    segment: &str,
    expected: i64,
) -> ApiResult<OpOutcome> {
    ctx.auth.authz.require_env(
        "segment_override.write",
        p.id,
        e.id,
        &format!("{}/{}", p.slug, e.slug),
    )?;
    let sid = segment_id(conn, p, segment).await?;
    let row = sqlx::query(sql!(
        "{SO_SELECT} WHERE so.feature_id = $1 AND so.environment_id = $2 AND so.segment_id = $3 FOR UPDATE OF so"
    ))
    .bind(f.id)
    .bind(e.id)
    .bind(sid)
    .fetch_optional(&mut *conn)
    .await?
    .ok_or_else(|| ApiError::not_found(format!("segment override {segment}")))?;
    check_version(expected, row.get("version"), "segment override", || {
        so_json(&row)
    })?;
    ctx.guard_env(p, e)?;
    sqlx::query("DELETE FROM segment_override WHERE id = $1")
        .bind(row.get::<i64, _>("id"))
        .execute(&mut *conn)
        .await?;
    let before = so_snapshot(&row);
    audit::record(
        conn,
        &ctx.actor,
        "segment_override.delete",
        &so_obj(p, f, e, segment, row.get("id")),
        Some(before.clone()),
        None,
        &ctx.extra(),
    )
    .await?;
    Ok(OpOutcome {
        version: None,
        before: Some(before),
        after: None,
        env_ids: vec![e.id],
        object: Value::Null,
        created: false,
    })
}

// ---------------------------------------------------------------------------------------------
// Identity overrides
// ---------------------------------------------------------------------------------------------

pub const IO_SELECT: &str = "SELECT io.id, io.identifier, io.enabled, io.value, io.comment, io.expires_at, io.updated_at,
        io.version, io.created_by_user, u.name AS user_name, io.created_by_token, t.name AS token_name
   FROM identity_override io
   LEFT JOIN app_user u ON u.id = io.created_by_user
   LEFT JOIN api_token t ON t.id = io.created_by_token";

pub fn io_json(feature: &str, env: &str, r: &sqlx::postgres::PgRow) -> Value {
    json!({
        "identifier": r.get::<String, _>("identifier"), "feature": feature, "environment": env,
        "enabled": r.get::<bool, _>("enabled"), "value": r.get::<Option<Value>, _>("value"),
        "comment": r.get::<String, _>("comment"), "expires_at": r.get::<Option<DateTime<Utc>>, _>("expires_at"),
        "updated_at": r.get::<DateTime<Utc>, _>("updated_at"),
        "updated_by": model::actor_json(r.get("created_by_user"), r.get("user_name"), r.get("created_by_token"), r.get("token_name")),
        "version": r.get::<i64, _>("version"),
    })
}

fn io_snapshot(r: &sqlx::postgres::PgRow) -> Value {
    json!({ "enabled": r.get::<bool, _>("enabled"), "value": r.get::<Option<Value>, _>("value"),
            "comment": r.get::<String, _>("comment"), "expires_at": r.get::<Option<DateTime<Utc>>, _>("expires_at"),
            "version": r.get::<i64, _>("version") })
}

fn io_obj(p: &ProjectRow, f: &FeatureRow, e: &EnvRow, identifier: &str, id: i64) -> Obj {
    Obj {
        kind: "identity_override",
        id: Some(id),
        project: Some(p.slug.clone()),
        environment: Some(e.slug.clone()),
        feature: Some(f.name.clone()),
        identifier: Some(identifier.to_owned()),
        project_id: Some(p.id),
        environment_id: Some(e.id),
        feature_id: Some(f.id),
        ..Default::default()
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct IdentityOverrideInput {
    pub enabled: bool,
    #[serde(default)]
    pub value: Option<Value>,
    #[serde(default)]
    pub comment: Option<String>,
    #[serde(default)]
    pub expires_at: Option<DateTime<Utc>>,
}

#[allow(clippy::too_many_arguments)]
pub async fn put_identity_override(
    conn: &mut PgConnection,
    ctx: &WriteCtx<'_>,
    p: &ProjectRow,
    f: &FeatureRow,
    e: &EnvRow,
    identifier: &str,
    input: &IdentityOverrideInput,
    expected: Option<i64>,
) -> ApiResult<OpOutcome> {
    ctx.auth.authz.require_env(
        "identity_override.write",
        p.id,
        e.id,
        &format!("{}/{}", p.slug, e.slug),
    )?;
    validate::identifier(identifier)?;
    if f.archived_at.is_some() {
        return Err(ApiError::invalid_state(format!(
            "feature {} is archived",
            f.name
        )));
    }
    validate::value(f.value_kind, f.value_schema.as_ref(), &input.value)?;
    let override_comment = input.comment.clone().unwrap_or_default();
    if override_comment.chars().count() > 1000 {
        return Err(ApiError::validation_at(
            "/comment",
            "at most 1000 characters",
        ));
    }
    match input.expires_at {
        Some(t) if t <= Utc::now() => {
            return Err(ApiError::validation_at(
                "/expires_at",
                "must be in the future",
            ));
        }
        Some(t)
            if t > Utc::now()
                + chrono::Duration::from_std(ctx.cfg.identity_override_max_ttl)
                    .unwrap_or_default() =>
        {
            return Err(ApiError::validation_at(
                "/expires_at",
                format!(
                    "at most {} days ahead",
                    ctx.cfg.identity_override_max_ttl.as_secs() / 86400
                ),
            ));
        }
        None if e.protected && ctx.cfg.protected_override_ttl_required => {
            return Err(ApiError::validation_at(
                "/expires_at",
                "required on protected environments",
            ));
        }
        _ => {}
    }
    // The override's own comment counts as the change comment on protected environments.
    let effective = WriteCtx {
        auth: ctx.auth,
        cfg: ctx.cfg,
        actor: ctx.actor.clone(),
        comment: ctx.comment.clone().or_else(|| input.comment.clone()),
        change_request_id: ctx.change_request_id,
        revert_of: ctx.revert_of,
    };
    effective.guard_env(p, e)?;
    let existing = sqlx::query(sql!(
        "{IO_SELECT} WHERE io.feature_id = $1 AND io.environment_id = $2 AND io.identifier = $3 FOR UPDATE OF io"
    ))
    .bind(f.id)
    .bind(e.id)
    .bind(identifier)
    .fetch_optional(&mut *conn)
    .await?;
    match existing {
        Some(row) => {
            let expected = expected.ok_or_else(ApiError::precondition_required)?;
            check_version(expected, row.get("version"), "identity override", || {
                io_json(&f.name, &e.slug, &row)
            })?;
            let before = io_snapshot(&row);
            sqlx::query(
                "UPDATE identity_override SET enabled = $2, value = $3, comment = $4, expires_at = $5,
                        version = version + 1, updated_at = now() WHERE id = $1",
            )
            .bind(row.get::<i64, _>("id"))
            .bind(input.enabled)
            .bind(&input.value)
            .bind(&override_comment)
            .bind(input.expires_at)
            .execute(&mut *conn)
            .await?;
            let new = sqlx::query(sql!("{IO_SELECT} WHERE io.id = $1"))
                .bind(row.get::<i64, _>("id"))
                .fetch_one(&mut *conn)
                .await?;
            let after = io_snapshot(&new);
            audit::record(
                conn,
                &ctx.actor,
                "identity_override.update",
                &io_obj(p, f, e, identifier, new.get("id")),
                Some(before.clone()),
                Some(after.clone()),
                &effective.extra(),
            )
            .await?;
            Ok(OpOutcome {
                version: Some(new.get("version")),
                before: Some(before),
                after: Some(after),
                env_ids: vec![e.id],
                object: io_json(&f.name, &e.slug, &new),
                created: false,
            })
        }
        None => {
            if expected.is_some() {
                return Err(ApiError::not_found(format!(
                    "identity override {identifier}"
                )));
            }
            let id: i64 = sqlx::query_scalar(
                "INSERT INTO identity_override (project_id, feature_id, environment_id, identifier, enabled, value, comment,
                                                expires_at, created_by_user, created_by_token)
                 VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10) RETURNING id",
            )
            .bind(p.id)
            .bind(f.id)
            .bind(e.id)
            .bind(identifier)
            .bind(input.enabled)
            .bind(&input.value)
            .bind(&override_comment)
            .bind(input.expires_at)
            .bind(ctx.user_id())
            .bind(ctx.token_id())
            .fetch_one(&mut *conn)
            .await?;
            let new = sqlx::query(sql!("{IO_SELECT} WHERE io.id = $1"))
                .bind(id)
                .fetch_one(&mut *conn)
                .await?;
            let after = io_snapshot(&new);
            audit::record(
                conn,
                &ctx.actor,
                "identity_override.create",
                &io_obj(p, f, e, identifier, id),
                None,
                Some(after.clone()),
                &effective.extra(),
            )
            .await?;
            Ok(OpOutcome {
                version: Some(1),
                before: None,
                after: Some(after),
                env_ids: vec![e.id],
                object: io_json(&f.name, &e.slug, &new),
                created: true,
            })
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub async fn delete_identity_override(
    conn: &mut PgConnection,
    ctx: &WriteCtx<'_>,
    p: &ProjectRow,
    f: &FeatureRow,
    e: &EnvRow,
    identifier: &str,
    expected: Option<i64>,
) -> ApiResult<OpOutcome> {
    ctx.auth.authz.require_env(
        "identity_override.write",
        p.id,
        e.id,
        &format!("{}/{}", p.slug, e.slug),
    )?;
    let row = sqlx::query(sql!(
        "{IO_SELECT} WHERE io.feature_id = $1 AND io.environment_id = $2 AND io.identifier = $3 FOR UPDATE OF io"
    ))
    .bind(f.id)
    .bind(e.id)
    .bind(identifier)
    .fetch_optional(&mut *conn)
    .await?
    .ok_or_else(|| ApiError::not_found(format!("identity override {identifier}")))?;
    if let Some(expected) = expected {
        check_version(expected, row.get("version"), "identity override", || {
            io_json(&f.name, &e.slug, &row)
        })?;
    }
    ctx.guard_env(p, e)?;
    sqlx::query("DELETE FROM identity_override WHERE id = $1")
        .bind(row.get::<i64, _>("id"))
        .execute(&mut *conn)
        .await?;
    let before = io_snapshot(&row);
    audit::record(
        conn,
        &ctx.actor,
        "identity_override.delete",
        &io_obj(p, f, e, identifier, row.get("id")),
        Some(before.clone()),
        None,
        &ctx.extra(),
    )
    .await?;
    Ok(OpOutcome {
        version: None,
        before: Some(before),
        after: None,
        env_ids: vec![e.id],
        object: Value::Null,
        created: false,
    })
}
