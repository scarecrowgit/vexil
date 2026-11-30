//! Vexil store: Postgres connection, migrations and the snapshot loader shared by the runtime,
//! the admin and the importer. Queries are runtime-checked (`sqlx::query`), so builds never need
//! a live database. See `docs/design/02-data-model.md`.

use std::time::Duration;

use sqlx::postgres::{PgPool, PgPoolOptions};

pub mod snapshot;
#[cfg(any(test, feature = "testing"))]
pub mod testdb;

pub use sqlx::PgPool as Pool;

/// Embedded migrations from the repository's `migrations/` directory.
pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("../../migrations");

/// Connects a pool. `max_conns` is per process.
pub async fn connect(url: &str, max_conns: u32) -> anyhow::Result<PgPool> {
    let pool = PgPoolOptions::new()
        .max_connections(max_conns.max(1))
        .acquire_timeout(Duration::from_secs(5))
        .connect(url)
        .await?;
    Ok(pool)
}

/// Applies all pending migrations.
pub async fn migrate(pool: &PgPool) -> anyhow::Result<()> {
    MIGRATOR.run(pool).await?;
    Ok(())
}
