//! Segment match preview, evaluated in the browser while the rule tree is edited.
//!
//! This is the one function to swap for `vexil_core::segment` once that crate's segment API is
//! final, so the UI and the runtime run the exact same matcher. The server's answer
//! (`POST /projects/{p}/segment-test`) stays authoritative and is shown next to this preview.
//!
//! Semantics follow 03-evaluation.md: a missing trait never matches (except `IS_NOT_SET`),
//! `GT`/`GTE`/`LT`/`LTE` compare as string unless `compare_as` is `number` or `semver`, `IN`
//! takes `values` (or a comma-separated `value`), regexes are linear-time (`regex` crate).

use crate::api::types::{Condition, Rule};
use serde_json::{Map, Value};
use std::cmp::Ordering;

#[derive(Clone, Debug, PartialEq)]
pub struct Trace {
    pub result: bool,
    /// Per condition: did it pass.
    pub conditions: Vec<bool>,
    pub children: Vec<Trace>,
}

pub fn evaluate(rule: &Rule, segment_id: i64, identifier: &str, traits: &Map<String, Value>) -> Trace {
    let conditions: Vec<bool> = rule.conditions.iter().map(|c| condition(c, segment_id, identifier, traits)).collect();
    let children: Vec<Trace> = rule.rules.iter().map(|r| evaluate(r, segment_id, identifier, traits)).collect();
    let all = conditions.iter().copied().chain(children.iter().map(|c| c.result));
    let result = match rule.kind.as_str() {
        "ANY" => {
            let v: Vec<bool> = all.collect();
            v.is_empty() || v.iter().any(|b| *b)
        }
        "NONE" => !all.into_iter().any(|b| b),
        _ => all.into_iter().all(|b| b),
    };
    Trace { result, conditions, children }
}

#[cfg_attr(not(feature = "mock"), allow(dead_code))] // used by the mock backend and tests
pub fn matches(rule: &Rule, segment_id: i64, identifier: &str, traits: &Map<String, Value>) -> bool {
    evaluate(rule, segment_id, identifier, traits).result
}

fn as_text(v: &Value) -> Option<String> {
    match v {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        Value::Bool(b) => Some(b.to_string()),
        Value::Number(n) => Some(n.to_string()),
        other => Some(other.to_string()),
    }
}

fn condition(c: &Condition, segment_id: i64, identifier: &str, traits: &Map<String, Value>) -> bool {
    let want = c.value.clone().unwrap_or_default();
    if c.operator == "PERCENTAGE_SPLIT" {
        let pct: f64 = want.trim().parse().unwrap_or(0.0);
        return bucket(segment_id, identifier) < pct;
    }
    let actual = traits.get(&c.trait_key).and_then(as_text);
    match (c.operator.as_str(), actual) {
        ("IS_SET", a) => a.is_some(),
        ("IS_NOT_SET", a) => a.is_none(),
        (_, None) => false,
        ("EQUAL", Some(a)) => eq(&a, &want),
        ("NOT_EQUAL", Some(a)) => !eq(&a, &want),
        ("IN", Some(a)) => list(c).iter().any(|x| x == &a),
        ("NOT_IN", Some(a)) => !list(c).iter().any(|x| x == &a),
        ("CONTAINS", Some(a)) => a.contains(&want),
        ("REGEX", Some(a)) => regex::RegexBuilder::new(&want).size_limit(1 << 20).build().is_ok_and(|r| r.is_match(&a)),
        (op @ ("GT" | "GTE" | "LT" | "LTE"), Some(a)) => {
            let ord = compare(&a, &want, c.compare_as.as_deref().unwrap_or("string"));
            match (op, ord) {
                (_, None) => false,
                ("GT", Some(o)) => o == Ordering::Greater,
                ("GTE", Some(o)) => o != Ordering::Less,
                ("LT", Some(o)) => o == Ordering::Less,
                (_, Some(o)) => o != Ordering::Greater,
            }
        }
        _ => false,
    }
}

fn eq(a: &str, b: &str) -> bool {
    match (a.parse::<f64>(), b.parse::<f64>()) {
        (Ok(x), Ok(y)) => x == y,
        _ => a == b,
    }
}

fn list(c: &Condition) -> Vec<String> {
    if !c.values.is_empty() {
        c.values.clone()
    } else {
        c.value.clone().unwrap_or_default().split(',').map(|s| s.trim().to_string()).collect()
    }
}

fn compare(a: &str, b: &str, how: &str) -> Option<Ordering> {
    match how {
        "number" => a.trim().parse::<f64>().ok()?.partial_cmp(&b.trim().parse::<f64>().ok()?),
        "semver" => Some(semver_key(a)?.cmp(&semver_key(b.trim_end_matches(":semver"))?)),
        _ => Some(a.cmp(b)),
    }
}

fn semver_key(v: &str) -> Option<(u64, u64, u64)> {
    let core = v.trim().trim_start_matches('v').split(['-', '+']).next()?;
    let mut it = core.split('.').map(|p| p.parse::<u64>());
    Some((it.next()?.ok()?, it.next().unwrap_or(Ok(0)).ok()?, it.next().unwrap_or(Ok(0)).ok()?))
}

/// 0..100 bucket for `PERCENTAGE_SPLIT`. Approximation for the preview (FNV-1a); the runtime
/// uses Flagsmith's MD5-based hashing and the server's answer wins.
fn bucket(segment_id: i64, identifier: &str) -> f64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in format!("{segment_id},{identifier}").bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100_0000_01b3);
    }
    (h % 10_000) as f64 / 100.0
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
    if rule.kind == "NONE" { format!("not ({s})") } else { s }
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
        let Some((k, v)) = line.split_once('=') else { continue };
        let (k, v) = (k.trim(), v.trim());
        if k.is_empty() {
            continue;
        }
        let val = if v == "true" || v == "false" {
            Value::Bool(v == "true")
        } else if let Ok(n) = v.parse::<i64>() {
            Value::from(n)
        } else if let Ok(f) = v.parse::<f64>() {
            serde_json::Number::from_f64(f).map(Value::Number).unwrap_or_else(|| Value::String(v.into()))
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
        Condition { trait_key: t.into(), operator: op.into(), value: Some(v.into()), ..Default::default() }
    }

    #[test]
    fn brand_segment() {
        let rule = Rule { kind: "ALL".into(), conditions: vec![], rules: vec![Rule { kind: "ANY".into(), conditions: vec![cond("brand", "EQUAL", "a")], rules: vec![] }] };
        assert!(matches(&rule, 1, "brand:a", &parse_traits("brand=a")));
        assert!(!matches(&rule, 1, "brand:b", &parse_traits("brand=b")));
        assert!(!matches(&rule, 1, "x", &parse_traits("")));
    }

    #[test]
    fn missing_trait_never_matches_not_equal() {
        let rule = Rule { kind: "ALL".into(), conditions: vec![cond("brand", "NOT_EQUAL", "a")], rules: vec![] };
        assert!(!matches(&rule, 1, "x", &parse_traits("")));
    }

    #[test]
    fn semver_compare() {
        let mut c = cond("app_version", "GTE", "3.18.0");
        c.compare_as = Some("semver".into());
        let rule = Rule { kind: "ALL".into(), conditions: vec![c], rules: vec![] };
        assert!(matches(&rule, 1, "x", &parse_traits("app_version=3.20.1")));
        assert!(!matches(&rule, 1, "x", &parse_traits("app_version=3.9.9")));
    }
}
