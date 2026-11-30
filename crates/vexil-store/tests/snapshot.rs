//! Store integration tests against a throwaway Postgres database (see `testdb`).

use std::time::Duration;

use serde_json::json;
use sqlx::postgres::{PgListener, PgPool};
use vexil_core::document::EnvironmentDocument;
use vexil_core::eval::{Reason, evaluate};
use vexil_core::traits::Trait;
use vexil_store::snapshot::{self, CHANNEL, Notification, parse_notification};
use vexil_store::testdb;

/// project `site` with environments `dev` (1) and `prod` (2), three features, segments `brand-a`
/// and `brand-b`, overrides in `prod`.
async fn seed(pool: &PgPool) {
    sqlx::raw_sql(
        r#"
        INSERT INTO project (id, slug, name) VALUES (1, 'site', 'Site');
        INSERT INTO environment (id, project_id, slug, name, client_key, server_key_hash, server_key_prefix, trait_allowlist)
        VALUES (1, 1, 'dev',  'Development', 'client_key_dev_000', NULL, NULL, NULL),
               (2, 1, 'prod', 'Production',  'client_key_prod_00', sha256('server'::bytea), 'vx_s_ab', ARRAY['brand']);
        INSERT INTO feature (id, project_id, name, value_kind) VALUES
               (101, 1, 'wallet_credit_exchange', 'boolean_only'),
               (102, 1, 'checkout_ab', 'percent'),
               (103, 1, 'new_locales', 'string');
        -- dev has no row for 103: treated as off / no value
        INSERT INTO feature_state (id, project_id, feature_id, environment_id, enabled, value) VALUES
               (1, 1, 101, 1, true,  NULL),
               (2, 1, 102, 1, true,  '10'),
               (3, 1, 101, 2, false, NULL),
               (4, 1, 102, 2, true,  '0'),
               (5, 1, 103, 2, false, NULL);
        INSERT INTO segment (id, project_id, name, rules) VALUES
               (7, 1, 'brand-a', '{"type":"ALL","conditions":[],"rules":[{"type":"ANY","rules":[],"conditions":[{"property":"brand","operator":"EQUAL","value":"a"}]}]}'),
               (8, 1, 'brand-b', '{"type":"ALL","conditions":[{"property":"brand","operator":"EQUAL","value":"b"}]}'),
               (9, 1, 'unused',  '{"type":"ALL","conditions":[{"property":"x","operator":"IS_SET"}]}');
        INSERT INTO segment_override (id, project_id, feature_id, environment_id, segment_id, enabled, value, priority) VALUES
               (20, 1, 102, 2, 7, true, '50', 1),
               (21, 1, 103, 2, 8, true, '"de,fr"', 0);
        INSERT INTO identity_override (id, project_id, feature_id, environment_id, identifier, enabled, value, comment, expires_at) VALUES
               (30, 1, 102, 2, 'user:42', true, '100', 'QA', now() + interval '7 days'),
               (31, 1, 102, 2, 'user:43', true, '99',  'expired', now() - interval '1 minute');
        "#,
    )
    .execute(pool)
    .await
    .unwrap();
}

#[tokio::test]
async fn load_compile_evaluate() {
    let (pool, _guard) = testdb::fresh_for("store").await.unwrap();
    seed(&pool).await;

    let all = snapshot::load_all(&pool).await.unwrap();
    assert_eq!(
        all.iter().map(|e| e.environment_id).collect::<Vec<_>>(),
        vec![1, 2]
    );

    let dev = &all[0];
    assert_eq!(
        (dev.project_slug.as_str(), dev.slug.as_str()),
        ("site", "dev")
    );
    assert_eq!(
        dev.features.len(),
        3,
        "every feature of the project, even without a state row"
    );
    let nl = dev
        .features
        .iter()
        .find(|f| f.name == "new_locales")
        .unwrap();
    assert_eq!((nl.state_id, nl.enabled, &nl.value), (0, false, &None));
    assert!(
        dev.segments.is_empty()
            && dev.segment_overrides.is_empty()
            && dev.identity_overrides.is_empty()
    );

    let prod = snapshot::load_environment(&pool, 2).await.unwrap().unwrap();
    assert_eq!(&prod, &all[1], "single and bulk loads agree");
    assert_eq!(
        prod.segments.iter().map(|s| s.id).collect::<Vec<_>>(),
        vec![7, 8],
        "only used segments"
    );
    assert_eq!(
        prod.identity_overrides.len(),
        1,
        "expired override filtered at load"
    );
    assert_eq!(
        prod.trait_allowlist.as_deref(),
        Some(&["brand".to_string()][..])
    );
    assert!(prod.server_key_hash.is_some());
    assert!(
        snapshot::load_environment(&pool, 99)
            .await
            .unwrap()
            .is_none()
    );

    let doc = EnvironmentDocument::compile(prod).unwrap();
    let now = chrono::Utc::now();
    let f = evaluate(&doc, Some("brand:a"), &[Trait::str("brand", "a")], now);
    let ab = f.iter().find(|x| x.name == "checkout_ab").unwrap();
    assert_eq!(ab.value, json!(50));
    assert!(matches!(
        ab.reason,
        Reason::Segment {
            segment_id: 7,
            override_id: 20,
            ..
        }
    ));

    let f = evaluate(&doc, Some("user:42"), &[Trait::str("brand", "b")], now);
    assert_eq!(
        f.iter().find(|x| x.name == "checkout_ab").unwrap().value,
        json!(100)
    );
    assert_eq!(
        f.iter().find(|x| x.name == "new_locales").unwrap().value,
        json!("de,fr")
    );

    let f = evaluate(&doc, None, &[], now);
    assert_eq!(
        f.iter().find(|x| x.name == "checkout_ab").unwrap().value,
        json!(0)
    );
    assert_eq!(&*doc.flags_etag, format!("\"2.{}\"", doc.revision));
}

