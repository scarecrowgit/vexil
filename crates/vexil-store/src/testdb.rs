//! Throwaway databases for tests (feature `testing`).
//!
//! The server comes from `VEXIL_TEST_DATABASE_URL`, else `DATABASE_URL`, else
//! `postgres://postgres@127.0.0.1:55432/postgres`. Each call creates `vexil_test_<tag>_<unique>`,
//! applies the migrations, and drops the database (with `FORCE`) when the guard is dropped.

use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use sqlx::postgres::{PgConnectOptions, PgPool, PgPoolOptions};
use sqlx::{AssertSqlSafe, ConnectOptions, Connection};

const DEFAULT_URL: &str = "postgres://postgres@127.0.0.1:55432/postgres";

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// Drops the test database on drop.
pub struct TestDbGuard {
    admin: PgConnectOptions,
    name: String,
    pub url: String,
}

impl TestDbGuard {
    pub fn name(&self) -> &str {
        &self.name
    }
}

fn server_options() -> anyhow::Result<PgConnectOptions> {
    let url = std::env::var("VEXIL_TEST_DATABASE_URL")
        .or_else(|_| std::env::var("DATABASE_URL"))
        .unwrap_or_else(|_| DEFAULT_URL.to_owned());
    Ok(PgConnectOptions::from_str(&url)?.database("postgres"))
}

/// A fresh, migrated database named `vexil_test_<unique>`.
pub async fn fresh() -> anyhow::Result<(PgPool, TestDbGuard)> {
    fresh_for("db").await
}

/// A fresh, migrated database named `vexil_test_<tag>_<unique>` (`tag`: `[a-z0-9_]`).
pub async fn fresh_for(tag: &str) -> anyhow::Result<(PgPool, TestDbGuard)> {
    let admin = server_options()?;
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos() as u64;
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let tag: String = tag
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect::<String>()
        .to_lowercase();
    let name = format!(
        "vexil_test_{tag}_{}_{:x}{n}",
        std::process::id(),
        nanos & 0xffff_ffff
    );

    let mut conn = admin.connect().await?;
    sqlx::query(AssertSqlSafe(format!("CREATE DATABASE \"{name}\"")))
        .execute(&mut conn)
        .await?;
    conn.close().await?;

    let db_opts = admin.clone().database(&name);
    let url = db_opts.to_url_lossy().to_string();
    let guard = TestDbGuard { admin, name, url };
    let pool = PgPoolOptions::new()
        .max_connections(10)
        .connect_with(db_opts)
        .await?;
    crate::migrate(&pool).await?;
    Ok((pool, guard))
}

impl Drop for TestDbGuard {
    fn drop(&mut self) {
        let admin = self.admin.clone();
        let name = std::mem::take(&mut self.name);
        // Drop may run inside a Tokio runtime; do the async work on a separate thread.
        let _ = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .ok()?;
            rt.block_on(async move {
                let mut conn = admin.connect().await.ok()?;
                sqlx::query(AssertSqlSafe(format!(
                    "DROP DATABASE IF EXISTS \"{name}\" WITH (FORCE)"
                )))
                .execute(&mut conn)
                .await
                .ok()?;
                conn.close().await.ok()
            })
        })
        .join();
    }
}
