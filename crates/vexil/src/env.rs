//! Configuration from environment variables (09-operations.md §1).
//!
//! * `VEXIL_X_FILE=/path` sets `VEXIL_X` from the file (trailing newline trimmed); the `_FILE`
//!   form wins.
//! * Durations accept `250ms`, `2s`, `15m`, `12h`, `365d` or bare seconds.
//! * Unknown `VEXIL_*` variables are reported (a warning, so test harnesses may export their own).

use std::time::Duration;

use anyhow::{Context, Result, bail};

/// Every variable the server reads (09 §1) plus a few used by tooling.
const KNOWN: &[&str] = &[
    "VEXIL_MODE",
    "VEXIL_DATABASE_URL",
    "VEXIL_RUNTIME_DATABASE_URL",
    "VEXIL_DATABASE_MAX_CONNECTIONS",
    "VEXIL_RUNTIME_LISTEN",
    "VEXIL_RUNTIME_BASE_PATH",
    "VEXIL_ADMIN_LISTEN",
    "VEXIL_METRICS_LISTEN",
    "VEXIL_PUBLIC_ADMIN_URL",
    "VEXIL_ADMIN_PUBLIC_URL",
    "VEXIL_SECRET_KEY",
    "VEXIL_SECRET_KEY_PREVIOUS",
    "VEXIL_TRUSTED_PROXIES",
    "VEXIL_SHUTDOWN_GRACE",
    "VEXIL_READY_DRAIN_DELAY",
    "VEXIL_SNAPSHOT_POLL_INTERVAL",
    "VEXIL_SNAPSHOT_MAX_AGE",
    "VEXIL_SNAPSHOT_DIR",
    "VEXIL_CORS_ALLOWED_ORIGINS",
    "VEXIL_CORS_EXTRA_HEADERS",
    "VEXIL_RATE_LIMIT_PER_IP",
    "VEXIL_RL_IP_EXEMPT",
    "VEXIL_RATE_LIMIT_PER_KEY",
    "VEXIL_MAX_BODY_BYTES",
    "VEXIL_MAX_TRAITS",
    "VEXIL_MAX_IDENTIFIER_LEN",
    "VEXIL_MAX_TRAIT_KEY_LEN",
    "VEXIL_MAX_TRAIT_VALUE_BYTES",
    "VEXIL_ENV_DOCUMENT",
    "VEXIL_FLAGS_CACHE_MAX_AGE",
    "VEXIL_ACCESS_LOG_SAMPLE",
    "VEXIL_UI_ENABLED",
    "VEXIL_LOCAL_AUTH_ENABLED",
    "VEXIL_OIDC_GOOGLE_CLIENT_ID",
    "VEXIL_OIDC_GOOGLE_CLIENT_SECRET",
    "VEXIL_OIDC_GITHUB_CLIENT_ID",
    "VEXIL_OIDC_GITHUB_CLIENT_SECRET",
    "VEXIL_OIDC_ALLOWED_DOMAINS",
    "VEXIL_OIDC_REQUIRE_TOTP",
    "VEXIL_REQUIRE_2FA",
    "VEXIL_SESSION_TTL",
    "VEXIL_SESSION_IDLE_TTL",
    "VEXIL_LOGIN_MAX_FAILURES",
    "VEXIL_LOGIN_LOCKOUT",
    "VEXIL_INVITE_TTL",
    "VEXIL_TOKEN_MAX_TTL",
    "VEXIL_IDENTITY_OVERRIDE_MAX_TTL",
    "VEXIL_PROTECTED_OVERRIDE_TTL_REQUIRED",
    "VEXIL_AUDIT_HASH_CHAIN",
    "VEXIL_SMTP_URL",
    "VEXIL_SMTP_FROM",
    "VEXIL_PROMETHEUS_URL",
    "VEXIL_PUBLIC_RUNTIME_URL",
    "VEXIL_PROTECTED_UNDO_WINDOW",
    "VEXIL_LOG_FORMAT",
    "VEXIL_LOG_CLIENT_IP",
    // tooling (importer, shadow, tests)
    "VEXIL_IMPORT_SOURCE",
    "VEXIL_INVITE_BASE_URL",
    "VEXIL_SHADOW_FLAGSMITH_DB",
    "VEXIL_TEST_DATABASE_URL",
];

