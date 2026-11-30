//! Reading a Flagsmith Postgres database (read-only).
//!
//! Table and column names are Flagsmith's Django models. Tested against Flagsmith 2.295.2
//! (`features` 0067, `segments` 0033, `environments` 0039, `projects` 0029). Older schemas lack
//! some columns (soft-delete, segment versioning, v2 feature versioning); those are probed via
//! `information_schema` and the queries adapt.

use std::collections::{BTreeMap, HashMap, HashSet};

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::{AssertSqlSafe, PgPool, Row};

#[derive(Debug, Clone, Serialize)]
pub struct FsOrganisation {
    pub id: i64,
    pub name: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct FsProject {
    pub id: i64,
    pub name: String,
    pub created_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize)]
pub struct FsEnvironment {
    pub id: i64,
    pub project_id: i64,
    pub name: String,
    pub api_key: String,
    pub description: String,
    pub created_at: Option<DateTime<Utc>>,
    pub v2_versioning: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct FsServerKey {
    pub id: i64,
    pub environment_id: i64,
    pub key: String,
    pub name: String,
    pub created_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize)]
pub struct FsFeature {
    pub id: i64,
    pub project_id: i64,
    pub name: String,
    pub description: String,
    pub ty: String,
    pub is_archived: bool,
    pub default_enabled: bool,
    pub initial_value: Option<String>,
    pub created_at: Option<DateTime<Utc>>,
    pub multivariate_options: i64,
}

/// A typed Flagsmith value (`features_featurestatevalue`).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
pub enum FsValue {
    Int(i64),
    Bool(bool),
    Str(String),
}

impl FsValue {
    pub fn type_name(&self) -> &'static str {
        match self {
            FsValue::Int(_) => "int",
            FsValue::Bool(_) => "bool",
            FsValue::Str(_) => "unicode",
        }
    }
}

/// The live version of one feature state.
#[derive(Debug, Clone, Serialize)]
pub struct FsState {
    pub id: i64,
    pub feature_id: i64,
    pub environment_id: i64,
    pub identity_id: Option<i64>,
    pub feature_segment_id: Option<i64>,
    pub enabled: bool,
    pub value: Option<FsValue>,
    pub updated_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize)]
