# 05 · Admin API

Status: **draft for review**. Builds on [00-decisions.md](00-decisions.md) (D9 conventions, D10 roles, D11 naming). Machine-readable contract: [`openapi/admin.yaml`](../../openapi/admin.yaml). Role → permission mapping: [06-rbac-security.md](06-rbac-security.md). Evaluation semantics: [03-evaluation.md](03-evaluation.md).

The Admin API is the **only** write path into Vexil. The Leptos UI, the CLI and AI agents all use it, so RBAC, validation, optimistic concurrency and auditing live in exactly one place.

---

## 1. Canonical permission list

Every endpoint below names exactly one permission (or a rule combining two). The RBAC doc maps roles onto these names; **the names are stable** — add new ones, never rename.

A permission has a **scope level**: it is checked against the org, a project, or an environment. Project/environment role bindings override the org role (06-rbac-security.md).

| Permission | Level | Grants |
|---|---|---|
| `org.read` | org | See the organisation, the project list (filtered to readable projects), member names for owner pickers |
| `org.manage` | org | Change organisation settings: name, sign-in policy (2FA, OIDC domains), session lifetimes, lockout, invite TTL, audit retention, `archive_min_days` |
| `org.transfer_ownership` | org | Grant or revoke the org `owner` role, transfer ownership |
| `member.read` | org | List members, invites, role bindings |
| `member.manage` | org | Invite, remove, disable members; change org roles; create/delete project and environment role bindings |
| `project.create` | org | Create projects, import a project from an export, run the Flagsmith importer |
| `project.read` | project | See a project, its environments (without keys), features, segments, states, overrides |
| `project.manage` | project | Rename, delete a project; change project settings |
| `environment.manage` | project | Create, update, clone, delete environments; set `protected` and `approval_required` |
| `key.read_client` | environment | Read the environment's client key |
| `key.manage_server` | environment | See server-key metadata (prefix, created), issue/rotate/delete a server key. The secret is shown **once** on issue/rotate and can never be revealed again (D12.8) |
| `key.rotate_client` | environment | Rotate the client key (with grace period), end a grace period early |
| `feature.create` | project | Create features |
| `feature.edit` | project | Edit description, owners, value kind, value schema |
| `feature.archive` | project | Archive / unarchive features |
| `feature.delete` | project | Hard-delete a feature archived for at least `archive_min_days` (D12.5) |
| `segment.write` | project | Create, update, delete segments |
| `state.toggle` | environment | Change `enabled` of a feature state |
| `state.edit_value` | environment | Change `value` of a feature state |
| `segment_override.write` | environment | Create, update, delete, reorder segment overrides |
| `identity_override.write` | environment | Create, update, delete identity overrides |
| `evaluate.run` | environment | `POST /evaluate`, segment test with traits |
| `audit.read` | project | Read audit events for the project (org-level events need `member.read`) |
| `audit.revert` | — | Not a separate grant: reverting an audit event requires the permission of the original action |
| `export.read` | project | Export a project as JSON |
| `change_request.create` | environment | Open a change request on an environment with `approval_required` |
| `change_request.approve` | environment | Approve / reject someone else's change request |
| `token.manage_own` | org | Create, list, revoke your own personal tokens |
| `token.manage_service` | org | Create, list, revoke tokens owned by service accounts (agents, CI) |
| `token.manage_all` | org | List and revoke any token in the organisation |
| `report.read` | project | Stale-flag report, matrix, usage data (`last requested`, read from Prometheus — D12.1) |

Read access to everything in a project (`project.read`) is a precondition for any project/environment permission: a binding that grants `state.toggle` implies `project.read`.

Org `owner` and `admin` hold the project `admin` role in every project and environment; bindings cannot lower them (D12.7). `org.transfer_ownership` is `owner`-only.

---

## 2. Conventions (recap of D9, plus details)

- **Base URL** `https://<admin-host>/admin/api/v1`. JSON (`application/json; charset=utf-8`) in and out.
- **Auth**: session cookie `vexil_session` (UI) or `Authorization: Bearer vx_t_…`. Cookie-authenticated **unsafe** requests must send `X-Vexil-CSRF` equal to the `vexil_csrf` cookie; bearer requests need no CSRF header. A client/server environment key is **never** accepted here (401).
- **Addressing**: `{project}` = project slug, `{env}` = environment slug, `{feature}` = feature name, `{segment}` = segment name, `{identifier}` = identity identifier, percent-encoded (`user%3A42`; a raw `:` is also accepted).
- **Optimistic concurrency**: every mutable object has `version` (int64, starts at 1, +1 on every write). `GET` returns `ETag: "<version>"`. `PATCH`, `PUT` on an existing object, and `DELETE` **require** `If-Match: "<version>"` → `428 precondition-required` if missing, `412 version-mismatch` if stale (the body contains the current object). `PUT` that creates an object requires `If-None-Match: *` or no precondition header. `If-Match: *` is rejected (422) — agents must read before they write.
- **Comments**: every write body accepts an optional `comment` (≤ 1000 chars) that lands in the audit event. Writes that touch a `protected` environment **require** it → `422 comment-required`.
- **Protected + approval**: if the environment has `approval_required=true`, direct writes to it return `409 approval-required` with a hint to use `/change-requests` (§15).
- **Pagination**: `?limit=` (default 100, max 500) and `?cursor=`. Responses: `{ "items": [...], "next_cursor": "opaque" | null }`. Cursors are opaque, stable under inserts.
- **Errors**: RFC 9457 `application/problem+json`:

```json
{
  "type": "https://vexil.dev/problems/version-mismatch",
  "title": "Version mismatch",
  "status": 412,
  "detail": "feature state site/checkout_ab/prod is at version 8, If-Match was 7",
  "instance": "/admin/api/v1/projects/site/features/checkout_ab/states/prod",
  "current": { "...": "current object" },
  "request_id": "01JDZ6..."
}
```

