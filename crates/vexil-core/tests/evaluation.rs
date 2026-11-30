//! Worked examples from 03-evaluation.md §8, precedence, expiry and snapshot behaviour.

mod common;

use chrono::Duration;
use common::*;
use serde_json::{Value, json};
use vexil_core::document::{EnvironmentDocument, Snapshot};
use vexil_core::eval::{Reason, evaluate, resolve};
use vexil_core::traits::{Trait, TraitValue};
use vexil_core::value::ValueKind::*;
use vexil_core::wire;

fn site_prod() -> EnvironmentDocument {
    let mut e = env();
    e.features = vec![
        feature(1, "email_login_disabled", BooleanOnly, false, None),
        feature(2, "new_locales", String, false, None),
        feature(3, "checkout_ab", Percent, true, Some(json!(0))),
        feature(
            4,
            "promo_video_url",
            String,
            true,
            Some(json!("https://cdn.example.com/a.mp4")),
        ),
        feature(
            5,
            "plan_weights",
            Json,
            true,
            Some(json!({"year_1":0,"month_1":0,"month_3":100})),
        ),
        feature(6, "new_player", BooleanOnly, false, None),
        feature(7, "new_player_lex", BooleanOnly, false, None),
    ];
    e.segments = vec![
        eq_segment(10, "brand-a", "brand", "a"),
        eq_segment(11, "brand-b", "brand", "b"),
        segment(
            12,
            "app-ver-new",
            json!({"type":"ALL","rules":[],"conditions":[
            {"property":"app_version","operator":"GTE","value":"2.9.0:semver"}]}),
        ),
        segment(
            13,
            "app-ver-lex",
            json!({"type":"ALL","rules":[],"conditions":[
            {"property":"app_version","operator":"GTE","value":"2.9.0"}]}),
        ),
    ];
    e.segment_overrides = vec![
        seg_ovr(100, 2, 11, 1, true, Some(json!("de,fr"))),
        seg_ovr(101, 3, 10, 1, true, Some(json!(50))),
        seg_ovr(102, 4, 10, 2, false, None),
        seg_ovr(
            103,
            4,
            11,
            1,
            true,
            Some(json!("https://cdn.example.com/b.mp4")),
        ),
        seg_ovr(104, 6, 12, 1, true, None),
        seg_ovr(105, 7, 13, 1, true, None),
    ];
    e.identity_overrides = vec![id_ovr(
        200,
        3,
        "user:42",
        true,
        Some(json!(100)),
        Some(t0() + Duration::days(7)),
    )];
    EnvironmentDocument::compile(e).unwrap()
}

fn flag<'a>(flags: &'a [vexil_core::EvaluatedFlag], name: &str) -> &'a vexil_core::EvaluatedFlag {
    flags.iter().find(|f| f.name == name).unwrap()
}

fn brand(b: &str) -> Vec<Trait> {
    vec![Trait::str("brand", b)]
}

#[test]
fn example_1_boolean_only_default() {
    let d = site_prod();
    let f = evaluate(&d, None, &[], t0());
    let x = flag(&f, "email_login_disabled");
    assert!(!x.enabled);
    assert_eq!(x.value, Value::Null);
    assert_eq!(x.reason, Reason::Default);
}

#[test]
fn examples_2_to_5_segment_needs_identity_and_traits() {
    let d = site_prod();
    let f = evaluate(&d, Some("brand:b"), &brand("b"), t0());
    let x = flag(&f, "new_locales");
    assert!(x.enabled);
    assert_eq!(x.value, json!("de,fr"));
    assert_eq!(
        x.reason,
        Reason::Segment {
            segment_id: 11,
            segment_name: "brand-b".into(),
            override_id: 100
        }
    );

    let f = evaluate(&d, Some("brand:a"), &brand("a"), t0());
    assert_eq!(
        (
            flag(&f, "new_locales").enabled,
            &flag(&f, "new_locales").value
        ),
        (false, &Value::Null)
    );

    // GET /flags/: no identity, no segments even with traits.
    let f = evaluate(&d, None, &brand("b"), t0());
    assert_eq!(flag(&f, "new_locales").reason, Reason::Default);

    // GET /identities/ without traits.
    let f = evaluate(&d, Some("brand:b"), &[], t0());
    assert_eq!(flag(&f, "new_locales").reason, Reason::Default);
}

