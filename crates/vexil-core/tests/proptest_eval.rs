//! Property test: the compiled engine (pre-parsed values, memoised segments, pre-rendered
//! fragments, per-identifier override maps) must agree with a naive interpreter that works
//! directly on `EnvironmentData` and re-parses everything per call (10-testing.md).

mod common;

use std::cmp::Ordering;

use chrono::{DateTime, Duration, Utc};
use common::*;
use proptest::prelude::*;
use serde_json::{Value, json};
use vexil_core::document::{EnvironmentData, EnvironmentDocument};
use vexil_core::eval::{Reason, evaluate};
use vexil_core::segment::{Condition, Operator, RuleNode, RuleType, percentage_for};
use vexil_core::traits::{Trait, TraitValue};
use vexil_core::value::{ValueKind, to_wire};
use vexil_core::wire;

// ------------------------------------------------------------------ naive reference evaluator

fn trait_of<'a>(traits: &'a [Trait], key: &str) -> Option<&'a TraitValue> {
    traits
        .iter()
        .find(|t| t.key == key)
        .map(|t| &t.value)
        .filter(|v| !matches!(v, TraitValue::Null))
}

fn str_form(t: &TraitValue) -> Option<String> {
    Some(match t {
        TraitValue::String(s) => s.clone(),
        TraitValue::Int(i) => i.to_string(),
        TraitValue::Float(f) => serde_json::Number::from_f64(*f)?.to_string(),
        TraitValue::Bool(b) => b.to_string(),
        TraitValue::Null => return None,
    })
}

fn naive_cmp(t: &TraitValue, raw: &str) -> Option<Ordering> {
    let semver = raw.strip_suffix(":semver");
    match t {
        TraitValue::String(s) => match semver {
            Some(v) => Some(
                semver::Version::parse(s)
                    .ok()?
                    .cmp_precedence(&semver::Version::parse(v).ok()?),
            ),
            None => Some(s.as_str().cmp(raw)),
        },
        _ if semver.is_some() => None,
        TraitValue::Int(i) => match raw.parse::<i64>() {
            Ok(n) => Some(i.cmp(&n)),
            Err(_) => (*i as f64).partial_cmp(&raw.parse::<f64>().ok().filter(|f| f.is_finite())?),
        },
        TraitValue::Float(x) => x.partial_cmp(&raw.parse::<f64>().ok().filter(|f| f.is_finite())?),
        _ => None,
    }
}

fn naive_cond(
    c: &Condition,
    seg_id: i64,
    ident: Option<&str>,
    key: &str,
    traits: &[Trait],
) -> bool {
    use Operator::*;
    let raw = c.value.clone().unwrap_or_default();
    if c.operator == PercentageSplit {
        return ident
            .is_some_and(|id| percentage_for(seg_id, key, id) <= raw.parse::<f64>().unwrap());
    }
    let t = trait_of(traits, &c.property);
    match c.operator {
        IsSet => return t.is_some(),
        IsNotSet => return t.is_none(),
        _ => {}
    }
    let Some(t) = t else { return false };
    let r: Option<bool> = (|| match c.operator {
        Equal | NotEqual | Gt | Gte | Lt | Lte => {
            if let TraitValue::Bool(b) = t {
                let want = match raw.to_ascii_lowercase().as_str() {
                    "true" | "1" => true,
                    "false" | "0" => false,
                    _ => return None,
                };
                return Some(match c.operator {
                    Equal => *b == want,
                    NotEqual => *b != want,
                    _ => false,
                });
            }
            let o = naive_cmp(t, &raw)?;
            Some(match c.operator {
                Equal => o.is_eq(),
                NotEqual => o.is_ne(),
                Gt => o.is_gt(),
                Gte => o.is_ge(),
                Lt => o.is_lt(),
                _ => o.is_le(),
            })
        }
        Contains | NotContains => match t {
            TraitValue::String(s) => Some(s.contains(&raw) == (c.operator == Contains)),
            _ => None,
        },
        In | NotIn => {
            let list: Vec<String> = raw.split(',').map(String::from).collect();
            Some(list.contains(&str_form(t)?) == (c.operator == In))
        }
        Regex => Some(
            regex::Regex::new(&format!("^(?:{raw})"))
                .ok()?
                .is_match(&str_form(t)?),
        ),
        Modulo => {
            let (d, r) = raw.split_once('|')?;
            let x = match t {
                TraitValue::Int(i) => *i as f64,
                TraitValue::Float(f) => *f,
                _ => return None,
            };
            Some(x % d.parse::<f64>().ok()? == r.parse::<f64>().ok()?)
        }
        _ => unreachable!(),
    })();
    r.unwrap_or(false)
}

