# 06 · RBAC and security

Builds on [00-decisions.md](00-decisions.md) (D9 Admin API conventions, D10 roles) and [01-architecture.md](01-architecture.md). The UI that renders these rules is in [07-admin-ui.md](07-admin-ui.md).

> **Permission names** are the canonical list in [05-admin-api.md §1](05-admin-api.md) (stable, never renamed). This doc maps roles onto them. `org.manage` and `org.transfer_ownership` were added to 05 per D12.7. A CI test fails if an endpoint has no permission tag or uses a name that is not in 05 §1.

## 1. Principles

1. **One enforcement point.** Every permission check happens in the Admin API (`vexil-admin`). The UI only *hides* what the API would refuse; it never grants anything. People, the UI and AI agents use the same endpoints, so the same rules apply to all of them.
2. **Deny by default.** A request with no matching permission gets `403 application/problem+json` (`type: forbidden`, with `required_permission`, `environment`, `your_role`). A project or environment the caller cannot see answers `404`, so names cannot be enumerated.
3. **Evaluate at request time.** Roles, bindings, token scope and owner rights are resolved on every request (with a ≤ 5 s cache, invalidated by `NOTIFY`), never baked into a token or a session.
4. **Least privilege for machines.** One token per agent or job, scoped to projects and environments, with an expiry. There is no master key.
5. **Everything is audited.** Every write, every denied write, every sign-in and every token or member change ends up in the immutable audit log (§9).

## 2. Roles

### 2.1 Organisation roles

One organisation per installation (spec §3). Every user has exactly one org role.

| Org role | Meaning | Default on every project/environment |
|---|---|---|
| `owner` | Runs the installation. Can do everything, including managing other owners and org settings. At least one active owner must exist. | `admin` (implicit, cannot be lowered by a binding) |
| `admin` | Manages people, tokens, projects and imports. Cannot change owners or org-level security settings. | `admin` (implicit, cannot be lowered by a binding) |
| `member` | A normal engineer. Gets what project and environment bindings give them. | `viewer` (a configurable `member_default_role` is deferred) |
| `viewer` | Read-only person (support, analysts). | `viewer` |

### 2.2 Project and environment roles

Roles bound per project (all its environments) or per environment. They form a **total order**, each role includes everything to its right:

```
admin  ⊃  editor  ⊃  toggler  ⊃  viewer  ⊃  none
```

| Role | In one sentence |
|---|---|
| `admin` | Everything in the project, including environments, keys, protection and approvals. |
| `editor` | Features, feature states, segments, segment overrides, identity overrides. |
| `toggler` | Only `enabled`/`value` of existing features and identity overrides. |
| `viewer` | Read flags, values, overrides, segments, history; run "evaluate identity". |
| `none` | *Deferred (D12.10).* The project or environment would be invisible (404), e.g. to hide the admin-tool project from a member. In the MVP there is no explicit `none` binding: `role_binding.role` is `admin/editor/toggler/viewer`, so `none` only arises for tokens outside their scope. |

### 2.3 Bindings and resolution

A binding is `(user_id, project_id, environment_id NULL | id, role)`. At most one binding per `(user, project, environment)`.

```rust
/// Effective role of a *user* for a project, optionally narrowed to one environment.
fn user_role(u: &User, p: ProjectId, env: Option<EnvId>) -> Role {
    if matches!(u.org_role, OrgRole::Owner | OrgRole::Admin) {
        return Role::Admin;                               // implicit, bindings ignored
    }
    if let Some(e) = env {
        if let Some(b) = binding(u, p, Some(e)) { return b.role; }   // 1. environment binding
    }
    if let Some(b) = binding(u, p, None) { return b.role; }          // 2. project binding
    match u.org_role {                                               // 3. org default
        OrgRole::Member => Role::Viewer,                             //    configurable default deferred
        OrgRole::Viewer => Role::Viewer,
        _ => unreachable!(),
    }
}
```

