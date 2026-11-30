# Crate interfaces and ownership

This is the contract between crates. The design docs in `docs/design/` are the spec; this file pins the **Rust API surface** each crate exposes so crates can be built in parallel. Change a signature here first, then in code.

## Dev environment

```bash
export PATH=$HOME/.nix-profile/bin:$HOME/.cargo/bin:$PATH      # rustup + trunk (NixOS)
export DATABASE_URL=postgres://postgres@127.0.0.1:55432/vexil_dev
# Local Postgres 18 (trust auth). Data in .dev/pg (gitignored). Start if stopped:
#   P=$(readlink -f .dev/pgbin)/bin; $P/pg_ctl -D $PWD/.dev/pg -o "-p 55432 -k $PWD/.dev -c listen_addresses=127.0.0.1" -l $PWD/.dev/pg.log start
```

- Each crate's tests create **their own databases** (`vexil_test_<crate>_<random>`), apply `migrations/` with `vexil_store::migrate`, and drop them afterwards. Never use `vexil_dev` in tests.
- Use runtime-checked `sqlx::query`/`query_as` (not the `query!` macros), so the build never needs a live DB or `.sqlx` offline data.
- One shared `target/` dir. Do not run `cargo clean`. Use `cargo check -p <crate>` / `cargo test -p <crate>` scoped to your crate.
- `migrations/0001_init.sql` is the schema. New migrations: `migrations/000N_<name>.sql`, owned by the crate agent that needs them; never edit `0001` except to fix a bug (say so in the report).

## vexil-core (no IO, compiles to wasm32)

```rust
pub mod value;     // ValueKind { BooleanOnly, Bool, Int, Percent, String, Json }; validate(kind, schema, &Value) -> Result<(), ValueError>;
                   // to_wire(kind, &Option<Value>) -> serde_json::Value   (D8 table)
pub mod names;     // validate_feature_name(&str) -> Result<(), NameError>  (^[a-z][a-z0-9_]{1,99}$), validate_env_slug, validate_project_slug
pub mod traits;    // TraitValue { Null, Bool(bool), Int(i64), Float(f64), String(String) }; Trait { key, value }; input limits consts
pub mod segment;   // RuleNode { All|Any|None(Vec<RuleNode>) | Condition { trait_key, operator: Operator, value: String } }  (serde = 02/03 jsonb shape)
                   // Operator enum (03); CompiledSegment::compile(&SegmentData) -> Result<_, SegmentError>; matches(&self, identifier, env_key, &[Trait]) -> bool
pub mod document;  // EnvironmentData (+ FeatureData, SegmentData, SegmentOverrideData, IdentityOverrideData), EnvironmentDocument::compile(EnvironmentData) -> Result<..>
                   // Snapshot { by_env, by_client_key, by_server_key_hash } + Snapshot::from_documents(..)
pub mod eval;      // evaluate(&EnvironmentDocument, Option<&str> identifier, &[Trait], now) -> Vec<EvaluatedFlag>
                   // EvaluatedFlag { feature_id, name, state_id, enabled, value: serde_json::Value /* wire */, reason: Reason }
                   // Reason { Default | Segment { segment_id, segment_name, override_id } | Identity { override_id } }
pub mod wire;      // Flagsmith wire types: FlagJson, FeatureJson, IdentityResponse, TraitJson; flags_body(&EnvironmentDocument) -> Vec<u8>
```

The `EnvironmentDocument` holds the pre-serialised `/flags/` body (`flags_body: Arc<[u8]>`, `flags_etag`). No `bytes` crate dependency in core.

## vexil-store (sqlx; shared DB helpers)

```rust
pub async fn connect(url: &str, max_conns: u32) -> anyhow::Result<PgPool>;
pub async fn migrate(pool: &PgPool) -> anyhow::Result<()>;          // sqlx::migrate!("../../migrations")
pub mod snapshot {
    pub async fn load_environment(pool: &PgPool, env_id: i64) -> anyhow::Result<Option<EnvironmentData>>; // REPEATABLE READ RO txn (02)
    pub async fn load_all(pool: &PgPool) -> anyhow::Result<Vec<EnvironmentData>>;
    pub async fn revisions(pool: &PgPool) -> anyhow::Result<Vec<(i64 /*env*/, i64 /*revision*/)>>;
    pub const CHANNEL: &str = "vexil_env_changed";   // payload "<env_id>:<revision>" | "<env_id>:deleted"
}
pub mod testdb { pub async fn fresh() -> anyhow::Result<(PgPool, TestDbGuard)>; } // behind feature "testing"; creates + migrates + drops on Drop
```

