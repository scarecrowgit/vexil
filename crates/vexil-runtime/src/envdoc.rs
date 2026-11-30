//! `GET /api/v1/environment-document/` body in the Flagsmith engine format (04 §5), so the
//! official server-side SDKs can use local evaluation against Vexil.

use std::collections::HashMap;

use serde_json::{Value, json};
use vexil_core::EnvironmentDocument;
use vexil_core::segment::{Condition, Operator, RuleNode, RuleType};
use vexil_core::value::to_wire;

/// A deterministic UUID-shaped string for an object (Flagsmith SDKs only need it to be stable).
fn uuid_for(kind: u8, id: i64) -> String {
    format!(
        "00000000-0000-4{kind:03x}-8000-{:012x}",
        id as u64 & 0xffff_ffff_ffff
    )
}

fn feature_json(id: i64, name: &str) -> Value {
    json!({ "id": id, "name": name, "type": "STANDARD" })
}

fn operator_name(op: Operator) -> &'static str {
    match op {
        Operator::Equal => "EQUAL",
        Operator::NotEqual => "NOT_EQUAL",
        Operator::Gt => "GREATER_THAN",
        Operator::Gte => "GREATER_THAN_INCLUSIVE",
        Operator::Lt => "LESS_THAN",
        Operator::Lte => "LESS_THAN_INCLUSIVE",
        Operator::Contains => "CONTAINS",
        Operator::NotContains => "NOT_CONTAINS",
        Operator::In => "IN",
        Operator::NotIn => "NOT_IN",
        Operator::Regex => "REGEX",
        Operator::IsSet => "IS_SET",
        Operator::IsNotSet => "IS_NOT_SET",
        Operator::Modulo => "MODULO",
        Operator::PercentageSplit => "PERCENTAGE_SPLIT",
    }
}

fn condition_json(c: &Condition, op: &str) -> Value {
    json!({ "operator": op, "property_": c.property, "value": c.value })
}

fn rule_type(t: RuleType) -> &'static str {
    match t {
        RuleType::All => "ALL",
        RuleType::Any => "ANY",
        RuleType::None => "NONE",
    }
}

fn rule_json(r: &RuleNode) -> Value {
    let mut conditions = Vec::new();
    let mut rules: Vec<Value> = r.rules.iter().map(rule_json).collect();
    // The engine ANDs nested rules with the rule's own conditions, so `NOT_IN x` can be written
    // exactly as a nested `NONE[IN x]` in an ALL rule, or when it is an ANY rule's only
    // condition. Elsewhere it is kept as `NOT_IN`.
    let exact = r.ty == RuleType::All || (r.ty == RuleType::Any && r.conditions.len() == 1);
    for c in &r.conditions {
        if c.operator == Operator::NotIn && exact {
            rules.push(
                json!({ "type": "NONE", "conditions": [condition_json(c, "IN")], "rules": [] }),
            );
        } else {
            conditions.push(condition_json(c, operator_name(c.operator)));
        }
    }
    json!({ "type": rule_type(r.ty), "conditions": conditions, "rules": rules })
}

/// Builds the engine document. Expired identity overrides are left out.
pub fn build(doc: &EnvironmentDocument, now: chrono::DateTime<chrono::Utc>) -> Vec<u8> {
    let data = doc.data();
    let features: HashMap<i64, &vexil_core::document::FeatureData> =
        data.features.iter().map(|f| (f.id, f)).collect();

    let mut feature_states: Vec<Value> = data
        .features
        .iter()
        .map(|f| {
            json!({
                "feature": feature_json(f.id, &f.name),
                "enabled": f.enabled,
                "feature_state_value": to_wire(f.kind, &f.value),
                "django_id": f.state_id,
                "featurestate_uuid": uuid_for(1, f.state_id.max(f.id)),
                "multivariate_feature_state_values": [],
            })
        })
        .collect();
    feature_states.sort_by(|a, b| {
        a["feature"]["name"]
            .as_str()
            .cmp(&b["feature"]["name"].as_str())
    });

    let segments: Vec<Value> = data
        .segments
        .iter()
        .filter_map(|s| {
            let rules = RuleNode::from_json(&s.rules).ok()?;
            let fs: Vec<Value> = data
                .segment_overrides
                .iter()
                .filter(|o| o.segment_id == s.id)
                .filter_map(|o| {
                    let f = features.get(&o.feature_id)?;
                    Some(json!({
                        "feature": feature_json(f.id, &f.name),
                        "enabled": o.enabled,
                        "feature_state_value": to_wire(f.kind, &o.value),
                        "django_id": o.id,
                        "featurestate_uuid": uuid_for(2, o.id),
                        "feature_segment": { "priority": o.priority },
                        "multivariate_feature_state_values": [],
                    }))
                })
                .collect();
            Some(json!({ "id": s.id, "name": s.name, "rules": [rule_json(&rules)], "feature_states": fs }))
        })
        .collect();

    let mut by_ident: std::collections::BTreeMap<&str, Vec<Value>> = Default::default();
    for o in &data.identity_overrides {
        if o.expires_at.is_some_and(|t| t <= now) {
            continue;
        }
        let Some(f) = features.get(&o.feature_id) else {
            continue;
        };
        by_ident
            .entry(o.identifier.as_str())
            .or_default()
            .push(json!({
                "feature": feature_json(f.id, &f.name),
                "enabled": o.enabled,
                "feature_state_value": to_wire(f.kind, &o.value),
                "featurestate_uuid": uuid_for(3, o.id),
                "multivariate_feature_state_values": [],
            }));
    }
    let identity_overrides: Vec<Value> = by_ident
        .into_iter()
        .enumerate()
        .map(|(i, (identifier, fs))| {
            json!({
                "identifier": identifier,
                "identity_uuid": uuid_for(4, (doc.environment_id << 20) + i as i64),
                "environment_api_key": data.client_key,
                "identity_features": fs,
            })
        })
        .collect();

    let body = json!({
        "id": data.environment_id,
        "api_key": data.client_key,
        "name": data.name,
        "updated_at": data.updated_at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        "project": {
            "id": data.project_id,
            "name": data.project_slug,
            "hide_disabled_flags": false,
            "organisation": { "id": 1, "name": "default", "feature_analytics": false,
                              "stop_serving_flags": false, "persist_trait_data": false },
            "segments": segments,
        },
        "feature_states": feature_states,
        "identity_overrides": identity_overrides,
    });
    serde_json::to_vec(&body).expect("document serialises")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn not_in_becomes_none_rule() {
        let r: RuleNode = serde_json::from_value(json!({"type":"ALL","conditions":[],"rules":[
            {"type":"ANY","conditions":[{"property":"brand","operator":"NOT_IN","value":"a,b"}],"rules":[]}]}))
        .unwrap();
        let v = rule_json(&r);
        let inner = &v["rules"][0];
        assert_eq!(inner["type"], "ANY");
        assert_eq!(inner["conditions"].as_array().unwrap().len(), 0);
        assert_eq!(inner["rules"][0]["type"], "NONE");
        assert_eq!(inner["rules"][0]["conditions"][0]["operator"], "IN");
        assert_eq!(inner["rules"][0]["conditions"][0]["property_"], "brand");
    }

    #[test]
    fn operators_map_to_engine_names() {
        assert_eq!(operator_name(Operator::Gte), "GREATER_THAN_INCLUSIVE");
        assert_eq!(operator_name(Operator::Lt), "LESS_THAN");
        assert_eq!(operator_name(Operator::NotIn), "NOT_IN");
    }
}
