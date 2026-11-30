# 09 · Operations

Status: **draft for review** · builds on [00-decisions.md](00-decisions.md) (D4 process model, D5 snapshot model).

## 1. Configuration

All configuration comes from environment variables. Every secret variable also accepts a `*_FILE` variant (path to a file, e.g. a mounted Kubernetes secret); the `_FILE` form wins. Durations use humantime (`2s`, `15m`, `12h`). Unknown `VEXIL_*` variables are a startup error (typos fail loudly).

### 1.1 Core

| Variable | Default | Description |
|---|---|---|
| `VEXIL_MODE` | `all` | `all`, `runtime` or `admin`: which listeners this process starts (D4). |
| `VEXIL_DATABASE_URL` | — (required) | Postgres URL. Must point to the primary (`-rw` service), **not** to a transaction-mode PgBouncer: `LISTEN/NOTIFY` needs a session connection. |
| `VEXIL_RUNTIME_DATABASE_URL` / `_FILE` | = `VEXIL_DATABASE_URL` (with a warning) | Connection as `vexil_runtime` (read + LISTEN only, §2.1) for the runtime's listener and snapshot loads. In `VEXIL_MODE=runtime` this is the only URL needed. |
| `VEXIL_DATABASE_MAX_CONNECTIONS` | `10` (admin), `3` (runtime) | Pool size. The runtime needs 1 listener + 1–2 reload connections. |
| `VEXIL_RUNTIME_LISTEN` | `0.0.0.0:8080` | Flagsmith-compatible API. |
| `VEXIL_RUNTIME_BASE_PATH` | `/api/v1` | Path prefix of the runtime routes (04 §1), for deployments behind a path-prefixing proxy. |
| `VEXIL_ADMIN_LISTEN` | `0.0.0.0:8081` | Admin API + UI. |
| `VEXIL_METRICS_LISTEN` | `0.0.0.0:9090` | Prometheus `/metrics`. Not exposed via ingress. |
| `VEXIL_PUBLIC_ADMIN_URL` | — | External admin URL; used for OIDC redirect URIs, invite links, cookie domain. Required when `VEXIL_MODE` includes admin. |
| `VEXIL_SECRET_KEY` / `_FILE` | — (required for admin) | 32+ bytes. Derives keys for session/CSRF signing and for encrypting TOTP secrets at rest. Rotation: `VEXIL_SECRET_KEY_PREVIOUS` is accepted for verification/decryption during a rollover. |
| `VEXIL_SECRET_KEY_PREVIOUS` / `_FILE` | — | Previous secret during rotation. |
| `VEXIL_TRUSTED_PROXIES` | `""` | CIDRs whose `X-Forwarded-For` / `Forwarded` headers are trusted for the client IP (rate limiting, audit IP). Empty = use the socket peer. |
| `VEXIL_SHUTDOWN_GRACE` | `25s` | Max time to drain in-flight requests after SIGTERM. |
| `VEXIL_READY_DRAIN_DELAY` | `5s` | After SIGTERM, `/ready` returns 503 for this long before listeners stop accepting (lets the load balancer deregister). |

### 1.2 Runtime

