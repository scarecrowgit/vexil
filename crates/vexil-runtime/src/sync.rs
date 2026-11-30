//! Keeping the snapshot in step with Postgres (D5, 01-architecture.md "Snapshot lifecycle").
//!
//! * startup: `load_all`, or the on-disk snapshot when the DB is unreachable;
//! * `LISTEN vexil_env_changed` → per-environment reloads, coalesced for `debounce`;
//! * a revision poll every `poll_interval` catches lost notifications and listener gaps;
//! * a 1 s ticker rebuilds documents whose identity overrides / previous key expired (no query).
//!
//! The runtime only reads: every query is a `SELECT` (or `LISTEN`).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use sqlx::postgres::PgListener;
use tokio::sync::mpsc;
use vexil_core::{EnvironmentData, EnvironmentDocument};
use vexil_store::snapshot::{self, Notification};

use crate::config::RuntimeConfig;
use crate::state::{SnapshotHandle, compile_all, log_compile_errors};

const SNAPSHOT_FILE: &str = "snapshot.json";

#[derive(Debug)]
enum Work {
    Env(i64),
    Deleted(i64),
    Full,
}

/// Loads the initial snapshot and starts the background sync tasks.
///
/// Never fails because the database is down: the handle then serves the on-disk snapshot (if
/// configured) or stays not-ready while the poller retries.
pub async fn start_sync(pool: PgPool, cfg: &RuntimeConfig) -> anyhow::Result<SnapshotHandle> {
    let handle = SnapshotHandle::new();
    let started = Instant::now();
    match snapshot::load_all(&pool).await {
        Ok(data) => {
            let n = data.len();
            handle.replace_all(compile_all(data)?);
            handle.mark_synced();
            metrics::counter!("vexil_snapshot_reloads_total", "result" => "ok", "trigger" => "startup").increment(1);
            tracing::info!(
                environments = n,
                elapsed_ms = started.elapsed().as_millis() as u64,
                "snapshot loaded"
            );
            if let Some(dir) = &cfg.snapshot_dir {
                save_to_disk(dir.clone(), &handle).await;
            }
        }
        Err(e) => {
            handle.set_db_up(false);
            metrics::counter!("vexil_snapshot_reloads_total", "result" => "error", "trigger" => "startup").increment(1);
            tracing::error!(error = %e, "initial snapshot load failed");
            if let Some(dir) = &cfg.snapshot_dir {
                match load_from_disk(dir).await {
                    Ok(Some((docs, age))) => {
                        let n = docs.len();
                        handle.replace_all(docs);
                        handle.mark_restored(age);
                        tracing::warn!(
                            environments = n,
                            age_s = age.as_secs(),
                            "serving the on-disk snapshot until the database is back"
                        );
                    }
                    Ok(None) => tracing::warn!(
                        "no on-disk snapshot; not ready until the database is reachable"
                    ),
                    Err(e) => tracing::error!(error = %e, "on-disk snapshot unreadable"),
                }
            }
        }
    }
    spawn_tasks(handle.clone(), pool, cfg.clone());
    Ok(handle)
}

fn spawn_tasks(handle: SnapshotHandle, pool: PgPool, cfg: RuntimeConfig) {
    let (tx, rx) = mpsc::unbounded_channel::<Work>();

    tokio::spawn(reloader(handle.clone(), pool.clone(), cfg.clone(), rx));

    if cfg.listen_notifications {
        tokio::spawn(listener(handle.clone(), pool.clone(), tx.clone()));
    }

    // Safety-net poll.
    let poll_tx = tx.clone();
    let interval = cfg.poll_interval.max(Duration::from_millis(100));
    tokio::spawn(async move {
        let mut t = tokio::time::interval(interval);
        t.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        t.tick().await;
        loop {
            t.tick().await;
            if poll_tx.send(Work::Full).is_err() {
                return;
            }
        }
    });

    // Expiry of identity overrides and previous client keys: in-memory rebuilds only.
    let exp = handle;
    let dir = cfg.snapshot_dir;
    tokio::spawn(async move {
        let mut t = tokio::time::interval(Duration::from_secs(1));
        loop {
            t.tick().await;
            let h = exp.clone();
            let n = tokio::task::spawn_blocking(move || h.recompile_expired(chrono::Utc::now()))
                .await
                .unwrap_or(0);
            if n > 0 {
                tracing::info!(environments = n, "rebuilt after override/key expiry");
                if let Some(d) = &dir {
                    save_to_disk(d.clone(), &exp).await;
                }
            }
        }
    });
}

