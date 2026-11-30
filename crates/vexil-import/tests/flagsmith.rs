//! Importer + shadow against a real Flagsmith. Run through `scripts/test-import-flagsmith.sh`,
//! which starts Flagsmith in docker, seeds it (scripts/flagsmith-seed.py) and sets:
//!
//! * `VEXIL_TEST_FLAGSMITH_DB`  — Flagsmith Postgres URL
//! * `VEXIL_TEST_FLAGSMITH_API` — Flagsmith API base (`…/api/v1/`)
//! * `VEXIL_TEST_SEED`          — the seed manifest (ids, keys, admin token)
//! * `VEXIL_TEST_PG`            — admin URL of the Vexil test Postgres (default 127.0.0.1:55432)
//! * `VEXIL_TEST_VEXIL_API`     — optional: a Vexil runtime serving `VEXIL_TEST_VEXIL_DB`
//!
//! The test is one long scenario because every step depends on the previous one.

use std::path::PathBuf;

mod common;
use common::{TestDb, env};

use serde_json::{Value, json};
use sqlx::{AssertSqlSafe, PgPool, Row};
use vexil_import::decisions::{Decisions, FeatureProblem};
use vexil_import::{ImportOptions, ImportStatus, Mode, ShadowOptions};

struct Fs {
    api: String,
    token: String,
    client: reqwest::Client,
}

impl Fs {
    async fn req(&self, method: reqwest::Method, path: &str, body: Option<Value>) -> Value {
        let mut rb = self
            .client
            .request(method.clone(), format!("{}{}", self.api, path))
            .header("Authorization", format!("Token {}", self.token));
        if let Some(b) = body {
            rb = rb.json(&b);
        }
        let resp = rb.send().await.unwrap();
        let status = resp.status();
        let text = resp.text().await.unwrap();
        assert!(status.is_success(), "{method} {path} -> {status}: {text}");
        serde_json::from_str(&text).unwrap_or(Value::Null)
    }
    async fn set_state(&self, env_key: &str, feature: i64, body: Value) {
        let r = self
            .req(
                reqwest::Method::GET,
                &format!("environments/{env_key}/featurestates/?feature={feature}"),
                None,
            )
            .await;
        let id = r["results"][0]["id"].as_i64().unwrap();
        self.req(
            reqwest::Method::PATCH,
            &format!("environments/{env_key}/featurestates/{id}/"),
            Some(body),
        )
        .await;
    }
}

async fn one<
    T: for<'r> sqlx::Decode<'r, sqlx::Postgres> + sqlx::Type<sqlx::Postgres> + Send + Unpin,
>(
    pool: &PgPool,
    sql: &str,
) -> T {
    sqlx::query(AssertSqlSafe(sql.to_string()))
        .fetch_one(pool)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"))
        .get(0)
}

fn opts(dir: &std::path::Path, mode: Mode, dry_run: bool) -> ImportOptions {
    let mut o = ImportOptions::new(
        env("VEXIL_TEST_FLAGSMITH_DB"),
        dir.join("import-decisions.yaml"),
    );
    o.mode = mode;
    o.dry_run = dry_run;
    o.report = Some(dir.join("import-report.json"));
    o.apply.invites_out = Some(dir.join("invites.csv"));
    o.apply.invite_base_url = "https://admin.example/invites/".into();
    o
}

