//! Operator semantics (03-evaluation.md §3, §4) and write-time validation.

use serde_json::json;
use vexil_core::segment::{
    CompiledSegment, Condition, Operator, RuleNode, RuleType, SegmentData, SegmentError,
    hashed_percentage, percentage_for, validate,
};
use vexil_core::traits::{Trait, TraitValue};

fn cond(property: &str, op: Operator, value: Option<&str>) -> Condition {
    Condition {
        property: property.into(),
        operator: op,
        value: value.map(Into::into),
    }
}

fn single(op: Operator, value: Option<&str>) -> CompiledSegment {
    let tree = RuleNode {
        ty: RuleType::All,
        conditions: vec![cond("p", op, value)],
        rules: vec![],
    };
    CompiledSegment::compile_tree(1, "s", &tree).unwrap()
}

fn m(op: Operator, value: &str, t: Option<TraitValue>) -> bool {
    let traits: Vec<Trait> = t.into_iter().map(|v| Trait::new("p", v)).collect();
    single(op, Some(value)).matches(Some("id"), "key", &traits)
}

fn s(v: &str) -> Option<TraitValue> {
    Some(TraitValue::String(v.into()))
}
fn i(v: i64) -> Option<TraitValue> {
    Some(TraitValue::Int(v))
}
fn f(v: f64) -> Option<TraitValue> {
    Some(TraitValue::Float(v))
}
fn b(v: bool) -> Option<TraitValue> {
    Some(TraitValue::Bool(v))
}

use Operator::*;

#[test]
fn missing_trait_is_false_for_everything_but_is_not_set() {
    for op in Operator::ALL {
        if matches!(op, IsNotSet | PercentageSplit) {
            continue;
        }
        let value = match op {
            Modulo => "2|0",
            Regex => ".*",
            _ => "a",
        };
        assert!(!m(op, value, None), "{op:?}");
        assert!(!m(op, value, Some(TraitValue::Null)), "{op:?} with null");
    }
    assert!(single(IsNotSet, None).matches(Some("id"), "k", &[]));
    assert!(!single(IsSet, None).matches(Some("id"), "k", &[]));
    assert!(single(IsSet, None).matches(Some("id"), "k", &[Trait::str("p", "")]));
}

#[test]
fn equal_family() {
    assert!(m(Equal, "a", s("a")));
    assert!(!m(Equal, "a", s("A")));
    assert!(m(NotEqual, "a", s("b")));
    assert!(!m(NotEqual, "a", s("a")));
    assert!(m(Equal, "30", i(30)));
    assert!(m(Equal, "30.0", i(30)));
    assert!(m(Equal, "1.5", f(1.5)));
    assert!(!m(Equal, "x", i(30)));
    assert!(
        !m(NotEqual, "x", i(30)),
        "uncoercible value is false for negative operators too"
    );
    assert!(m(Equal, "TRUE", b(true)));
    assert!(m(Equal, "1", b(true)));
    assert!(m(Equal, "false", b(false)));
    assert!(m(NotEqual, "true", b(false)));
    assert!(!m(Equal, "yes", b(true)));
    assert!(!m(Gt, "false", b(true)), "ordering on booleans is false");
}

#[test]
fn ordering_numbers_strings_semver() {
    assert!(m(Gte, "18", i(30)));
    assert!(!m(Lt, "18", i(30)));
    assert!(m(Gt, "1.5", i(2)));
    assert!(m(Lte, "2.5", f(2.5)));
    // Example 13: strings compare lexicographically.
    assert!(m(Gte, "18", s("30")));
    assert!(m(Gte, "18", s("9")));
    assert!(!m(Gte, "2.9.0", s("2.10.0")));
    // :semver
    assert!(m(Gte, "2.9.0:semver", s("2.10.0")));
    assert!(m(Lt, "2.9.0:semver", s("2.8.9")));
    assert!(
        m(Equal, "1.0.0:semver", s("1.0.0+build")),
        "build metadata ignored"
    );
    assert!(m(Lt, "1.0.0:semver", s("1.0.0-rc.1")));
    assert!(!m(Gte, "2.9.0:semver", s("not-semver")));
    assert!(!m(Gte, "2.9.0:semver", i(3)));
    assert!(!m(Gt, "a", f(f64::NAN)));
}