#[test]
fn examples_6_7_identity_beats_segment_until_expiry() {
    let d = site_prod();
    let f = evaluate(&d, Some("user:42"), &brand("a"), t0());
    let x = flag(&f, "checkout_ab");
    assert_eq!((x.enabled, x.value.clone()), (true, json!(100)));
    assert_eq!(x.reason, Reason::Identity { override_id: 200 });

    let later = t0() + Duration::days(7) + Duration::minutes(1);
    let f = evaluate(&d, Some("user:42"), &brand("a"), later);
    let x = flag(&f, "checkout_ab");
    assert_eq!(x.value, json!(50));
    assert!(matches!(x.reason, Reason::Segment { segment_id: 10, .. }));

    // Exact to the instant: expires_at itself is already expired.
    let f = evaluate(&d, Some("user:42"), &[], t0() + Duration::days(7));
    assert_eq!(flag(&f, "checkout_ab").reason, Reason::Default);
}

#[test]
fn example_8_lower_priority_wins() {
    let d = site_prod();
    let f = evaluate(&d, Some("x"), &brand("b"), t0());
    let x = flag(&f, "promo_video_url");
    assert_eq!(
        (x.enabled, x.value.clone()),
        (true, json!("https://cdn.example.com/b.mp4"))
    );
    let f = evaluate(&d, Some("x"), &brand("a"), t0());
    let x = flag(&f, "promo_video_url");
    // Override value None replaces the env value too.
    assert_eq!((x.enabled, x.value.clone()), (false, Value::Null));
}

#[test]
fn example_9_json_is_text() {
    let d = site_prod();
    let f = evaluate(&d, Some("x"), &[], t0());
    assert_eq!(
        flag(&f, "plan_weights").value,
        json!("{\"year_1\":0,\"month_1\":0,\"month_3\":100}")
    );
}

#[test]
fn examples_10_11_semver_vs_lexicographic() {
    let d = site_prod();
    let t = vec![Trait::str("app_version", "2.10.0")];
    let f = evaluate(&d, Some("x"), &t, t0());
    assert!(flag(&f, "new_player").enabled);
    assert!(!flag(&f, "new_player_lex").enabled);
}

#[test]
fn example_15_null_trait_is_unset() {
    let mut e = env();
    e.features = vec![feature(1, "f", BooleanOnly, false, None)];
    e.segments = vec![segment(
        1,
        "no-brand",
        json!({"type":"ALL","conditions":[{"property":"brand","operator":"IS_NOT_SET"}]}),
    )];
    e.segment_overrides = vec![seg_ovr(1, 1, 1, 0, true, None)];
    let d = EnvironmentDocument::compile(e).unwrap();
    let f = evaluate(
        &d,
        Some("x"),
        &[Trait::new("brand", TraitValue::Null)],
        t0(),
    );
    assert!(f[0].enabled);
    let f = evaluate(&d, Some("x"), &brand("a"), t0());
    assert!(!f[0].enabled);
}

#[test]
fn features_are_ordered_by_name_and_archived_irrelevant() {
    let d = site_prod();
    let names: Vec<_> = d.features.iter().map(|f| f.name.to_string()).collect();
    let mut sorted = names.clone();
    sorted.sort();
    assert_eq!(names, sorted);
    assert_eq!(
        d.feature_index("plan_weights").map(|i| d.features[i].id),
        Some(5)
    );
    assert_eq!(d.feature_index("nope"), None);
}

#[test]
fn segment_evaluated_once_and_unknown_refs_skipped() {
    let mut e = env();
    e.features = vec![feature(1, "a_flag", BooleanOnly, false, None)];
    e.segment_overrides = vec![
        seg_ovr(1, 1, 999, 0, true, None),
        seg_ovr(2, 999, 1, 0, true, None),
    ];
    e.identity_overrides = vec![id_ovr(3, 999, "u", true, None, None)];
    let d = EnvironmentDocument::compile(e).unwrap();
    assert!(d.features[0].segment_overrides.is_empty());
    assert!(d.identity_overrides.is_empty());
}

#[test]
fn broken_segment_never_matches_and_is_reported() {
    let mut e = env();
    e.features = vec![feature(1, "f", BooleanOnly, false, None)];
    e.segments = vec![
        segment(
            1,
            "bad-regex",
            json!({"type":"ALL","conditions":[{"property":"p","operator":"REGEX","value":"("}]}),
        ),
        segment(2, "not-a-tree", json!({"type":"SOME"})),
        segment(3, "empty", json!({"type":"ALL","conditions":[],"rules":[]})),
    ];
    e.segment_overrides = vec![
        seg_ovr(1, 1, 1, 0, true, None),
        seg_ovr(2, 1, 2, 1, true, None),
        seg_ovr(3, 1, 3, 2, true, None),
    ];
    let d = EnvironmentDocument::compile(e).unwrap();
    assert_eq!(
        d.compile_errors
            .iter()
            .map(|(id, _)| *id)
            .collect::<Vec<_>>(),
        vec![1, 2]
    );
    let f = evaluate(&d, Some("x"), &[Trait::str("p", "(")], t0());
    assert_eq!(
        f[0].reason,
        Reason::Default,
        "empty segment never matches either"
    );
}