#[tokio::test]
#[ignore = "needs a running Flagsmith; see scripts/test-import-flagsmith.sh"]
async fn import_and_shadow_against_real_flagsmith() {
    let seed: Value =
        serde_json::from_str(&std::fs::read_to_string(env("VEXIL_TEST_SEED")).unwrap()).unwrap();
    let fs = Fs {
        api: env("VEXIL_TEST_FLAGSMITH_API"),
        token: seed["token"].as_str().unwrap().into(),
        client: reqwest::Client::new(),
    };
    let fid = |name: &str| seed["features"][name].as_i64().unwrap();
    let key = |env: &str| {
        seed["environments"][env]["key"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let db = TestDb::new().await;
    let pool = &db.pool;
    let dir: PathBuf = std::env::temp_dir().join(format!(
        "vexil-import-test-{}",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(&dir).unwrap();

    // ---------------------------------------------------------------- 1. dry run
    let r = vexil_import::import_flagsmith(pool, opts(&dir, Mode::Fresh, true))
        .await
        .unwrap();
    println!("{}", r.summary());
    assert_eq!(r.status, ImportStatus::DryRun);
    assert_eq!(r.plan.projects, 2);
    assert_eq!(r.plan.environments, 3);
    assert_eq!(r.plan.segments, 4);
    assert_eq!(r.plan.segment_overrides, 6);
    assert_eq!(
        r.plan.identity_overrides, 2,
        "only identities that own overrides"
    );
    assert!(
        r.not_imported.identities_total >= 12,
        "{:?}",
        r.not_imported
    );
    assert_eq!(r.stored_trait_keys.get("brand"), Some(&10));
    assert!(r.master_keys.iter().any(|k| k.name == "agent-key"));
    let open = r.open_decisions.join("\n");
    assert!(
        open.contains("account_page_enabled.") && open.contains("explore_card:"),
        "{open}"
    );
    assert!(
        open.contains("limit_items") && open.contains("PercentCandidate"),
        "{open}"
    );
    assert!(
        open.contains("mixed_thing") && open.contains("MixedTypes"),
        "{open}"
    );
    assert_eq!(r.open_decisions.len(), 4, "{open}");
    assert_eq!(
        one::<i64>(pool, "SELECT count(*) FROM project").await,
        0,
        "dry run writes nothing"
    );

    // ---------------------------------------------------------------- 2. blocked while decisions are open
    let err = vexil_import::import_flagsmith(pool, opts(&dir, Mode::Fresh, false))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("open decision"), "{err}");
    assert_eq!(one::<i64>(pool, "SELECT count(*) FROM project").await, 0);

    // ---------------------------------------------------------------- 3. decide, fresh import
    let path = dir.join("import-decisions.yaml");
    let mut d = Decisions::load(&path).unwrap().unwrap();
    for f in &mut d.features {
        match (f.name.as_str(), f.problem) {
            ("account_page_enabled.", FeatureProblem::InvalidName) => {
                f.action = Some("rename".into());
                assert_eq!(f.rename_to.as_deref(), Some("account_page_enabled"));
            }
            ("explore_card:", FeatureProblem::InvalidName) => f.action = Some("skip".into()),
            ("limit_items", FeatureProblem::PercentCandidate) => {
                f.value_kind = Some("percent".into())
            }
            ("mixed_thing", FeatureProblem::MixedTypes) => f.value_kind = Some("string".into()),
            other => panic!("unexpected decision {other:?}"),
        }
    }
    let protected: Vec<_> = d
        .environments
        .iter()
        .filter(|e| e.protected)
        .map(|e| format!("{}/{}", e.project, e.slug))
        .collect();
    assert_eq!(protected, vec!["site/prod", "admin/production"]);
    d.identity_overrides.default_expires_in = Some("30d".into());
    d.users.owners = vec!["owner@example.com".into()];
    d.save(&path).unwrap();

    let r = vexil_import::import_flagsmith(pool, opts(&dir, Mode::Fresh, false))
        .await
        .unwrap();
    println!("{}", r.summary());
    assert_eq!(r.status, ImportStatus::Applied);
    let out = r.outcome.as_ref().unwrap();
    assert!(out.conflicts.is_empty());
    assert_eq!(out.counts["feature"].created, 12, "{:?}", out.counts);
    assert_eq!(out.counts["user"].created, 2);
    assert!(out.legacy_audit_events > 10);

    // Projects, environments, client keys verbatim, preserved ids.
    let site = seed["projects"]["site"].as_i64().unwrap();
    assert_eq!(
        one::<String>(pool, &format!("SELECT slug FROM project WHERE id = {site}")).await,
        "site"
    );
    for (env_name, slug) in [
        ("dev", "dev"),
        ("prod", "prod"),
        ("Production", "production"),
    ] {
        let id = seed["environments"][env_name]["id"].as_i64().unwrap();
        let row = sqlx::query("SELECT slug, client_key, protected, server_key_hash IS NOT NULL, revision FROM environment WHERE id = $1").bind(id).fetch_one(pool).await.unwrap();
        assert_eq!(row.get::<String, _>(0), slug);
        assert_eq!(
            row.get::<String, _>(1),
            key(env_name),
            "client key imported verbatim"
        );
        assert_eq!(row.get::<bool, _>(2), env_name != "dev");
        assert_eq!(
            row.get::<bool, _>(3),
            env_name == "prod",
            "server key hashed"
        );
        assert!(row.get::<i64, _>(4) > 1, "revision bumped by the import");
    }
    let prod = seed["environments"]["prod"]["id"].as_i64().unwrap();
    let dev = seed["environments"]["dev"]["id"].as_i64().unwrap();
    let server_hash: Vec<u8> = one(
        pool,
        &format!("SELECT server_key_hash FROM environment WHERE id = {prod}"),
    )
    .await;
    use sha2::Digest;
    assert_eq!(
        server_hash,
        sha2::Sha256::digest(seed["server_key"].as_str().unwrap().as_bytes()).to_vec()
    );

    // Features: names, kinds, archived, legacy/rename/skip.
    let kinds: Vec<(String, String, bool)> = sqlx::query("SELECT name, value_kind, archived_at IS NOT NULL FROM feature WHERE project_id = $1 ORDER BY id")
        .bind(site)
        .fetch_all(pool)
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect();
    let k = |n: &str| {
        kinds
            .iter()
            .find(|x| x.0 == n)
            .unwrap_or_else(|| panic!("{n} missing: {kinds:?}"))
            .clone()
    };
    assert_eq!(k("wallet_credit_exchange").1, "boolean_only");
    assert_eq!(k("checkout_ab").1, "percent");
    assert_eq!(k("limit_items").1, "percent");
    assert_eq!(k("max_upload").1, "int");
    assert_eq!(k("promo_video_url").1, "string");
    assert_eq!(k("new_locales").1, "string");
    assert_eq!(k("plan_weights").1, "json");
    assert_eq!(k("dark_mode").1, "bool");
    assert_eq!(k("mixed_thing").1, "string");
    assert_eq!(k("account_page_enabled").1, "boolean_only");
    assert!(
        k("email_login_disabled").2,
        "archived stays archived (and served)"
    );
    assert!(!kinds.iter().any(|x| x.0 == "explore_card:"), "skipped");
    assert_eq!(
        one::<i64>(pool, "SELECT id FROM feature WHERE name = 'checkout_ab'").await,
        fid("checkout_ab"),
        "feature id preserved"
    );

    // Feature states and values (D8 storage).
    let state = |f: i64, e: i64| {
        let pool = pool.clone();
        async move {
            let r = sqlx::query("SELECT enabled, value FROM feature_state WHERE feature_id = $1 AND environment_id = $2").bind(f).bind(e).fetch_one(&pool).await.unwrap();
            (r.get::<bool, _>(0), r.get::<Option<Value>, _>(1))
        }
    };
    assert_eq!(
        state(fid("checkout_ab"), prod).await,
        (true, Some(json!(40)))
    );
    assert_eq!(
        state(fid("plan_weights"), prod).await,
        (
            true,
            Some(json!({"year_1": 0, "month_1": 0, "month_3": 100}))
        )
    );
    assert_eq!(
        state(fid("dark_mode"), prod).await,
        (true, Some(json!(true)))
    );
    assert_eq!(
        state(fid("mixed_thing"), dev).await,
        (true, Some(json!("5")))
    );
    assert_eq!(
        state(fid("mixed_thing"), prod).await,
        (true, Some(json!("five")))
    );
    assert_eq!(
        state(fid("wallet_credit_exchange"), prod).await,
        (true, None)
    );
    assert_eq!(
        one::<i64>(pool, "SELECT count(*) FROM feature_state").await,
        11 * 2 + 1,
        "every (feature, env) pair once"
    );

    // Segments: rules converted, names slugged.
    let rules: Value = one(
        pool,
        &format!(
            "SELECT rules FROM segment WHERE id = {}",
            seed["segments"]["App Version New"]
        ),
    )
    .await;
    assert_eq!(
        rules,
        json!({"type":"ALL","conditions":[],"rules":[{"type":"ANY","rules":[],"conditions":[{"property":"app_version","operator":"GTE","value":"2.9.0:semver"}]}]})
    );
    assert_eq!(
        one::<String>(
            pool,
            &format!(
                "SELECT name FROM segment WHERE id = {}",
                seed["segments"]["App Version New"]
            )
        )
        .await,
        "app-version-new"
    );
    // Segment overrides: priorities in Flagsmith order, ids = feature segment ids.
    let promo: Vec<(i64, i32, bool, Option<Value>)> = sqlx::query("SELECT segment_id, priority, enabled, value FROM segment_override WHERE feature_id = $1 ORDER BY priority")
        .bind(fid("promo_video_url"))
        .fetch_all(pool)
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3)))
        .collect();
    let (sa, sb) = (
        seed["segments"]["brand-a"].as_i64().unwrap(),
        seed["segments"]["brand-b"].as_i64().unwrap(),
    );
    assert_eq!(
        promo,
        vec![
            (sb, 0, true, Some(json!("https://cdn.example.com/b.mp4"))),
            (sa, 1, false, None)
        ]
    );
    // Identity overrides, with the default TTL only outside protected environments.
    let ios: Vec<(String, i64, bool, Option<Value>, bool)> =
        sqlx::query("SELECT identifier, environment_id, enabled, value, expires_at IS NOT NULL FROM identity_override ORDER BY identifier")
            .fetch_all(pool)
            .await
            .unwrap()
            .iter()
            .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4)))
            .collect();
    assert_eq!(
        ios,
        vec![
            ("user:42".into(), prod, true, Some(json!(100)), false),
            ("user:7".into(), dev, true, None, true)
        ]
    );

    // Users, owners, invites, audit.
    assert_eq!(
        one::<String>(
            pool,
            "SELECT org_role FROM app_user WHERE email = 'owner@example.com'"
        )
        .await,
        "owner"
    );
    assert_eq!(
        one::<String>(
            pool,
            "SELECT org_role FROM app_user WHERE email = 'member@example.com'"
        )
        .await,
        "member"
    );
    assert_eq!(
        one::<i64>(
            pool,
            "SELECT count(*) FROM app_user WHERE password_hash IS NOT NULL"
        )
        .await,
        0,
        "no passwords"
    );
    assert_eq!(
        one::<i64>(
            pool,
            &format!(
                "SELECT count(*) FROM feature_owner WHERE feature_id = {}",
                fid("wallet_credit_exchange")
            )
        )
        .await,
        1
    );
    let invites = std::fs::read_to_string(dir.join("invites.csv")).unwrap();
    assert_eq!(invites.lines().count(), 3, "{invites}");
    assert!(invites.contains("https://admin.example/invites/"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(dir.join("invites.csv"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }
    assert!(
        one::<i64>(
            pool,
            "SELECT count(*) FROM audit_event WHERE action = 'legacy.flagsmith'"
        )
        .await
            > 10
    );
    assert!(one::<i64>(pool, "SELECT count(*) FROM audit_event WHERE action = 'import.create' AND actor_kind = 'import'").await > 40);
    // Sequences restarted above the preserved ids: a new feature gets a fresh id.
    let new_id: i64 = one(pool, &format!("INSERT INTO feature (project_id, name, value_kind) VALUES ({site}, 'created_in_vexil', 'boolean_only') RETURNING id")).await;
    assert!(new_id > fid("mixed_thing"));
    sqlx::query(AssertSqlSafe(format!(
        "DELETE FROM feature WHERE id = {new_id}"
    )))
    .execute(pool)
    .await
    .unwrap();

    // ---------------------------------------------------------------- 4. idempotent sync
    let r = vexil_import::import_flagsmith(pool, opts(&dir, Mode::Sync, false))
        .await
        .unwrap();
    let out = r.outcome.unwrap();
    assert_eq!(
        out.total_changes(),
        0,
        "second run changes nothing: {:?}",
        out.counts
    );
    assert_eq!(out.legacy_audit_events, 0, "legacy audit copied once");

    // ---------------------------------------------------------------- 5. change in Flagsmith → update
    fs.set_state(
        &key("dev"),
        fid("wallet_credit_exchange"),
        json!({"enabled": true}),
    )
    .await;
    let r = vexil_import::import_flagsmith(pool, opts(&dir, Mode::Sync, false))
        .await
        .unwrap();
    let out = r.outcome.unwrap();
    assert_eq!(out.counts["feature_state"].updated, 1, "{:?}", out.counts);
    assert_eq!(out.total_changes(), 1);
    assert_eq!(
        state(fid("wallet_credit_exchange"), dev).await,
        (true, None)
    );

    // ---------------------------------------------------------------- 6. changed in both → conflict
    let st_id: i64 = one(
        pool,
        &format!(
            "SELECT id FROM feature_state WHERE feature_id = {} AND environment_id = {prod}",
            fid("checkout_ab")
        ),
    )
    .await;
    sqlx::query("UPDATE feature_state SET value = '33' WHERE id = $1")
        .bind(st_id)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO audit_event (actor_kind, actor_label, action, object_type, object_id, object_label) VALUES ('user', 'alex', 'feature_state.update', 'feature_state', $1, 'site/prod/checkout_ab')",
    )
    .bind(st_id)
    .execute(pool)
    .await
    .unwrap();
    fs.set_state(
        &key("prod"),
        fid("checkout_ab"),
        json!({"enabled": true, "feature_state_value": 45}),
    )
    .await;
    let r = vexil_import::import_flagsmith(pool, opts(&dir, Mode::Sync, false))
        .await
        .unwrap();
    let out = r.outcome.unwrap();
    assert_eq!(out.conflicts.len(), 1, "{:?}", out.conflicts);
    assert_eq!(out.conflicts[0].object_type, "feature_state");
    assert_eq!(
        state(fid("checkout_ab"), prod).await,
        (true, Some(json!(33))),
        "not overwritten"
    );
    let mut o = opts(&dir, Mode::Sync, false);
    o.apply.on_conflict_flagsmith = true;
    let r = vexil_import::import_flagsmith(pool, o).await.unwrap();
    assert!(r.outcome.unwrap().conflicts.is_empty());
    assert_eq!(
        state(fid("checkout_ab"), prod).await,
        (true, Some(json!(45)))
    );

    // ---------------------------------------------------------------- 7. deleted in Flagsmith → archived
    fs.req(
        reqwest::Method::DELETE,
        &format!("projects/{site}/features/{}/", fid("limit_items")),
        None,
    )
    .await;
    let r = vexil_import::import_flagsmith(pool, opts(&dir, Mode::Sync, false))
        .await
        .unwrap();
    assert_eq!(r.outcome.unwrap().counts["feature"].archived, 1);
    assert!(
        one::<bool>(
            pool,
            &format!(
                "SELECT archived_at IS NOT NULL FROM feature WHERE id = {}",
                fid("limit_items")
            )
        )
        .await
    );

    // ---------------------------------------------------------------- 8. shadow
    // Flagsmith against itself proves the request plan and the comparison on real responses.
    let mut so = ShadowOptions::new(
        env("VEXIL_TEST_FLAGSMITH_API"),
        env("VEXIL_TEST_FLAGSMITH_API"),
        dir.join("shadow-self"),
    );
    so.flagsmith_db = Some(env("VEXIL_TEST_FLAGSMITH_DB"));
    so.sample = 5;
    so.rate_limit_rps = 0;
    so.identities = vec![
        vexil_import::shadow::IdentityRule {
            pattern: "site/*".into(),
            identifier: "brand:a".into(),
            traits: [("brand".to_string(), json!("a"))].into(),
        },
        vexil_import::shadow::IdentityRule {
            pattern: "site/*".into(),
            identifier: "brand:b".into(),
            traits: [("brand".to_string(), json!("b"))].into(),
        },
        vexil_import::shadow::IdentityRule {
            pattern: "admin/*".into(),
            identifier: "app:admin".into(),
            traits: [("app".to_string(), json!("admin"))].into(),
        },
    ];
    so.strict_ids = true;
    let rep = vexil_import::shadow(so.clone()).await.unwrap();
    println!("{}", vexil_import::shadow::summary(&rep));
    assert!(rep.ok(), "{rep:?}");
    // 3 × GET flags, 5 synthetic identities, 2 identities with overrides, ≥ 1 sampled identity.
    assert!(rep.requests > 3 + 5 + 2, "{rep:?}");
    assert!(rep.by_class.contains_key("override") && rep.by_class.contains_key("sample"));

    // Against a running Vexil runtime, when one is available.
    if let Ok(vexil_api) = std::env::var("VEXIL_TEST_VEXIL_API") {
        let mut so = so;
        so.vexil_api = vexil_api;
        so.out = dir.join("shadow-vexil");
        so.decisions = Some(path.clone());
        let rep = vexil_import::shadow(so).await.unwrap();
        println!("{}", vexil_import::shadow::summary(&rep));
        let jsonl = std::fs::read_to_string(dir.join("shadow-vexil/shadow-report.jsonl")).unwrap();
        assert!(
            rep.ok(),
            "{}",
            jsonl.lines().take(20).collect::<Vec<_>>().join("\n")
        );
    } else {
        eprintln!("VEXIL_TEST_VEXIL_API not set: skipped the Flagsmith-vs-Vexil shadow run");
    }

    std::fs::remove_dir_all(&dir).ok();
    db.drop().await;
}