| Variable | Default | Description |
|---|---|---|
| `VEXIL_SNAPSHOT_POLL_INTERVAL` | `2s` | Safety-net poll of `environment.revision` (D5). |
| `VEXIL_SNAPSHOT_MAX_AGE` | `0` (unlimited) | If > 0, `/ready` fails when the last successful sync with the DB is older than this. Default keeps serving during a DB outage (graceful degradation). |
| `VEXIL_SNAPSHOT_DIR` | — | If set, every applied snapshot is written there (atomic rename) and loaded on start when the DB is unreachable. Use an `emptyDir` or a small PVC. |
| `VEXIL_CORS_ALLOWED_ORIGINS` | `*` | Runtime CORS. `*` is safe (no credentials; the client key is public) and matches Flagsmith. A comma-separated allow list is supported. |
| `VEXIL_CORS_EXTRA_HEADERS` | — | Extra request headers to allow in CORS preflight, on top of the SDK's (04 §6). |
| `VEXIL_RATE_LIMIT_PER_IP` | `100/s burst 200` | Per client IP, per replica. `0` disables. |
| `VEXIL_RL_IP_EXEMPT` | — | CIDR list exempt from the per-IP limit, e.g. the pod network of SSR consumers (04 §7). |
| `VEXIL_RATE_LIMIT_PER_KEY` | `2000/s burst 4000` | Per client key, per replica. Protection against a runaway consumer, far above legitimate peak. |
| `VEXIL_MAX_BODY_BYTES` | `16384` | Request body limit. |
| `VEXIL_MAX_TRAITS` | `20` | Traits per request. |
| `VEXIL_MAX_IDENTIFIER_LEN` | `200` | |
| `VEXIL_MAX_TRAIT_KEY_LEN` / `VEXIL_MAX_TRAIT_VALUE_BYTES` | `64` / `1024` | |
| `VEXIL_ENV_DOCUMENT` | `off` | Serve `GET /api/v1/environment-document/` to server keys (04 §5). |
| `VEXIL_FLAGS_CACHE_MAX_AGE` | `0` | `Cache-Control: max-age` on `GET /flags/` (ETag is always sent). |
| `VEXIL_ACCESS_LOG_SAMPLE` | `0.01` | Fraction of runtime requests logged at INFO (all errors are logged). |

### 1.3 Admin and auth

| Variable | Default | Description |
|---|---|---|
| `VEXIL_UI_ENABLED` | `true` | Serve the embedded Leptos UI at `/`. |
| `VEXIL_ADMIN_PUBLIC_URL` | — (required for admin) | Public origin of the admin, e.g. `https://flags-admin.example.com`. Cookie-authenticated writes must carry a matching `Origin` (06 §9); also used in invite links and OIDC redirects. |
| `VEXIL_LOCAL_AUTH_ENABLED` | `true` | Email + password (invite-only) sign-in. |
| `VEXIL_OIDC_GOOGLE_CLIENT_ID` / `_SECRET` (`_FILE`) | — | Enables Google sign-in. |
| `VEXIL_OIDC_GITHUB_CLIENT_ID` / `_SECRET` (`_FILE`) | — | Enables GitHub sign-in. |
| `VEXIL_OIDC_ALLOWED_DOMAINS` | — | Email domains / GitHub orgs allowed to sign in. OIDC sign-in still requires an existing user or invite (no public sign-up). |
| `VEXIL_OIDC_REQUIRE_TOTP` | `false` | Ask for TOTP after OIDC sign-in for users who enabled it (05 §4); by default the IdP's MFA applies. |
| `VEXIL_REQUIRE_2FA` | `false` | Force TOTP (or OIDC) for every local user. |
| `VEXIL_SESSION_TTL` | `12h` | Absolute session lifetime. |
| `VEXIL_SESSION_IDLE_TTL` | `2h` | Idle timeout. |
| `VEXIL_LOGIN_MAX_FAILURES` | `5` | Failed attempts per account (and per IP) before lockout (D12.9). Initial value of the org setting; the org setting wins once changed in the UI. |
| `VEXIL_LOGIN_LOCKOUT` | `15m` | Lockout duration (D12.9). Initial value of the org setting. |
| `VEXIL_INVITE_TTL` | `72h` | Default invite link lifetime. |
| `VEXIL_TOKEN_MAX_TTL` | `365d` | Maximum API token lifetime (05 §20, 06 §5.1). |
| `VEXIL_IDENTITY_OVERRIDE_MAX_TTL` | `90d` | Maximum `expires_at` of an identity override (05 §14). |
| `VEXIL_PROTECTED_OVERRIDE_TTL_REQUIRED` | `true` | Identity overrides in protected environments must have `expires_at` (05 §14). |
| `VEXIL_AUDIT_HASH_CHAIN` | `false` | Hash-chain audit rows (06 §10). |
| `VEXIL_SMTP_URL` / `_FILE` | — | Optional `smtps://user:pass@host:465`. Without it, invite links are shown to the inviter to copy. |
| `VEXIL_SMTP_FROM` | — | Sender address. |
| `VEXIL_PUBLIC_RUNTIME_URL` | — | Public base URL of the runtime listener (e.g. `https://flags.example.com`). The admin returns it as `runtime_url` in the environment keys response so the UI can show the exact SDK `api` value. |
| `VEXIL_PROMETHEUS_URL` | — | Optional Prometheus (or compatible) query endpoint the **admin** uses for "last requested" in the stale-flag report and the flag page usage block (D12.1). Without it those fields are `null` / "unknown". |
| `VEXIL_PROTECTED_UNDO_WINDOW` | `5s` | Undo window shown in the UI after a protected change (07-admin-ui). |