| `type` slug | Status | When |
|---|---|---|
| `unauthenticated` | 401 | No/expired session, unknown/revoked/expired token |
| `totp-required` | 401 | Password ok, second factor pending |
| `forbidden` | 403 | Authenticated but lacks the permission; `detail` names the permission and scope |
| `not-found` | 404 | Object missing **or** not readable by the caller (no existence leaks) |
| `already-exists` | 409 | Unique name/slug clash |
| `approval-required` | 409 | Environment requires a change request |
| `invalid-state` | 409 | e.g. deleting a non-archived feature, applying an unapproved change request |
| `version-mismatch` | 412 | Stale `If-Match` / `expected_version` |
| `validation-failed` | 422 | Body/schema errors; `errors: [{path, message}]` |
| `invalid-name` | 422 | Feature/segment/env name fails regex |
| `value-invalid` | 422 | Value does not fit `value_kind` or JSON Schema |
| `comment-required` | 422 | Protected environment write without comment |
| `precondition-required` | 428 | Write to existing object without `If-Match` |
| `rate-limited` | 429 | Login throttle, per-token throttle; `Retry-After` set |

- **Audit**: every successful write inserts one `audit_event` per changed object **in the same transaction**; a multi-object request shares one `group_id` — the Postgres transaction id (`audit_event.xact_id`, a decimal string), so "one request = one transaction = one group". Responses to writes include header `Vexil-Audit-Group: <xact id>`.
- **Propagation**: write responses include `Vexil-Revision: <env_slug>=<revision>,...` for affected environments; the runtime serves that revision on every replica within ≤ 5 s.
- **Request id**: `X-Request-Id` accepted and echoed (generated if absent).

### Common object shapes

```jsonc
// User reference (owners, actors)
{ "id": 12, "email": "dev@example.com", "name": "Dev One" }

// Feature
{
  "id": 431, "project": "site", "name": "checkout_ab",
  "description": "A/B of the new checkout. Value = % in group B.",
  "owners": [{ "id": 12, "email": "dev@example.com", "name": "Dev One" }],
  "value_kind": "percent",            // boolean_only | bool | int | percent | string | json
  "value_schema": null,
  "legacy_name": false,               // true only for imported names kept verbatim (D12.4)
  "archived": false, "archived_at": null, "deletable_after": null,  // archived_at + archive_min_days
  "created_at": "2026-11-02T10:12:00Z", "created_by": { "id": 12, "email": "dev@example.com", "name": "Dev One" },
  "updated_at": "2026-11-20T08:00:00Z", "version": 4
}

// Feature state (feature × environment)
{
  "project": "site", "feature": "checkout_ab", "environment": "prod",
  "enabled": true, "value": 20,
  "segment_overrides_count": 1, "identity_overrides_count": 0,
  "updated_at": "2026-11-28T14:03:11Z", "updated_by": { "kind": "token", "id": 7, "name": "agent-reports" },
  "version": 9
}
```

---

## 3. Resource tree

```
/admin/api/v1
├── auth/ login · login/totp · oidc/{provider}/start · oidc/{provider}/callback · logout · logout-everywhere
├── invites/{token}/accept                       (public, invite token = credential)
├── org · org/transfer-ownership
├── me · me/permissions · me/password · me/totp · me/sessions
├── members · members/{user_id}
├── invites · invites/{id}
├── service-accounts · service-accounts/{user_id}
├── tokens · tokens/{id}
├── projects
│   └── {project}
│       ├── role-bindings/{user_id}
│       ├── environments
│       │   └── {env}
│       │       ├── clone · keys · keys/client/rotate · keys/client/previous · keys/server/rotate
│       │       ├── role-bindings/{user_id}
│       │       ├── states                         (all features in this env)
│       │       └── identities · identities/{identifier}
│       ├── features
│       │   └── {feature}
│       │       ├── archive · unarchive
│       │       └── states · states/{env}
│       │           ├── segment-overrides · segment-overrides/{segment} · segment-overrides/reorder
│       │           └── identity-overrides · identity-overrides/{identifier}
│       ├── segments · segments/{segment} · segments/{segment}/test · segment-test
│       ├── matrix
│       ├── reports/stale
│       └── export · import
├── project-imports                              (create a project from an export)
├── imports/flagsmith · imports/{id} · imports/{id}/apply
├── changes                                      (atomic multi-object write)
├── change-requests · change-requests/{id} · …/approve · …/reject · …/apply
├── evaluate
└── audit · audit/{id} · audit/{id}/revert · audit/groups/{group_id}/revert
```

---

## 4. Authentication and the current user

| Method | Path | Permission | Notes |
|---|---|---|---|
| POST | `/auth/login` | public | `{email, password}`. Sets `vexil_session` + `vexil_csrf` cookies, or returns `{status:"totp_required", challenge}` (no session yet). Per-account lockout after 5 failures for 15 min (org setting, initial values from `VEXIL_LOGIN_MAX_FAILURES` / `VEXIL_LOGIN_LOCKOUT`; D12.9) and per-IP throttle → 429. Same error for unknown email and wrong password. |
| POST | `/auth/login/totp` | challenge | `{challenge, code}` (6 digits or a recovery code). Challenge TTL 5 min, 5 attempts. |
| GET | `/auth/oidc/{provider}/start` | public | `provider ∈ google, github` (configured ones only). 302 to the IdP with PKCE + state. `?next=/projects/site`. |
| GET | `/auth/oidc/{provider}/callback` | public | Matches an existing member by verified email (or a pending invite); otherwise 403 — no public sign-up. If the user has TOTP enabled and `VEXIL_OIDC_REQUIRE_TOTP=true`, continues with a TOTP challenge. |
| POST | `/auth/logout` | session | Revokes the current session. |
| POST | `/auth/logout-everywhere` | session | Revokes all sessions of the caller (tokens unaffected). |
| POST | `/invites/{token}/accept` | invite token | `{name, password}` or `{oidc_provider}` → creates the user with the invite's org role and bindings; signs in. |
| GET | `/me` | any authenticated | User or token principal: `{kind, user, token?, org_role, totp_enabled, session_expires_at}` |
| PATCH | `/me` | any user | `{name}` (If-Match on user version) |
| POST | `/me/password` | user | `{current_password, new_password}`; revokes other sessions |
| POST | `/me/totp` | user | Enroll: returns `{secret, otpauth_uri, recovery_codes[10]}`; inactive until confirmed |
| POST | `/me/totp/confirm` | user | `{code}` → enabled |
| DELETE | `/me/totp` | user | `{code or password}` → disabled (blocked if org policy `require_totp`) |
| GET | `/me/sessions` | user | List own sessions (created, last seen, IP, UA); `DELETE /me/sessions/{id}` revokes one |
| GET | `/me/permissions` | any authenticated | Effective role names and permissions, used by the UI to render Editor/Toggler/Viewer views |

`GET /me/permissions?project=site`:

```json
{
  "org_role": "member",
  "org": ["org.read", "token.manage_own"],
  "projects": {
    "site": {
      "role": "editor",
      "project": ["project.read", "feature.create", "feature.edit", "segment.write", "audit.read", "report.read", "export.read"],
      "environments": {
        "dev":   { "role": "editor", "permissions": ["state.toggle", "state.edit_value", "segment_override.write", "identity_override.write", "evaluate.run", "key.read_client"] },
        "prod":  { "role": "viewer", "permissions": ["evaluate.run"] }
      }
    }
  }
}
```

`role` is the **effective** role after resolution (environment binding → project binding → org role; 06-rbac-security.md), so the UI can label views without re-implementing the rules. For a token principal, the result is the token's **effective** set (scope ∩ owner's current rights) and `role` is capped by the token's `max_role`.

---

## 5. Members, invites, role bindings

| Method | Path | Permission |
|---|---|---|
| GET | `/org` | `org.read` — name and settings (`require_2fa`, `oidc_allowed_domains`, session TTLs, `lockout_threshold` = 5, `lockout_duration` = 15 min, `invite_default_ttl`, `audit_retention`, `archive_min_days` = 30) |
| PATCH | `/org` | `org.manage`; If-Match |
| POST | `/org/transfer-ownership` | `org.transfer_ownership` — `{user_id, demote_self_to: admin\|member}` |
| GET | `/members` | `member.read` (with `org.read` only: `id, name, email` for owner pickers) |
| GET | `/members/{user_id}` | `member.read` |
| PATCH | `/members/{user_id}` | `member.manage` — `{org_role?, disabled?}`; If-Match. Granting/revoking `owner` needs `org.transfer_ownership` (owner only); the last owner cannot be demoted (409 `invalid-state`). Disabling revokes sessions and suspends the user's tokens. |
| DELETE | `/members/{user_id}` | `member.manage`; If-Match. Tokens owned by the user are revoked. Service accounts are managed in §20. |
| GET | `/invites` | `member.read` |
| POST | `/invites` | `member.manage` — `{email?, org_role: admin|member|viewer, grants?: [{project, environment?, role}], ttl_hours (≤ 168, default 72)}` → `{id, url, expires_at}`; the URL is shown once. `email` omitted = anyone with the link (single use). Invites can never grant `owner`, nor any role above the inviter's. |
| DELETE | `/invites/{id}` | `member.manage` |
| GET | `/projects/{project}/role-bindings` | `member.read` — project and environment bindings of the project |
| PUT | `/projects/{project}/role-bindings/{user_id}` | `member.manage` — `{role: admin|editor|toggler|viewer}` |
| DELETE | `/projects/{project}/role-bindings/{user_id}` | `member.manage` |
| PUT | `/projects/{project}/environments/{env}/role-bindings/{user_id}` | `member.manage` — `{role}` |
| DELETE | `/projects/{project}/environments/{env}/role-bindings/{user_id}` | `member.manage` |

Example — developer is Editor on the project but Viewer on prod:

```http
PUT /admin/api/v1/projects/site/role-bindings/12
{ "role": "editor", "comment": "joins the checkout squad" }

PUT /admin/api/v1/projects/site/environments/prod/role-bindings/12
{ "role": "viewer" }
```

---

## 6. Projects

| Method | Path | Permission |
|---|---|---|
| GET | `/projects` | `org.read` (only readable projects are listed) |
| POST | `/projects` | `project.create` — `{slug, name, description?}` → 201. The creator gets a project `admin` binding unless already org owner/admin. |
| GET | `/projects/{project}` | `project.read` — includes `environments[]` (slug, name, protected, approval_required, revision, `client_key` **omitted**) |
| PATCH | `/projects/{project}` | `project.manage` — `{name?, description?}` (slug immutable) |
| DELETE | `/projects/{project}` | `project.manage` — requires `?confirm=<slug>`; refuses (409) if any environment had runtime traffic in the last 7 days unless `?force=true`. Soft delete; purge after 30 days. |

---

## 7. Environments and keys

| Method | Path | Permission |
|---|---|---|
| GET | `/projects/{project}/environments` | `project.read` |
| POST | `/projects/{project}/environments` | `environment.manage` — `{slug, name, protected?: false, approval_required?: false, client_key?: string}`. `client_key` only accepted from `project.create` holders (migration use); otherwise generated `vx_c_…`. New env starts with every feature `enabled=false`, `value=null` (or copy with `clone`). |
| GET | `/projects/{project}/environments/{env}` | `project.read` |
| PATCH | `/projects/{project}/environments/{env}` | `environment.manage` — `{name?, description?, ui_group?, sort_order?, protected?, approval_required?, trait_allowlist?: string[] \| null}`. `ui_group` groups columns in the UI matrix (e.g. `brand-a`).. Turning `protected` **off** on an env requires a comment. |
| DELETE | `/projects/{project}/environments/{env}` | `environment.manage`; If-Match; `?confirm=<slug>`; protected envs cannot be deleted (unprotect first). |
| POST | `/projects/{project}/environments/{env}/clone` | `environment.manage` — `{slug, name, include: ["states","segment_overrides","identity_overrides"]}` → 201 new env with a fresh client key |
| GET | `/projects/{project}/environments/{env}/keys` | `key.read_client` for `client_key` and `previous_client_key` (+ `previous_client_key_expires_at`); with `key.manage_server` also `server_key: {prefix, created_at} \| null` — never the secret |
| POST | `/projects/{project}/environments/{env}/keys/client/rotate` | `key.rotate_client` — `{grace_hours: 0..720 (default 168), comment}`. The old key moves to `previous_client_key` and keeps working until `previous_client_key_expires_at`; both keys are in the snapshot (D12.3). Rotating again while a previous key exists replaces it (409 unless `force: true`). |
| DELETE | `/projects/{project}/environments/{env}/keys/client/previous` | `key.rotate_client`; If-Match — ends the grace period now |
| POST | `/projects/{project}/environments/{env}/keys/server/rotate` | `key.manage_server` — `{comment}` → `{server_key: "vx_s_…"}` **shown once**, the old server key stops working immediately; stored as SHA-256 only and never revealable (D12.8). `DELETE …/keys/server` removes it. |

Every key read with `key.read_client` is audited (`action: environment_key.view`) — client keys are public by nature but the audit trail shows who looked.