- **Environment-scoped permissions** (marked `E` in §3) use `user_role(u, p, Some(env))`.
- **Project-scoped permissions** (marked `P`) use `user_role(u, p, None)`: the project binding or the org default. Environment bindings never grant project-scoped rights, so "editor on dev only" cannot create features.
- An environment binding may raise *or* lower the project role (`viewer` on prod for a project `editor`; `editor` on dev for a project `viewer`).
- Visibility: `project.read` is held if the role is above `none` at project level **or** in any environment (05 §1: any env permission implies `project.read`). An environment is visible only if `user_role(u, p, Some(env)) > none`; objects and matrix cells of invisible environments are omitted and direct requests to them answer 404.

## 3. Permissions

Scope: `O` = organisation, `P` = project (uses project role), `E` = environment (uses environment role).

### 3.1 Organisation permissions × org roles

| Permission | What it covers | owner | admin | member | viewer |
|---|---|:-:|:-:|:-:|:-:|
| `org.manage` | Org settings: require 2FA, session lifetimes, OIDC domains, lockout, allowed sign-in methods, audit retention, `archive_min_days` (`PATCH /org`) | ✓ | | | |
| `org.transfer_ownership` | Grant or revoke the `owner` org role | ✓ | | | |
| `org.read` | The org, the list of readable projects, member names/emails for the owner picker | ✓ | ✓ | ✓ | ✓ |
| `member.read` | Members, invites, role bindings; org-level audit events (sign-ins, members, tokens) | ✓ | ✓ | | |
| `member.manage` | Invite (role ≤ own), change org roles and bindings, disable/remove users, reset someone's 2FA, sign a user out everywhere. Admins cannot touch owners. | ✓ | ✓ | | |
| `project.create` | Create projects, import a project export, run the Flagsmith importer | ✓ | ✓ | | |
| `token.manage_own` | Create, list, revoke **own** personal tokens | ✓ | ✓ | ✓ | ✓ |
| `token.manage_service` | Create, list, revoke tokens of service accounts | ✓ | ✓ | | |
| `token.manage_all` | List and revoke **any** token (incident response) | ✓ | ✓ | | |

### 3.2 Project and environment permissions × roles

| Permission | Scope | What it covers | admin | editor | toggler | viewer | none |
|---|:-:|---|:-:|:-:|:-:|:-:|:-:|
| `project.read` | P | The project, its environments (without keys), features, segments, states, overrides. Cells and objects of environments resolved to `none` are omitted. | ✓ | ✓ | ✓ | ✓ | |
| `report.read` | P | Matrix, stale-flag report, usage (`last requested`) | ✓ | ✓ | ✓ | ✓ | |
| `audit.read` | P | Project audit (only events in environments the caller can see) | ✓ | ✓ | ✓ | ✓ | |
| `evaluate.run` | E | `POST /evaluate`, segment test with traits | ✓ | ✓ | ✓ | ✓ | |
| `state.toggle` | E | Change `enabled` | ✓ | ✓ | ✓ | | |
| `state.edit_value` | E | Change `value` (validated against `value_kind`/schema) | ✓ | ✓ | ✓ | | |
| `identity_override.write` | E | Create, edit, delete identity overrides (with comment and expiry) | ✓ | ✓ | ✓ | | |
| `key.read_client` | E | See and copy the client key (public by nature; reads are audited as `environment_key.view`) | ✓ | ✓ | ✓ | | |
| `change_request.create` | E | Open a change request on an environment with `approval_required` | ✓ | ✓ | ✓ | | |
| `feature.create` | P | Create a feature (states are created **off** in every environment) | ✓ | ✓ | | | |
| `feature.edit` | P | Description, owners, `value_kind`, JSON Schema (see §3.3) | ✓ | ✓ | | | |
| `feature.archive` | P | Archive / unarchive | ✓ | ✓ | | | |
| `segment.write` | P | Create, edit, delete segments (see §3.3) | ✓ | ✓ | | | |
| `segment_override.write` | E | Add, edit, reorder, delete segment overrides | ✓ | ✓ | | | |
| `export.read` | P | Export the project as JSON (keys only with `key.read_client` per env) | ✓ | ✓ | | | |
| `feature.delete` | P | Hard-delete a feature archived for at least `archive_min_days` (D12.5) | ✓ | | | | |
| `key.manage_server` | E | Server-key metadata; issue, rotate or delete the server key (the secret is shown **once** and never again, see §7) | ✓ | | | | |
| `key.rotate_client` | E | Rotate the client key (old key keeps working for a grace period), end the grace period early | ✓ | | | | |
| `environment.manage` | P | Create, clone, rename, delete environments; set `protected` and `approval_required` | ✓ | | | | |
| `change_request.approve` | E | Approve or reject someone else's change request (humans only) | ✓ | | | | |
| `project.manage` | P | Rename, settings, delete a project; merge-import into it | ✓ | | | | |

