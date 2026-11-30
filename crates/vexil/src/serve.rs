//! `vexil serve`: runtime (:8080), admin + UI (:8081) and metrics (:9090) listeners, with
//! graceful shutdown (09-operations.md §6).

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context, Result};
use axum::Router;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use metrics_exporter_prometheus::{Matcher, PrometheusBuilder, PrometheusHandle};
use serde_json::json;
use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;
use tokio::sync::watch;
use vexil_runtime::{RuntimeConfig, SnapshotHandle};

use crate::env;

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Mode {
    All,
    Runtime,
    Admin,
}

impl Mode {
    fn runtime(self) -> bool {
        matches!(self, Mode::All | Mode::Runtime)
    }
    fn admin(self) -> bool {
        matches!(self, Mode::All | Mode::Admin)
    }
}

/// Runtime settings from `VEXIL_*` (09 §1.2).
pub fn runtime_config() -> Result<RuntimeConfig> {
    let d = RuntimeConfig::default();
    let origins = env::list("VEXIL_CORS_ALLOWED_ORIGINS");
    let limits = vexil_runtime::Limits {
        max_body_bytes: env::parse("VEXIL_MAX_BODY_BYTES", d.limits.max_body_bytes)?,
        max_traits: env::parse("VEXIL_MAX_TRAITS", d.limits.max_traits)?,
        max_identifier_chars: env::parse(
            "VEXIL_MAX_IDENTIFIER_LEN",
            d.limits.max_identifier_chars,
        )?,
        max_trait_key_chars: env::parse("VEXIL_MAX_TRAIT_KEY_LEN", d.limits.max_trait_key_chars)?,
        max_trait_value_bytes: env::parse(
            "VEXIL_MAX_TRAIT_VALUE_BYTES",
            d.limits.max_trait_value_bytes,
        )?,
    };
    let max_age = env::duration("VEXIL_SNAPSHOT_MAX_AGE", Duration::ZERO)?;
    Ok(RuntimeConfig {
        base_path: env::string_or("VEXIL_RUNTIME_BASE_PATH", &d.base_path),
        cors_origins: if origins.is_empty() {
            d.cors_origins
        } else {
            origins
        },
        cors_extra_headers: env::list("VEXIL_CORS_EXTRA_HEADERS"),
        rate_limit_ip: env::parse("VEXIL_RATE_LIMIT_PER_IP", d.rate_limit_ip)?,
        rate_limit_key: env::parse("VEXIL_RATE_LIMIT_PER_KEY", d.rate_limit_key)?,
        rl_ip_exempt: vexil_runtime::parse_cidrs(&env::string_or("VEXIL_RL_IP_EXEMPT", ""))
            .map_err(|e| anyhow::anyhow!("VEXIL_RL_IP_EXEMPT: {e}"))?,
        trusted_proxies: vexil_runtime::parse_cidrs(&env::string_or("VEXIL_TRUSTED_PROXIES", ""))
            .map_err(|e| anyhow::anyhow!("VEXIL_TRUSTED_PROXIES: {e}"))?,
        limits,
        poll_interval: env::duration("VEXIL_SNAPSHOT_POLL_INTERVAL", d.poll_interval)?,
        snapshot_dir: env::var("VEXIL_SNAPSHOT_DIR").map(Into::into),
        snapshot_max_age: (!max_age.is_zero()).then_some(max_age),
        env_document: env::flag("VEXIL_ENV_DOCUMENT", false)?,
        flags_cache_max_age: env::parse("VEXIL_FLAGS_CACHE_MAX_AGE", 0u32)?,
        access_log_sample: env::parse("VEXIL_ACCESS_LOG_SAMPLE", d.access_log_sample)?,
        ..d
    })
}

fn listen_addr(name: &str, default: &str) -> Result<SocketAddr> {
    env::string_or(name, default)
        .parse()
        .with_context(|| format!("{name}: expected host:port"))
}

