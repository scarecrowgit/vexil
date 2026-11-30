//! `vexil-import`: the Flagsmith importer and the shadow-diff tool (docs/design/08-migration.md).
//!
//! * [`import_flagsmith`] reads a Flagsmith Postgres database, writes `import-decisions.yaml`,
//!   and (once every decision is made) applies the configuration to a Vexil database in one
//!   transaction, preserving ids and client keys.
//! * [`shadow`] sends the same requests to Flagsmith and to Vexil and diffs the answers.
//! * [`cli`] has the clap argument structs the `vexil` binary mounts as subcommands.

pub mod apply;
pub mod cli;
pub mod decisions;
pub mod names;
pub mod plan;
pub mod shadow;
pub mod source;

use std::collections::BTreeMap;
use std::path::PathBuf;

use anyhow::{Context, Result};
use chrono::Utc;
use serde::Serialize;
use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;

pub use apply::{ApplyOptions, ApplyOutcome, Mode};
pub use decisions::Decisions;
pub use shadow::{ShadowOptions, ShadowReport, shadow};

#[derive(Debug, Clone)]
pub struct ImportOptions {
    /// Flagsmith Postgres URL (read-only access is enough).
    pub source_url: String,
    pub decisions: PathBuf,
    pub dry_run: bool,
    pub mode: Mode,
    pub organisation: Option<i64>,
    /// Project names or ids; empty = all projects of the organisation.
    pub projects: Vec<String>,
    /// Where to write `import-report.json` (optional).
    pub report: Option<PathBuf>,
    pub apply: ApplyOptions,
}