async fn listener(handle: SnapshotHandle, pool: PgPool, tx: mpsc::UnboundedSender<Work>) {
    let mut backoff = Duration::from_millis(500);
    loop {
        let res: anyhow::Result<()> = async {
            let mut l = PgListener::connect_with(&pool).await?;
            l.listen(snapshot::CHANNEL).await?;
            handle.set_listener_connected(true);
            backoff = Duration::from_millis(500);
            tracing::info!(channel = snapshot::CHANNEL, "listening for changes");
            // Anything committed while we were not listening.
            let _ = tx.send(Work::Full);
            loop {
                let n = l.recv().await?;
                match snapshot::parse_notification(n.payload()) {
                    Some(Notification::Changed { env_id, revision }) => {
                        let cached = handle.load().revision_of(env_id);
                        if cached.is_none_or(|r| r < revision) {
                            let _ = tx.send(Work::Env(env_id));
                        }
                    }
                    Some(Notification::Deleted { env_id }) => {
                        let _ = tx.send(Work::Deleted(env_id));
                    }
                    None => tracing::warn!("ignoring malformed change notification"),
                }
            }
        }
        .await;
        handle.set_listener_connected(false);
        if let Err(e) = res {
            tracing::warn!(error = %e, retry_in_ms = backoff.as_millis() as u64, "change listener disconnected");
        }
        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(Duration::from_secs(30));
    }
}

async fn reloader(
    handle: SnapshotHandle,
    pool: PgPool,
    cfg: RuntimeConfig,
    mut rx: mpsc::UnboundedReceiver<Work>,
) {
    while let Some(first) = rx.recv().await {
        let mut envs = BTreeSet::new();
        let mut deleted = BTreeSet::new();
        let mut full = false;
        let mut add = |w: Work| match w {
            Work::Env(id) => {
                envs.insert(id);
            }
            Work::Deleted(id) => {
                deleted.insert(id);
            }
            Work::Full => full = true,
        };
        // A notification burst (one transaction touching many environments) arrives within
        // microseconds; wait a little so it becomes one batch.
        let is_notification = !matches!(first, Work::Full);
        add(first);
        if is_notification && !cfg.debounce.is_zero() {
            tokio::time::sleep(cfg.debounce).await;
        }
        while let Ok(w) = rx.try_recv() {
            add(w);
        }

        let mut changed = false;
        for id in &deleted {
            envs.remove(id);
            if handle.load().by_env.contains_key(id) {
                handle.remove(*id);
                changed = true;
                tracing::info!(environment_id = id, "environment removed");
            }
        }
        let trigger = if full { "poll" } else { "notify" };
        let started = Instant::now();
        match sync_batch(&handle, &pool, envs, full).await {
            Ok(n) => {
                handle.mark_synced();
                if n > 0 {
                    changed = true;
                    metrics::counter!("vexil_snapshot_reloads_total", "result" => "ok", "trigger" => trigger).increment(1);
                    metrics::histogram!("vexil_snapshot_reload_duration_seconds")
                        .record(started.elapsed().as_secs_f64());
                }
            }
            Err(e) => {
                handle.set_db_up(false);
                metrics::counter!("vexil_snapshot_reloads_total", "result" => "error", "trigger" => trigger).increment(1);
                tracing::warn!(error = %e, "snapshot sync failed; serving the last snapshot");
            }
        }
        if changed && let Some(dir) = &cfg.snapshot_dir {
            save_to_disk(dir.clone(), &handle).await;
        }
    }
}

