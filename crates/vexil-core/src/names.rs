//! Name and slug validation (D7). Hand-written matchers: no regex needed for these shapes.

use thiserror::Error;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum NameError {
    #[error("feature name must match ^[a-z][a-z0-9_]{{1,99}}$")]
    FeatureName,
    #[error("slug must match ^[a-z0-9][a-z0-9-]{{0,62}}$")]
    Slug,
    #[error("segment name must match ^[a-z0-9][a-z0-9_.-]{{0,99}}$")]
    SegmentName,
}

/// `^[a-z][a-z0-9_]{1,99}$`
pub fn validate_feature_name(name: &str) -> Result<(), NameError> {
    let b = name.as_bytes();
    let ok = (2..=100).contains(&b.len())
        && b[0].is_ascii_lowercase()
        && b[1..]
            .iter()
            .all(|&c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_');
    if ok {
        Ok(())
    } else {
        Err(NameError::FeatureName)
    }
}

fn slug_ok(s: &str) -> bool {
    let b = s.as_bytes();
    (1..=63).contains(&b.len())
        && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
        && b[1..]
            .iter()
            .all(|&c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
}

/// `^[a-z0-9][a-z0-9-]{0,62}$`
pub fn validate_env_slug(slug: &str) -> Result<(), NameError> {
    if slug_ok(slug) {
        Ok(())
    } else {
        Err(NameError::Slug)
    }
}

/// `^[a-z0-9][a-z0-9-]{0,62}$`
pub fn validate_project_slug(slug: &str) -> Result<(), NameError> {
    if slug_ok(slug) {
        Ok(())
    } else {
        Err(NameError::Slug)
    }
}

/// `^[a-z0-9][a-z0-9_.-]{0,99}$`
pub fn validate_segment_name(name: &str) -> Result<(), NameError> {
    let b = name.as_bytes();
    let ok = (1..=100).contains(&b.len())
        && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
        && b[1..].iter().all(|&c| {
            c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'_' | b'.' | b'-')
        });
    if ok {
        Ok(())
    } else {
        Err(NameError::SegmentName)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn feature_names() {
        for ok in [
            "ab",
            "wallet_credit_exchange",
            "a1",
            "x_",
            &format!("a{}", "b".repeat(99)),
        ] {
            assert!(validate_feature_name(ok).is_ok(), "{ok}");
        }
        for bad in [
            "",
            "a",
            "1ab",
            "_ab",
            "Ab",
            "trailing_dot.",
            "trailing_colon:",
            "has-dash",
            "sp ace",
            "ünï",
            &format!("a{}", "b".repeat(100)),
        ] {
            assert!(validate_feature_name(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn slugs() {
        for ok in ["prod", "a", "0", "brand-a-prod", &"a".repeat(63)] {
            assert!(validate_env_slug(ok).is_ok(), "{ok}");
            assert!(validate_project_slug(ok).is_ok(), "{ok}");
        }
        for bad in ["", "-a", "A", "a_b", "a.b", &"a".repeat(64)] {
            assert!(validate_env_slug(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn segment_names() {
        for ok in ["brand-a", "app.v2", "qa_users", "1"] {
            assert!(validate_segment_name(ok).is_ok(), "{ok}");
        }
        for bad in ["", "-a", ".a", "Brand", "a b", &"a".repeat(101)] {
            assert!(validate_segment_name(bad).is_err(), "{bad}");
        }
    }
}
