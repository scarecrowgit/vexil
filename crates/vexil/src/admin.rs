//! Glue to `vexil-admin` (feature `admin`): configuration from env, the router, and the CLI
//! helpers (`bootstrap`, `token create-service`).

use anyhow::Result;
use axum::Router;
use sqlx::PgPool;

#[cfg(feature = "admin")]
mod imp {
    use std::time::Duration;

    use anyhow::{Context, Result, bail};
    use axum::Router;
    use sha2::{Digest, Sha256};
    use sqlx::PgPool;
    use vexil_admin::{AdminConfig, OidcKind, OidcProvider};

    use crate::env;

    /// `VEXIL_SECRET_KEY` (≥ 32 bytes) → 32-byte key material.
    fn secret_key() -> Result<[u8; 32]> {
        let s = env::var("VEXIL_SECRET_KEY")
            .context("VEXIL_SECRET_KEY (or VEXIL_SECRET_KEY_FILE) is required for the admin")?;
        if s.len() < 32 {
            bail!("VEXIL_SECRET_KEY must be at least 32 bytes");
        }
        Ok(Sha256::digest(s.as_bytes()).into())
    }

    fn public_url() -> String {
        env::var("VEXIL_PUBLIC_ADMIN_URL")
            .or_else(|| env::var("VEXIL_ADMIN_PUBLIC_URL"))
            .unwrap_or_else(|| "http://localhost:8081".to_owned())
            .trim_end_matches('/')
            .to_owned()
    }

    pub fn config() -> Result<AdminConfig> {
        let d = AdminConfig::default();
        let public_url = public_url();
        let mut oidc = Vec::new();
        if let (Some(id), Some(secret)) = (
            env::var("VEXIL_OIDC_GOOGLE_CLIENT_ID"),
            env::var("VEXIL_OIDC_GOOGLE_CLIENT_SECRET"),
        ) {
            oidc.push(OidcProvider {
                name: "google".into(),
                kind: OidcKind::Oidc,
                issuer_url: Some("https://accounts.google.com".into()),
                client_id: id,
                client_secret: secret,
            });
        }
        if let (Some(id), Some(secret)) = (
            env::var("VEXIL_OIDC_GITHUB_CLIENT_ID"),
            env::var("VEXIL_OIDC_GITHUB_CLIENT_SECRET"),
        ) {
            oidc.push(OidcProvider {
                name: "github".into(),
                kind: OidcKind::Github,
                issuer_url: None,
                client_id: id,
                client_secret: secret,
            });
        }
        Ok(AdminConfig {
            cookie_secure: public_url.starts_with("https://"),
            public_url,
            secret_key: secret_key()?,
            oidc,
            oidc_require_totp: env::flag("VEXIL_OIDC_REQUIRE_TOTP", d.oidc_require_totp)?,
            prometheus_url: env::var("VEXIL_PROMETHEUS_URL"),
            runtime_public_url: env::var("VEXIL_PUBLIC_RUNTIME_URL"),
            trust_proxy: env::var("VEXIL_TRUSTED_PROXIES").is_some(),
            token_max_ttl: env::duration("VEXIL_TOKEN_MAX_TTL", d.token_max_ttl)?,
            identity_override_max_ttl: env::duration(
                "VEXIL_IDENTITY_OVERRIDE_MAX_TTL",
                d.identity_override_max_ttl,
            )?,
            protected_override_ttl_required: env::flag(
                "VEXIL_PROTECTED_OVERRIDE_TTL_REQUIRED",
                d.protected_override_ttl_required,
            )?,
            ..d
        })
    }

    pub fn router(pool: PgPool) -> Result<Router> {
        Ok(vexil_admin::router(pool, config()?))
    }

    pub async fn bootstrap(pool: &PgPool, email: &str, ttl: Duration) -> Result<String> {
        let path = vexil_admin::bootstrap::create_owner_invite(pool, email, ttl).await?;
        Ok(format!("{}{}", public_url(), path))
    }

    pub async fn create_service_token(
        pool: &PgPool,
        name: &str,
        max_role: &str,
        read_only: bool,
    ) -> Result<String> {
        use vexil_admin::tokens::{Access, OrgScope, Role, TokenScope};
        let role = Role::parse(max_role).with_context(|| {
            format!("--max-role must be admin, editor, toggler or viewer (got {max_role:?})")
        })?;
        let scope = TokenScope {
            access: if read_only || role == Role::Viewer {
                Access::Read
            } else {
                Access::Write
            },
            max_role: role,
            project_ids: None,
            environment_ids: None,
            // An admin-ceiling write token may also act at org level (e.g. create projects);
            // the owner's org role still caps it at use time.
            org: if role == Role::Admin && !read_only {
                OrgScope::Write
            } else {
                OrgScope::Read
            },
        };
        vexil_admin::tokens::create_service_token(pool, name, role, scope).await
    }
}

#[cfg(feature = "admin")]
pub use imp::{bootstrap, create_service_token};

#[cfg(not(feature = "admin"))]
mod imp_disabled {
    use anyhow::{Result, bail};
    use sqlx::PgPool;
    use std::time::Duration;

    pub async fn bootstrap(_: &PgPool, _: &str, _: Duration) -> Result<String> {
        bail!("this binary was built without the `admin` feature")
    }
    pub async fn create_service_token(_: &PgPool, _: &str, _: &str, _: bool) -> Result<String> {
        bail!("this binary was built without the `admin` feature")
    }
}

#[cfg(not(feature = "admin"))]
pub use imp_disabled::{bootstrap, create_service_token};

/// The Admin API router (without probes and UI; `serve` adds those).
pub fn router(pool: PgPool) -> Result<Router> {
    #[cfg(feature = "admin")]
    {
        imp::router(pool)
    }
    #[cfg(not(feature = "admin"))]
    {
        let _ = pool;
        anyhow::bail!("this binary was built without the `admin` feature; use --mode runtime")
    }
}
