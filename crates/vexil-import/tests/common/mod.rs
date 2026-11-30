//! Shared helpers for the docker-backed integration tests.
#![allow(dead_code)]

use sqlx::postgres::PgPoolOptions;
use sqlx::{AssertSqlSafe, PgPool};
use vexil_import::decisions::{Decisions, FeatureProblem};

pub fn env(k: &str) -> String {
    std::env::var(k)
        .unwrap_or_else(|_| panic!("{k} is not set; run scripts/test-import-flagsmith.sh"))
}

pub struct TestDb {
    admin_url: String,
    name: String,
    pub pool: PgPool,
}

impl TestDb {
    pub async fn new() -> Self {
        let admin_url = std::env::var("VEXIL_TEST_PG")
            .unwrap_or_else(|_| "postgres://postgres@127.0.0.1:55432/postgres".into());
        let name = format!("vexil_test_import_{}", uuid::Uuid::new_v4().simple());
        let admin = PgPoolOptions::new()
            .max_connections(1)
            .connect(&admin_url)
            .await
            .expect("Vexil test Postgres");
        sqlx::query(AssertSqlSafe(format!("CREATE DATABASE {name}")))
            .execute(&admin)
            .await
            .unwrap();
        admin.close().await;
        let url = replace_db(&admin_url, &name);
        let pool = PgPoolOptions::new()
            .max_connections(4)
            .connect(&url)
            .await
            .unwrap();
        sqlx::migrate!("../../migrations")
            .run(&pool)
            .await
            .expect("migrations");
        Self {
            admin_url,
            name,
            pool,
        }
    }
    pub async fn drop(self) {
        self.pool.close().await;
        if std::env::var("KEEP_DB").is_ok() {
            eprintln!("kept database {}", self.name);
            return;
        }
        let admin = PgPoolOptions::new()
            .max_connections(1)
            .connect(&self.admin_url)
            .await
            .unwrap();
        sqlx::query(AssertSqlSafe(format!(
            "DROP DATABASE {} WITH (FORCE)",
            self.name
        )))
        .execute(&admin)
        .await
        .unwrap();
    }
}

fn replace_db(url: &str, db: &str) -> String {
    let (base, _) = url.rsplit_once('/').unwrap();
    format!("{base}/{db}")
}

/// The answers the scenario in tests/flagsmith.rs gives (rename, skip, percent, string).
pub fn decide(d: &mut Decisions) {
    for f in &mut d.features {
        match (f.name.as_str(), f.problem) {
            ("account_page_enabled.", FeatureProblem::InvalidName) => {
                f.action = Some("rename".into())
            }
            ("explore_card:", FeatureProblem::InvalidName) => f.action = Some("skip".into()),
            ("limit_items", FeatureProblem::PercentCandidate) => {
                f.value_kind = Some("percent".into())
            }
            ("mixed_thing", FeatureProblem::MixedTypes) => f.value_kind = Some("string".into()),
            other => panic!("unexpected decision {other:?}"),
        }
    }
    d.users.owners = vec!["owner@example.com".into()];
}
