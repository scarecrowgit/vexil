//! Writing a [`Plan`] into the Vexil database: `--mode fresh` and `--mode sync` (08 §1.7).
//!
//! Everything happens in one transaction. Revision bumps and NOTIFYs are done by the schema's
//! triggers. Every created/updated object gets an `import.*` audit event (actor kind `import`),
//! which is also how `sync` tells importer-owned objects from objects people changed in Vexil:
//! an object whose latest audit event is not by the importer is a **conflict** and is not
//! overwritten (unless `--on-conflict flagsmith`).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, PgPool, Row};

use crate::plan::{
    PEnvironment, PFeature, PIdentityOverride, PProject, PSegment, PSegmentOverride, PState, Plan,
};
use crate::source::Source;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// Empty Vexil database: insert everything with preserved ids.
    Fresh,
    /// Re-import onto an already imported database.
    Sync,
}

#[derive(Debug, Clone)]
pub struct ApplyOptions {
    pub mode: Mode,
    /// Overwrite objects changed in Vexil since the last import.
    pub on_conflict_flagsmith: bool,
    /// Hard-delete features that were removed in Flagsmith (instead of archiving them).
    pub delete_removed: bool,
    pub invites_out: Option<PathBuf>,
    /// Invite link = base + token, e.g. `https://flags-admin.example/invite/`.
    pub invite_base_url: String,
    pub invite_ttl: chrono::Duration,
    pub import_legacy_audit: bool,
}