Org `owner`/`admin` hold every permission in §3.2 in every project. `audit.revert` is not a grant: reverting an event requires the permission of the original action in its scope (05 §17).

### 3.3 Cross-environment rules (the subtle part)

Some project-level objects change what *every* environment serves. Holding the project-level permission is not enough when the change reaches an environment where the caller is weaker:

| Change | Extra requirement |
|---|---|
| Edit a segment's rules (`segment.write`) | For every environment that has an override using this segment: caller needs `segment_override.write` there. Otherwise `403 segment_in_use_in_restricted_env`, listing those environments. A `protected` environment among them makes `comment` mandatory, and 4-eyes applies. |
| Change `value_kind` or JSON Schema (`feature.edit`) | All current values in every environment must validate against the new kind/schema (`409 values_do_not_validate` otherwise). If values must be migrated, the caller needs `state.edit_value` in each affected environment and does it in the same bulk change. |
| Archive a feature (`feature.archive`) | Archiving does **not** change what any environment serves (D12.5), so project-level `feature.archive` is enough. |
| Delete a feature (`feature.delete`) | Removes the flag from every environment's SDK response. Allowed only after `archive_min_days` of being archived; a protected environment among them needs a comment. |
| Rename a `legacy_name` feature (`feature.edit`) | Changes the name every environment serves (D12.4): the caller needs `state.toggle` in every environment; protected ones need a comment. |
| Create a feature (`feature.create`) | Allowed with project-level editor; new states are `enabled=false` everywhere, so no environment changes behaviour. "Also create in project X" needs `feature.create` in X too. |
| Atomic change across projects (`POST /admin/api/v1/changes`) | Each op is checked as if sent alone; one denied op fails the whole transaction (`403` with `op_index`). |

### 3.4 Board matrix (what the Members page shows)

The Members page shows this compressed view to people; it must stay consistent with §3.2.

| Action | admin | editor | toggler | viewer |
|---|:-:|:-:|:-:|:-:|
| View flags, values and history | ✓ | ✓ | ✓ | ✓ |
| Turn flags on and off, change values | ✓ | ✓ | ✓ | |
| Set identity overrides | ✓ | ✓ | ✓ | |
| See client keys | ✓ | ✓ | ✓ | |
| Create, edit and archive flags | ✓ | ✓ | | |
| Edit segments and segment overrides | ✓ | ✓ | | |
| Issue or rotate server keys | ✓ | | | |
| Create, clone and protect environments, rotate keys | ✓ | | | |
| Approve changes in protected environments | ✓ | | | |

## 4. Worked examples

Project `site` has environments `dev`, `stage`, `prod` (protected), `brand-b-stage`, `brand-b-prod` (protected). Project `admin` has `Development`, `Production` (protected).

