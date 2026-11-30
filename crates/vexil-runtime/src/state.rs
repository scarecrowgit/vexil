//! The replica's in-memory state: the snapshot behind `ArcSwap`, per-feature counters and sync
//! health. Reads are lock-free; writers build a new snapshot and swap it in (D5).

use std::collections::HashMap;
use std::ops::Deref;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use arc_swap::{ArcSwap, Guard};
use vexil_core::{EnvironmentData, EnvironmentDocument, Snapshot};

/// Counters for one feature of one environment. They survive snapshot swaps (they are keyed by
/// environment id and feature name), so the exported Prometheus counters stay monotonic.
#[derive(Debug, Default)]
pub struct FeatureCounters {
    pub name: Arc<str>,
    pub evaluations: AtomicU64,
    pub reads: AtomicU64,
    pub segment_hits: AtomicU64,
    pub identity_hits: AtomicU64,
}

/// Request counters for one environment: `endpoint × identity × key`.
#[derive(Debug, Default)]
pub struct RequestCounters {
    cells: [AtomicU64; Endpoint::COUNT * 2 * KeyKind::COUNT],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Endpoint {
    Flags,
    Identities,
    EnvironmentDocument,
    Analytics,
}

impl Endpoint {
    pub const COUNT: usize = 4;
    pub const ALL: [Endpoint; 4] = [
        Endpoint::Flags,
        Endpoint::Identities,
        Endpoint::EnvironmentDocument,
        Endpoint::Analytics,
    ];
    pub fn as_str(self) -> &'static str {
        match self {
            Endpoint::Flags => "flags",
            Endpoint::Identities => "identities",
            Endpoint::EnvironmentDocument => "environment_document",
            Endpoint::Analytics => "analytics",
        }
    }
}

/// Which key authenticated the request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyKind {
    Current,
    Previous,
    Server,
}

impl KeyKind {
    pub const COUNT: usize = 3;
    pub const ALL: [KeyKind; 3] = [KeyKind::Current, KeyKind::Previous, KeyKind::Server];
    pub fn as_str(self) -> &'static str {
        match self {
            KeyKind::Current => "current",
            KeyKind::Previous => "previous",
            KeyKind::Server => "server",
        }
    }
}

impl RequestCounters {
    fn idx(endpoint: Endpoint, identity: bool, key: KeyKind) -> usize {
        ((endpoint as usize) * 2 + identity as usize) * KeyKind::COUNT + key as usize
    }
    #[inline]
    pub fn inc(&self, endpoint: Endpoint, identity: bool, key: KeyKind) {
        self.cells[Self::idx(endpoint, identity, key)].fetch_add(1, Ordering::Relaxed);
    }
    pub fn get(&self, endpoint: Endpoint, identity: bool, key: KeyKind) -> u64 {
        self.cells[Self::idx(endpoint, identity, key)].load(Ordering::Relaxed)
    }
}

/// Counters of one environment, indexed like `EnvironmentDocument::features`.
#[derive(Debug)]
pub struct EnvCounters {
    /// `<project-slug>/<env-slug>` (09 §5.1), never the key.
    pub label: Arc<str>,
    pub features: Box<[Arc<FeatureCounters>]>,
    pub requests: Arc<RequestCounters>,
    pub traits_dropped: Arc<AtomicU64>,
}

/// What the runtime serves from: the core snapshot plus counters per environment.
#[derive(Debug, Default)]
pub struct RtSnapshot {
    pub core: Snapshot,
    pub counters: HashMap<i64, Arc<EnvCounters>>,
}

impl Deref for RtSnapshot {
    type Target = Snapshot;
    fn deref(&self) -> &Snapshot {
        &self.core
    }
}

impl RtSnapshot {
    pub fn counters(&self, env_id: i64) -> Option<&Arc<EnvCounters>> {
        self.counters.get(&env_id)
    }
}

