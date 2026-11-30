//! The Admin API shape of a segment rule tree (`trait`, `values`, `compare_as`) ⇄ the stored
//! Flagsmith shape (`property`, `value`, `:semver` suffix). Shared by the Admin API and the UI
//! preview, so both read rules exactly the same way (05-admin-api.md, 03-evaluation.md §3).

use serde_json::{Map, Value, json};

/// API rule tree → stored shape. Structural errors only; operator/value checks are done by
/// [`crate::segment::validate`] on the result.
pub fn to_storage(api: &Value) -> Result<Value, String> {
    convert_node(api, 0)
}

fn convert_node(v: &Value, depth: usize) -> Result<Value, String> {
    if depth > 8 {
        return Err("rule tree is too deep".into());
    }
    let o = v.as_object().ok_or("a rule must be an object")?;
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

fn convert_condition(c: &Value) -> Result<Value, String> {
    let o = c.as_object().ok_or("a condition must be an object")?;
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
    if let Some(values) = o.get("values").and_then(Value::as_array)
        && !values.is_empty()
    {
        let list: Vec<String> = values
            .iter()
            .map(|v| {
                v.as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| v.to_string())
            })
            .collect();
        value = Some(if list.iter().any(|s| s.contains(',')) {
            serde_json::to_string(&list).map_err(|e| e.to_string())?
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

/// Stored rule tree → API shape.
pub fn to_api(stored: &Value) -> Value {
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
        .map(to_api)
        .collect();
    json!({ "type": o.get("type").cloned().unwrap_or(Value::Null), "conditions": conditions, "rules": rules })
}

/// One stored condition → API shape.
pub fn condition_to_api(c: &Value) -> Value {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let api = json!({"type":"ALL","rules":[{"type":"ANY","conditions":[
            {"trait":"country","operator":"IN","values":["de","at"]},
            {"trait":"app","operator":"GTE","value":"2.1.0","compare_as":"semver"}]}]});
        let stored = to_storage(&api).unwrap();
        assert_eq!(stored["rules"][0]["conditions"][0]["value"], "de,at");
        assert_eq!(stored["rules"][0]["conditions"][1]["value"], "2.1.0:semver");
        let back = to_api(&stored);
        assert_eq!(
            back["rules"][0]["conditions"][0]["values"],
            json!(["de", "at"])
        );
        assert_eq!(back["rules"][0]["conditions"][1]["compare_as"], "semver");
    }
}