```json
// GET /projects/site/environments/prod/keys  (as project admin)
{
  "client_key": "ser_xxxxxxxxxxxxxxxxxxxxxx",
  "previous_client_key": "ser_yyyyyyyyyyyyyyyyyyyyyy",
  "previous_client_key_expires_at": "2026-12-07T09:00:00Z",
  "server_key": { "prefix": "vx_s_k3Jd", "created_at": "2026-10-01T09:00:00Z" }
}
```

---

## 8. Features

| Method | Path | Permission |
|---|---|---|
| GET | `/projects/{project}/features` | `project.read` |
| POST | `/projects/{project}/features` | `feature.create` |
| GET | `/projects/{project}/features/{feature}` | `project.read` — includes `states` for every env readable by the caller |
| PATCH | `/projects/{project}/features/{feature}` | `feature.edit` — `{description?, owners?: [user_id], value_kind?, value_schema?, name?}` (`name` only for `legacy_name` features, see below) |
| POST | `/projects/{project}/features/{feature}/archive` | `feature.archive`; If-Match |
| POST | `/projects/{project}/features/{feature}/unarchive` | `feature.archive`; If-Match |
| DELETE | `/projects/{project}/features/{feature}` | `feature.delete`; If-Match; only features archived for at least `archive_min_days` (org setting, default 30) — `409 invalid-state` otherwise, with `deletable_after` |

**List filters**: `q` (substring of name/description), `owner` (user id or `me`), `value_kind`, `archived` (`false` default, `true`, `all`), `unchanged_days=N` (no state change in any env for N days), `on_everywhere=true` (enabled in every env, and if `percent` then 100), `include=states` (embed states for listed envs; use the matrix endpoint for a full grid).

**Create**:

```http
POST /admin/api/v1/projects/site/features
{
  "name": "promo_video_url",
  "description": "Hero video on the landing page",
  "owners": [12],
  "value_kind": "string",
  "value_schema": { "type": "string", "format": "uri", "pattern": "\\.mp4$" },
  "initial_states": { "dev": { "enabled": true, "value": "https://cdn.example.com/a.mp4" } },
  "comment": "landing refresh"
}
→ 201 Feature   (ETag: "1")
```

- `name` must match `^[a-z][a-z0-9_]{1,99}$` → `422 invalid-name` (the message suggests a fixed name, e.g. `account_page_enabled.` → `account_page_enabled`).
- A state row is created in **every** environment of the project (`enabled=false`, `value=null` unless `initial_states` says otherwise). `initial_states` for a protected env needs `state.toggle`/`state.edit_value` there and a comment.
- **Names are immutable** — consumers reference flags by name. To rename, create the new flag and archive the old one. The one exception is a `legacy_name` feature (an imported name kept verbatim, D12.4): `PATCH {name}` to a valid name clears `legacy_name`; it is audited and bumps every environment of the project, and the UI warns that consumers must already read the new name. The API never sets `legacy_name`.
- Changing `value_kind` validates every existing state/override value against the new kind (or the new schema); failures → `422 value-invalid` listing the offending `{environment, scope, value}`. `int → percent` is allowed if all values are in 0..100.
- Archiving keeps states and overrides **and keeps serving the feature unchanged** to SDKs (D12.5), so `hasFeature(…, {fallback:true})` never flips. It hides the feature from default lists, makes it read-only until unarchived, and starts the `archive_min_days` clock for deletion. Deletion is what removes it from SDK responses. Both are audited; archive is revertible.

---

## 9. Feature states

| Method | Path | Permission |
|---|---|---|
| GET | `/projects/{project}/features/{feature}/states` | `project.read` |
| GET | `/projects/{project}/features/{feature}/states/{env}` | `project.read` — includes `segment_overrides[]` and `identity_overrides_count` |
| PATCH | `/projects/{project}/features/{feature}/states/{env}` | `state.toggle` if `enabled` is present **and** `state.edit_value` if `value` is present (both if both); If-Match |
| GET | `/projects/{project}/environments/{env}/states` | `project.read` — every feature's state in one env (agent reports); archived ones with `?archived=all`. `?format=flagsmith` always includes archived features, exactly as the runtime serves them |

```http
PATCH /admin/api/v1/projects/site/features/checkout_ab/states/prod
If-Match: "9"
{ "enabled": true, "value": 50, "comment": "ramp B to 50%" }
→ 200 FeatureState (version 10, ETag "10")
```

- `value` is validated against `value_kind` (D8) and `value_schema`; `percent` must be an integer 0..100. `bool` takes JSON `true`/`false`. `null` is only valid for `boolean_only`, or for any kind when explicitly clearing (then the SDK gets `feature_state_value: null`).
- A no-op patch (same values) returns 200 with the unchanged version and writes no audit event.
- `GET …/environments/{env}/states` supports `?format=flagsmith` returning the exact array the runtime would serve on `GET /api/v1/flags/` (handy for diffing), and `?include=overrides`.

---

## 10. Atomic multi-object changes

`POST /admin/api/v1/changes` applies a list of operations **all-or-nothing** in one transaction, across projects and environments, with one audit `group_id`. Each op is checked against the caller's permissions as if sent individually; any failure rolls back everything and returns the first error with `op_index`.

| Op | Fields | Permission |
|---|---|---|
| `create_feature` | `project, name, value_kind, description?, owners?, value_schema?, initial_states?` (same body as `POST …/features`) | `feature.create` (+ §9 permissions for `initial_states`) |
| `set_state` | `project, feature, environment, enabled?, value?, expected_version` | as §9 |
| `set_segment_override` | `project, feature, environment, segment, enabled, value?, priority?, expected_version?` (absent = create) | `segment_override.write` |
| `delete_segment_override` | `project, feature, environment, segment, expected_version` | `segment_override.write` |
| `set_identity_override` | `project, feature, environment, identifier, enabled, value?, comment?, expires_at?, expected_version?` | `identity_override.write` |
| `delete_identity_override` | `project, feature, environment, identifier, expected_version` | `identity_override.write` |

`expected_version` is mandatory for ops on existing objects (same rule as `If-Match`). Ops run in order, so a `create_feature` can be followed by `set_state` ops on the new feature in the same request (their `expected_version` is `1`). Typical use: create the same flag in the site and admin projects and turn it on in both in one transaction. `dry_run: true` validates, checks permissions and returns the per-op diff without committing — the UI's protected-environment confirmation modal uses it to show the diff.