### 1.4 Logging

| Variable | Default | Description |
|---|---|---|
| `RUST_LOG` | `info,sqlx=warn` | `tracing` filter. |
| `VEXIL_LOG_FORMAT` | `json` | `json` or `pretty` (local dev). |
| `VEXIL_LOG_CLIENT_IP` | `false` | Include client IP in runtime logs. (The admin audit log always stores the IP in the DB.) |

## 2. Database

### 2.1 Roles

Three Postgres roles (same names as 02-data-model.md §9 and the grants in the migration), so "zero writes from the runtime" holds structurally and not just by convention (D12.1):

| Role | Used by | Grants |
|---|---|---|
| `vexil_owner` | `vexil migrate` (pre-upgrade Job), `vexil audit purge` | Owns the schema. Never used by the long-running service. |
| `vexil_app` | admin mode, importer | `SELECT/INSERT/UPDATE/DELETE` on all tables except `audit_event`, which is `INSERT`/`SELECT` only (06 §10). |
| `vexil_runtime` | runtime mode | `SELECT` on the flag tables needed to build snapshots; `LISTEN`. No `INSERT/UPDATE/DELETE` anywhere. |

In `VEXIL_MODE=all` the process holds two pools, one per role (`VEXIL_DATABASE_URL` for admin, `VEXIL_RUNTIME_DATABASE_URL` for the runtime; if the latter is unset, the admin URL is used and a warning is logged).

### 2.2 CloudNativePG

```yaml
apiVersion: postgresql.cnpg.io/v1
kind: Cluster
metadata: { name: vexil-db }
spec:
  instances: 3                       # primary + 2 replicas; failover is automatic
  imageName: ghcr.io/cloudnative-pg/postgresql:17
  storage: { size: 10Gi }            # the dataset is tiny (no identities); audit grows ~MBs/year
  bootstrap:
    initdb:
      database: vexil
      owner: vexil_owner
  managed:
    roles:                           # passwords via managed role secrets; grants come from the migration
      - name: vexil_app
        ensure: present
        login: true
        passwordSecret: { name: vexil-db-app }
      - name: vexil_runtime
        ensure: present
        login: true
        passwordSecret: { name: vexil-db-runtime }
  backup:
    retentionPolicy: "30d"
    barmanObjectStore:
      destinationPath: s3://<backup-bucket>/vexil
      s3Credentials:
        accessKeyId:     { name: vexil-backup-s3, key: ACCESS_KEY_ID }
        secretAccessKey: { name: vexil-backup-s3, key: SECRET_ACCESS_KEY }
      wal: { compression: gzip }
      data: { compression: gzip }
---
apiVersion: postgresql.cnpg.io/v1
kind: ScheduledBackup
metadata: { name: vexil-db-daily }
spec:
  schedule: "0 0 3 * * *"
  cluster: { name: vexil-db }
  backupOwnerReference: self
```

- WAL archiving to S3 gives point-in-time recovery for the retention window.
- On failover the runtime's `PgListener` connection drops; it reconnects with backoff and immediately runs a full revision poll, so notifications sent during the gap are not lost (D5). The runtime keeps serving the current snapshot throughout.
- A Patroni cluster works the same way; the only requirement is a session-mode connection to the primary for `LISTEN`.

In addition to physical backups, a nightly CronJob runs `vexil export --all --out s3://<backup-bucket>/vexil-json/<date>/` (portable JSON per project, spec §6), which is what you restore into a *different* installation.

## 3. Container image

