//! Flagsmith vs Vexil, end to end: import the seeded Flagsmith into a fresh Vexil database, start
//! the Vexil runtime in-process on it, and run `vexil shadow` against both. Target: 0 diffs.
//!
//! Needs the same environment as tests/flagsmith.rs (scripts/test-import-flagsmith.sh) and the
//! `runtime-shadow` feature.

mod common;

use std::net::SocketAddr;

use common::{TestDb, env};
use serde_json::json;
use vexil_import::decisions::Decisions;
use vexil_import::shadow::IdentityRule;
use vexil_import::{ImportOptions, Mode, ShadowOptions};

#[tokio::test]
#[ignore = "needs a running Flagsmith; see scripts/test-import-flagsmith.sh"]
async fn shadow_flagsmith_vs_vexil_runtime() {
    let db = TestDb::new().await;
    let dir =
        std::env::temp_dir().join(format!("vexil-shadow-rt-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&dir).unwrap();
    let decisions = dir.join("import-decisions.yaml");

    let mut o = ImportOptions::new(env("VEXIL_TEST_FLAGSMITH_DB"), &decisions);
    o.dry_run = true;
    vexil_import::import_flagsmith(&db.pool, o.clone())
        .await
        .unwrap();
    let mut d = Decisions::load(&decisions).unwrap().unwrap();
    common::decide(&mut d);
    d.save(&decisions).unwrap();
    o.dry_run = false;
    o.mode = Mode::Fresh;
    o.apply.invites_out = None;
    vexil_import::import_flagsmith(&db.pool, o).await.unwrap();

    // The runtime, in-process, without rate limits.
    let mut cfg = vexil_runtime::RuntimeConfig::default();
    for spec in [
        &mut cfg.rate_limit_ip,
        &mut cfg.rate_limit_key,
        &mut cfg.rate_limit_unknown_key,
    ] {
        *spec = "0".parse().unwrap();
    }
    let handle = vexil_runtime::start_sync(db.pool.clone(), &cfg)
        .await
        .unwrap();
    let app = vexil_runtime::router(handle, cfg);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });

    let mut so = ShadowOptions::new(
        env("VEXIL_TEST_FLAGSMITH_API"),
        format!("http://{addr}/api/v1/"),
        dir.join("out"),
    );
    so.flagsmith_db = Some(env("VEXIL_TEST_FLAGSMITH_DB"));
    so.sample = 20;
    so.rate_limit_rps = 0;
    so.concurrency = 4;
    so.strict_ids = true;
    so.decisions = Some(decisions.clone());
    so.identities = ["a", "b", "c"]
        .iter()
        .map(|b| IdentityRule {
            pattern: "site/*".into(),
            identifier: format!("brand:{b}"),
            traits: [("brand".to_string(), json!(b))].into(),
        })
        .chain([
            IdentityRule {
                pattern: "admin/*".into(),
                identifier: "app:admin".into(),
                traits: [("app".to_string(), json!("admin"))].into(),
            },
            IdentityRule {
                pattern: "site/*".into(),
                identifier: "user:41".into(),
                traits: [
                    ("uid".to_string(), json!("user:41x")),
                    ("brand".to_string(), json!("a")),
                    ("app_version".to_string(), json!("2.10.0")),
                ]
                .into(),
            },
            IdentityRule {
                pattern: "site/*".into(),
                identifier: "user:old".into(),
                traits: [("app_version".to_string(), json!("2.8.9"))].into(),
            },
        ])
        .collect();
    let rep = vexil_import::shadow(so).await.unwrap();
    println!("{}", vexil_import::shadow::summary(&rep));
    let jsonl = std::fs::read_to_string(dir.join("out/shadow-report.jsonl")).unwrap();
    assert!(
        rep.ok(),
        "differences:\n{}",
        jsonl
            .lines()
            .filter(|l| l.contains("\"accepted\":false"))
            .take(30)
            .collect::<Vec<_>>()
            .join("\n")
    );
    assert!(
        rep.accepted >= 1,
        "the skipped junk flag is accepted, not a diff"
    );

    std::fs::remove_dir_all(&dir).ok();
    db.drop().await;
}
