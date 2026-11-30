//! Segment rule trees, operators, write-time validation and compiled matching
//! (03-evaluation.md §3, §4, §6).
//!
//! The serde shape is the one stored in `segment.rules` (jsonb) and the one Flagsmith uses:
//!
//! ```json
//! {"type":"ALL","conditions":[],"rules":[
//!   {"type":"ANY","conditions":[{"property":"brand","operator":"EQUAL","value":"a"}],"rules":[]}]}
//! ```

use std::cmp::Ordering;
use std::sync::Arc;

use md5::{Digest, Md5};
use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Deserializer, Serialize};
use thiserror::Error;

use crate::traits::{Trait, TraitValue, lookup};

/// Write-time limits (03 §3, §6).
pub const MAX_DEPTH: usize = 4;
pub const MAX_CONDITIONS: usize = 100;
pub const MAX_PROPERTY_CHARS: usize = 64;
pub const MAX_RULES_BYTES: usize = 32 * 1024;
pub const MAX_REGEX_CHARS: usize = 1000;
const REGEX_SIZE_LIMIT: usize = 256 * 1024;
const REGEX_DFA_SIZE_LIMIT: usize = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum RuleType {
    All,
    Any,
    None,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RuleNode {
    #[serde(rename = "type")]
    pub ty: RuleType,
    #[serde(default)]
    pub conditions: Vec<Condition>,
    #[serde(default)]
    pub rules: Vec<RuleNode>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Condition {
    /// Trait key. Ignored by `PERCENTAGE_SPLIT`. Flagsmith's engine document spells it `property_`.
    #[serde(default, alias = "property_")]
    pub property: String,
    pub operator: Operator,
    /// Always a string (as in Flagsmith); numbers and booleans are accepted on input.
    #[serde(default, deserialize_with = "de_lenient_string")]
    pub value: Option<String>,
}

fn de_lenient_string<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    Ok(match serde_json::Value::deserialize(d)? {
        serde_json::Value::Null => None,
        serde_json::Value::String(s) => Some(s),
        serde_json::Value::Number(n) => Some(n.to_string()),
        serde_json::Value::Bool(b) => Some(b.to_string()),
        other => Some(other.to_string()),
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Operator {
    Equal,
    NotEqual,
    #[serde(alias = "GREATER_THAN")]
    Gt,
    #[serde(alias = "GREATER_THAN_INCLUSIVE")]
    Gte,
    #[serde(alias = "LESS_THAN")]
    Lt,
    #[serde(alias = "LESS_THAN_INCLUSIVE")]
    Lte,
    Contains,
    NotContains,
    In,
    NotIn,
    Regex,
    IsSet,
    IsNotSet,
    Modulo,
    PercentageSplit,
}

impl Operator {
    pub const ALL: [Operator; 15] = [
        Operator::Equal,
        Operator::NotEqual,
        Operator::Gt,
        Operator::Gte,
        Operator::Lt,
        Operator::Lte,
        Operator::Contains,
        Operator::NotContains,
        Operator::In,
        Operator::NotIn,
        Operator::Regex,
        Operator::IsSet,
        Operator::IsNotSet,
        Operator::Modulo,
        Operator::PercentageSplit,
    ];

    /// Whether the operator needs a condition value.
    pub fn needs_value(self) -> bool {
        !matches!(self, Operator::IsSet | Operator::IsNotSet)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum SegmentError {
    #[error("rules are not a valid rule tree: {0}")]
    Shape(String),
    #[error("rule tree is deeper than {MAX_DEPTH} levels")]
    TooDeep,
    #[error("more than {MAX_CONDITIONS} conditions")]
    TooManyConditions,
    #[error("rule tree is larger than {MAX_RULES_BYTES} bytes")]
    TooLarge,
    #[error("condition #{index}: property must be 1..={MAX_PROPERTY_CHARS} characters")]
    Property { index: usize },
    #[error("condition #{index}: operator {operator:?} needs a value")]
    MissingValue { index: usize, operator: Operator },
    #[error("condition #{index}: invalid regex: {message}")]
    Regex { index: usize, message: String },
    #[error("condition #{index}: invalid semver {value:?}")]
    Semver { index: usize, value: String },
    #[error(
        "condition #{index}: MODULO value must be \"divisor|remainder\" with a non-zero divisor"
    )]
    Modulo { index: usize },
    #[error("condition #{index}: PERCENTAGE_SPLIT value must be a number between 0 and 100")]
    Percentage { index: usize },
}

impl RuleNode {
    /// Parses the stored jsonb form.
    pub fn from_json(v: &serde_json::Value) -> Result<RuleNode, SegmentError> {
        RuleNode::deserialize(v).map_err(|e| SegmentError::Shape(e.to_string()))
    }

    /// Total number of conditions in the tree.
    pub fn condition_count(&self) -> usize {
        self.conditions.len()
            + self
                .rules
                .iter()
                .map(RuleNode::condition_count)
                .sum::<usize>()
    }

    /// Depth of the tree (the root counts as 1).
    pub fn depth(&self) -> usize {
        1 + self.rules.iter().map(RuleNode::depth).max().unwrap_or(0)
    }

    fn for_each_condition<'a>(&'a self, f: &mut impl FnMut(&'a Condition)) {
        self.conditions.iter().for_each(&mut *f);
        for r in &self.rules {
            r.for_each_condition(f);
        }
    }
}

/// Write-time validation used by the admin API (03 §3): depth, size, condition count, and that
/// every condition value parses for its operator.
pub fn validate(rules: &RuleNode) -> Result<(), SegmentError> {
    if rules.depth() > MAX_DEPTH {
        return Err(SegmentError::TooDeep);
    }
    if rules.condition_count() > MAX_CONDITIONS {
        return Err(SegmentError::TooManyConditions);
    }
    let size = serde_json::to_vec(rules)
        .map(|v| v.len())
        .unwrap_or(usize::MAX);
    if size > MAX_RULES_BYTES {
        return Err(SegmentError::TooLarge);
    }
    let mut index = 0;
    let mut err = None;
    rules.for_each_condition(&mut |c| {
        if err.is_none()
            && let Err(e) = validate_condition(index, c)
        {
            err = Some(e);
        }
        index += 1;
    });
    err.map_or(Ok(()), Err)
}

fn validate_condition(index: usize, c: &Condition) -> Result<(), SegmentError> {
    if c.operator != Operator::PercentageSplit {
        let n = c.property.chars().count();
        if n == 0 || n > MAX_PROPERTY_CHARS {
            return Err(SegmentError::Property { index });
        }
    }
    CompiledCondition::compile(index, c).map(|_| ())
}

// ---------------------------------------------------------------------------------------------
// Compiled form
// ---------------------------------------------------------------------------------------------

/// The serialisable input for compiling one segment (part of `EnvironmentData`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SegmentData {
    pub id: i64,
    pub name: String,
    /// The stored jsonb rule tree. Kept untyped so a malformed row cannot fail a whole snapshot.
    pub rules: serde_json::Value,
}

/// A segment ready for matching: regexes, numbers and semver bounds are parsed once.
#[derive(Debug, Clone)]
pub struct CompiledSegment {
    pub id: i64,
    pub name: Arc<str>,
    root: CompiledNode,
    /// `false` for an empty tree (never matches) or a tree that failed to compile.
    has_conditions: bool,
    /// Set when the stored rules failed to compile; the segment then never matches.
    pub compile_error: Option<SegmentError>,
}

#[derive(Debug, Clone)]
struct CompiledNode {
    ty: RuleType,
    conditions: Box<[CompiledCondition]>,
    rules: Box<[CompiledNode]>,
}

#[derive(Debug, Clone)]
struct CompiledCondition {
    property: Box<str>,
    op: Operator,
    v: CondValue,
}

/// Pre-parsed forms of a condition value.
#[derive(Debug, Clone, Default)]
struct CondValue {
    raw: Box<str>,
    /// `raw` parsed as an integer.
    int: Option<i64>,
    /// `raw` parsed as a float.
    float: Option<f64>,
    /// `true/1` or `false/0`, case-insensitive.
    boolean: Option<bool>,
    /// Present when the value ends with `:semver`.
    semver: Option<semver::Version>,
    /// `IN` / `NOT_IN` list.
    list: Box<[Box<str>]>,
    regex: Option<Regex>,
    modulo: Option<(f64, f64)>,
    percentage: Option<f64>,
}

impl CompiledSegment {
    /// Compiles a stored segment. Errors are returned; use [`CompiledSegment::compile_or_never`]
    /// when building snapshots, where a bad segment must not fail the environment.
    pub fn compile(data: &SegmentData) -> Result<CompiledSegment, SegmentError> {
        let tree = RuleNode::from_json(&data.rules)?;
        Self::compile_tree(data.id, &data.name, &tree)
    }

    /// Compiles a typed rule tree (used by the UI preview and the admin "test segment" endpoint).
    pub fn compile_tree(
        id: i64,
        name: &str,
        tree: &RuleNode,
    ) -> Result<CompiledSegment, SegmentError> {
        let mut index = 0;
        let root = compile_node(tree, &mut index)?;
        Ok(CompiledSegment {
            id,
            name: name.into(),
            root,
            has_conditions: index > 0,
            compile_error: None,
        })
    }

    /// Like [`compile`](Self::compile), but a broken segment becomes one that never matches,
    /// with the error kept in `compile_error`.
    pub fn compile_or_never(data: &SegmentData) -> CompiledSegment {
        match Self::compile(data) {
            Ok(s) => s,
            Err(e) => CompiledSegment {
                id: data.id,
                name: data.name.as_str().into(),
                root: CompiledNode {
                    ty: RuleType::All,
                    conditions: Box::new([]),
                    rules: Box::new([]),
                },
                has_conditions: false,
                compile_error: Some(e),
            },
        }
    }

    /// Does an identity with these traits belong to the segment?
    /// `env_key` is the environment's client key (used only by `PERCENTAGE_SPLIT`).
    pub fn matches(&self, identifier: Option<&str>, env_key: &str, traits: &[Trait]) -> bool {
        self.has_conditions
            && eval_node(
                &self.root,
                &Ctx {
                    segment_id: self.id,
                    identifier,
                    env_key,
                    traits,
                },
            )
    }
}

/// Per-node match result of [`CompiledSegment::trace`] (for previews: which condition passed).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Trace {
    pub result: bool,
    /// One entry per condition of this node, in order.
    pub conditions: Vec<bool>,
    /// One entry per child rule, in order.
    pub children: Vec<Trace>,
}

impl CompiledSegment {
    /// Like [`matches`](Self::matches), but reports every condition and child rule. Uses the
    /// same per-condition matcher as the runtime. An empty tree never matches.
    pub fn trace(&self, identifier: Option<&str>, env_key: &str, traits: &[Trait]) -> Trace {
        let ctx = Ctx {
            segment_id: self.id,
            identifier,
            env_key,
            traits,
        };
        let mut t = trace_node(&self.root, &ctx);
        t.result &= self.has_conditions;
        t
    }
}

fn trace_node(n: &CompiledNode, ctx: &Ctx<'_>) -> Trace {
    let conditions: Vec<bool> = n
        .conditions
        .iter()
        .map(|c| eval_condition(c, ctx))
        .collect();
    let children: Vec<Trace> = n.rules.iter().map(|r| trace_node(r, ctx)).collect();
    let mut items = conditions
        .iter()
        .copied()
        .chain(children.iter().map(|c| c.result));
    let result = match n.ty {
        RuleType::All => items.all(|b| b),
        RuleType::Any => items.any(|b| b),
        RuleType::None => !items.any(|b| b),
    };
    Trace {
        result,
        conditions,
        children,
    }
}

fn compile_node(n: &RuleNode, index: &mut usize) -> Result<CompiledNode, SegmentError> {
    let mut conditions = Vec::with_capacity(n.conditions.len());
    for c in &n.conditions {
        conditions.push(CompiledCondition::compile(*index, c)?);
        *index += 1;
    }
    let rules = n
        .rules
        .iter()
        .map(|r| compile_node(r, index))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(CompiledNode {
        ty: n.ty,
        conditions: conditions.into(),
        rules: rules.into(),
    })
}

impl CompiledCondition {
    fn compile(index: usize, c: &Condition) -> Result<CompiledCondition, SegmentError> {
        let op = c.operator;
        let raw = match (&c.value, op.needs_value()) {
            (Some(v), _) => v.as_str(),
            (None, false) => "",
            (None, true) => {
                return Err(SegmentError::MissingValue {
                    index,
                    operator: op,
                });
            }
        };
        let mut v = CondValue {
            raw: raw.into(),
            ..Default::default()
        };
        match op {
            Operator::IsSet | Operator::IsNotSet => {}
            Operator::Regex => {
                if raw.chars().count() > MAX_REGEX_CHARS {
                    return Err(SegmentError::Regex {
                        index,
                        message: "pattern too long".into(),
                    });
                }
                // Python `re.match` semantics: anchored at the start only.
                let re = RegexBuilder::new(&format!("^(?:{raw})"))
                    .size_limit(REGEX_SIZE_LIMIT)
                    .dfa_size_limit(REGEX_DFA_SIZE_LIMIT)
                    .build()
                    .map_err(|e| SegmentError::Regex {
                        index,
                        message: e.to_string(),
                    })?;
                v.regex = Some(re);
            }
            Operator::Modulo => {
                let parsed = raw.split_once('|').and_then(|(d, r)| {
                    let d: f64 = d.trim().parse().ok()?;
                    let r: f64 = r.trim().parse().ok()?;
                    (d != 0.0 && d.is_finite() && r.is_finite()).then_some((d, r))
                });
                v.modulo = Some(parsed.ok_or(SegmentError::Modulo { index })?);
            }
            Operator::PercentageSplit => {
                let p: f64 = raw
                    .trim()
                    .parse()
                    .map_err(|_| SegmentError::Percentage { index })?;
                if !(0.0..=100.0).contains(&p) {
                    return Err(SegmentError::Percentage { index });
                }
                v.percentage = Some(p);
            }
            Operator::In | Operator::NotIn => {
                v.list = parse_list(raw);
            }
            _ => {
                if let Some(ver) = raw.strip_suffix(":semver") {
                    let parsed = semver::Version::parse(ver).map_err(|_| SegmentError::Semver {
                        index,
                        value: raw.to_owned(),
                    })?;
                    v.semver = Some(parsed);
                }
                v.int = raw.parse().ok();
                v.float = raw.parse().ok().filter(|f: &f64| f.is_finite());
                v.boolean = parse_bool(raw);
            }
        }
        Ok(CompiledCondition {
            property: c.property.as_str().into(),
            op,
            v,
        })
    }
}

/// `a,b,c` (no trimming) or a JSON array of strings.
fn parse_list(raw: &str) -> Box<[Box<str>]> {
    if raw.starts_with('[')
        && let Ok(items) = serde_json::from_str::<Vec<serde_json::Value>>(raw)
    {
        return items
            .into_iter()
            .map(|v| match v {
                serde_json::Value::String(s) => s.into_boxed_str(),
                other => other.to_string().into_boxed_str(),
            })
            .collect();
    }
    raw.split(',').map(Into::into).collect()
}

fn parse_bool(s: &str) -> Option<bool> {
    if s.eq_ignore_ascii_case("true") || s == "1" {
        Some(true)
    } else if s.eq_ignore_ascii_case("false") || s == "0" {
        Some(false)
    } else {
        None
    }
}

struct Ctx<'a> {
    segment_id: i64,
    identifier: Option<&'a str>,
    env_key: &'a str,
    traits: &'a [Trait],
}

fn eval_node(n: &CompiledNode, ctx: &Ctx<'_>) -> bool {
    let mut items = n
        .conditions
        .iter()
        .map(|c| eval_condition(c, ctx))
        .chain(n.rules.iter().map(|r| eval_node(r, ctx)));
    match n.ty {
        RuleType::All => items.all(|b| b),
        RuleType::Any => items.any(|b| b),
        RuleType::None => !items.any(|b| b),
    }
}

fn eval_condition(c: &CompiledCondition, ctx: &Ctx<'_>) -> bool {
    if c.op == Operator::PercentageSplit {
        return match (ctx.identifier, c.v.percentage) {
            (Some(id), Some(p)) => percentage_for(ctx.segment_id, ctx.env_key, id) <= p,
            _ => false,
        };
    }
    let trait_value = lookup(ctx.traits, &c.property);
    match c.op {
        Operator::IsSet => trait_value.is_some(),
        Operator::IsNotSet => trait_value.is_none(),
        _ => match trait_value {
            None => false,
            Some(t) => match_trait(c.op, &c.v, t).unwrap_or(false),
        },
    }
}

/// `None` = the condition value could not be coerced to the trait's type (→ false).
fn match_trait(op: Operator, v: &CondValue, t: &TraitValue) -> Option<bool> {
    use Operator::*;
    match op {
        Equal | NotEqual | Gt | Gte | Lt | Lte => {
            if let TraitValue::Bool(b) = t {
                let want = v.boolean?;
                return Some(match op {
                    Equal => *b == want,
                    NotEqual => *b != want,
                    _ => false,
                });
            }
            let ord = compare(v, t)?;
            Some(match op {
                Equal => ord == Ordering::Equal,
                NotEqual => ord != Ordering::Equal,
                Gt => ord == Ordering::Greater,
                Gte => ord != Ordering::Less,
                Lt => ord == Ordering::Less,
                Lte => ord != Ordering::Greater,
                _ => unreachable!(),
            })
        }
        Contains => match t {
            TraitValue::String(s) => Some(s.contains(&*v.raw)),
            _ => None,
        },
        NotContains => match t {
            TraitValue::String(s) => Some(!s.contains(&*v.raw)),
            _ => None,
        },
        In | NotIn => {
            let found = string_form(t, |s| v.list.iter().any(|item| &**item == s))?;
            Some(if op == In { found } else { !found })
        }
        Regex => {
            let re = v.regex.as_ref()?;
            string_form(t, |s| re.is_match(s))
        }
        Modulo => {
            let (d, r) = v.modulo?;
            let x = match t {
                TraitValue::Int(i) => *i as f64,
                TraitValue::Float(f) => *f,
                _ => return None,
            };
            Some(x % d == r)
        }
        IsSet | IsNotSet | PercentageSplit => unreachable!(),
    }
}

/// Ordering of the trait relative to the condition value (trait `cmp` value).
fn compare(v: &CondValue, t: &TraitValue) -> Option<Ordering> {
    match t {
        TraitValue::String(s) => match &v.semver {
            Some(bound) => {
                let ver = semver::Version::parse(s).ok()?;
                Some(ver.cmp_precedence(bound))
            }
            // Lexicographic by code point, as Python compares str (Flagsmith parity).
            None => Some(s.as_str().cmp(&v.raw)),
        },
        _ if v.semver.is_some() => None,
        TraitValue::Int(i) => match v.int {
            Some(n) => Some(i.cmp(&n)),
            None => (*i as f64).partial_cmp(&v.float?),
        },
        TraitValue::Float(f) => f.partial_cmp(&v.float?),
        // Booleans are handled in `match_trait` (only EQUAL/NOT_EQUAL apply).
        TraitValue::Bool(_) => None,
        TraitValue::Null => None,
    }
}

/// Calls `f` with the decimal / literal string form of the trait (for `IN` and `REGEX`).
fn string_form(t: &TraitValue, f: impl FnOnce(&str) -> bool) -> Option<bool> {
    match t {
        TraitValue::String(s) => Some(f(s)),
        TraitValue::Int(i) => Some(f(&i.to_string())),
        TraitValue::Float(x) => Some(f(&serde_json::Number::from_f64(*x)?.to_string())),
        TraitValue::Bool(b) => Some(f(if *b { "true" } else { "false" })),
        TraitValue::Null => None,
    }
}

/// Flagsmith Edge percentage for `[segment_id, "<env_key>_<identifier>"]` (03 §4).
pub fn percentage_for(segment_id: i64, env_key: &str, identifier: &str) -> f64 {
    let ids = [segment_id.to_string(), format!("{env_key}_{identifier}")];
    hashed_percentage(&ids)
}

/// `get_hashed_percentage_for_object_ids` from the Flagsmith engine.
pub fn hashed_percentage(object_ids: &[String]) -> f64 {
    let mut iterations = 1usize;
    loop {
        let mut to_hash = String::new();
        for i in 0..iterations {
            for (j, id) in object_ids.iter().enumerate() {
                if i > 0 || j > 0 {
                    to_hash.push(',');
                }
                to_hash.push_str(id);
            }
        }
        let digest = Md5::digest(to_hash.as_bytes());
        let mut bytes = [0u8; 16];
        bytes.copy_from_slice(&digest);
        let n = u128::from_be_bytes(bytes);
        let value = (n % 9999) as f64 / 9998.0 * 100.0;
        if value < 100.0 || iterations > 16 {
            return value;
        }
        iterations += 1;
    }
}