impl Default for ApplyOptions {
    fn default() -> Self {
        Self {
            mode: Mode::Fresh,
            on_conflict_flagsmith: false,
            delete_removed: false,
            invites_out: None,
            invite_base_url: "/invite/".into(),
            invite_ttl: chrono::Duration::days(7),
            import_legacy_audit: true,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct Counts {
    pub created: usize,
    pub updated: usize,
    pub unchanged: usize,
    pub conflicts: usize,
    pub archived: usize,
    pub deleted: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct Conflict {
    pub object_type: String,
    pub object_id: i64,
    pub label: String,
    pub vexil: Value,
    pub flagsmith: Value,
}

#[derive(Debug, Clone, Serialize)]
pub struct InviteOut {
    pub email: String,
    pub name: String,
    pub org_role: String,
    #[serde(skip)]
    pub url: String,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct ApplyOutcome {
    pub counts: BTreeMap<String, Counts>,
    pub conflicts: Vec<Conflict>,
    pub invites: Vec<InviteOut>,
    pub legacy_audit_events: usize,
    pub warnings: Vec<String>,
}

impl ApplyOutcome {
    fn c(&mut self, ty: &str) -> &mut Counts {
        self.counts.entry(ty.to_string()).or_default()
    }
    pub fn total_changes(&self) -> usize {
        self.counts
            .values()
            .map(|c| c.created + c.updated + c.archived + c.deleted)
            .sum()
    }
}

const IMPORTER: &str = "system:importer";

#[allow(clippy::too_many_arguments)]
async fn audit(
    tx: &mut PgConnection,
    action: &str,
    object_type: &str,
    object_id: Option<i64>,
    label: &str,
    project_id: Option<i64>,
    environment_id: Option<i64>,
    feature_id: Option<i64>,
    before: Option<Value>,
    after: Option<Value>,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO audit_event (actor_kind, actor_label, action, object_type, object_id, object_label,
                                  project_id, environment_id, feature_id, before, after)
         VALUES ('import', $1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
    )
    .bind(IMPORTER)
    .bind(action)
    .bind(object_type)
    .bind(object_id)
    .bind(label)
    .bind(project_id)
    .bind(environment_id)
    .bind(feature_id)
    .bind(before)
    .bind(after)
    .execute(&mut *tx)
    .await
    .with_context(|| format!("audit {action} {object_type} {object_id:?}"))?;
    Ok(())
}

/// Latest non-legacy audit actor per object, and the set of objects the importer created.
struct Ownership {
    last_actor: HashMap<(String, i64), String>,
    imported: HashSet<(String, i64)>,
}

impl Ownership {
    async fn load(tx: &mut PgConnection) -> Result<Self> {
        let rows = sqlx::query(
            "SELECT DISTINCT ON (object_type, object_id) object_type, object_id, actor_kind
               FROM audit_event WHERE object_id IS NOT NULL AND action <> 'legacy.flagsmith'
              ORDER BY object_type, object_id, id DESC",
        )
        .fetch_all(&mut *tx)
        .await?;
        let last_actor = rows
            .iter()
            .map(|r| {
                (
                    (r.get::<String, _>(0), r.get::<i64, _>(1)),
                    r.get::<String, _>(2),
                )
            })
            .collect();
        let rows = sqlx::query("SELECT DISTINCT object_type, object_id FROM audit_event WHERE action = 'import.create' AND object_id IS NOT NULL")
            .fetch_all(&mut *tx)
            .await?;
        let imported = rows
            .iter()
            .map(|r| (r.get::<String, _>(0), r.get::<i64, _>(1)))
            .collect();
        Ok(Self {
            last_actor,
            imported,
        })
    }
    /// Not touched by a person or token since the importer wrote it.
    fn importer_owned(&self, ty: &str, id: i64) -> bool {
        self.last_actor
            .get(&(ty.to_string(), id))
            .is_none_or(|a| a == "import" || a == "system")
    }
    fn was_imported(&self, ty: &str, id: i64) -> bool {
        self.imported.contains(&(ty.to_string(), id))
    }
}

enum Decision {
    Create,
    Update,
    Unchanged,
    Conflict,
}

fn decide(
    own: &Ownership,
    force: bool,
    ty: &str,
    existing: Option<(i64, &Value)>,
    desired: &Value,
) -> Decision {
    match existing {
        None => Decision::Create,
        Some((_, e)) if e == desired => Decision::Unchanged,
        Some((id, _)) if force || own.importer_owned(ty, id) => Decision::Update,
        Some(_) => Decision::Conflict,
    }
}

pub async fn apply(
    pool: &PgPool,
    src: &Source,
    plan: &Plan,
    opts: &ApplyOptions,
) -> Result<ApplyOutcome> {
    let mut tx = pool.begin().await?;
    let out = apply_in(&mut tx, src, plan, opts).await?;
    tx.commit().await?;
    if let Some(path) = &opts.invites_out
        && !out.invites.is_empty()
    {
        write_invites(path, &out.invites)?;
    }
    Ok(out)
}

fn write_invites(path: &PathBuf, invites: &[InviteOut]) -> Result<()> {
    use std::io::Write;
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    let mut f = o
        .open(path)
        .with_context(|| format!("writing {}", path.display()))?;
    writeln!(f, "email,name,org_role,url")?;
    for i in invites {
        writeln!(
            f,
            "{},{},{},{}",
            csv(&i.email),
            csv(&i.name),
            i.org_role,
            i.url
        )?;
    }
    Ok(())
}

fn csv(s: &str) -> String {
    if s.contains([',', '"', '\n']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

async fn apply_in(
    tx: &mut PgConnection,
    src: &Source,
    plan: &Plan,
    opts: &ApplyOptions,
) -> Result<ApplyOutcome> {
    let mut out = ApplyOutcome {
        warnings: plan.warnings.clone(),
        ..Default::default()
    };
    let projects_now: i64 = sqlx::query("SELECT count(*) FROM project")
        .fetch_one(&mut *tx)
        .await?
        .get(0);
    if opts.mode == Mode::Fresh && projects_now > 0 {
        bail!(
            "--mode fresh needs an empty Vexil database ({projects_now} project(s) exist); use --mode sync"
        );
    }
    let force = opts.on_conflict_flagsmith;
    let own = Ownership::load(tx).await?;

    audit(
        tx,
        "import.run",
        "import",
        None,
        &format!("flagsmith organisation {} ({})", src.organisation.id, src.organisation.name),
        None,
        None,
        None,
        None,
        Some(json!({
            "mode": opts.mode,
            "source_fingerprint": src.fingerprint(),
            "schema_versions": src.schema_versions,
            "projects": plan.projects.len(), "environments": plan.environments.len(), "features": plan.features.len(),
            "feature_states": plan.states.len(), "segments": plan.segments.len(),
            "segment_overrides": plan.segment_overrides.len(), "identity_overrides": plan.identity_overrides.len(),
        })),
    )
    .await?;

    // ---- users (+ invites for users who do not exist yet)
    let mut user_map: HashMap<i64, i64> = HashMap::new();
    for u in &plan.users {
        let existing = sqlx::query("SELECT id, org_role FROM app_user WHERE email = $1")
            .bind(&u.email)
            .fetch_optional(&mut *tx)
            .await?;
        let id = match existing {
            Some(r) => {
                let id: i64 = r.get(0);
                let role: String = r.get(1);
                if u.org_role == "owner" && role != "owner" {
                    sqlx::query("UPDATE app_user SET org_role = 'owner', version = version + 1 WHERE id = $1").bind(id).execute(&mut *tx).await?;
                    audit(
                        tx,
                        "import.update",
                        "app_user",
                        Some(id),
                        &u.email,
                        None,
                        None,
                        None,
                        Some(json!({"org_role": role})),
                        Some(json!({"org_role": "owner"})),
                    )
                    .await?;
                }
                out.c("user").unchanged += 1;
                id
            }
            None => {
                let id: i64 = sqlx::query("INSERT INTO app_user (kind, email, name, org_role) VALUES ('human', $1, $2, $3) RETURNING id")
                    .bind(&u.email)
                    .bind(&u.name)
                    .bind(&u.org_role)
                    .fetch_one(&mut *tx)
                    .await?
                    .get(0);
                audit(
                    tx,
                    "import.create",
                    "app_user",
                    Some(id),
                    &u.email,
                    None,
                    None,
                    None,
                    None,
                    Some(json!({"email": u.email, "name": u.name, "org_role": u.org_role})),
                )
                .await?;
                // The invite carries the token; acceptance links it to this pre-created user by e-mail.
                let token = format!(
                    "{}{}",
                    uuid::Uuid::new_v4().simple(),
                    uuid::Uuid::new_v4().simple()
                );
                let hash = Sha256::digest(token.as_bytes()).to_vec();
                let invite_role = if u.org_role == "owner" {
                    "admin"
                } else {
                    u.org_role.as_str()
                };
                let inv: i64 = sqlx::query(
                    "INSERT INTO invite (token_hash, email, org_role, expires_at) VALUES ($1, $2, $3, now() + $4 * interval '1 second') RETURNING id",
                )
                .bind(hash)
                .bind(&u.email)
                .bind(invite_role)
                .bind(opts.invite_ttl.num_seconds() as f64)
                .fetch_one(&mut *tx)
                .await?
                .get(0);
                audit(
                    tx,
                    "invite.create",
                    "invite",
                    Some(inv),
                    &u.email,
                    None,
                    None,
                    None,
                    None,
                    Some(json!({"email": u.email, "org_role": invite_role})),
                )
                .await?;
                out.invites.push(InviteOut {
                    email: u.email.clone(),
                    name: u.name.clone(),
                    org_role: u.org_role.clone(),
                    url: format!("{}{}", opts.invite_base_url, token),
                });
                out.c("user").created += 1;
                id
            }
        };
        user_map.insert(u.flagsmith_id, id);
    }

    // ---- projects
    let existing: HashMap<i64, Value> = sqlx::query("SELECT id, name FROM project")
        .fetch_all(&mut *tx)
        .await?
        .iter()
        .map(|r| (r.get::<i64, _>(0), json!({ "name": r.get::<String, _>(1) })))
        .collect();
    for p in &plan.projects {
        let desired = json!({ "name": p.name });
        match decide(
            &own,
            force,
            "project",
            existing.get(&p.id).map(|v| (p.id, v)),
            &desired,
        ) {
            Decision::Create => {
                insert_project(tx, p).await?;
                audit(
                    tx,
                    "import.create",
                    "project",
                    Some(p.id),
                    &p.slug,
                    Some(p.id),
                    None,
                    None,
                    None,
                    Some(to_json(p)),
                )
                .await?;
                out.c("project").created += 1;
            }
            Decision::Update => {
                sqlx::query("UPDATE project SET name = $2, updated_at = now(), version = version + 1 WHERE id = $1").bind(p.id).bind(&p.name).execute(&mut *tx).await?;
                audit(
                    tx,
                    "import.update",
                    "project",
                    Some(p.id),
                    &p.slug,
                    Some(p.id),
                    None,
                    None,
                    existing.get(&p.id).cloned(),
                    Some(desired),
                )
                .await?;
                out.c("project").updated += 1;
            }
            Decision::Unchanged => out.c("project").unchanged += 1,
            Decision::Conflict => conflict(
                &mut out,
                "project",
                p.id,
                &p.slug,
                &existing[&p.id],
                &desired,
            ),
        }
    }
    let plan_projects: HashSet<i64> = plan.projects.iter().map(|p| p.id).collect();
    for id in existing
        .keys()
        .filter(|id| !plan_projects.contains(id) && own.was_imported("project", **id))
    {
        out.warnings.push(format!(
            "project {id} was imported earlier but is gone from Flagsmith; left as is"
        ));
    }

    // ---- environments (slug and `protected` belong to Vexil after the first import)
    let existing: HashMap<i64, Value> = sqlx::query("SELECT id, name, client_key, encode(server_key_hash, 'hex') FROM environment")
        .fetch_all(&mut *tx)
        .await?
        .iter()
        .map(|r| {
            (r.get::<i64, _>(0), json!({ "name": r.get::<String, _>(1), "client_key": r.get::<String, _>(2), "server_key": r.get::<Option<String>, _>(3) }))
        })
        .collect();
    for e in &plan.environments {
        let desired = json!({ "name": e.name, "client_key": e.client_key, "server_key": e.server_key_hash.as_ref().map(hex::encode) });
        let label = env_label(plan, e.id);
        match decide(
            &own,
            force,
            "environment",
            existing.get(&e.id).map(|v| (e.id, v)),
            &desired,
        ) {
            Decision::Create => {
                insert_environment(tx, e).await?;
                audit(
                    tx,
                    "import.create",
                    "environment",
                    Some(e.id),
                    &label,
                    Some(e.project_id),
                    Some(e.id),
                    None,
                    None,
                    Some(to_json(e)),
                )
                .await?;
                out.c("environment").created += 1;
            }
            Decision::Update => {
                sqlx::query(
                    "UPDATE environment SET name = $2, client_key = $3, server_key_hash = $4, server_key_prefix = $5,
                            updated_at = now(), version = version + 1 WHERE id = $1",
                )
                .bind(e.id)
                .bind(&e.name)
                .bind(&e.client_key)
                .bind(&e.server_key_hash)
                .bind(&e.server_key_prefix)
                .execute(&mut *tx)
                .await?;
                audit(
                    tx,
                    "import.update",
                    "environment",
                    Some(e.id),
                    &label,
                    Some(e.project_id),
                    Some(e.id),
                    None,
                    existing.get(&e.id).cloned(),
                    Some(desired),
                )
                .await?;
                out.c("environment").updated += 1;
            }
            Decision::Unchanged => out.c("environment").unchanged += 1,
            Decision::Conflict => conflict(
                &mut out,
                "environment",
                e.id,
                &label,
                &existing[&e.id],
                &desired,
            ),
        }
    }

    // ---- features
    let existing_rows = sqlx::query("SELECT id, project_id, name, legacy_name, description, value_kind, archived_at IS NOT NULL FROM feature")
        .fetch_all(&mut *tx)
        .await?;
    let existing: HashMap<i64, Value> = existing_rows
        .iter()
        .map(|r| {
            (
                r.get::<i64, _>(0),
                json!({ "project_id": r.get::<i64, _>(1), "name": r.get::<String, _>(2), "legacy_name": r.get::<bool, _>(3),
                        "description": r.get::<String, _>(4), "value_kind": r.get::<String, _>(5), "archived": r.get::<bool, _>(6) }),
            )
        })
        .collect();
    let feature_cmp = |f: &PFeature| {
        json!({ "project_id": f.project_id, "name": f.name, "legacy_name": f.legacy_name, "description": f.description,
                "value_kind": f.value_kind, "archived": f.archived })
    };
    for f in &plan.features {
        let desired = feature_cmp(f);
        let label = feature_label(plan, f.id);
        if let Some(e) = existing.get(&f.id)
            && e["project_id"] != desired["project_id"]
        {
            bail!(
                "feature id {} is used in Vexil by another project's feature {:?}: id collision, cannot preserve ids",
                f.id,
                e["name"]
            );
        }
        match decide(
            &own,
            force,
            "feature",
            existing.get(&f.id).map(|v| (f.id, v)),
            &desired,
        ) {
            Decision::Create => {
                insert_feature(tx, f).await?;
                audit(
                    tx,
                    "import.create",
                    "feature",
                    Some(f.id),
                    &label,
                    Some(f.project_id),
                    None,
                    Some(f.id),
                    None,
                    Some(to_json(f)),
                )
                .await?;
                out.c("feature").created += 1;
            }
            Decision::Update => {
                sqlx::query(
                    "UPDATE feature SET name = $2, legacy_name = $3, description = $4, value_kind = $5,
                            archived_at = CASE WHEN $6 THEN coalesce(archived_at, now()) END,
                            updated_at = now(), version = version + 1 WHERE id = $1",
                )
                .bind(f.id)
                .bind(&f.name)
                .bind(f.legacy_name)
                .bind(&f.description)
                .bind(&f.value_kind)
                .bind(f.archived)
                .execute(&mut *tx)
                .await?;
                audit(
                    tx,
                    "import.update",
                    "feature",
                    Some(f.id),
                    &label,
                    Some(f.project_id),
                    None,
                    Some(f.id),
                    existing.get(&f.id).cloned(),
                    Some(desired),
                )
                .await?;
                out.c("feature").updated += 1;
            }
            Decision::Unchanged => out.c("feature").unchanged += 1,
            Decision::Conflict => conflict(
                &mut out,
                "feature",
                f.id,
                &label,
                &existing[&f.id],
                &desired,
            ),
        }
    }
    // Features removed from Flagsmith (or skipped now): archive, or delete with --delete-removed.
    let plan_features: HashSet<i64> = plan.features.iter().map(|f| f.id).collect();
    for r in &existing_rows {
        let id: i64 = r.get(0);
        if plan_features.contains(&id) || !own.was_imported("feature", id) {
            continue;
        }
        let name: String = r.get(2);
        let project_id: i64 = r.get(1);
        if opts.delete_removed {
            sqlx::query("DELETE FROM feature WHERE id = $1")
                .bind(id)
                .execute(&mut *tx)
                .await?;
            audit(
                tx,
                "import.delete",
                "feature",
                Some(id),
                &name,
                Some(project_id),
                None,
                Some(id),
                existing.get(&id).cloned(),
                None,
            )
            .await?;
            out.c("feature").deleted += 1;
        } else if !r.get::<bool, _>(6) {
            sqlx::query("UPDATE feature SET archived_at = now(), updated_at = now(), version = version + 1 WHERE id = $1").bind(id).execute(&mut *tx).await?;
            audit(
                tx,
                "import.archive",
                "feature",
                Some(id),
                &name,
                Some(project_id),
                None,
                Some(id),
                existing.get(&id).cloned(),
                Some(json!({"archived": true})),
            )
            .await?;
            out.c("feature").archived += 1;
        }
    }

    // ---- feature owners (added, never removed)
    for (fid, uid) in &plan.owners {
        let (Some(vu), true) = (user_map.get(uid), plan_features.contains(fid)) else {
            continue;
        };
        let r = sqlx::query("INSERT INTO feature_owner (feature_id, user_id) VALUES ($1, $2) ON CONFLICT DO NOTHING")
            .bind(fid)
            .bind(vu)
            .execute(&mut *tx)
            .await?;
        if r.rows_affected() > 0 {
            out.c("feature_owner").created += 1;
        }
    }

    // ---- segments
    let existing_rows = sqlx::query("SELECT id, project_id, name, description, rules FROM segment")
        .fetch_all(&mut *tx)
        .await?;
    let existing: HashMap<i64, Value> = existing_rows
        .iter()
        .map(|r| {
            (
                r.get::<i64, _>(0),
                json!({ "project_id": r.get::<i64, _>(1), "name": r.get::<String, _>(2), "description": r.get::<String, _>(3), "rules": r.get::<Value, _>(4) }),
            )
        })
        .collect();
    for s in &plan.segments {
        let desired = json!({ "project_id": s.project_id, "name": s.name, "description": s.description, "rules": s.rules });
        if let Some(e) = existing.get(&s.id)
            && e["project_id"] != desired["project_id"]
        {
            bail!(
                "segment id {} is used in Vexil by another project's segment: id collision",
                s.id
            );
        }
        match decide(
            &own,
            force,
            "segment",
            existing.get(&s.id).map(|v| (s.id, v)),
            &desired,
        ) {
            Decision::Create => {
                insert_segment(tx, s).await?;
                audit(
                    tx,
                    "import.create",
                    "segment",
                    Some(s.id),
                    &s.name,
                    Some(s.project_id),
                    None,
                    None,
                    None,
                    Some(to_json(s)),
                )
                .await?;
                out.c("segment").created += 1;
            }
            Decision::Update => {
                sqlx::query("UPDATE segment SET name = $2, description = $3, rules = $4, updated_at = now(), version = version + 1 WHERE id = $1")
                    .bind(s.id)
                    .bind(&s.name)
                    .bind(&s.description)
                    .bind(&s.rules)
                    .execute(&mut *tx)
                    .await?;
                audit(
                    tx,
                    "import.update",
                    "segment",
                    Some(s.id),
                    &s.name,
                    Some(s.project_id),
                    None,
                    None,
                    existing.get(&s.id).cloned(),
                    Some(desired),
                )
                .await?;
                out.c("segment").updated += 1;
            }
            Decision::Unchanged => out.c("segment").unchanged += 1,
            Decision::Conflict => conflict(
                &mut out,
                "segment",
                s.id,
                &s.name,
                &existing[&s.id],
                &desired,
            ),
        }
    }

    // ---- feature states, keyed by (feature, environment): Flagsmith makes a new row per version.
    let existing_rows =
        sqlx::query("SELECT id, feature_id, environment_id, enabled, value FROM feature_state")
            .fetch_all(&mut *tx)
            .await?;
    let existing: HashMap<(i64, i64), (i64, Value)> = existing_rows
        .iter()
        .map(|r| {
            ((r.get::<i64, _>(1), r.get::<i64, _>(2)), (r.get::<i64, _>(0), json!({ "enabled": r.get::<bool, _>(3), "value": r.get::<Option<Value>, _>(4) })))
        })
        .collect();
    let existing_ids: HashSet<i64> = existing_rows.iter().map(|r| r.get::<i64, _>(0)).collect();
    let mut deferred_states: Vec<&PState> = Vec::new();
    for s in &plan.states {
        let desired = json!({ "enabled": s.enabled, "value": s.value });
        let key = (s.feature_id, s.environment_id);
        let label = format!(
            "{}/{}",
            env_label(plan, s.environment_id),
            feature_label(plan, s.feature_id)
        );
        let ex = existing.get(&key).map(|(id, v)| (*id, v));
        match decide(&own, force, "feature_state", ex, &desired) {
            Decision::Create => {
                if existing_ids.contains(&s.id) {
                    deferred_states.push(s); // id taken: insert with a fresh id after the sequence restart
                    continue;
                }
                insert_state(tx, s, Some(s.id)).await?;
                audit(
                    tx,
                    "import.create",
                    "feature_state",
                    Some(s.id),
                    &label,
                    Some(s.project_id),
                    Some(s.environment_id),
                    Some(s.feature_id),
                    None,
                    Some(desired),
                )
                .await?;
                out.c("feature_state").created += 1;
            }
            Decision::Update => {
                let (id, before) = &existing[&key];
                sqlx::query("UPDATE feature_state SET enabled = $2, value = $3, updated_at = now(), updated_by_user = NULL, updated_by_token = NULL, version = version + 1 WHERE id = $1")
                    .bind(id)
                    .bind(s.enabled)
                    .bind(&s.value)
                    .execute(&mut *tx)
                    .await?;
                audit(
                    tx,
                    "import.update",
                    "feature_state",
                    Some(*id),
                    &label,
                    Some(s.project_id),
                    Some(s.environment_id),
                    Some(s.feature_id),
                    Some(before.clone()),
                    Some(desired),
                )
                .await?;
                out.c("feature_state").updated += 1;
            }
            Decision::Unchanged => out.c("feature_state").unchanged += 1,
            Decision::Conflict => {
                let (id, before) = &existing[&key];
                conflict(&mut out, "feature_state", *id, &label, before, &desired)
            }
        }
    }

    // ---- segment overrides, keyed by (feature, environment, segment); id = Flagsmith feature segment id
    let existing_rows = sqlx::query("SELECT id, feature_id, environment_id, segment_id, priority, enabled, value FROM segment_override").fetch_all(&mut *tx).await?;
    let so_cmp = |priority: i32, enabled: bool, value: &Option<Value>| json!({ "priority": priority, "enabled": enabled, "value": value });
    let existing: HashMap<(i64, i64, i64), (i64, Value)> = existing_rows
        .iter()
        .map(|r| {
            (
                (r.get::<i64, _>(1), r.get::<i64, _>(2), r.get::<i64, _>(3)),
                (
                    r.get::<i64, _>(0),
                    so_cmp(r.get(4), r.get(5), &r.get::<Option<Value>, _>(6)),
                ),
            )
        })
        .collect();
    let existing_ids: HashSet<i64> = existing_rows.iter().map(|r| r.get::<i64, _>(0)).collect();
    let mut desired_keys = HashSet::new();
    let mut deferred_so: Vec<&PSegmentOverride> = Vec::new();
    for o in &plan.segment_overrides {
        let key = (o.feature_id, o.environment_id, o.segment_id);
        desired_keys.insert(key);
        let desired = so_cmp(o.priority, o.enabled, &o.value);
        let label = format!(
            "{}/{}@{}",
            env_label(plan, o.environment_id),
            feature_label(plan, o.feature_id),
            segment_label(plan, o.segment_id)
        );
        let ex = existing.get(&key).map(|(id, v)| (*id, v));
        match decide(&own, force, "segment_override", ex, &desired) {
            Decision::Create => {
                if existing_ids.contains(&o.id) {
                    deferred_so.push(o);
                    continue;
                }
                insert_segment_override(tx, o, Some(o.id)).await?;
                audit(
                    tx,
                    "import.create",
                    "segment_override",
                    Some(o.id),
                    &label,
                    Some(o.project_id),
                    Some(o.environment_id),
                    Some(o.feature_id),
                    None,
                    Some(desired),
                )
                .await?;
                out.c("segment_override").created += 1;
            }
            Decision::Update => {
                let (id, before) = &existing[&key];
                sqlx::query("UPDATE segment_override SET priority = $2, enabled = $3, value = $4, updated_at = now(), version = version + 1 WHERE id = $1")
                    .bind(id)
                    .bind(o.priority)
                    .bind(o.enabled)
                    .bind(&o.value)
                    .execute(&mut *tx)
                    .await?;
                audit(
                    tx,
                    "import.update",
                    "segment_override",
                    Some(*id),
                    &label,
                    Some(o.project_id),
                    Some(o.environment_id),
                    Some(o.feature_id),
                    Some(before.clone()),
                    Some(desired),
                )
                .await?;
                out.c("segment_override").updated += 1;
            }
            Decision::Unchanged => out.c("segment_override").unchanged += 1,
            Decision::Conflict => {
                let (id, before) = &existing[&key];
                conflict(&mut out, "segment_override", *id, &label, before, &desired)
            }
        }
    }
    for r in &existing_rows {
        let (id, key): (i64, (i64, i64, i64)) = (r.get(0), (r.get(1), r.get(2), r.get(3)));
        if desired_keys.contains(&key)
            || !own.was_imported("segment_override", id)
            || !plan_features.contains(&key.0)
        {
            continue;
        }
        if force || own.importer_owned("segment_override", id) {
            sqlx::query("DELETE FROM segment_override WHERE id = $1")
                .bind(id)
                .execute(&mut *tx)
                .await?;
            audit(
                tx,
                "import.delete",
                "segment_override",
                Some(id),
                &format!("segment_override {id}"),
                None,
                Some(key.1),
                Some(key.0),
                Some(existing[&key].1.clone()),
                None,
            )
            .await?;
            out.c("segment_override").deleted += 1;
        } else {
            conflict(
                &mut out,
                "segment_override",
                id,
                &format!("segment_override {id} (removed in Flagsmith)"),
                &existing[&key].1,
                &Value::Null,
            );
        }
    }
    // Segments removed from Flagsmith: delete when unused and untouched.
    let plan_segments: HashSet<i64> = plan.segments.iter().map(|s| s.id).collect();
    let seg_rows = sqlx::query("SELECT s.id, s.name, EXISTS (SELECT 1 FROM segment_override o WHERE o.segment_id = s.id) FROM segment s").fetch_all(&mut *tx).await?;
    for r in &seg_rows {
        let id: i64 = r.get(0);
        if plan_segments.contains(&id) || !own.was_imported("segment", id) {
            continue;
        }
        let name: String = r.get(1);
        if !r.get::<bool, _>(2) && (force || own.importer_owned("segment", id)) {
            sqlx::query("DELETE FROM segment WHERE id = $1")
                .bind(id)
                .execute(&mut *tx)
                .await?;
            audit(
                tx,
                "import.delete",
                "segment",
                Some(id),
                &name,
                None,
                None,
                None,
                None,
                None,
            )
            .await?;
            out.c("segment").deleted += 1;
        } else {
            out.warnings.push(format!("segment {name} ({id}) was removed in Flagsmith but is used or changed in Vexil; left as is"));
        }
    }

    // ---- identity overrides, keyed by (feature, environment, identifier)
    let existing_rows = sqlx::query("SELECT id, feature_id, environment_id, identifier, enabled, value, expires_at FROM identity_override").fetch_all(&mut *tx).await?;
    let io_cmp =
        |enabled: bool, value: &Option<Value>| json!({ "enabled": enabled, "value": value });
    let existing: HashMap<(i64, i64, String), (i64, Value)> = existing_rows
        .iter()
        .map(|r| {
            (
                (
                    r.get::<i64, _>(1),
                    r.get::<i64, _>(2),
                    r.get::<String, _>(3),
                ),
                (
                    r.get::<i64, _>(0),
                    io_cmp(r.get(4), &r.get::<Option<Value>, _>(5)),
                ),
            )
        })
        .collect();
    let existing_ids: HashSet<i64> = existing_rows.iter().map(|r| r.get::<i64, _>(0)).collect();
    let mut desired_keys = HashSet::new();
    let mut deferred_io: Vec<&PIdentityOverride> = Vec::new();
    for o in &plan.identity_overrides {
        let key = (o.feature_id, o.environment_id, o.identifier.clone());
        desired_keys.insert(key.clone());
        let desired = io_cmp(o.enabled, &o.value);
        let label = format!(
            "{}/{}#{}",
            env_label(plan, o.environment_id),
            feature_label(plan, o.feature_id),
            o.identifier
        );
        let ex = existing.get(&key).map(|(id, v)| (*id, v));
        match decide(&own, force, "identity_override", ex, &desired) {
            Decision::Create => {
                if existing_ids.contains(&o.id) {
                    deferred_io.push(o);
                    continue;
                }
                insert_identity_override(tx, o, Some(o.id)).await?;
                audit(
                    tx,
                    "import.create",
                    "identity_override",
                    Some(o.id),
                    &label,
                    Some(o.project_id),
                    Some(o.environment_id),
                    Some(o.feature_id),
                    None,
                    Some(to_json(o)),
                )
                .await?;
                out.c("identity_override").created += 1;
            }
            Decision::Update => {
                let (id, before) = &existing[&key];
                sqlx::query("UPDATE identity_override SET enabled = $2, value = $3, updated_at = now(), version = version + 1 WHERE id = $1")
                    .bind(id)
                    .bind(o.enabled)
                    .bind(&o.value)
                    .execute(&mut *tx)
                    .await?;
                audit(
                    tx,
                    "import.update",
                    "identity_override",
                    Some(*id),
                    &label,
                    Some(o.project_id),
                    Some(o.environment_id),
                    Some(o.feature_id),
                    Some(before.clone()),
                    Some(desired),
                )
                .await?;
                out.c("identity_override").updated += 1;
            }
            Decision::Unchanged => out.c("identity_override").unchanged += 1,
            Decision::Conflict => {
                let (id, before) = &existing[&key];
                conflict(&mut out, "identity_override", *id, &label, before, &desired)
            }
        }
    }
    for r in &existing_rows {
        let id: i64 = r.get(0);
        let key: (i64, i64, String) = (r.get(1), r.get(2), r.get(3));
        if desired_keys.contains(&key)
            || !own.was_imported("identity_override", id)
            || !plan_features.contains(&key.0)
        {
            continue;
        }
        if force || own.importer_owned("identity_override", id) {
            sqlx::query("DELETE FROM identity_override WHERE id = $1")
                .bind(id)
                .execute(&mut *tx)
                .await?;
            audit(
                tx,
                "import.delete",
                "identity_override",
                Some(id),
                &key.2,
                None,
                Some(key.1),
                Some(key.0),
                Some(existing[&key].1.clone()),
                None,
            )
            .await?;
            out.c("identity_override").deleted += 1;
        } else {
            conflict(
                &mut out,
                "identity_override",
                id,
                &format!("{} (removed in Flagsmith)", key.2),
                &existing[&key].1,
                &Value::Null,
            );
        }
    }

    // ---- sequences above every preserved id, then rows that need fresh ids
    for table in SEQUENCES {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT setval(pg_get_serial_sequence('{table}', 'id'), coalesce(max(id), 0) + 1, false) FROM {table}"
        )))
        .execute(&mut *tx)
        .await
        .with_context(|| format!("restarting the id sequence of {table}"))?;
    }
    for (project_id, feature_id, environment_id) in &plan.missing_states {
        let present: bool = sqlx::query("SELECT EXISTS (SELECT 1 FROM feature_state WHERE feature_id = $1 AND environment_id = $2)")
            .bind(feature_id)
            .bind(environment_id)
            .fetch_one(&mut *tx)
            .await?
            .get(0);
        if present {
            continue;
        }
        let s = PState {
            id: 0,
            project_id: *project_id,
            feature_id: *feature_id,
            environment_id: *environment_id,
            enabled: false,
            value: None,
            updated_at: None,
        };
        let id = insert_state(tx, &s, None).await?;
        audit(
            tx,
            "import.create",
            "feature_state",
            Some(id),
            &format!(
                "{}/{}",
                env_label(plan, *environment_id),
                feature_label(plan, *feature_id)
            ),
            Some(*project_id),
            Some(*environment_id),
            Some(*feature_id),
            None,
            Some(json!({"enabled": false, "value": null})),
        )
        .await?;
        out.c("feature_state").created += 1;
    }
    for s in deferred_states {
        let id = insert_state(tx, s, None).await?;
        out.warnings.push(format!(
            "feature state {} imported as id {id} (id already used in Vexil)",
            s.id
        ));
        audit(
            tx,
            "import.create",
            "feature_state",
            Some(id),
            "feature_state",
            Some(s.project_id),
            Some(s.environment_id),
            Some(s.feature_id),
            None,
            Some(json!({"enabled": s.enabled, "value": s.value})),
        )
        .await?;
        out.c("feature_state").created += 1;
    }
    for o in deferred_so {
        let id = insert_segment_override(tx, o, None).await?;
        out.warnings.push(format!(
            "segment override {} imported as id {id} (id already used in Vexil)",
            o.id
        ));
        audit(
            tx,
            "import.create",
            "segment_override",
            Some(id),
            "segment_override",
            Some(o.project_id),
            Some(o.environment_id),
            Some(o.feature_id),
            None,
            Some(to_json(o)),
        )
        .await?;
        out.c("segment_override").created += 1;
    }
    for o in deferred_io {
        let id = insert_identity_override(tx, o, None).await?;
        out.warnings.push(format!(
            "identity override {} imported as id {id} (id already used in Vexil)",
            o.id
        ));
        audit(
            tx,
            "import.create",
            "identity_override",
            Some(id),
            &o.identifier,
            Some(o.project_id),
            Some(o.environment_id),
            Some(o.feature_id),
            None,
            Some(to_json(o)),
        )
        .await?;
        out.c("identity_override").created += 1;
    }

    // ---- legacy audit log (once: only events newer than the last imported one)
    if opts.import_legacy_audit {
        out.legacy_audit_events = import_legacy_audit(tx, src, &user_map, &plan_projects).await?;
    }
    Ok(out)
}

const SEQUENCES: &[&str] = &[
    "project",
    "environment",
    "feature",
    "feature_state",
    "segment",
    "segment_override",
    "identity_override",
];

async fn import_legacy_audit(
    tx: &mut PgConnection,
    src: &Source,
    user_map: &HashMap<i64, i64>,
    projects: &HashSet<i64>,
) -> Result<usize> {
    let done: Option<i64> = sqlx::query("SELECT max((after->'flagsmith'->>'id')::bigint) FROM audit_event WHERE action = 'legacy.flagsmith'")
        .fetch_one(&mut *tx)
        .await?
        .get(0);
    let done = done.unwrap_or(0);
    let emails: HashMap<i64, &str> = src.users.iter().map(|u| (u.id, u.email.as_str())).collect();
    let keys: HashMap<&str, &str> = src
        .master_keys
        .iter()
        .map(|k| (k.id.as_str(), k.name.as_str()))
        .collect();
    let mut n = 0;
    for a in src.audit.iter().filter(|a| a.id > done) {
        let (actor_user, label) = match (a.author_id, &a.master_api_key_id) {
            (Some(uid), _) => (
                user_map.get(&uid).copied(),
                format!(
                    "legacy: {}",
                    emails.get(&uid).copied().unwrap_or("unknown user")
                ),
            ),
            (None, Some(k)) => (
                None,
                format!(
                    "legacy-api-key:{}",
                    keys.get(k.as_str()).copied().unwrap_or(k.as_str())
                ),
            ),
            _ => (None, "legacy-system".to_string()),
        };
        let object_type = a
            .related_object_type
            .as_deref()
            .unwrap_or("unknown")
            .to_lowercase();
        let project_id = a.project_id.filter(|p| projects.contains(p));
        let feature_id = if object_type == "feature" {
            a.related_object_id
        } else {
            None
        };
        sqlx::query(
            "INSERT INTO audit_event (occurred_at, actor_kind, actor_user_id, actor_label, action, object_type, object_id,
                                      object_label, project_id, environment_id, feature_id, after, comment)
             VALUES ($1, 'import', $2, $3, 'legacy.flagsmith', $4, $5, $6, $7, $8, $9, $10, $11)",
        )
        .bind(a.created_at)
        .bind(actor_user)
        .bind(&label)
        .bind(&object_type)
        .bind(a.related_object_id)
        .bind(a.log.chars().take(200).collect::<String>())
        .bind(project_id)
        .bind(a.environment_id)
        .bind(feature_id)
        .bind(json!({ "flagsmith": { "id": a.id, "related_object_type": a.related_object_type, "related_object_id": a.related_object_id,
                                      "master_api_key_id": a.master_api_key_id, "author_id": a.author_id } }))
        .bind(a.log.chars().take(4000).collect::<String>())
        .execute(&mut *tx)
        .await?;
        n += 1;
    }
    Ok(n)
}

fn conflict(
    out: &mut ApplyOutcome,
    ty: &str,
    id: i64,
    label: &str,
    vexil: &Value,
    flagsmith: &Value,
) {
    out.c(ty).conflicts += 1;
    out.conflicts.push(Conflict {
        object_type: ty.into(),
        object_id: id,
        label: label.into(),
        vexil: vexil.clone(),
        flagsmith: flagsmith.clone(),
    });
}

fn to_json<T: Serialize>(t: &T) -> Value {
    serde_json::to_value(t).unwrap_or(Value::Null)
}

fn env_label(plan: &Plan, env_id: i64) -> String {
    let Some(e) = plan.environments.iter().find(|e| e.id == env_id) else {
        return env_id.to_string();
    };
    let p = plan
        .projects
        .iter()
        .find(|p| p.id == e.project_id)
        .map(|p| p.slug.as_str())
        .unwrap_or("?");
    format!("{p}/{}", e.slug)
}
fn feature_label(plan: &Plan, id: i64) -> String {
    plan.features
        .iter()
        .find(|f| f.id == id)
        .map(|f| f.name.clone())
        .unwrap_or_else(|| id.to_string())
}
fn segment_label(plan: &Plan, id: i64) -> String {
    plan.segments
        .iter()
        .find(|s| s.id == id)
        .map(|s| s.name.clone())
        .unwrap_or_else(|| id.to_string())
}

fn ts(t: Option<DateTime<Utc>>) -> DateTime<Utc> {
    t.unwrap_or_else(Utc::now)
}

async fn insert_project(tx: &mut PgConnection, p: &PProject) -> Result<()> {
    sqlx::query("INSERT INTO project (id, slug, name, created_at) VALUES ($1, $2, $3, $4)")
        .bind(p.id)
        .bind(&p.slug)
        .bind(&p.name)
        .bind(ts(p.created_at))
        .execute(&mut *tx)
        .await
        .with_context(|| format!("inserting project {}", p.slug))?;
    Ok(())
}

async fn insert_environment(tx: &mut PgConnection, e: &PEnvironment) -> Result<()> {
    sqlx::query(
        "INSERT INTO environment (id, project_id, slug, name, description, client_key, server_key_hash, server_key_prefix,
                                  protected, sort_order, created_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)",
    )
    .bind(e.id)
    .bind(e.project_id)
    .bind(&e.slug)
    .bind(&e.name)
    .bind(&e.description)
    .bind(&e.client_key)
    .bind(&e.server_key_hash)
    .bind(&e.server_key_prefix)
    .bind(e.protected)
    .bind(e.sort_order)
    .bind(ts(e.created_at))
    .execute(&mut *tx)
    .await
    .with_context(|| format!("inserting environment {}", e.slug))?;
    Ok(())
}

async fn insert_feature(tx: &mut PgConnection, f: &PFeature) -> Result<()> {
    sqlx::query(
        "INSERT INTO feature (id, project_id, name, legacy_name, description, value_kind, archived_at, created_at)
         VALUES ($1, $2, $3, $4, $5, $6, CASE WHEN $7 THEN now() END, $8)",
    )
    .bind(f.id)
    .bind(f.project_id)
    .bind(&f.name)
    .bind(f.legacy_name)
    .bind(&f.description)
    .bind(&f.value_kind)
    .bind(f.archived)
    .bind(ts(f.created_at))
    .execute(&mut *tx)
    .await
    .with_context(|| format!("inserting feature {:?}", f.name))?;
    Ok(())
}

async fn insert_segment(tx: &mut PgConnection, s: &PSegment) -> Result<()> {
    sqlx::query("INSERT INTO segment (id, project_id, name, description, rules, created_at) VALUES ($1, $2, $3, $4, $5, $6)")
        .bind(s.id)
        .bind(s.project_id)
        .bind(&s.name)
        .bind(&s.description)
        .bind(&s.rules)
        .bind(ts(s.created_at))
        .execute(&mut *tx)
        .await
        .with_context(|| format!("inserting segment {:?}", s.name))?;
    Ok(())
}

async fn insert_state(tx: &mut PgConnection, s: &PState, id: Option<i64>) -> Result<i64> {
    let r = sqlx::query(
        "INSERT INTO feature_state (id, project_id, feature_id, environment_id, enabled, value, updated_at)
         VALUES (coalesce($1, nextval(pg_get_serial_sequence('feature_state', 'id'))), $2, $3, $4, $5, $6, $7) RETURNING id",
    )
    .bind(id)
    .bind(s.project_id)
    .bind(s.feature_id)
    .bind(s.environment_id)
    .bind(s.enabled)
    .bind(&s.value)
    .bind(ts(s.updated_at))
    .fetch_one(&mut *tx)
    .await
    .with_context(|| format!("inserting feature state {}", s.id))?;
    Ok(r.get(0))
}

async fn insert_segment_override(
    tx: &mut PgConnection,
    o: &PSegmentOverride,
    id: Option<i64>,
) -> Result<i64> {
    let r = sqlx::query(
        "INSERT INTO segment_override (id, project_id, feature_id, environment_id, segment_id, enabled, value, priority)
         VALUES (coalesce($1, nextval(pg_get_serial_sequence('segment_override', 'id'))), $2, $3, $4, $5, $6, $7, $8) RETURNING id",
    )
    .bind(id)
    .bind(o.project_id)
    .bind(o.feature_id)
    .bind(o.environment_id)
    .bind(o.segment_id)
    .bind(o.enabled)
    .bind(&o.value)
    .bind(o.priority)
    .fetch_one(&mut *tx)
    .await
    .with_context(|| format!("inserting segment override {}", o.id))?;
    Ok(r.get(0))
}

async fn insert_identity_override(
    tx: &mut PgConnection,
    o: &PIdentityOverride,
    id: Option<i64>,
) -> Result<i64> {
    let r = sqlx::query(
        "INSERT INTO identity_override (id, project_id, feature_id, environment_id, identifier, enabled, value, comment, expires_at)
         VALUES (coalesce($1, nextval(pg_get_serial_sequence('identity_override', 'id'))), $2, $3, $4, $5, $6, $7, 'imported from Flagsmith', $8)
         RETURNING id",
    )
    .bind(id)
    .bind(o.project_id)
    .bind(o.feature_id)
    .bind(o.environment_id)
    .bind(&o.identifier)
    .bind(o.enabled)
    .bind(&o.value)
    .bind(o.expires_at)
    .fetch_one(&mut *tx)
    .await
    .with_context(|| format!("inserting identity override {}", o.id))?;
    Ok(r.get(0))
}
