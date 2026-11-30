//! Runtime configuration (09-operations.md §1.2). The binary fills it from `VEXIL_*` variables.

use std::net::IpAddr;
use std::path::PathBuf;
use std::str::FromStr;
use std::time::Duration;

/// A token-bucket rate: `per_second` sustained, `burst` capacity. `per_second == 0` disables it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RateSpec {
    pub per_second: u32,
    pub burst: u32,
}

impl RateSpec {
    pub const DISABLED: RateSpec = RateSpec {
        per_second: 0,
        burst: 0,
    };

    pub const fn new(per_second: u32, burst: u32) -> Self {
        RateSpec { per_second, burst }
    }

    pub fn enabled(&self) -> bool {
        self.per_second > 0
    }
}

impl FromStr for RateSpec {
    type Err = String;

    /// Accepts `"100/s burst 200"`, `"100/s"`, `"100"`, `"0"` (disabled).
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let s = s.trim();
        let err = || format!("invalid rate {s:?}, expected e.g. \"100/s burst 200\" or \"0\"");
        let (rate, burst) = match s.split_once("burst") {
            Some((r, b)) => (r.trim(), Some(b.trim())),
            None => (s, None),
        };
        let rate = rate.strip_suffix("/s").unwrap_or(rate).trim();
        let per_second: u32 = rate.parse().map_err(|_| err())?;
        let burst = match burst {
            Some(b) => b.parse().map_err(|_| err())?,
            None => per_second,
        };
        Ok(RateSpec {
            per_second,
            burst: burst.max(per_second),
        })
    }
}

/// An IPv4/IPv6 network in CIDR notation (`10.0.0.0/8`, `::1/128`, or a bare address).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cidr {
    net: IpAddr,
    prefix: u8,
}

impl Cidr {
    pub fn contains(&self, ip: IpAddr) -> bool {
        let ip = canonical(ip);
        match (self.net, ip) {
            (IpAddr::V4(n), IpAddr::V4(a)) => {
                let mask = if self.prefix == 0 {
                    0
                } else {
                    u32::MAX << (32 - self.prefix)
                };
                (u32::from(n) & mask) == (u32::from(a) & mask)
            }
            (IpAddr::V6(n), IpAddr::V6(a)) => {
                let mask = if self.prefix == 0 {
                    0
                } else {
                    u128::MAX << (128 - self.prefix)
                };
                (u128::from(n) & mask) == (u128::from(a) & mask)
            }
            _ => false,
        }
    }
}

/// IPv4-mapped IPv6 addresses compare as IPv4.
pub(crate) fn canonical(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(ip, IpAddr::V4),
        v4 => v4,
    }
}

impl FromStr for Cidr {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let s = s.trim();
        let (addr, prefix) = match s.split_once('/') {
            Some((a, p)) => (a, Some(p)),
            None => (s, None),
        };
        let net: IpAddr = addr.parse().map_err(|_| format!("invalid CIDR {s:?}"))?;
        let net = canonical(net);
        let max = if net.is_ipv4() { 32 } else { 128 };
        let prefix = match prefix {
            Some(p) => p
                .parse::<u8>()
                .ok()
                .filter(|p| *p <= max)
                .ok_or_else(|| format!("invalid CIDR prefix in {s:?}"))?,
            None => max,
        };
        Ok(Cidr { net, prefix })
    }
}

/// Parses a comma-separated CIDR list (empty string = empty list).
pub fn parse_cidrs(s: &str) -> Result<Vec<Cidr>, String> {
    s.split(',')
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(Cidr::from_str)
        .collect()
}

/// Input limits for `/identities/` (04 §3.4).
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub max_body_bytes: usize,
    pub max_traits: usize,
    pub max_identifier_chars: usize,
    pub max_trait_key_chars: usize,
    pub max_trait_value_bytes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        use vexil_core::traits as t;
        Limits {
            max_body_bytes: t::MAX_BODY_BYTES,
            max_traits: t::MAX_TRAITS,
            max_identifier_chars: t::MAX_IDENTIFIER_CHARS,
            max_trait_key_chars: t::MAX_TRAIT_KEY_CHARS,
            max_trait_value_bytes: t::MAX_TRAIT_VALUE_BYTES,
        }
    }
}