```dockerfile
# syntax=docker/dockerfile:1.7
ARG RUST_VERSION=1.99          # pinned; bumped deliberately together with rust-toolchain.toml
FROM rust:${RUST_VERSION}-bookworm AS chef
RUN cargo install --locked cargo-chef trunk wasm-bindgen-cli \
 && rustup target add wasm32-unknown-unknown
WORKDIR /src

FROM chef AS planner
COPY . .
RUN cargo chef prepare --recipe-path recipe.json

FROM chef AS deps
COPY --from=planner /src/recipe.json recipe.json
RUN cargo chef cook --release --recipe-path recipe.json \
 && cargo chef cook --release --target wasm32-unknown-unknown -p vexil-ui --recipe-path recipe.json

FROM deps AS ui
COPY . .
RUN cd crates/vexil-ui && trunk build --release --dist /src/ui-dist

FROM deps AS build
COPY . .
COPY --from=ui /src/ui-dist /src/crates/vexil/ui-dist     # embedded by rust-embed at compile time
ENV SQLX_OFFLINE=true                                       # uses the committed .sqlx/ query cache
RUN cargo build --release --locked -p vexil \
 && cp target/release/vexil /vexil

FROM gcr.io/distroless/cc-debian12:nonroot
COPY --from=build /vexil /vexil
USER 65532:65532
EXPOSE 8080 8081 9090
ENTRYPOINT ["/vexil"]
CMD ["serve"]
```

- Final image: distroless `cc` (glibc), non-root, no shell; expected size ~30 MB. Built for `linux/amd64` and `linux/arm64` with buildx.
- `mimalloc` as the global allocator; `panic = "abort"` is **not** used (a panic in one request must not kill the process; axum catches it via `tower-http::catch_panic`).
- The binary reports `vexil --version` with git SHA and build date; also exported as `vexil_build_info`.
- Image is signed (cosign keyless) and ships an SBOM (`syft`), see 10-testing.md CI.

## 4. Kubernetes / Helm

The chart deploys the same image twice. Values sketch:

```yaml
image:
  repository: ghcr.io/<org>/vexil
  tag: ""                                   # defaults to appVersion

database:
  adminUrlSecret:   { name: vexil-db-app,     key: uri }      # CNPG-generated
  runtimeUrlSecret: { name: vexil-db-runtime, key: uri }

secretKey: { existingSecret: vexil-secret-key, key: secret }

migrations:
  enabled: true                             # Job with helm.sh/hook: pre-install,pre-upgrade
  args: ["migrate"]
  backoffLimit: 1

runtime:
  enabled: true
  replicas: 2
  env:
    VEXIL_MODE: runtime
    VEXIL_SNAPSHOT_DIR: /var/lib/vexil/snapshot
  resources:
    requests: { cpu: 500m, memory: 128Mi }
    limits:   { cpu: "2",  memory: 256Mi }  # the SLO target is 500 rps on 2 vCPU per replica
  autoscaling: { enabled: true, minReplicas: 2, maxReplicas: 6, targetCPUUtilizationPercentage: 60 }
  pdb: { minAvailable: 1 }
  topologySpreadConstraints: [{ maxSkew: 1, topologyKey: kubernetes.io/hostname, whenUnsatisfiable: ScheduleAnyway }]
  probes:
    startup:   { path: /ready,  periodSeconds: 2, failureThreshold: 60 }   # waits for the first snapshot
    readiness: { path: /ready,  periodSeconds: 5 }
    liveness:  { path: /health, periodSeconds: 10, failureThreshold: 3 }
  terminationGracePeriodSeconds: 30
  volumes: [{ name: snapshot, emptyDir: { sizeLimit: 64Mi } }]
  ingress:
    enabled: true
    className: nginx
    hosts: [flags.example.com]             # at cutover: the old Flagsmith hostname
    tls: [{ secretName: flags-tls, hosts: [flags.example.com] }]

admin:
  enabled: true
  replicas: 2
  env:
    VEXIL_MODE: admin
    VEXIL_PUBLIC_ADMIN_URL: https://flags-admin.example.com
  resources:
    requests: { cpu: 100m, memory: 128Mi }
    limits:   { cpu: "1",  memory: 256Mi }
  pdb: { minAvailable: 1 }
  probes:
    readiness: { path: /admin/api/v1/ready, periodSeconds: 5 }
    liveness:  { path: /health,             periodSeconds: 10 }
  ingress:
    enabled: true
    className: nginx
    hosts: [flags-admin.example.com]
    annotations:
      nginx.ingress.kubernetes.io/whitelist-source-range: "<office/VPN CIDRs>"   # or Cloudflare Access in front

metrics:
  serviceMonitor: { enabled: true, interval: 15s }
  prometheusRule: { enabled: true }        # alert rules from §5.3

networkPolicy:
  enabled: true                            # runtime/admin → Postgres only; ingress → 8080/8081; Prometheus → 9090
```

