//! Admin API integration tests against a fresh Postgres database per test.

#![allow(clippy::type_complexity)]

mod common;

use axum::http::Method;
use common::{App, Cred};
use serde_json::{Value, json};

#[tokio::test]
async fn sign_in_lockout_csrf_and_logout() {
    let app = App::new("auth").await;
    let owner = app.owner().await;
    let me = app.get("/me", &owner).await;
    assert_eq!(me.ok(200)["org_role"], "owner");
    assert_eq!(me.body["kind"], "user");

    // Unknown e-mail and wrong password look the same.
    let a = app.login("nobody@example.com", "whatever whatever").await;
    let b = app.login("owner@example.com", "wrong password!!").await;
    assert_eq!(
        (a.status.as_u16(), a.body["detail"].clone()),
        (b.status.as_u16(), b.body["detail"].clone())
    );

    // 5 failures lock the account: even the right password is refused.
    for _ in 0..4 {
        app.login("owner@example.com", "wrong password!!")
            .await
            .ok(401);
    }
    app.login("owner@example.com", "correct horse battery staple")
        .await
        .ok(401);
    assert!(app.audit_count("auth.locked").await >= 1);
    sqlx::query("UPDATE app_user SET locked_until = NULL")
        .execute(&app.pool)
        .await
        .unwrap();
    let ok = app
        .login("owner@example.com", "correct horse battery staple")
        .await;
    assert_eq!(ok.ok(200)["status"], "ok");

    // Cookie-authenticated writes need the CSRF header.
    let Cred::Session { sid, csrf } = &owner else {
        unreachable!()
    };
    let no_csrf = app
        .call(
            Method::POST,
            "/projects",
            &Cred::None,
            Some(json!({ "slug": "x", "name": "X" })),
            &[("cookie", &format!("vexil_session={sid}; vexil_csrf={csrf}"))],
        )
        .await;
    assert_eq!(
        no_csrf.ok(403)["detail"],
        "missing or invalid X-Vexil-CSRF header"
    );
    let cross = app
        .call(
            Method::POST,
            "/projects",
            &owner,
            Some(json!({ "slug": "x", "name": "X" })),
            &[("origin", "https://evil.example")],
        )
        .await;
    cross.ok(403);

    // Environment keys are never accepted by the Admin API.
    app.call(
        Method::GET,
        "/me",
        &Cred::None,
        None,
        &[("x-environment-key", "abcdefgh12")],
    )
    .await
    .ok(401);

    app.post("/auth/logout", &owner, json!({})).await.ok(204);
    app.get("/me", &owner).await.ok(401);
}

#[tokio::test]
async fn totp_enrolment_login_and_no_replay() {
    let app = App::new("totp").await;
    let owner = app.owner().await;
    let enrol = app.post("/me/totp", &owner, json!({})).await;
    let secret = enrol.ok(200)["secret"].as_str().unwrap().to_owned();
    assert_eq!(enrol.body["recovery_codes"].as_array().unwrap().len(), 10);
    let recovery = enrol.body["recovery_codes"][0].as_str().unwrap().to_owned();
    let totp = totp_rs::Builder::new()
        .with_secret(totp_rs::Secret::try_from_base32(&secret).unwrap())
        .build()
        .unwrap();
    let code = totp.generate_current().to_string();
    app.post("/me/totp/confirm", &owner, json!({ "code": code }))
        .await
        .ok(204);
    assert_eq!(app.audit_count("auth.totp_enable").await, 1);

    let r = app
        .login("owner@example.com", "correct horse battery staple")
        .await;
    assert_eq!(r.ok(200)["status"], "totp_required");
    let challenge = r.body["challenge"].as_str().unwrap().to_owned();
    // The code used for confirmation cannot be replayed.
    app.post(
        "/auth/login/totp",
        &Cred::None,
        json!({ "challenge": challenge, "code": code }),
    )
    .await
    .ok(401);
    // A recovery code works once.
    let ok = app
        .post(
            "/auth/login/totp",
            &Cred::None,
            json!({ "challenge": challenge, "code": recovery }),
        )
        .await;
    let s = common::session_from(&ok.headers);
    assert_eq!(app.get("/me", &s).await.ok(200)["totp_enabled"], true);
    let r = app
        .login("owner@example.com", "correct horse battery staple")
        .await;
    let c2 = r.body["challenge"].as_str().unwrap().to_owned();
    app.post(
        "/auth/login/totp",
        &Cred::None,
        json!({ "challenge": c2, "code": recovery }),
    )
    .await
    .ok(401);
}

