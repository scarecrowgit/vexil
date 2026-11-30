//! `import-decisions.yaml`: every ambiguous or non-conforming item, for a human to decide
//! (08-migration.md §1.5). The importer generates it, keeps existing answers on re-generation,
//! and refuses to apply while any item is open.

use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Decisions {
    #[serde(default)]
    pub source_fingerprint: String,
    #[serde(default)]
    pub projects: Vec<ProjectDecision>,
    #[serde(default)]
    pub environments: Vec<EnvironmentDecision>,
    #[serde(default)]
    pub features: Vec<FeatureDecision>,
    #[serde(default)]
    pub segments: Vec<SegmentDecision>,
    #[serde(default)]
    pub identity_overrides: IdentityOverrideDefaults,
    #[serde(default)]
    pub unsupported: Vec<UnsupportedItem>,
    #[serde(default)]
    pub users: UsersDecision,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ProjectDecision {
    pub flagsmith_id: i64,
    pub name: String,
    /// Proposed from the name; edit to taste (must match `^[a-z0-9][a-z0-9-]{0,62}$`).
    pub slug: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct EnvironmentDecision {
    pub flagsmith_id: i64,
    pub project: String,
    pub name: String,
    pub slug: String,
    /// Proposed `true` for names matching prod|production|live.
    pub protected: bool,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum FeatureProblem {
    /// Name fails `^[a-z][a-z0-9_]{1,99}$`. action: rename | skip | keep_legacy.
    InvalidName,
    /// All values are ints in 0..=100 but nothing says "rollout". value_kind: int | percent.
    PercentCandidate,
    /// Values of different types across states. value_kind: string | int | bool | json | percent.
    MixedTypes,
    /// Multivariate feature. action: import_control_value | skip.
    Multivariate,
    /// Off everywhere and unchanged for 180+ days. action: import | skip | import_archived.
    StaleCandidate,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FeatureDecision {
    pub flagsmith_id: i64,
    pub project: String,
    pub name: String,
    pub problem: FeatureProblem,
    /// For invalid_name / multivariate / stale_candidate. `null` = undecided.
    #[serde(default)]
    pub action: Option<String>,
    /// For action = rename.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rename_to: Option<String>,
    /// For percent_candidate / mixed_types. `null` = undecided.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value_kind: Option<String>,
    /// What the importer suggests (copy into `action`/`value_kind` to accept).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggested: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SegmentDecision {
    pub flagsmith_id: i64,
    pub project: String,
    pub name: String,
    /// Vexil segment name (`^[a-z0-9][a-z0-9_.-]{0,99}$`), proposed from the Flagsmith name.
    pub slug: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct IdentityOverrideDefaults {
    /// e.g. "30d", "12h". Applied to imported identity overrides in non-protected environments.
    #[serde(default)]
    pub default_expires_in: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct UnsupportedItem {
    /// scheduled_state | percentage_split | invalid_regex | unknown_operator | orphan_override
    pub kind: String,
    /// Stable key, e.g. "state:123", "segment:7".
    pub key: String,
    pub detail: String,
    /// skip | abort | import (percentage_split only). `null` = undecided.
    #[serde(default)]
    pub action: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct UsersDecision {
    /// E-mails of users who become org owners. Others: Flagsmith ADMIN → admin, USER → member.
    #[serde(default)]
    pub owners: Vec<String>,
}

const FEATURE_ACTIONS: &[(FeatureProblem, &[&str])] = &[
    (
        FeatureProblem::InvalidName,
        &["rename", "skip", "keep_legacy"],
    ),
    (
        FeatureProblem::Multivariate,
        &["import_control_value", "skip"],
    ),
    (
        FeatureProblem::StaleCandidate,
        &["import", "skip", "import_archived"],
    ),
];
pub const VALUE_KINDS: &[&str] = &["boolean_only", "bool", "int", "percent", "string", "json"];

impl Decisions {
    pub fn load(path: &Path) -> Result<Option<Self>> {
        match std::fs::read_to_string(path) {
            Ok(s) => {
                let mut d: Self = serde_norway::from_str(&s)
                    .with_context(|| format!("parsing {}", path.display()))?;
                d.normalize();
                Ok(Some(d))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    /// The generated file shows only `action: null` for every item, so for the value-kind
    /// problems (`percent_candidate`, `mixed_types`) a value written into `action` is read as
    /// the `value_kind` answer.
    pub fn normalize(&mut self) {
        for f in &mut self.features {
            if matches!(
                f.problem,
                FeatureProblem::PercentCandidate | FeatureProblem::MixedTypes
            ) && f.value_kind.is_none()
            {
                f.value_kind = f.action.take();
            }
        }
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        let header = "# import-decisions.yaml — generated by `vexil import flagsmith`, edited by a human.\n\
                      # Items with `action: null` / `value_kind: null` are open; the importer refuses to apply\n\
                      # until every one is decided. Re-running keeps your answers.\n";
        let body = serde_norway::to_string(self)?;
        std::fs::write(path, format!("{header}{body}"))
            .with_context(|| format!("writing {}", path.display()))
    }

    pub fn feature(&self, id: i64, problem: FeatureProblem) -> Option<&FeatureDecision> {
        self.features
            .iter()
            .find(|d| d.flagsmith_id == id && d.problem == problem)
    }

    /// Keep the human's answers from `old` for items that still exist in `self` (freshly proposed).
    pub fn merge_answers(&mut self, old: &Decisions) {
        for p in &mut self.projects {
            if let Some(o) = old
                .projects
                .iter()
                .find(|o| o.flagsmith_id == p.flagsmith_id)
            {
                p.slug = o.slug.clone();
            }
        }
        for e in &mut self.environments {
            if let Some(o) = old
                .environments
                .iter()
                .find(|o| o.flagsmith_id == e.flagsmith_id)
            {
                e.slug = o.slug.clone();
                e.protected = o.protected;
            }
        }
        for f in &mut self.features {
            if let Some(o) = old
                .features
                .iter()
                .find(|o| o.flagsmith_id == f.flagsmith_id && o.problem == f.problem)
            {
                f.action = o.action.clone();
                f.rename_to = o.rename_to.clone();
                if o.value_kind.is_some() {
                    f.value_kind = o.value_kind.clone();
                }
            }
        }
        for s in &mut self.segments {
            if let Some(o) = old
                .segments
                .iter()
                .find(|o| o.flagsmith_id == s.flagsmith_id)
            {
                s.slug = o.slug.clone();
            }
        }
        for u in &mut self.unsupported {
            if let Some(o) = old
                .unsupported
                .iter()
                .find(|o| o.key == u.key && o.kind == u.kind)
            {
                u.action = o.action.clone();
            }
        }
        self.identity_overrides = old.identity_overrides.clone();
        self.users = old.users.clone();
    }

    /// Human-readable list of undecided or invalid answers. Empty = ready to apply.
    pub fn open_items(&self) -> Vec<String> {
        let mut out = Vec::new();
        for f in &self.features {
            let label = format!("features[{}] {} ({:?})", f.flagsmith_id, f.name, f.problem);
            match f.problem {
                FeatureProblem::PercentCandidate | FeatureProblem::MixedTypes => {
                    match f.value_kind.as_deref() {
                        None => out.push(format!("{label}: value_kind is not decided")),
                        Some(k) if !VALUE_KINDS.contains(&k) => {
                            out.push(format!("{label}: unknown value_kind {k:?}"))
                        }
                        Some(_) => {}
                    }
                }
                p => {
                    let allowed = FEATURE_ACTIONS
                        .iter()
                        .find(|(q, _)| *q == p)
                        .map(|(_, a)| *a)
                        .unwrap_or(&[]);
                    match f.action.as_deref() {
                        None => out.push(format!(
                            "{label}: action is not decided ({})",
                            allowed.join(" | ")
                        )),
                        Some(a) if !allowed.contains(&a) => out.push(format!(
                            "{label}: action {a:?} is not one of {}",
                            allowed.join(" | ")
                        )),
                        Some("rename") => match f.rename_to.as_deref() {
                            None => out.push(format!("{label}: rename_to is missing")),
                            Some(n) if !crate::names::valid_feature_name(n) => out.push(format!(
                                "{label}: rename_to {n:?} is not a valid feature name"
                            )),
                            Some(_) => {}
                        },
                        Some(_) => {}
                    }
                }
            }
        }
        for u in &self.unsupported {
            let allowed: &[&str] = if u.kind == "percentage_split" {
                &["import", "skip", "abort"]
            } else {
                &["skip", "abort"]
            };
            match u.action.as_deref() {
                None => out.push(format!(
                    "unsupported[{}] {}: action is not decided ({})",
                    u.key,
                    u.kind,
                    allowed.join(" | ")
                )),
                Some(a) if !allowed.contains(&a) => {
                    out.push(format!("unsupported[{}]: action {a:?} not allowed", u.key))
                }
                Some("abort") => out.push(format!(
                    "unsupported[{}] {}: action is abort",
                    u.key, u.kind
                )),
                Some(_) => {}
            }
        }
        for p in &self.projects {
            if !crate::names::valid_slug(&p.slug) {
                out.push(format!(
                    "projects[{}]: slug {:?} is invalid",
                    p.flagsmith_id, p.slug
                ));
            }
        }
        for e in &self.environments {
            if !crate::names::valid_slug(&e.slug) {
                out.push(format!(
                    "environments[{}]: slug {:?} is invalid",
                    e.flagsmith_id, e.slug
                ));
            }
        }
        for s in &self.segments {
            if !crate::names::valid_segment_name(&s.slug) {
                out.push(format!(
                    "segments[{}]: slug {:?} is invalid",
                    s.flagsmith_id, s.slug
                ));
            }
        }
        if let Some(d) = &self.identity_overrides.default_expires_in
            && crate::names::parse_duration(d).is_none()
        {
            out.push(format!(
                "identity_overrides.default_expires_in {d:?} is not like 30d / 12h / 90m"
            ));
        }
        // Duplicate slugs.
        let mut seen = std::collections::HashSet::new();
        for p in &self.projects {
            if !seen.insert(p.slug.clone()) {
                out.push(format!("projects: slug {:?} is used twice", p.slug));
            }
        }
        let mut seen = std::collections::HashSet::new();
        for e in &self.environments {
            if !seen.insert((e.project.clone(), e.slug.clone())) {
                out.push(format!(
                    "environments: slug {:?} is used twice in project {:?}",
                    e.slug, e.project
                ));
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fd(id: i64, problem: FeatureProblem) -> FeatureDecision {
        FeatureDecision {
            flagsmith_id: id,
            project: "site".into(),
            name: "x".into(),
            problem,
            action: None,
            rename_to: None,
            value_kind: None,
            suggested: None,
            note: None,
        }
    }

    #[test]
    fn open_items_and_merge() {
        let mut d = Decisions {
            features: vec![
                fd(1, FeatureProblem::InvalidName),
                fd(2, FeatureProblem::PercentCandidate),
            ],
            ..Default::default()
        };
        assert_eq!(d.open_items().len(), 2);
        let mut answered = d.clone();
        answered.features[0].action = Some("rename".into());
        answered.features[0].rename_to = Some("Bad-Name".into());
        answered.features[1].value_kind = Some("percent".into());
        assert_eq!(
            answered.open_items().len(),
            1,
            "{:?}",
            answered.open_items()
        );
        answered.features[0].rename_to = Some("good_name".into());
        assert!(answered.open_items().is_empty());

        d.features.push(fd(3, FeatureProblem::InvalidName));
        d.merge_answers(&answered);
        assert_eq!(d.features[0].rename_to.as_deref(), Some("good_name"));
        assert_eq!(d.features[1].value_kind.as_deref(), Some("percent"));
        assert_eq!(d.open_items().len(), 1);
    }

    #[test]
    fn action_is_value_kind_for_type_problems() {
        let mut d = Decisions::default();
        let mut f = fd(7, FeatureProblem::MixedTypes);
        f.action = Some("percent".into());
        d.features.push(f);
        d.normalize();
        assert_eq!(d.features[0].value_kind.as_deref(), Some("percent"));
        assert!(d.features[0].action.is_none());
        assert!(d.open_items().is_empty());
    }

    #[test]
    fn yaml_roundtrip() {
        let d = Decisions {
            source_fingerprint: "sha256:00".into(),
            features: vec![fd(1, FeatureProblem::MixedTypes)],
            unsupported: vec![UnsupportedItem {
                kind: "scheduled_state".into(),
                key: "state:9".into(),
                detail: "x".into(),
                action: None,
            }],
            ..Default::default()
        };
        let dir = std::env::temp_dir().join(format!("vexil-dec-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("d.yaml");
        d.save(&p).unwrap();
        let back = Decisions::load(&p).unwrap().unwrap();
        assert_eq!(back, d);
        let text = std::fs::read_to_string(&p).unwrap();
        assert!(text.contains("action: null"), "{text}");
        std::fs::remove_dir_all(dir).ok();
    }
}
