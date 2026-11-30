#![allow(dead_code)]

use chrono::{DateTime, TimeZone, Utc};
use serde_json::{Value, json};
use vexil_core::document::{
    EnvironmentData, FORMAT, FeatureData, IdentityOverrideData, SegmentOverrideData,
};
use vexil_core::segment::SegmentData;
use vexil_core::value::ValueKind;

pub fn t0() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 30, 12, 0, 0).unwrap()
}

pub fn env() -> EnvironmentData {
    EnvironmentData {
        format: FORMAT,
        environment_id: 1,
        project_id: 1,
        project_slug: "site".into(),
        slug: "prod".into(),
        name: "Production".into(),
        revision: 7,
        updated_at: t0(),
        client_key: "ser_client_key_prod".into(),
        previous_client_key: None,
        server_key_hash: None,
        trait_allowlist: None,
        features: vec![],
        segments: vec![],
        segment_overrides: vec![],
        identity_overrides: vec![],
    }
}

pub fn feature(
    id: i64,
    name: &str,
    kind: ValueKind,
    enabled: bool,
    value: Option<Value>,
) -> FeatureData {
    FeatureData {
        id,
        name: name.into(),
        kind,
        state_id: 1000 + id,
        enabled,
        value,
    }
}

pub fn eq_segment(id: i64, name: &str, property: &str, value: &str) -> SegmentData {
    SegmentData {
        id,
        name: name.into(),
        rules: json!({"type":"ALL","conditions":[],"rules":[
            {"type":"ANY","rules":[],"conditions":[{"property":property,"operator":"EQUAL","value":value}]}]}),
    }
}

pub fn segment(id: i64, name: &str, rules: Value) -> SegmentData {
    SegmentData {
        id,
        name: name.into(),
        rules,
    }
}

pub fn seg_ovr(
    id: i64,
    feature_id: i64,
    segment_id: i64,
    priority: i32,
    enabled: bool,
    value: Option<Value>,
) -> SegmentOverrideData {
    SegmentOverrideData {
        id,
        feature_id,
        segment_id,
        priority,
        enabled,
        value,
    }
}

pub fn id_ovr(
    id: i64,
    feature_id: i64,
    identifier: &str,
    enabled: bool,
    value: Option<Value>,
    expires_at: Option<DateTime<Utc>>,
) -> IdentityOverrideData {
    IdentityOverrideData {
        id,
        feature_id,
        identifier: identifier.into(),
        enabled,
        value,
        expires_at,
    }
}