#[derive(Default)]
struct Registry {
    features: HashMap<(i64, Arc<str>), Arc<FeatureCounters>>,
    requests: HashMap<i64, (Arc<RequestCounters>, Arc<AtomicU64>)>,
}

struct Inner {
    snap: ArcSwap<RtSnapshot>,
    loaded: AtomicBool,
    registry: Mutex<Registry>,
    started: Instant,
    /// Milliseconds since `started` of the last successful DB sync; `u64::MAX` = never.
    last_sync_ms: AtomicU64,
    /// Seconds of age the snapshot already had when loaded from disk (honest age reporting).
    disk_age_offset_ms: AtomicU64,
    db_up: AtomicBool,
    listener_connected: AtomicBool,
    draining: AtomicBool,
    /// Serialises snapshot writers (reloads, expiry recompiles).
    writer: Mutex<()>,
}

/// Shared handle to the replica state. Cheap to clone.
#[derive(Clone)]
pub struct SnapshotHandle(Arc<Inner>);

impl Default for SnapshotHandle {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for SnapshotHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SnapshotHandle")
            .field("environments", &self.load().len())
            .field("loaded", &self.is_loaded())
            .finish()
    }
}

impl SnapshotHandle {
    /// An empty, not-yet-loaded handle.
    pub fn new() -> Self {
        SnapshotHandle(Arc::new(Inner {
            snap: ArcSwap::from_pointee(RtSnapshot::default()),
            loaded: AtomicBool::new(false),
            registry: Mutex::new(Registry::default()),
            started: Instant::now(),
            last_sync_ms: AtomicU64::new(u64::MAX),
            disk_age_offset_ms: AtomicU64::new(0),
            db_up: AtomicBool::new(false),
            listener_connected: AtomicBool::new(false),
            draining: AtomicBool::new(false),
            writer: Mutex::new(()),
        }))
    }

    /// A loaded handle serving the given environments (tests, tools).
    pub fn from_data(data: Vec<EnvironmentData>) -> anyhow::Result<Self> {
        let h = Self::new();
        h.replace_all(compile_all(data)?);
        Ok(h)
    }

    /// The current snapshot (lock-free).
    #[inline]
    pub fn load(&self) -> Guard<Arc<RtSnapshot>> {
        self.0.snap.load()
    }

    pub fn is_loaded(&self) -> bool {
        self.0.loaded.load(Ordering::Acquire)
    }

    /// Replaces every environment (initial load, disk restore) and marks the handle loaded.
    pub fn replace_all(&self, docs: Vec<EnvironmentDocument>) {
        let _w = self.lock_writer();
        let docs: Vec<Arc<EnvironmentDocument>> = docs.into_iter().map(Arc::new).collect();
        let core = Snapshot::from_documents(docs.iter().cloned());
        let counters = docs
            .iter()
            .map(|d| (d.environment_id, self.counters_for(d)))
            .collect();
        self.0.snap.store(Arc::new(RtSnapshot { core, counters }));
        self.0.loaded.store(true, Ordering::Release);
    }

    /// Inserts or replaces one environment.
    pub fn apply(&self, doc: EnvironmentDocument) {
        let _w = self.lock_writer();
        self.apply_locked(doc);
    }

    fn apply_locked(&self, doc: EnvironmentDocument) {
        let doc = Arc::new(doc);
        let cur = self.0.snap.load_full();
        let core = cur.core.with_document(doc.clone());
        let mut counters = cur.counters.clone();
        counters.insert(doc.environment_id, self.counters_for(&doc));
        self.0.snap.store(Arc::new(RtSnapshot { core, counters }));
    }

    /// Removes an environment.
    pub fn remove(&self, env_id: i64) {
        let _w = self.lock_writer();
        let cur = self.0.snap.load_full();
        if !cur.core.by_env.contains_key(&env_id) {
            return;
        }
        let core = cur.core.without_environment(env_id);
        let mut counters = cur.counters.clone();
        counters.remove(&env_id);
        self.0.snap.store(Arc::new(RtSnapshot { core, counters }));
    }