fn naive_node(n: &RuleNode, seg_id: i64, ident: Option<&str>, key: &str, traits: &[Trait]) -> bool {
    let items: Vec<bool> = n
        .conditions
        .iter()
        .map(|c| naive_cond(c, seg_id, ident, key, traits))
        .chain(
            n.rules
                .iter()
                .map(|r| naive_node(r, seg_id, ident, key, traits)),
        )
        .collect();
    match n.ty {
        RuleType::All => items.iter().all(|b| *b),
        RuleType::Any => items.iter().any(|b| *b),
        RuleType::None => !items.iter().any(|b| *b),
    }
}

/// Returns (feature_name, enabled, wire value, reason) for every feature, ordered by name.
fn naive_eval(
    d: &EnvironmentData,
    ident: Option<&str>,
    traits: &[Trait],
    now: DateTime<Utc>,
) -> Vec<(String, bool, Value, Reason)> {
    let mut feats = d.features.clone();
    feats.sort_by(|a, b| a.name.cmp(&b.name).then(a.id.cmp(&b.id)));
    feats
        .iter()
        .map(|f| {
            if let Some(id) = ident
                && let Some(o) = d
                    .identity_overrides
                    .iter()
                    .filter(|o| {
                        o.identifier == id
                            && o.feature_id == f.id
                            && o.expires_at.is_none_or(|t| t > now)
                    })
                    .min_by_key(|o| o.id)
            {
                return (
                    f.name.clone(),
                    o.enabled,
                    to_wire(f.kind, &o.value),
                    Reason::Identity { override_id: o.id },
                );
            }
            if ident.is_some() {
                let mut ovs: Vec<_> = d
                    .segment_overrides
                    .iter()
                    .filter(|o| o.feature_id == f.id)
                    .collect();
                ovs.sort_by_key(|o| (o.priority, o.id));
                for o in ovs {
                    let Some(seg) = d.segments.iter().find(|s| s.id == o.segment_id) else {
                        continue;
                    };
                    let Ok(tree) = RuleNode::from_json(&seg.rules) else {
                        continue;
                    };
                    if tree.condition_count() > 0
                        && naive_node(&tree, seg.id, ident, &d.client_key, traits)
                    {
                        return (
                            f.name.clone(),
                            o.enabled,
                            to_wire(f.kind, &o.value),
                            Reason::Segment {
                                segment_id: seg.id,
                                segment_name: seg.name.as_str().into(),
                                override_id: o.id,
                            },
                        );
                    }
                }
            }
            (
                f.name.clone(),
                f.enabled,
                to_wire(f.kind, &f.value),
                Reason::Default,
            )
        })
        .collect()
}

// ------------------------------------------------------------------ generators

const PROPS: [&str; 4] = ["brand", "age", "ver", "flag"];

fn arb_trait_value() -> impl Strategy<Value = TraitValue> {
    prop_oneof![
        Just(TraitValue::Null),
        any::<bool>().prop_map(TraitValue::Bool),
        (-5i64..40).prop_map(TraitValue::Int),
        (-5.0f64..40.0).prop_map(|f| TraitValue::Float((f * 2.0).round() / 2.0)),
        prop::sample::select(vec![
            "a",
            "b",
            "c",
            "10",
            "9",
            "2.9.0",
            "2.10.0",
            "1.0.0-rc.1",
            "true",
            "ab",
            ""
        ])
        .prop_map(|s| TraitValue::String(s.into())),
    ]
}

