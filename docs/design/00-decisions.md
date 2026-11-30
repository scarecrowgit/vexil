# 00 · Core decisions (the shared contract)

Status: **draft for review** · every other design doc builds on this file. If a section doc disagrees with this one, this one wins until it is amended.

Vexil is a self-hosted feature flag service that is a drop-in replacement for a self-hosted Flagsmith *as far as the Flagsmith JS SDK (`@flagsmith/flagsmith` 12.x) uses it*. Consumers switch by changing the API URL or a DNS record; environment client keys are migrated unchanged.

## D1. Language and stack: Rust everywhere

| Layer | Choice | Why |
|---|---|---|
| Runtime + Admin API | Rust (stable, edition 2024), `tokio`, `axum` 0.8, `tower-http` | The runtime SLO (p99 < 20 ms at 500 rps on 2 vCPU, no DB on the hot path) is easy for Rust with plenty of headroom; one static binary; no GC pauses. |
| Database access | `sqlx` 0.8 (Postgres, rustls), compile-time checked queries, `sqlx migrate` | Plain SQL, checked against the schema in CI; `PgListener` for `LISTEN/NOTIFY`. |
| Hot-path state | `arc-swap` (`ArcSwap<Snapshot>`) | Lock-free reads; writers swap a whole new `Arc`. |
| OpenAPI | `utoipa` + `utoipa-axum`, served with Scalar UI | The spec is generated from the handlers' types, so it cannot drift. Contract-tested in CI against the committed `openapi/*.yaml`. |
| Admin UI | **Leptos 0.8, client-side rendered (CSR)**, built with Trunk to WASM, embedded into the binary with `rust-embed` | See D2. |
| Auth | `argon2` (local passwords), `totp-rs` (2FA), `openidconnect` (Google/GitHub OIDC), Postgres-backed sessions | No Redis. |
| Rate limiting | `governor` (per IP, per client key; in-process per replica) | Protection, not throttling. |
| Observability | `tracing` + JSON subscriber, `metrics` + `metrics-exporter-prometheus` | Spec §9. |
| CLI | `clap` | `vexil serve`, `vexil migrate`, `vexil import flagsmith`, `vexil shadow`, `vexil token …`, `vexil export/import`. |

### D2. Why Leptos CSR (not SSR, not Dioxus/Yew)

- **Leptos** is the most mature fine-grained-reactive Rust web framework (signals, `view!` macro, router, stores) and ships first-class axum integration if we ever need SSR.
- **CSR, not SSR**: the admin is behind a login, SEO is irrelevant, and — most importantly — the UI then talks to the backend **only through the public Admin API**. People, the UI and AI agents use the same endpoints, so RBAC and auditing are enforced in exactly one place. Leptos server functions are deliberately **not** used.
- Shared code: the `vexil-core` crate (types, evaluation, segment matching, value validation) compiles to WASM, so the segment-editor preview and "what does identity X see" can run client-side with the exact same code as the runtime, and the UI also shows the server's `/evaluate` answer as the source of truth.
- Project skills: `.claude/skills/leptos` (Leptos 0.8 guide) and `.claude/skills/leptos-knowledge-patch` (0.7→0.8 breaking changes).

## D3. Workspace layout

```
crates/
  vexil-core/      # no IO. Domain types, ValueKind, value validation, segment rules,
                   # evaluation engine, EnvironmentDocument (snapshot) format. wasm-compatible.
  vexil-store/     # sqlx repositories, migrations, audit writer, revision bump + NOTIFY
  vexil-runtime/   # axum router: Flagsmith-compatible /api/v1/*, snapshot cache, listener
  vexil-admin/     # axum router: /admin/api/v1/*, auth, sessions, RBAC, OpenAPI
  vexil-import/    # Flagsmith importer (from pg dump or Admin API) + shadow diff tool
  vexil-ui/        # Leptos CSR app (Trunk). Depends on vexil-core and a generated API client
  vexil/           # the binary: clap CLI, config, wiring, embedded UI assets
migrations/        # sqlx migrations (single source of truth for the schema)
openapi/           # runtime.yaml, admin.yaml (generated, committed, diffed in CI)
deploy/helm/       # chart values
```

## D4. Process model and ports

One image, one binary, stateless, ≥ 2 replicas. `VEXIL_MODE=all|runtime|admin` (default `all`).