#[test]
fn trait_allowlist() {
    let mut e = env();
    e.trait_allowlist = Some(vec!["brand".into()]);
    let d = EnvironmentDocument::compile(e).unwrap();
    assert!(d.trait_allowed("brand"));
    assert!(!d.trait_allowed("plan"));
    let d = EnvironmentDocument::compile(env()).unwrap();
    assert!(d.trait_allowed("anything"));
}

#[test]
fn snapshot_keys_and_rotation() {
    let mut a = env();
    a.previous_client_key = Some(("old_key_prod".into(), t0() + Duration::hours(1)));
    a.server_key_hash = Some([7u8; 32]);
    let mut b = env();
    b.environment_id = 2;
    b.client_key = "ser_client_key_dev".into();
    let da = std::sync::Arc::new(EnvironmentDocument::compile(a).unwrap());
    let db = std::sync::Arc::new(EnvironmentDocument::compile(b).unwrap());
    assert_eq!(da.next_expiry, Some(t0() + Duration::hours(1)));

    let s = Snapshot::from_documents([da.clone(), db.clone()]);
    assert_eq!(
        s.client_key("ser_client_key_prod", t0())
            .unwrap()
            .environment_id,
        1
    );
    assert_eq!(
        s.client_key("old_key_prod", t0()).unwrap().environment_id,
        1
    );
    assert!(
        s.client_key("old_key_prod", t0() + Duration::hours(1))
            .is_none()
    );
    assert_eq!(
        s.client_key("ser_client_key_dev", t0())
            .unwrap()
            .environment_id,
        2
    );
    assert!(s.client_key("nope", t0()).is_none());
    assert_eq!(s.server_key(&[7u8; 32]).unwrap().environment_id, 1);
    assert_eq!(s.len(), 2);

    let s2 = s.without_environment(2);
    assert!(s2.client_key("ser_client_key_dev", t0()).is_none());
    let mut b2 = db.data().clone();
    b2.revision = 9;
    b2.client_key = "ser_client_key_dev2".into();
    let s3 = s2.with_document(std::sync::Arc::new(
        EnvironmentDocument::compile(b2).unwrap(),
    ));
    assert_eq!(s3.revision_of(2), Some(9));
    assert!(s3.client_key("ser_client_key_dev", t0()).is_none());
    assert!(s3.client_key("ser_client_key_dev2", t0()).is_some());

    // recompile_at drops the expired previous key and expired overrides.
    let r = da.recompile_at(t0() + Duration::hours(2)).unwrap();
    assert!(r.data().previous_client_key.is_none());
    assert_eq!(r.next_expiry, None);
}

#[test]
fn recompile_drops_expired_identity_overrides() {
    let d = site_prod();
    assert_eq!(d.next_expiry, Some(t0() + Duration::days(7)));
    let r = d.recompile_at(t0() + Duration::days(8)).unwrap();
    assert!(r.identity_overrides.is_empty());
    assert!(r.data().identity_overrides.is_empty());
}

#[test]
fn resolve_matches_evaluate_and_wire_writer() {
    let d = site_prod();
    let traits = brand("b");
    let r = resolve(&d, Some("user:42"), &traits, t0());
    let mut buf = Vec::new();
    wire::write_identity_response(
        "user:42",
        &r,
        &[wire::TraitJson {
            trait_key: "brand".into(),
            trait_value: json!("b"),
            transient: None,
        }],
        &mut buf,
    );
    let parsed: wire::IdentityResponse = serde_json::from_slice(&buf).unwrap();
    let owned = evaluate(&d, Some("user:42"), &traits, t0());
    assert_eq!(parsed.identifier, "user:42");
    assert_eq!(parsed.flags.len(), owned.len());
    for (p, o) in parsed.flags.iter().zip(&owned) {
        assert_eq!(
            (
                p.feature.id,
                p.feature.name.as_str(),
                p.enabled,
                &p.feature_state_value
            ),
            (o.feature_id, o.name.as_str(), o.enabled, &o.value)
        );
        assert_eq!(p.feature.ty, "STANDARD");
    }
    assert_eq!(parsed.traits.len(), 1);
}

#[test]
fn bad_format_is_rejected() {
    let mut e = env();
    e.format = 99;
    assert!(EnvironmentDocument::compile(e).is_err());
}

#[test]
fn data_roundtrips_through_serde() {
    let d = site_prod();
    let s = serde_json::to_string(d.data()).unwrap();
    let back: vexil_core::EnvironmentData = serde_json::from_str(&s).unwrap();
    assert_eq!(&back, d.data());
}
