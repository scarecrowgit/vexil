//! Turning a Flagsmith [`Source`] into decisions to make and, once decided, a Vexil [`Plan`].

use std::collections::{BTreeMap, HashMap, HashSet};

use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::{Value, json};

use crate::decisions::{
    Decisions, EnvironmentDecision, FeatureDecision, FeatureProblem, ProjectDecision,
    SegmentDecision, UnsupportedItem,
};
use crate::names;
use crate::source::{FsRule, FsValue, Source};

// ---------------------------------------------------------------------------------------------
// Value kind inference (08 §1.3)
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Inference {
    Kind(&'static str),
    PercentCandidate,
    Mixed(Vec<&'static str>),
}

fn rollout_signal(name: &str, description: &str) -> bool {
    let n = name.to_lowercase();
    let d = description.to_lowercase();
    n.ends_with("_ab")
        || n.contains("_ab_")
        || n.starts_with("ab_")
        || ["percent", "rollout", "split", "%"]
            .iter()
            .any(|w| n.contains(w) || d.contains(w))
}

fn is_json_container(s: &str) -> bool {
    let t = s.trim_start();
    (t.starts_with('{') || t.starts_with('['))
        && serde_json::from_str::<Value>(s)
            .map(|v| v.is_object() || v.is_array())
            .unwrap_or(false)
}

pub fn infer_kind(name: &str, description: &str, values: &[&FsValue]) -> Inference {
    if values.is_empty() {
        return Inference::Kind("boolean_only");
    }
    let mut types: Vec<&'static str> = values.iter().map(|v| v.type_name()).collect();
    types.sort_unstable();
    types.dedup();
    if types.len() > 1 {
        return Inference::Mixed(types);
    }
    match values[0] {
        FsValue::Bool(_) => Inference::Kind("bool"),
        FsValue::Int(_) => {
            let in_range = values
                .iter()
                .all(|v| matches!(v, FsValue::Int(n) if (0..=100).contains(n)));
            if in_range && rollout_signal(name, description) {
                Inference::Kind("percent")
            } else if in_range {
                Inference::PercentCandidate
            } else {
                Inference::Kind("int")
            }
        }
        FsValue::Str(_) => {
            let all_json = values
                .iter()
                .all(|v| matches!(v, FsValue::Str(s) if is_json_container(s)));
            if all_json {
                Inference::Kind("json")
            } else {
                Inference::Kind("string")
            }
        }
    }
}

/// Convert one Flagsmith value to the stored jsonb of `kind` (D8). `Err` = cannot convert.
pub fn convert_value(kind: &str, v: Option<&FsValue>) -> Result<Option<Value>, String> {
    let Some(v) = v else { return Ok(None) };
    let bad = || Err(format!("cannot store {v:?} as {kind}"));
    Ok(Some(match (kind, v) {
        ("boolean_only", _) => return Ok(None),
        ("bool", FsValue::Bool(b)) => json!(b),
        ("bool", FsValue::Str(s)) if s.eq_ignore_ascii_case("true") => json!(true),
        ("bool", FsValue::Str(s)) if s.eq_ignore_ascii_case("false") => json!(false),
        ("int" | "percent", FsValue::Int(n)) => {
            if kind == "percent" && !(0..=100).contains(n) {
                return bad();
            }
            json!(n)
        }
        ("int" | "percent", FsValue::Str(s)) => match s.trim().parse::<i64>() {
            Ok(n) if kind == "int" || (0..=100).contains(&n) => json!(n),
            _ => return bad(),
        },
        ("string", FsValue::Str(s)) => json!(s),
        ("string", FsValue::Int(n)) => json!(n.to_string()),
        ("string", FsValue::Bool(b)) => json!(b.to_string()),
        ("json", FsValue::Str(s)) => {
            serde_json::from_str::<Value>(s).map_err(|e| format!("{s:?} is not JSON: {e}"))?
        }
        ("json", FsValue::Int(n)) => json!(n),
        ("json", FsValue::Bool(b)) => json!(b),
        _ => return bad(),
    }))
    .map(|v| v.filter(|x| !x.is_null()))
}

// ---------------------------------------------------------------------------------------------
// Segment rules (08 §1.3.2, 03 §3)
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleProblem {
    pub kind: &'static str,
    pub detail: String,
}

pub fn map_operator(op: &str) -> Option<&'static str> {
    Some(match op {
        "EQUAL" => "EQUAL",
        "NOT_EQUAL" => "NOT_EQUAL",
        "IN" => "IN",
        "NOT_IN" => "NOT_IN",
        "CONTAINS" => "CONTAINS",
        "NOT_CONTAINS" => "NOT_CONTAINS",
        "REGEX" => "REGEX",
        "GREATER_THAN" => "GT",
        "GREATER_THAN_INCLUSIVE" => "GTE",
        "LESS_THAN" => "LT",
        "LESS_THAN_INCLUSIVE" => "LTE",
        "IS_SET" => "IS_SET",
        "IS_NOT_SET" => "IS_NOT_SET",
        "MODULO" => "MODULO",
        "PERCENTAGE_SPLIT" => "PERCENTAGE_SPLIT",
        _ => return None,
    })
}

fn convert_rule(r: &FsRule, problems: &mut Vec<RuleProblem>) -> Value {
    let ty = match r.ty.as_str() {
        "ALL" | "ANY" | "NONE" => r.ty.clone(),
        other => {
            problems.push(RuleProblem {
                kind: "unknown_rule_type",
                detail: format!("rule type {other:?}"),
            });
            r.ty.clone()
        }
    };
    let conditions: Vec<Value> = r
        .conditions
        .iter()
        .map(|c| {
            let op = match map_operator(&c.operator) {
                Some(op) => op,
                None => {
                    problems.push(RuleProblem { kind: "unknown_operator", detail: format!("operator {:?}", c.operator) });
                    "EQUAL"
                }
            };
            if op == "PERCENTAGE_SPLIT" {
                problems.push(RuleProblem {
                    kind: "percentage_split",
                    detail: format!(
                        "PERCENTAGE_SPLIT {:?}: Vexil hashes the identifier (Edge-style), Flagsmith core hashes the identity's DB id, so cohorts reshuffle",
                        c.value
                    ),
                });
            }
            if op == "REGEX" {
                let pat = c.value.clone().unwrap_or_default();
                if let Err(e) = regex::RegexBuilder::new(&format!("^(?:{pat})")).size_limit(256 * 1024).build() {
                    problems.push(RuleProblem { kind: "invalid_regex", detail: format!("REGEX {pat:?}: {e}") });
                }
            }
            json!({ "property": c.property.clone().unwrap_or_default(), "operator": op, "value": c.value })
        })
        .collect();
    let rules: Vec<Value> = r.rules.iter().map(|c| convert_rule(c, problems)).collect();
    json!({ "type": ty, "conditions": conditions, "rules": rules })
}

/// Flagsmith segments have a list of root rules that must all match; Vexil has one root node.
pub fn convert_segment_rules(roots: &[FsRule]) -> (Value, Vec<RuleProblem>) {
    let mut problems = Vec::new();
    let v = if roots.len() == 1 {
        convert_rule(&roots[0], &mut problems)
    } else {
        let rules: Vec<Value> = roots
            .iter()
            .map(|r| convert_rule(r, &mut problems))
            .collect();
        json!({ "type": "ALL", "conditions": [], "rules": rules })
    };
    (v, problems)
}

// ---------------------------------------------------------------------------------------------
// Proposing decisions
// ---------------------------------------------------------------------------------------------

pub fn propose(src: &Source, now: DateTime<Utc>) -> Decisions {
    let mut d = Decisions {
        source_fingerprint: src.fingerprint(),
        ..Default::default()
    };

    let mut taken = HashSet::new();
    for p in &src.projects {
        d.projects.push(ProjectDecision {
            flagsmith_id: p.id,
            name: p.name.clone(),
            slug: names::unique(&names::slugify(&p.name), '-', &mut taken),
        });
    }
    let project_slug: HashMap<i64, String> = d
        .projects
        .iter()
        .map(|p| (p.flagsmith_id, p.slug.clone()))
        .collect();
    let mut taken_env: HashMap<i64, HashSet<String>> = HashMap::new();
    for e in &src.environments {
        let t = taken_env.entry(e.project_id).or_default();
        d.environments.push(EnvironmentDecision {
            flagsmith_id: e.id,
            project: project_slug[&e.project_id].clone(),
            name: e.name.clone(),
            slug: names::unique(&names::slugify(&e.name), '-', t),
            protected: names::is_protected_name(&e.name),
        });
    }

    let values = values_by_feature(src);
    let mut valid_names: HashMap<i64, HashSet<String>> = HashMap::new();
    for f in &src.features {
        if names::valid_feature_name(&f.name) {
            valid_names
                .entry(f.project_id)
                .or_default()
                .insert(f.name.clone());
        }
    }
    let enabled_anywhere: HashSet<i64> = src
        .states
        .iter()
        .filter(|s| s.enabled)
        .map(|s| s.feature_id)
        .collect();
    for f in &src.features {
        let project = project_slug[&f.project_id].clone();
        let base = |problem| FeatureDecision {
            flagsmith_id: f.id,
            project: project.clone(),
            name: f.name.clone(),
            problem,
            action: None,
            rename_to: None,
            value_kind: None,
            suggested: None,
            note: None,
        };
        if !names::valid_feature_name(&f.name) {
            let t = valid_names.entry(f.project_id).or_default();
            let sug = names::unique(&names::feature_name_suggestion(&f.name), '_', t);
            d.features.push(FeatureDecision {
                rename_to: Some(sug.clone()),
                suggested: Some(format!("rename to {sug}")),
                note: Some(format!(
                    "fails ^[a-z][a-z0-9_]{{1,99}}$; {}. Consumers read flags by name: rename only if none reads this name, else keep_legacy",
                    if enabled_anywhere.contains(&f.id) { "ENABLED in some environment" } else { "off everywhere" }
                )),
                ..base(FeatureProblem::InvalidName)
            });
        }
        if f.ty == "MULTIVARIATE" || f.multivariate_options > 0 {
            d.features.push(FeatureDecision {
                suggested: Some("import_control_value".into()),
                note: Some(format!("{} multivariate options are not supported; only the control value would be imported", f.multivariate_options)),
                ..base(FeatureProblem::Multivariate)
            });
        }
        let vals: Vec<&FsValue> = values
            .get(&f.id)
            .map(|v| v.iter().collect())
            .unwrap_or_default();
        match infer_kind(&f.name, &f.description, &vals) {
            Inference::Kind(_) => {}
            Inference::PercentCandidate => d.features.push(FeatureDecision {
                suggested: Some("int".into()),
                note: Some("all values are integers in 0..=100; pick percent if this is an A/B rollout percentage (same wire format)".into()),
                ..base(FeatureProblem::PercentCandidate)
            }),
            Inference::Mixed(types) => {
                let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
                for v in &vals {
                    *counts.entry(v.type_name()).or_default() += 1;
                }
                d.features.push(FeatureDecision {
                    suggested: Some("string".into()),
                    note: Some(format!(
                        "value types differ across states: {counts:?} ({types:?}); string always works but changes numbers/booleans to strings on the wire"
                    )),
                    ..base(FeatureProblem::MixedTypes)
                });
            }
        }
        // Stale: off everywhere and nothing changed for 180 days.
        let states: Vec<_> = src.states.iter().filter(|s| s.feature_id == f.id).collect();
        let last = states.iter().filter_map(|s| s.updated_at).max();
        if !states.is_empty()
            && states.iter().all(|s| !s.enabled)
            && last.is_some_and(|t| now - t > chrono::Duration::days(180))
        {
            d.features.push(FeatureDecision {
                action: Some("import".into()),
                note: Some(format!(
                    "off everywhere, unchanged since {}",
                    last.unwrap().date_naive()
                )),
                ..base(FeatureProblem::StaleCandidate)
            });
        }
    }

    let mut taken_seg: HashMap<i64, HashSet<String>> = HashMap::new();
    let feature_name: HashMap<i64, &str> = src
        .features
        .iter()
        .map(|f| (f.id, f.name.as_str()))
        .collect();
    for s in &src.segments {
        let display = match s.feature_id.and_then(|fid| feature_name.get(&fid)) {
            Some(fname) => format!("{fname}__{}", s.name),
            None => s.name.clone(),
        };
        let t = taken_seg.entry(s.project_id).or_default();
        let slug = names::unique(&names::segment_slug(&display), '-', t);
        if slug != s.name {
            d.segments.push(SegmentDecision {
                flagsmith_id: s.id,
                project: project_slug[&s.project_id].clone(),
                name: s.name.clone(),
                slug,
            });
        }
        let (_, problems) = convert_segment_rules(&s.rules);
        for (i, p) in problems.iter().enumerate() {
            d.unsupported.push(UnsupportedItem {
                kind: p.kind.to_string(),
                key: format!("segment:{}:{i}", s.id),
                detail: format!(
                    "segment {:?} (project {}): {}",
                    s.name, project_slug[&s.project_id], p.detail
                ),
                action: None,
            });
        }
    }

    let env_label: HashMap<i64, String> = d
        .environments
        .iter()
        .map(|e| (e.flagsmith_id, format!("{}/{}", e.project, e.slug)))
        .collect();
    for p in &src.pending_states {
        d.unsupported.push(UnsupportedItem {
            kind: "scheduled_state".into(),
            key: format!("state:{}", p.id),
            detail: format!(
                "feature {:?} in {}: change scheduled for {:?} is not imported (Vexil has no scheduled changes)",
                feature_name.get(&p.feature_id).copied().unwrap_or("?"),
                env_label.get(&p.environment_id).cloned().unwrap_or_default(),
                p.live_from
            ),
            action: None,
        });
    }
    let seg_ids: HashSet<i64> = src.segments.iter().map(|s| s.id).collect();
    for fsg in &src.feature_segments {
        if !seg_ids.contains(&fsg.segment_id) {
            d.unsupported.push(UnsupportedItem {
                kind: "orphan_override".into(),
                key: format!("feature_segment:{}", fsg.id),
                detail: format!(
                    "segment override {} points at a deleted or foreign segment {}",
                    fsg.id, fsg.segment_id
                ),
                action: None,
            });
        }
    }
    let identity_ids: HashSet<i64> = src.identities.iter().map(|i| i.id).collect();
    for s in src
        .states
        .iter()
        .filter(|s| s.identity_id.is_some_and(|i| !identity_ids.contains(&i)))
    {
        d.unsupported.push(UnsupportedItem {
            kind: "orphan_override".into(),
            key: format!("state:{}", s.id),
            detail: format!("identity override {} points at a missing identity", s.id),
            action: None,
        });
    }
    d
}

fn values_by_feature(src: &Source) -> HashMap<i64, Vec<FsValue>> {
    let mut m: HashMap<i64, Vec<FsValue>> = HashMap::new();
    for s in &src.states {
        if let Some(v) = &s.value {
            m.entry(s.feature_id).or_default().push(v.clone());
        }
    }
    m
}

// ---------------------------------------------------------------------------------------------
// Plan
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct PProject {
    pub id: i64,
    pub slug: String,
    pub name: String,
    pub created_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct PEnvironment {
    pub id: i64,
    pub project_id: i64,
    pub slug: String,
    pub name: String,
    pub description: String,
    pub client_key: String,
    #[serde(skip)]
    pub server_key_hash: Option<Vec<u8>>,
    pub server_key_prefix: Option<String>,
    pub protected: bool,
    pub sort_order: i32,
    pub created_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct PFeature {
    pub id: i64,
    pub project_id: i64,
    pub name: String,
    pub flagsmith_name: String,
    pub legacy_name: bool,
    pub description: String,
    pub value_kind: String,
    pub archived: bool,
    pub created_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct PState {
    pub id: i64,
    pub project_id: i64,
    pub feature_id: i64,
    pub environment_id: i64,
    pub enabled: bool,
    pub value: Option<Value>,
    pub updated_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct PSegment {
    pub id: i64,
    pub project_id: i64,
    pub name: String,
    pub description: String,
    pub rules: Value,
    pub created_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct PSegmentOverride {
    pub id: i64,
    pub project_id: i64,
    pub feature_id: i64,
    pub environment_id: i64,
    pub segment_id: i64,
    pub priority: i32,
    pub enabled: bool,
    pub value: Option<Value>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct PIdentityOverride {
    pub id: i64,
    pub project_id: i64,
    pub feature_id: i64,
    pub environment_id: i64,
    pub identifier: String,
    pub enabled: bool,
    pub value: Option<Value>,
    pub expires_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct PUser {
    pub flagsmith_id: i64,
    pub email: String,
    pub name: String,
    pub org_role: String,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Skipped {
    pub kind: String,
    pub id: i64,
    pub name: String,
    pub reason: String,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Plan {
    pub projects: Vec<PProject>,
    pub environments: Vec<PEnvironment>,
    pub features: Vec<PFeature>,
    pub states: Vec<PState>,
    /// (project, feature, environment) pairs with no Flagsmith state: created disabled, no value.
    pub missing_states: Vec<(i64, i64, i64)>,
    pub segments: Vec<PSegment>,
    pub segment_overrides: Vec<PSegmentOverride>,
    pub identity_overrides: Vec<PIdentityOverride>,
    pub users: Vec<PUser>,
    /// (feature_id, flagsmith user id)
    pub owners: Vec<(i64, i64)>,
    pub skipped: Vec<Skipped>,
    pub renamed: Vec<(i64, String, String)>,
    pub legacy_names: Vec<(i64, String)>,
    pub warnings: Vec<String>,
}

/// Build the plan. With `strict = false` (dry run), undecided items fall back to the suggestion.
pub fn build(
    src: &Source,
    d: &Decisions,
    now: DateTime<Utc>,
    strict: bool,
) -> anyhow::Result<Plan> {
    if strict {
        let open = d.open_items();
        if !open.is_empty() {
            anyhow::bail!(
                "{} open decision(s):\n  - {}",
                open.len(),
                open.join("\n  - ")
            );
        }
    }
    let mut plan = Plan::default();
    let unsupported_action = |key: &str| -> Option<&str> {
        d.unsupported
            .iter()
            .find(|u| u.key == key)
            .and_then(|u| u.action.as_deref())
    };

    // Projects and environments
    for p in &src.projects {
        let slug = d
            .projects
            .iter()
            .find(|x| x.flagsmith_id == p.id)
            .map(|x| x.slug.clone())
            .unwrap_or_else(|| names::slugify(&p.name));
        plan.projects.push(PProject {
            id: p.id,
            slug,
            name: truncate(&p.name, 200),
            created_at: p.created_at,
        });
    }
    let mut order: HashMap<i64, i32> = HashMap::new();
    for e in &src.environments {
        let dec = d.environments.iter().find(|x| x.flagsmith_id == e.id);
        let key = src.server_keys.iter().find(|k| k.environment_id == e.id);
        let extra_keys = src
            .server_keys
            .iter()
            .filter(|k| k.environment_id == e.id)
            .count()
            .saturating_sub(1);
        if extra_keys > 0 {
            plan.warnings.push(format!("environment {}: {extra_keys} older active server key(s) not imported (Vexil keeps one)", e.name));
        }
        if !names::valid_client_key(&e.api_key) {
            anyhow::bail!(
                "environment {} has a client key that Vexil cannot store verbatim",
                e.id
            );
        }
        let n = order.entry(e.project_id).or_default();
        *n += 1;
        plan.environments.push(PEnvironment {
            id: e.id,
            project_id: e.project_id,
            slug: dec
                .map(|x| x.slug.clone())
                .unwrap_or_else(|| names::slugify(&e.name)),
            name: truncate(&e.name, 200),
            description: truncate(&e.description, 4000),
            client_key: e.api_key.clone(),
            server_key_hash: key.map(|k| {
                use sha2::{Digest, Sha256};
                Sha256::digest(k.key.as_bytes()).to_vec()
            }),
            server_key_prefix: key.map(|k| server_key_prefix(&k.key)),
            protected: dec
                .map(|x| x.protected)
                .unwrap_or_else(|| names::is_protected_name(&e.name)),
            sort_order: *n,
            created_at: e.created_at,
        });
    }
    let protected: HashMap<i64, bool> = plan
        .environments
        .iter()
        .map(|e| (e.id, e.protected))
        .collect();

    // Features
    let values = values_by_feature(src);
    let mut kinds: HashMap<i64, String> = HashMap::new();
    let mut skipped_features: HashSet<i64> = HashSet::new();
    for f in &src.features {
        let mut name = f.name.clone();
        let mut legacy = false;
        let mut archived = f.is_archived;
        if let Some(dec) = d.feature(f.id, FeatureProblem::InvalidName) {
            match dec
                .action
                .as_deref()
                .or(if strict { None } else { Some("rename") })
            {
                Some("rename") => {
                    let to = dec
                        .rename_to
                        .clone()
                        .unwrap_or_else(|| names::feature_name_suggestion(&f.name));
                    plan.renamed.push((f.id, f.name.clone(), to.clone()));
                    name = to;
                }
                Some("keep_legacy") => {
                    legacy = true;
                    plan.legacy_names.push((f.id, f.name.clone()));
                }
                _ => {
                    plan.skipped.push(Skipped {
                        kind: "feature".into(),
                        id: f.id,
                        name: f.name.clone(),
                        reason: "invalid name: skip".into(),
                    });
                    skipped_features.insert(f.id);
                    continue;
                }
            }
        }
        if let Some(dec) = d.feature(f.id, FeatureProblem::Multivariate)
            && dec.action.as_deref() == Some("skip")
        {
            plan.skipped.push(Skipped {
                kind: "feature".into(),
                id: f.id,
                name: f.name.clone(),
                reason: "multivariate: skip".into(),
            });
            skipped_features.insert(f.id);
            continue;
        }
        if let Some(dec) = d.feature(f.id, FeatureProblem::StaleCandidate) {
            match dec.action.as_deref() {
                Some("skip") => {
                    plan.skipped.push(Skipped {
                        kind: "feature".into(),
                        id: f.id,
                        name: f.name.clone(),
                        reason: "stale: skip".into(),
                    });
                    skipped_features.insert(f.id);
                    continue;
                }
                Some("import_archived") => archived = true,
                _ => {}
            }
        }
        let vals: Vec<&FsValue> = values
            .get(&f.id)
            .map(|v| v.iter().collect())
            .unwrap_or_default();
        let kind = match infer_kind(&f.name, &f.description, &vals) {
            Inference::Kind(k) => k.to_string(),
            Inference::PercentCandidate => {
                decided_kind(d, f.id, FeatureProblem::PercentCandidate, strict, "int")?
            }
            Inference::Mixed(_) => {
                decided_kind(d, f.id, FeatureProblem::MixedTypes, strict, "string")?
            }
        };
        kinds.insert(f.id, kind.clone());
        plan.features.push(PFeature {
            id: f.id,
            project_id: f.project_id,
            flagsmith_name: f.name.clone(),
            name,
            legacy_name: legacy,
            description: truncate(&f.description, 4000),
            value_kind: kind,
            archived,
            created_at: f.created_at,
        });
    }
    let feature_project: HashMap<i64, i64> =
        plan.features.iter().map(|f| (f.id, f.project_id)).collect();

    // Owners and users
    let owners_set: HashSet<String> = d.users.owners.iter().map(|e| e.to_lowercase()).collect();
    for u in &src.users {
        if !u.active {
            plan.skipped.push(Skipped {
                kind: "user".into(),
                id: u.id,
                name: u.email.clone(),
                reason: "inactive in Flagsmith".into(),
            });
            continue;
        }
        let email = u.email.trim().to_lowercase();
        let full = format!("{} {}", u.first_name.trim(), u.last_name.trim())
            .trim()
            .to_string();
        let name = if full.is_empty() {
            email.split('@').next().unwrap_or("user").to_string()
        } else {
            full
        };
        let org_role = if owners_set.contains(&email) {
            "owner"
        } else if u.role == "ADMIN" {
            "admin"
        } else {
            "member"
        };
        plan.users.push(PUser {
            flagsmith_id: u.id,
            email,
            name: truncate(&name, 200),
            org_role: org_role.into(),
        });
    }
    let active_users: HashSet<i64> = plan.users.iter().map(|u| u.flagsmith_id).collect();
    plan.owners = src
        .owners
        .iter()
        .filter(|(f, u)| feature_project.contains_key(f) && active_users.contains(u))
        .copied()
        .collect();

    // Segments
    let mut skipped_segments: HashSet<i64> = HashSet::new();
    let feature_name: HashMap<i64, &str> = src
        .features
        .iter()
        .map(|f| (f.id, f.name.as_str()))
        .collect();
    for s in &src.segments {
        let (rules, problems) = convert_segment_rules(&s.rules);
        let mut skip = false;
        for (i, p) in problems.iter().enumerate() {
            let key = format!("segment:{}:{i}", s.id);
            match unsupported_action(&key) {
                Some("import") if p.kind == "percentage_split" => {}
                _ => skip = true,
            }
        }
        if skip {
            plan.skipped.push(Skipped {
                kind: "segment".into(),
                id: s.id,
                name: s.name.clone(),
                reason: "unsupported rule (see decisions)".into(),
            });
            skipped_segments.insert(s.id);
            continue;
        }
        let name = d
            .segments
            .iter()
            .find(|x| x.flagsmith_id == s.id)
            .map(|x| x.slug.clone())
            .unwrap_or_else(|| match s.feature_id.and_then(|f| feature_name.get(&f)) {
                Some(f) => names::segment_slug(&format!("{f}__{}", s.name)),
                None => s.name.clone(),
            });
        plan.segments.push(PSegment {
            id: s.id,
            project_id: s.project_id,
            name,
            description: truncate(&s.description, 4000),
            rules,
            created_at: s.created_at,
        });
    }
    let segment_ids: HashSet<i64> = plan.segments.iter().map(|s| s.id).collect();

    // States and overrides
    let fsegs: HashMap<i64, &crate::source::FsFeatureSegment> =
        src.feature_segments.iter().map(|f| (f.id, f)).collect();
    let identities: HashMap<i64, &crate::source::FsIdentity> =
        src.identities.iter().map(|i| (i.id, i)).collect();
    let mut conversion_errors = Vec::new();
    let mut seg_overrides: Vec<(i64, i64, Option<i64>, i64, PSegmentOverride)> = Vec::new();
    let default_ttl = d
        .identity_overrides
        .default_expires_in
        .as_deref()
        .and_then(names::parse_duration);
    for s in &src.states {
        if skipped_features.contains(&s.feature_id) {
            continue;
        }
        let Some(&project_id) = feature_project.get(&s.feature_id) else {
            continue;
        };
        let kind = &kinds[&s.feature_id];
        let value = match convert_value(kind, s.value.as_ref()) {
            Ok(v) => v,
            Err(e) => {
                conversion_errors.push(format!(
                    "feature state {} ({}): {e}",
                    s.id,
                    feature_name.get(&s.feature_id).unwrap_or(&"?")
                ));
                None
            }
        };
        match (s.identity_id, s.feature_segment_id) {
            (None, None) => plan.states.push(PState {
                id: s.id,
                project_id,
                feature_id: s.feature_id,
                environment_id: s.environment_id,
                enabled: s.enabled,
                value,
                updated_at: s.updated_at,
            }),
            (None, Some(fsid)) => {
                let Some(fsg) = fsegs.get(&fsid) else {
                    continue;
                };
                if !segment_ids.contains(&fsg.segment_id) {
                    if !skipped_segments.contains(&fsg.segment_id) {
                        plan.skipped.push(Skipped {
                            kind: "segment_override".into(),
                            id: fsid,
                            name: String::new(),
                            reason: "segment not imported".into(),
                        });
                    }
                    continue;
                }
                seg_overrides.push((
                    s.feature_id,
                    s.environment_id,
                    fsg.priority,
                    fsid,
                    PSegmentOverride {
                        id: fsid,
                        project_id,
                        feature_id: s.feature_id,
                        environment_id: s.environment_id,
                        segment_id: fsg.segment_id,
                        priority: 0,
                        enabled: s.enabled,
                        value,
                    },
                ));
            }
            (Some(iid), _) => {
                let Some(ident) = identities.get(&iid) else {
                    continue;
                };
                if ident.identifier.is_empty() || ident.identifier.chars().count() > 200 {
                    plan.skipped.push(Skipped {
                        kind: "identity_override".into(),
                        id: s.id,
                        name: ident.identifier.chars().take(40).collect(),
                        reason: "identifier longer than 200 chars".into(),
                    });
                    continue;
                }
                let expires_at = match (default_ttl, protected.get(&s.environment_id)) {
                    (Some(ttl), Some(false)) => Some(now + ttl),
                    _ => None,
                };
                plan.identity_overrides.push(PIdentityOverride {
                    id: s.id,
                    project_id,
                    feature_id: s.feature_id,
                    environment_id: s.environment_id,
                    identifier: ident.identifier.clone(),
                    enabled: s.enabled,
                    value,
                    expires_at,
                });
            }
        }
    }
    if !conversion_errors.is_empty() {
        anyhow::bail!(
            "value conversion failed:\n  - {}",
            conversion_errors.join("\n  - ")
        );
    }
    // Re-rank priorities per (feature, env): Flagsmith order is (priority, id); Vexil needs unique 0..n.
    seg_overrides.sort_by_key(|(f, e, p, id, _)| (*f, *e, p.is_none(), *p, *id));
    let mut rank: HashMap<(i64, i64), i32> = HashMap::new();
    for (f, e, _, _, mut so) in seg_overrides {
        let r = rank.entry((f, e)).or_default();
        so.priority = *r;
        *r += 1;
        plan.segment_overrides.push(so);
    }

    // Every (feature, environment) of a project needs a state row.
    let have: HashSet<(i64, i64)> = plan
        .states
        .iter()
        .map(|s| (s.feature_id, s.environment_id))
        .collect();
    for f in &plan.features {
        for e in plan
            .environments
            .iter()
            .filter(|e| e.project_id == f.project_id)
        {
            if !have.contains(&(f.id, e.id)) {
                plan.missing_states.push((f.project_id, f.id, e.id));
                plan.warnings.push(format!(
                    "feature {} has no state in environment {}: created disabled without a value",
                    f.name, e.slug
                ));
            }
        }
    }
    plan.states.sort_by_key(|s| s.id);
    plan.identity_overrides.sort_by_key(|s| s.id);
    Ok(plan)
}

fn decided_kind(
    d: &Decisions,
    id: i64,
    problem: FeatureProblem,
    strict: bool,
    fallback: &str,
) -> anyhow::Result<String> {
    match d.feature(id, problem).and_then(|x| x.value_kind.clone()) {
        Some(k) => Ok(k),
        None if !strict => Ok(fallback.to_string()),
        None => anyhow::bail!("feature {id}: value_kind not decided"),
    }
}

fn truncate(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

/// Display prefix for a Flagsmith server key (`ser.AbCdEf…` → `ser_AbCdEfGh`).
fn server_key_prefix(key: &str) -> String {
    let rest = key.strip_prefix("ser.").unwrap_or(key);
    let tail: String = rest
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(8)
        .collect();
    let p = format!("ser_{tail}");
    if p.len() >= 4 { p } else { "ser_".into() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::FsCondition;

    #[test]
    fn inference() {
        let s = |x: &str| FsValue::Str(x.into());
        assert_eq!(infer_kind("a", "", &[]), Inference::Kind("boolean_only"));
        assert_eq!(
            infer_kind("checkout_ab", "", &[&FsValue::Int(40), &FsValue::Int(0)]),
            Inference::Kind("percent")
        );
        assert_eq!(
            infer_kind("limit", "", &[&FsValue::Int(40)]),
            Inference::PercentCandidate
        );
        assert_eq!(
            infer_kind("limit", "", &[&FsValue::Int(400)]),
            Inference::Kind("int")
        );
        assert_eq!(
            infer_kind("x", "", &[&FsValue::Bool(true)]),
            Inference::Kind("bool")
        );
        assert_eq!(
            infer_kind("w", "", &[&s(r#"{"a":1}"#), &s("[1]")]),
            Inference::Kind("json")
        );
        assert_eq!(
            infer_kind("w", "", &[&s(r#"{"a":1}"#), &s("")]),
            Inference::Kind("string")
        );
        assert_eq!(
            infer_kind("u", "", &[&s("https://x/a.mp4")]),
            Inference::Kind("string")
        );
        assert_eq!(
            infer_kind("u", "", &[&s("de,fr"), &FsValue::Int(1)]),
            Inference::Mixed(vec!["int", "unicode"])
        );
    }

    #[test]
    fn conversion() {
        assert_eq!(
            convert_value("string", Some(&FsValue::Str(String::new()))).unwrap(),
            Some(json!(""))
        );
        assert_eq!(
            convert_value("json", Some(&FsValue::Str(r#"{"a": 1}"#.into()))).unwrap(),
            Some(json!({"a":1}))
        );
        assert_eq!(
            convert_value("percent", Some(&FsValue::Int(50))).unwrap(),
            Some(json!(50))
        );
        assert!(convert_value("percent", Some(&FsValue::Int(150))).is_err());
        assert_eq!(
            convert_value("string", Some(&FsValue::Int(5))).unwrap(),
            Some(json!("5"))
        );
        assert_eq!(
            convert_value("bool", Some(&FsValue::Bool(false))).unwrap(),
            Some(json!(false))
        );
        assert_eq!(
            convert_value("boolean_only", Some(&FsValue::Str("x".into()))).unwrap(),
            None
        );
        assert_eq!(convert_value("int", None).unwrap(), None);
        assert!(convert_value("json", Some(&FsValue::Str("not json".into()))).is_err());
    }

    #[test]
    fn rules() {
        let cond = |op: &str, p: &str, v: &str| FsCondition {
            operator: op.into(),
            property: Some(p.into()),
            value: Some(v.into()),
        };
        let roots = vec![FsRule {
            ty: "ALL".into(),
            conditions: vec![],
            rules: vec![FsRule {
                ty: "ANY".into(),
                conditions: vec![
                    cond("EQUAL", "brand", "a"),
                    cond("GREATER_THAN_INCLUSIVE", "v", "2.0.0:semver"),
                ],
                rules: vec![],
            }],
        }];
        let (v, problems) = convert_segment_rules(&roots);
        assert!(problems.is_empty());
        assert_eq!(
            v,
            json!({"type":"ALL","conditions":[],"rules":[{"type":"ANY","conditions":[
                {"property":"brand","operator":"EQUAL","value":"a"},
                {"property":"v","operator":"GTE","value":"2.0.0:semver"}],"rules":[]}]})
        );
        let two = vec![roots[0].clone(), roots[0].clone()];
        let (v, _) = convert_segment_rules(&two);
        assert_eq!(v["type"], "ALL");
        assert_eq!(v["rules"].as_array().unwrap().len(), 2);

        let bad = vec![FsRule {
            ty: "ALL".into(),
            conditions: vec![
                cond("REGEX", "x", "(?<=a)b"),
                cond("PERCENTAGE_SPLIT", "", "10"),
                cond("WAT", "x", "y"),
            ],
            rules: vec![],
        }];
        let (_, problems) = convert_segment_rules(&bad);
        let kinds: Vec<_> = problems.iter().map(|p| p.kind).collect();
        assert_eq!(
            kinds,
            vec!["invalid_regex", "percentage_split", "unknown_operator"]
        );
    }

    #[test]
    fn prefix() {
        assert_eq!(server_key_prefix("ser.AbCdEfGhIjK"), "ser_AbCdEfGh");
    }
}