/// A lazily connected pool: the process starts (and serves a disk snapshot) with the DB down.
fn lazy_pool(url: &str, max: u32) -> Result<PgPool> {
    Ok(PgPoolOptions::new()
        .max_connections(max.max(1))
        .acquire_timeout(Duration::from_secs(3))
        .connect_lazy(url)?)
}

fn install_metrics() -> Result<PrometheusHandle> {
    let buckets = [
        0.0005, 0.001, 0.002, 0.003, 0.005, 0.0075, 0.01, 0.015, 0.02, 0.03, 0.05, 0.1, 0.25, 0.5,
        1.0,
    ];
    let handle = PrometheusBuilder::new()
        .set_buckets_for_metric(Matcher::Suffix("_duration_seconds".into()), &buckets)?
        .install_recorder()
        .context("installing the Prometheus recorder")?;
    metrics::gauge!("vexil_build_info", "version" => env!("CARGO_PKG_VERSION"), "git_sha" => option_env!("VEXIL_GIT_SHA").unwrap_or("unknown")).set(1.0);
    Ok(handle)
}

#[derive(Clone)]
struct MetricsState {
    prom: PrometheusHandle,
    runtime: Option<SnapshotHandle>,
}

async fn metrics_endpoint(State(st): State<MetricsState>) -> Response {
    if let Some(h) = &st.runtime {
        h.export_metrics();
    }
    st.prom.run_upkeep();
    (
        [(
            axum::http::header::CONTENT_TYPE,
            "text/plain; version=0.0.4",
        )],
        st.prom.render(),
    )
        .into_response()
}

/// `/health` + `/ready` on the admin listener: ready while the DB answers and not draining.
fn admin_probes(pool: PgPool, draining: Arc<AtomicBool>) -> Router {
    Router::new()
        .route("/health", get(|| async { axum::Json(json!({ "status": "ok" })) }))
        .route(
            "/ready",
            get(move || {
                let pool = pool.clone();
                let draining = draining.clone();
                async move {
                    if draining.load(Ordering::Acquire) {
                        return (StatusCode::SERVICE_UNAVAILABLE, axum::Json(json!({ "status": "not_ready", "reason": "shutting down" })));
                    }
                    let ok = tokio::time::timeout(
                        Duration::from_secs(2),
                        sqlx::query("SELECT 1").execute(&pool),
                    )
                    .await
                    .is_ok_and(|r| r.is_ok());
                    metrics::gauge!("vexil_db_up", "pool" => "admin").set(if ok { 1.0 } else { 0.0 });
                    if ok {
                        (StatusCode::OK, axum::Json(json!({ "status": "ready", "db": "up" })))
                    } else {
                        (StatusCode::SERVICE_UNAVAILABLE, axum::Json(json!({ "status": "not_ready", "reason": "database unreachable", "db": "down" })))
                    }
                }
            }),
        )
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let term = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut s) => {
                s.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! { _ = ctrl_c => {}, _ = term => {} }
}

async fn bind(addr: SocketAddr, what: &str) -> Result<tokio::net::TcpListener> {
    let l = tokio::net::TcpListener::bind(addr)
        .await
        .with_context(|| format!("binding the {what} listener on {addr}"))?;
    tracing::info!(listener = what, %addr, "listening");
    Ok(l)
}