pub struct FsFeatureSegment {
    pub id: i64,
    pub feature_id: i64,
    pub segment_id: i64,
    pub environment_id: i64,
    pub priority: Option<i64>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct FsCondition {
    pub operator: String,
    pub property: Option<String>,
    pub value: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct FsRule {
    pub ty: String,
    pub conditions: Vec<FsCondition>,
    pub rules: Vec<FsRule>,
}

#[derive(Debug, Clone, Serialize)]
pub struct FsSegment {
    pub id: i64,
    pub project_id: i64,
    pub name: String,
    pub description: String,
    /// Set for feature-specific segments.
    pub feature_id: Option<i64>,
    /// Root rules; the segment matches when every root rule matches.
    pub rules: Vec<FsRule>,
    pub created_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize)]
pub struct FsIdentity {
    pub id: i64,
    pub environment_id: i64,
    pub identifier: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct FsUser {
    pub id: i64,
    pub email: String,
    pub first_name: String,
    pub last_name: String,
    pub active: bool,
    /// `ADMIN` or `USER`.
    pub role: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct FsAudit {
    pub id: i64,
    pub created_at: DateTime<Utc>,
    pub log: String,
    pub author_id: Option<i64>,
    pub master_api_key_id: Option<String>,
    pub environment_id: Option<i64>,
    pub project_id: Option<i64>,
    pub related_object_type: Option<String>,
    pub related_object_id: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct FsMasterKey {
    pub id: String,
    pub name: String,
    pub prefix: String,
    pub created_at: Option<DateTime<Utc>>,
    pub revoked: bool,
}

/// A state the importer does not import (scheduled change, unpublished change request).
#[derive(Debug, Clone, Serialize)]
pub struct FsPendingState {
    pub id: i64,
    pub feature_id: i64,
    pub environment_id: i64,
    pub kind: String,
    pub live_from: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct NotImportedCounts {
    pub identities_total: i64,
    pub stored_traits: i64,
    pub tags: i64,
    pub webhooks: i64,
    pub change_requests: i64,
    pub unpublished_states: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Source {
    pub organisation: FsOrganisation,
    pub projects: Vec<FsProject>,
    pub environments: Vec<FsEnvironment>,
    pub server_keys: Vec<FsServerKey>,
    pub features: Vec<FsFeature>,
    pub states: Vec<FsState>,
    pub feature_segments: Vec<FsFeatureSegment>,
    pub segments: Vec<FsSegment>,
    pub identities: Vec<FsIdentity>,
    pub users: Vec<FsUser>,
    /// (feature_id, user_id); group owners already expanded.
    pub owners: Vec<(i64, i64)>,
    pub audit: Vec<FsAudit>,
    pub master_keys: Vec<FsMasterKey>,
    pub pending_states: Vec<FsPendingState>,
    pub not_imported: NotImportedCounts,
    /// Trait key used in a segment condition → number of identities that have it stored.
    pub stored_trait_keys: BTreeMap<String, i64>,
    /// `django_migrations` max name per relevant app.
    pub schema_versions: BTreeMap<String, String>,
}

pub struct ReadOptions {
    pub organisation: Option<i64>,
    /// Project names or ids to import; empty = all.
    pub projects: Vec<String>,
    pub include_audit: bool,
}

struct Probe {
    cols: HashSet<(String, String)>,
    tables: HashSet<String>,
}

impl Probe {
    async fn load(pool: &PgPool) -> Result<Self> {
        let rows = sqlx::query(
            "SELECT table_name::text, column_name::text FROM information_schema.columns WHERE table_schema = current_schema()",
        )
        .fetch_all(pool)
        .await?;
        let mut cols = HashSet::new();
        let mut tables = HashSet::new();
        for r in rows {
            let t: String = r.get(0);
            let c: String = r.get(1);
            tables.insert(t.clone());
            cols.insert((t, c));
        }
        Ok(Self { cols, tables })
    }
    fn has(&self, t: &str, c: &str) -> bool {
        self.cols.contains(&(t.to_string(), c.to_string()))
    }
    fn table(&self, t: &str) -> bool {
        self.tables.contains(t)
    }
    /// `AND <alias>.deleted_at IS NULL` when the column exists.
    fn alive(&self, t: &str, alias: &str) -> String {
        if self.has(t, "deleted_at") {
            format!(" AND {alias}.deleted_at IS NULL")
        } else {
            String::new()
        }
    }
}

const REQUIRED: &[(&str, &str)] = &[
    ("organisations_organisation", "id"),
    ("projects_project", "organisation_id"),
    ("environments_environment", "api_key"),
    ("features_feature", "project_id"),
    ("features_featurestate", "feature_segment_id"),
    ("features_featurestate", "identity_id"),
    ("features_featurestate", "live_from"),
    ("features_featurestate", "version"),
    ("features_featurestatevalue", "integer_value"),
    ("features_featuresegment", "priority"),
    ("segments_segment", "project_id"),
    ("segments_segmentrule", "rule_id"),
    ("segments_condition", "operator"),
    ("environments_identity", "identifier"),
    ("users_ffadminuser", "email"),
    ("organisations_userorganisation", "role"),
];

fn q(sql: String) -> sqlx::query::Query<'static, sqlx::Postgres, sqlx::postgres::PgArguments> {
    sqlx::query(AssertSqlSafe(sql))
}

pub async fn read(pool: &PgPool, opts: &ReadOptions) -> Result<Source> {
    let p = Probe::load(pool).await?;
    let missing: Vec<_> = REQUIRED.iter().filter(|(t, c)| !p.has(t, c)).collect();
    if !missing.is_empty() {
        bail!(
            "source does not look like a supported Flagsmith database; missing columns: {missing:?}"
        );
    }

    let schema_versions: BTreeMap<String, String> = sqlx::query(
        "SELECT app::text, max(name)::text FROM django_migrations \
         WHERE app IN ('features','segments','environments','projects','organisations','identities','feature_versioning') \
         GROUP BY app",
    )
    .fetch_all(pool)
    .await
    .unwrap_or_default()
    .into_iter()
    .map(|r| (r.get::<String, _>(0), r.get::<String, _>(1)))
    .collect();

    // ---- organisation
    let orgs: Vec<FsOrganisation> = q(format!(
        "SELECT id::bigint, name FROM organisations_organisation o WHERE true{} ORDER BY id",
        p.alive("organisations_organisation", "o")
    ))
    .fetch_all(pool)
    .await?
    .iter()
    .map(|r| FsOrganisation {
        id: r.get(0),
        name: r.get(1),
    })
    .collect();
    let organisation = match (opts.organisation, orgs.len()) {
        (Some(id), _) => orgs
            .iter()
            .find(|o| o.id == id)
            .cloned()
            .with_context(|| format!("organisation {id} not found"))?,
        (None, 1) => orgs[0].clone(),
        (None, 0) => bail!("source has no organisation"),
        (None, n) => bail!(
            "source has {n} organisations; pass --organisation <id> ({:?})",
            orgs.iter().map(|o| (o.id, &o.name)).collect::<Vec<_>>()
        ),
    };

    // ---- projects
    let mut projects: Vec<FsProject> = q(format!(
        "SELECT id::bigint, name, created_date FROM projects_project p WHERE organisation_id = $1{} ORDER BY id",
        p.alive("projects_project", "p")
    ))
    .bind(organisation.id as i32)
    .fetch_all(pool)
    .await?
    .iter()
    .map(|r| FsProject { id: r.get(0), name: r.get(1), created_at: r.get(2) })
    .collect();
    if !opts.projects.is_empty() {
        projects.retain(|pr| {
            opts.projects
                .iter()
                .any(|w| w == &pr.name || w == &pr.id.to_string())
        });
    }
    let project_ids: Vec<i64> = projects.iter().map(|p| p.id).collect();

    // ---- environments
    let v2col = p.has("environments_environment", "use_v2_feature_versioning");
    let environments: Vec<FsEnvironment> = q(format!(
        "SELECT id::bigint, project_id::bigint, name, api_key, {desc}, created_date, {v2} \
           FROM environments_environment e WHERE project_id = ANY($1::bigint[]::int[]){alive} ORDER BY id",
        desc = if p.has("environments_environment", "description") { "coalesce(description,'')" } else { "''" },
        v2 = if v2col { "use_v2_feature_versioning" } else { "false" },
        alive = p.alive("environments_environment", "e"),
    ))
    .bind(&project_ids)
    .fetch_all(pool)
    .await?
    .iter()
    .map(|r| FsEnvironment {
        id: r.get(0),
        project_id: r.get(1),
        name: r.get(2),
        api_key: r.get(3),
        description: r.get(4),
        created_at: r.get(5),
        v2_versioning: r.get(6),
    })
    .collect();
    let env_ids: Vec<i64> = environments.iter().map(|e| e.id).collect();

    // ---- server-side keys
    let server_keys = if p.table("environments_environmentapikey") {
        q("SELECT id::bigint, environment_id::bigint, key, coalesce(name,''), created_at FROM environments_environmentapikey \
            WHERE environment_id = ANY($1::bigint[]::int[]) AND active AND (expires_at IS NULL OR expires_at > now()) \
            ORDER BY environment_id, created_at DESC, id DESC"
            .to_string())
        .bind(&env_ids)
        .fetch_all(pool)
        .await?
        .iter()
        .map(|r| FsServerKey { id: r.get(0), environment_id: r.get(1), key: r.get(2), name: r.get(3), created_at: r.get(4) })
        .collect()
    } else {
        Vec::new()
    };

    // ---- features
    let mv = if p.table("multivariate_multivariatefeatureoption") {
        "(SELECT count(*) FROM multivariate_multivariatefeatureoption m WHERE m.feature_id = f.id)"
    } else {
        "0::bigint"
    };
    let features: Vec<FsFeature> = q(format!(
        "SELECT id::bigint, project_id::bigint, name, coalesce(description,''), coalesce(type,'STANDARD'), \
                {arch}, coalesce(default_enabled,false), initial_value, created_date, {mv} \
           FROM features_feature f WHERE project_id = ANY($1::bigint[]::int[]){alive} ORDER BY id",
        arch = if p.has("features_feature", "is_archived") { "coalesce(is_archived,false)" } else { "false" },
        alive = p.alive("features_feature", "f"),
    ))
    .bind(&project_ids)
    .fetch_all(pool)
    .await?
    .iter()
    .map(|r| FsFeature {
        id: r.get(0),
        project_id: r.get(1),
        name: r.get(2),
        description: r.get(3),
        ty: r.get(4),
        is_archived: r.get(5),
        default_enabled: r.get(6),
        initial_value: r.get(7),
        created_at: r.get(8),
        multivariate_options: r.get(9),
    })
    .collect();
    let feature_ids: Vec<i64> = features.iter().map(|f| f.id).collect();

    // ---- live feature states
    let fs_alive = p.alive("features_featurestate", "fs");
    let v_alive = if p.has("features_featurestatevalue", "deleted_at") {
        " AND v.deleted_at IS NULL"
    } else {
        ""
    };
    let has_efv = p.has("features_featurestate", "environment_feature_version_id")
        && p.table("feature_versioning_environmentfeatureversion");
    let cols = "fs.id::bigint, fs.feature_id::bigint, fs.environment_id::bigint, fs.identity_id::bigint, \
                fs.feature_segment_id::bigint, fs.enabled, fs.updated_at, \
                v.type, v.boolean_value, v.integer_value::bigint, v.string_value";
    // v1: per (feature, env, identity, feature segment) the highest published version that is live.
    // In v2 environments, only identity overrides are unversioned.
    let v1_filter = if has_efv {
        " AND fs.environment_feature_version_id IS NULL AND (NOT e.use_v2_feature_versioning OR fs.identity_id IS NOT NULL)"
    } else {
        ""
    };
    let mut sql = format!(
        "SELECT * FROM (SELECT DISTINCT ON (fs.feature_id, fs.environment_id, coalesce(fs.identity_id,0), coalesce(fs.feature_segment_id,0)) {cols}
           FROM features_featurestate fs
           JOIN environments_environment e ON e.id = fs.environment_id
           LEFT JOIN features_featurestatevalue v ON v.feature_state_id = fs.id{v_alive}
          WHERE fs.environment_id = ANY($1::bigint[]::int[]) AND fs.feature_id = ANY($2::bigint[]::int[])
            AND fs.version IS NOT NULL AND (fs.live_from IS NULL OR fs.live_from <= now()){fs_alive}{v1_filter}
          ORDER BY fs.feature_id, fs.environment_id, coalesce(fs.identity_id,0), coalesce(fs.feature_segment_id,0),
                   fs.version DESC, fs.live_from DESC NULLS LAST, fs.id DESC) v1"
    );
    if has_efv {
        sql.push_str(&format!(
            " UNION ALL
            SELECT {cols}
              FROM features_featurestate fs
              JOIN (SELECT DISTINCT ON (feature_id, environment_id) uuid
                      FROM feature_versioning_environmentfeatureversion efv
                     WHERE published_at IS NOT NULL AND live_from <= now(){efv_alive}
                     ORDER BY feature_id, environment_id, live_from DESC) live ON live.uuid = fs.environment_feature_version_id
              LEFT JOIN features_featurestatevalue v ON v.feature_state_id = fs.id{v_alive}
             WHERE fs.environment_id = ANY($1::bigint[]::int[]) AND fs.feature_id = ANY($2::bigint[]::int[]){fs_alive}",
            efv_alive = p.alive("feature_versioning_environmentfeatureversion", "efv"),
        ));
    }
    let states: Vec<FsState> = q(sql)
        .bind(&env_ids)
        .bind(&feature_ids)
        .fetch_all(pool)
        .await?
        .iter()
        .map(|r| {
            let ty: Option<String> = r.get(7);
            let value = match ty.as_deref() {
                Some("int") => r.get::<Option<i64>, _>(9).map(FsValue::Int),
                Some("bool") => r.get::<Option<bool>, _>(8).map(FsValue::Bool),
                Some(_) => r.get::<Option<String>, _>(10).map(FsValue::Str),
                None => None,
            };
            FsState {
                id: r.get(0),
                feature_id: r.get(1),
                environment_id: r.get(2),
                identity_id: r.get(3),
                feature_segment_id: r.get(4),
                enabled: r.get(5),
                value,
                updated_at: r.get(6),
            }
        })
        .collect();

    // ---- pending (scheduled / unpublished) states, newer than what is live
    let pending_states: Vec<FsPendingState> = q(format!(
        "SELECT fs.id::bigint, fs.feature_id::bigint, fs.environment_id::bigint, fs.live_from
           FROM features_featurestate fs
          WHERE fs.environment_id = ANY($1::bigint[]::int[]) AND fs.feature_id = ANY($2::bigint[]::int[])
            AND fs.version IS NOT NULL AND fs.live_from > now(){fs_alive}
          ORDER BY fs.id"
    ))
    .bind(&env_ids)
    .bind(&feature_ids)
    .fetch_all(pool)
    .await?
    .iter()
    .map(|r| FsPendingState {
        id: r.get(0),
        feature_id: r.get(1),
        environment_id: r.get(2),
        kind: "scheduled".into(),
        live_from: r.get(3),
    })
    .collect();
    let unpublished_states: i64 = q(format!(
        "SELECT count(*) FROM features_featurestate fs WHERE fs.environment_id = ANY($1::bigint[]::int[]) AND fs.version IS NULL{fs_alive}"
    ))
    .bind(&env_ids)
    .fetch_one(pool)
    .await?
    .get(0);

    // ---- feature segments referenced by live states
    let fseg_ids: Vec<i64> = states.iter().filter_map(|s| s.feature_segment_id).collect();
    let feature_segments: Vec<FsFeatureSegment> = sqlx::query(
        "SELECT id::bigint, feature_id::bigint, segment_id::bigint, environment_id::bigint, priority::bigint \
           FROM features_featuresegment WHERE id = ANY($1::bigint[]::int[]) ORDER BY id",
    )
    .bind(&fseg_ids)
    .fetch_all(pool)
    .await?
    .iter()
    .map(|r| FsFeatureSegment {
        id: r.get(0),
        feature_id: r.get(1),
        segment_id: r.get(2),
        environment_id: r.get(3),
        priority: r.get(4),
    })
    .collect();

    // ---- segments (current versions only) and their rule trees
    let seg_version = if p.has("segments_segment", "version_of_id") {
        " AND (s.version_of_id IS NULL OR s.version_of_id = s.id)"
    } else {
        ""
    };
    let seg_feature = if p.has("segments_segment", "feature_id") {
        "s.feature_id::bigint"
    } else {
        "NULL::bigint"
    };
    let seg_created = if p.has("segments_segment", "created_at") {
        "s.created_at"
    } else {
        "NULL::timestamptz"
    };
    let seg_rows = q(format!(
        "SELECT s.id::bigint, s.project_id::bigint, s.name, coalesce(s.description,''), {seg_feature}, {seg_created}
           FROM segments_segment s WHERE s.project_id = ANY($1::bigint[]::int[]){alive}{seg_version} ORDER BY s.id",
        alive = p.alive("segments_segment", "s"),
    ))
    .bind(&project_ids)
    .fetch_all(pool)
    .await?;
    let seg_ids: Vec<i64> = seg_rows.iter().map(|r| r.get::<i64, _>(0)).collect();

    let rule_rows = q(format!(
        "WITH RECURSIVE t AS (
            SELECT r.id, r.type, r.rule_id, r.segment_id AS root_segment FROM segments_segmentrule r
             WHERE r.segment_id = ANY($1::bigint[]::int[]){a1}
            UNION ALL
            SELECT c.id, c.type, c.rule_id, t.root_segment FROM segments_segmentrule c JOIN t ON c.rule_id = t.id
             WHERE true{a2})
         SELECT id::bigint, type, rule_id::bigint, root_segment::bigint FROM t ORDER BY id",
        a1 = p.alive("segments_segmentrule", "r"),
        a2 = p.alive("segments_segmentrule", "c"),
    ))
    .bind(&seg_ids)
    .fetch_all(pool)
    .await?;
    let rule_ids: Vec<i64> = rule_rows.iter().map(|r| r.get::<i64, _>(0)).collect();
    let cond_rows = q(format!(
        "SELECT rule_id::bigint, operator, property, value FROM segments_condition c
          WHERE rule_id = ANY($1::bigint[]::int[]){alive} ORDER BY id",
        alive = p.alive("segments_condition", "c"),
    ))
    .bind(&rule_ids)
    .fetch_all(pool)
    .await?;

    let mut conds_by_rule: HashMap<i64, Vec<FsCondition>> = HashMap::new();
    for r in &cond_rows {
        conds_by_rule
            .entry(r.get(0))
            .or_default()
            .push(FsCondition {
                operator: r.get(1),
                property: r.get(2),
                value: r.get(3),
            });
    }
    // (id, type, parent rule, root segment)
    let rules: Vec<(i64, String, Option<i64>, i64)> = rule_rows
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3)))
        .collect();
    fn build(
        id: i64,
        ty: &str,
        all: &[(i64, String, Option<i64>, i64)],
        conds: &HashMap<i64, Vec<FsCondition>>,
    ) -> FsRule {
        FsRule {
            ty: ty.to_string(),
            conditions: conds.get(&id).cloned().unwrap_or_default(),
            rules: all
                .iter()
                .filter(|(_, _, parent, _)| *parent == Some(id))
                .map(|(cid, cty, _, _)| build(*cid, cty, all, conds))
                .collect(),
        }
    }
    let segments: Vec<FsSegment> = seg_rows
        .iter()
        .map(|r| {
            let id: i64 = r.get(0);
            let roots = rules
                .iter()
                .filter(|(_, _, parent, root)| parent.is_none() && *root == id)
                .map(|(rid, ty, _, _)| build(*rid, ty, &rules, &conds_by_rule))
                .collect();
            FsSegment {
                id,
                project_id: r.get(1),
                name: r.get(2),
                description: r.get(3),
                feature_id: r.get(4),
                rules: roots,
                created_at: r.get(5),
            }
        })
        .collect();