    /// Rebuilds documents whose identity overrides or previous client key expired by `now`.
    /// Returns the number of rebuilt environments.
    pub fn recompile_expired(&self, now: chrono::DateTime<chrono::Utc>) -> usize {
        let due: Vec<Arc<EnvironmentDocument>> = self
            .load()
            .core
            .by_env
            .values()
            .filter(|d| d.next_expiry.is_some_and(|t| t <= now))
            .cloned()
            .collect();
        if due.is_empty() {
            return 0;
        }
        let _w = self.lock_writer();
        let mut n = 0;
        for d in due {
            // Skip if a reload replaced the document meanwhile.
            let still_current = self
                .load()
                .core
                .by_env
                .get(&d.environment_id)
                .is_some_and(|c| Arc::ptr_eq(c, &d));
            if !still_current {
                continue;
            }
            match d.recompile_at(now) {
                Ok(doc) => {
                    self.apply_locked(doc);
                    n += 1;
                }
                Err(e) => {
                    tracing::error!(environment_id = d.environment_id, error = %e, "recompile failed")
                }
            }
        }
        n
    }

    fn lock_writer(&self) -> std::sync::MutexGuard<'_, ()> {
        self.0.writer.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn counters_for(&self, doc: &EnvironmentDocument) -> Arc<EnvCounters> {
        let data = doc.data();
        let label: Arc<str> = if data.project_slug.is_empty() && data.slug.is_empty() {
            Arc::from(doc.environment_id.to_string())
        } else {
            Arc::from(format!("{}/{}", data.project_slug, data.slug))
        };
        let mut reg = self.0.registry.lock().unwrap_or_else(|e| e.into_inner());
        let features = doc
            .features
            .iter()
            .map(|f| {
                reg.features
                    .entry((doc.environment_id, f.name.clone()))
                    .or_insert_with(|| {
                        Arc::new(FeatureCounters {
                            name: f.name.clone(),
                            ..Default::default()
                        })
                    })
                    .clone()
            })
            .collect();
        let (requests, traits_dropped) =
            reg.requests.entry(doc.environment_id).or_default().clone();
        Arc::new(EnvCounters {
            label,
            features,
            requests,
            traits_dropped,
        })
    }

    // ---- sync health -------------------------------------------------------------------

    /// Records a successful round trip with the database.
    pub fn mark_synced(&self) {
        let ms = self.0.started.elapsed().as_millis() as u64;
        self.0.last_sync_ms.store(ms, Ordering::Release);
        self.0.disk_age_offset_ms.store(0, Ordering::Release);
        self.0.db_up.store(true, Ordering::Release);
    }

    /// Marks the snapshot as restored from disk, `age` old at load time.
    pub(crate) fn mark_restored(&self, age: Duration) {
        let ms = self.0.started.elapsed().as_millis() as u64;
        self.0.last_sync_ms.store(ms, Ordering::Release);
        self.0
            .disk_age_offset_ms
            .store(age.as_millis() as u64, Ordering::Release);
    }

    pub fn set_db_up(&self, up: bool) {
        self.0.db_up.store(up, Ordering::Release);
    }

    pub fn db_up(&self) -> bool {
        self.0.db_up.load(Ordering::Acquire)
    }

    pub fn set_listener_connected(&self, up: bool) {
        self.0.listener_connected.store(up, Ordering::Release);
    }

    pub fn listener_connected(&self) -> bool {
        self.0.listener_connected.load(Ordering::Acquire)
    }

    /// Time since the last successful sync with the database (`None` before any).
    pub fn age(&self) -> Option<Duration> {
        let last = self.0.last_sync_ms.load(Ordering::Acquire);
        if last == u64::MAX {
            return None;
        }
        let now = self.0.started.elapsed().as_millis() as u64;
        let offset = self.0.disk_age_offset_ms.load(Ordering::Acquire);
        Some(Duration::from_millis(now.saturating_sub(last) + offset))
    }

