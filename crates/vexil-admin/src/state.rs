//! Shared state and configuration.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use sqlx::PgPool;

/// One sign-in provider (06 §8.4).
#[derive(Clone, Debug)]
pub struct OidcProvider {
    /// `google`, `github` or `oidc` (matches `user_identity.provider`).
    pub name: String,
    pub kind: OidcKind,
    /// Issuer URL for OIDC discovery (unused for GitHub).
    pub issuer_url: Option<String>,
    pub client_id: String,
    pub client_secret: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OidcKind {
    /// OpenID Connect with discovery (Google, Keycloak, …).
    Oidc,
    /// GitHub OAuth2 (not OIDC): verified e-mails come from the GitHub API.
    Github,
}

#[derive(Clone, Debug)]
pub struct AdminConfig {
    /// External base URL of the admin, e.g. `https://flags-admin.example.com` (CSRF origin check, links).
    pub public_url: String,
    /// `Secure` attribute on cookies. Off only for local http development.
    pub cookie_secure: bool,
    /// 32-byte key: TOTP secret encryption, CSRF HMAC, OIDC state cookie (VEXIL_SECRET_KEY).
    pub secret_key: [u8; 32],
    pub oidc: Vec<OidcProvider>,
    /// Ask for TOTP after an OIDC sign-in when the user has it enabled.
    pub oidc_require_totp: bool,
    /// Prometheus base URL for "last requested" (D12.1).
    pub prometheus_url: Option<String>,
    /// Public base URL of the runtime listener (VEXIL_PUBLIC_RUNTIME_URL), shown to people who
    /// wire up SDKs. `None`: unknown (the UI falls back to its own origin).
    pub runtime_public_url: Option<String>,
    /// Trust `X-Forwarded-For` for the client IP.
    pub trust_proxy: bool,
    pub token_max_ttl: Duration,
    pub identity_override_max_ttl: Duration,
    pub protected_override_ttl_required: bool,
    /// Per-IP attempts per minute on `/auth/*` (06 §8.5).
    pub auth_ip_limit_per_minute: u32,
}

impl Default for AdminConfig {
    fn default() -> Self {
        Self {
            public_url: "http://localhost:8081".into(),
            cookie_secure: false,
            secret_key: crate::crypto::random_bytes(),
            oidc: Vec::new(),
            oidc_require_totp: false,
            prometheus_url: None,
            runtime_public_url: None,
            trust_proxy: false,
            token_max_ttl: Duration::from_secs(365 * 86400),
            identity_override_max_ttl: Duration::from_secs(90 * 86400),
            protected_override_ttl_required: true,
            auth_ip_limit_per_minute: 10,
        }
    }
}

#[derive(Clone)]
pub struct AppState {
    pub pool: PgPool,
    pub cfg: Arc<AdminConfig>,
    pub http: reqwest::Client,
    auth_throttle: Arc<Mutex<HashMap<String, (Instant, u32)>>>,
}

impl AppState {
    pub fn new(pool: PgPool, cfg: AdminConfig) -> Self {
        Self {
            pool,
            cfg: Arc::new(cfg),
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .build()
                .unwrap_or_default(),
            auth_throttle: Arc::default(),
        }
    }

    /// Fixed-window per-IP limiter for `/auth/*`. Returns seconds to wait when over the limit.
    pub fn auth_throttle(&self, ip: &str) -> Option<u64> {
        let limit = self.cfg.auth_ip_limit_per_minute;
        if limit == 0 {
            return None;
        }
        let mut m = self.auth_throttle.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        if m.len() > 10_000 {
            m.retain(|_, (t, _)| now.duration_since(*t) < Duration::from_secs(60));
        }
        let e = m.entry(ip.to_owned()).or_insert((now, 0));
        if now.duration_since(e.0) >= Duration::from_secs(60) {
            *e = (now, 0);
        }
        e.1 += 1;
        (e.1 > limit).then(|| {
            60u64
                .saturating_sub(now.duration_since(e.0).as_secs())
                .max(1)
        })
    }
}