```http
POST /admin/api/v1/changes
{
  "comment": "launch credit exchange on site and admin",
  "dry_run": false,
  "ops": [
    { "op": "set_state", "project": "site",  "feature": "wallet_credit_exchange", "environment": "prod",       "enabled": true, "expected_version": 3 },
    { "op": "set_state", "project": "admin", "feature": "wallet_credit_exchange", "environment": "production", "enabled": true, "expected_version": 5 }
  ]
}
→ 200
{
  "group_id": "48151623",
  "applied": true,
  "results": [
    { "op_index": 0, "version": 4, "before": { "enabled": false, "value": null }, "after": { "enabled": true, "value": null } },
    { "op_index": 1, "version": 6, "before": { "enabled": false, "value": null }, "after": { "enabled": true, "value": null } }
  ],
  "revisions": { "site/prod": 812, "admin/production": 133 }
}
```

Errors: `412 version-mismatch` (with `op_index` and `current`), `403 forbidden` (with `op_index`), `409 approval-required` if any op targets an env with `approval_required`, `422` validation. Max 200 ops per request.

---

## 11. Feature × environment matrix

`GET /projects/{project}/matrix` — `report.read`.

Query: `environments=dev,stage,prod` (default all), feature list filters from §8, `include=overrides_count`.

```json
{
  "project": "site",
  "environments": [
    { "slug": "dev", "name": "Dev", "protected": false, "revision": 1201 },
    { "slug": "prod", "name": "Prod", "protected": true, "revision": 812 }
  ],
  "features": [
    {
      "name": "checkout_ab", "value_kind": "percent", "owners": [12], "archived": false,
      "last_changed_at": "2026-11-28T14:03:11Z",
      "cells": {
        "dev":  { "enabled": true, "value": 100, "version": 14, "segment_overrides": 0, "identity_overrides": 3 },
        "prod": { "enabled": true, "value": 20,  "version": 9,  "segment_overrides": 1, "identity_overrides": 0 }
      }
    }
  ],
  "next_cursor": null
}
```

Cells for environments the caller cannot read are omitted. Each cell carries `version` so the UI can toggle directly with `If-Match`. A project-wide `ETag` (hash of environment revisions) supports `If-None-Match` → 304.

---

## 12. Segments

| Method | Path | Permission |
|---|---|---|
| GET | `/projects/{project}/segments` | `project.read` — includes `used_by` count |
| POST | `/projects/{project}/segments` | `segment.write` |
| GET | `/projects/{project}/segments/{segment}` | `project.read` — includes `used_by: [{feature, environment, priority}]` |
| PATCH | `/projects/{project}/segments/{segment}` | `segment.write`; If-Match. A rule change bumps every environment where the segment is used; if any is protected, a comment is required. |
| DELETE | `/projects/{project}/segments/{segment}` | `segment.write`; If-Match; 409 if `used_by` is non-empty (delete overrides first, or `?cascade=true` which also needs `segment_override.write` in each affected env) |
| POST | `/projects/{project}/segments/{segment}/test` | `project.read` — `{identifier?, traits}` → match result with a per-condition trace |
| POST | `/projects/{project}/segment-test` | `project.read` — same, with draft `rules` in the body (editor preview before saving) |

Segment name: `^[a-z0-9][a-z0-9_.-]{0,99}$` (imported names such as `brand-a` are valid).

Rule tree (semantics in 03-evaluation.md):

```json
{
  "name": "brand-a",
  "description": "Traffic of brand A",
  "rules": {
    "type": "ALL",
    "rules": [
      { "type": "ANY", "conditions": [ { "trait": "brand", "operator": "EQUAL", "value": "a" } ] }
    ]
  }
}
```

`Condition = { trait, operator, value?, values?, compare_as? }`; operators `EQUAL, NOT_EQUAL, IN, NOT_IN, CONTAINS, REGEX, GT, GTE, LT, LTE, IS_SET, IS_NOT_SET, PERCENTAGE_SPLIT`; `values` for `IN/NOT_IN`; `compare_as ∈ string|number|semver` for ordering operators; `PERCENTAGE_SPLIT` uses `value` = percent (0..100) and ignores `trait`. Regexes are compiled on save (`422 validation-failed` with the regex error); max depth 4, max 50 conditions per segment.

```http
POST /admin/api/v1/projects/site/segments/brand-a/test
{ "identifier": "user:42", "traits": { "brand": "a" } }
→ 200
{ "matches": true,
  "trace": { "type": "ALL", "result": true, "children": [
      { "type": "ANY", "result": true, "conditions": [ { "trait": "brand", "operator": "EQUAL", "value": "a", "actual": "a", "result": true } ] } ] } }
```

---

## 13. Segment overrides

| Method | Path | Permission |
|---|---|---|
| GET | `/projects/{project}/features/{feature}/states/{env}/segment-overrides` | `project.read` (sorted by priority) |
| PUT | `/projects/{project}/features/{feature}/states/{env}/segment-overrides/{segment}` | `segment_override.write` — `{enabled, value?, priority?}`; create: no If-Match (priority defaults to last); update: If-Match |
| DELETE | `/projects/{project}/features/{feature}/states/{env}/segment-overrides/{segment}` | `segment_override.write`; If-Match |
| POST | `/projects/{project}/features/{feature}/states/{env}/segment-overrides/reorder` | `segment_override.write` — `{order: ["brand-a","brand-b"], expected_state_version}` rewrites priorities 1..n |

Priority: integer ≥ 0, lower wins (D6). Value validated as for the state. Overrides on an archived segment are impossible (segments have no archive; deletion is blocked while used).

---

## 14. Identity overrides

| Method | Path | Permission |
|---|---|---|
| GET | `/projects/{project}/features/{feature}/states/{env}/identity-overrides` | `project.read` |
| PUT | `/projects/{project}/features/{feature}/states/{env}/identity-overrides/{identifier}` | `identity_override.write` — `{enabled, value?, comment?, expires_at?}` |
| DELETE | `/projects/{project}/features/{feature}/states/{env}/identity-overrides/{identifier}` | `identity_override.write`; If-Match |
| GET | `/projects/{project}/environments/{env}/identities` | `project.read` — identities that have at least one override; `?q=` prefix search; shows count and nearest expiry |
| GET | `/projects/{project}/environments/{env}/identities/{identifier}` | `project.read` — all overrides of one identity in the env |
| DELETE | `/projects/{project}/environments/{env}/identities/{identifier}` | `identity_override.write` — removes all its overrides (If-Match on the identity version) |