**Migrations and rollouts.** `vexil migrate` runs as a pre-upgrade Job before new pods start. Old pods keep running during the rollout, so every migration must be backward compatible with the previous release (expand → deploy → contract in a later release). CI applies the new migrations on top of the previous release's schema and runs the previous release's test suite against it (10-testing.md). `vexil migrate` takes a Postgres advisory lock so concurrent Jobs cannot race.

## 5. Observability

### 5.1 Metrics

All metric names are prefixed `vexil_`. Label `environment` is `<project-slug>/<env-slug>` (e.g. `site/prod`), taken from the snapshot — never from the request. Unknown keys never become label values. Identifiers, traits, IPs and tokens are **never** labels.

| Metric | Type | Labels | Notes |
|---|---|---|---|
| `vexil_build_info` | gauge | `version`, `git_sha` | |
| `vexil_http_requests_total` | counter | `listener` (runtime/admin), `route` (template, e.g. `/api/v1/identities/`), `method`, `status_class` (2xx..5xx) | |
| `vexil_http_request_duration_seconds` | histogram | `listener`, `route` | Buckets 0.0005 … 1 s, dense below 20 ms for the SLO. |
| `vexil_http_in_flight_requests` | gauge | `listener` | |
| `vexil_runtime_requests_total` | counter | `environment`, `endpoint` (flags/identities/environment_document/analytics), `identity` (yes/no), `key` (current/previous/server) | Basis for "environment last requested"; `key=previous` shows when a rotated client key stops being used (§7.4). |
| `vexil_runtime_rejected_total` | counter | `reason` (unknown_key, body_too_large, too_many_traits, invalid_identifier, invalid_trait, rate_limited_ip, rate_limited_key) | No `environment` label for `unknown_key`. |
| `vexil_runtime_override_hits_total` | counter | `environment`, `feature`, `kind` (segment/identity) | Incremented only when an override decides the result. Cardinality ≤ features × environments × 2 (order of 2 000 series) and bounded by the snapshot. |
| `vexil_runtime_flag_evaluations_total` | counter | `environment`, `feature` | Every evaluation of a feature (in-memory atomics read at scrape time). Bounded by features × environments. |
| `vexil_runtime_flag_reads_total` | counter | `environment`, `feature` | Only from the SDK analytics endpoint if consumers enable it (04 §4); names that are not features are dropped. Same bound. |
| `vexil_snapshot_age_seconds` | gauge | `environment` | Time since the last **successful sync with the DB** (poll or notification), not since the last change. |
| `vexil_snapshot_revision` | gauge | `environment` | Compare across replicas: they must converge. |
| `vexil_snapshot_reloads_total` | counter | `result` (ok/error), `trigger` (notify/poll/startup) | |
| `vexil_snapshot_reload_duration_seconds` | histogram | — | |
| `vexil_snapshot_features` | gauge | `environment` | |
| `vexil_db_listener_connected` | gauge | — | 0/1. |
| `vexil_db_up` | gauge | `pool` (admin/runtime) | Result of the last DB round trip. |
| `vexil_db_pool_connections` | gauge | `pool`, `state` (idle/used) | |
| `vexil_admin_writes_total` | counter | `action` (e.g. `feature_state.update`), `actor_type` (user/token) | |
| `vexil_admin_conflicts_total` | counter | `reason` (if_match_mismatch, if_match_missing) | Agents fighting over the same object show up here. |
| `vexil_auth_logins_total` | counter | `method` (local/google/github), `result` (ok/bad_password/locked/2fa_failed) | |
| `vexil_auth_lockouts_total` | counter | — | |