#[tokio::test]
async fn if_match_rules_and_audit_diff() {
    let app = App::new("ifmatch").await;
    let owner = app.owner().await;
    app.seed(&owner).await;
    let path = "/projects/site/features/checkout_ab/states/prod";
    let st = app.get(path, &owner).await;
    assert_eq!(st.ok(200)["version"], 1);
    assert_eq!(st.etag(), "\"1\"");

    let r = app
        .patch(
            path,
            &owner,
            json!({ "enabled": true, "comment": "go live" }),
            None,
        )
        .await;
    assert_eq!(
        (r.status.as_u16(), r.kind()),
        (428, "precondition-required")
    );
    let r = app
        .patch(
            path,
            &owner,
            json!({ "enabled": true, "comment": "go live" }),
            Some("\"7\""),
        )
        .await;
    assert_eq!((r.status.as_u16(), r.kind()), (412, "version-mismatch"));
    assert_eq!(r.body["current"]["version"], 1);
    let r = app
        .patch(
            path,
            &owner,
            json!({ "enabled": true, "comment": "go live" }),
            Some("*"),
        )
        .await;
    r.ok(422);
    // Protected: comment required.
    let r = app
        .patch(path, &owner, json!({ "enabled": true }), Some("\"1\""))
        .await;
    assert_eq!(r.kind(), "comment-required");
    // Values are validated against value_kind.
    let r = app
        .patch(
            path,
            &owner,
            json!({ "value": 150, "comment": "too much" }),
            Some("\"1\""),
        )
        .await;
    assert_eq!(r.kind(), "value-invalid");

    let r = app
        .patch(
            path,
            &owner,
            json!({ "enabled": true, "value": 20, "comment": "ramp to 20%" }),
            Some("\"1\""),
        )
        .await;
    assert_eq!(r.ok(200)["version"], 2);
    assert_eq!(r.etag(), "\"2\"");
    assert!(r.headers.get("vexil-audit-group").is_some());
    assert!(
        r.headers
            .get("vexil-revision")
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("site/prod=")
    );

    let audit = app
        .get(
            "/audit?project=site&environment=prod&action=feature_state.",
            &owner,
        )
        .await;
    let ev = &audit.ok(200)["items"][0];
    assert_eq!(ev["action"], "feature_state.update");
    assert_eq!(ev["before"]["enabled"], false);
    assert_eq!(ev["after"]["value"], 20);
    assert_eq!(ev["comment"], "ramp to 20%");
    assert_eq!(ev["actor"]["kind"], "user");
    assert!(
        ev["diff"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["path"] == "/value")
    );

    // No-op writes keep the version and write no audit event.
    let before = app.audit_count("feature_state.update").await;
    let r = app
        .patch(
            path,
            &owner,
            json!({ "value": 20, "comment": "same" }),
            Some("\"2\""),
        )
        .await;
    assert_eq!(r.ok(200)["version"], 2);
    assert_eq!(app.audit_count("feature_state.update").await, before);

    // Revert the change (only while nobody changed it since).
    let id = ev["id"].as_i64().unwrap();
    app.post(
        &format!("/audit/{id}/revert"),
        &owner,
        json!({ "comment": "rollback" }),
    )
    .await
    .ok(200);
    let st = app.get(path, &owner).await;
    assert_eq!(st.ok(200)["enabled"], false);
    assert_eq!(st.body["value"], Value::Null);
    app.post(
        &format!("/audit/{id}/revert"),
        &owner,
        json!({ "comment": "again" }),
    )
    .await
    .ok(409);
}

