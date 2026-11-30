//! Input validation on top of `vexil-core`: names, values (+ JSON Schema), segment rules in the
//! API shape (`trait`, `values`, `compare_as`) ⇄ the stored Flagsmith shape (`property`, `value`).

use std::str::FromStr;

use serde_json::{Map, Value, json};
use vexil_core::segment::{self, CompiledSegment, RuleNode};
use vexil_core::traits::{self, Trait, TraitValue};
use vexil_core::value::{self, ValueKind};

use crate::error::{ApiError, ApiResult};

pub fn feature_name(name: &str) -> ApiResult<()> {
    vexil_core::names::validate_feature_name(name).map_err(|_| {
        let suggestion = suggest_feature_name(name);
        ApiError::invalid_name(format!(
            "feature name {name:?} must match ^[a-z][a-z0-9_]{{1,99}}$"
        ))
        .with("suggestion", suggestion)
    })
}

/// `account_page_enabled.` → `account_page_enabled`, `Promo-Video` → `promo_video`.
pub fn suggest_feature_name(name: &str) -> Option<String> {
    let mut s: String = name
        .to_ascii_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    while s.contains("__") {
        s = s.replace("__", "_");
    }
    let s = s
        .trim_matches('_')
        .trim_start_matches(|c: char| c.is_ascii_digit())
        .to_owned();
    let s: String = s.chars().take(100).collect();
    vexil_core::names::validate_feature_name(&s)
        .is_ok()
        .then_some(s)
}

pub fn slug(s: &str, what: &str) -> ApiResult<()> {
    vexil_core::names::validate_env_slug(s).map_err(|_| {
        ApiError::invalid_name(format!(
            "{what} {s:?} must match ^[a-z0-9][a-z0-9-]{{0,62}}$"
        ))
    })
}

pub fn segment_name(s: &str) -> ApiResult<()> {
    vexil_core::names::validate_segment_name(s).map_err(|_| {
        ApiError::invalid_name(format!(
            "segment name {s:?} must match ^[a-z0-9][a-z0-9_.-]{{0,99}}$"
        ))
    })
}

pub fn value_kind(s: &str) -> ApiResult<ValueKind> {
    ValueKind::from_str(s)
        .map_err(|_| ApiError::validation_at("/value_kind", format!("unknown value kind {s:?}")))
}

pub fn value_schema(kind: ValueKind, schema: &Option<Value>) -> ApiResult<()> {
    let Some(s) = schema else { return Ok(()) };
    if !kind.allows_schema() {
        return Err(ApiError::validation_at(
            "/value_schema",
            "a JSON Schema is only allowed for string and json flags",
        ));
    }
    if !s.is_object() {
        return Err(ApiError::validation_at(
            "/value_schema",
            "must be a JSON object",
        ));
    }
    if s.to_string().len() > 64 * 1024 {
        return Err(ApiError::validation_at(
            "/value_schema",
            "schema is larger than 64 KB",
        ));
    }
    jsonschema::validator_for(s)
        .map_err(|e| ApiError::validation_at("/value_schema", e.to_string()))?;
    Ok(())
}

/// Validates a value against its kind and the optional JSON Schema (D8, 05 §9).
pub fn value(kind: ValueKind, schema: Option<&Value>, v: &Option<Value>) -> ApiResult<()> {
    value::validate(kind, v)
        .map_err(|e| ApiError::value_invalid(format!("{e} (value_kind {kind})")))?;
    if let (Some(schema), Some(v)) = (schema, v) {
        let validator = jsonschema::validator_for(schema)
            .map_err(|e| ApiError::value_invalid(format!("feature JSON Schema is invalid: {e}")))?;
        let errors: Vec<Value> = validator
            .iter_errors(v)
            .take(20)
            .map(|e| json!({ "path": e.instance_path().to_string(), "message": e.to_string() }))
            .collect();
        if !errors.is_empty() {
            return Err(
                ApiError::value_invalid("value does not match the feature's JSON Schema")
                    .with("errors", errors),
            );
        }
    }
    Ok(())
}

