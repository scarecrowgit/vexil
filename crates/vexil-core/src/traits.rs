//! Request traits: typed values, input limits and normalisation (03-evaluation.md §5).
//!
//! Traits only ever come from the request. They are never stored.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

/// Max request body for `POST /identities/` (enforced by the runtime's body-limit layer).
pub const MAX_BODY_BYTES: usize = 16 * 1024;
/// Max identifier length in Unicode scalar values.
pub const MAX_IDENTIFIER_CHARS: usize = 200;
/// Max number of traits after de-duplication.
pub const MAX_TRAITS: usize = 20;
/// Max trait key length in Unicode scalar values.
pub const MAX_TRAIT_KEY_CHARS: usize = 64;
/// Max string trait value length in bytes.
pub const MAX_TRAIT_VALUE_BYTES: usize = 1024;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum TraitValue {
    /// JSON `null`: the trait is treated as not set (Flagsmith's "delete trait").
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    String(String),
}

impl TraitValue {
    /// Converts a request JSON value. Objects and arrays are rejected.
    pub fn from_json(v: &Value) -> Result<TraitValue, TraitError> {
        Ok(match v {
            Value::Null => TraitValue::Null,
            Value::Bool(b) => TraitValue::Bool(*b),
            Value::Number(n) => match n.as_i64() {
                Some(i) => TraitValue::Int(i),
                None => TraitValue::Float(n.as_f64().ok_or(TraitError::InvalidValue)?),
            },
            Value::String(s) => {
                if s.len() > MAX_TRAIT_VALUE_BYTES {
                    return Err(TraitError::ValueTooLong);
                }
                TraitValue::String(s.clone())
            }
            Value::Array(_) | Value::Object(_) => return Err(TraitError::InvalidValue),
        })
    }

    pub fn to_json(&self) -> Value {
        match self {
            TraitValue::Null => Value::Null,
            TraitValue::Bool(b) => Value::Bool(*b),
            TraitValue::Int(i) => Value::from(*i),
            TraitValue::Float(f) => {
                serde_json::Number::from_f64(*f).map_or(Value::Null, Value::Number)
            }
            TraitValue::String(s) => Value::String(s.clone()),
        }
    }

    pub fn is_null(&self) -> bool {
        matches!(self, TraitValue::Null)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Trait {
    pub key: String,
    pub value: TraitValue,
}

impl Trait {
    pub fn new(key: impl Into<String>, value: TraitValue) -> Self {
        Trait {
            key: key.into(),
            value,
        }
    }
    pub fn str(key: impl Into<String>, value: impl Into<String>) -> Self {
        Trait::new(key, TraitValue::String(value.into()))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum TraitError {
    #[error("identifier must be 1..={MAX_IDENTIFIER_CHARS} characters without control characters")]
    InvalidIdentifier,
    #[error("no more than {MAX_TRAITS} traits")]
    TooManyTraits,
    #[error("trait key must be 1..={MAX_TRAIT_KEY_CHARS} characters without control characters")]
    InvalidKey,
    #[error("trait value is longer than {MAX_TRAIT_VALUE_BYTES} bytes")]
    ValueTooLong,
    #[error("trait value must be a string, number, boolean or null")]
    InvalidValue,
}

fn bounded_no_control(s: &str, max_chars: usize) -> bool {
    let mut n = 0usize;
    for c in s.chars() {
        if c.is_control() {
            return false;
        }
        n += 1;
        if n > max_chars {
            return false;
        }
    }
    n >= 1
}

pub fn validate_identifier(id: &str) -> Result<(), TraitError> {
    if bounded_no_control(id, MAX_IDENTIFIER_CHARS) {
        Ok(())
    } else {
        Err(TraitError::InvalidIdentifier)
    }
}

pub fn validate_trait_key(key: &str) -> Result<(), TraitError> {
    if bounded_no_control(key, MAX_TRAIT_KEY_CHARS) {
        Ok(())
    } else {
        Err(TraitError::InvalidKey)
    }
}

/// De-duplicates traits (the last value for a key wins, at the position of the key's first
/// occurrence) and enforces the count limit. Keys must already be validated.
pub fn normalize(traits: Vec<Trait>) -> Result<Vec<Trait>, TraitError> {
    let mut out: Vec<Trait> = Vec::with_capacity(traits.len());
    for t in traits {
        match out.iter_mut().find(|o| o.key == t.key) {
            Some(o) => o.value = t.value,
            None => out.push(t),
        }
    }
    if out.len() > MAX_TRAITS {
        return Err(TraitError::TooManyTraits);
    }
    Ok(out)
}

/// Looks a trait up for evaluation; `null` counts as not set.
#[inline]
pub fn lookup<'t>(traits: &'t [Trait], key: &str) -> Option<&'t TraitValue> {
    traits
        .iter()
        .find(|t| t.key == key)
        .map(|t| &t.value)
        .filter(|v| !v.is_null())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn from_json() {
        assert_eq!(
            TraitValue::from_json(&json!("a")).unwrap(),
            TraitValue::String("a".into())
        );
        assert_eq!(
            TraitValue::from_json(&json!(3)).unwrap(),
            TraitValue::Int(3)
        );
        assert_eq!(
            TraitValue::from_json(&json!(1.5)).unwrap(),
            TraitValue::Float(1.5)
        );
        assert_eq!(
            TraitValue::from_json(&json!(true)).unwrap(),
            TraitValue::Bool(true)
        );
        assert_eq!(
            TraitValue::from_json(&json!(null)).unwrap(),
            TraitValue::Null
        );
        assert_eq!(
            TraitValue::from_json(&json!([1])),
            Err(TraitError::InvalidValue)
        );
        assert_eq!(
            TraitValue::from_json(&json!({})),
            Err(TraitError::InvalidValue)
        );
        assert_eq!(
            TraitValue::from_json(&json!("x".repeat(1025))),
            Err(TraitError::ValueTooLong)
        );
        assert!(TraitValue::from_json(&json!("x".repeat(1024))).is_ok());
    }

    #[test]
    fn limits() {
        assert!(validate_identifier("user:42").is_ok());
        assert!(validate_identifier(&"é".repeat(200)).is_ok());
        assert!(validate_identifier(&"é".repeat(201)).is_err());
        assert!(validate_identifier("").is_err());
        assert!(validate_identifier("a\nb").is_err());
        assert!(validate_trait_key(&"k".repeat(64)).is_ok());
        assert!(validate_trait_key(&"k".repeat(65)).is_err());
    }

    #[test]
    fn normalize_dedup() {
        let t = normalize(vec![
            Trait::str("a", "1"),
            Trait::str("b", "2"),
            Trait::str("a", "3"),
        ])
        .unwrap();
        assert_eq!(t, vec![Trait::str("a", "3"), Trait::str("b", "2")]);
        let many: Vec<_> = (0..21).map(|i| Trait::str(format!("k{i}"), "v")).collect();
        assert_eq!(normalize(many), Err(TraitError::TooManyTraits));
        let dup: Vec<_> = (0..30)
            .map(|i| Trait::str(format!("k{}", i % 5), "v"))
            .collect();
        assert_eq!(normalize(dup).unwrap().len(), 5);
    }

    #[test]
    fn lookup_null_is_unset() {
        let t = vec![Trait::new("a", TraitValue::Null), Trait::str("b", "x")];
        assert!(lookup(&t, "a").is_none());
        assert!(lookup(&t, "b").is_some());
        assert!(lookup(&t, "c").is_none());
    }
}