| Who | Org role | Bindings | Result |
|---|---|---|---|
| **Alex**, developer | member | `site`: editor · `site/prod`: viewer · `site/brand-b-prod`: viewer | Creates features, edits segments, toggles and edits values in `dev`, `stage`, `brand-b-stage`. Prod columns are view-only. Editing segment `brand-b` that has an override in `brand-b-prod` → `403 segment_in_use_in_restricted_env`. |
| **Sam**, release manager | member | `site`: toggler · `admin`: toggler | Toggles and changes values everywhere, including prod (with a comment), sets QA identity overrides. Cannot create flags (UI shows "Request Editor access") or touch segment overrides. |
| **Kim**, support | viewer | — | Reads both projects everywhere, runs "evaluate identity" for a customer id. Client keys are masked. (Hiding the `admin` project from Kim needs the deferred `none` binding.) |
| **Robin**, platform lead | admin | — | Admin everywhere, implicit. Manages environments, keys, members, service accounts and their tokens; approves 4-eyes changes made by others. |
| **release-agent** (service account) | member | `site`: toggler · `admin`: toggler | Its token: `max_role: toggler`, projects `site`, `admin`, all envs, `write`, expires in 90 days. Toggles and sets values/identity overrides in every environment; prod writes need `comment` in the body. Cannot create features or segments. Created by Robin, but owned by the service account: Robin leaving changes nothing. |
| **qa-reporter** (service account) | viewer | — | Token `max_role: viewer`, project `site`, `read`. Reads the matrix and environment state for reports. Any write → 403. |
| **flag-janitor** (service account) | member | `site`: editor | Token `max_role: editor`, project `site`, `write`. Archives stale flags (`feature.archive`). |
| **alex-cli** (personal tokens, owner Alex) | — | — | A token has one `max_role` (D12.6), so Alex's "editor on dev/stage, read on prod" is two tokens: `max_role: editor`, environments `site/dev`, `site/stage`, `write`; and `max_role: viewer`, project `site`, `read`. If Alex is later made toggler on `site`, the first token immediately loses `feature.create`. |

## 5. API tokens

The endpoints and the request shape are in 05-admin-api.md §20. This section fixes the security semantics.

### 5.1 Model

| Field | Notes |
|---|---|
| `kind` | `personal` (for CLIs and scripts, owned by the human who created it) or `service` (for agents and jobs, owned by a **service account**: `app_user.kind = 'service'`, one per agent, no sign-in, D12.6). Service tokens are never owned by the admin who created them and are not transferable; the service account's own role bindings are the ceiling. |
| `name` | Unique per org, e.g. `release-agent`. Shown as the actor in the audit log: `release-agent (token of service account release-agent)`. |
| `owner_user_id` | Always set: the human (personal) or the service account (service). The owner's **current** rights are the ceiling. |
| `scope.access` | `read` strips every non-read permission regardless of role. `write` keeps what the roles give. |
| `scope.max_role` | One role ceiling (`admin/editor/toggler/viewer`) applied everywhere in scope. Mixed needs ("editor on dev, viewer on prod") use two tokens (D12.6). |
| `scope.projects`, `scope.environments` | Allow lists of project slugs and `{project, environment}` pairs; `null` = all the owner can see, including ones created later. |
| `scope.org` | `none` or `read` (`org.read`, `member.read`). Never `member.manage`, `token.*`, `org.manage`. |
| `expires_at` | Required. Max `VEXIL_TOKEN_MAX_TTL` (default 365 days); the UI offers 30 / 90 days / 1 year, default 90. |
| `allowed_cidrs` | *Post-MVP.* Optional request-IP allow list. |
| `last_used_at`, `last_used_ip` | Updated at most once a minute per token, off the request path. |
| `revoked_at`, `revoked_by` | Revocation is immediate (§5.3). |
| secret | `vx_t_` + 40 base62 chars, shown once. Stored as SHA-256 + lookup prefix (D7). High entropy, so no slow hash is needed. |

### 5.2 "Never more than the owner": checked at creation **and** at every request

```rust
/// Effective permissions of a token for (project, env). Computed per request, cached ≤ 5 s.
fn token_perms(t: &Token, p: ProjectId, env: Option<EnvId>) -> PermSet {
    let owner = load_user(t.owner_user_id);
    if !owner.active { return PermSet::empty(); }                 // → 401 token_owner_inactive
    if !t.scope.covers(p, env) { return PermSet::empty(); }      // outside projects/environments → 404
    let granted = t.scope.max_role.perms();                        // one ceiling for the whole scope
    let granted = if t.scope.access == Access::Read { granted.read_only() } else { granted };
    granted & user_perms(&owner, p, env)                           // intersection with owner's *current* rights
}
```

- **At creation** every permission the scope grants must be held by the creator, otherwise `403` (05 §20). The UI avoids the error by computing the creator's rights per environment and narrowing the scope before sending (e.g. "editor, all envs" becomes "editor on dev/stage", with a suggestion to create a second, read-only token for prod), showing the warning *"You're viewer on prod, so this token can't write there."* For a service token the check is against the service account's bindings, and the creator must also hold every permission the service account has (05 §20).
- **At use** the intersection with the owner's current permissions means demoting or disabling a person narrows or kills their tokens immediately.
- A token can never create tokens, manage members, change org settings, or approve change requests (approvals need a human).

