//! Runs the real `vexil` binary: `migrate`, `serve` (runtime and, with the admin feature, all),
//! probes, metrics and graceful shutdown on SIGTERM.

use std::net::TcpListener;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_vexil");

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

struct Server {
    child: Child,
    runtime: String,
    admin: String,
    metrics: String,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn base_cmd(db_url: &str) -> Command {
    let mut c = Command::new(BIN);
    c.env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("VEXIL_DATABASE_URL", db_url)
        .env("VEXIL_RUNTIME_DATABASE_URL", db_url)
        .env("VEXIL_LOG_FORMAT", "pretty")
        .env("RUST_LOG", "warn");
    c
}

fn start(db_url: &str, mode: &str) -> Server {
    let (rt, ad, me) = (free_port(), free_port(), free_port());
    let child = base_cmd(db_url)
        .args(["serve", "--mode", mode])
        .env("VEXIL_RUNTIME_LISTEN", format!("127.0.0.1:{rt}"))
        .env("VEXIL_ADMIN_LISTEN", format!("127.0.0.1:{ad}"))
        .env("VEXIL_METRICS_LISTEN", format!("127.0.0.1:{me}"))
        .env("VEXIL_PUBLIC_ADMIN_URL", format!("http://127.0.0.1:{ad}"))
        .env(
            "VEXIL_SECRET_KEY",
            "test-only-secret-key-0123456789abcdef0123",
        )
        .env("VEXIL_SNAPSHOT_POLL_INTERVAL", "200ms")
        .env("VEXIL_READY_DRAIN_DELAY", "100ms")
        .env("VEXIL_SHUTDOWN_GRACE", "2s")
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("spawn vexil");
    Server {
        child,
        runtime: format!("http://127.0.0.1:{rt}"),
        admin: format!("http://127.0.0.1:{ad}"),
        metrics: format!("http://127.0.0.1:{me}"),
    }
}

async fn wait_ok(url: &str) -> reqwest::Response {
    let client = reqwest::Client::new();
    let start = Instant::now();
    loop {
        if let Ok(r) = client.get(url).send().await
            && r.status().is_success()
        {
            return r;
        }
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "{url} never became ready"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn seed(pool: &sqlx::PgPool) {
    sqlx::raw_sql(
        r#"INSERT INTO project (id, slug, name) VALUES (1, 'site', 'Site');
           INSERT INTO environment (id, project_id, slug, name, client_key) VALUES (1, 1, 'prod', 'Production', 'client_key_prod_00');
           INSERT INTO feature (id, project_id, name, value_kind) VALUES (101, 1, 'checkout_ab', 'percent');
           INSERT INTO feature_state (id, project_id, feature_id, environment_id, enabled, value) VALUES (1, 1, 101, 1, true, '30');"#,
    )
    .execute(pool)
    .await
    .unwrap();
}

#[tokio::test]
async fn migrate_serve_runtime_and_shut_down() {
    let (pool, guard) = vexil_store::testdb::fresh_for("bin").await.unwrap();
    let out = base_cmd(&guard.url).arg("migrate").output().unwrap();
    assert!(
        out.status.success(),
        "migrate: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    seed(&pool).await;

    let mut s = start(&guard.url, "runtime");
    let ready: serde_json::Value = wait_ok(&format!("{}/ready", s.runtime))
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(ready["environments"], 1);

    let client = reqwest::Client::new();
    let flags: serde_json::Value = client
        .get(format!("{}/api/v1/flags/", s.runtime))
        .header("X-Environment-Key", "client_key_prod_00")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(flags[0]["feature_state_value"], 30);

    // Change propagates to the running process.
    sqlx::query("UPDATE feature_state SET value = '60' WHERE id = 1")
        .execute(&pool)
        .await
        .unwrap();
    let start = Instant::now();
    loop {
        let v: serde_json::Value = client
            .post(format!("{}/api/v1/identities/", s.runtime))
            .header("X-Environment-Key", "client_key_prod_00")
            .json(&serde_json::json!({"identifier": "user:1", "traits": [{"trait_key": "brand", "trait_value": "a"}]}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if v["flags"][0]["feature_state_value"] == 60 {
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "change not propagated"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let metrics = wait_ok(&format!("{}/metrics", s.metrics))
        .await
        .text()
        .await
        .unwrap();
    assert!(
        metrics.contains("vexil_runtime_flag_evaluations_total"),
        "{metrics}"
    );
    assert!(metrics.contains("environment=\"site/prod\""));
    assert!(metrics.contains("vexil_http_request_duration_seconds_bucket"));
    assert!(
        !metrics.contains("user:1"),
        "identifiers never become labels"
    );

    // SIGTERM → drain → exit 0.
    let pid = s.child.id().to_string();
    assert!(
        Command::new("kill")
            .args(["-TERM", &pid])
            .status()
            .unwrap()
            .success()
    );
    let start = Instant::now();
    let status = loop {
        if let Some(st) = s.child.try_wait().unwrap() {
            break st;
        }
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "did not exit after SIGTERM"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert!(status.success(), "exit status {status}");
    let _ = &s.admin;
}

#[cfg(feature = "admin")]
#[tokio::test]
async fn serve_all_has_admin_probes_ui_and_token_cli() {
    let (pool, guard) = vexil_store::testdb::fresh_for("bin_all").await.unwrap();
    seed(&pool).await;
    let out = base_cmd(&guard.url)
        .args([
            "token",
            "create-service",
            "--name",
            "ci",
            "--max-role",
            "admin",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "token: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let token = String::from_utf8(out.stdout).unwrap();
    assert!(
        token.trim().starts_with("vx_t_"),
        "stdout is only the token: {token:?}"
    );
    assert_eq!(token.trim().lines().count(), 1);

    let s = start(&guard.url, "all");
    wait_ok(&format!("{}/ready", s.runtime)).await;
    let r: serde_json::Value = wait_ok(&format!("{}/ready", s.admin))
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(r["status"], "ready");
    wait_ok(&format!("{}/health", s.admin)).await;

    let client = reqwest::Client::new();
    // SPA fallback for a client-side route; API 404s stay JSON.
    let r = client
        .get(format!("{}/projects/site/flags", s.admin))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    assert!(
        r.headers()["content-type"]
            .to_str()
            .unwrap()
            .starts_with("text/html")
    );
    let r = client
        .get(format!("{}/admin/api/v1/does-not-exist", s.admin))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 404);
    let r = client
        .get(format!("{}/admin/openapi.json", s.admin))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);

    // The service token authenticates against the Admin API.
    let r = client
        .get(format!("{}/admin/api/v1/me", s.admin))
        .bearer_auth(token.trim())
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200, "{}", r.text().await.unwrap_or_default());
}
