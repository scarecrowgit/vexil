# 01 · Architecture

Builds on [00-decisions.md](00-decisions.md).

## Components

```mermaid
flowchart LR
  subgraph Consumers
    SSR["Site frontends (Next.js, server side)<br/>@flagsmith/flagsmith 12.x"]
    BR["Browsers<br/>(site + admin SPA of the product)"]
    AG["AI agents / scripts"]
    OPS["People (Vexil admin UI)"]
  end

  subgraph Vexil["vexil binary (≥ 2 replicas, stateless)"]
    RT["Runtime router :8080<br/>/api/v1/flags/ · /api/v1/identities/"]
    SNAP[("ArcSwap&lt;Snapshot&gt;<br/>EnvironmentDocument per env")]
    LIS["Change listener<br/>PgListener + 2 s revision poll"]
    AD["Admin router :8081<br/>/admin/api/v1/* · RBAC · audit"]
    UI["Leptos CSR assets<br/>(embedded)"]
    MET["/metrics :9090"]
  end

  PG[("Postgres<br/>(CloudNativePG)")]

  SSR -- X-Environment-Key --> RT
  BR -- X-Environment-Key --> RT
  RT --> SNAP
  LIS -- reload env --> SNAP
  LIS -- LISTEN vexil_env_changed --> PG
  AG -- Bearer vx_t_… --> AD
  OPS --> UI --> AD
  AD -- "txn: write + audit + revision++ + NOTIFY" --> PG
```

The runtime and the admin live in the same binary and image but on separate listeners, so they can be deployed and exposed separately (`VEXIL_MODE`).

## Request flows

### Runtime: `POST /api/v1/identities/` (hot path)

1. Body size check (≤ 16 KB) → parse with `serde_json` into a borrowed struct → validate limits (identifier ≤ 200 chars, ≤ 20 traits, key ≤ 64, value ≤ 1 KB).
2. Look up `X-Environment-Key` in the current `Arc<Snapshot>` (one atomic load). Unknown key → 401 in Flagsmith's shape.
3. Evaluate every feature: identity overrides (hash map lookup) → segment overrides (pre-compiled rules, sorted by priority) → environment default.
4. Serialise into a per-request `Vec<u8>` with a capacity hint from the previous response size; increment per-feature evaluation counters (sharded atomics, read by Prometheus at scrape time). The runtime never writes to Postgres (D12.1); "last requested" is a Prometheus query made by the admin.
5. No database access, no allocation-heavy work, no locks.

`GET /api/v1/flags/` (no identity) returns the pre-serialised body stored in the `EnvironmentDocument`, with `ETag` = `"<env_id>-<revision>"`; `If-None-Match` → 304.

### Admin write (e.g. toggle a flag in prod)

1. Authenticate (session or token) → resolve effective permissions for the target environment (06-rbac-security.md).
2. Check `If-Match` against `version`; for a `protected` environment require `comment` (and an approved change request if 4-eyes is on).
3. One transaction: update rows → insert `audit_event` (before/after) → `UPDATE environment SET revision = revision + 1 … RETURNING revision` → `pg_notify('vexil_env_changed', env_id || ':' || revision)`.
4. Commit → every replica's listener reloads the environment (a handful of indexed queries) → builds a new `EnvironmentDocument` → swaps the snapshot.

Bulk changes (`POST /admin/api/v1/changes`) do the same for many environments across projects in a single transaction, so either everything flips or nothing does.

## Snapshot lifecycle

| Event | Action |
|---|---|
| Start-up | Load all environments (or the on-disk snapshot if the DB is down and `VEXIL_SNAPSHOT_DIR` is set). `/ready` turns green after the first complete load. |
| NOTIFY received | Reload that environment if `revision` > cached. Coalesce bursts (debounce 50 ms per environment). |
| Poll tick (2 s) | `SELECT id, revision FROM environment`; reload stale or new environments; drop deleted ones. Covers lost notifications and listener reconnects. |
| Identity override expiry | A leader-less ticker on every replica bumps the revision of environments whose overrides expired (idempotent `UPDATE … WHERE` guarded by an advisory lock). |
| DB outage | Keep serving the last snapshot; `vexil_snapshot_age_seconds` grows; alert fires; `/ready` stays green (configurable cap). |

## Failure modes

| Failure | Behaviour |
|---|---|
| Postgres down | Runtime serves the last snapshot; admin returns 503 for writes and reads. |
| One replica misses a NOTIFY | Fixed within ≤ 2 s by polling. |
| Bad admin write (e.g. invalid JSON value) | Rejected by `vexil-core` validation before the transaction; the DB has CHECKs as a second line. |
| Runtime overload / scanner traffic | `governor` rate limits per IP and per key; request limits; identities are never persisted, so junk cannot accumulate. |
| Admin compromised token | Scoped tokens, revocation takes effect at the next request (tokens are checked in the DB with a 5 s positive cache), full audit trail. |

## Why not …

- **Redis**: snapshots in memory + Postgres notifications meet the 5 s propagation target; one fewer stateful dependency.
- **Persisting identities**: the runtime has no reason to; this removes millions of rows and the write load.
- **Leptos server functions**: they would create a second, private API next to the Admin API; agents and the UI must share one contract.