fn arb_condition() -> impl Strategy<Value = Condition> {
    let ops = prop::sample::select(Operator::ALL.to_vec());
    let values = prop::sample::select(vec![
        "a",
        "b",
        "10",
        "9",
        "1.5",
        "true",
        "0",
        "2.9.0:semver",
        "a,b",
        "10,9",
        "[ab]",
        "a|b",
        "2|0",
        "3|1",
        "25",
        "75",
    ]);
    (prop::sample::select(PROPS.to_vec()), ops, values).prop_map(|(p, op, v)| {
        let value = match op {
            Operator::IsSet | Operator::IsNotSet => None,
            Operator::Modulo => Some(
                if v.contains('|') && !v.contains('[') && v != "a|b" {
                    v
                } else {
                    "2|0"
                }
                .to_owned(),
            ),
            Operator::PercentageSplit => Some(
                v.parse::<f64>()
                    .ok()
                    .filter(|x| (0.0..=100.0).contains(x))
                    .map_or("50".into(), |_| v.to_owned()),
            ),
            Operator::Equal
            | Operator::NotEqual
            | Operator::Gt
            | Operator::Gte
            | Operator::Lt
            | Operator::Lte => Some(v.to_owned()),
            _ => Some(v.trim_end_matches(":semver").to_owned()),
        };
        Condition {
            property: p.into(),
            operator: op,
            value,
        }
    })
}

fn arb_rule(depth: u32) -> BoxedStrategy<RuleNode> {
    let ty = prop::sample::select(vec![RuleType::All, RuleType::Any, RuleType::None]);
    let conds = prop::collection::vec(arb_condition(), 0..3);
    if depth == 0 {
        (ty, conds)
            .prop_map(|(ty, conditions)| RuleNode {
                ty,
                conditions,
                rules: vec![],
            })
            .boxed()
    } else {
        (ty, conds, prop::collection::vec(arb_rule(depth - 1), 0..3))
            .prop_map(|(ty, conditions, rules)| RuleNode {
                ty,
                conditions,
                rules,
            })
            .boxed()
    }
}

fn value_for(kind: ValueKind, n: i64) -> Option<Value> {
    match kind {
        ValueKind::BooleanOnly => None,
        ValueKind::Bool => Some(json!(n % 2 == 0)),
        ValueKind::Int => Some(json!(n - 3)),
        ValueKind::Percent => Some(json!(n.rem_euclid(101))),
        ValueKind::String => Some(json!(format!("s{n}"))),
        ValueKind::Json => Some(json!({"k": n, "a": [n]})),
    }
}

#[derive(Debug, Clone)]
struct Case {
    data: EnvironmentData,
    ident: Option<String>,
    traits: Vec<Trait>,
    now_offset_h: i64,
}