pub fn comment(c: &Option<String>) -> ApiResult<()> {
    if c.as_ref().is_some_and(|c| c.chars().count() > 1000) {
        return Err(ApiError::validation_at(
            "/comment",
            "at most 1000 characters",
        ));
    }
    Ok(())
}

pub fn has_comment(c: &Option<String>) -> bool {
    c.as_ref().is_some_and(|c| c.trim().chars().count() >= 3)
}

/// Converts an API rule tree to the stored shape and validates it with `vexil-core`.
pub fn rules_to_storage(api: &Value) -> ApiResult<Value> {
    let stored = convert_node(api, 0)?;
    let tree = RuleNode::from_json(&stored)
        .map_err(|e| ApiError::validation_at("/rules", e.to_string()))?;
    segment::validate(&tree).map_err(|e| ApiError::validation_at("/rules", e.to_string()))?;
    if tree.depth() > 4 {
        return Err(ApiError::validation_at(
            "/rules",
            "rule tree is deeper than 4 levels",
        ));
    }
    serde_json::to_value(&tree).map_err(ApiError::from)
}

fn convert_node(v: &Value, depth: usize) -> ApiResult<Value> {
    if depth > 8 {
        return Err(ApiError::validation_at("/rules", "rule tree is too deep"));
    }
    let o = v
        .as_object()
        .ok_or_else(|| ApiError::validation_at("/rules", "a rule must be an object"))?;
    let ty = o
        .get("type")
        .cloned()
        .unwrap_or(Value::String("ALL".into()));
    let mut conditions = Vec::new();
    for c in o
        .get("conditions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        conditions.push(convert_condition(c)?);
    }
    let mut rules = Vec::new();
    for r in o
        .get("rules")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        rules.push(convert_node(r, depth + 1)?);
    }
    Ok(json!({ "type": ty, "conditions": conditions, "rules": rules }))
}

fn convert_condition(c: &Value) -> ApiResult<Value> {
    let o = c
        .as_object()
        .ok_or_else(|| ApiError::validation_at("/rules", "a condition must be an object"))?;
    let property = o
        .get("trait")
        .or_else(|| o.get("property"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let operator = o.get("operator").cloned().unwrap_or(Value::Null);
    let mut value: Option<String> = match o.get("value") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.clone()),
        Some(other) => Some(other.to_string()),
    };
    if let Some(values) = o.get("values").and_then(Value::as_array) {
        let list: Vec<String> = values
            .iter()
            .map(|v| {
                v.as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| v.to_string())
            })
            .collect();
        value = Some(if list.iter().any(|s| s.contains(',')) {
            serde_json::to_string(&list)?
        } else {
            list.join(",")
        });
    }
    if o.get("compare_as").and_then(Value::as_str) == Some("semver")
        && let Some(v) = &value
        && !v.ends_with(":semver")
    {
        value = Some(format!("{v}:semver"));
    }
    let mut m = Map::new();
    m.insert("property".into(), Value::String(property));
    m.insert("operator".into(), operator);
    m.insert("value".into(), value.map_or(Value::Null, Value::String));
    Ok(Value::Object(m))
}