- `identifier` ≤ 200 chars (same limit as the runtime).
- `expires_at` must be in the future and ≤ `VEXIL_IDENTITY_OVERRIDE_MAX_TTL` (default 90 days) when set. On `protected` environments `expires_at` is mandatory unless `VEXIL_PROTECTED_OVERRIDE_TTL_REQUIRED=false` (instance setting, default `true`). Expired overrides drop out of the snapshot at expiry (the snapshot builder schedules a rebuild) and are purged by a background job with an `identity_override.expire` audit event by actor `system`.

```http
PUT /admin/api/v1/projects/site/features/checkout_ab/states/dev/identity-overrides/user%3A42
{ "enabled": true, "value": 100, "comment": "QA: force group B", "expires_at": "2026-12-07T00:00:00Z" }
→ 201 IdentityOverride (ETag "1")
```

---

## 15. Change requests (optional 4-eyes, off by default)

Enabled per environment with `approval_required=true` (only allowed on `protected` envs). When on, direct writes to the env return `409 approval-required`.

| Method | Path | Permission |
|---|---|---|
| POST | `/change-requests` | `change_request.create` in every env touched — `{title, comment, ops: [...]}` (same op format as `/changes`; ops on non-approval envs may be bundled) |
| GET | `/change-requests` | `project.read` of the envs touched; filters `status=open|approved|applied|rejected|withdrawn`, `project`, `environment`, `author` |
| GET | `/change-requests/{id}` | as above — includes a live diff against current versions and `stale: bool` |
| POST | `/change-requests/{id}/approve` | `change_request.approve` in every env touched; not the author (403); `{comment?}` |
| POST | `/change-requests/{id}/reject` | `change_request.approve`; `{comment}` |
| POST | `/change-requests/{id}/apply` | author or any approver, after approval; re-checks `expected_version`s → `412` makes it `stale` (author must rebase: `PATCH` the ops) |
| PATCH | `/change-requests/{id}` | author; only while `open`; resets approvals |
| DELETE | `/change-requests/{id}` | author → `withdrawn` |

Audit: `change_request.open/approve/reject/apply/withdraw`; the applied ops share the change request's `group_id`, actor = the applier, `approved_by` recorded.

---

## 16. Evaluate

`POST /admin/api/v1/evaluate` — `evaluate.run` in the environment.

Evaluates against the **current snapshot** of the admin process (the same `vexil-core` engine the runtime uses), so the result is what the runtime will serve. Nothing is written.

```http
POST /admin/api/v1/evaluate
{
  "project": "site",
  "environment": "prod",
  "identifier": "user:42",
  "traits": { "brand": "a" },
  "features": ["checkout_ab", "promo_video_url"],
  "explain": true
}
→ 200
{
  "environment_revision": 812,
  "identifier": "user:42",
  "flags": [
    { "feature": "checkout_ab", "enabled": true, "value": 50,
      "reason": { "kind": "segment_override", "segment": "brand-a", "priority": 1 } },
    { "feature": "promo_video_url", "enabled": true, "value": "https://cdn.example.com/a.mp4",
      "reason": { "kind": "identity_override", "comment": "QA", "expires_at": "2026-12-07T00:00:00Z" } }
  ],
  "segments": [ { "name": "brand-a", "matches": true }, { "name": "brand-b", "matches": false } ],
  "wire": { "...": "exact Flagsmith POST /identities/ response body, only when explain=true" }
}
```

`reason.kind ∈ default | segment_override | identity_override`. Omitting `identifier` evaluates as the runtime's `GET /flags/` (environment defaults only; segments are ignored because Flagsmith ignores them without an identity). `features` omitted → all. Traits are subject to the runtime's input limits (≤ 20 traits, key ≤ 64, value ≤ 1 KB) and the env's `trait_allowlist`.

---

## 17. Audit

| Method | Path | Permission |
|---|---|---|
| GET | `/audit` | `audit.read` (events are filtered to projects the caller can read; org-level events need `member.read`) |
| GET | `/audit/{id}` | as above |
| POST | `/audit/{id}/revert` | the permission(s) of the original action, in its scope; `{comment, expected_version?}` |
| POST | `/audit/groups/{group_id}/revert` | the permissions of every action in the group; `{comment, force?: false}` — reverts a whole `/changes` batch (or any multi-event change) in one transaction, all-or-nothing; any object changed since → `409 invalid-state` listing them unless `force` |

**Filters**: `actor` (user id, `token:<id>`, `system` or `import`), `actor_kind=user|token|system|import`, `project`, `environment`, `feature`, `segment`, `identifier`, `action` (repeatable; prefix match: `action=feature_state.`), `group_id`, `from`, `to` (RFC 3339), `q` (comment text), `cursor`, `limit`. Sorted newest first.

```json
{
  "id": 104233,
  "at": "2026-11-28T14:03:11.120Z",
  "group_id": "48151623",
  "actor": { "kind": "token", "id": 7, "name": "token agent-reports (vx_t_Ab3dEf9h)", "owner": { "id": 3, "email": null, "name": "svc-agent-reports" } },
  "action": "feature_state.update",
  "object": { "kind": "feature_state", "project": "site", "feature": "checkout_ab", "environment": "prod" },
  "before": { "enabled": true, "value": 20, "version": 9 },
  "after":  { "enabled": true, "value": 50, "version": 10 },
  "diff": [ { "op": "replace", "path": "/value", "from": 20, "value": 50 } ],
  "comment": "ramp B to 50%",
  "ip": "203.0.113.10",
  "user_agent": "curl/8.10",
  "revert_of": null,
  "change_request_id": null
}
```

**Actions** (stable names, `<object>.<verb>`, matching the `audit_event.action` check in the schema): `auth.login`, `auth.login_failed`, `auth.locked`, `auth.logout`, `auth.totp_enable`, `auth.totp_disable`, `invite.create`, `invite.accept`, `invite.revoke`, `member.update`, `member.remove`, `service_account.create/update/delete`, `role_binding.set`, `role_binding.remove`, `project.create/update/delete/export/import`, `environment.create/update/clone/delete`, `organisation.update`, `organisation.transfer_ownership`, `environment_key.view`, `environment_key.rotate`, `environment_key.expire_previous`, `feature.create/update/archive/unarchive/delete`, `feature_state.update`, `segment.create/update/delete`, `segment_override.create/update/delete/reorder`, `identity_override.create/update/delete/expire`, `api_token.create/update/revoke`, `change_request.open/approve/reject/apply/withdraw`, `flagsmith_import.apply`. `actor.kind ∈ user | token | system | import`.