/// Reloads `envs` and, on `full`, every environment whose revision moved. Returns the number
/// of environments applied or removed.
async fn sync_batch(
    handle: &SnapshotHandle,
    pool: &PgPool,
    mut envs: BTreeSet<i64>,
    full: bool,
) -> anyhow::Result<usize> {
    if !handle.is_loaded() {
        // Never loaded (DB was down at startup): do a complete load.
        let data = snapshot::load_all(pool).await?;
        let n = data.len();
        let docs = tokio::task::spawn_blocking(move || compile_all(data)).await??;
        handle.replace_all(docs);
        tracing::info!(environments = n, "snapshot loaded");
        return Ok(n.max(1));
    }
    let mut n = 0;
    if full {
        let revs = snapshot::revisions(pool).await?;
        let snap = handle.load();
        let live: BTreeSet<i64> = revs.iter().map(|(id, _)| *id).collect();
        for (id, rev) in &revs {
            if snap.revision_of(*id).is_none_or(|r| r < *rev) {
                envs.insert(*id);
            }
        }
        let gone: Vec<i64> = snap
            .by_env
            .keys()
            .filter(|id| !live.contains(id))
            .copied()
            .collect();
        drop(snap);
        for id in gone {
            handle.remove(id);
            n += 1;
            tracing::info!(environment_id = id, "environment removed");
        }
    }
    for id in envs {
        match snapshot::load_environment(pool, id).await? {
            Some(data) => {
                if handle
                    .load()
                    .revision_of(id)
                    .is_some_and(|r| r >= data.revision)
                {
                    continue;
                }
                let rev = data.revision;
                let doc = tokio::task::spawn_blocking(move || EnvironmentDocument::compile(data))
                    .await??;
                log_compile_errors(&doc);
                handle.apply(doc);
                n += 1;
                tracing::info!(environment_id = id, revision = rev, "environment reloaded");
            }
            None => {
                handle.remove(id);
                n += 1;
            }
        }
    }
    Ok(n)
}

// ---- on-disk snapshot -----------------------------------------------------------------------

#[derive(Serialize, Deserialize)]
struct DiskSnapshot {
    saved_at: chrono::DateTime<chrono::Utc>,
    environments: Vec<EnvironmentData>,
}

/// Writes every environment's data atomically (temp file + rename). Errors are logged.
pub(crate) async fn save_to_disk(dir: PathBuf, handle: &SnapshotHandle) {
    let data: Vec<EnvironmentData> = handle
        .load()
        .by_env
        .values()
        .map(|d| d.data().clone())
        .collect();
    let res = tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
        std::fs::create_dir_all(&dir)?;
        let body = serde_json::to_vec(&DiskSnapshot {
            saved_at: chrono::Utc::now(),
            environments: data,
        })?;
        let tmp = dir.join(format!("{SNAPSHOT_FILE}.tmp-{}", std::process::id()));
        std::fs::write(&tmp, body)?;
        std::fs::rename(&tmp, dir.join(SNAPSHOT_FILE))?;
        Ok(())
    })
    .await;
    match res {
        Ok(Ok(())) => {}
        Ok(Err(e)) => tracing::warn!(error = %e, "could not write the on-disk snapshot"),
        Err(e) => tracing::warn!(error = %e, "snapshot writer panicked"),
    }
}

/// Reads the on-disk snapshot: compiled documents and their age.
pub(crate) async fn load_from_disk(
    dir: &Path,
) -> anyhow::Result<Option<(Vec<EnvironmentDocument>, Duration)>> {
    let path = dir.join(SNAPSHOT_FILE);
    let body = match tokio::fs::read(&path).await {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let snap: DiskSnapshot = serde_json::from_slice(&body)?;
    let age = (chrono::Utc::now() - snap.saved_at)
        .to_std()
        .unwrap_or_default();
    let docs = compile_all(snap.environments)?;
    Ok(Some((docs, age)))
}

/// Exposed for tests: a handle restored from `dir` (as on a cold start with the DB down).
pub async fn restore_from_disk(dir: &Path) -> anyhow::Result<Option<SnapshotHandle>> {
    Ok(load_from_disk(dir).await?.map(|(docs, age)| {
        let h = SnapshotHandle::new();
        h.replace_all(docs);
        h.mark_restored(age);
        h
    }))
}