    // ---- identities that own overrides (only those)
    let identity_ids: Vec<i64> = states.iter().filter_map(|s| s.identity_id).collect();
    let identities: Vec<FsIdentity> = sqlx::query(
        "SELECT id::bigint, environment_id::bigint, identifier FROM environments_identity WHERE id = ANY($1::bigint[]::int[]) ORDER BY id",
    )
    .bind(&identity_ids)
    .fetch_all(pool)
    .await?
    .iter()
    .map(|r| FsIdentity { id: r.get(0), environment_id: r.get(1), identifier: r.get(2) })
    .collect();

    // ---- users of the organisation
    let uo_active = if p.has("organisations_userorganisation", "is_active") {
        "coalesce(uo.is_active,true)"
    } else {
        "true"
    };
    let users: Vec<FsUser> = q(format!(
        "SELECT u.id::bigint, u.email, coalesce(u.first_name,''), coalesce(u.last_name,''), u.is_active AND {uo_active}, uo.role
           FROM users_ffadminuser u JOIN organisations_userorganisation uo ON uo.user_id = u.id AND uo.organisation_id = $1
          ORDER BY u.id"
    ))
    .bind(organisation.id as i32)
    .fetch_all(pool)
    .await?
    .iter()
    .map(|r| FsUser {
        id: r.get(0),
        email: r.get(1),
        first_name: r.get(2),
        last_name: r.get(3),
        active: r.get(4),
        role: r.get(5),
    })
    .collect();