**Revert** writes the `before` values back as a new change (new audit event with `revert_of`), subject to the current version: by default it requires that the object is still at the `after` version (`409 invalid-state` otherwise, so a later change is never silently clobbered); `expected_version` lets the caller revert anyway after reviewing. The UI's "undo" toast uses the group revert, so a multi-environment change is undone as one unit.

The audit table is append-only: the application role has `INSERT, SELECT` only (06-rbac-security.md); there is no delete or update endpoint. Retention is configurable (default: forever).

---

## 18. Export and import

| Method | Path | Permission |
|---|---|---|
| GET | `/projects/{project}/export` | `export.read`; `?include_keys=true` additionally needs `key.read_client` in each env; `?include=identity_overrides` (default on). Audited (`project.export`). |
| POST | `/project-imports` | `project.create` — create a **new** project from an export document; `?dry_run=true` |
| POST | `/projects/{project}/import` | `project.manage` — merge into an existing project: `{mode: "merge" | "replace", document, dry_run}`; all-or-nothing; one audit group |

**Format** `vexil.project/v1` (JSON, UTF-8, keys sorted, stable order so exports diff cleanly in git):

```json
{
  "format": "vexil.project/v1",
  "exported_at": "2026-11-30T12:00:00Z",
  "source": { "vexil_version": "0.1.0", "instance": "optional label" },
  "project": { "slug": "site", "name": "Site", "description": null },
  "environments": [
    { "slug": "prod", "name": "Prod", "protected": true, "approval_required": false,
      "trait_allowlist": null, "client_key": "omitted unless include_keys" }
  ],
  "segments": [ { "name": "brand-a", "description": "…", "rules": { "type": "ALL", "rules": [] } } ],
  "features": [
    {
      "name": "checkout_ab", "description": "…", "value_kind": "percent", "value_schema": null,
      "archived": false, "owners": ["dev@example.com"],
      "states": {
        "prod": {
          "enabled": true, "value": 20,
          "segment_overrides": [ { "segment": "brand-a", "priority": 1, "enabled": true, "value": 50 } ],
          "identity_overrides": [ { "identifier": "user:42", "enabled": true, "value": 100, "comment": "QA", "expires_at": null } ]
        }
      }
    }
  ]
}
```

- Owners are referenced by **email**; unknown emails are dropped with a warning in the import report.
- Server keys, users, role bindings, tokens and audit history are never exported.
- Import report (also returned by `dry_run`): `{created: {...counts}, updated: {...}, deleted: {...}, warnings: [...], errors: [...]}`. `replace` deletes features/segments/overrides absent from the document; `merge` only adds/updates.
- Unknown `format` major version → `422`. Minor additions are ignored by older readers.

### Flagsmith import (UI wizard; the CLI `vexil import flagsmith` uses the same code — details in 08-migration.md)

| Method | Path | Permission |
|---|---|---|
| POST | `/imports/flagsmith` | `project.create` — `{source: {kind: "api", url, admin_token} \| {kind: "upload", upload_id}}` → 202 `{id}`; runs an analysis (no writes) |
| GET | `/imports/{id}` | `project.create` — status + plan: projects/envs/features/segments/overrides to create, **names failing the regex** with suggested fixes, value-kind inference per feature, users to invite |
| POST | `/imports/{id}/apply` | `project.create` — `{decisions: {"<project>/<feature name>": {"action": "rename", "to": "x"} \| {"action": "skip"}}, invite_users: bool}` → applies in one transaction; audited as `flagsmith_import.apply` (actor kind `import`) |

The admin token is used only during the import job and is never persisted.

---

## 19. Stale-flag report

`GET /projects/{project}/reports/stale` — `report.read`.

Query: `days` (default 30), `environments` (default: every `protected` env, treated as "prod"), `include_archived=false`.

A feature is a **candidate** when no state/override changed in `days` **and** its state is identical (`enabled` and `value`, no segment/identity overrides) in every selected environment.

```json
{
  "days": 30, "environments": ["prod"],
  "items": [
    {
      "feature": "email_otp_turnstile", "owners": [12], "value_kind": "boolean_only",
      "last_changed_at": "2026-08-14T09:00:00Z", "days_unchanged": 108,
      "state": { "enabled": true, "value": null },
      "last_requested_at": { "prod": "2026-11-30T11:59:00Z" },
      "suggestion": "remove_flag_keep_code_path_on"
    }
  ]
}
```