/// Exercises every mutating route once and checks each left an audit event with an actor.
#[tokio::test]
async fn every_write_is_audited() {
    let app = App::new("auditall").await;
    let owner = app.owner().await;
    app.seed(&owner).await;
    let f = "/projects/site/features/checkout_ab";
    let s = format!("{f}/states/dev");
    app.patch(&s, &owner, json!({ "enabled": false }), Some("\"1\""))
        .await
        .ok(200);
    app.put(
        &format!("{s}/segment-overrides/brand-a"),
        &owner,
        json!({ "enabled": true, "value": 100 }),
        None,
    )
    .await
    .ok(201);
    app.put(
        &format!("{s}/identity-overrides/user%3A42"),
        &owner,
        json!({ "enabled": true, "value": 100, "comment": "QA" }),
        None,
    )
    .await
    .ok(201);
    app.patch(f, &owner, json!({ "description": "new" }), Some("\"1\""))
        .await
        .ok(200);
    app.post(&format!("{f}/archive"), &owner, json!({}))
        .await
        .ok(428);
    app.call(
        Method::POST,
        &format!("{f}/archive"),
        &owner,
        Some(json!({})),
        &[("if-match", "\"2\"")],
    )
    .await
    .ok(200);
    app.call(
        Method::POST,
        &format!("{f}/unarchive"),
        &owner,
        Some(json!({})),
        &[("if-match", "\"3\"")],
    )
    .await
    .ok(200);
    app.patch(
        "/projects/site/segments/brand-a",
        &owner,
        json!({ "description": "Brand A" }),
        Some("\"1\""),
    )
    .await
    .ok(200);
    app.patch(
        "/projects/site/environments/dev",
        &owner,
        json!({ "ui_group": "brand-a" }),
        Some("\"1\""),
    )
    .await
    .ok(200);
    app.post(
        "/projects/site/environments/dev/clone",
        &owner,
        json!({ "slug": "qa", "name": "QA", "include": ["states", "segment_overrides"] }),
    )
    .await
    .ok(201);
    app.post(
        "/projects/site/environments/dev/keys/client/rotate",
        &owner,
        json!({ "grace_hours": 24, "comment": "rotate test" }),
    )
    .await
    .ok(200);
    app.post(
        "/projects/site/environments/dev/keys/server/rotate",
        &owner,
        json!({ "comment": "issue" }),
    )
    .await
    .ok(200);
    app.get("/projects/site/environments/dev/keys", &owner)
        .await
        .ok(200);
    app.post(
        "/service-accounts",
        &owner,
        json!({ "name": "bot", "org_role": "member" }),
    )
    .await
    .ok(201);
    app.patch(
        "/org",
        &owner,
        json!({ "archive_min_days": 7 }),
        Some("\"1\""),
    )
    .await
    .ok(200);

    let rows: Vec<(String, String)> = sqlx::query_as("SELECT action, actor_kind FROM audit_event")
        .fetch_all(&app.pool)
        .await
        .unwrap();
    for action in [
        "project.create",
        "environment.create",
        "segment.create",
        "feature.create",
        "feature_state.update",
        "segment_override.create",
        "identity_override.create",
        "feature.update",
        "feature.archive",
        "feature.unarchive",
        "segment.update",
        "environment.update",
        "environment.clone",
        "environment_key.rotate",
        "environment_key.view",
        "service_account.create",
        "organisation.update",
        "invite.accept",
    ] {
        assert!(
            rows.iter()
                .any(|(a, k)| a == action && (k == "user" || k == "system")),
            "missing audit for {action}"
        );
    }
    // Every event of a write has a before or after snapshot.
    let empty: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_event WHERE before IS NULL AND after IS NULL",
    )
    .fetch_one(&app.pool)
    .await
    .unwrap();
    assert_eq!(empty, 0);
    // The log is append-only.
    assert!(
        sqlx::query("DELETE FROM audit_event")
            .execute(&app.pool)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn rbac_matrix() {
    let app = App::new("rbac").await;
    let owner = app.owner().await;
    app.seed(&owner).await;
    let toggler = app
        .agent(
            &owner,
            "release-agent",
            "member",
            &[("site", None, "toggler")],
            "toggler",
            "write",
            json!(["site"]),
        )
        .await;
    let viewer = app
        .agent(
            &owner,
            "qa-reporter",
            "viewer",
            &[],
            "viewer",
            "read",
            json!(["site"]),
        )
        .await;
    let editor = app
        .agent(
            &owner,
            "flag-janitor",
            "member",
            &[("site", None, "editor"), ("site", Some("prod"), "viewer")],
            "editor",
            "write",
            json!(["site"]),
        )
        .await;
    let env_editor = app
        .agent(
            &owner,
            "dev-only",
            "member",
            &[("site", Some("dev"), "editor")],
            "editor",
            "write",
            json!(["site"]),
        )
        .await;
    let st = |e: &str| format!("/projects/site/features/checkout_ab/states/{e}");
    let new_feature = json!({ "name": "brand_new", "value_kind": "boolean_only" });
    let new_segment = json!({ "name": "brand-z", "rules": { "type": "ALL", "conditions": [{ "trait": "brand", "operator": "EQUAL", "value": "z" }] } });

    // (who, method, path, body, if-match, expected status)
    let cases: Vec<(
        &str,
        &Cred,
        Method,
        String,
        Option<Value>,
        Option<&str>,
        u16,
    )> = vec![
        (
            "toggler can toggle prod with comment",
            &toggler,
            Method::PATCH,
            st("prod"),
            Some(json!({ "enabled": true, "comment": "release 42" })),
            Some("\"1\""),
            200,
        ),
        (
            "toggler cannot create a feature",
            &toggler,
            Method::POST,
            "/projects/site/features".into(),
            Some(new_feature.clone()),
            None,
            403,
        ),
        (
            "toggler cannot create a segment",
            &toggler,
            Method::POST,
            "/projects/site/segments".into(),
            Some(new_segment.clone()),
            None,
            403,
        ),
        (
            "toggler cannot set segment overrides",
            &toggler,
            Method::PUT,
            format!("{}/segment-overrides/brand-a", st("prod")),
            Some(json!({ "enabled": true, "comment": "x x x" })),
            None,
            403,
        ),
        (
            "toggler sets identity overrides",
            &toggler,
            Method::PUT,
            format!("{}/identity-overrides/user%3A1", st("dev")),
            Some(json!({ "enabled": true, "value": 100 })),
            None,
            201,
        ),
        (
            "toggler sees client keys",
            &toggler,
            Method::GET,
            "/projects/site/environments/dev/keys".into(),
            None,
            None,
            200,
        ),
        (
            "toggler cannot rotate server keys",
            &toggler,
            Method::POST,
            "/projects/site/environments/dev/keys/server/rotate".into(),
            Some(json!({})),
            None,
            403,
        ),
        (
            "viewer reads the matrix",
            &viewer,
            Method::GET,
            "/projects/site/matrix".into(),
            None,
            None,
            200,
        ),
        (
            "viewer cannot toggle",
            &viewer,
            Method::PATCH,
            st("dev"),
            Some(json!({ "enabled": false })),
            Some("\"2\""),
            403,
        ),
        (
            "viewer cannot see keys",
            &viewer,
            Method::GET,
            "/projects/site/environments/dev/keys".into(),
            None,
            None,
            403,
        ),
        (
            "viewer cannot manage the server key",
            &viewer,
            Method::POST,
            "/projects/site/environments/prod/keys/server/rotate".into(),
            Some(json!({})),
            None,
            403,
        ),
        (
            "viewer can evaluate",
            &viewer,
            Method::POST,
            "/evaluate".into(),
            Some(json!({ "project": "site", "environment": "prod", "identifier": "user:1" })),
            None,
            200,
        ),
        (
            "editor creates features",
            &editor,
            Method::POST,
            "/projects/site/features".into(),
            Some(new_feature.clone()),
            None,
            201,
        ),
        (
            "editor creates segments",
            &editor,
            Method::POST,
            "/projects/site/segments".into(),
            Some(new_segment.clone()),
            None,
            201,
        ),
        (
            "editor is viewer on prod",
            &editor,
            Method::PATCH,
            st("prod"),
            Some(json!({ "enabled": false, "comment": "nope nope" })),
            Some("\"2\""),
            403,
        ),
        (
            "editor cannot delete features",
            &editor,
            Method::DELETE,
            "/projects/site/features/brand_new".into(),
            None,
            Some("\"1\""),
            403,
        ),
        (
            "editor cannot manage environments",
            &editor,
            Method::POST,
            "/projects/site/environments".into(),
            Some(json!({ "slug": "x", "name": "X" })),
            None,
            403,
        ),
        (
            "editor on dev only cannot create features",
            &env_editor,
            Method::POST,
            "/projects/site/features".into(),
            Some(json!({ "name": "other_one", "value_kind": "int" })),
            None,
            403,
        ),
        (
            "editor on dev only edits dev overrides",
            &env_editor,
            Method::PUT,
            format!("{}/segment-overrides/brand-a", st("dev")),
            Some(json!({ "enabled": true, "value": 10 })),
            None,
            201,
        ),
        (
            "tokens cannot mint tokens",
            &toggler,
            Method::POST,
            "/tokens".into(),
            Some(
                json!({ "name": "x", "kind": "personal", "expires_at": "2030-01-01T00:00:00Z", "scope": { "access": "read", "max_role": "viewer" } }),
            ),
            None,
            403,
        ),
        (
            "tokens cannot read members",
            &toggler,
            Method::GET,
            "/members".into(),
            None,
            None,
            403,
        ),
        (
            "unknown project is 404",
            &toggler,
            Method::GET,
            "/projects/nope".into(),
            None,
            None,
            404,
        ),
    ];
    let mut failures = Vec::new();
    for (name, who, method, path, body, im, want) in cases {
        let h: Vec<(&str, &str)> = im.map(|v| vec![("if-match", v)]).unwrap_or_default();
        let r = app.call(method, &path, who, body, &h).await;
        if r.status.as_u16() != want {
            failures.push(format!("{name}: want {want}, got {} {}", r.status, r.body));
        }
    }
    assert!(
        failures.is_empty(),
        "RBAC failures:\n{}",
        failures.join("\n")
    );

    // Viewers never see server-key metadata; the matrix tells the UI what each env allows.
    let m = app.get("/projects/site/matrix", &viewer).await;
    assert_eq!(m.body["environments"][0]["role"], "viewer");
    // Demoting the owner of a token narrows the token at once.
    let sa: i64 = sqlx::query_scalar("SELECT id FROM app_user WHERE name = 'release-agent'")
        .fetch_one(&app.pool)
        .await
        .unwrap();
    app.delete(&format!("/projects/site/role-bindings/{sa}"), &owner, None)
        .await
        .ok(204);
    let r = app
        .patch(
            &st("dev"),
            &toggler,
            json!({ "enabled": false }),
            Some("\"2\""),
        )
        .await;
    r.ok(403);
}

#[tokio::test]
async fn token_scope_ceiling_and_revocation() {
    let app = App::new("tokens").await;
    let owner = app.owner().await;
    app.seed(&owner).await;
    let sa = app
        .post(
            "/service-accounts",
            &owner,
            json!({ "name": "weak", "org_role": "member" }),
        )
        .await
        .ok(201)["id"]
        .as_i64()
        .unwrap();
    let exp = (chrono::Utc::now() + chrono::Duration::days(10)).to_rfc3339();
    // The service account is only a viewer: a toggler token is capped at use time.
    let r = app
        .post(
            "/tokens",
            &owner,
            json!({ "name": "capped", "kind": "service", "owner_user_id": sa, "expires_at": exp,
        "scope": { "access": "write", "max_role": "toggler", "projects": ["site"] } }),
        )
        .await;
    let capped = Cred::Token(r.ok(201)["token"].as_str().unwrap().to_owned());
    app.patch(
        "/projects/site/features/checkout_ab/states/dev",
        &capped,
        json!({ "enabled": false }),
        Some("\"1\""),
    )
    .await
    .ok(403);
    assert_eq!(
        app.get("/me/permissions?project=site", &capped)
            .await
            .ok(200)["projects"]["site"]["role"],
        "viewer"
    );
    // Expiry is required and bounded.
    let r = app.post("/tokens", &owner, json!({ "name": "forever", "kind": "service", "owner_user_id": sa, "expires_at": "2099-01-01T00:00:00Z",
        "scope": { "access": "read", "max_role": "viewer", "projects": ["site"] } })).await;
    r.ok(422);
    let r = app
        .post(
            "/tokens",
            &owner,
            json!({ "name": "ok", "kind": "service", "owner_user_id": sa, "expires_at": exp,
        "scope": { "access": "read", "max_role": "viewer", "projects": ["site"] } }),
        )
        .await;
    let tok = r.ok(201)["token"].as_str().unwrap().to_owned();
    let id = r.body["id"].as_i64().unwrap();
    assert!(tok.starts_with("vx_t_"));
    let t = Cred::Token(tok);
    let me = app.get("/me/permissions", &t).await;
    assert_eq!(
        me.ok(200)["projects"]["site"]["environments"]["prod"]["role"],
        "viewer"
    );
    app.delete(&format!("/tokens/{id}"), &owner, None)
        .await
        .ok(204);
    app.get("/me", &t).await.ok(401);
    // Disabling the owner kills its tokens.
    let r = app
        .post(
            "/tokens",
            &owner,
            json!({ "name": "ok2", "kind": "service", "owner_user_id": sa, "expires_at": exp,
        "scope": { "access": "read", "max_role": "viewer", "projects": ["site"] } }),
        )
        .await;
    let t2 = Cred::Token(r.ok(201)["token"].as_str().unwrap().to_owned());
    let v = app.get(&format!("/members/{sa}"), &owner).await;
    v.ok(404); // service accounts are not members
    let sa_list = app.get("/service-accounts", &owner).await;
    let ver = sa_list.ok(200)["items"][0]["version"].as_i64().unwrap();
    app.patch(
        &format!("/service-accounts/{sa}"),
        &owner,
        json!({ "disabled": true }),
        Some(&format!("\"{ver}\"")),
    )
    .await
    .ok(200);
    app.get("/me", &t2).await.ok(401);
}

#[tokio::test]
async fn atomic_changes_and_group_revert() {
    let app = App::new("changes").await;
    let owner = app.owner().await;
    app.seed(&owner).await;
    app.post(
        "/projects",
        &owner,
        json!({ "slug": "admin", "name": "Admin" }),
    )
    .await
    .ok(201);
    app.post(
        "/projects/admin/environments",
        &owner,
        json!({ "slug": "production", "name": "Production", "protected": true }),
    )
    .await
    .ok(201);

    let create = json!({ "comment": "launch credit exchange", "ops": [
        { "op": "create_feature", "project": "site", "name": "wallet_credit_exchange", "value_kind": "boolean_only" },
        { "op": "create_feature", "project": "admin", "name": "wallet_credit_exchange", "value_kind": "boolean_only" },
        { "op": "set_state", "project": "site", "feature": "wallet_credit_exchange", "environment": "prod", "enabled": true, "expected_version": 1 },
        { "op": "set_state", "project": "admin", "feature": "wallet_credit_exchange", "environment": "production", "enabled": true, "expected_version": 1 }
    ] });
    // dry run changes nothing
    let mut dry = create.clone();
    dry["dry_run"] = json!(true);
    assert_eq!(
        app.post("/changes", &owner, dry).await.ok(200)["applied"],
        false
    );
    app.get("/projects/site/features/wallet_credit_exchange", &owner)
        .await
        .ok(404);

    // A failing op rolls back everything.
    let mut bad = create.clone();
    bad["ops"][3]["expected_version"] = json!(9);
    let r = app.post("/changes", &owner, bad).await;
    assert_eq!(
        (r.status.as_u16(), r.body["op_index"].as_i64()),
        (412, Some(3))
    );
    app.get("/projects/site/features/wallet_credit_exchange", &owner)
        .await
        .ok(404);

    let r = app.post("/changes", &owner, create).await;
    let group = r.ok(200)["group_id"].as_str().unwrap().to_owned();
    assert!(r.body["revisions"]["site/prod"].as_i64().unwrap() > 1);
    assert_eq!(
        app.get(
            "/projects/admin/features/wallet_credit_exchange/states/production",
            &owner
        )
        .await
        .ok(200)["enabled"],
        true
    );
    let events = app.get(&format!("/audit?group_id={group}"), &owner).await;
    assert_eq!(events.ok(200)["items"].as_array().unwrap().len(), 4);

    // Undo the whole group: both states go back off (feature creation is not reverted).
    app.post(
        &format!("/audit/groups/{group}/revert"),
        &owner,
        json!({ "comment": "undo launch" }),
    )
    .await
    .ok(409);
    let ids: Vec<i64> = sqlx::query_scalar("SELECT id FROM audit_event WHERE xact_id::text = $1 AND action = 'feature_state.update' ORDER BY id")
        .bind(&group).fetch_all(&app.pool).await.unwrap();
    for id in ids {
        app.post(
            &format!("/audit/{id}/revert"),
            &owner,
            json!({ "comment": "undo launch" }),
        )
        .await
        .ok(200);
    }
    assert_eq!(
        app.get(
            "/projects/site/features/wallet_credit_exchange/states/prod",
            &owner
        )
        .await
        .ok(200)["enabled"],
        false
    );
}

#[tokio::test]
async fn four_eyes_change_requests() {
    let app = App::new("cr").await;
    let owner = app.owner().await;
    app.seed(&owner).await;
    app.patch(
        "/projects/site/environments/prod",
        &owner,
        json!({ "approval_required": true }),
        Some("\"1\""),
    )
    .await
    .ok(200);
    let path = "/projects/site/features/checkout_ab/states/prod";
    let r = app
        .patch(
            path,
            &owner,
            json!({ "enabled": true, "comment": "direct" }),
            Some("\"1\""),
        )
        .await;
    assert_eq!(r.kind(), "approval-required");

    let alex = app
        .person(
            &owner,
            "alex@example.com",
            "member",
            json!([{ "project": "site", "role": "toggler" }]),
        )
        .await;
    let robin = app
        .person(&owner, "robin@example.com", "admin", json!([]))
        .await;
    let cr = app.post("/change-requests", &alex, json!({ "title": "Ramp checkout", "comment": "ramp to 10%", "ops": [
        { "op": "set_state", "project": "site", "feature": "checkout_ab", "environment": "prod", "enabled": true, "value": 10, "expected_version": 1 }] })).await;
    let id = cr.ok(201)["id"].as_i64().unwrap();
    assert_eq!(cr.body["status"], "open");
    // Toggler cannot approve; the author cannot approve; another admin can.
    app.post(&format!("/change-requests/{id}/approve"), &alex, json!({}))
        .await
        .ok(403);
    app.post(
        &format!("/change-requests/{id}/approve"),
        &robin,
        json!({ "comment": "lgtm" }),
    )
    .await
    .ok(200);
    let applied = app
        .post(&format!("/change-requests/{id}/apply"), &alex, json!({}))
        .await;
    applied.ok(200);
    let st = app.get(path, &owner).await;
    assert_eq!(
        (st.ok(200)["enabled"].clone(), st.body["value"].clone()),
        (json!(true), json!(10))
    );
    let ev: (Option<i64>,) = sqlx::query_as("SELECT change_request_id FROM audit_event WHERE action = 'feature_state.update' ORDER BY id DESC LIMIT 1").fetch_one(&app.pool).await.unwrap();
    assert_eq!(ev.0, Some(id));
}

#[tokio::test]
async fn evaluate_with_reasons_and_segment_tests() {
    let app = App::new("eval").await;
    let owner = app.owner().await;
    app.seed(&owner).await;
    let s = "/projects/site/features/checkout_ab/states/dev";
    app.put(
        &format!("{s}/segment-overrides/brand-a"),
        &owner,
        json!({ "enabled": true, "value": 80 }),
        None,
    )
    .await
    .ok(201);
    let exp = (chrono::Utc::now() + chrono::Duration::days(3)).to_rfc3339();
    app.put(
        &format!("{s}/identity-overrides/user%3A42"),
        &owner,
        json!({ "enabled": true, "value": 100, "comment": "QA: force B", "expires_at": exp }),
        None,
    )
    .await
    .ok(201);

    let ev = |id: &str, brand: &str| json!({ "project": "site", "environment": "dev", "identifier": id, "traits": { "brand": brand }, "explain": true });
    let r = app.post("/evaluate", &owner, ev("user:42", "a")).await;
    let f = &r.ok(200)["flags"][0];
    assert_eq!(
        (f["value"].clone(), f["reason"]["kind"].clone()),
        (json!(100), json!("identity_override"))
    );
    assert_eq!(f["reason"]["comment"], "QA: force B");
    assert_eq!(r.body["wire"]["identifier"], "user:42");
    let r = app.post("/evaluate", &owner, ev("user:7", "a")).await;
    let f = &r.ok(200)["flags"][0];
    assert_eq!(
        (f["value"].clone(), f["reason"]["segment"].clone()),
        (json!(80), json!("brand-a"))
    );
    assert_eq!(r.body["segments"][0]["matches"], true);
    let r = app.post("/evaluate", &owner, ev("user:7", "b")).await;
    assert_eq!(r.ok(200)["flags"][0]["reason"]["kind"], "default");
    assert_eq!(r.body["flags"][0]["value"], 50);

    let t = app
        .post(
            "/projects/site/segments/brand-a/test",
            &owner,
            json!({ "identifier": "user:1", "traits": { "brand": "a" } }),
        )
        .await;
    assert_eq!(t.ok(200)["matches"], true);
    assert_eq!(
        t.body["trace"]["children"][0]["conditions"][0]["actual"],
        "a"
    );
    let d = app.post("/projects/site/segment-test", &owner, json!({ "rules": { "type": "ALL", "conditions": [{ "trait": "v", "operator": "GTE", "value": "2.0.0", "compare_as": "semver" }] }, "traits": { "v": "2.1.0" } })).await;
    assert_eq!(d.ok(200)["matches"], true);
    let bad = app.post("/projects/site/segments", &owner, json!({ "name": "bad", "rules": { "type": "ALL", "conditions": [{ "trait": "x", "operator": "REGEX", "value": "(" }] } })).await;
    assert_eq!(bad.kind(), "validation-failed");

    // flagsmith format = what the runtime serves on GET /flags/
    let fs = app
        .get(
            "/projects/site/environments/dev/states?format=flagsmith",
            &owner,
        )
        .await;
    assert_eq!(fs.ok(200)[0]["feature"]["name"], "checkout_ab");
    assert_eq!(fs.body[0]["feature_state_value"], 50);
}

#[tokio::test]
async fn segment_edit_reaching_restricted_env_is_refused() {
    let app = App::new("segreach").await;
    let owner = app.owner().await;
    app.seed(&owner).await;
    app.put(
        "/projects/site/features/checkout_ab/states/prod/segment-overrides/brand-a",
        &owner,
        json!({ "enabled": true, "value": 1, "comment": "brand a gets 1%" }),
        None,
    )
    .await
    .ok(201);
    let alex = app.person(&owner, "alex@example.com", "member", json!([{ "project": "site", "role": "editor" }, { "project": "site", "environment": "prod", "role": "viewer" }])).await;
    let r = app.patch("/projects/site/segments/brand-a", &alex, json!({ "rules": { "type": "ALL", "conditions": [{ "trait": "brand", "operator": "EQUAL", "value": "b" }] } }), Some("\"1\"")).await;
    assert_eq!(r.ok(403)["reason"], "segment_in_use_in_restricted_env");
    // The owner may, with a comment (prod is protected).
    let r = app.patch("/projects/site/segments/brand-a", &owner, json!({ "rules": { "type": "ALL", "conditions": [{ "trait": "brand", "operator": "EQUAL", "value": "b" }] } }), Some("\"1\"")).await;
    assert_eq!(r.kind(), "comment-required");
    // A used segment cannot be deleted without cascade.
    app.delete("/projects/site/segments/brand-a", &owner, Some("\"1\""))
        .await
        .ok(409);
}

#[tokio::test]
async fn feature_lifecycle_and_value_kind_changes() {
    let app = App::new("lifecycle").await;
    let owner = app.owner().await;
    app.seed(&owner).await;
    let f = "/projects/site/features/checkout_ab";
    let r = app
        .post(
            "/projects/site/features",
            &owner,
            json!({ "name": "account_page_enabled.", "value_kind": "boolean_only" }),
        )
        .await;
    assert_eq!(
        (r.kind(), r.body["suggestion"].clone()),
        ("invalid-name", json!("account_page_enabled"))
    );
    app.post(
        "/projects/site/features",
        &owner,
        json!({ "name": "checkout_ab", "value_kind": "int" }),
    )
    .await
    .ok(409);
    // int -> string is refused while int values exist
    let r = app
        .patch(f, &owner, json!({ "value_kind": "string" }), Some("\"1\""))
        .await;
    assert_eq!(r.kind(), "value-invalid");
    app.patch(f, &owner, json!({ "value_kind": "int" }), Some("\"1\""))
        .await
        .ok(200);
    // Delete only after archiving for archive_min_days.
    app.delete(f, &owner, Some("\"2\"")).await.ok(409);
    app.call(
        Method::POST,
        &format!("{f}/archive"),
        &owner,
        Some(json!({})),
        &[("if-match", "\"2\"")],
    )
    .await
    .ok(200);
    app.patch(
        &format!("{f}/states/dev"),
        &owner,
        json!({ "enabled": false }),
        Some("\"2\""),
    )
    .await
    .ok(409);
    let r = app.delete(f, &owner, Some("\"3\"")).await;
    assert!(r.ok(409)["deletable_after"].is_string());
    sqlx::query("UPDATE feature SET archived_at = now() - interval '31 days'")
        .execute(&app.pool)
        .await
        .unwrap();
    let r = app.delete(f, &owner, Some("\"3\"")).await;
    assert_eq!(r.kind(), "comment-required");
    app.call(
        Method::DELETE,
        f,
        &owner,
        Some(json!({ "comment": "cleanup done" })),
        &[("if-match", "\"3\"")],
    )
    .await
    .ok(204);
    assert_eq!(app.audit_count("feature.delete").await, 1);
}

#[tokio::test]
async fn export_import_roundtrip() {
    let app = App::new("export").await;
    let owner = app.owner().await;
    app.seed(&owner).await;
    app.put(
        "/projects/site/features/checkout_ab/states/dev/segment-overrides/brand-a",
        &owner,
        json!({ "enabled": true, "value": 70 }),
        None,
    )
    .await
    .ok(201);
    let doc = app
        .get("/projects/site/export", &owner)
        .await
        .ok(200)
        .clone();
    assert_eq!(doc["format"], "vexil.project/v1");
    let mut copy = doc.clone();
    copy["project"]["slug"] = json!("site-copy");
    let r = app.post("/project-imports", &owner, copy).await;
    assert_eq!(r.ok(201)["created"]["features"], 1);
    let st = app
        .get(
            "/projects/site-copy/features/checkout_ab/states/dev",
            &owner,
        )
        .await;
    assert_eq!(st.ok(200)["value"], 50);
    assert_eq!(st.body["segment_overrides"][0]["value"], 70);
    // A merge import of the same document changes nothing harmful.
    let r = app
        .post(
            "/projects/site/import",
            &owner,
            json!({ "mode": "merge", "document": doc, "dry_run": true }),
        )
        .await;
    assert_eq!(r.ok(200)["dry_run"], true);
}

#[tokio::test]
async fn members_invites_bindings_and_org() {
    let app = App::new("members").await;
    let owner = app.owner().await;
    app.seed(&owner).await;
    let alex = app
        .person(
            &owner,
            "alex@example.com",
            "member",
            json!([{ "project": "site", "role": "editor" }]),
        )
        .await;
    let perms = app.get("/me/permissions?project=site", &alex).await;
    assert_eq!(perms.ok(200)["projects"]["site"]["role"], "editor");
    assert!(
        perms.body["projects"]["site"]["project"]
            .as_array()
            .unwrap()
            .contains(&json!("feature.create"))
    );
    // members cannot invite; admins cannot grant owner
    app.post("/invites", &alex, json!({ "org_role": "member" }))
        .await
        .ok(403);
    let robin = app
        .person(&owner, "robin@example.com", "admin", json!([]))
        .await;
    let alex_id = app.get("/me", &alex).await.body["user"]["id"]
        .as_i64()
        .unwrap();
    let m = app.get(&format!("/members/{alex_id}"), &robin).await;
    let v = m.etag();
    app.patch(
        &format!("/members/{alex_id}"),
        &robin,
        json!({ "org_role": "owner" }),
        Some(&v),
    )
    .await
    .ok(403);
    // the last owner cannot be demoted
    let owner_id = app.get("/me", &owner).await.body["user"]["id"]
        .as_i64()
        .unwrap();
    let v = app
        .get(&format!("/members/{owner_id}"), &owner)
        .await
        .etag();
    app.patch(
        &format!("/members/{owner_id}"),
        &owner,
        json!({ "org_role": "admin" }),
        Some(&v),
    )
    .await
    .ok(409);
    // disabling a member ends their sessions
    let v = app.get(&format!("/members/{alex_id}"), &owner).await.etag();
    app.patch(
        &format!("/members/{alex_id}"),
        &owner,
        json!({ "disabled": true }),
        Some(&v),
    )
    .await
    .ok(200);
    app.get("/me", &alex).await.ok(401);
    // org settings: owner only
    app.patch(
        "/org",
        &robin,
        json!({ "require_2fa": true }),
        Some("\"1\""),
    )
    .await
    .ok(403);
    assert_eq!(
        app.get("/org", &robin).await.ok(200)["lockout_threshold"],
        5
    );
}

#[tokio::test]
async fn openapi_contract_routes_exist() {
    let app = App::new("openapi").await;
    let owner = app.owner().await;
    let spec = vexil_admin::openapi_json();
    let _typed = vexil_admin::openapi();
    let docs = app.get("/admin/docs", &owner).await;
    docs.ok(200);
    let served = app.get("/admin/openapi.json", &owner).await;
    assert_eq!(served.ok(200)["openapi"], spec["openapi"]);
    let mut missing = Vec::new();
    for (path, item) in spec["paths"].as_object().unwrap() {
        for m in ["get", "post", "put", "patch", "delete"] {
            if item.get(m).is_none() {
                continue;
            }
            let concrete = path
                .replace("{provider}", "nope")
                .replace("{token}", "nope")
                .replace("{group_id}", "1")
                .split('/')
                .map(|seg| if seg.starts_with('{') { "1" } else { seg })
                .collect::<Vec<_>>()
                .join("/");
            let method = Method::from_bytes(m.to_uppercase().as_bytes()).unwrap();
            let r = app
                .call(method, &concrete, &owner, Some(json!({})), &[])
                .await;
            if r.status.as_u16() == 405 || r.body["detail"] == "route not found" {
                missing.push(format!("{} {path}", m.to_uppercase()));
            }
        }
    }
    assert!(
        missing.is_empty(),
        "routes in openapi/admin.yaml without a handler: {missing:?}"
    );
}

/// The Flagsmith importer pre-creates passwordless users plus invites (64 hex chars, SHA-256 of
/// the token string). Accepting such an invite must keep the user's id and role.
#[tokio::test]
async fn importer_invite_links_existing_user() {
    use sha2::{Digest, Sha256};
    let app = App::new("importinv").await;
    let _owner = app.owner().await;
    let id: i64 = sqlx::query_scalar("INSERT INTO app_user (kind, email, name, org_role) VALUES ('human', 'dev@example.com', 'Dev One', 'member') RETURNING id")
        .fetch_one(&app.pool).await.unwrap();
    let token = format!("{}{}", "a1".repeat(16), "b2".repeat(16));
    sqlx::query("INSERT INTO invite (token_hash, email, org_role, expires_at) VALUES ($1, 'dev@example.com', 'member', now() + interval '1 day')")
        .bind(Sha256::digest(token.as_bytes()).to_vec()).execute(&app.pool).await.unwrap();
    let r = app
        .post(
            &format!("/invites/{token}/accept"),
            &Cred::None,
            json!({ "password": "correct horse battery staple" }),
        )
        .await;
    assert_eq!(r.ok(200)["me"]["user"]["id"], id);
    assert_eq!(r.body["me"]["user"]["name"], "Dev One");
    let users: i64 =
        sqlx::query_scalar("SELECT count(*) FROM app_user WHERE email = 'dev@example.com'")
            .fetch_one(&app.pool)
            .await
            .unwrap();
    assert_eq!(users, 1);
    // A second accept of the same invite fails; a user with a password cannot be taken over.
    app.post(
        &format!("/invites/{token}/accept"),
        &Cred::None,
        json!({ "password": "another long password" }),
    )
    .await
    .ok(404);
    app.login("dev@example.com", "correct horse battery staple")
        .await
        .ok(200);
}

/// `vexil token create-service --max-role admin` (org write) can seed projects; library
/// export/import used by `vexil export` / `vexil import-json`.
#[tokio::test]
async fn cli_service_token_and_library_export_import() {
    use vexil_admin::tokens::{Access, OrgScope, Role, TokenScope};
    let app = App::new("cli").await;
    let scope = TokenScope {
        access: Access::Write,
        max_role: Role::Admin,
        project_ids: None,
        environment_ids: None,
        org: OrgScope::Write,
    };
    let tok = Cred::Token(
        vexil_admin::create_service_token(&app.pool, "contract-seed", Role::Admin, scope)
            .await
            .unwrap(),
    );
    app.seed(&tok).await;
    app.get("/members", &tok).await.ok(200);
    app.post("/invites", &tok, json!({ "org_role": "member" }))
        .await
        .ok(403);
    let role: String =
        sqlx::query_scalar("SELECT org_role FROM app_user WHERE name = 'contract-seed'")
            .fetch_one(&app.pool)
            .await
            .unwrap();
    assert_eq!(role, "admin");
    // A viewer-level CLI token cannot create projects even with org write.
    let weak = TokenScope {
        access: Access::Write,
        max_role: Role::Viewer,
        project_ids: None,
        environment_ids: None,
        org: OrgScope::Write,
    };
    let weak = Cred::Token(
        vexil_admin::create_service_token(&app.pool, "weak", Role::Viewer, weak)
            .await
            .unwrap(),
    );
    app.post(
        "/projects",
        &weak,
        json!({ "slug": "nope", "name": "Nope" }),
    )
    .await
    .ok(403);

    let mut doc = vexil_admin::export_project(&app.pool, "site")
        .await
        .unwrap();
    assert!(doc["environments"][0]["client_key"].is_string());
    doc["project"]["slug"] = json!("site-two");
    for e in doc["environments"].as_array_mut().unwrap() {
        e.as_object_mut().unwrap().remove("client_key");
    }
    let rep = vexil_admin::import_project(&app.pool, &doc, "merge")
        .await
        .unwrap();
    assert_eq!(rep["created"]["features"], 1);
    let rep = vexil_admin::import_project(&app.pool, &doc, "replace")
        .await
        .unwrap();
    assert_eq!(rep["deleted"]["features"], 0);
    assert_eq!(
        app.get("/projects/site-two/features/checkout_ab/states/dev", &tok)
            .await
            .ok(200)["value"],
        50
    );
    assert!(app.audit_count("project.import").await >= 2);
}
