//! Name rules of the Vexil schema (00-decisions D7, migrations/0001_init.sql CHECKs) and helpers.

use std::sync::LazyLock;

use regex::Regex;

static FEATURE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[a-z][a-z0-9_]{1,99}$").unwrap());
static SLUG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[a-z0-9][a-z0-9-]{0,62}$").unwrap());
static SEGMENT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z0-9][a-z0-9_.-]{0,99}$").unwrap());
static CLIENT_KEY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_.-]{8,128}$").unwrap());

pub fn valid_feature_name(s: &str) -> bool {
    FEATURE.is_match(s)
}
pub fn valid_slug(s: &str) -> bool {
    SLUG.is_match(s)
}
pub fn valid_segment_name(s: &str) -> bool {
    SEGMENT.is_match(s)
}
pub fn valid_client_key(s: &str) -> bool {
    CLIENT_KEY.is_match(s)
}

/// Lowercase, every run of other characters → `sep`, trimmed, truncated.
fn squash(s: &str, keep: impl Fn(char) -> bool, sep: char, max: usize) -> String {
    let mut out = String::new();
    let mut pending = false;
    for c in s.chars().flat_map(char::to_lowercase) {
        if c.is_ascii_alphanumeric() || keep(c) {
            if pending && !out.is_empty() {
                out.push(sep);
            }
            pending = false;
            out.push(c);
        } else {
            pending = true;
        }
    }
    out.truncate(max);
    out.trim_end_matches(|c: char| !c.is_ascii_alphanumeric())
        .to_string()
}

/// Project / environment slug proposal: `Site Prod` → `site-prod`.
pub fn slugify(s: &str) -> String {
    let out = squash(s, |_| false, '-', 63);
    if out.is_empty() { "x".into() } else { out }
}

/// Segment name proposal: keeps `_` and `.`.
pub fn segment_slug(s: &str) -> String {
    let out = squash(s, |c| c == '_' || c == '.' || c == '-', '-', 100);
    if out.is_empty() {
        "segment".into()
    } else {
        out
    }
}

/// Feature rename proposal: `account_page_enabled.` → `account_page_enabled`, `Foo-Bar` → `foo_bar`.
pub fn feature_name_suggestion(s: &str) -> String {
    let mut out = squash(s, |c| c == '_', '_', 100);
    while out.starts_with(|c: char| c.is_ascii_digit() || c == '_') {
        out.remove(0);
    }
    if out.len() < 2 {
        out = format!("flag_{out}");
    }
    out
}

/// Make `base` unique against `taken` by appending `-2`, `-3`, … (or `_2` for features).
pub fn unique(base: &str, sep: char, taken: &mut std::collections::HashSet<String>) -> String {
    let mut candidate = base.to_string();
    let mut n = 2;
    while taken.contains(&candidate) {
        candidate = format!("{base}{sep}{n}");
        n += 1;
    }
    taken.insert(candidate.clone());
    candidate
}

/// `30d`, `12h`, `90m`, `3600s`.
pub fn parse_duration(s: &str) -> Option<chrono::Duration> {
    let s = s.trim();
    let (num, unit) = s.split_at(s.find(|c: char| !c.is_ascii_digit())?);
    let n: i64 = num.parse().ok()?;
    match unit {
        "d" => Some(chrono::Duration::days(n)),
        "h" => Some(chrono::Duration::hours(n)),
        "m" => Some(chrono::Duration::minutes(n)),
        "s" => Some(chrono::Duration::seconds(n)),
        _ => None,
    }
}

pub fn is_protected_name(name: &str) -> bool {
    let n = name.to_lowercase();
    n.split(|c: char| !c.is_ascii_alphanumeric())
        .any(|w| matches!(w, "prod" | "production" | "live" | "prd"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert!(valid_feature_name("wallet_credit_exchange"));
        assert!(!valid_feature_name("account_page_enabled."));
        assert!(!valid_feature_name("explore_card:"));
        assert!(!valid_feature_name("A_b"));
        assert_eq!(
            feature_name_suggestion("account_page_enabled."),
            "account_page_enabled"
        );
        assert_eq!(feature_name_suggestion("explore_card:"), "explore_card");
        assert_eq!(
            feature_name_suggestion("New Checkout-Flow"),
            "new_checkout_flow"
        );
        assert_eq!(feature_name_suggestion("1st"), "st");
        assert_eq!(feature_name_suggestion("9"), "flag_");
        assert_eq!(slugify("Site Admin (v2)"), "site-admin-v2");
        assert_eq!(slugify("prod"), "prod");
        assert_eq!(segment_slug("Brand A"), "brand-a");
        assert_eq!(segment_slug("brand-a"), "brand-a");
        assert!(valid_segment_name(&segment_slug("Über Users!")));
        assert!(is_protected_name("Production"));
        assert!(is_protected_name("site-prod"));
        assert!(!is_protected_name("product-dev"));
        assert_eq!(parse_duration("30d"), Some(chrono::Duration::days(30)));
        assert_eq!(parse_duration("x"), None);
        let mut taken = ["prod".to_string()].into_iter().collect();
        assert_eq!(unique("prod", '-', &mut taken), "prod-2");
    }
}
