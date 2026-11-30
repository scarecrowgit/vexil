//! Flagsmith wire format (04-runtime-api.md §2, §3): the minimal shape `@flagsmith/flagsmith`
//! 12.x reads, plus fast writers that splice pre-serialised fragments.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::document::EnvironmentDocument;
use crate::eval::Resolved;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeatureJson {
    pub id: i64,
    pub name: String,
    #[serde(rename = "type", default = "standard")]
    pub ty: String,
}

fn standard() -> String {
    "STANDARD".to_owned()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FlagJson {
    pub feature: FeatureJson,
    pub enabled: bool,
    #[serde(default)]
    pub feature_state_value: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TraitJson {
    pub trait_key: String,
    #[serde(default)]
    pub trait_value: Value,
    /// Echoed only when `true` was sent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transient: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IdentityResponse {
    pub identifier: String,
    pub flags: Vec<FlagJson>,
    pub traits: Vec<TraitJson>,
}

#[derive(Serialize)]
struct FeatureRef<'a> {
    id: i64,
    name: &'a str,
    #[serde(rename = "type")]
    ty: &'static str,
}

#[derive(Serialize)]
struct FlagRef<'a> {
    feature: FeatureRef<'a>,
    enabled: bool,
    feature_state_value: &'a Value,
}

/// One serialised flag object, in the field order of the 04 examples.
pub fn flag_fragment(id: i64, name: &str, enabled: bool, value: &Value) -> Box<[u8]> {
    let flag = FlagRef {
        feature: FeatureRef {
            id,
            name,
            ty: "STANDARD",
        },
        enabled,
        feature_state_value: value,
    };
    serde_json::to_vec(&flag)
        .expect("flag serialises")
        .into_boxed_slice()
}

/// The `GET /api/v1/flags/` body (also pre-built in `EnvironmentDocument::flags_body`).
pub fn flags_body(doc: &EnvironmentDocument) -> Vec<u8> {
    doc.flags_body.to_vec()
}

/// Appends the JSON flags array for resolved flags.
pub fn write_flags_array(resolved: &[Resolved<'_>], buf: &mut Vec<u8>) {
    buf.push(b'[');
    for (i, r) in resolved.iter().enumerate() {
        if i > 0 {
            buf.push(b',');
        }
        buf.extend_from_slice(&r.choice.fragment);
    }
    buf.push(b']');
}

/// Appends a whole `/identities/` response: `{"identifier":..,"flags":[..],"traits":[..]}`.
pub fn write_identity_response(
    identifier: &str,
    resolved: &[Resolved<'_>],
    traits: &[TraitJson],
    buf: &mut Vec<u8>,
) {
    buf.extend_from_slice(br#"{"identifier":"#);
    serde_json::to_writer(&mut *buf, identifier).expect("string serialises");
    buf.extend_from_slice(br#","flags":"#);
    write_flags_array(resolved, buf);
    buf.extend_from_slice(br#","traits":"#);
    serde_json::to_writer(&mut *buf, traits).expect("traits serialise");
    buf.push(b'}');
}

/// Strong ETag for `/flags/`: `"<env_id>.<revision>"` (quotes included).
pub fn etag(env_id: i64, revision: i64) -> String {
    format!("\"{env_id}.{revision}\"")
}

/// `X-Flagsmith-Document-Updated-At`: Unix seconds with millisecond fraction (`parseFloat`-able).
pub fn updated_at_header(t: DateTime<Utc>) -> String {
    format!("{}.{:03}", t.timestamp(), t.timestamp_subsec_millis())
}