#[tokio::test]
async fn revisions_and_notify_on_commit() {
    let (pool, guard) = testdb::fresh_for("store").await.unwrap();
    seed(&pool).await;
    let before: std::collections::HashMap<i64, i64> = snapshot::revisions(&pool)
        .await
        .unwrap()
        .into_iter()
        .collect();

    let mut listener = PgListener::connect(&guard.url).await.unwrap();
    listener.listen(CHANNEL).await.unwrap();

    // Many rows touching prod in one transaction => one bump, one notification, after commit.
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("UPDATE feature_state SET enabled = NOT enabled WHERE environment_id = 2")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("UPDATE segment_override SET value = '60' WHERE id = 20")
        .execute(&mut *tx)
        .await
        .unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(300), listener.recv())
            .await
            .is_err(),
        "nothing is delivered before commit"
    );
    tx.commit().await.unwrap();

    let n = tokio::time::timeout(Duration::from_secs(5), listener.recv())
        .await
        .unwrap()
        .unwrap();
    let parsed = parse_notification(n.payload()).unwrap();
    assert_eq!(
        parsed,
        Notification::Changed {
            env_id: 2,
            revision: before[&2] + 1
        }
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(300), listener.recv())
            .await
            .is_err(),
        "exactly one"
    );

    let after: std::collections::HashMap<i64, i64> = snapshot::revisions(&pool)
        .await
        .unwrap()
        .into_iter()
        .collect();
    assert_eq!(after[&2], before[&2] + 1);
    assert_eq!(after[&1], before[&1]);

    // The reloaded data reflects the change.
    let prod = snapshot::load_environment(&pool, 2).await.unwrap().unwrap();
    assert_eq!(prod.revision, after[&2]);
    assert_eq!(
        prod.segment_overrides
            .iter()
            .find(|o| o.id == 20)
            .unwrap()
            .value,
        Some(json!(60))
    );

    // A rollback sends nothing.
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("UPDATE feature_state SET enabled = NOT enabled WHERE environment_id = 1")
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(300), listener.recv())
            .await
            .is_err()
    );

    // Segment rule change bumps only environments that use it; feature rename bumps all.
    sqlx::query("UPDATE segment SET rules = '{\"type\":\"ALL\",\"conditions\":[{\"property\":\"brand\",\"operator\":\"EQUAL\",\"value\":\"A\"}]}' WHERE id = 7")
        .execute(&pool)
        .await
        .unwrap();
    let n = tokio::time::timeout(Duration::from_secs(5), listener.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        parse_notification(n.payload()),
        Some(Notification::Changed { env_id: 2, .. })
    ));

    sqlx::query("UPDATE feature SET name = 'new_locales_v2' WHERE id = 103")
        .execute(&pool)
        .await
        .unwrap();
    let mut got = vec![];
    for _ in 0..2 {
        let n = tokio::time::timeout(Duration::from_secs(5), listener.recv())
            .await
            .unwrap()
            .unwrap();
        if let Some(Notification::Changed { env_id, .. }) = parse_notification(n.payload()) {
            got.push(env_id);
        }
    }
    got.sort();
    assert_eq!(got, vec![1, 2]);

    // Deleting an environment notifies ":deleted".
    sqlx::query("DELETE FROM environment WHERE id = 1")
        .execute(&pool)
        .await
        .unwrap();
    let n = tokio::time::timeout(Duration::from_secs(5), listener.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        parse_notification(n.payload()),
        Some(Notification::Deleted { env_id: 1 })
    );
    assert_eq!(snapshot::load_all(&pool).await.unwrap().len(), 1);
}

#[tokio::test]
async fn previous_key_and_value_constraints() {
    let (pool, _guard) = testdb::fresh_for("store").await.unwrap();
    seed(&pool).await;
    sqlx::query(
        "UPDATE environment SET previous_client_key = client_key, client_key = 'client_key_prod_01',
                previous_client_key_expires_at = now() + interval '1 hour' WHERE id = 2",
    )
    .execute(&pool)
    .await
    .unwrap();
    let prod = snapshot::load_environment(&pool, 2).await.unwrap().unwrap();
    assert_eq!(prod.client_key, "client_key_prod_01");
    assert_eq!(
        prod.previous_client_key.as_ref().map(|(k, _)| k.as_str()),
        Some("client_key_prod_00")
    );

    let doc = std::sync::Arc::new(EnvironmentDocument::compile(prod).unwrap());
    let snap = vexil_core::Snapshot::from_documents([doc]);
    let now = chrono::Utc::now();
    assert!(snap.client_key("client_key_prod_00", now).is_some());
    assert!(
        snap.client_key("client_key_prod_00", now + chrono::Duration::hours(2))
            .is_none()
    );

    // The DB rejects a value that does not fit the kind (deferred trigger, at commit).
    let err = sqlx::query("UPDATE feature_state SET value = '150' WHERE id = 4")
        .execute(&pool)
        .await;
    assert!(err.is_err());
}

#[tokio::test]
async fn read_only_transaction_and_empty_db() {
    let (pool, _guard) = testdb::fresh_for("store").await.unwrap();
    assert!(snapshot::load_all(&pool).await.unwrap().is_empty());
    assert!(snapshot::revisions(&pool).await.unwrap().is_empty());
    // Migrations are idempotent.
    vexil_store::migrate(&pool).await.unwrap();
}