### 5.3 Validation and revocation

1. `Authorization: Bearer vx_t_…` → lookup by prefix → constant-time compare of SHA-256 → check `revoked_at`, `expires_at`, owner active, `allowed_cidrs`.
2. Positive results are cached per replica for ≤ 5 s. Revoking a token, disabling a user or changing a binding sends `NOTIFY vexil_auth_changed`, which drops the cache on every replica: revocation is normally effective in < 100 ms and at worst in 5 s. A revoked token gets `401`.
3. Expiry warnings: owners (and org admins, for service tokens) see a banner 14 days before expiry; `vexil_token_expiry_seconds{token}` lets Prometheus alert.
4. Offboarding: disabling a user suspends their personal tokens (`401 token_owner_inactive`). Service tokens belong to service accounts, so offboarding the person who created them changes nothing; disabling a **service account** suspends all of its tokens at once. There is no token transfer.
5. Admin API rate limit per token (default 20 rps, burst 100) and per session; exceeding it returns `429 rate-limited` with `Retry-After`.

## 6. Protected environments and 4-eyes

`environment.protected = true` (prod-like environments):

- Every write that touches it (state, value, segment override, identity override, a segment edit or archive reaching it, `/changes` ops, reverts) requires a `comment` (≥ 3 non-space characters in the UI, ≤ 500 chars) → otherwise `422 comment-required`. The comment is stored on the audit event.
- The UI always shows a confirmation dialog with the diff before sending (07-admin-ui.md §6).
- Identity overrides there require `expires_at` by default (`identity_override_ttl_required`, 05 §14).
- Only `environment.manage` (admin) changes `protected` or `approval_required`; turning `protected` off needs a comment.

Optional **4-eyes** (`environment.approval_required = true`, off by default; API in 05 §15):

1. Direct writes to the environment return `409 approval-required`. The caller (person or token, with `change_request.create`) opens a change request with the same op format as `/changes`, each op carrying its `expected_version`.
2. Another **human** with `change_request.approve` in every touched environment approves or rejects it. The author cannot approve their own request; neither can the owner of the token that opened it.
3. Apply re-checks every `expected_version` in one transaction; a mismatch makes the request `stale` and the author must rebase it.
4. Every step is audited (`change_request.open/approve/reject/apply`, 05 §17), and the applied ops share the request's audit `group_id` with `approved_by` recorded.
5. **Break glass** *(proposed addition to 05)*: an org `owner` can write directly with `X-Vexil-Break-Glass: <reason>`. Audited as `break_glass`, highlighted in the audit UI, and counted in a metric so it can page someone.

## 7. Keys

| Key | Stored | Who sees it |
|---|---|---|
| Client key (`X-Environment-Key`) | In clear (it ships inside browser bundles anyway) | `key.read_client` (toggler+), each read audited as `environment_key.view`. Viewers see it masked. |
| Server key | SHA-256 only (D7) | Nobody after creation (D12.8). `key.manage_server` issues or rotates it and sees the plaintext **once**; afterwards only metadata (prefix, created). There is no "reveal". |
| API token | SHA-256 + prefix | Once, at creation. |
| Invite link token | SHA-256 | Once, when the invite is created. |
| TOTP secret | Encrypted (XChaCha20-Poly1305) with `VEXIL_SECRET_KEY` | Never shown again after enrolment. |

- A client key grants **only** the runtime read endpoints. The runtime and admin listeners share no auth: the runtime never accepts session cookies or tokens; the admin never accepts environment keys (D4).
- Client key rotation: the new key is active immediately; the old one moves to `previous_client_key` and keeps working until `previous_client_key_expires_at` (default 7 days, configurable per rotation, D12.3). Both keys are in the snapshot during the grace period. The UI shows "old key still used N times in the last hour" from Prometheus (`vexil_runtime_requests_total{key="previous"}`, if `VEXIL_PROMETHEUS_URL` is set) so nobody cuts off a consumer by accident.
- Imported Flagsmith client keys keep their values (spec §10); they are ordinary client keys after import.