    /// After SIGTERM: `/ready` answers 503 so load balancers drain this replica.
    pub fn set_draining(&self, draining: bool) {
        self.0.draining.store(draining, Ordering::Release);
    }

    pub fn is_draining(&self) -> bool {
        self.0.draining.load(Ordering::Acquire)
    }

    /// Publishes counters and gauges through the `metrics` facade. Called by the binary's
    /// metrics listener before rendering, so the hot path never touches the registry.
    pub fn export_metrics(&self) {
        let snap = self.load();
        let age = self.age().map_or(f64::NAN, |a| a.as_secs_f64());
        for (env_id, c) in &snap.counters {
            let env = c.label.to_string();
            for f in c.features.iter() {
                let feature = f.name.to_string();
                metrics::counter!("vexil_runtime_flag_evaluations_total", "environment" => env.clone(), "feature" => feature.clone())
                    .absolute(f.evaluations.load(Ordering::Relaxed));
                let reads = f.reads.load(Ordering::Relaxed);
                if reads > 0 {
                    metrics::counter!("vexil_runtime_flag_reads_total", "environment" => env.clone(), "feature" => feature.clone())
                        .absolute(reads);
                }
                for (kind, v) in [
                    ("segment", f.segment_hits.load(Ordering::Relaxed)),
                    ("identity", f.identity_hits.load(Ordering::Relaxed)),
                ] {
                    if v > 0 {
                        metrics::counter!("vexil_runtime_override_hits_total", "environment" => env.clone(), "feature" => feature.clone(), "kind" => kind)
                            .absolute(v);
                    }
                }
            }
            for ep in Endpoint::ALL {
                for identity in [false, true] {
                    for key in KeyKind::ALL {
                        let v = c.requests.get(ep, identity, key);
                        if v > 0 {
                            metrics::counter!("vexil_runtime_requests_total",
                                "environment" => env.clone(), "endpoint" => ep.as_str(),
                                "identity" => if identity { "yes" } else { "no" }, "key" => key.as_str())
                                .absolute(v);
                        }
                    }
                }
            }
            let dropped = c.traits_dropped.load(Ordering::Relaxed);
            if dropped > 0 {
                metrics::counter!("vexil_runtime_traits_dropped_total", "environment" => env.clone())
                    .absolute(dropped);
            }
            if let Some(d) = snap.core.by_env.get(env_id) {
                metrics::gauge!("vexil_snapshot_revision", "environment" => env.clone())
                    .set(d.revision as f64);
                metrics::gauge!("vexil_snapshot_features", "environment" => env.clone())
                    .set(d.features.len() as f64);
            }
            metrics::gauge!("vexil_snapshot_age_seconds", "environment" => env).set(age);
        }
        metrics::gauge!("vexil_db_listener_connected").set(if self.listener_connected() {
            1.0
        } else {
            0.0
        });
        metrics::gauge!("vexil_db_up", "pool" => "runtime").set(if self.db_up() {
            1.0
        } else {
            0.0
        });
    }
}

/// Compiles environments, logging (not failing on) individual bad documents.
pub fn compile_all(data: Vec<EnvironmentData>) -> anyhow::Result<Vec<EnvironmentDocument>> {
    let mut out = Vec::with_capacity(data.len());
    for d in data {
        let id = d.environment_id;
        match EnvironmentDocument::compile(d) {
            Ok(doc) => {
                log_compile_errors(&doc);
                out.push(doc)
            }
            Err(e) => {
                tracing::error!(environment_id = id, error = %e, "environment failed to compile")
            }
        }
    }
    Ok(out)
}

pub(crate) fn log_compile_errors(doc: &EnvironmentDocument) {
    for (segment_id, e) in &doc.compile_errors {
        tracing::warn!(environment_id = doc.environment_id, segment_id, error = %e, "segment never matches: rules failed to compile");
    }
}