#[test]
fn contains_in_regex_modulo() {
    assert!(m(Contains, "ell", s("hello")));
    assert!(!m(Contains, "ELL", s("hello")));
    assert!(!m(Contains, "1", i(10)));
    assert!(m(NotContains, "x", s("hello")));
    assert!(!m(NotContains, "ell", s("hello")));

    assert!(m(In, "a,b,c", s("b")));
    assert!(!m(In, "a, b", s("b")), "no trimming");
    assert!(m(In, "a, b", s(" b")));
    assert!(m(In, r#"["a","b c"]"#, s("b c")));
    assert!(m(In, "10,30", i(30)));
    assert!(m(In, "true,x", b(true)));
    assert!(m(In, "1.5", f(1.5)));
    assert!(m(NotIn, "a,b", s("c")));
    assert!(!m(NotIn, "a,b", s("a")));

    assert!(
        m(Regex, "user:4[0-9]", s("user:42x")),
        "anchored at start only"
    );
    assert!(!m(Regex, "4[0-9]", s("user:42")));
    assert!(m(Regex, "4.$", s("42")));
    assert!(m(Regex, "[0-9]+", i(123)));
    assert!(m(Regex, "tr", b(true)));
    assert!(
        m(Regex, "a|b", s("bcd")),
        "alternation stays anchored as a group"
    );

    assert!(m(Modulo, "2|0", i(4)));
    assert!(!m(Modulo, "2|0", i(5)));
    assert!(m(Modulo, "2.5|0.5", f(3.0)));
    assert!(!m(Modulo, "2|0", s("4")));
}

#[test]
fn rule_types() {
    let c_yes = cond("a", Equal, Some("1"));
    let c_no = cond("a", Equal, Some("2"));
    let traits = [Trait::str("a", "1")];
    let run = |ty, conds: Vec<Condition>, rules: Vec<RuleNode>| {
        CompiledSegment::compile_tree(
            1,
            "s",
            &RuleNode {
                ty,
                conditions: conds,
                rules,
            },
        )
        .unwrap()
        .matches(Some("x"), "k", &traits)
    };
    assert!(run(
        RuleType::All,
        vec![c_yes.clone(), c_yes.clone()],
        vec![]
    ));
    assert!(!run(
        RuleType::All,
        vec![c_yes.clone(), c_no.clone()],
        vec![]
    ));
    assert!(run(
        RuleType::Any,
        vec![c_no.clone(), c_yes.clone()],
        vec![]
    ));
    assert!(!run(RuleType::Any, vec![c_no.clone()], vec![]));
    assert!(run(RuleType::None, vec![c_no.clone()], vec![]));
    assert!(!run(RuleType::None, vec![c_yes.clone()], vec![]));
    // Child rules count as items; an empty ANY child is false.
    let empty_any = RuleNode {
        ty: RuleType::Any,
        conditions: vec![],
        rules: vec![],
    };
    assert!(!run(
        RuleType::All,
        vec![c_yes.clone()],
        vec![empty_any.clone()]
    ));
    assert!(run(RuleType::None, vec![c_no.clone()], vec![empty_any]));
    // A tree without any condition never matches.
    assert!(!run(
        RuleType::All,
        vec![],
        vec![RuleNode {
            ty: RuleType::All,
            conditions: vec![],
            rules: vec![]
        }]
    ));
}

#[test]
fn serde_shape_and_flagsmith_aliases() {
    let v = json!({"type":"ALL","conditions":[],"rules":[
        {"type":"ANY","rules":[],"conditions":[
            {"property":"brand","operator":"EQUAL","value":"a"},
            {"property_":"age","operator":"GREATER_THAN_INCLUSIVE","value":18},
            {"property":"x","operator":"IS_SET","value":null}]}]});
    let tree = RuleNode::from_json(&v).unwrap();
    assert_eq!(tree.rules[0].conditions[1].operator, Gte);
    assert_eq!(tree.rules[0].conditions[1].property, "age");
    assert_eq!(tree.rules[0].conditions[1].value.as_deref(), Some("18"));
    assert_eq!(tree.condition_count(), 3);
    assert_eq!(tree.depth(), 2);
    // Serialises back in the canonical shape.
    let back = serde_json::to_value(&tree).unwrap();
    assert_eq!(
        back["rules"][0]["conditions"][1],
        json!({"property":"age","operator":"GTE","value":"18"})
    );
    assert!(
        RuleNode::from_json(
            &json!({"type":"ALL","conditions":[{"property":"a","operator":"LIKE","value":"x"}]})
        )
        .is_err()
    );
}

#[test]
fn write_time_validation() {
    let ok = RuleNode::from_json(
        &json!({"type":"ALL","conditions":[{"property":"brand","operator":"EQUAL","value":"a"}]}),
    )
    .unwrap();
    assert_eq!(validate(&ok), Ok(()));

    let mut deep = RuleNode {
        ty: RuleType::All,
        conditions: vec![cond("a", IsSet, None)],
        rules: vec![],
    };
    for _ in 0..4 {
        deep = RuleNode {
            ty: RuleType::All,
            conditions: vec![],
            rules: vec![deep],
        };
    }
    assert_eq!(validate(&deep), Err(SegmentError::TooDeep));

    let many = RuleNode {
        ty: RuleType::Any,
        conditions: (0..101).map(|_| cond("a", IsSet, None)).collect(),
        rules: vec![],
    };
    assert_eq!(validate(&many), Err(SegmentError::TooManyConditions));

    let check = |c: Condition| {
        validate(&RuleNode {
            ty: RuleType::All,
            conditions: vec![c],
            rules: vec![],
        })
    };
    assert!(matches!(
        check(cond("", Equal, Some("a"))),
        Err(SegmentError::Property { .. })
    ));
    assert!(matches!(
        check(cond(&"p".repeat(65), Equal, Some("a"))),
        Err(SegmentError::Property { .. })
    ));
    assert!(matches!(
        check(cond("p", Equal, None)),
        Err(SegmentError::MissingValue { .. })
    ));
    assert!(matches!(
        check(cond("p", Regex, Some("(a"))),
        Err(SegmentError::Regex { .. })
    ));
    assert!(
        matches!(
            check(cond("p", Regex, Some("(?=a)"))),
            Err(SegmentError::Regex { .. })
        ),
        "lookaround unsupported"
    );
    assert!(matches!(
        check(cond("p", Regex, Some(&"a".repeat(1001)))),
        Err(SegmentError::Regex { .. })
    ));
    assert!(matches!(
        check(cond("p", Gte, Some("2.x:semver"))),
        Err(SegmentError::Semver { .. })
    ));
    assert!(matches!(
        check(cond("p", Modulo, Some("0|1"))),
        Err(SegmentError::Modulo { .. })
    ));
    assert!(matches!(
        check(cond("p", Modulo, Some("2"))),
        Err(SegmentError::Modulo { .. })
    ));
    assert!(matches!(
        check(cond("", PercentageSplit, Some("101"))),
        Err(SegmentError::Percentage { .. })
    ));
    assert_eq!(check(cond("", PercentageSplit, Some("50"))), Ok(()));
    assert_eq!(check(cond("p", IsNotSet, None)), Ok(()));

    let big = RuleNode {
        ty: RuleType::Any,
        conditions: (0..90)
            .map(|_| cond("p", Equal, Some(&"x".repeat(400))))
            .collect(),
        rules: vec![],
    };
    assert_eq!(validate(&big), Err(SegmentError::TooLarge));
}

#[test]
fn compile_segment_data() {
    let data = SegmentData {
        id: 5,
        name: "brand-a".into(),
        rules: json!({"type":"ALL","conditions":[{"property":"brand","operator":"EQUAL","value":"a"}]}),
    };
    let c = CompiledSegment::compile(&data).unwrap();
    assert!(c.matches(Some("u"), "k", &[Trait::str("brand", "a")]));
    assert!(!c.matches(None, "k", &[Trait::str("brand", "b")]));
    let bad = SegmentData {
        id: 6,
        name: "bad".into(),
        rules: json!([]),
    };
    assert!(CompiledSegment::compile(&bad).is_err());
    let never = CompiledSegment::compile_or_never(&bad);
    assert!(never.compile_error.is_some());
    assert!(!never.matches(Some("u"), "k", &[]));
}

#[test]
fn percentage_split() {
    // Deterministic, within range, and stable for the same inputs.
    let p = percentage_for(7, "env_key", "user:1");
    assert!((0.0..100.0).contains(&p));
    assert_eq!(p, percentage_for(7, "env_key", "user:1"));
    assert_ne!(p, percentage_for(8, "env_key", "user:1"));

    // Known value (Python: (int(md5(b"1,2").hexdigest(), 16) % 9999) / 9998 * 100 = 26.59531906381276).
    let n = u128::from_str_radix("05cf281c050be3da4eecf3bc6e8aac1b", 16).unwrap();
    let expected = (n % 9999) as f64 / 9998.0 * 100.0;
    assert_eq!(hashed_percentage(&["1".into(), "2".into()]), expected);
    assert_eq!(expected, 26.59531906381276);

    // Roughly uniform over 10k identities.
    let inside = (0..10_000)
        .filter(|i| percentage_for(7, "k", &format!("user:{i}")) <= 25.0)
        .count();
    assert!((2_200..=2_800).contains(&inside), "{inside}");

    let seg = single(PercentageSplit, Some("25"));
    let hits = (0..1000)
        .filter(|i| seg.matches(Some(&format!("user:{i}")), "key", &[]))
        .count();
    assert!((150..=350).contains(&hits), "{hits}");
    assert!(!seg.matches(None, "key", &[]), "needs an identifier");
    assert!(single(PercentageSplit, Some("100")).matches(Some("anyone"), "key", &[]));
    assert!(
        !single(PercentageSplit, Some("0")).matches(Some("user:1"), "key", &[])
            || percentage_for(1, "key", "user:1") == 0.0
    );
}