pub async fn run(mode: Mode) -> Result<()> {
    let prom = install_metrics()?;
    let grace = env::duration("VEXIL_SHUTDOWN_GRACE", Duration::from_secs(25))?;
    let drain_delay = env::duration("VEXIL_READY_DRAIN_DELAY", Duration::from_secs(5))?;
    let (stop_tx, stop_rx) = watch::channel(false);
    let admin_draining = Arc::new(AtomicBool::new(false));
    let mut servers = tokio::task::JoinSet::new();

    // ---- runtime ----
    let mut runtime_handle = None;
    if mode.runtime() {
        let cfg = runtime_config()?;
        let url = env::runtime_database_url()?;
        let max = env::parse(
            "VEXIL_DATABASE_MAX_CONNECTIONS",
            if mode == Mode::Runtime { 3u32 } else { 10 },
        )?;
        let pool = lazy_pool(&url, max.min(5))?;
        let handle = vexil_runtime::start_sync(pool, &cfg).await?;
        let app = vexil_runtime::router(handle.clone(), cfg);
        let l = bind(
            listen_addr("VEXIL_RUNTIME_LISTEN", "0.0.0.0:8080")?,
            "runtime",
        )
        .await?;
        let mut rx = stop_rx.clone();
        servers.spawn(async move {
            axum::serve(l, app.into_make_service_with_connect_info::<SocketAddr>())
                .with_graceful_shutdown(async move {
                    let _ = rx.wait_for(|s| *s).await;
                })
                .await
                .context("runtime server")
        });
        runtime_handle = Some(handle);
    }

    // ---- admin ----
    if mode.admin() {
        let url = env::database_url()?;
        let max = env::parse("VEXIL_DATABASE_MAX_CONNECTIONS", 10u32)?;
        let pool = lazy_pool(&url, max)?;
        let app = crate::admin::router(pool.clone())?;
        let ui_enabled = env::flag("VEXIL_UI_ENABLED", true)?;
        let app = admin_probes(pool, admin_draining.clone()).fallback_service(if ui_enabled {
            app.fallback(crate::ui::serve)
        } else {
            app.fallback(crate::ui::disabled)
        });
        let l = bind(listen_addr("VEXIL_ADMIN_LISTEN", "0.0.0.0:8081")?, "admin").await?;
        let mut rx = stop_rx.clone();
        servers.spawn(async move {
            axum::serve(l, app.into_make_service_with_connect_info::<SocketAddr>())
                .with_graceful_shutdown(async move {
                    let _ = rx.wait_for(|s| *s).await;
                })
                .await
                .context("admin server")
        });
    }

    // ---- metrics ----
    {
        let app = Router::new()
            .route("/metrics", get(metrics_endpoint))
            .with_state(MetricsState {
                prom,
                runtime: runtime_handle.clone(),
            });
        let l = bind(
            listen_addr("VEXIL_METRICS_LISTEN", "0.0.0.0:9090")?,
            "metrics",
        )
        .await?;
        let mut rx = stop_rx.clone();
        servers.spawn(async move {
            axum::serve(l, app)
                .with_graceful_shutdown(async move {
                    let _ = rx.wait_for(|s| *s).await;
                })
                .await
                .context("metrics server")
        });
    }

    // ---- lifecycle ----
    tokio::select! {
        _ = shutdown_signal() => {}
        Some(res) = servers.join_next() => {
            // A listener died: shut the others down and report.
            let _ = stop_tx.send(true);
            return match res {
                Ok(Ok(())) => Err(anyhow::anyhow!("a listener stopped unexpectedly")),
                Ok(Err(e)) => Err(e),
                Err(e) => Err(e.into()),
            };
        }
    }
    tracing::info!(
        drain_delay_ms = drain_delay.as_millis() as u64,
        "shutting down: draining"
    );
    if let Some(h) = &runtime_handle {
        h.set_draining(true);
    }
    admin_draining.store(true, Ordering::Release);
    tokio::time::sleep(drain_delay).await;
    let _ = stop_tx.send(true);
    let finished = tokio::time::timeout(grace, async {
        while let Some(r) = servers.join_next().await {
            if let Ok(Err(e)) = r {
                tracing::warn!(error = %e, "listener error during shutdown");
            }
        }
    })
    .await;
    if finished.is_err() {
        tracing::warn!("shutdown grace period elapsed with requests in flight");
    }
    tracing::info!("stopped");
    Ok(())
}