| Listener | Default | Serves |
|---|---|---|
| Runtime | `:8080` | `/api/v1/flags/`, `/api/v1/identities/`, `/api/v1/environment-document/`, `/health`, `/ready` |
| Admin | `:8081` | `/admin/api/v1/*`, `/admin/openapi.json`, `/admin/docs`, UI static files at `/` |
| Metrics | `:9090` | `/metrics` |

Runtime and admin can run as separate Deployments from the same image, so the admin host can sit behind an allow list / Cloudflare Access while the runtime host is public. The runtime never accepts session cookies or API tokens; the admin never accepts client keys.

## D5. Snapshot model (hot path has zero DB queries)

- Each environment compiles to an immutable `EnvironmentDocument` (in `vexil-core`): features with their environment state, segments used by overrides (rules pre-compiled, regexes pre-built), segment overrides sorted by `priority`, identity overrides in a `HashMap<identifier, Vec<Override>>`, plus the pre-serialised `/flags/` response body and its ETag.
- The process holds `ArcSwap<Snapshot>` where `Snapshot = HashMap<ClientKey, Arc<EnvironmentDocument>>` (+ server-key index).
- **Revision**: every admin write runs in one transaction that bumps `environment.revision` for each affected environment (a project-level change such as a segment rule or feature rename bumps every environment of the project) and calls `pg_notify('vexil_env_changed', '<env_id>:<revision>')`. Notifications are delivered on commit.
- **Propagation**: each replica keeps a `PgListener`; on a notification it reloads that environment and swaps the snapshot. Safety net: poll `SELECT id, revision FROM environment` every 2 s and on every listener reconnect. Target: a change is live on every replica in ≤ 5 s (normally < 100 ms).
- **Degradation**: if Postgres is down the runtime keeps serving the last snapshot; `/ready` stays green as long as a snapshot exists and its age is below `VEXIL_SNAPSHOT_MAX_AGE` (default: unlimited). Optional on-disk snapshot (`VEXIL_SNAPSHOT_DIR`) lets a fresh replica start while the DB is down.

## D6. Evaluation (summary — full spec in 03-evaluation.md)

Precedence: identity override → segment override (lowest `priority` wins; ties → lowest override id) → environment state. Traits come from the request and are never stored. `POST /identities/` writes nothing. Only identities that have overrides exist in the DB.

## D7. Identifiers and naming

- Primary keys: `bigint generated by default as identity`. The importer **preserves Flagsmith ids** for projects, environments, features and segments (so `feature.id` in SDK responses does not change), then restarts sequences above the max.
- Feature name regex: `^[a-z][a-z0-9_]{1,99}$`, unique per project (case-sensitive).
- Environment slug: `^[a-z0-9][a-z0-9-]{0,62}$`, unique per project.
- Client key: imported as-is; new ones are `vx_c_` + 22 random base62 chars. Server key: `vx_s_` + 32 chars, stored only as SHA-256 hash; client keys are stored in clear (they are public by nature).
- API token: `vx_t_` + 40 chars, shown once, stored as SHA-256 hash with an 8-char lookup prefix.
- Timestamps: `timestamptz`, UTC, RFC 3339 on the wire.

## D8. Value kinds and wire format

`value_kind ∈ boolean_only | bool | int | percent | string | json`.

| value_kind | stored (`jsonb`) | Flagsmith wire `feature_state_value` |
|---|---|---|
| boolean_only | `null` | `null` |
| bool | JSON `true`/`false` (D12.2) | JSON boolean |
| int | JSON number (i64) | number |
| percent | JSON number 0..=100 | number |
| string | JSON string | string |
| json | any JSON value, validated against the optional JSON Schema | **string** (compact JSON text), as Flagsmith returns today |

Values are kept when a flag is turned off, so it comes back with the value it had.

## D9. Admin API conventions

- Prefix `/admin/api/v1`. JSON only. Errors are RFC 9457 `application/problem+json` with a stable `type` slug.
- Auth: session cookie (UI, `SameSite=Strict`, CSRF via double-submit header `X-Vexil-CSRF`) **or** `Authorization: Bearer vx_t_…`.
- Every mutable object has `version: i64`. Responses carry `ETag: "<version>"`. Writes to existing objects **require** `If-Match` (428 if missing, 412 on mismatch).
- Every write appends an `audit_event` in the same transaction, with actor, `before`/`after`, IP, user agent and an optional `comment` (required for `protected` environments).
- Lists are cursor-paginated (`?cursor=&limit=`, max 500).
- Resources are addressed by **project slug, environment slug and feature name**, not numeric ids, so agents can write readable calls: `/admin/api/v1/projects/site/features/wallet_credit_exchange/states/prod`.

