//! Value kinds, validation and the Flagsmith wire mapping (D8, D12.2).

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

/// Maximum serialised size of a stored value (matches the DB CHECK).
pub const MAX_VALUE_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ValueKind {
    /// A pure on/off switch: never has a value (`feature_state_value: null`).
    BooleanOnly,
    /// JSON `true`/`false`, sent as a JSON boolean.
    Bool,
    /// i64, sent as a JSON number.
    Int,
    /// Integer 0..=100, sent as a JSON number.
    Percent,
    /// JSON string, sent as a string.
    String,
    /// Any JSON, sent as compact JSON **text** (a string), as Flagsmith does.
    Json,
}

impl ValueKind {
    pub const ALL: [ValueKind; 6] = [
        ValueKind::BooleanOnly,
        ValueKind::Bool,
        ValueKind::Int,
        ValueKind::Percent,
        ValueKind::String,
        ValueKind::Json,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            ValueKind::BooleanOnly => "boolean_only",
            ValueKind::Bool => "bool",
            ValueKind::Int => "int",
            ValueKind::Percent => "percent",
            ValueKind::String => "string",
            ValueKind::Json => "json",
        }
    }

    /// Kinds that may carry a JSON Schema (`feature.value_schema`).
    pub fn allows_schema(self) -> bool {
        matches!(self, ValueKind::String | ValueKind::Json)
    }
}

impl fmt::Display for ValueKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("unknown value kind {0:?}")]
pub struct UnknownValueKind(pub String);

impl FromStr for ValueKind {
    type Err = UnknownValueKind;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        ValueKind::ALL
            .into_iter()
            .find(|k| k.as_str() == s)
            .ok_or_else(|| UnknownValueKind(s.to_owned()))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ValueError {
    #[error("a boolean_only flag has no value")]
    NoValueAllowed,
    #[error("expected a JSON boolean")]
    ExpectedBool,
    #[error("expected an integer")]
    ExpectedInt,
    #[error("expected an integer between 0 and 100")]
    ExpectedPercent,
    #[error("expected a JSON string")]
    ExpectedString,
    #[error("use no value instead of JSON null")]
    JsonNull,
    #[error("value is larger than {MAX_VALUE_BYTES} bytes")]
    TooLarge,
}

/// Validates a value against its kind. `None` ("no value") is valid for every kind.
/// JSON Schema validation (`feature.value_schema`) is done by `vexil-admin`, not here.
pub fn validate(kind: ValueKind, value: &Option<Value>) -> Result<(), ValueError> {
    let Some(v) = value else { return Ok(()) };
    if v.is_null() {
        return Err(ValueError::JsonNull);
    }
    match kind {
        ValueKind::BooleanOnly => return Err(ValueError::NoValueAllowed),
        ValueKind::Bool if !v.is_boolean() => return Err(ValueError::ExpectedBool),
        ValueKind::Int if v.as_i64().is_none() => return Err(ValueError::ExpectedInt),
        ValueKind::Percent if !v.as_i64().is_some_and(|n| (0..=100).contains(&n)) => {
            return Err(ValueError::ExpectedPercent);
        }
        ValueKind::String if !v.is_string() => return Err(ValueError::ExpectedString),
        _ => {}
    }
    if serialized_len(v) > MAX_VALUE_BYTES {
        return Err(ValueError::TooLarge);
    }
    Ok(())
}

fn serialized_len(v: &Value) -> usize {
    struct Counter(usize);
    impl std::io::Write for Counter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0 += buf.len();
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut c = Counter(0);
    let _ = serde_json::to_writer(&mut c, v);
    c.0
}

/// The `feature_state_value` sent to SDKs for a stored value (D8).
pub fn to_wire(kind: ValueKind, value: &Option<Value>) -> Value {
    match (kind, value) {
        (_, None) => Value::Null,
        (ValueKind::BooleanOnly, Some(_)) => Value::Null,
        (ValueKind::Json, Some(v)) => Value::String(serde_json::to_string(v).unwrap_or_default()),
        (_, Some(v)) => v.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn kind_roundtrip() {
        for k in ValueKind::ALL {
            assert_eq!(k.as_str().parse::<ValueKind>().unwrap(), k);
            assert_eq!(serde_json::to_value(k).unwrap(), json!(k.as_str()));
        }
        assert!("nope".parse::<ValueKind>().is_err());
    }

    #[test]
    fn validation() {
        use ValueKind::*;
        let ok = [
            (BooleanOnly, None),
            (Bool, Some(json!(true))),
            (Int, Some(json!(-5))),
            (Percent, Some(json!(0))),
            (Percent, Some(json!(100))),
            (String, Some(json!("de,fr"))),
            (Json, Some(json!({"a": 1}))),
            (Json, Some(json!([1, 2]))),
            (Json, Some(json!("text"))),
        ];
        for (k, v) in ok {
            assert_eq!(validate(k, &v), Ok(()), "{k} {v:?}");
        }
        let bad = [
            (BooleanOnly, Some(json!(true)), ValueError::NoValueAllowed),
            (Bool, Some(json!("true")), ValueError::ExpectedBool),
            (Int, Some(json!(1.5)), ValueError::ExpectedInt),
            (Int, Some(json!("1")), ValueError::ExpectedInt),
            (Percent, Some(json!(101)), ValueError::ExpectedPercent),
            (Percent, Some(json!(-1)), ValueError::ExpectedPercent),
            (String, Some(json!(1)), ValueError::ExpectedString),
            (Json, Some(json!(null)), ValueError::JsonNull),
            (
                Json,
                Some(json!("x".repeat(MAX_VALUE_BYTES))),
                ValueError::TooLarge,
            ),
        ];
        for (k, v, e) in bad {
            assert_eq!(validate(k, &v), Err(e), "{k} {v:?}");
        }
    }

    #[test]
    fn wire_mapping() {
        use ValueKind::*;
        assert_eq!(to_wire(BooleanOnly, &None), Value::Null);
        assert_eq!(to_wire(Bool, &Some(json!(false))), json!(false));
        assert_eq!(to_wire(Int, &Some(json!(42))), json!(42));
        assert_eq!(to_wire(Percent, &Some(json!(25))), json!(25));
        assert_eq!(to_wire(String, &Some(json!("de,fr"))), json!("de,fr"));
        assert_eq!(to_wire(String, &None), Value::Null);
        assert_eq!(
            to_wire(Json, &Some(json!({"year_1": 0, "month_3": 100}))),
            json!("{\"year_1\":0,\"month_3\":100}")
        );
    }
}