    // ---- feature owners (+ group owners expanded to members)
    let mut owners: Vec<(i64, i64)> = sqlx::query(
        "SELECT feature_id::bigint, ffadminuser_id::bigint FROM features_feature_owners WHERE feature_id = ANY($1::bigint[]::int[])",
    )
    .bind(&feature_ids)
    .fetch_all(pool)
    .await?
    .iter()
    .map(|r| (r.get(0), r.get(1)))
    .collect();
    if p.table("features_feature_group_owners") && p.table("users_userpermissiongroup_users") {
        let rows = sqlx::query(
            "SELECT g.feature_id::bigint, m.ffadminuser_id::bigint FROM features_feature_group_owners g
               JOIN users_userpermissiongroup_users m ON m.userpermissiongroup_id = g.userpermissiongroup_id
              WHERE g.feature_id = ANY($1::bigint[]::int[])",
        )
        .bind(&feature_ids)
        .fetch_all(pool)
        .await?;
        owners.extend(
            rows.iter()
                .map(|r| (r.get::<i64, _>(0), r.get::<i64, _>(1))),
        );
    }
    owners.sort_unstable();
    owners.dedup();

    // ---- audit log
    let audit = if opts.include_audit && p.table("audit_auditlog") {
        let org_filter = if p.has("audit_auditlog", "organisation_id") {
            " OR a.organisation_id = $2"
        } else {
            ""
        };
        let mk = if p.has("audit_auditlog", "master_api_key_id") {
            "a.master_api_key_id::text"
        } else {
            "NULL::text"
        };
        q(format!(
            "SELECT a.id::bigint, a.created_date, coalesce(a.log,''), a.author_id::bigint, {mk}, a.environment_id::bigint,
                    a.project_id::bigint, a.related_object_type, a.related_object_id::bigint
               FROM audit_auditlog a WHERE a.project_id = ANY($1::bigint[]::int[]){org_filter} ORDER BY a.id"
        ))
        .bind(&project_ids)
        .bind(organisation.id as i32)
        .fetch_all(pool)
        .await?
        .iter()
        .map(|r| FsAudit {
            id: r.get(0),
            created_at: r.get(1),
            log: r.get(2),
            author_id: r.get(3),
            master_api_key_id: r.get(4),
            environment_id: r.get(5),
            project_id: r.get(6),
            related_object_type: r.get(7),
            related_object_id: r.get(8),
        })
        .collect()
    } else {
        Vec::new()
    };