`suggestion ∈ remove_flag_keep_code_path_on | remove_flag_and_dead_code | review_value`. `last_requested_at` comes from Prometheus via `VEXIL_PROMETHEUS_URL` (D12.1; per-flag only if consumers enable SDK analytics, otherwise the environment's last request — 09-operations.md §5.1). Without Prometheus the whole field is `null` and the UI shows "unknown"; with Prometheus, a missing key means no request within the Prometheus retention window — a strong removal signal.

---

## 20. API tokens and service accounts

**Service accounts** are `app_user` rows with `kind = service`: no password, no email, no sign-in. Their rights come from an org role and role bindings exactly like a human's, so an agent's ceiling is managed with the same tools as a person's. Each AI agent gets **its own service account and token** instead of a shared master key.

| Method | Path | Permission |
|---|---|---|
| GET | `/service-accounts` | `member.read` |
| POST | `/service-accounts` | `member.manage` — `{name, description?, org_role: member\|viewer}` → 201; then grant project/env roles with the role-binding endpoints (§5) |
| PATCH | `/service-accounts/{user_id}` | `member.manage`; If-Match — `{name?, description?, org_role?, disabled?}` |
| DELETE | `/service-accounts/{user_id}` | `member.manage`; If-Match — also revokes its tokens |
| GET | `/tokens` | own tokens: `token.manage_own`; `?kind=service` needs `token.manage_service`; `?all=true` needs `token.manage_all` |
| POST | `/tokens` | `kind=personal` (owner = caller): `token.manage_own`; `kind=service` (`owner_user_id` = a service account): `token.manage_service` |
| GET | `/tokens/{id}` | owner, or `token.manage_service` (service tokens), or `token.manage_all` |
| PATCH | `/tokens/{id}` | same as GET; If-Match — `{name?}` only; scope is immutable (create a new token) |
| DELETE | `/tokens/{id}` | same as GET — revokes immediately (every replica within 5 s: the admin checks revocation against the DB with a ≤ 5 s cache) |

**Scope model** (stored in `api_token.scope` with ids; the API uses slugs):

```json
POST /admin/api/v1/tokens
{
  "name": "agent-flag-ops",
  "kind": "service",
  "owner_user_id": 41,
  "expires_at": "2027-03-01T00:00:00Z",
  "scope": {
    "access": "write",
    "max_role": "toggler",
    "projects": ["site", "admin"],
    "environments": null,
    "org": "none"
  }
}
→ 201
{ "id": 31, "token": "vx_t_…40 chars…", "prefix": "Ab3dEf9h", "...": "token metadata" }
```

| Field | Meaning |
|---|---|
| `access` | `read` strips every non-read permission regardless of role |
| `max_role` | Role ceiling `admin \| editor \| toggler \| viewer` applied in every project/environment in scope |
| `projects` | Project slugs, or `null` = every project the owner can see |
| `environments` | `[{project, environment}]`, or `null` = all environments of the projects in scope (including ones created later) |
| `org` | `none` \| `read` (`org.read`, `member.read`). Tokens never get `member.manage`, `token.*` or `org.manage` (06 §5.1) |

- **Ceiling**: the effective permission set at **use time** is `owner's current permissions ∩ permissions of max_role ∩ (access=read ? read-only : all)`, restricted to `projects`/`environments`. Demoting the owner (human or service account) immediately narrows its tokens. At creation, a scope that grants nothing the owner currently holds is rejected (422), and a caller can only mint a service token for a service account whose permissions are a subset of the caller's own (403 otherwise).
- Tokens never carry `token.*` permissions: a token cannot mint or revoke tokens.
- `expires_at` is required by the API (the column is nullable for imports/bootstrap); max lifetime `VEXIL_TOKEN_MAX_TTL` (default 365 days).
- The secret is shown once. Responses include `prefix` (8 chars after `vx_t_`), `last_used_at`, `last_used_ip`, `created_at`, `expires_at`, `revoked_at`.
- Audit events from a token show `actor.kind = token`, the token label and its owner.

## 21. Agent cookbook

Assumes `export VEXIL=https://flags-admin.example.com/admin/api/v1` and `export TOKEN=vx_t_…` (a service-account token scoped as in §20).

```bash
H=(-H "Authorization: Bearer $TOKEN" -H "Content-Type: application/json")
```

**What can this token do?**

```bash
curl -s "${H[@]}" "$VEXIL/me/permissions?project=site" | jq .
```

**Create a flag** (off everywhere, on in dev):

```bash
curl -s "${H[@]}" -X POST "$VEXIL/projects/site/features" -d '{
  "name": "checkout_ab",
  "description": "A/B of the new checkout. Value = % of users in group B.",
  "owners": [12],
  "value_kind": "percent",
  "initial_states": { "dev": { "enabled": true, "value": 50 } },
  "comment": "created by agent for TICKET-123"
}'
```

**Flip enabled/value with optimistic concurrency** (read version, then write with `If-Match`):

```bash
V=$(curl -s "${H[@]}" "$VEXIL/projects/site/features/checkout_ab/states/prod" | jq -r .version)
curl -s "${H[@]}" -X PATCH "$VEXIL/projects/site/features/checkout_ab/states/prod" \
  -H "If-Match: \"$V\"" \
  -d '{ "enabled": true, "value": 20, "comment": "ramp to 20% per experiment plan" }'
# 412 → someone else changed it: re-read, re-decide, retry. Never retry blindly.
```

**QA identity override with a TTL**:

```bash
curl -s "${H[@]}" -X PUT \
  "$VEXIL/projects/site/features/checkout_ab/states/dev/identity-overrides/user%3A42" \
  -d '{ "enabled": true, "value": 100, "comment": "QA: force group B", "expires_at": "2026-12-07T00:00:00Z" }'
```

**Read environment state for a report**:

```bash
# Every flag in prod, compact
curl -s "${H[@]}" "$VEXIL/projects/site/environments/prod/states?limit=500" \
  | jq -r '.items[] | [.feature, .enabled, (.value|tostring)] | @tsv'

# Whole project grid
curl -s "${H[@]}" "$VEXIL/projects/site/matrix?environments=dev,stage,prod" > matrix.json

# What changed in prod in the last 24 h
curl -s "${H[@]}" "$VEXIL/audit?project=site&environment=prod&from=$(date -u -d '-1 day' +%FT%TZ)" | jq '.items[] | {at, action, actor: .actor.name, object, diff}'
```

**Turn a flag on in two projects at once** (atomic, one audit group):

```bash
S=$(curl -s "${H[@]}" "$VEXIL/projects/site/features/wallet_credit_exchange/states/prod" | jq .version)
A=$(curl -s "${H[@]}" "$VEXIL/projects/admin/features/wallet_credit_exchange/states/production" | jq .version)
curl -s "${H[@]}" -X POST "$VEXIL/changes" -d "{
  \"comment\": \"launch credit exchange\",
  \"ops\": [
    {\"op\":\"set_state\",\"project\":\"site\", \"feature\":\"wallet_credit_exchange\",\"environment\":\"prod\",      \"enabled\":true,\"expected_version\":$S},
    {\"op\":\"set_state\",\"project\":\"admin\",\"feature\":\"wallet_credit_exchange\",\"environment\":\"production\",\"enabled\":true,\"expected_version\":$A}
  ]
}"
```

**Check what a user sees, with reasons**:

```bash
curl -s "${H[@]}" -X POST "$VEXIL/evaluate" -d '{
  "project": "site", "environment": "prod", "identifier": "user:42", "traits": { "brand": "a" }
}' | jq '.flags[] | {feature, enabled, value, reason}'
```

**Undo a change** (only if nobody changed the object since):

```bash
curl -s "${H[@]}" -X POST "$VEXIL/audit/104233/revert" -d '{ "comment": "rollback: error rate up" }'
```

---

## 22. Open questions

1. Resolved (D12.1): `last_requested_at` comes from Prometheus via `VEXIL_PROMETHEUS_URL`; `null` without it.
2. Resolved (D12.7): org owner/admin are project `admin` everywhere, including server-key metadata (`key.manage_server`).
3. Resolved (D12.3): `environment.previous_client_key` + `previous_client_key_expires_at`.
4. Change requests are optional for the MVP; if cut, keep the `approval_required` column and the `409 approval-required` path so it can be added without API changes.
5. Resolved (D12.6): one `max_role` per token; mixed needs use two tokens.
