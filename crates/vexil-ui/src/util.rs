//! Small browser helpers and formatting shared by the pages.

use serde_json::Value;
use wasm_bindgen::JsCast;

pub fn window() -> web_sys::Window {
    web_sys::window().expect("window")
}

#[cfg_attr(feature = "mock", allow(dead_code))]
pub fn cookie(name: &str) -> Option<String> {
    let doc = window()
        .document()?
        .dyn_into::<web_sys::HtmlDocument>()
        .ok()?;
    let all = doc.cookie().ok()?;
    all.split(';').find_map(|kv| {
        let (k, v) = kv.trim().split_once('=')?;
        (k == name).then(|| v.to_string())
    })
}

pub fn storage_get(key: &str) -> Option<String> {
    window()
        .local_storage()
        .ok()
        .flatten()?
        .get_item(key)
        .ok()
        .flatten()
}

pub fn storage_set(key: &str, value: &str) {
    if let Ok(Some(s)) = window().local_storage() {
        let _ = s.set_item(key, value);
    }
}

pub fn copy(text: &str) {
    let _ = window().navigator().clipboard().write_text(text);
}

pub fn now_ms() -> f64 {
    js_sys::Date::now()
}

/// Milliseconds since the epoch for an RFC 3339 timestamp.
pub fn parse_ms(ts: &str) -> Option<f64> {
    let v = js_sys::Date::parse(ts);
    (!v.is_nan()).then_some(v)
}

pub fn iso_in_days(days: f64) -> String {
    let d = js_sys::Date::new(&(now_ms() + days * 86_400_000.0).into());
    d.to_iso_string().as_string().unwrap_or_default()
}

pub fn days_since(ts: Option<&str>) -> Option<i64> {
    let t = parse_ms(ts?)?;
    Some(((now_ms() - t) / 86_400_000.0).floor().max(0.0) as i64)
}

/// "just now", "5 min ago", "3 h ago", "1 day ago", "12 days ago".
pub fn ago(ts: Option<&str>) -> String {
    let Some(t) = ts.and_then(parse_ms) else {
        return "never".into();
    };
    let s = ((now_ms() - t) / 1000.0).max(0.0);
    if s < 60.0 {
        "just now".into()
    } else if s < 3600.0 {
        format!("{} min ago", (s / 60.0) as i64)
    } else if s < 86_400.0 {
        format!("{} h ago", (s / 3600.0) as i64)
    } else {
        let d = (s / 86_400.0) as i64;
        if d == 1 {
            "1 day ago".into()
        } else {
            format!("{d} days ago")
        }
    }
}

/// "in 2 days · 2 Dec", "Today 23:59", "expired", "Never".
pub fn expires(ts: Option<&str>) -> String {
    let Some(t) = ts.and_then(parse_ms) else {
        return "Never".into();
    };
    let d = js_sys::Date::new(&t.into());
    let left = t - now_ms();
    if left <= 0.0 {
        return "expired".into();
    }
    let hm = format!("{:02}:{:02}", d.get_hours(), d.get_minutes());
    let day = format!("{} {}", d.get_date(), MONTHS[d.get_month() as usize % 12]);
    let today = js_sys::Date::new_0();
    if today.get_date() == d.get_date() && today.get_month() == d.get_month() && left < 86_400_000.0
    {
        format!("Today {hm}")
    } else {
        let days = (left / 86_400_000.0).ceil() as i64;
        format!("in {days} day{} · {day}", if days == 1 { "" } else { "s" })
    }
}

/// "2 Dec 14:02".
pub fn short_time(ts: &str) -> String {
    let Some(t) = parse_ms(ts) else {
        return ts.to_string();
    };
    let d = js_sys::Date::new(&t.into());
    format!(
        "{} {} {:02}:{:02}",
        d.get_date(),
        MONTHS[d.get_month() as usize % 12],
        d.get_hours(),
        d.get_minutes()
    )
}

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