    let master_keys: Vec<FsMasterKey> = if p.table("api_keys_masterapikey") {
        q(format!(
            "SELECT id, coalesce(name,''), coalesce(prefix,''), created, coalesce(revoked,false) FROM api_keys_masterapikey k
              WHERE organisation_id = $1{} ORDER BY created",
            p.alive("api_keys_masterapikey", "k")
        ))
        .bind(organisation.id as i32)
        .fetch_all(pool)
        .await?
        .iter()
        .map(|r| FsMasterKey { id: r.get(0), name: r.get(1), prefix: r.get(2), created_at: r.get(3), revoked: r.get(4) })
        .collect()
    } else {
        Vec::new()
    };

    // ---- counts of what is deliberately not imported
    let count = |sql: String| {
        let env_ids = env_ids.clone();
        let project_ids = project_ids.clone();
        async move {
            q(sql)
                .bind(env_ids)
                .bind(project_ids)
                .fetch_one(pool)
                .await
                .map(|r| r.get::<i64, _>(0))
                .unwrap_or(0)
        }
    };
    let mut not_imported = NotImportedCounts {
        identities_total: count("SELECT count(*) FROM environments_identity WHERE environment_id = ANY($1::bigint[]::int[]) AND $2::bigint[] IS NOT NULL".into()).await,
        unpublished_states,
        ..Default::default()
    };
    if p.table("environments_trait") {
        not_imported.stored_traits = count(
            "SELECT count(*) FROM environments_trait t JOIN environments_identity i ON i.id = t.identity_id \
              WHERE i.environment_id = ANY($1::bigint[]::int[]) AND $2::bigint[] IS NOT NULL"
                .into(),
        )
        .await;
    }
    if p.has("tags_tag", "project_id") {
        not_imported.tags = count("SELECT count(*) FROM tags_tag WHERE $1::bigint[] IS NOT NULL AND project_id = ANY($2::bigint[]::int[])".into()).await;
    }
    if p.has("environments_webhook", "environment_id") {
        not_imported.webhooks = count("SELECT count(*) FROM environments_webhook WHERE environment_id = ANY($1::bigint[]::int[]) AND $2::bigint[] IS NOT NULL".into()).await;
    }
    if p.has("workflows_core_changerequest", "environment_id") {
        not_imported.change_requests = count(
            "SELECT count(*) FROM workflows_core_changerequest WHERE environment_id = ANY($1::bigint[]::int[]) AND $2::bigint[] IS NOT NULL"
                .into(),
        )
        .await;
    }