## 8. People: sign-in and sessions

### 8.1 No public sign-up, invites only

- An invite is created by someone with `member.manage`: email, org role (≤ inviter's), optional initial project/env bindings, TTL (UI presets 48 h and 7 days; API default 72 h, max 168 h). The link (`/invite/<token>`) is shown once, single-use, stored hashed.
- Accepting: set a name and a password (or sign in with OIDC, see 8.4). The invite is consumed and audited.
- The first owner is created by `vexil user create-owner --email …` on the CLI (prints a one-time setup link).

### 8.2 Local passwords

- argon2id, OWASP parameters (`m = 19 MiB, t = 2, p = 1`), parameters stored with the hash so they can be raised later (rehash on next sign-in).
- Minimum 12 characters, maximum 256; checked against a bundled list of the 100k most common passwords. No composition rules.
- Password change revokes every other session of the user.

### 8.3 Two-factor authentication (TOTP)

- RFC 6238, SHA-1, 6 digits, 30 s step, accepts ±1 step. The last accepted step is stored, so a code cannot be replayed.
- Enrolment: QR code + base32 key → user enters a code → 10 one-time recovery codes are shown once (stored argon2id-hashed). Turning 2FA off asks for a current code.
- Optional per user by default; `org.require_2fa` (owner setting) forces enrolment at next sign-in. An admin with `member.manage` can reset someone's 2FA (audited, emails the user if SMTP is configured).

### 8.4 OIDC (Google; GitHub via OAuth2)

- Configured by owners (`org.manage`): issuer/client id/secret from env, optional allowed email domain.
- An OIDC sign-in **links to an existing user** by verified email, or consumes an invite. No just-in-time account creation in the MVP (an `oidc_auto_provision` org setting is deferred). `organisation.oidc_allowed_domains` only limits which verified emails may link.
- Local password sign-in can be disabled org-wide once OIDC works (`org.allowed_sign_in = ["oidc"]`), except for owners (break-glass access).
- 2FA is not asked again after OIDC (the IdP's MFA applies).

### 8.5 Brute-force protection

- 5 failed password or 2FA attempts within 15 minutes lock the account for 15 minutes (D12.9; org settings `lockout_threshold` / `lockout_duration`, initial values from `VEXIL_LOGIN_MAX_FAILURES` / `VEXIL_LOGIN_LOCKOUT`). The UI says how many attempts are left. Lock and unlock are audited (`auth.login_failed`, `auth.locked`).
- Per-IP limit on `/auth/*`: 10 attempts per minute, exponential back-off.
- Responses do not reveal whether an email exists ("email or password is wrong").

### 8.6 Sessions

- Server-side sessions in Postgres: random 256-bit id in cookie `vexil_session` (`HttpOnly; Secure; SameSite=Strict; Path=/`), only its SHA-256 is stored.
- Absolute lifetime 12 h, idle timeout 2 h (both org settings). Session id rotates on sign-in and on privilege-relevant changes (2FA on/off, password change).
- Each session records IP, user agent, created/last seen. "Sessions" in Account security lists them; **Sign out everywhere** deletes all of the user's sessions (and an admin can do it for someone else).
- Deactivating a user deletes their sessions and suspends their tokens (§5.3).

## 9. CSRF and browser hardening

- Cookie-authenticated, state-changing requests (`POST/PUT/PATCH/DELETE`) must carry `X-Vexil-CSRF` equal to the `vexil_csrf` cookie (05 §2). The cookie value is `HMAC(VEXIL_SECRET_KEY, session_id)` (`Secure; SameSite=Strict`, readable by the UI's JS), so the server also verifies it belongs to the session — a planted cookie does not work. Bearer-token requests are exempt (no ambient credentials).
- `Origin` (or `Referer`) must match `VEXIL_ADMIN_PUBLIC_URL` for cookie-authenticated writes.
- `SameSite=Strict` on the session cookie is the first line; the header is the second.
- Admin responses: `Content-Security-Policy: default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self'; img-src 'self' data:; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'`, plus `X-Content-Type-Options: nosniff`, `Referrer-Policy: same-origin`, `Strict-Transport-Security`.
- The UI never renders user content as HTML (Leptos escapes text by default; `inner_html` is banned by a lint).

## 10. Audit log integrity

The audit log is the record of who changed what; it is written in the **same transaction** as the change (01-architecture.md), so there is no change without an entry.

What is logged: actor (user or token + token owner), action, object, project, environment, `before`/`after` JSON, `comment`, IP, user agent, request id, `If-Match` version, `revert_of` (for undo/revert writes), change-request id, break-glass reason. Also: sign-ins (success/failure/lockout), 2FA changes, session revocations, invites, role and binding changes, token create/revoke, key rotations, imports, **denied writes** (403, summarised, rate-limited per actor so a misbehaving agent cannot flood the log).

Immutability, in layers:

1. **Grants**: the application connects as `vexil_app`, which has `INSERT, SELECT` on `audit_event` and no `UPDATE, DELETE, TRUNCATE`. Migrations run as a separate `vexil_owner` role. The runtime connects as `vexil_runtime` (read + LISTEN only).
2. **Trigger**: `BEFORE UPDATE OR DELETE OR TRUNCATE ON audit_event … RAISE EXCEPTION 'audit_event is append-only'`. This also stops a careless superuser session, unless they explicitly disable the trigger (which itself shows up in Postgres logs).
3. **Hash chain** (optional, `VEXIL_AUDIT_HASH_CHAIN=true`): each row stores `prev_hash` and `hash = SHA-256(prev_hash ‖ canonical_json(row))`. Writers take `pg_advisory_xact_lock(<audit chain key>)` for the insert, which serialises audit inserts — fine at our write rate (tens per minute). `vexil audit verify [--from <id>]` recomputes the chain and reports the first broken link. The latest hash is exported as a metric and logged hourly, so an external log store holds anchors.
4. **Retention**: kept forever by default; monthly partitions make it cheap. Export via `GET /admin/api/v1/audit?format=ndjson`.

## 11. Secrets handling

- Configuration secrets (`VEXIL_DATABASE_URL`, `VEXIL_RUNTIME_DATABASE_URL`, `VEXIL_SECRET_KEY`, OIDC client secrets, SMTP password) come from the environment / Kubernetes Secrets, never from the database or the image.
- `VEXIL_SECRET_KEY` (32 bytes, base64) encrypts TOTP secrets and keys CSRF HMACs. Rotation: `VEXIL_SECRET_KEY_PREVIOUS` is accepted for decryption while `vexil secrets reencrypt` rewrites the TOTP rows.
- Logs and traces never contain: tokens, keys, session ids, passwords, TOTP codes, traits, identifiers from the runtime API, invite links. A `tracing` layer redacts known header names (`Authorization`, `Cookie`, `X-Environment-Key`, `X-Vexil-CSRF`).
- Flag values are not secrets (they go to browsers). The create/edit form warns if a string value looks like a credential (high-entropy string, `sk_…`, `-----BEGIN`).

## 12. Threat model

| # | Threat | Vector | Mitigation | Residual risk |
|---|---|---|---|---|
| T1 | Runtime flooding | Anyone can call `POST /api/v1/identities/` with a client key from a browser bundle | No writes on the hot path; input limits (identifier ≤ 200, ≤ 20 traits, key ≤ 64, value ≤ 1 KB, body ≤ 16 KB); per-IP and per-key rate limits (`governor`); CDN/WAF in front | CPU cost of evaluation under a large distributed flood; capacity headroom + WAF |
| T2 | Junk identities from scanners | Random identifiers/traits posted to the public endpoint (seen in production today) | Identities and traits are **never stored**; metrics are labelled by feature and environment only, never by identifier or trait, so cardinality stays bounded | None for storage |
| T3 | Client key leakage | Keys are in browser bundles | Read-only by design: flags only, no Admin API access; rotation with grace period; values must not contain secrets (warning in UI) | Anyone can read all flag names/values of an environment — accepted, same as Flagsmith |
| T4 | Server key leakage | Server key in a backend's config | Stored hashed, shown once; `environment-document` exposes identity override identifiers, so the key is admin-only; rotate | Exposure of overridden identifiers until rotation |
| T5 | Rogue or compromised agent token | Prompt-injected agent, leaked CI secret | One token per agent; scope + ceiling + expiry; never more than its owner; protected envs need comments, optionally 4-eyes; per-token rate limit; immediate revocation; everything audited with the token name; alert on bursts of writes or break-glass | Damage within the token's scope until noticed — keep ceilings at `toggler` for agents |
| T6 | Privilege escalation via tokens | Creating a token broader than oneself, or keeping rights after a demotion | Scope ⊆ creator's rights at creation (403) **and** ∩ owner's current rights at every request; tokens can't create tokens or manage members | — |
| T7 | Editor reaching prod indirectly | Editing a shared segment or a feature's schema | §3.3 cross-environment checks | — |
| T8 | Stolen session | XSS, malware, shared machine | HttpOnly + Secure + SameSite=Strict cookie, idle timeout, sessions list, sign out everywhere, strict CSP, no HTML rendering of user content | Malware on an admin's machine |
| T9 | CSRF | Malicious page triggers admin writes | SameSite=Strict + `X-Vexil-CSRF` header + Origin check | — |
| T10 | Credential stuffing / brute force | Admin sign-in form | No public sign-up, lockout after 5 failures, per-IP limits, argon2id, optional/required TOTP, OIDC, admin listener behind allow list / Cloudflare Access / VPN | Weak passwords on accounts without 2FA → offer `org.require_2fa` |
| T11 | Tampering with history | Insider with DB access deletes audit rows | Grants, append-only trigger, optional hash chain + external anchors, backups | Owner of the Postgres superuser can still rewrite everything, but not silently if the chain is anchored externally |
| T12 | ReDoS through segment `REGEX` | A pathological regex in a segment rule evaluated on the hot path | Rust `regex` crate (linear time, no backtracking), compiled once into the snapshot with `size_limit`; pattern length ≤ 1 KB | — |
| T13 | Oversized documents | Huge JSON Schemas or values | Value ≤ 64 KB in admin, schema ≤ 64 KB, request body ≤ 1 MB on admin | — |
| T14 | Exposed admin | Admin port reachable from the internet | Separate listener (D4), deployable as its own Deployment behind an allow list or Cloudflare Access; `VEXIL_MODE=runtime` on public replicas | Misconfiguration — runbook check |
| T15 | Supply chain | Malicious crate | `cargo-deny` (licenses, advisories, sources), `cargo-audit` in CI, pinned `Cargo.lock`, minimal dependency set, reproducible image | — |
| T16 | DB credential leak | Leaked `VEXIL_DATABASE_URL` | Least-privilege `vexil_app` role (no DDL, no audit updates), network policy to Postgres, rotate | Full read of config data |
| T17 | Account enumeration | Sign-in and invite responses | Uniform error messages and timing; invisible projects return 404 | — |

## 13. Data the RBAC layer needs (input for 02-data-model.md)

Logical tables; names and DDL belong to 02-data-model.md:

- `app_user` (email, name, org_role, active, password_hash, totp_secret_enc, totp_last_step, failed_attempts, locked_until, created_at, last_active_at)
- `recovery_code` (user, code_hash, used_at)
- `role_binding` (user, project, environment NULL, role, created_by) — an explicit `none` role (the UI's "No access") is deferred (D12.10)
- `invite` (token_hash, email NULL, org_role, initial bindings jsonb, expires_at, created_by, consumed_at, consumed_by)
- `session` (id_hash, user, created_at, last_seen_at, expires_at, ip, user_agent)
- `api_token` (prefix, secret_hash, name, kind, owner — a human or a service account, scope jsonb (access, max_role, project_ids, environment_ids, org), expires_at, last_used_*, revoked_at, revoked_by)
- `change_request` (title, comment, ops jsonb with expected versions, author actor, status open/approved/applied/rejected/withdrawn/stale, approvals, applied_at, group_id)
- `organisation` (single row: require_2fa, session lifetimes, lockout, allowed sign-in, OIDC domains, audit retention, `archive_min_days`)
- `environment.protected`, `environment.approval_required`
- `access_request` (user, project, wanted_role, status) — backs the UI's "Request Editor access"; deferred (D12.10)