**"Last requested" in the stale-flag report (D12.1).** The runtime never writes to Postgres, so usage lives only in Prometheus. The admin queries `VEXIL_PROMETHEUS_URL` for the last time `vexil_runtime_flag_reads_total` increased (true per-flag reads, only if consumers opt in to `enableAnalytics: true`) and falls back to `vexil_runtime_requests_total` ("environment last requested"; the SDK fetches **all** flags in one request, so the server alone cannot tell which flag is read). Without `VEXIL_PROMETHEUS_URL`, or when Prometheus is unreachable, the field is `null` and the UI shows "unknown". The look-back is bounded by Prometheus retention.

### 5.2 Logs

- JSON to stdout, one object per line: `ts`, `level`, `target`, `msg`, `request_id`, `listener`, `route`, `method`, `status`, `latency_ms`, `environment` (slug, never the key), `actor` (admin: user id or token prefix `vx_t_ab12…`).
- **Never logged:** identifiers, traits, client/server keys, tokens, passwords, TOTP codes, session ids, request bodies of the runtime. Client IP only with `VEXIL_LOG_CLIENT_IP=true`.
- Runtime success logs are sampled (`VEXIL_ACCESS_LOG_SAMPLE`); at 500 rps full logging would dwarf everything else. Errors and rejections are always logged (rejections are rate-limited to 1 log line per reason per second).
- Admin requests are logged in full (low volume). The authoritative record of changes is `audit_event` in the DB, not logs.

### 5.3 Alert rules

| Alert | Expression (sketch) | For | Severity |
|---|---|---|---|
| VexilRuntimeDown | `sum(up{job="vexil-runtime"}) < 1` | 1m | page |
| VexilRuntimeErrors | `sum(rate(vexil_http_requests_total{listener="runtime",status_class="5xx"}[5m])) / sum(rate(vexil_http_requests_total{listener="runtime"}[5m])) > 0.01` | 5m | page |
| VexilRuntimeLatency | `histogram_quantile(0.99, sum by (le) (rate(vexil_http_request_duration_seconds_bucket{listener="runtime"}[5m]))) > 0.02` | 10m | warn |
| VexilSnapshotStale | `max(vexil_snapshot_age_seconds) > 60 and min(vexil_db_up{pool="runtime"}) == 1` | 2m | page — propagation broken while DB is fine |
| VexilReplicasDiverge | `max by (environment) (vexil_snapshot_revision) - min by (environment) (vexil_snapshot_revision) > 0` | 1m | warn |
| VexilListenerDown | `min(vexil_db_listener_connected) == 0` | 2m | warn (poll still works) |
| VexilDatabaseDown | `max(vexil_db_up) == 0` | 2m | page — runtime serves last snapshot, admin is read-unavailable |
| VexilUnknownKeySpike | `rate(vexil_runtime_rejected_total{reason="unknown_key"}[5m]) > 1` | 10m | info — scanner or misconfigured consumer |
| VexilRateLimited | `sum(rate(vexil_runtime_rejected_total{reason=~"rate_limited.*"}[5m])) > 5` | 10m | warn |
| VexilLoginFailures | `sum(rate(vexil_auth_logins_total{result!="ok"}[15m])) > 0.2` | 15m | warn |
| VexilBackupFailed | `time() - cnpg_collector_last_available_backup_timestamp > 2*86400` | 30m | page |

## 6. Lifecycle

- **Startup (runtime):** connect → load all environments → swap in snapshot → start `LISTEN` and the poller → `/ready` turns green. If the DB is unreachable and `VEXIL_SNAPSHOT_DIR` holds a snapshot, load it and become ready (age reported honestly); otherwise stay not-ready and retry with backoff.
- **Graceful shutdown:** on SIGTERM, `/ready` → 503; after `VEXIL_READY_DRAIN_DELAY` stop accepting connections; wait for in-flight requests up to `VEXIL_SHUTDOWN_GRACE`; close the listener and pools; exit 0. `terminationGracePeriodSeconds` (30 s) > drain delay + grace.
- `/health` is liveness only (process and event loop alive); it never checks the DB, so a DB outage never restarts healthy runtime pods.

## 7. Runbook

### 7.1 Deploy

1. Bump the image tag in the GitOps repo (`deploy/helm` values); open a PR, CI renders the chart and diffs it.
2. Merge → Argo/Flux syncs: migration Job runs first; if it fails, the rollout does not start (fix forward or revert the tag).
3. Verify: all pods ready; `vexil_snapshot_revision` equal across replicas; runtime 5xx = 0; open the admin, toggle a flag in a non-protected environment, watch it appear in `GET /flags/` within 5 s.