## vexil-runtime (Flagsmith-compatible API)

```rust
pub struct RuntimeConfig { pub cors_origins: Vec<String>, pub rate_limit_ip_rps: u32, pub rate_limit_key_rps: u32, pub poll_interval: Duration, pub snapshot_dir: Option<PathBuf>, .. }
pub struct SnapshotHandle(Arc<ArcSwap<Snapshot>>);      // Clone; load() -> Guard<Arc<Snapshot>>; age()
pub async fn start_sync(pool: PgPool, cfg: &RuntimeConfig) -> anyhow::Result<SnapshotHandle>; // initial load + PgListener + poll + expiry tick
pub fn router(handle: SnapshotHandle, cfg: RuntimeConfig) -> axum::Router;               // /api/v1/*, /health, /ready
```

## vexil-admin (Admin API)

```rust
pub struct AdminConfig { pub public_url: String, pub cookie_secure: bool, pub oidc: Vec<OidcProvider>, pub prometheus_url: Option<String>, .. }
pub fn router(pool: PgPool, cfg: AdminConfig) -> axum::Router;   // mounts /admin/api/v1/*, /admin/openapi.json, /admin/docs
pub fn openapi() -> utoipa::openapi::OpenApi;
pub mod bootstrap { pub async fn create_owner_invite(pool: &PgPool, email: &str, ttl: Duration) -> anyhow::Result<String /*invite URL path*/>; }
pub mod tokens    { pub async fn create_service_token(pool, service_account_name, max_role, scope) -> anyhow::Result<String>; }
```

The admin serves only the API. The binary serves the UI static files.

## vexil-import

```rust
pub struct ImportOptions { pub source_url: String /* Flagsmith postgres URL */, pub decisions: PathBuf, pub dry_run: bool, pub mode: Mode };
pub async fn import_flagsmith(target: &PgPool, opts: ImportOptions) -> anyhow::Result<ImportReport>;
pub struct ShadowOptions { pub flagsmith_api: String, pub vexil_api: String, pub flagsmith_db: Option<String>, pub sample: usize, pub out: PathBuf };
pub async fn shadow(opts: ShadowOptions) -> anyhow::Result<ShadowReport>;   // exit code 0 iff no diffs
```

## vexil (binary)

`vexil serve [--mode all|runtime|admin]`, `vexil migrate`, `vexil bootstrap --email`, `vexil token create-service`, `vexil import flagsmith`, `vexil shadow`, `vexil export|import-json`. Config per `docs/design/09-operations.md`. Embeds `crates/vexil-ui/dist` with rust-embed (an empty dir is created by `build.rs` when the UI has not been built) and serves it with SPA fallback on the admin listener.

## vexil-ui (Leptos 0.8 CSR, Trunk)

`trunk build --release` in `crates/vexil-ui` → `crates/vexil-ui/dist`. Talks only to `/admin/api/v1` (same origin, cookie session + `X-Vexil-CSRF`). Visual source of truth: the design boards (see 07-admin-ui.md).

## Ownership (parallel work)

| Path | Owner |
|---|---|
| `crates/vexil-core`, `crates/vexil-store`, `migrations/` | core agent |
| `crates/vexil-ui` | UI agent |
| `crates/vexil-admin` | admin agent |
| `crates/vexil-runtime`, `crates/vexil` | runtime agent |
| `crates/vexil-import` | import agent |
| `deploy/`, `Dockerfile`, `.github/`, `tests/contract/`, `tests/load/`, `docker-compose.yml` | ops agent |
| `Cargo.toml` (workspace), `docs/` | lead (ask in your report for changes; you may add a dependency to *your own* crate's Cargo.toml, preferring `workspace = true` entries) |