/// Applies `*_FILE` variables. Must run before any thread is spawned.
pub fn apply_file_vars() -> Result<()> {
    let file_vars: Vec<(String, String)> = std::env::vars()
        .filter(|(k, _)| k.starts_with("VEXIL_") && k.ends_with("_FILE"))
        .collect();
    for (k, path) in file_vars {
        let base = k.trim_end_matches("_FILE");
        let v =
            std::fs::read_to_string(&path).with_context(|| format!("{k}: cannot read {path}"))?;
        let v = v.trim_end_matches(['\n', '\r']);
        // SAFETY: called at the very start of `main`, before the Tokio runtime or any other
        // thread exists, so nothing can read the environment concurrently.
        unsafe { std::env::set_var(base, v) };
    }
    Ok(())
}

/// Names of set `VEXIL_*` variables that the server does not know.
pub fn unknown_vars() -> Vec<String> {
    std::env::vars()
        .map(|(k, _)| k)
        .filter(|k| {
            k.starts_with("VEXIL_") && !k.ends_with("_FILE") && !KNOWN.contains(&k.as_str())
        })
        .collect()
}

pub fn var(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.trim().is_empty())
}

pub fn string_or(name: &str, default: &str) -> String {
    var(name).unwrap_or_else(|| default.to_owned())
}

pub fn parse_duration(s: &str) -> Result<Duration> {
    let s = s.trim();
    let split = s
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(s.len());
    let (num, unit) = s.split_at(split);
    let n: f64 = num
        .parse()
        .with_context(|| format!("invalid duration {s:?}"))?;
    let secs = match unit.trim() {
        "" | "s" => n,
        "ms" => n / 1000.0,
        "m" | "min" => n * 60.0,
        "h" => n * 3600.0,
        "d" => n * 86400.0,
        u => bail!("invalid duration unit {u:?} in {s:?}"),
    };
    if !secs.is_finite() || secs < 0.0 {
        bail!("invalid duration {s:?}");
    }
    Ok(Duration::from_secs_f64(secs))
}

pub fn duration(name: &str, default: Duration) -> Result<Duration> {
    match var(name) {
        Some(v) => parse_duration(&v).with_context(|| name.to_owned()),
        None => Ok(default),
    }
}

pub fn parse<T: std::str::FromStr>(name: &str, default: T) -> Result<T>
where
    T::Err: std::fmt::Display,
{
    match var(name) {
        Some(v) => v.trim().parse().map_err(|e| anyhow::anyhow!("{name}: {e}")),
        None => Ok(default),
    }
}

pub fn flag(name: &str, default: bool) -> Result<bool> {
    match var(name).map(|v| v.trim().to_ascii_lowercase()) {
        None => Ok(default),
        Some(v) => match v.as_str() {
            "1" | "true" | "yes" | "on" => Ok(true),
            "0" | "false" | "no" | "off" => Ok(false),
            _ => bail!("{name}: expected true/false, got {v:?}"),
        },
    }
}

pub fn list(name: &str) -> Vec<String> {
    var(name)
        .map(|v| {
            v.split(',')
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

/// The main (admin / importer) database URL: `VEXIL_DATABASE_URL`, else `DATABASE_URL`.
pub fn database_url() -> Result<String> {
    var("VEXIL_DATABASE_URL")
        .or_else(|| var("DATABASE_URL"))
        .context("VEXIL_DATABASE_URL (or DATABASE_URL) is required")
}

/// The runtime's read-only URL: `VEXIL_RUNTIME_DATABASE_URL`, else the main URL.
pub fn runtime_database_url() -> Result<String> {
    if let Some(u) = var("VEXIL_RUNTIME_DATABASE_URL") {
        return Ok(u);
    }
    let u = database_url()?;
    tracing::warn!(
        "VEXIL_RUNTIME_DATABASE_URL not set; the runtime uses the main database URL (use a read-only role in production)"
    );
    Ok(u)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations() {
        assert_eq!(parse_duration("2s").unwrap(), Duration::from_secs(2));
        assert_eq!(parse_duration("250ms").unwrap(), Duration::from_millis(250));
        assert_eq!(parse_duration("15m").unwrap(), Duration::from_secs(900));
        assert_eq!(parse_duration("12h").unwrap(), Duration::from_secs(43200));
        assert_eq!(
            parse_duration("365d").unwrap(),
            Duration::from_secs(365 * 86400)
        );
        assert_eq!(parse_duration("3").unwrap(), Duration::from_secs(3));
        assert_eq!(parse_duration("0").unwrap(), Duration::ZERO);
        assert!(parse_duration("3 weeks").is_err());
        assert!(parse_duration("").is_err());
    }
}