impl ImportOptions {
    pub fn new(source_url: impl Into<String>, decisions: impl Into<PathBuf>) -> Self {
        Self {
            source_url: source_url.into(),
            decisions: decisions.into(),
            dry_run: false,
            mode: Mode::Fresh,
            organisation: None,
            projects: Vec::new(),
            report: None,
            apply: ApplyOptions::default(),
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ImportStatus {
    DryRun,
    /// Decisions are open; nothing was written.
    Blocked,
    Applied,
}

#[derive(Debug, Clone, Serialize)]
pub struct ImportReport {
    pub status: ImportStatus,
    pub mode: Mode,
    pub source_fingerprint: String,
    pub source_changed_since_decisions: bool,
    pub schema_versions: BTreeMap<String, String>,
    pub organisation: source::FsOrganisation,
    pub plan: PlanSummary,
    pub open_decisions: Vec<String>,
    pub skipped: Vec<plan::Skipped>,
    pub renamed: Vec<(i64, String, String)>,
    pub legacy_names: Vec<(i64, String)>,
    pub warnings: Vec<String>,
    pub outcome: Option<ApplyOutcome>,
    pub not_imported: source::NotImportedCounts,
    pub master_keys: Vec<source::FsMasterKey>,
    /// Trait key used in a segment → identities that have it stored in Flagsmith (08 §1.6).
    pub stored_trait_keys: BTreeMap<String, i64>,
    /// Flagsmith project defaults for new environments, kept for reference only.
    pub feature_defaults: Vec<FeatureDefault>,
}

#[derive(Debug, Clone, Serialize)]
pub struct FeatureDefault {
    pub feature_id: i64,
    pub name: String,
    pub default_enabled: bool,
    pub initial_value: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct PlanSummary {
    pub projects: usize,
    pub environments: usize,
    pub features: usize,
    pub feature_states: usize,
    pub segments: usize,
    pub segment_overrides: usize,
    pub identity_overrides: usize,
    pub users: usize,
    pub owners: usize,
    pub legacy_audit_events: usize,
    pub value_kinds: BTreeMap<String, usize>,
}

impl ImportReport {
    pub fn is_blocked(&self) -> bool {
        self.status == ImportStatus::Blocked
    }

    /// Short Markdown summary for stdout (08 §1.8).
    pub fn summary(&self) -> String {
        let p = &self.plan;
        let mut s = String::new();
        let skipped_features = self.skipped.iter().filter(|x| x.kind == "feature").count();
        s.push_str(&format!(
            "**Flagsmith import** — {:?}, mode {:?}\n\n",
            self.status, self.mode
        ));
        s.push_str(&format!(
            "projects {} · environments {} · features {} ({} skipped, {} renamed, {} legacy)\n",
            p.projects,
            p.environments,
            p.features,
            skipped_features,
            self.renamed.len(),
            self.legacy_names.len()
        ));
        s.push_str(&format!(
            "feature states {} · segments {} · segment overrides {} · identity overrides {}\n",
            p.feature_states, p.segments, p.segment_overrides, p.identity_overrides
        ));
        s.push_str(&format!(
            "users {} · owners on {} feature(s) · legacy audit events {}\n",
            p.users, p.owners, p.legacy_audit_events
        ));
        s.push_str(&format!("value kinds: {:?}\n", p.value_kinds));
        let n = &self.not_imported;
        s.push_str(&format!(
            "not imported: identities without overrides {} · stored traits {} · master keys {} · tags {} · webhooks {} · change requests {} · unpublished states {}\n",
            n.identities_total.saturating_sub(p.identity_overrides as i64),
            n.stored_traits,
            self.master_keys.len(),
            n.tags,
            n.webhooks,
            n.change_requests,
            n.unpublished_states
        ));
        if !self.stored_trait_keys.is_empty() {
            s.push_str(&format!(
                "segment trait keys (identities with the trait stored): {:?}\n",
                self.stored_trait_keys
            ));
        }
        if let Some(o) = &self.outcome {
            let mut created = 0;
            let mut updated = 0;
            for c in o.counts.values() {
                created += c.created;
                updated += c.updated;
            }
            s.push_str(&format!(
                "applied: {created} created, {updated} updated, {} conflict(s), invites {}\n",
                o.conflicts.len(),
                o.invites.len()
            ));
            for (ty, c) in &o.counts {
                s.push_str(&format!("  {ty}: {c:?}\n"));
            }
            for c in &o.conflicts {
                s.push_str(&format!(
                    "  CONFLICT {} {} ({}): Vexil {} vs Flagsmith {}\n",
                    c.object_type, c.object_id, c.label, c.vexil, c.flagsmith
                ));
            }
        }
        for w in &self.warnings {
            s.push_str(&format!("warning: {w}\n"));
        }
        if self.source_changed_since_decisions {
            s.push_str("note: the source changed since the decision file was generated; new items were added, answers kept\n");
        }
        s.push_str(&format!("decisions: {} open\n", self.open_decisions.len()));
        for d in &self.open_decisions {
            s.push_str(&format!("  - {d}\n"));
        }
        s
    }
}

pub async fn connect_source(url: &str) -> Result<PgPool> {
    PgPoolOptions::new()
        .max_connections(4)
        .connect(url)
        .await
        .context("connecting to the Flagsmith database")
}

/// Run the importer. Always (re)writes the decision file. Returns an error (after writing the
/// report) when decisions are open and this is not a dry run.
pub async fn import_flagsmith(target: &PgPool, opts: ImportOptions) -> Result<ImportReport> {
    let src_pool = connect_source(&opts.source_url).await?;
    let src = source::read(
        &src_pool,
        &source::ReadOptions {
            organisation: opts.organisation,
            projects: opts.projects.clone(),
            include_audit: opts.apply.import_legacy_audit,
        },
    )
    .await?;
    src_pool.close().await;
    import_from_source(target, &src, &opts).await
}

/// Same as [`import_flagsmith`] with the source already read (used by tests and `--source-dump`).
pub async fn import_from_source(
    target: &PgPool,
    src: &source::Source,
    opts: &ImportOptions,
) -> Result<ImportReport> {
    let now = Utc::now();
    let mut decisions = plan::propose(src, now);
    let old = Decisions::load(&opts.decisions)?;
    let changed = old
        .as_ref()
        .is_some_and(|o| o.source_fingerprint != decisions.source_fingerprint);
    if let Some(old) = &old {
        decisions.merge_answers(old);
    }
    decisions.save(&opts.decisions)?;
    let open = decisions.open_items();

    let strict = !opts.dry_run;
    let blocked = strict && !open.is_empty();
    let plan = plan::build(src, &decisions, now, false)?;
    let mut report = ImportReport {
        status: if opts.dry_run {
            ImportStatus::DryRun
        } else if blocked {
            ImportStatus::Blocked
        } else {
            ImportStatus::Applied
        },
        mode: opts.mode,
        source_fingerprint: decisions.source_fingerprint.clone(),
        source_changed_since_decisions: changed,
        schema_versions: src.schema_versions.clone(),
        organisation: src.organisation.clone(),
        plan: summarize(&plan, src),
        open_decisions: open.clone(),
        skipped: plan.skipped.clone(),
        renamed: plan.renamed.clone(),
        legacy_names: plan.legacy_names.clone(),
        warnings: plan.warnings.clone(),
        outcome: None,
        not_imported: src.not_imported.clone(),
        master_keys: src.master_keys.clone(),
        stored_trait_keys: src.stored_trait_keys.clone(),
        feature_defaults: src
            .features
            .iter()
            .map(|f| FeatureDefault {
                feature_id: f.id,
                name: f.name.clone(),
                default_enabled: f.default_enabled,
                initial_value: f.initial_value.clone(),
            })
            .collect(),
    };

    if opts.dry_run || blocked {
        write_report(&report, opts)?;
        if blocked {
            anyhow::bail!(
                "{} open decision(s) in {}; nothing was written:\n  - {}",
                open.len(),
                opts.decisions.display(),
                open.join("\n  - ")
            );
        }
        return Ok(report);
    }

    let plan = plan::build(src, &decisions, now, true)?;
    let apply_opts = ApplyOptions {
        mode: opts.mode,
        ..opts.apply.clone()
    };
    let outcome = apply::apply(target, src, &plan, &apply_opts).await?;
    report.plan.legacy_audit_events = outcome.legacy_audit_events;
    report.warnings = outcome.warnings.clone();
    report.outcome = Some(outcome);
    write_report(&report, opts)?;
    Ok(report)
}

fn summarize(plan: &plan::Plan, src: &source::Source) -> PlanSummary {
    let mut value_kinds = BTreeMap::new();
    for f in &plan.features {
        *value_kinds.entry(f.value_kind.clone()).or_default() += 1;
    }
    PlanSummary {
        projects: plan.projects.len(),
        environments: plan.environments.len(),
        features: plan.features.len(),
        feature_states: plan.states.len() + plan.missing_states.len(),
        segments: plan.segments.len(),
        segment_overrides: plan.segment_overrides.len(),
        identity_overrides: plan.identity_overrides.len(),
        users: plan.users.len(),
        owners: plan
            .owners
            .iter()
            .map(|(f, _)| f)
            .collect::<std::collections::HashSet<_>>()
            .len(),
        legacy_audit_events: src.audit.len(),
        value_kinds,
    }
}

fn write_report(report: &ImportReport, opts: &ImportOptions) -> Result<()> {
    if let Some(path) = &opts.report {
        std::fs::write(path, serde_json::to_vec_pretty(report)?)
            .with_context(|| format!("writing {}", path.display()))?;
    }
    Ok(())
}
