//! Golden tests: the bytes we send must match the examples in 04-runtime-api.md §2/§3.

mod common;

use common::*;
use serde_json::{Value, json};
use vexil_core::document::EnvironmentDocument;
use vexil_core::eval::resolve;
use vexil_core::traits::Trait;
use vexil_core::value::ValueKind::*;
use vexil_core::wire;

fn doc() -> EnvironmentDocument {
    let mut e = env();
    e.environment_id = 3;
    e.revision = 42;
    e.features = vec![
        feature(101, "wallet_credit_exchange", BooleanOnly, true, None),
        feature(102, "checkout_ab", Percent, true, Some(json!(30))),
        feature(
            103,
            "promo_video_url",
            String,
            false,
            Some(json!("https://cdn.example.com/promo.mp4")),
        ),
        feature(104, "new_locales", String, true, Some(json!("de,fr,pt-BR"))),
        feature(
            105,
            "plan_weights",
            Json,
            true,
            Some(json!({"year_1":0,"month_1":0,"month_3":100})),
        ),
    ];
    e.segments = vec![eq_segment(7, "brand-a", "brand", "a")];
    e.segment_overrides = vec![seg_ovr(1, 102, 7, 0, true, Some(json!(50)))];
    EnvironmentDocument::compile(e).unwrap()
}

/// The §2 example, as documented (the doc lists them unsorted; the wire is ordered by name).
fn flags_example() -> Vec<Value> {
    let mut v = vec![
        json!({"feature":{"id":101,"name":"wallet_credit_exchange","type":"STANDARD"},"enabled":true,"feature_state_value":null}),
        json!({"feature":{"id":102,"name":"checkout_ab","type":"STANDARD"},"enabled":true,"feature_state_value":30}),
        json!({"feature":{"id":103,"name":"promo_video_url","type":"STANDARD"},"enabled":false,"feature_state_value":"https://cdn.example.com/promo.mp4"}),
        json!({"feature":{"id":104,"name":"new_locales","type":"STANDARD"},"enabled":true,"feature_state_value":"de,fr,pt-BR"}),
        json!({"feature":{"id":105,"name":"plan_weights","type":"STANDARD"},"enabled":true,"feature_state_value":"{\"year_1\":0,\"month_1\":0,\"month_3\":100}"}),
    ];
    v.sort_by(|a, b| {
        a["feature"]["name"]
            .as_str()
            .cmp(&b["feature"]["name"].as_str())
    });
    v
}

#[test]
fn flags_body_bytes() {
    let d = doc();
    let expected = serde_json::to_vec(&flags_example()).unwrap();
    assert_eq!(
        std::str::from_utf8(&d.flags_body).unwrap(),
        std::str::from_utf8(&expected).unwrap()
    );
    assert_eq!(wire::flags_body(&d), expected);
}

#[test]
fn etag_and_updated_at() {
    let d = doc();
    assert_eq!(&*d.flags_etag, "\"3.42\"");
    assert_eq!(&*d.updated_at_header, format!("{}.000", t0().timestamp()));
    assert!(d.updated_at_header.parse::<f64>().is_ok());
    let t = t0() + chrono::Duration::milliseconds(123);
    assert_eq!(
        wire::updated_at_header(t),
        format!("{}.123", t0().timestamp())
    );
}

#[test]
fn identity_response_bytes() {
    let d = doc();
    let traits = vec![Trait::str("brand", "a")];
    let r = resolve(&d, Some("user:42"), &traits, t0());
    let echo = vec![
        wire::TraitJson {
            trait_key: "brand".into(),
            trait_value: json!("a"),
            transient: None,
        },
        wire::TraitJson {
            trait_key: "plan".into(),
            trait_value: json!(3),
            transient: Some(true),
        },
    ];
    let mut buf = Vec::new();
    wire::write_identity_response("user:42", &r, &echo, &mut buf);

    let mut flags = flags_example();
    for f in &mut flags {
        if f["feature"]["id"] == 102 {
            f["feature_state_value"] = json!(50);
        }
    }
    let expected = json!({
        "identifier": "user:42",
        "flags": flags,
        "traits": [
            {"trait_key":"brand","trait_value":"a"},
            {"trait_key":"plan","trait_value":3,"transient":true}
        ]
    });
    assert_eq!(
        std::str::from_utf8(&buf).unwrap(),
        serde_json::to_string(&expected).unwrap()
    );
}

#[test]
fn bool_kind_and_off_state_values() {
    let mut e = env();
    e.features = vec![
        feature(1, "a_bool", Bool, false, Some(json!(true))),
        feature(2, "b_int", Int, false, Some(json!(-7))),
        feature(3, "c_none", String, true, None),
    ];
    let d = EnvironmentDocument::compile(e).unwrap();
    let v: Vec<Value> = serde_json::from_slice(&d.flags_body).unwrap();
    assert_eq!(v[0]["feature_state_value"], json!(true));
    assert_eq!(v[0]["enabled"], json!(false));
    assert_eq!(v[1]["feature_state_value"], json!(-7));
    assert_eq!(v[2]["feature_state_value"], Value::Null);
}

#[test]
fn empty_environment() {
    let d = EnvironmentDocument::compile(env()).unwrap();
    assert_eq!(&*d.flags_body, b"[]");
}

#[test]
fn wire_types_parse_flagsmith_responses() {
    // Extra Flagsmith fields are ignored; `type` defaults to STANDARD.
    let v = json!([{"id":9,"feature":{"id":1,"name":"x","created_date":"2020-01-01","type":"STANDARD"},
        "enabled":true,"feature_state_value":null,"environment":3,"identity":null,"feature_segment":null}]);
    let f: Vec<wire::FlagJson> = serde_json::from_value(v).unwrap();
    assert_eq!(f[0].feature.name, "x");
    let f: wire::FeatureJson = serde_json::from_value(json!({"id":1,"name":"y"})).unwrap();
    assert_eq!(f.ty, "STANDARD");
}
