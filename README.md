# Vexil

A self-hosted feature flag service, written in Rust, that is a **drop-in replacement for a self-hosted Flagsmith**, to the extent that the Flagsmith JS SDK (`@flagsmith/flagsmith` 12.x) uses it. Consumers switch by changing the API URL (or a DNS record). Environment client keys are migrated unchanged.

> **Status: design.** This repository currently holds the design: architecture, database schema, OpenAPI contracts, RBAC matrix, UI spec and migration plan. Code comes after the design is agreed.

## Why

- **Wire-compatible runtime**: `GET /api/v1/flags/` and `GET|POST /api/v1/identities/`, the same JSON, the same keys.
- **Fast and stateless**: each replica evaluates flags from an in-memory snapshot. Zero database queries and zero writes on the hot path. Target: p99 < 20 ms at 500 rps on 2 vCPU. Changes reach every replica in ≤ 5 s via Postgres `LISTEN/NOTIFY`.
- **Identities are not stored**: traits come with the request, and only identities that have overrides exist in the database.
- **Built for people and AI agents**: a typed Admin API (OpenAPI) with real RBAC (`owner/admin/member/viewer` for the org, `admin/editor/toggler/viewer` for projects and environments), scoped per-agent tokens, optimistic concurrency (`If-Match`), atomic multi-project changes, `/evaluate` with reasons, and an immutable audit log with diffs.
- **One dependency**: Postgres. No Redis.

## Stack

Rust throughout: `axum` + `tokio` + `sqlx` + `arc-swap` for the server, `utoipa` for OpenAPI, and **Leptos 0.8 (CSR, WASM)** for the admin UI, embedded into the same binary. See [docs/design/00-decisions.md](docs/design/00-decisions.md) for the rationale.

## Design documents

| | |
|---|---|
| [00 · Decisions](docs/design/00-decisions.md) | The shared contract: stack, layout, conventions |
| [01 · Architecture](docs/design/01-architecture.md) | Components, flows, snapshot lifecycle, failure modes |
| [02 · Data model](docs/design/02-data-model.md) · [`migrations/0001_init.sql`](migrations/0001_init.sql) | Postgres schema |
| [03 · Evaluation](docs/design/03-evaluation.md) | Precedence, segment operators, value types |
| [04 · Runtime API](docs/design/04-runtime-api.md) · [`openapi/runtime.yaml`](openapi/runtime.yaml) | Flagsmith-compatible API and SDK notes |
| [05 · Admin API](docs/design/05-admin-api.md) · [`openapi/admin.yaml`](openapi/admin.yaml) | API for people and agents |
| [06 · RBAC and security](docs/design/06-rbac-security.md) | Roles × permissions, tokens, sign-in, audit |
| [07 · Admin UI](docs/design/07-admin-ui.md) | Leptos screens and flows |
| [08 · Migration](docs/design/08-migration.md) | Flagsmith importer, shadow diff, cutover |
| [09 · Operations](docs/design/09-operations.md) | Config, Helm, metrics, runbook |
| [10 · Testing](docs/design/10-testing.md) | Test strategy and acceptance criteria |

## Non-goals (for now)

Multivariate flags and Flagsmith percentage splits, experiments and analytics, webhooks and integrations, realtime/SSE, scheduled changes, multiple organisations, billing. The design leaves extension points for webhooks and scheduled changes.

## License

[MIT](LICENSE). The bundled agent skills under `.claude/skills/` keep their own licenses (see each `SKILL.md`).