## D10. Roles (summary — full matrix in 06-rbac-security.md)

- Org roles: `owner`, `admin`, `member`, `viewer`.
- Project/environment roles (override the org role, environment-level beats project-level): `admin`, `editor`, `toggler`, `viewer`.
- Tokens have a scope (projects, environments, `read`/`write`, role ceiling) and can never exceed their owner's rights at use time (effective = min(token scope, owner's current rights)).

## D11. Public-repository hygiene

This repository is public. Design docs use generic names only: projects `site` and `admin`, brands `brand-a`, `brand-b`, `brand-c`, identities `brand:a`, `app:admin`, `user:{id}`, example flags such as `wallet_credit_exchange`, `checkout_ab`, `promo_video_url`, `new_locales`. No real hostnames, IPs, company or product names, people's names, or real data volumes beyond round load figures.

## D12. Cross-document resolutions (after the first review round)

1. **The runtime never writes to Postgres.** Its DB role has `SELECT` + `LISTEN` only. There is no `feature_usage` table. "Last requested" comes from Prometheus: the admin's stale-flag report queries `VEXIL_PROMETHEUS_URL` (optional) for per-environment request counters and, when consumers enable SDK analytics, for per-flag read counters from `POST /api/v1/analytics/flags/` (accepted, counted in memory, exported as metrics). Without Prometheus the column shows "unknown".
2. **Value kind `bool`** is added (stored as JSON `true/false`, sent on the wire as a JSON boolean) for Flagsmith states that hold boolean values. `boolean_only` still means "no value".
3. **Client-key rotation with a grace period**: `environment.previous_client_key` + `previous_client_key_expires_at`; the snapshot indexes both keys until expiry.
4. **Legacy names**: `feature.legacy_name boolean` exempts an imported name from the regex (decided per name in `import-decisions.yaml`); the UI shows a badge and offers a rename. Aliases are out of the MVP.
5. **Archive ≠ remove**: an archived flag keeps being served to SDKs with its current state (so `hasFeature(…, {fallback:true})` never flips), is hidden from the default UI views, and can be **deleted** only after it has been archived for `archive_min_days` (default 30). Deleting removes it from SDK responses.
6. **Service accounts**: `app_user.kind = 'service'`, one per AI agent, no sign-in. Service tokens belong to a service account, not to the admin who created it. A token's scope is one `max_role` plus a list of projects/environments and `read|write`; mixed needs use two tokens.
7. **Org `owner`/`admin` are `admin` in every project/environment**; bindings cannot lower them. Extra permissions: `org.manage`, `org.transfer_ownership`.
8. **Server keys are never revealable**: stored hashed, shown once on creation/rotation. The permission is `key.manage_server` (issue, rotate, see prefix/metadata).
9. **Lockout**: 5 failed attempts → 15 min lock (org setting).
10. **Accepted API additions from the UI design**: role names in `GET /me/permissions`, a `feature.create` op in `POST /changes`, `POST /audit/groups/{group_id}/revert`. Deferred: access requests, "ping owner", a shadow-diff endpoint (CLI only), an explicit `none` binding.

## Document map

| Doc | Content |
|---|---|
| 00-decisions.md | This file |
| 01-architecture.md | Components, request flows, snapshot lifecycle, failure modes |
| 02-data-model.md + `migrations/0001_init.sql` | Postgres schema |
| 03-evaluation.md | Evaluation algorithm, segment operators, value semantics |
| 04-runtime-api.md + `openapi/runtime.yaml` | Flagsmith-compatible API, SDK compatibility notes |
| 05-admin-api.md + `openapi/admin.yaml` | Admin API for people and agents |
| 06-rbac-security.md | Roles × actions matrix, tokens, sign-in, audit integrity |
| 07-admin-ui.md | Leptos UI: screens, components, state |
| 08-migration.md | Flagsmith importer, shadow diff, cutover, rollback |
| 09-operations.md | Config, Helm, metrics, logs, runbook |
| 10-testing.md | Test strategy, acceptance criteria mapping |
