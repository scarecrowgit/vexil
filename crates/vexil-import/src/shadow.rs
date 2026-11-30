//! `vexil shadow`: send the same SDK requests to Flagsmith and to Vexil and diff the answers
//! (08-migration.md §2). Exit code 0 only when there are no differences.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use tokio::sync::Mutex;

use crate::decisions::{Decisions, FeatureProblem};

/// Traits sent for identities. A value `{stored:KEY}` is replaced by the identity's stored trait
/// in Flagsmith (the trait is omitted when it has none); anything else is sent literally.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TraitRule {
    /// `project/env` glob: `*`, `site/*`, `*/prod`, `site/prod`. Matched against environment labels.
    #[serde(rename = "match")]
    pub pattern: String,
    pub traits: BTreeMap<String, String>,
}

/// Extra synthetic identities per environment, e.g. `brand:a` with `{brand: a}`. Sent with
/// `transient: true`, so Flagsmith persists nothing.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IdentityRule {
    #[serde(rename = "match")]
    pub pattern: String,
    pub identifier: String,
    #[serde(default)]
    pub traits: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShadowEnv {
    pub client_key: String,
    /// `project/env`, used for matching rules and in the report.
    pub label: String,
    #[serde(skip)]
    pub flagsmith_id: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct ShadowOptions {
    /// e.g. `https://flagsmith.example/api/v1/`
    pub flagsmith_api: String,
    pub vexil_api: String,
    /// Flagsmith DB: environment list, identities with overrides, sampled identities, stored traits.
    pub flagsmith_db: Option<String>,
    /// Sampled `identities` per environment (0 = none).
    pub sample: usize,
    pub out: PathBuf,
    /// Explicit environments; empty = every environment in `flagsmith_db`.
    pub environments: Vec<ShadowEnv>,
    pub trait_rules: Vec<TraitRule>,
    pub identities: Vec<IdentityRule>,
    pub concurrency: usize,
    /// Requests per second to each service (0 = unlimited).
    pub rate_limit_rps: u32,
    pub strict_ids: bool,
    pub compare_traits: bool,
    pub plain_identifiers: bool,
    /// The decision file: renamed / skipped flags are matched or accepted instead of reported.
    pub decisions: Option<PathBuf>,
    pub timeout: Duration,
}

impl ShadowOptions {
    pub fn new(
        flagsmith_api: impl Into<String>,
        vexil_api: impl Into<String>,
        out: impl Into<PathBuf>,
    ) -> Self {
        Self {
            flagsmith_api: flagsmith_api.into(),
            vexil_api: vexil_api.into(),
            flagsmith_db: None,
            sample: 0,
            out: out.into(),
            environments: Vec::new(),
            trait_rules: Vec::new(),
            identities: Vec::new(),
            concurrency: 16,
            rate_limit_rps: 50,
            strict_ids: false,
            compare_traits: false,
            plain_identifiers: false,
            decisions: None,
            timeout: Duration::from_secs(10),
        }
    }

    /// Load `shadow.yaml` (08 §2.1).
    pub fn from_yaml(path: &Path, out: impl Into<PathBuf>) -> Result<Self> {
        #[derive(Deserialize)]
        struct Url {
            url: String,
        }
        #[derive(Deserialize)]
        struct File {
            flagsmith: Url,
            vexil: Url,
            #[serde(default)]
            source_db: Option<String>,
            #[serde(default)]
            sample: Option<usize>,
            #[serde(default)]
            concurrency: Option<usize>,
            #[serde(default)]
            rate_limit_rps: Option<u32>,
            #[serde(default)]
            environments: Vec<ShadowEnv>,
            #[serde(default)]
            traits: Vec<TraitRule>,
            #[serde(default)]
            identities: Vec<IdentityRule>,
            #[serde(default)]
            decisions: Option<PathBuf>,
        }
        let text =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        let f: File =
            serde_norway::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
        let mut o = Self::new(f.flagsmith.url, f.vexil.url, out);
        o.flagsmith_db = f.source_db;
        o.sample = f.sample.unwrap_or(0);
        o.concurrency = f.concurrency.unwrap_or(16);
        o.rate_limit_rps = f.rate_limit_rps.unwrap_or(50);
        o.environments = f.environments;
        o.trait_rules = f.traits;
        o.identities = f.identities;
        o.decisions = f.decisions;
        Ok(o)
    }
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Diff {
    pub env: String,
    pub request: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub identifier: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub traits: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub feature: Option<String>,
    pub field: String,
    pub flagsmith: Value,
    pub vexil: Value,
    pub kind: String,
    /// Explained by the decision file (skip / rename).
    pub accepted: bool,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct EnvStats {
    pub requests: usize,
    pub diffs: usize,
    pub accepted: usize,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Latency {
    pub p50_ms: f64,
    pub p99_ms: f64,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct ShadowReport {
    pub requests: usize,
    pub diffs: usize,
    pub accepted: usize,
    /// Informational only (e.g. JSON text that differs but is equivalent).
    pub infos: usize,
    pub errors: usize,
    pub by_env: BTreeMap<String, EnvStats>,
    pub by_class: BTreeMap<String, EnvStats>,
    pub by_kind: BTreeMap<String, usize>,
    pub flagsmith_latency: Latency,
    pub vexil_latency: Latency,
}

impl ShadowReport {
    pub fn ok(&self) -> bool {
        self.diffs == 0 && self.errors == 0
    }
    pub fn exit_code(&self) -> i32 {
        if self.ok() { 0 } else { 1 }
    }
}

// ---------------------------------------------------------------------------------------------
// Comparison (pure, unit-tested)
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct NormFlag {
    pub id: Value,
    pub enabled: Value,
    pub value: Value,
}

/// Flags keyed by feature name, from a `/flags/` array or an `/identities/` object.
pub fn normalize(body: &Value) -> Result<BTreeMap<String, NormFlag>, String> {
    let flags = match body {
        Value::Array(a) => a,
        Value::Object(o) => o
            .get("flags")
            .and_then(Value::as_array)
            .ok_or("no `flags` array")?,
        _ => return Err("unexpected JSON".into()),
    };
    let mut out = BTreeMap::new();
    for f in flags {
        let name = f
            .pointer("/feature/name")
            .and_then(Value::as_str)
            .ok_or("flag without feature.name")?;
        out.insert(
            name.to_string(),
            NormFlag {
                id: f.pointer("/feature/id").cloned().unwrap_or(Value::Null),
                enabled: f.get("enabled").cloned().unwrap_or(Value::Null),
                value: f.get("feature_state_value").cloned().unwrap_or(Value::Null),
            },
        );
    }
    Ok(out)
}

fn traits_of(body: &Value) -> Value {
    let mut m = BTreeMap::new();
    if let Some(a) = body.get("traits").and_then(Value::as_array) {
        for t in a {
            if let Some(k) = t.get("trait_key").and_then(Value::as_str) {
                m.insert(
                    k.to_string(),
                    t.get("trait_value").cloned().unwrap_or(Value::Null),
                );
            }
        }
    }
    json!(m)
}

fn json_type(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn json_text_equivalent(a: &Value, b: &Value) -> bool {
    match (a.as_str(), b.as_str()) {
        (Some(x), Some(y)) => match (
            serde_json::from_str::<Value>(x),
            serde_json::from_str::<Value>(y),
        ) {
            (Ok(px), Ok(py)) => (px.is_object() || px.is_array()) && px == py,
            _ => false,
        },
        _ => false,
    }
}

/// What the decision file says about a Flagsmith flag name.
#[derive(Debug, Clone, Default)]
pub struct NameMap {
    pub renamed: HashMap<String, String>,
    pub skipped: std::collections::HashSet<String>,
    /// `mixed_types` features stored as strings: Flagsmith `5` vs Vexil `"5"` is the decided coercion.
    pub coerced_to_string: std::collections::HashSet<String>,
    /// `mixed_types` / `percent_candidate` features stored as int or percent: Flagsmith `"5"`
    /// (a numeric string typed into the UI) vs Vexil `5` is the decided coercion.
    pub coerced_to_number: std::collections::HashSet<String>,
}

impl NameMap {
    pub fn from_decisions(d: &Decisions) -> Self {
        let mut m = Self::default();
        for f in &d.features {
            match (f.problem, f.action.as_deref()) {
                (FeatureProblem::InvalidName, Some("rename")) => {
                    if let Some(to) = &f.rename_to {
                        m.renamed.insert(f.name.clone(), to.clone());
                    }
                }
                (
                    FeatureProblem::InvalidName
                    | FeatureProblem::Multivariate
                    | FeatureProblem::StaleCandidate,
                    Some("skip"),
                ) => {
                    m.skipped.insert(f.name.clone());
                }
                (FeatureProblem::MixedTypes, _) if f.value_kind.as_deref() == Some("string") => {
                    m.coerced_to_string.insert(f.name.clone());
                }
                (FeatureProblem::MixedTypes | FeatureProblem::PercentCandidate, _)
                    if matches!(f.value_kind.as_deref(), Some("int" | "percent")) =>
                {
                    m.coerced_to_number.insert(f.name.clone());
                }
                _ => {}
            }
        }
        m
    }
}

pub struct CompareCtx<'a> {
    pub env: &'a str,
    pub request: &'a str,
    pub identifier: Option<&'a str>,
    pub traits: Option<&'a Value>,
    pub strict_ids: bool,
    pub compare_traits: bool,
    pub names: &'a NameMap,
}

/// Compare two successful responses. Returns (diffs incl. accepted, infos).
pub fn compare(ctx: &CompareCtx, fs: &Value, vx: &Value) -> (Vec<Diff>, Vec<Diff>) {
    let mut diffs = Vec::new();
    let mut infos = Vec::new();
    let mk =
        |feature: Option<&str>, field: &str, f: Value, v: Value, kind: &str, accepted: bool| Diff {
            env: ctx.env.to_string(),
            request: ctx.request.to_string(),
            identifier: ctx.identifier.map(str::to_string),
            traits: ctx.traits.cloned(),
            feature: feature.map(str::to_string),
            field: field.to_string(),
            flagsmith: f,
            vexil: v,
            kind: kind.to_string(),
            accepted,
        };
    let (a, b) = match (normalize(fs), normalize(vx)) {
        (Ok(a), Ok(b)) => (a, b),
        (fa, fb) => {
            diffs.push(mk(
                None,
                "body",
                json!(fa.err()),
                json!(fb.err()),
                "unparseable_body",
                false,
            ));
            return (diffs, infos);
        }
    };
    let mut seen_vexil = std::collections::HashSet::new();
    for (name, f) in &a {
        let vname = ctx
            .names
            .renamed
            .get(name)
            .cloned()
            .unwrap_or_else(|| name.clone());
        let Some(v) = b.get(&vname) else {
            let accepted = ctx.names.skipped.contains(name);
            diffs.push(mk(
                Some(name),
                "presence",
                json!(true),
                json!(false),
                "missing_in_vexil",
                accepted,
            ));
            continue;
        };
        seen_vexil.insert(vname.clone());
        let renamed = vname != *name;
        if f.enabled != v.enabled {
            diffs.push(mk(
                Some(name),
                "enabled",
                f.enabled.clone(),
                v.enabled.clone(),
                "enabled_mismatch",
                false,
            ));
        }
        if f.value != v.value {
            if json_text_equivalent(&f.value, &v.value) {
                infos.push(mk(
                    Some(name),
                    "feature_state_value",
                    f.value.clone(),
                    v.value.clone(),
                    "json_equivalent",
                    true,
                ));
            } else if json_type(&f.value) != json_type(&v.value) {
                let to_string = ctx.names.coerced_to_string.contains(name)
                    && matches!(&f.value, Value::Number(_) | Value::Bool(_))
                    && v.value.as_str() == Some(f.value.to_string().as_str());
                let to_number = ctx.names.coerced_to_number.contains(name)
                    && matches!(
                        (f.value.as_str().map(|t| t.trim().parse::<i64>()), v.value.as_i64()),
                        (Some(Ok(a)), Some(b)) if a == b
                    );
                let decided = to_string || to_number;
                diffs.push(mk(
                    Some(name),
                    "feature_state_value",
                    f.value.clone(),
                    v.value.clone(),
                    "type_mismatch",
                    decided,
                ));
            } else {
                diffs.push(mk(
                    Some(name),
                    "feature_state_value",
                    f.value.clone(),
                    v.value.clone(),
                    "value_mismatch",
                    false,
                ));
            }
        }
        if ctx.strict_ids && f.id != v.id {
            diffs.push(mk(
                Some(name),
                "feature.id",
                f.id.clone(),
                v.id.clone(),
                "id_mismatch",
                false,
            ));
        }
        if renamed {
            infos.push(mk(
                Some(name),
                "name",
                json!(name),
                json!(vname),
                "renamed",
                true,
            ));
        }
    }
    for name in b.keys().filter(|n| !seen_vexil.contains(*n)) {
        diffs.push(mk(
            Some(name),
            "presence",
            json!(false),
            json!(true),
            "extra_in_vexil",
            false,
        ));
    }
    if ctx.compare_traits && fs.is_object() {
        let (ta, tb) = (traits_of(fs), traits_of(vx));
        if ta != tb {
            diffs.push(mk(None, "traits", ta, tb, "traits_mismatch", false));
        }
    }
    (diffs, infos)
}

pub fn glob_match(pattern: &str, label: &str) -> bool {
    if pattern == "*" {
        return true;
    }
    let (pp, pe) = pattern.split_once('/').unwrap_or((pattern, "*"));
    let (lp, le) = label.split_once('/').unwrap_or((label, ""));
    let one = |p: &str, l: &str| p == "*" || p == l;
    one(pp, lp) && one(pe, le)
}

/// Build the trait list for an identity: rules (first match wins) applied to stored traits;
/// with no matching rule, the stored traits themselves.
pub fn render_traits(
    rules: &[TraitRule],
    label: &str,
    stored: &BTreeMap<String, Value>,
) -> BTreeMap<String, Value> {
    let Some(rule) = rules.iter().find(|r| glob_match(&r.pattern, label)) else {
        return stored.clone();
    };
    let mut out = BTreeMap::new();
    for (k, tmpl) in &rule.traits {
        if let Some(key) = tmpl
            .strip_prefix("{stored:")
            .and_then(|s| s.strip_suffix('}'))
        {
            if let Some(v) = stored.get(key) {
                out.insert(k.clone(), v.clone());
            }
        } else {
            out.insert(k.clone(), Value::String(tmpl.clone()));
        }
    }
    out
}

fn hash_identifier(id: &str) -> String {
    use sha2::{Digest, Sha256};
    let h = hex::encode(Sha256::digest(id.as_bytes()));
    let prefix = id.split(':').next().filter(|p| *p != id).unwrap_or("id");
    format!("{prefix}:#{}", &h[..12])
}

// ---------------------------------------------------------------------------------------------
// Running
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct Req {
    env: ShadowEnv,
    class: &'static str,
    identifier: Option<String>,
    traits: BTreeMap<String, Value>,
    transient: bool,
}

impl Req {
    fn describe(&self) -> &'static str {
        if self.identifier.is_some() {
            "POST /identities/"
        } else {
            "GET /flags/"
        }
    }
}

fn base(url: &str) -> String {
    if url.ends_with('/') {
        url.to_string()
    } else {
        format!("{url}/")
    }
}

struct Limiter(Option<Mutex<tokio::time::Interval>>);
impl Limiter {
    fn new(rps: u32) -> Self {
        Self((rps > 0).then(|| {
            let mut i = tokio::time::interval(Duration::from_secs_f64(1.0 / rps as f64));
            i.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            Mutex::new(i)
        }))
    }
    async fn wait(&self) {
        if let Some(m) = &self.0 {
            m.lock().await.tick().await;
        }
    }
}

type CallResult = Result<(u16, Value, Duration)>;

async fn call(client: &reqwest::Client, api: &str, r: &Req) -> CallResult {
    let t = Instant::now();
    let rb = match &r.identifier {
        None => client.get(format!("{api}flags/")),
        Some(id) => {
            let traits: Vec<Value> = r
                .traits
                .iter()
                .map(|(k, v)| json!({"trait_key": k, "trait_value": v}))
                .collect();
            let mut body = json!({"identifier": id, "traits": traits});
            if r.transient {
                body["transient"] = json!(true);
            }
            client.post(format!("{api}identities/")).json(&body)
        }
    };
    let resp = rb
        .header("X-Environment-Key", &r.env.client_key)
        .send()
        .await?;
    let status = resp.status().as_u16();
    let text = resp.text().await?;
    let elapsed = t.elapsed();
    let body = serde_json::from_str(&text).unwrap_or(Value::String(text));
    Ok((status, body, elapsed))
}

async fn plan_requests(o: &ShadowOptions) -> Result<Vec<Req>> {
    let db = match &o.flagsmith_db {
        Some(url) => Some(crate::connect_source(url).await?),
        None => None,
    };
    let mut envs = o.environments.clone();
    if envs.is_empty() {
        let Some(db) = &db else {
            bail!("no environments: give `environments` or a Flagsmith database")
        };
        let rows = sqlx::query(
            "SELECT e.id::bigint, e.api_key, p.name, e.name FROM environments_environment e JOIN projects_project p ON p.id = e.project_id
              WHERE e.deleted_at IS NULL AND p.deleted_at IS NULL ORDER BY e.id",
        )
        .fetch_all(db)
        .await?;
        envs = rows
            .iter()
            .map(|r| ShadowEnv {
                flagsmith_id: Some(r.get(0)),
                client_key: r.get(1),
                label: format!(
                    "{}/{}",
                    crate::names::slugify(&r.get::<String, _>(2)),
                    crate::names::slugify(&r.get::<String, _>(3))
                ),
            })
            .collect();
    } else if let Some(db) = &db {
        for e in &mut envs {
            e.flagsmith_id =
                sqlx::query("SELECT id::bigint FROM environments_environment WHERE api_key = $1")
                    .bind(&e.client_key)
                    .fetch_optional(db)
                    .await?
                    .map(|r| r.get(0));
        }
    }

    let mut reqs = Vec::new();
    for env in &envs {
        reqs.push(Req {
            env: env.clone(),
            class: "flags",
            identifier: None,
            traits: BTreeMap::new(),
            transient: false,
        });
        for rule in o
            .identities
            .iter()
            .filter(|r| glob_match(&r.pattern, &env.label))
        {
            reqs.push(Req {
                env: env.clone(),
                class: "synthetic",
                identifier: Some(rule.identifier.clone()),
                traits: rule.traits.clone().into_iter().collect(),
                transient: true,
            });
        }
        let (Some(db), Some(env_id)) = (&db, env.flagsmith_id) else {
            continue;
        };
        // Identities with overrides, then a sample. Both exist in Flagsmith: they get their stored
        // traits (through the rules), sent non-transient so Flagsmith keeps applying the overrides;
        // writing the same traits back is a no-op.
        let with_overrides: Vec<(i64, String)> = sqlx::query(
            "SELECT DISTINCT i.id::bigint, i.identifier FROM environments_identity i
               JOIN features_featurestate fs ON fs.identity_id = i.id AND fs.deleted_at IS NULL
              WHERE i.environment_id = $1 ORDER BY 1",
        )
        .bind(env_id as i32)
        .fetch_all(db)
        .await?
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();
        let mut sampled: Vec<(i64, String)> = Vec::new();
        if o.sample > 0 {
            let total: i64 =
                sqlx::query("SELECT count(*) FROM environments_identity WHERE environment_id = $1")
                    .bind(env_id as i32)
                    .fetch_one(db)
                    .await?
                    .get(0);
            if total > 0 {
                let pct = ((o.sample as f64 * 300.0) / total as f64).clamp(0.0001, 100.0);
                sampled = sqlx::query(sqlx::AssertSqlSafe(format!(
                    "SELECT id::bigint, identifier FROM environments_identity TABLESAMPLE BERNOULLI ({pct}) WHERE environment_id = $1 LIMIT $2"
                )))
                .bind(env_id as i32)
                .bind(o.sample as i64)
                .fetch_all(db)
                .await?
                .iter()
                .map(|r| (r.get(0), r.get(1)))
                .collect();
                // Edge identifier: the longest one.
                if let Some(r) = sqlx::query("SELECT id::bigint, identifier FROM environments_identity WHERE environment_id = $1 ORDER BY length(identifier) DESC LIMIT 1")
                    .bind(env_id as i32)
                    .fetch_optional(db)
                    .await?
                {
                    sampled.push((r.get(0), r.get(1)));
                }
            }
        }
        let override_ids: std::collections::HashSet<i64> =
            with_overrides.iter().map(|(i, _)| *i).collect();
        sampled.retain(|(i, _)| !override_ids.contains(i));
        sampled.sort();
        sampled.dedup();
        let all_ids: Vec<i64> = with_overrides
            .iter()
            .chain(sampled.iter())
            .map(|(i, _)| *i)
            .collect();
        let mut stored: HashMap<i64, BTreeMap<String, Value>> = HashMap::new();
        for r in sqlx::query(
            "SELECT identity_id::bigint, trait_key, value_type, string_value, integer_value::bigint, boolean_value, float_value
               FROM environments_trait WHERE identity_id = ANY($1::bigint[]::int[])",
        )
        .bind(&all_ids)
        .fetch_all(db)
        .await?
        {
            let v = match r.get::<Option<String>, _>(2).as_deref() {
                Some("int") => json!(r.get::<Option<i64>, _>(4)),
                Some("bool") => json!(r.get::<Option<bool>, _>(5)),
                Some("float") => json!(r.get::<Option<f64>, _>(6)),
                _ => json!(r.get::<Option<String>, _>(3)),
            };
            stored.entry(r.get(0)).or_default().insert(r.get(1), v);
        }
        for (class, list) in [("override", &with_overrides), ("sample", &sampled)] {
            for (id, ident) in list {
                let s = stored.get(id).cloned().unwrap_or_default();
                reqs.push(Req {
                    env: env.clone(),
                    class,
                    identifier: Some(ident.clone()),
                    traits: render_traits(&o.trait_rules, &env.label, &s),
                    transient: false,
                });
            }
        }
    }
    if let Some(db) = db {
        db.close().await;
    }
    Ok(reqs)
}

fn percentile(v: &mut [Duration], p: f64) -> f64 {
    if v.is_empty() {
        return 0.0;
    }
    v.sort_unstable();
    let i = ((v.len() as f64 - 1.0) * p).round() as usize;
    v[i].as_secs_f64() * 1000.0
}

/// Run the shadow comparison; writes `shadow-report.jsonl` and `shadow-summary.md` into `out`.
pub async fn shadow(opts: ShadowOptions) -> Result<ShadowReport> {
    let names = match &opts.decisions {
        Some(p) => Decisions::load(p)?
            .map(|d| NameMap::from_decisions(&d))
            .unwrap_or_default(),
        None => NameMap::default(),
    };
    let reqs = plan_requests(&opts).await?;
    let client = reqwest::Client::builder().timeout(opts.timeout).build()?;
    let (fs_api, vx_api) = (base(&opts.flagsmith_api), base(&opts.vexil_api));
    let fs_limit = Arc::new(Limiter::new(opts.rate_limit_rps));
    let vx_limit = Arc::new(Limiter::new(opts.rate_limit_rps));

    let results: Vec<(Req, CallResult, CallResult)> = futures::stream::iter(reqs)
        .map(|r| {
            let (client, fs_api, vx_api, fl, vl) = (
                client.clone(),
                fs_api.clone(),
                vx_api.clone(),
                fs_limit.clone(),
                vx_limit.clone(),
            );
            async move {
                fl.wait().await;
                let a = call(&client, &fs_api, &r).await;
                vl.wait().await;
                let b = call(&client, &vx_api, &r).await;
                (r, a, b)
            }
        })
        .buffer_unordered(opts.concurrency.max(1))
        .collect()
        .await;

    std::fs::create_dir_all(&opts.out)
        .with_context(|| format!("creating {}", opts.out.display()))?;
    let mut report = ShadowReport::default();
    let mut lines = String::new();
    let (mut fs_lat, mut vx_lat) = (Vec::new(), Vec::new());
    for (r, a, b) in &results {
        report.requests += 1;
        let shown_id = r.identifier.as_deref().map(|i| {
            if r.class == "sample" && !opts.plain_identifiers {
                hash_identifier(i)
            } else {
                i.to_string()
            }
        });
        let traits = (!r.traits.is_empty()).then(|| json!(r.traits));
        let env_stats = report.by_env.entry(r.env.label.clone()).or_default();
        env_stats.requests += 1;
        report
            .by_class
            .entry(r.class.to_string())
            .or_default()
            .requests += 1;
        let mut diffs = Vec::new();
        let mut infos = Vec::new();
        match (a, b) {
            (Ok((sa, ba, da)), Ok((sb, bb, db))) => {
                fs_lat.push(*da);
                vx_lat.push(*db);
                if sa != sb {
                    diffs.push(Diff {
                        env: r.env.label.clone(),
                        request: r.describe().into(),
                        identifier: shown_id.clone(),
                        traits: traits.clone(),
                        feature: None,
                        field: "status".into(),
                        flagsmith: json!(sa),
                        vexil: json!(sb),
                        kind: "status_mismatch".into(),
                        accepted: false,
                    });
                } else if (200..300).contains(sa) {
                    let ctx = CompareCtx {
                        env: &r.env.label,
                        request: r.describe(),
                        identifier: shown_id.as_deref(),
                        traits: traits.as_ref(),
                        strict_ids: opts.strict_ids,
                        compare_traits: opts.compare_traits,
                        names: &names,
                    };
                    (diffs, infos) = compare(&ctx, ba, bb);
                }
            }
            (a, b) => {
                report.errors += 1;
                diffs.push(Diff {
                    env: r.env.label.clone(),
                    request: r.describe().into(),
                    identifier: shown_id.clone(),
                    traits: traits.clone(),
                    feature: None,
                    field: "request".into(),
                    flagsmith: json!(a.as_ref().err().map(|e| e.to_string())),
                    vexil: json!(b.as_ref().err().map(|e| e.to_string())),
                    kind: "request_error".into(),
                    accepted: false,
                });
            }
        }
        report.infos += infos.len();
        for d in &diffs {
            let env_stats = report.by_env.get_mut(&r.env.label).unwrap();
            let class_stats = report.by_class.get_mut(r.class).unwrap();
            if d.accepted {
                report.accepted += 1;
                env_stats.accepted += 1;
                class_stats.accepted += 1;
            } else {
                report.diffs += 1;
                env_stats.diffs += 1;
                class_stats.diffs += 1;
                *report.by_kind.entry(d.kind.clone()).or_default() += 1;
            }
            lines.push_str(&serde_json::to_string(d)?);
            lines.push('\n');
        }
    }
    report.flagsmith_latency = Latency {
        p50_ms: percentile(&mut fs_lat, 0.5),
        p99_ms: percentile(&mut fs_lat, 0.99),
    };
    report.vexil_latency = Latency {
        p50_ms: percentile(&mut vx_lat, 0.5),
        p99_ms: percentile(&mut vx_lat, 0.99),
    };
    std::fs::write(opts.out.join("shadow-report.jsonl"), lines)?;
    std::fs::write(opts.out.join("shadow-summary.md"), summary(&report))?;
    std::fs::write(
        opts.out.join("shadow-report.json"),
        serde_json::to_vec_pretty(&report)?,
    )?;
    Ok(report)
}

pub fn summary(r: &ShadowReport) -> String {
    let mut s = format!(
        "# Shadow diff\n\n**{}** — {} requests, {} diffs, {} accepted, {} info, {} errors\n\n",
        if r.ok() { "PASS" } else { "FAIL" },
        r.requests,
        r.diffs,
        r.accepted,
        r.infos,
        r.errors
    );
    s.push_str("| environment | requests | diffs | accepted |\n|---|---:|---:|---:|\n");
    for (e, st) in &r.by_env {
        s.push_str(&format!(
            "| {e} | {} | {} | {} |\n",
            st.requests, st.diffs, st.accepted
        ));
    }
    s.push_str("\n| identity class | requests | diffs | accepted |\n|---|---:|---:|---:|\n");
    for (e, st) in &r.by_class {
        s.push_str(&format!(
            "| {e} | {} | {} | {} |\n",
            st.requests, st.diffs, st.accepted
        ));
    }
    if !r.by_kind.is_empty() {
        s.push_str("\n| diff kind | count |\n|---|---:|\n");
        for (k, n) in &r.by_kind {
            s.push_str(&format!("| {k} | {n} |\n"));
        }
    }
    s.push_str(&format!(
        "\nLatency p50/p99: Flagsmith {:.1}/{:.1} ms · Vexil {:.1}/{:.1} ms\n",
        r.flagsmith_latency.p50_ms,
        r.flagsmith_latency.p99_ms,
        r.vexil_latency.p50_ms,
        r.vexil_latency.p99_ms
    ));
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flag(id: i64, name: &str, enabled: bool, value: Value) -> Value {
        json!({"id": id * 10, "feature": {"id": id, "name": name, "type": "STANDARD"}, "enabled": enabled, "feature_state_value": value})
    }

    fn ctx<'a>(names: &'a NameMap) -> CompareCtx<'a> {
        CompareCtx {
            env: "site/prod",
            request: "GET /flags/",
            identifier: None,
            traits: None,
            strict_ids: false,
            compare_traits: false,
            names,
        }
    }

    #[test]
    fn equal_responses_have_no_diffs_and_order_is_ignored() {
        let names = NameMap::default();
        let a = json!([
            flag(1, "a", true, json!(1)),
            flag(2, "b", false, Value::Null)
        ]);
        let b = json!([
            flag(2, "b", false, Value::Null),
            flag(1, "a", true, json!(1))
        ]);
        let (d, i) = compare(&ctx(&names), &a, &b);
        assert!(d.is_empty() && i.is_empty(), "{d:?}");
    }

    #[test]
    fn kinds() {
        let names = NameMap::default();
        let a = json!({"flags": [flag(1, "a", true, json!(40)), flag(2, "b", true, json!("x")), flag(3, "c", true, json!("{\"a\": 1}")),
                                  flag(4, "gone", true, Value::Null), flag(5, "e", true, json!("1"))], "traits": []});
        let b = json!({"flags": [flag(1, "a", true, json!("40")), flag(2, "b", false, json!("y")), flag(3, "c", true, json!("{\"a\":1}")),
                                  flag(5, "e", true, json!("1")), flag(6, "new", true, Value::Null)], "traits": []});
        let (d, i) = compare(&ctx(&names), &a, &b);
        let kinds: Vec<_> = d
            .iter()
            .map(|x| (x.feature.clone().unwrap_or_default(), x.kind.as_str()))
            .collect();
        assert_eq!(
            kinds,
            vec![
                ("a".into(), "type_mismatch"),
                ("b".into(), "enabled_mismatch"),
                ("b".into(), "value_mismatch"),
                ("gone".into(), "missing_in_vexil"),
                ("new".into(), "extra_in_vexil"),
            ]
        );
        assert_eq!(i.len(), 1);
        assert_eq!(i[0].kind, "json_equivalent");
    }

    #[test]
    fn decisions_rename_and_skip() {
        let mut names = NameMap::default();
        names.renamed.insert("bad.".into(), "bad".into());
        names.skipped.insert("junk:".into());
        names.coerced_to_string.insert("mixed".into());
        let a = json!([
            flag(1, "bad.", true, Value::Null),
            flag(2, "junk:", false, Value::Null),
            flag(3, "mixed", true, json!(5)),
            flag(4, "other", true, json!(5))
        ]);
        let b = json!([
            flag(1, "bad", true, Value::Null),
            flag(3, "mixed", true, json!("5")),
            flag(4, "other", true, json!("5"))
        ]);
        let (d, i) = compare(&ctx(&names), &a, &b);
        let got: Vec<_> = d
            .iter()
            .map(|x| (x.feature.clone().unwrap(), x.kind.as_str(), x.accepted))
            .collect();
        assert_eq!(
            got,
            vec![
                ("junk:".into(), "missing_in_vexil", true),
                ("mixed".into(), "type_mismatch", true),
                ("other".into(), "type_mismatch", false)
            ]
        );
        assert_eq!(i[0].kind, "renamed");
    }

    #[test]
    fn strict_ids_and_traits() {
        let names = NameMap::default();
        let mut c = ctx(&names);
        c.strict_ids = true;
        c.compare_traits = true;
        let a = json!({"flags": [flag(1, "a", true, Value::Null)], "traits": [{"trait_key": "brand", "trait_value": "a"}, {"trait_key":"old","trait_value":1}]});
        let b = json!({"flags": [flag(9, "a", true, Value::Null)], "traits": [{"trait_key": "brand", "trait_value": "a"}]});
        let (d, _) = compare(&c, &a, &b);
        let kinds: Vec<_> = d.iter().map(|x| x.kind.as_str()).collect();
        assert_eq!(kinds, vec!["id_mismatch", "traits_mismatch"]);
    }

    #[test]
    fn globs_and_traits() {
        assert!(glob_match("*", "site/prod"));
        assert!(glob_match("site/*", "site/prod"));
        assert!(glob_match("*/prod", "site/prod"));
        assert!(!glob_match("admin/*", "site/prod"));
        assert!(glob_match("site", "site/dev"));
        let stored: BTreeMap<String, Value> = [
            ("brand".to_string(), json!("a")),
            ("age".to_string(), json!(30)),
        ]
        .into();
        assert_eq!(render_traits(&[], "site/prod", &stored), stored);
        let rules = vec![
            TraitRule {
                pattern: "admin/*".into(),
                traits: [("app".to_string(), "admin".to_string())].into(),
            },
            TraitRule {
                pattern: "site/*".into(),
                traits: [
                    ("brand".to_string(), "{stored:brand}".to_string()),
                    ("x".to_string(), "{stored:none}".to_string()),
                ]
                .into(),
            },
        ];
        assert_eq!(
            render_traits(&rules, "site/prod", &stored),
            [("brand".to_string(), json!("a"))].into()
        );
        assert_eq!(
            render_traits(&rules, "admin/prod", &stored),
            [("app".to_string(), json!("admin"))].into()
        );
        assert!(hash_identifier("user:12345").starts_with("user:#"));
    }

    #[test]
    fn yaml_config() {
        let dir = std::env::temp_dir().join(format!("vexil-shadow-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("shadow.yaml");
        std::fs::write(
            &p,
            "flagsmith: { url: http://fs/api/v1/ }\nvexil: { url: http://vx/api/v1 }\nsample: 5\n\
             environments:\n  - { client_key: abcdefgh12, label: site/prod }\n\
             traits:\n  - match: 'site/*'\n    traits: { brand: '{stored:brand}' }\n\
             identities:\n  - { match: 'site/*', identifier: 'brand:a', traits: { brand: a } }\n",
        )
        .unwrap();
        let o = ShadowOptions::from_yaml(&p, dir.join("out")).unwrap();
        assert_eq!(o.sample, 5);
        assert_eq!(o.environments[0].label, "site/prod");
        assert_eq!(o.identities[0].traits["brand"], json!("a"));
        std::fs::remove_dir_all(dir).ok();
    }
}