    // ---- stored-trait risk check (08 §1.6)
    let mut keys: Vec<String> = Vec::new();
    fn collect_keys(r: &FsRule, out: &mut Vec<String>) {
        for c in &r.conditions {
            if let Some(p) = &c.property
                && !p.is_empty()
            {
                out.push(p.clone());
            }
        }
        for c in &r.rules {
            collect_keys(c, out);
        }
    }
    for s in &segments {
        for r in &s.rules {
            collect_keys(r, &mut keys);
        }
    }
    keys.sort();
    keys.dedup();
    let mut stored_trait_keys: BTreeMap<String, i64> =
        keys.iter().map(|k| (k.clone(), 0)).collect();
    if !keys.is_empty() && p.table("environments_trait") {
        let rows = sqlx::query(
            "SELECT t.trait_key, count(DISTINCT t.identity_id) FROM environments_trait t
               JOIN environments_identity i ON i.id = t.identity_id
              WHERE t.trait_key = ANY($1) AND i.environment_id = ANY($2::bigint[]::int[]) GROUP BY 1",
        )
        .bind(&keys)
        .bind(&env_ids)
        .fetch_all(pool)
        .await?;
        for r in rows {
            stored_trait_keys.insert(r.get(0), r.get(1));
        }
    }

    Ok(Source {
        organisation,
        projects,
        environments,
        server_keys,
        features,
        states,
        feature_segments,
        segments,
        identities,
        users,
        owners,
        audit,
        master_keys,
        pending_states,
        not_imported,
        stored_trait_keys,
        schema_versions,
    })
}

impl Source {
    /// Fingerprint of everything that drives the decision file (not the audit log).
    pub fn fingerprint(&self) -> String {
        use sha2::{Digest, Sha256};
        let body = serde_json::json!({
            "org": self.organisation,
            "projects": self.projects.iter().map(|p| (&p.id, &p.name)).collect::<Vec<_>>(),
            "environments": self.environments.iter().map(|e| (&e.id, &e.name, &e.api_key)).collect::<Vec<_>>(),
            "features": self.features.iter().map(|f| (&f.id, &f.name, &f.description, &f.ty, f.is_archived)).collect::<Vec<_>>(),
            "states": self.states.iter().map(|s| (&s.id, s.enabled, &s.value)).collect::<Vec<_>>(),
            "feature_segments": self.feature_segments,
            "segments": self.segments.iter().map(|s| (&s.id, &s.name, &s.rules)).collect::<Vec<_>>(),
            "identities": self.identities,
            "users": self.users.iter().map(|u| (&u.id, &u.email, &u.role, u.active)).collect::<Vec<_>>(),
        });
        let digest = Sha256::digest(serde_json::to_vec(&body).unwrap_or_default());
        format!("sha256:{}", hex::encode(digest))
    }
}