fn arb_case() -> impl Strategy<Value = Case> {
    let features = prop::collection::vec(
        (
            prop::sample::select(ValueKind::ALL.to_vec()),
            any::<bool>(),
            0i64..200,
            any::<bool>(),
        ),
        1..6,
    );
    let segments = prop::collection::vec(arb_rule(2), 0..4);
    let seg_ovrs = prop::collection::vec(
        (
            0usize..6,
            0usize..4,
            0i32..4,
            any::<bool>(),
            0i64..200,
            any::<bool>(),
        ),
        0..10,
    );
    let id_ovrs = prop::collection::vec(
        (
            0usize..6,
            0usize..3,
            any::<bool>(),
            0i64..200,
            prop::option::of(-3i64..3),
        ),
        0..6,
    );
    let ident = prop::option::of(prop::sample::select(vec!["u0", "u1", "u2", "other"]));
    let traits = prop::collection::vec(
        (prop::sample::select(PROPS.to_vec()), arb_trait_value()),
        0..5,
    );
    (
        features,
        segments,
        seg_ovrs,
        id_ovrs,
        ident,
        traits,
        -2i64..2,
    )
        .prop_map(
            |(features, segments, seg_ovrs, id_ovrs, ident, traits, now_offset_h)| {
                let mut d = env();
                d.features = features
                    .iter()
                    .enumerate()
                    .map(|(i, (kind, enabled, n, has_value))| {
                        // Names deliberately not in id order.
                        let name = format!("f{}", (i * 7) % 11);
                        feature(
                            i as i64 + 1,
                            &name,
                            *kind,
                            *enabled,
                            if *has_value {
                                value_for(*kind, *n)
                            } else {
                                None
                            },
                        )
                    })
                    .collect();
                d.segments = segments
                    .iter()
                    .enumerate()
                    .map(|(i, r)| {
                        segment(
                            i as i64 + 10,
                            &format!("s{i}"),
                            serde_json::to_value(r).unwrap(),
                        )
                    })
                    .collect();
                let nf = d.features.len();
                let ns = d.segments.len();
                let mut seen = std::collections::HashSet::new();
                for (k, (fi, si, prio, enabled, n, has_value)) in seg_ovrs.into_iter().enumerate() {
                    if ns == 0 {
                        break;
                    }
                    let (fi, si) = (fi % nf, si % ns);
                    // UNIQUE (feature, env, segment) and (feature, env, priority).
                    if !seen.insert((fi, si, -1)) || !seen.insert((fi, usize::MAX, prio)) {
                        continue;
                    }
                    let kind = d.features[fi].kind;
                    d.segment_overrides.push(seg_ovr(
                        k as i64 + 100,
                        fi as i64 + 1,
                        si as i64 + 10,
                        prio,
                        enabled,
                        if has_value { value_for(kind, n) } else { None },
                    ));
                }
                let mut seen = std::collections::HashSet::new();
                for (k, (fi, ii, enabled, n, exp)) in id_ovrs.into_iter().enumerate() {
                    let fi = fi % nf;
                    if !seen.insert((fi, ii)) {
                        continue;
                    }
                    let kind = d.features[fi].kind;
                    d.identity_overrides.push(id_ovr(
                        k as i64 + 500,
                        fi as i64 + 1,
                        &format!("u{ii}"),
                        enabled,
                        value_for(kind, n),
                        exp.map(|h| t0() + Duration::hours(h)),
                    ));
                }
                let traits = traits.into_iter().map(|(k, v)| Trait::new(k, v)).collect();
                Case {
                    data: d,
                    ident: ident.map(String::from),
                    traits,
                    now_offset_h,
                }
            },
        )
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(3000))]

    #[test]
    fn compiled_matches_naive(case in arb_case()) {
        let now = t0() + Duration::hours(case.now_offset_h) + Duration::minutes(30);
        let doc = EnvironmentDocument::compile(case.data.clone()).unwrap();
        let got: Vec<_> = evaluate(&doc, case.ident.as_deref(), &case.traits, now)
            .into_iter()
            .map(|f| (f.name, f.enabled, f.value, f.reason))
            .collect();
        let want = naive_eval(&case.data, case.ident.as_deref(), &case.traits, now);
        prop_assert_eq!(&got, &want);

        // The pre-rendered wire bytes agree with the owned results.
        let resolved = vexil_core::eval::resolve(&doc, case.ident.as_deref(), &case.traits, now);
        let mut buf = Vec::new();
        wire::write_flags_array(&resolved, &mut buf);
        let parsed: Vec<wire::FlagJson> = serde_json::from_slice(&buf).unwrap();
        for (p, w) in parsed.iter().zip(&want) {
            prop_assert_eq!((&p.feature.name, p.enabled, &p.feature_state_value), (&w.0, w.1, &w.2));
        }

        // Recompiling at `now` (expiry hygiene) never changes the result.
        let re = doc.recompile_at(now).unwrap();
        let again: Vec<_> = evaluate(&re, case.ident.as_deref(), &case.traits, now)
            .into_iter().map(|f| (f.name, f.enabled, f.value, f.reason)).collect();
        prop_assert_eq!(&again, &want);

        // No identity: exactly the pre-built /flags/ body.
        if case.ident.is_none() {
            prop_assert_eq!(&buf[..], &doc.flags_body[..]);
        }
    }
}