#[derive(Debug, Clone)]
pub struct RuntimeConfig {
    /// Path prefix of the API routes (`VEXIL_RUNTIME_BASE_PATH`), default `/api/v1`.
    pub base_path: String,
    /// `["*"]` (default) or an origin allow list (`VEXIL_CORS_ALLOWED_ORIGINS`).
    pub cors_origins: Vec<String>,
    /// Extra request headers allowed in preflight (`VEXIL_CORS_EXTRA_HEADERS`).
    pub cors_extra_headers: Vec<String>,
    pub rate_limit_ip: RateSpec,
    pub rate_limit_key: RateSpec,
    /// Per IP, for requests with an unknown key (slows down key scanning).
    pub rate_limit_unknown_key: RateSpec,
    /// Exempt from the per-IP limit (`VEXIL_RL_IP_EXEMPT`).
    pub rl_ip_exempt: Vec<Cidr>,
    /// Peers whose `X-Forwarded-For` / `CF-Connecting-IP` is trusted (`VEXIL_TRUSTED_PROXIES`).
    pub trusted_proxies: Vec<Cidr>,
    pub limits: Limits,
    /// Safety-net revision poll (`VEXIL_SNAPSHOT_POLL_INTERVAL`).
    pub poll_interval: Duration,
    /// `LISTEN vexil_env_changed` (tests turn it off to exercise the poll path).
    pub listen_notifications: bool,
    /// Coalesces notification bursts per environment.
    pub debounce: Duration,
    /// Persist / restore the snapshot here (`VEXIL_SNAPSHOT_DIR`).
    pub snapshot_dir: Option<PathBuf>,
    /// `/ready` fails when the last DB sync is older than this (`VEXIL_SNAPSHOT_MAX_AGE`).
    pub snapshot_max_age: Option<Duration>,
    /// Serve `/environment-document/` to server keys (`VEXIL_ENV_DOCUMENT`).
    pub env_document: bool,
    /// `Cache-Control: max-age` on `/flags/` (`VEXIL_FLAGS_CACHE_MAX_AGE`); 0 = `no-cache`.
    pub flags_cache_max_age: u32,
    /// Fraction of successful requests logged (`VEXIL_ACCESS_LOG_SAMPLE`).
    pub access_log_sample: f64,
    /// Time allowed to read a request body.
    pub body_timeout: Duration,
}

impl Default for RuntimeConfig {
    fn default() -> Self {
        RuntimeConfig {
            base_path: "/api/v1".into(),
            cors_origins: vec!["*".into()],
            cors_extra_headers: Vec::new(),
            rate_limit_ip: RateSpec::new(100, 200),
            rate_limit_key: RateSpec::new(2000, 4000),
            rate_limit_unknown_key: RateSpec::new(5, 20),
            rl_ip_exempt: Vec::new(),
            trusted_proxies: Vec::new(),
            limits: Limits::default(),
            poll_interval: Duration::from_secs(2),
            listen_notifications: true,
            debounce: Duration::from_millis(50),
            snapshot_dir: None,
            snapshot_max_age: None,
            env_document: false,
            flags_cache_max_age: 0,
            access_log_sample: 0.01,
            body_timeout: Duration::from_secs(2),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_spec() {
        assert_eq!(
            "100/s burst 200".parse::<RateSpec>().unwrap(),
            RateSpec::new(100, 200)
        );
        assert_eq!("50/s".parse::<RateSpec>().unwrap(), RateSpec::new(50, 50));
        assert_eq!("7".parse::<RateSpec>().unwrap(), RateSpec::new(7, 7));
        assert!(!"0".parse::<RateSpec>().unwrap().enabled());
        assert!("x/s".parse::<RateSpec>().is_err());
    }

    #[test]
    fn cidr() {
        let c: Cidr = "10.0.0.0/8".parse().unwrap();
        assert!(c.contains("10.1.2.3".parse().unwrap()));
        assert!(c.contains("::ffff:10.1.2.3".parse().unwrap()));
        assert!(!c.contains("11.0.0.1".parse().unwrap()));
        let one: Cidr = "192.168.1.5".parse().unwrap();
        assert!(one.contains("192.168.1.5".parse().unwrap()));
        assert!(!one.contains("192.168.1.6".parse().unwrap()));
        let v6: Cidr = "fd00::/8".parse().unwrap();
        assert!(v6.contains("fd12::1".parse().unwrap()));
        assert!("10.0.0.0/33".parse::<Cidr>().is_err());
        assert_eq!(parse_cidrs(" , 10.0.0.0/8,").unwrap().len(), 1);
    }
}