### 7.2 Backup

- Automatic: CNPG daily base backup + continuous WAL to S3 (PITR, 30 days). Nightly JSON export (§2.2).
- On demand before risky operations (bulk import, migration with data rewrite): `kubectl cnpg backup vexil-db` and `vexil export --all --out ./pre-change/`.
- Verify monthly: restore the latest backup into a scratch cluster (§7.3) and run `vexil shadow --reference <prod> --candidate <scratch>`; 0 diffs.

### 7.3 Restore

- **Point in time (same installation):** create a new CNPG `Cluster` with `bootstrap.recovery` from the object store and `recoveryTarget.targetTime`; point the `vexil-db-*` secrets at it (or swap the service), restart admin pods; runtime pods pick up the new DB on reconnect and reload everything (revisions may go backwards — the runtime does a full reload whenever it sees any revision lower than its own).
- **Logical (other installation or partial):** `vexil import vexil --from ./export/<project>.json --mode fresh|sync` (same idempotency rules as 08 §1.7).
- After a restore, every change after the target time is lost; the S3 JSON exports and `audit_event` of the old cluster (if still readable) show what to redo.

### 7.4 Client key rotation

Client keys are public by design (they ship in browser bundles), so rotation is about cutting off a key that is being abused, not about secrecy.

1. Admin → Environment → Keys → *Rotate client key* (`POST …/keys/client/rotate`, `key.rotate_client`), with a grace period (default 7 days). The new key becomes `client_key`; the old one moves to `previous_client_key` with `previous_client_key_expires_at` (D12.3). Both are served until then.
2. Update the key in the secrets store; redeploy consumers.
3. Watch `vexil_runtime_requests_total{key="previous"}` for that environment drop to 0.
4. Wait for the grace period, or end it now (*Expire previous key*, which sets the expiry to now). Effective on all replicas within 5 s. For an abused key, rotate with a grace period of 0.

### 7.5 Server key rotation

Server keys (`vx_s_…`) have no grace period: *Rotate server key* (`key.manage_server`) issues a new key, shown **once**, and the old one stops working within 5 s (D12.8). Deploy the backend consumer with the new key right after rotating; nothing consumes server keys today. Keys are stored hashed; a lost key cannot be recovered or revealed, only replaced.

### 7.6 Token revocation

- UI: Organisation → API tokens → *Revoke*; API: `DELETE /admin/api/v1/tokens/{id}`; CLI (break-glass, with DB access): `vexil token revoke <prefix>`.
- Effective immediately: the admin checks token state on every request (tokens are looked up by prefix + hash; no long-lived cache). Revocation is audited.
- Suspected compromise of a person: disable the user (revokes all their sessions and personal tokens; service tokens they own are suspended until reassigned), then review `GET /audit?actor=<user>` for the window.

### 7.7 Database outage

- **Runtime:** keeps serving the last snapshot; `vexil_db_up == 0`, `VexilDatabaseDown` fires. Consumers see no change. New runtime pods can start only if `VEXIL_SNAPSHOT_DIR` has a snapshot (emptyDir survives container restarts, not pod rescheduling) — avoid voluntary disruptions (node drains, deploys) during an outage.
- **Admin:** reads and writes return `503` with a clear problem type; the UI shows a banner. No flag can be changed until the DB is back — restoring the DB is the only path. There is deliberately no "edit the snapshot by hand" back door.
- **After recovery:** the listener reconnects, a full poll runs, snapshots converge; check `VexilReplicasDiverge` clears.

### 7.8 Cutover and rollback

See [08-migration.md §3](08-migration.md#3-cutover): timeline, checklist, DNS rollback and back-porting changes from the audit log.

## Open questions

- **Q1.** Resolved (D12.3): one previous client key per environment, with an expiry; no child table.
- **Q2.** Resolved (D12.1): the analytics endpoint is accepted and counted into Prometheus metrics; "last requested" comes from Prometheus via `VEXIL_PROMETHEUS_URL`.
- **Q3.** Runtime rate limits are per replica (no Redis by design). With HPA scaling, the effective global limit grows with replicas; acceptable for a protection-only limit.