/// Stored rule tree → API shape (`trait`, `values`, `compare_as`).
pub fn rules_to_api(stored: &Value) -> Value {
    let Some(o) = stored.as_object() else {
        return stored.clone();
    };
    let conditions: Vec<Value> = o
        .get("conditions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(condition_to_api)
        .collect();
    let rules: Vec<Value> = o
        .get("rules")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(rules_to_api)
        .collect();
    json!({ "type": o.get("type").cloned().unwrap_or(Value::Null), "conditions": conditions, "rules": rules })
}

fn condition_to_api(c: &Value) -> Value {
    let property = c
        .get("property")
        .or_else(|| c.get("property_"))
        .cloned()
        .unwrap_or(Value::Null);
    let op = c
        .get("operator")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let raw = c.get("value").and_then(Value::as_str).map(str::to_owned);
    let mut out = Map::new();
    out.insert("trait".into(), property);
    out.insert("operator".into(), Value::String(op.clone()));
    match (op.as_str(), raw) {
        ("IN" | "NOT_IN", Some(v)) => {
            let list: Vec<String> = if v.trim_start().starts_with('[') {
                serde_json::from_str(&v)
                    .unwrap_or_else(|_| v.split(',').map(str::to_owned).collect())
            } else {
                v.split(',').map(str::to_owned).collect()
            };
            out.insert("value".into(), Value::String(v));
            out.insert("values".into(), json!(list));
        }
        (_, Some(v)) if v.ends_with(":semver") => {
            out.insert(
                "value".into(),
                Value::String(v.trim_end_matches(":semver").to_owned()),
            );
            out.insert("compare_as".into(), Value::String("semver".into()));
        }
        (_, v) => {
            out.insert("value".into(), v.map_or(Value::Null, Value::String));
        }
    }
    Value::Object(out)
}

/// Request traits: `{"brand":"a"}` (API shape) or `[{"trait_key":..,"trait_value":..}]`.
pub fn traits(v: &Option<Value>) -> ApiResult<Vec<Trait>> {
    let mut out = Vec::new();
    match v {
        None | Some(Value::Null) => {}
        Some(Value::Object(m)) => {
            for (k, val) in m {
                out.push(one_trait(k, val)?);
            }
        }
        Some(Value::Array(a)) => {
            for t in a {
                let k = t.get("trait_key").and_then(Value::as_str).unwrap_or("");
                out.push(one_trait(k, t.get("trait_value").unwrap_or(&Value::Null))?);
            }
        }
        Some(_) => {
            return Err(ApiError::validation_at(
                "/traits",
                "traits must be an object",
            ));
        }
    }
    traits::normalize(out).map_err(|e| ApiError::validation_at("/traits", e.to_string()))
}

fn one_trait(k: &str, v: &Value) -> ApiResult<Trait> {
    traits::validate_trait_key(k)
        .map_err(|e| ApiError::validation_at(&format!("/traits/{k}"), e.to_string()))?;
    let tv = TraitValue::from_json(v)
        .map_err(|e| ApiError::validation_at(&format!("/traits/{k}"), e.to_string()))?;
    Ok(Trait::new(k, tv))
}

pub fn identifier(id: &str) -> ApiResult<()> {
    traits::validate_identifier(id)
        .map_err(|e| ApiError::validation_at("/identifier", e.to_string()))
}

/// Segment test with a per-condition trace (05 §12). The overall result comes from the real
/// compiled segment; per-condition results compile each condition on its own.
pub fn test_segment(
    segment_id: i64,
    stored_rules: &Value,
    identifier: Option<&str>,
    env_key: &str,
    traits: &[Trait],
) -> ApiResult<Value> {
    let tree = RuleNode::from_json(stored_rules)
        .map_err(|e| ApiError::validation_at("/rules", e.to_string()))?;
    let seg = CompiledSegment::compile_tree(segment_id, "test", &tree)
        .map_err(|e| ApiError::validation_at("/rules", e.to_string()))?;
    let matches = seg.matches(identifier, env_key, traits);
    let trace = trace_node(segment_id, &tree, identifier, env_key, traits);
    Ok(json!({ "matches": matches, "trace": trace }))
}

fn trace_node(
    id: i64,
    n: &RuleNode,
    identifier: Option<&str>,
    env_key: &str,
    traits: &[Trait],
) -> Value {
    let mut results = Vec::new();
    let mut conds = Vec::new();
    for c in &n.conditions {
        let single = RuleNode {
            ty: segment::RuleType::All,
            conditions: vec![c.clone()],
            rules: vec![],
        };
        let r = CompiledSegment::compile_tree(id, "c", &single)
            .map(|s| s.matches(identifier, env_key, traits))
            .unwrap_or(false);
        results.push(r);
        let mut api = condition_to_api(&serde_json::to_value(c).unwrap_or(Value::Null));
        if let Value::Object(m) = &mut api {
            let actual = traits::lookup(traits, &c.property)
                .map(TraitValue::to_json)
                .unwrap_or(Value::Null);
            m.insert("actual".into(), actual);
            m.insert("result".into(), Value::Bool(r));
        }
        conds.push(api);
    }
    let children: Vec<Value> = n
        .rules
        .iter()
        .map(|r| trace_node(id, r, identifier, env_key, traits))
        .collect();
    results.extend(
        children
            .iter()
            .map(|c| c.get("result").and_then(Value::as_bool).unwrap_or(false)),
    );
    let result = match n.ty {
        segment::RuleType::All => results.iter().all(|b| *b),
        segment::RuleType::Any => results.iter().any(|b| *b),
        segment::RuleType::None => !results.iter().any(|b| *b),
    };
    json!({ "type": n.ty, "result": result, "conditions": conds, "children": children })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suggestions() {
        assert_eq!(
            suggest_feature_name("account_page_enabled.").as_deref(),
            Some("account_page_enabled")
        );
        assert_eq!(
            suggest_feature_name("Promo-Video").as_deref(),
            Some("promo_video")
        );
        assert!(feature_name("Bad").is_err());
    }

    #[test]
    fn rules_roundtrip() {
        let api = json!({"type":"ALL","rules":[{"type":"ANY","conditions":[
            {"trait":"brand","operator":"IN","values":["a","b"]},
            {"trait":"app","operator":"GTE","value":"2.1.0","compare_as":"semver"}]}]});
        let stored = rules_to_storage(&api).unwrap();
        assert_eq!(stored["rules"][0]["conditions"][0]["property"], "brand");
        assert_eq!(stored["rules"][0]["conditions"][0]["value"], "a,b");
        assert_eq!(stored["rules"][0]["conditions"][1]["value"], "2.1.0:semver");
        let back = rules_to_api(&stored);
        assert_eq!(
            back["rules"][0]["conditions"][0]["values"],
            json!(["a", "b"])
        );
        assert_eq!(back["rules"][0]["conditions"][1]["compare_as"], "semver");
        assert!(
            rules_to_storage(
                &json!({"type":"ALL","conditions":[{"trait":"x","operator":"REGEX","value":"("}]})
            )
            .is_err()
        );
    }

    #[test]
    fn trace() {
        let stored = rules_to_storage(&json!({"type":"ALL","rules":[{"type":"ANY","conditions":[
            {"trait":"brand","operator":"EQUAL","value":"a"}]}]}))
        .unwrap();
        let t = traits(&Some(json!({"brand":"a"}))).unwrap();
        let r = test_segment(1, &stored, Some("user:1"), "k", &t).unwrap();
        assert_eq!(r["matches"], true);
        assert_eq!(r["trace"]["children"][0]["conditions"][0]["actual"], "a");
        let t = traits(&Some(json!({"brand":"b"}))).unwrap();
        assert_eq!(
            test_segment(1, &stored, Some("u"), "k", &t).unwrap()["matches"],
            false
        );
    }

    #[test]
    fn values() {
        assert!(value(ValueKind::Percent, None, &Some(json!(50))).is_ok());
        assert!(value(ValueKind::Percent, None, &Some(json!(150))).is_err());
        let schema = json!({"type":"string","pattern":"\\.mp4$"});
        assert!(value(ValueKind::String, Some(&schema), &Some(json!("a.mp4"))).is_ok());
        assert!(value(ValueKind::String, Some(&schema), &Some(json!("a.gif"))).is_err());
    }
}
