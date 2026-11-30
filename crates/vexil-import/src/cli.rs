//! clap arguments for `vexil import flagsmith` and `vexil shadow`. The `vexil` binary mounts
//! these and calls [`run_import`] / [`run_shadow`]; both return the process exit code.

use std::path::PathBuf;

use anyhow::Result;
use clap::Args;
use sqlx::PgPool;

use crate::{ImportOptions, Mode, ShadowOptions};

#[derive(Debug, Clone, Args)]
pub struct ImportFlagsmithArgs {
    /// Flagsmith Postgres URL (read-only access is enough).
    #[arg(long, env = "VEXIL_IMPORT_SOURCE")]
    pub source: String,
    #[arg(long, default_value = "import-decisions.yaml")]
    pub decisions: PathBuf,
    #[arg(long, value_enum, default_value_t = Mode::Fresh)]
    pub mode: Mode,
    /// Read, plan, write the report and the decision file; write nothing to Vexil.
    #[arg(long)]
    pub dry_run: bool,
    /// Flagsmith organisation id (required when the source has several).
    #[arg(long)]
    pub organisation: Option<i64>,
    /// Comma-separated project names or ids (default: all).
    #[arg(long, value_delimiter = ',')]
    pub projects: Vec<String>,
    #[arg(long, default_value = "import-report.json")]
    pub report: PathBuf,
    /// CSV of invite links for imported users (mode 0600, never logged).
    #[arg(long, default_value = "invites.csv")]
    pub invites_out: PathBuf,
    /// Prefix of invite links, e.g. https://flags-admin.example/invite/
    #[arg(long, env = "VEXIL_INVITE_BASE_URL", default_value = "/invite/")]
    pub invite_base_url: String,
    /// Overwrite objects changed in Vexil since the last import (sync mode).
    #[arg(long)]
    pub on_conflict_flagsmith: bool,
    /// Delete (not archive) features removed in Flagsmith; audited.
    #[arg(long)]
    pub delete_removed: bool,
    /// Do not copy Flagsmith's audit log.
    #[arg(long)]
    pub no_legacy_audit: bool,
}

impl ImportFlagsmithArgs {
    pub fn options(&self) -> ImportOptions {
        let mut o = ImportOptions::new(&self.source, &self.decisions);
        o.dry_run = self.dry_run;
        o.mode = self.mode;
        o.organisation = self.organisation;
        o.projects = self.projects.clone();
        o.report = Some(self.report.clone());
        o.apply.invites_out = Some(self.invites_out.clone());
        o.apply.invite_base_url = self.invite_base_url.clone();
        o.apply.on_conflict_flagsmith = self.on_conflict_flagsmith;
        o.apply.delete_removed = self.delete_removed;
        o.apply.import_legacy_audit = !self.no_legacy_audit;
        o
    }
}

/// 0 = done (or dry run), 2 = blocked on open decisions / error.
pub async fn run_import(target: &PgPool, args: &ImportFlagsmithArgs) -> Result<i32> {
    match crate::import_flagsmith(target, args.options()).await {
        Ok(report) => {
            println!("{}", report.summary());
            if let Some(o) = &report.outcome
                && !o.conflicts.is_empty()
            {
                return Ok(3);
            }
            Ok(0)
        }
        Err(e) => {
            eprintln!("import failed: {e:#}");
            Ok(2)
        }
    }
}

#[derive(Debug, Clone, Args)]
pub struct ShadowArgs {
    /// shadow.yaml (08 §2.1). Flags below override it.
    #[arg(long)]
    pub config: Option<PathBuf>,
    #[arg(long)]
    pub flagsmith_api: Option<String>,
    #[arg(long)]
    pub vexil_api: Option<String>,
    /// Flagsmith Postgres URL: environments, identities with overrides, samples, stored traits.
    #[arg(long, env = "VEXIL_SHADOW_FLAGSMITH_DB")]
    pub flagsmith_db: Option<String>,
    #[arg(long)]
    pub sample: Option<usize>,
    #[arg(long, default_value = "shadow-out")]
    pub out: PathBuf,
    #[arg(long)]
    pub decisions: Option<PathBuf>,
    #[arg(long)]
    pub strict_ids: bool,
    #[arg(long)]
    pub compare_traits: bool,
    #[arg(long)]
    pub plain_identifiers: bool,
    #[arg(long)]
    pub concurrency: Option<usize>,
    #[arg(long)]
    pub rate_limit_rps: Option<u32>,
}

impl ShadowArgs {
    pub fn options(&self) -> Result<ShadowOptions> {
        let mut o = match &self.config {
            Some(p) => ShadowOptions::from_yaml(p, &self.out)?,
            None => {
                let (Some(f), Some(v)) = (&self.flagsmith_api, &self.vexil_api) else {
                    anyhow::bail!("give --config or both --flagsmith-api and --vexil-api");
                };
                ShadowOptions::new(f, v, &self.out)
            }
        };
        if let Some(v) = &self.flagsmith_api {
            o.flagsmith_api = v.clone();
        }
        if let Some(v) = &self.vexil_api {
            o.vexil_api = v.clone();
        }
        if self.flagsmith_db.is_some() {
            o.flagsmith_db = self.flagsmith_db.clone();
        }
        if let Some(n) = self.sample {
            o.sample = n;
        }
        if self.decisions.is_some() {
            o.decisions = self.decisions.clone();
        }
        if let Some(n) = self.concurrency {
            o.concurrency = n;
        }
        if let Some(n) = self.rate_limit_rps {
            o.rate_limit_rps = n;
        }
        o.strict_ids |= self.strict_ids;
        o.compare_traits |= self.compare_traits;
        o.plain_identifiers |= self.plain_identifiers;
        Ok(o)
    }
}

/// 0 = no differences, 1 = differences, 2 = could not run.
pub async fn run_shadow(args: &ShadowArgs) -> Result<i32> {
    let opts = args.options()?;
    let out = opts.out.clone();
    match crate::shadow(opts).await {
        Ok(r) => {
            println!("{}", crate::shadow::summary(&r));
            println!("details: {}", out.join("shadow-report.jsonl").display());
            Ok(r.exit_code())
        }
        Err(e) => {
            eprintln!("shadow failed: {e:#}");
            Ok(2)
        }
    }
}