pub fn initials(name: &str) -> String {
    let mut it = name
        .split(|c: char| c.is_whitespace() || c == '-' || c == '_')
        .filter(|w| !w.is_empty());
    let a = it.next().and_then(|w| w.chars().next());
    let b = it.next().and_then(|w| w.chars().next());
    match (a, b) {
        (Some(a), Some(b)) => format!("{a}{b}").to_uppercase(),
        (Some(_), None) => name
            .chars()
            .filter(|c| c.is_alphanumeric())
            .take(2)
            .collect::<String>()
            .to_uppercase(),
        _ => "?".into(),
    }
}

/// How a value is shown in the matrix and tables.
pub fn value_label(kind: &str, enabled: bool, v: &Value) -> String {
    match kind {
        "boolean_only" => {
            if enabled {
                "on".into()
            } else {
                "off".into()
            }
        }
        "percent" => match v.as_i64() {
            Some(n) => format!("{n}%"),
            None => "—".into(),
        },
        _ => json_summary(v),
    }
}

/// `{"month_3":100,"year_1":0}` → `month_3:100` (the largest weight), strings as is.
pub fn json_summary(v: &Value) -> String {
    match v {
        Value::Null => "—".into(),
        Value::String(s) if s.is_empty() => "\"\"".into(),
        Value::String(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::Object(m) => {
            let best = m
                .iter()
                .filter_map(|(k, v)| v.as_f64().map(|n| (k, n)))
                .max_by(|a, b| a.1.total_cmp(&b.1));
            match best {
                Some((k, n)) => format!("{k}:{n}"),
                None => serde_json::to_string(v).unwrap_or_default(),
            }
        }
        Value::Array(_) => serde_json::to_string(v).unwrap_or_default(),
    }
}

/// Text in a value editor for a stored value.
pub fn value_to_input(kind: &str, v: &Value) -> String {
    match (kind, v) {
        (_, Value::Null) => String::new(),
        ("string", Value::String(s)) => s.clone(),
        ("json", v) => serde_json::to_string_pretty(v).unwrap_or_default(),
        (_, v) => match v {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        },
    }
}

/// Parse editor text into a typed value for `kind`; `Err` holds the message shown under the field.
pub fn input_to_value(kind: &str, text: &str) -> Result<Value, String> {
    match kind {
        "boolean_only" => Ok(Value::Null),
        "bool" => match text.trim() {
            "true" => Ok(Value::Bool(true)),
            "false" => Ok(Value::Bool(false)),
            _ => Err("Use true or false.".into()),
        },
        "int" => text
            .trim()
            .parse::<i64>()
            .map(Value::from)
            .map_err(|_| "Use a whole number.".into()),
        "percent" => match text.trim().parse::<i64>() {
            Ok(n) if (0..=100).contains(&n) => Ok(Value::from(n)),
            _ => Err("Use a whole number from 0 to 100.".into()),
        },
        "string" => {
            if text.len() > 1024 {
                Err("At most 1 KB.".into())
            } else {
                Ok(Value::String(text.to_string()))
            }
        }
        "json" => serde_json::from_str(text).map_err(|e| format!("Not valid JSON: {e}")),
        _ => Ok(Value::String(text.to_string())),
    }
}

pub fn kind_label(kind: &str) -> &'static str {
    match kind {
        "boolean_only" => "boolean",
        "bool" => "true/false",
        "int" => "integer",
        "percent" => "percent",
        "string" => "string",
        "json" => "json",
        _ => "value",
    }
}

pub fn role_title(role: &str) -> String {
    let mut c = role.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

pub fn feature_name_ok(name: &str) -> bool {
    let b = name.as_bytes();
    (2..=100).contains(&b.len())
        && b[0].is_ascii_lowercase()
        && b[1..]
            .iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'_')
}

/// A suggested fix for an invalid flag key (`account_page_enabled.` → `account_page_enabled`).
pub fn suggest_name(name: &str) -> Option<String> {
    let mut s: String = name
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();
    while s.contains("__") {
        s = s.replace("__", "_");
    }
    let s = s
        .trim_matches('_')
        .trim_start_matches(|c: char| c.is_ascii_digit())
        .to_string();
    (feature_name_ok(&s) && s != name).then_some(s)
}
