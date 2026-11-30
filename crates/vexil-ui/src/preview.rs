//! Segment match preview, evaluated in the browser while the rule tree is edited.
//!
//! The matcher is `vexil_core::segment`, the same code the runtime and the Admin API run; the
//! rule tree goes through `vexil_core::rules_api` exactly as the server stores it. The server's
//! answer (`POST /projects/{p}/segment-test`) is still shown next to this preview.

use crate::api::types::{Condition, Rule};
use serde_json::{Map, Value};
use vexil_core::segment::{CompiledSegment, RuleNode};
use vexil_core::traits::{Trait, TraitValue};

pub use vexil_core::segment::Trace;

/// The UI rule tree as `vexil-core` reads it (via the API ⇄ storage conversion).
fn compile(rule: &Rule, segment_id: i64) -> Result<CompiledSegment, String> {
    let api = serde_json::to_value(rule).map_err(|e| e.to_string())?;
    let stored = vexil_core::rules_api::to_storage(&api)?;
    let tree = RuleNode::from_json(&stored).map_err(|e| e.to_string())?;
    CompiledSegment::compile_tree(segment_id, "preview", &tree).map_err(|e| e.to_string())
}

fn to_traits(traits: &Map<String, Value>) -> Vec<Trait> {
    traits
        .iter()
        .filter_map(|(k, v)| {
            TraitValue::from_json(v)
                .ok()
                .map(|tv| Trait::new(k.clone(), tv))
        })
        .collect()
}

/// Empty trace with the tree's shape (every condition false): used while a draft does not compile.
fn empty(rule: &Rule) -> Trace {
    Trace {
        result: false,
        conditions: vec![false; rule.conditions.len()],
        children: rule.rules.iter().map(empty).collect(),
    }
}

/// Per-condition trace. `PERCENTAGE_SPLIT` needs the environment's client key; the preview
/// has none, so the server's answer is authoritative for that operator.
pub fn evaluate(
    rule: &Rule,
    segment_id: i64,
    identifier: &str,
    traits: &Map<String, Value>,
) -> Trace {
    match compile(rule, segment_id) {
        Ok(seg) => {
            let id = (!identifier.is_empty()).then_some(identifier);
            seg.trace(id, "", &to_traits(traits))
        }
        Err(_) => empty(rule),
    }
}

/// Draft validation message from `vexil-core` (same checks as the server), if any.
#[allow(dead_code)]
pub fn error(rule: &Rule) -> Option<String> {
    compile(rule, 0).err()
}

#[cfg_attr(not(feature = "mock"), allow(dead_code))] // used by the mock backend and tests
pub fn matches(
    rule: &Rule,
    segment_id: i64,
    identifier: &str,
    traits: &Map<String, Value>,
) -> bool {
    evaluate(rule, segment_id, identifier, traits).result
}

fn list(c: &Condition) -> Vec<String> {
    if !c.values.is_empty() {
        c.values.clone()
    } else {
        c.value
            .clone()
            .unwrap_or_default()
            .split(',')
            .map(|s| s.trim().to_string())
            .collect()
    }
}

/// Short summary of a rule for tables: `brand = a`, `country in (de, at) and …`.
pub fn summary(rule: &Rule) -> String {
    let mut parts: Vec<String> = rule.conditions.iter().map(cond_text).collect();
    parts.extend(rule.rules.iter().map(|r| format!("({})", summary(r))));
    let sep = match rule.kind.as_str() {
        "ANY" => " or ",
        _ => " and ",
    };
    let s = parts.join(sep);
    if rule.kind == "NONE" {
        format!("not ({s})")
    } else {
        s
    }
}

pub fn cond_text(c: &Condition) -> String {
    let v = c.value.clone().unwrap_or_default();
    match c.operator.as_str() {
        "EQUAL" => format!("{} = {v}", c.trait_key),
        "NOT_EQUAL" => format!("{} ≠ {v}", c.trait_key),
        "IN" => format!("{} in ({})", c.trait_key, list(c).join(", ")),
        "NOT_IN" => format!("{} not in ({})", c.trait_key, list(c).join(", ")),
        "CONTAINS" => format!("{} contains {v}", c.trait_key),
        "REGEX" => format!("{} ~ /{v}/", c.trait_key),
        "GT" => format!("{} > {v}", c.trait_key),
        "GTE" => format!("{} ≥ {v}", c.trait_key),
        "LT" => format!("{} < {v}", c.trait_key),
        "LTE" => format!("{} ≤ {v}", c.trait_key),
        "IS_SET" => format!("{} is set", c.trait_key),
        "IS_NOT_SET" => format!("{} is not set", c.trait_key),
        "PERCENTAGE_SPLIT" => format!("{v}% of identities"),
        op => format!("{} {op} {v}", c.trait_key),
    }
}

/// Parse `key=value` lines into typed traits (numbers and true/false become JSON numbers/booleans).
pub fn parse_traits(text: &str) -> Map<String, Value> {
    let mut m = Map::new();
    for line in text.lines() {
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let (k, v) = (k.trim(), v.trim());
        if k.is_empty() {
            continue;
        }
        let val = if v == "true" || v == "false" {
            Value::Bool(v == "true")
        } else if let Ok(n) = v.parse::<i64>() {
            Value::from(n)
        } else if let Ok(f) = v.parse::<f64>() {
            serde_json::Number::from_f64(f)
                .map(Value::Number)
                .unwrap_or_else(|| Value::String(v.into()))
        } else {
            Value::String(v.to_string())
        };
        m.insert(k.to_string(), val);
    }
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cond(t: &str, op: &str, v: &str) -> Condition {
        Condition {
            trait_key: t.into(),
            operator: op.into(),
            value: Some(v.into()),
            ..Default::default()
        }
    }

    #[test]
    fn brand_segment() {
        let rule = Rule {
            kind: "ALL".into(),
            conditions: vec![],
            rules: vec![Rule {
                kind: "ANY".into(),
                conditions: vec![cond("brand", "EQUAL", "a")],
                rules: vec![],
            }],
        };
        assert!(matches(&rule, 1, "brand:a", &parse_traits("brand=a")));
        assert!(!matches(&rule, 1, "brand:b", &parse_traits("brand=b")));
        assert!(!matches(&rule, 1, "x", &parse_traits("")));
    }

    #[test]
    fn missing_trait_never_matches_not_equal() {
        let rule = Rule {
            kind: "ALL".into(),
            conditions: vec![cond("brand", "NOT_EQUAL", "a")],
            rules: vec![],
        };
        assert!(!matches(&rule, 1, "x", &parse_traits("")));
    }

    #[test]
    fn semver_compare() {
        let mut c = cond("app_version", "GTE", "3.18.0");
        c.compare_as = Some("semver".into());
        let rule = Rule {
            kind: "ALL".into(),
            conditions: vec![c],
            rules: vec![],
        };
        assert!(matches(&rule, 1, "x", &parse_traits("app_version=3.20.1")));
        assert!(!matches(&rule, 1, "x", &parse_traits("app_version=3.9.9")));
    }
}
