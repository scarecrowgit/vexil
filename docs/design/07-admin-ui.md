# 07 · Admin UI (Leptos)

Builds on [00-decisions.md](00-decisions.md) (D2: Leptos CSR, UI talks only to the Admin API), [05-admin-api.md](05-admin-api.md) (endpoints, permission names, `/me/permissions`) and [06-rbac-security.md](06-rbac-security.md) (roles, protected environments, sessions).

Source of the visual design: a 23-board interactive mock-up (flags matrix in four role variants, protected change across projects, create flag, flag page, side menu, segment editor, evaluate identity, audit log, stale flags, members and roles, API tokens, environments and keys, import from Flagsmith, sign-in with 2FA, account security, plus role variants of create flag, flag page, environments and tokens). It is not committed (it contains internal names); this doc is the reviewed, generic description of it.

---

## 1. Architecture

### 1.1 Build and delivery

| Concern | Choice |
|---|---|
| Framework | Leptos **0.8**, feature `csr`. `leptos`, `leptos_router`, `leptos_meta`, `reactive_stores` pinned to the same minor. |
| Crate | `crates/vexil-ui` (D3). Depends on `vexil-core` (types, value validation, segment matching, evaluation — compiled to `wasm32-unknown-unknown`). |
| Build | Trunk (`trunk build --release`) → `crates/vexil-ui/dist/` (`index.html`, hashed `.js` loader, `.wasm`, CSS, fonts). `Cargo.toml` release profile for the UI: `opt-level = "z"`, `lto = true`, `codegen-units = 1`, `wasm-opt -Oz`. Budget: **≤ 1.5 MB gzip** for the `.wasm`. |
| Embedding | `crates/vexil` embeds `dist/` with `rust-embed`. The admin listener serves it at `/`: hashed assets with `Cache-Control: public, max-age=31536000, immutable`; any other non-API path returns `index.html` with `no-cache` (SPA fallback). CSP from 06 §9 (`script-src 'self' 'wasm-unsafe-eval'`). |
| Dev loop | `trunk serve` on `:8082` with a Trunk proxy `/admin/api/ → http://127.0.0.1:8081/admin/api/`, so the browser sees one origin and cookies work exactly as in production. |
| Fonts | Schibsted Grotesk and Geist Mono (both SIL OFL), self-hosted `woff2` subsets inside `dist/`. No requests to third-party font CDNs (CSP, private networks). |
| Code splitting | None in the MVP (Trunk has no `#[lazy_route]` support; the app is small). Revisit with cargo-leptos lazy routes if the bundle exceeds the budget. |

CI runs `cargo check -p vexil-ui --target wasm32-unknown-unknown`, `cargo clippy` with `-D clippy::disallowed_methods` (bans `inner_html` and `leptos::logging` in release), and a Playwright smoke suite against the built binary (10-testing.md).

### 1.2 Routing

`leptos_router` 0.8 with typed `path!` segments. Every page state that is worth sharing lives in the URL (filters, selected environment, evaluate inputs).

| Path | Page | Required permission (otherwise) |
|---|---|---|
| `/login` | Sign in (password → TOTP step) | public |
| `/invite/:token` | Accept invite | invite token |
| `/` | Redirect to the last project's flags (localStorage) or the first readable project | signed in |
| `/p/:project/flags` `?q=&kind=&owner=&stale=&full=&envs=` | Flags matrix | `report.read` |
| `/p/:project/flags/new` | Create flag | page renders for everyone; the form needs `feature.create` (blocked panel otherwise) |
| `/p/:project/flags/:feature` `?env=` | Flag page | `project.read` |
| `/p/:project/segments` · `/p/:project/segments/:segment` | Segment editor | `project.read` (read-only without `segment.write`) |
| `/p/:project/evaluate` `?env=&id=&traits=` | Evaluate identity | `evaluate.run` in the env |
| `/p/:project/audit` `?actor=&env=&feature=&period=` | Project audit log | `audit.read` |
| `/p/:project/stale` `?days=&prod_identical=&unrequested=` | Stale flags | `report.read` |
| `/p/:project/environments` | Environments and keys | `project.read` |
| `/org/members` · `/org/members/:user` | Members and roles | `member.read` |
| `/org/tokens` | API tokens | `token.manage_own` |
| `/org/audit` | Org audit (sign-ins, members, tokens) | `member.read` |
| `/org/import` · `/org/import/:id` | Import from Flagsmith | `project.create` |
| `/account/security` | 2FA, password, sessions | signed in |

```rust
use leptos::prelude::*;
use leptos_router::{components::{ParentRoute, Route, Router, Routes}, path};

#[component]
pub fn App() -> impl IntoView {
    provide_context(Api::new());          // generated client + CSRF + problem mapping (§1.4)
    provide_context(Session::new());      // LocalResource<Me>, sign-out handling (§1.5)
    provide_context(Toasts::new());       // queue rendered by <ToastRegion/>
    provide_context(Theme::from_storage());

    view! {
        <Router>
            <Routes fallback=|| view! { <NotFound/> }>
                <Route path=path!("/login") view=SignIn/>
                <Route path=path!("/invite/:token") view=AcceptInvite/>
                <ParentRoute path=path!("") view=AuthedShell>           // side menu + <Outlet/>; redirects to /login if signed out
                    <Route path=path!("") view=HomeRedirect/>
                    <ParentRoute path=path!("/p/:project") view=ProjectScope> // loads /me/permissions?project=…, provides Perms
                        <Route path=path!("/flags") view=FlagsMatrix/>
                        <Route path=path!("/flags/new") view=CreateFlag/>
                        <Route path=path!("/flags/:feature") view=FlagPage/>
                        <Route path=path!("/segments") view=Segments/>
                        <Route path=path!("/segments/:segment") view=Segments/>
                        <Route path=path!("/evaluate") view=EvaluateIdentity/>
                        <Route path=path!("/audit") view=AuditLog/>
                        <Route path=path!("/stale") view=StaleFlags/>
                        <Route path=path!("/environments") view=Environments/>
                    </ParentRoute>
                    <Route path=path!("/org/members") view=Members/>
                    <Route path=path!("/org/members/:user") view=Members/>
                    <Route path=path!("/org/tokens") view=Tokens/>
                    <Route path=path!("/org/audit") view=AuditLog/>
                    <Route path=path!("/org/import") view=ImportFlagsmith/>
                    <Route path=path!("/org/import/:id") view=ImportFlagsmith/>
                    <Route path=path!("/account/security") view=AccountSecurity/>
                </ParentRoute>
            </Routes>
        </Router>
        <ToastRegion/>
    }
}
```

### 1.3 State

- **Server state** is loaded with `LocalResource` (wasm futures are not `Send`) and mutated with `Action::new_local`. Resources depend on route params and on a per-page `refresh` trigger that actions bump after a write.
- **Page state** that is a tree (the matrix, the segment rule tree, the create-flag form) is a `#[derive(Store)]` so a change to one field re-renders only that field's subscribers. The matrix keeps one `RwSignal<Cell>` per (feature, environment), keyed by `(feature, env)`; a refetch **merges** into existing signals instead of replacing the grid, so a toggle or a remote change re-renders exactly one cell.
- **Freshness**: pages that show live state (matrix, flag page, environments) refetch every 10 s while `document.visibilityState == "visible"`, using `If-None-Match` with the project `ETag` (05 §11) → a `304` costs nothing. Cells changed by someone else flash (`--duration-flash`) so the change is noticed.
- **Global context**: `Api`, `Session` (me, CSRF, sign-out), `Perms` (per project), `Toasts`, `Theme`, `Confirm` (the protected-change dialog controller, §6).

### 1.4 API client

- Generated at build time from the committed [`openapi/admin.yaml`](../../openapi/admin.yaml) with **progenitor** (`build.rs` → `src/api/generated.rs`), on `reqwest`'s wasm (fetch) backend. CI regenerates and diffs, so the UI cannot drift from the API. `If-Match`/`If-None-Match` are declared as header parameters in the OpenAPI, so they become typed arguments.
- A thin hand-written wrapper `Api` around the generated client:
  - adds `X-Vexil-CSRF` (value of the `vexil_csrf` cookie) to every unsafe request;
  - parses `application/problem+json` into one enum used by every page:

```rust
pub enum ApiError {
    Unauthenticated,                                 // 401 → Session::signed_out()
    TotpRequired { challenge: String },              // 401 totp-required (sign-in only)
    Forbidden { permission: String, env: Option<String> },
    NotFound,
    VersionMismatch { current: serde_json::Value },  // 412: body carries the current object
    ApprovalRequired,                                // 409: environment needs a change request
    CommentRequired,                                 // 422
    Invalid { errors: Vec<FieldError> },             // 422 validation-failed / value-invalid / invalid-name
    RateLimited { retry_after_s: u32 },              // 429
    Network(String),
}
```

- Fallback if progenitor's wasm output proves awkward: a ~300-line client over `gloo-net` using the DTOs from `vexil-core::api` (the admin handlers use the same types, so they cannot drift either). Decided during the first UI spike.

### 1.5 Authentication in the UI

1. Boot: `GET /me`. `401` → navigate to `/login?next=<path>`.
2. Sign in: `POST /auth/login`. Either the session and CSRF cookies are set, or the response is `totp_required` with a `challenge` → step 2 (`POST /auth/login/totp`, 6 digits or a recovery code). Error text shows the remaining attempts before the lockout; after the lockout the form is disabled with the unlock time.
3. A `401` on any later call (expired or revoked session) opens a "Session expired" dialog that keeps the page and any unsaved draft (forms keep their store), and offers to sign in again in place. After sign-in the pending request is **not** replayed automatically; the user re-submits, so nothing happens twice.
4. Sign out: `POST /auth/logout` → clear all resources → `/login`.

### 1.6 Permission-aware rendering

`ProjectScope` loads `GET /me/permissions?project=<slug>` and provides:

```rust
#[derive(Clone, Copy)]
pub struct Perms(Memo<PermissionSet>);   // org perms + project perms + per-environment perms (05 §4 shape)

impl Perms {
    pub fn can(&self, p: Perm, env: Option<&str>) -> bool {
        self.0.with(|s| s.allows(p, env))
    }
}

/// Renders `children` when allowed, otherwise `fallback` (default: nothing).
#[component]
pub fn Gate(
    perm: Perm,
    #[prop(optional, into)] env: Option<String>,
    #[prop(optional, into)] fallback: ViewFnOnce,
    children: ChildrenFn,
) -> impl IntoView {
    let perms = expect_context::<Perms>();
    let allowed = Memo::new(move |_| perms.can(perm, env.as_deref()));
    view! { <Show when=move || allowed.get() fallback=fallback>{children()}</Show> }
}
```

Rules:

- **Hide** what the role can never do in this project (Create flag for a viewer, Clone environment for an editor, org menu items without `member.read` / `project.create`).
- **Disable with a reason** what the role can do elsewhere but not here (prod toggles for an env-scoped editor: column header shows `view only`, the switch is `disabled` with `aria-describedby` → "You are viewer in prod").
- **Explain** at the top of each page in one line (the "role strip"): e.g. *"You can edit flags, segments and overrides in dev and stage. Prod columns are view only for you."* The strip needs role names, not only permissions: `/me/permissions` returns the effective `role` per project and per environment (05 §4, D12.10).
- The server stays authoritative: a `403` (e.g. permissions changed while the page was open) refetches `Perms`, rolls back any optimistic change, and shows the problem's `permission` in a toast.
- Token principals never use the UI; `/me/permissions` for a session is always a person's.

### 1.7 Optimistic concurrency in the UI (`ETag` / `If-Match`)

- Every object the UI shows keeps its `version`. Every write sends `If-Match: "<version>"` (or `expected_version` inside `/changes` ops).
- **Matrix cell / single toggle** (cheap to redo): on `412` the cell takes the `current` object from the problem body, flashes, and a toast says *"Sam changed this in prod 20 s ago (now: on). Your change was not applied."* with **Apply mine** (re-sends with the new version) — no merge needed for a boolean.
- **Forms** (value editor, segment rules, feature metadata, overrides): on `412` the form stays filled and a conflict panel appears above the Save button with a two-column diff *Theirs (current) / Yours*, and actions **Keep mine** (re-send with the new version), **Take theirs** (reset the form), **Cancel**. For segment rules the diff is per condition.
- Multi-environment dialogs show the versions they will send (`If-Match: v41, v17`) so a reviewer sees what is being guarded.

---

## 2. Design tokens

From the design system used by the boards ("night" is the default theme; "day" is the light theme). Defined once in `style/tokens.css` as CSS custom properties; Leptos components only use the variables.

| Token | Night | Day |
|---|---|---|
| `--bg` | `#0E0E0D` | `#F4F4F2` |
| `--surface` | `#161615` | `#FFFFFF` |
| `--surface-2` | `#1F1F1D` | `#EDEDEA` |
| `--rule` / `--rule-strong` | `#33332F` / `#6B6A64` | `#D6D6D1` / `#8A8A84` |
| `--ink` / `--ink-muted` / `--ink-inverse` | `#F2F1EC` / `#9A9893` / `#0E0E0D` | `#111111` / `#5E5E5E` / `#FFFFFF` |
| `--signal` (accent, focus, prod marker) | `#FF5A1F` | `#E0480F` |
| `--signal-soft` (row flash) | `#FF5A1F2E` | `#E0480F1F` |
| `--live` / `--info` / `--warn` / `--danger` | `#4CC38A` / `#6EA8FF` / `#E9A23B` / `#FF6B5E` | `#0B7A3E` / `#1F5FBF` / `#9A5B00` / `#C21F1F` |
| `--scrim` | `#0000009E` | `#1111114D` |

| Group | Values |
|---|---|
| Type | `--font-sans: "Schibsted Grotesk"`, `--font-mono: "Geist Mono"`. Scale: display 800 72/68, h1 800 40/44, h2 700 28/34, h3 600 20/28, body 400 15/24, body-strong 600 15/24, small 400 13/20, code 500 13/20 mono, label 500 12/16 mono, numeric 500 13/20 mono. Flag keys, values, keys, versions and IDs are always mono. |
| Space | 4, 8, 12, 16, 24, 32, 48, 64 px (`--space-1…16`) |
| Radius | `0` everywhere (square, ledger-like); `999px` only for dots and avatars |
| Motion | instant 80 ms, fast 140, base 200, slow 280, slower 480, flash 1400, pulse 2000, **toast 5000**; easings standard `(0.2,0,0,1)`, enter `(0,0,0.2,1)`, exit `(0.4,0,1,1)`, snap `(0.3,1.35,0.5,1)`. All animations collapse to 0 under `prefers-reduced-motion`. |
| Elevation | `--shadow-overlay` for dialogs and toasts only; everything else is flat with 1 px rules |

Theme: `data-theme="night|day"` on `<html>`; default follows `prefers-color-scheme` on first visit, then the user's choice (localStorage). Prod-like (protected) environments are marked consistently: a `--signal` underline on the column header/tab and the label `protected`.

---

## 3. Component library (`vexil-ui/src/ds/`)

Ported from the boards' design system to Leptos components. Each is keyboard-complete and has the ARIA noted.

| Component | Notes |
|---|---|
| `Button` | variants `primary`, `secondary`, `ghost`, `danger`; `sm`; `loading` sets `aria-busy` and disables |
| `Switch` | the flag toggle: `<button role="switch" aria-checked>`; `pending` (spinner knob, `aria-busy`); `disabled` with a reason via `aria-describedby`; label "Toggle {flag} in {env}" |
| `StatusBadge` | `live`, `scheduled`, `stale`, `error`, `archived` (dot + text, never colour alone) |
| `EnvTabs` | `role="tablist"`, roving tabindex, sliding indicator (transform only), protected tabs marked |
| `SegmentedControl` | equal options, `aria-pressed` |
| `TextField` / `TextArea` / `Select` | label, helper, error with `role="alert"`, `aria-invalid`, mono variant for keys/values |
| `RolloutBar` | `role="meter"` 0–100 for percent values |
| `ValueEditor` | by `value_kind`: none (boolean_only), true/false switch (bool, D12.2), integer input, percent slider + number, string input, JSON editor validated live against the schema with `vexil-core` |
| `Diff` | `- before` / `+ after` lines, mono, `--danger`/`--live` markers plus the `-`/`+` glyphs |
| `Dialog` | `role="dialog" aria-modal`, focus moves to the first control, focus trap, `Esc` closes, focus returns to the opener; eyebrow slot shows the environment flag (`prod`) |
| `Toast` / `ToastRegion` | `role="status"`, region `aria-live="polite"`; auto-dismiss after `--duration-toast` with a visible timer bar; optional action (Undo); pauses on hover/focus |
| `Matrix` / `MatrixRow` / `MatrixCell` | ARIA grid (§8); rows flash on change |
| `RuleTree` | segment groups (All of / Any of / None of) with conditions and per-condition pass/fail marks |
| `Chip` | value kind, `+ admin project`, `Stale · 94d`, `inverted`, `fallback on`, override counts `+3 seg`, `3 id` |
| `Avatar` | initials, `aria-hidden` (the name is always next to it) |
| `CodeSnippet` | mono block with Copy |
| `RoleStrip` | the one-line "what you can do here" notice with the role badge |
| `Skeleton` | loading placeholders (`aria-hidden`), the region gets `aria-busy` |
| `SideMenu` | §4.1 |

---

## 4. Screens

Example names follow D11: projects `site`, `admin`, `sandbox`; environments `dev`, `stage`, `prod`, `brand-b-stage`, `brand-b-prod`, `brand-c-stage`, `brand-c-prod` (site) and `Development`, `Production` (admin); people Alex (editor), Sam (toggler), Kim (viewer), Robin (admin).

### 4.1 Side menu (shell)

- Logo (square `--signal` mark + "Vexil"), **Project** select (readable projects).
- Project section: Flags · Segments · Evaluate identity · Audit log · Stale flags (count badge from the stale report) · Environments.
- Organisation section (each item only if permitted): Members and roles (`member.read`) · API tokens (always; own tokens) · Import from Flagsmith (`project.create`).
- Footer: avatar, name, role line (e.g. "Editor · site") → Account security.
- `aria-current="page"` on the active item; the menu collapses to an icon rail below 1100 px.

### 4.2 Flags matrix — `/p/:project/flags`

The home screen. Every flag × every environment, with toggles.

- **Header**: title, hint *"Every flag across every environment. Protected columns ask for a comment, and you get 5 seconds to undo."*, buttons *Evaluate identity*, *Create flag*.
- **Role strip**: badge + one line (§1.6).
- **Filters** (all in the URL): search (name/description), kind (All · Kill switch = `boolean_only` · Percent · Config = `int`/`string`/`json`), owner (Anyone · Me · a person), toggles *Unchanged 30+ days* and *On at 100% everywhere*, environment column picker. Counter "12 of 80 flags".
- **Columns**: Flag (mono name, `Stale · Nd` chip, description, kind chip, notes such as `inverted` / `fallback on`, `+ admin project` when a same-name flag exists in another project), Owner (avatars), Updated, then one column per environment, grouped by brand (site: dev, stage, prod · brand-b: stage, prod · brand-c: stage, prod). Protected columns are marked; columns the caller cannot write show `view only` in the header.
- **Cell**: `Switch` + value (`50%` with a mini `RolloutBar`, a truncated string, or a JSON summary like `month_3:100`) + override chips (`+2 seg`, `3 id`). Clicking the value (not the switch) opens the flag page on that environment.
- **Footer note**: *"Off-state values are kept, so a flag comes back with the value it had."*
- **Behaviour**: non-protected env → optimistic toggle + Undo toast; protected env → confirmation dialog (§6). Shift+click (or Shift+Space) on several cells → *Change N cells* opens the multi-environment dialog (§4.3).
- **Calls**: `GET /projects/{p}/matrix` (polled with `If-None-Match`), `PATCH …/features/{f}/states/{env}`, `POST /changes` (multi-cell, `dry_run` first), `POST /audit/{id}/revert` (undo), `GET /me/permissions`.

| Role variant | What changes |
|---|---|
| Owner / Admin | Everything enabled. |
| Editor (Alex: editor on dev/stage, viewer on prod) | Prod columns `view only`, switches disabled with a reason. Create flag visible. |
| Toggler (Sam) | All switches enabled (prod with confirmation). *Create flag* is replaced by a disabled button with tooltip "Needs Editor". |
| Viewer (Kim) | All switches disabled, no Create flag, strip *"Read only. Ask a project Admin for Editor or Toggler access."* |

### 4.3 Change in several environments / projects (dialog)

Opened from a multi-cell selection, from the flag page (*Change in several environments*), or automatically offered when a flag has `+ admin project` (*"Also turn on wallet_credit_exchange in admin / Production?"*).

- Table: Project · Environment · Enabled/Value `off → on`, one row per op; protected rows marked.
- Line: *"All changes are written in one transaction. If any write fails, nothing changes."*
- Guard line: `If-Match: v41, v17` (the `expected_version`s).
- Approval line: *No approval needed* or *Production needs approval → this opens a change request*.
- Required comment if any row is protected. CTA *Enable in 2 environments* (or *Request approval*).
- Calls: `POST /changes {dry_run: true}` when opened (server-side diff and permission check; any `403` is shown on its row), then `POST /changes`. Result toast: *"wallet_credit_exchange enabled in prod and Production"* with Undo (reverts the whole audit group).

### 4.4 Create flag — `/p/:project/flags/new`

- **Key** (mono) with live checks list: *Matches `^[a-z][a-z0-9_]{1,99}$`* · *Unique in site (and admin if linked)* · *Has at least one owner* — each Pass/Fail. Invalid input gets a suggested fix (`account_page_enabled.` → `account_page_enabled`).
- **Description** with hint *"Say what turns on, for whom, and when it can be removed."*
- **Owners** picker (members, `org.read`).
- **Value type**: Boolean only (kill switch) · Percent 0–100 (A/B bucket) · Integer · String · JSON with schema.
  - Percent: default percent slider and the note *"Bucketing stays in the front end (hash of the A/B id + salt). Vexil only stores the number."*
  - JSON: schema editor (validated as JSON Schema), *"Every value write is validated against it, in the UI and the Admin API."*
- **Starts as**: off everywhere (protected environments always start off).
- Checkbox: *Also create `{key}` in the admin project* (shown when the caller has `feature.create` there).
- **Created** state: *"`{key}` exists in site and admin, off in protected environments."* → *Open flag page*, and *Read it in code* snippet: `flagsmith.hasFeature('{key}')` / `flagsmith.getValue('{key}')`.
- **Toggler/Viewer variant**: the form is replaced by a panel *"You can't create flags in site. Your role here is Toggler: you can switch flags, change values and set identity overrides. Creating flags and segments needs Editor or Admin."*, the exact server answer (`POST /admin/api/v1/projects/site/features → 403 forbidden · feature.create`), *Request Editor access* (→ *"Request sent to the project admins"*) and *Back to flags*.
- Calls: `POST /projects/{p}/features` for one project; with *Also create in the admin project*, one `POST /changes` with two `create_feature` ops so both are atomic (05 §10, D12.10). *Request Editor access* is deferred (D12.10): until then the panel tells the person which admins to ask.

### 4.5 Flag page — `/p/:project/flags/:feature?env=prod`

- **Header**: name (mono), kind chip (`percent · 0–100`), `+ admin project`, `legacy name` badge with *Rename…* for imported names kept verbatim (D12.4), version `v41`, *Copy key*, *Archive flag* (`feature.archive`). An archived flag shows *"Archived: still served to SDKs unchanged. Can be deleted after {deletable_after}."* and, after that date, *Delete flag* (`feature.delete`, D12.5).
- **Role notice** when restricted.
- **Environment tabs** (`EnvTabs`, protected marked).
- **State panel** for the selected env: `Switch` "Enabled in prod", *Updated today 14:02 by Alex*; `ValueEditor` for the kind with contextual help (percent: *"Changing the percent moves people between groups; A/B analytics rebuilds groups from events, so this is safe mid-test."*); *Discard* / *Set 50% in prod…* (the ellipsis means a confirmation follows for protected envs).
- **Segment overrides · {env}**: table Priority · Segment · Enabled · Value · Rule summary (`brand = a`); *Add segment override*; reorder by drag or `Alt+↑/↓`; footer *"Evaluation order: identity override → segment override (lowest priority number wins) → environment value."*
- **Identity overrides**: table Identifier · Env · Value · Comment · Expires (`in 2 days · 2 Dec`, `Today 23:59`, `Never`); *Add identity override* (expiry required on protected envs, default 7 days).
- **History**: last N audit events for this feature (avatar, who, via `UI` / `API token`, what, when, diff, comment) → *Full audit log*.
- **Side column**: description, owners, value schema, **Usage** (last requested per env, from Prometheus via `VEXIL_PROMETHEUS_URL`; *unknown* without it — D12.1, see U5), *In code* snippet.
- Calls: `GET /projects/{p}/features/{f}` (states for readable envs), `GET …/states/{env}` (segment overrides), `GET …/states/{env}/identity-overrides`, `GET /audit?feature=&project=&limit=5`, `PATCH …/states/{env}`, `PUT/DELETE …/segment-overrides/{segment}`, `POST …/segment-overrides/reorder`, `PUT/DELETE …/identity-overrides/{identifier}`, `POST …/archive`. Usage numbers: open point U5 (§10).

| Role variant | What changes |
|---|---|
| Editor (env-scoped) | Protected tabs read-only with the notice *"Editor in dev and stage. Prod environments are view only for you."* |
| Toggler | Switch, value and identity overrides editable; *Add segment override*, reorder and *Archive flag* hidden; notice *"Toggler: you can change enabled, the percent and identity overrides. Segment overrides and archiving need Editor."* |
| Viewer | Everything read-only; history and usage visible. |

### 4.6 Segment editor — `/p/:project/segments[/:segment]`

- **Left**: segment list with meta (*"18 overrides · dev, prod"*), *Create segment*.
- **Rule tree**: groups *All of* (every condition must pass) · *Any of* (at least one) · *None of* (none may pass); conditions = trait key · operator (`EQUAL, NOT_EQUAL, IN, NOT_IN, CONTAINS, REGEX, GT, GTE, LT, LTE` with *number / semver / string* compare, `IS_SET, IS_NOT_SET`, `PERCENTAGE_SPLIT`) · value(s). *Add condition*, *Add group*. Limits from 05 §12 (depth 4, 50 conditions) are enforced in the editor.
- **Test panel**: *"Does an identity with these traits match?"* — trait inputs; every condition shows ✓/× live; result badge *Matches {segment}* / *Does not match*. Evaluated instantly in WASM with `vexil-core` (the same matcher as the runtime), and confirmed by `POST /projects/{p}/segment-test` (debounced 400 ms) — if they ever disagree, the server answer wins and a bug report link appears. Note: *"Traits are only used for this check. Vexil never stores traits from the runtime API."*
- **Used by**: *"Used by 2 overrides: paywall_copy_test (prod), plan_weights (prod)"*.
- **Save**: comment required if the segment is used in a protected env; a `403 segment_in_use_in_restricted_env` (06 §3.3) lists the environments where the caller lacks rights.
- Calls: `GET/POST /projects/{p}/segments`, `GET/PATCH/DELETE …/segments/{s}`, `POST …/segment-test`.

### 4.7 Evaluate identity — `/p/:project/evaluate`

- Inputs: environment select, identifier (`user:184467`), traits (one `key=value` per line, typed: numbers and `true/false` are sent as JSON numbers/booleans). Hint: *"Runs the same evaluation as `POST /api/v1/identities/`, without saving the identity, and tells you why each flag came out the way it did."*
- Result: title *"user:184467 in prod"*, counts *"1 identity · 4 segment · 3 default"*, table Flag · Enabled · Value · **Why** (chip `identity` / `segment` / `default` + detail: *override until 2 Dec · QA: force group B*, *brand-a · priority 1*, *prod value*).
- *Response the SDK gets*: the exact wire JSON (`explain: true` → `wire`), with the note *"int values come back as numbers, everything else as strings, same as Flagsmith."*
- *Copy as curl*: a runtime `POST /api/v1/identities/` call with `X-Environment-Key: $CLIENT_KEY` (the real key is filled in only with `key.read_client`).
- Calls: `POST /evaluate {project, environment, identifier, traits, explain: true}`.

### 4.8 Audit log — `/p/:project/audit`, `/org/audit`

- Stats row: Entries · From the UI · From API tokens · In protected envs (for the current filter).
- Filters: actor (Anyone · People · API tokens · a specific person/token), environment, feature, period (24 h · 7 days · 30 days · All).
- Rows (expandable): when · actor (avatar, name, `UI` / `API token`) · action + object · environment (protected marked) · diff · meta line (comment, IP, user agent, token scope, `If-Match`, group, change request, `revert_of`). Break-glass and denied-write events are highlighted.
- *Revert* on an expanded row (if the caller holds the original action's permission) → the same confirmation dialog as a change; `409` (object changed since) offers *Revert anyway* after showing the current state.
- *Load older* (cursor), *Export JSON* (NDJSON of the current filter). Line: *"Entries can't be edited or deleted."*
- Calls: `GET /audit?project=&environment=&feature=&actor=&from=&cursor=`, `POST /audit/{id}/revert`.

### 4.9 Stale flags — `/p/:project/stale`

- Hint: *"A flag that hasn't changed for a while and is identical in every prod environment is probably finished. Remove it from code, then archive it here."*
- Filters: age (30 · 60 · 90 days), *Identical in every prod environment*, *Not requested in 7 days* (only when `last_requested_at` is available from Prometheus; otherwise the column shows *unknown* and the filter is hidden — D12.1). Count of candidates.
- Table: Flag + suggestion hint (*Still requested: remove from code first*, *Off and unused: safe to archive*, *Differs between prods: not a candidate*), In every prod (`on · 100% everywhere`), Unchanged (days), Last requested, Owner, Actions *Archive* (row leaves with an animation; Undo toast). Archiving does not change what SDKs get (D12.5). *Ping owner* is deferred (D12.10).
- Calls: `GET /projects/{p}/reports/stale`, `POST …/features/{f}/archive`.

### 4.10 Environments and keys — `/p/:project/environments`

- Hint: *"Client keys were migrated from Flagsmith unchanged. A client key only reads flags: it never opens the Admin API."*
- Table: Environment (slug, name) · Protected (switch, admin only) · Client key (masked `••••` without `key.read_client`; *Copy*) · Server key (metadata only; *Issue* / *Rotate* → the secret is shown **once** in a dialog; others see *Needs Admin*) · Flags on (`41 / 61`) · Snapshot (`v1,204 · 2 s`: revision and the age of the admin process's snapshot).
- *Clone prod* (→ `prod-rehearsal`), *Rotate client key* (grace period select; afterwards the row shows *previous key works until {previous_client_key_expires_at}* with *Expire now*, and "old key used N times in the last hour" from Prometheus when configured — D12.3).
- **Runtime endpoint** snippet: `FLAGSMITH_API_URL=https://<runtime-host>/api/v1/` and `X-Environment-Key: <client key>`; note *"Changes reach every replica in under 5 seconds. If Postgres is down, the runtime keeps serving the last snapshot."*
- **Protected environments** section: explanation and the 4-eyes (`approval_required`) switch per protected env.
- Role variants: Editor/Toggler — client keys copyable, no server keys/protection/cloning (*"Server keys, protection and cloning need Admin."*); Viewer — keys hidden (*"Keys are hidden. Ask a project Admin if you need one."*).
- Calls: `GET /projects/{p}/environments`, `GET …/{env}/keys`, `PATCH …/{env}`, `POST …/{env}/clone`, `POST …/keys/client/rotate`, `DELETE …/keys/client/previous`, `POST …/keys/server/rotate` (`key.manage_server`; there is no server-key reveal, D12.8). Snapshot age: open point U6.

### 4.11 Members and roles — `/org/members`

- Header line: member count, *no public sign-up*, *2FA turned on by N of M*.
- *Require 2FA for everyone* switch (`org.manage`).
- Table: Member (avatar, name, email) · Org role · per-project summary (`Editor dev/stage · Viewer prod`, `Toggler everywhere`) · 2FA · Last active. Service accounts (one per agent, D12.6) are listed in a second tab with their bindings and tokens.
- Selecting a member opens **per-environment access**: project rows × environment columns, each a select *Inherit · Admin · Editor · Toggler · Viewer* (env cells default to *Inherit* = project binding; *No access* is deferred, D12.10). Changes save per cell (`PUT …/role-bindings/{user}` / `DELETE` for Inherit) and flash. Note *"Project and environment roles override the org role."*
- **What each role can do**: the compressed matrix from 06 §3.4, with the column of the selected role highlighted, and *"API tokens inherit these rules and can never have more rights than the person who made them."*
- **Invite member** dialog: email, org role (Member · Viewer · Admin; Owner only for owners), optional initial bindings, link expiry (48 hours · 7 days) → *Invite link · shown once* with Copy.
- Calls: `GET /members`, `PATCH/DELETE /members/{id}`, `GET /projects/{p}/role-bindings`, `PUT/DELETE …/role-bindings/{user}` (project and env), `POST /invites`, `GET/DELETE /invites`. Removing a member revokes their personal tokens; service tokens belong to service accounts and are unaffected (D12.6).

### 4.12 API tokens — `/org/tokens`

- Hint: *"One token per agent or job instead of a shared master key. Each token is scoped to projects and environments, read or write, expires, and shows when it was last used."*
- Table: Token (name, kind `service` / `personal`, *by* owner) · Scope (`site, admin · all envs`, `site · dev, stage`) · Access (read / write) · Expires (or *Revoked*) · Last used · *Revoke* (→ toast *"release-agent revoked. Requests with it now get 401."*).
- **New token** form: name, kind (Personal, or Service → pick a service account; needs `token.manage_service`), projects, environments (All · non-protected only · protected only · custom), one role ceiling `max_role` (default `toggler` for service tokens; mixed needs = two tokens, D12.6), access (Read only · Read and write), expiry (30 days · 90 days · 1 year). Live **cap preview**: the form computes the creator's rights per environment and shows *"You're viewer on prod, so this token can't write there. It will write to dev and stage only."*, narrowing the scope before submit and offering a second read-only token for prod (06 §5.2).
- Created: *"Copy it now: it won't be shown again"* + the secret in a mono field with Copy.
- Editor variant: only own personal tokens are listed and creatable.
- Calls: `GET /tokens` (`?kind=service`, `?all=true` per permission), `POST /tokens`, `DELETE /tokens/{id}`, `GET/POST /service-accounts`.

### 4.13 Import from Flagsmith — `/org/import`

- **Stepper**: 01 Connect (source read) · 02 Review (names to fix) · 03 Import (dry run → apply) · 04 Shadow diff · 05 Cutover.
- **What comes over** table: projects; environments (*same client keys*); features (*value type inferred from data*); segments (*with rules*); segment overrides; identity overrides (*get an expiry*); users (*as invites, no passwords*); audit entries; identities without overrides — struck through, *not imported, not needed*.
- **Names that need a decision**: `account_page_enabled.` → `account_page_enabled` (*trailing dot*), each with *Rename · Keep legacy name · Skip* (`import-decisions.yaml` `rename` / `keep_legacy` / `skip`, 08-migration.md, D12.4); counter *"2 of 3 decided"*; Apply is disabled until all are decided.
- **Shadow diff**: *"Calls Flagsmith and Vexil with the same identity in every environment and compares the flags. Target: 0 differences."* Run button, progress, identities and requests compared, differences (each one expandable: environment, identity, flag, Flagsmith vs Vexil), result badge *Match · ready to cut over*. Identities used: the brand/app identities, every identity with overrides, and a sample of `user:*`.
- **Cutover checklist** (manual ticks, stored on the import): contract tests pass on SDK 12.2–12.4 · load test 500 rps p99 < 20 ms · switch DNS · keep Flagsmith read-only for 2 weeks (rollback = point DNS back).
- Calls: `POST /imports/flagsmith`, `GET /imports/{id}`, `POST /imports/{id}/apply`. The shadow-diff step is **deferred** in the UI (D12.10): it shows the command to run (`vexil shadow`, 08-migration.md) and lets the operator attach its report.

### 4.14 Sign in — `/login`

- Step 1: email, password, *Sign in*; OIDC buttons for configured providers. Line: *"No public sign-up: ask an Admin for an invite link."*
- Step 2 (*Step 2 of 2 · 2FA is on for this account*): 6-digit code input (`inputmode="numeric"`, `autocomplete="one-time-code"`), *Verify*, *Use a recovery code*. Errors: *"That code didn't work. 4 attempts left before a 15-minute lockout."*, then *"Too many attempts. Try again in 15 minutes."*
- Signed in: *"Welcome back, Alex. Session lasts 12 hours."* → *Open flags* (or straight to `next`).

### 4.15 Account security — `/account/security`

- **Two-factor authentication** card: badge On/Off, switch. Turning on: QR code + base32 key, *01 Scan with your authenticator app*, *02 Enter the 6-digit code*, *Turn on 2FA*; then **recovery codes** shown once with *Download codes* and *I saved them*. Turning off: dialog *"You'll sign in with your password only. Your recovery codes stop working."* — *Keep 2FA on* / *Turn off 2FA* (asks for a current code). If the org requires 2FA the switch is locked on.
- **Password**: *Change password*, *"Changed 41 days ago. 5 wrong attempts lock sign-in for 15 minutes."*
- **Sessions**: browser · OS, IP, last seen, *This device*; per-session *Sign out*; **Sign out everywhere**.
- Calls: `POST/DELETE /me/totp`, `POST /me/totp/confirm`, `POST /me/password`, `GET/DELETE /me/sessions`, `POST /auth/logout-everywhere`.

### 4.16 Not in the boards, needed anyway

Accept invite (`/invite/:token`: name + password or OIDC), Change requests inbox (`/p/:project/change-requests`, only when any env has `approval_required`: list, diff, Approve/Reject/Apply), 404 and "no access" pages, project settings (rename, export JSON).

---

## 5. Undo toast

1. A successful write (single toggle, value save, override change, archive, multi-env change) pushes a toast: *"wallet_credit_exchange enabled in stage"* + **Undo**, with a 5 s timer bar (`--duration-toast`). The timer pauses while the toast is hovered or focused.
2. **Undo** calls `POST /audit/{id}/revert` with the event from the write response (`Vexil-Audit-Group`). Multi-object writes revert as one group with `POST /audit/groups/{group_id}/revert` (05 §17, D12.10), so an undo of a two-project change is atomic too.
3. The revert is a new, audited write (`revert_of`). If someone changed the object in the meantime → `409`, the toast turns into *"Can't undo: Sam changed it since"* with a link to the audit entry.
4. For protected environments the revert carries an automatic comment *"Undo within 5 s of: <original comment>"* (the person just wrote a comment for the original change; a second prompt would make undo too slow to be useful). If the environment requires approval there is no Undo button (the change went through a change request).
5. `Ctrl/⌘+Z` triggers Undo while a toast with Undo is visible.
6. After the toast is gone, the same revert is available in the audit log (§4.8).

## 6. Protected-change confirmation

```
 click switch (protected env) ──► cell "pending" (spinner, not flipped)
            │
            ▼
   ┌─ Dialog ───────────────────────────────────────────────┐
   │ [prod]  Enable wallet_credit_exchange?                  │
   │ - enabled: false                                        │
   │ + enabled: true                                         │
   │ Live users in prod get the new state within 5 seconds.  │
   │ You can undo it from the toast or the audit log.        │
   │ Comment (required) [______________________________]     │
   │                      [Cancel]  [Enable in prod]         │
   └─────────────────────────────────────────────────────────┘
            │ Cancel/Esc → cell back to idle
            ▼ Confirm (comment ≥ 3 chars)
   PATCH …/states/prod  If-Match: "9"  {enabled:true, comment}
            │ 200 → cell flips + row flash + Undo toast
            │ 412 → conflict toast (§1.7)    403 → refetch perms, toast
            │ 409 approval-required → dialog switches to "Request approval" (POST /change-requests)
```

- The dialog never flips the cell optimistically: protected changes are shown as applied only after the server confirms.
- The diff comes from the client for a single field, and from `POST /changes {dry_run: true}` for multi-object changes (server-computed, includes permission problems per row).
- With `approval_required` the CTA reads *Request approval*; after `POST /change-requests` the cell shows a `pending approval` chip linking to the request.
- The comment field remembers the last comment for 10 minutes (sessionStorage) so a sequence of related changes is quick.

---

## 7. Code sketches

Not compiled (there is no Rust toolchain in the design phase); they fix the shape, not every signature. Leptos 0.8 APIs per `.claude/skills/leptos*`.

### 7.1 Matrix cell: optimistic toggle with rollback

```rust
use leptos::{prelude::*, task::spawn_local};

#[derive(Clone, Debug, PartialEq)]
pub struct Cell { pub enabled: bool, pub value: serde_json::Value, pub version: i64, pub seg: u32, pub ids: u32 }

#[component]
pub fn MatrixCell(project: String, feature: String, env: EnvMeta, cell: RwSignal<Cell>) -> impl IntoView {
    let api = expect_context::<Api>();
    let perms = expect_context::<Perms>();
    let toasts = expect_context::<Toasts>();
    let confirm = expect_context::<Confirm>();
    let pending = RwSignal::new(false);
    let can = {
        let env = env.slug.clone();
        Memo::new(move |_| perms.can(Perm::StateToggle, Some(&env)))
    };

    let commit = {
        let (api, project, feature, env) = (api.clone(), project.clone(), feature.clone(), env.clone());
        move |to: bool, comment: Option<String>, optimistic: bool| {
            let before = cell.get_untracked();
            if optimistic { cell.update(|c| c.enabled = to); }
            pending.set(true);
            let (api, project, feature, env) = (api.clone(), project.clone(), feature.clone(), env.clone());
            spawn_local(async move {
                let res = api.patch_state(&project, &feature, &env.slug, before.version,
                                          StatePatch { enabled: Some(to), value: None, comment }).await;
                match res {
                    Ok(saved) => {
                        cell.set(saved.cell);                                  // server truth (new version)
                        toasts.changed(format!("{feature} {} in {}", if to { "enabled" } else { "disabled" }, env.slug),
                                       saved.audit_group, env.protected);
                    }
                    Err(ApiError::VersionMismatch { current }) => {
                        cell.set(Cell::from_json(&current));                   // take theirs, flash, explain
                        toasts.conflict(&feature, &env.slug, &current);
                    }
                    Err(ApiError::ApprovalRequired) => {
                        cell.set(before);
                        confirm.open_change_request(&project, &feature, &env, to);
                    }
                    Err(e) => { cell.set(before); toasts.error(e); }           // rollback
                }
                pending.set(false);
            });
        }
    };

    let on_click = {
        let env = env.clone();
        let commit = commit.clone();
        move |_| {
            if pending.get_untracked() || !can.get_untracked() { return; }
            let to = !cell.get_untracked().enabled;
            if env.protected {
                pending.set(true);                                             // spinner, no optimistic flip
                let commit = commit.clone();
                confirm.open_toggle(&feature, &env, to, move |outcome| match outcome {
                    ConfirmOutcome::Confirmed { comment } => commit(to, Some(comment), false),
                    ConfirmOutcome::Cancelled => pending.set(false),
                });
            } else {
                commit(to, None, true);
            }
        }
    };

    view! {
        <div role="gridcell" class="vx-cell" class:is-on=move || cell.read().enabled>
            <Switch
                checked=Signal::derive(move || cell.read().enabled)
                pending=pending
                disabled=Signal::derive(move || !can.get())
                label=format!("Toggle {} in {}", feature, env.slug)
                on_toggle=on_click
            />
            <CellValue cell=cell/>
        </div>
    }
}
```

### 7.2 Matrix data: load once, merge refetches into per-cell signals

```rust
#[component]
pub fn FlagsMatrix() -> impl IntoView {
    let api = expect_context::<Api>();
    let project = use_project_slug();                           // Memo<String> from the route
    let etag = RwSignal::new(None::<String>);
    let grid = StoredValue::new(Grid::default());               // HashMap<(feature, env), RwSignal<Cell>> + row order
    let rows = RwSignal::new(Vec::<RowMeta>::new());
    let tick = RwSignal::new(0u32);                             // bumped by the 10 s visible-tab poll

    let _poll = set_interval_with_handle(move || if page_visible() { tick.update(|t| *t += 1) },
                                         std::time::Duration::from_secs(10));

    let data = LocalResource::new(move || {
        let (api, project) = (api.clone(), project.get());
        tick.track();
        async move { api.matrix(&project, etag.get_untracked()).await }   // If-None-Match
    });

    Effect::new(move |_| {
        if let Some(Ok(MatrixResponse::Changed { body, new_etag })) = data.get() {
            etag.set(Some(new_etag));
            grid.update_value(|g| g.merge(&body));              // existing cells: .set() only if changed (+ flash)
            rows.set(body.row_meta());                          // order/filters; cells are not recreated
        }                                                        // NotModified (304) → nothing to do
    });

    view! {
        <MatrixHeader/>
        <Suspense fallback=|| view! { <MatrixSkeleton/> }>
            <div role="grid" aria-rowcount=move || rows.read().len() class="vx-matrix">
                <For each=move || rows.get() key=|r| r.name.clone() let:row>
                    <MatrixRow row=row grid=grid/>
                </For>
            </div>
        </Suspense>
    }
}
```

### 7.3 Protected-change dialog controller

```rust
#[derive(Clone, Copy)]
pub struct Confirm { req: RwSignal<Option<ConfirmReq>> }

pub enum ConfirmOutcome { Confirmed { comment: String }, Cancelled }

#[component]
pub fn ConfirmDialog() -> impl IntoView {
    let ctl = expect_context::<Confirm>();
    let comment = RwSignal::new(String::new());
    let ok = Memo::new(move |_| comment.read().trim().chars().count() >= 3);

    let close = move |outcome: ConfirmOutcome| {
        if let Some(r) = ctl.req.write().take() { (r.on_done)(outcome); }
        comment.set(String::new());
    };

    view! {
        <ShowLet some=move || ctl.req.get() let:r>
            <Dialog eyebrow=r.env.slug.clone() title=r.title.clone()
                    on_close=move || close(ConfirmOutcome::Cancelled)>
                <Diff lines=r.diff.clone()/>
                <p class="ln-muted">"Live users in " {r.env.slug.clone()}
                   " get the new state within 5 seconds. You can undo it from the toast or the audit log."</p>
                <TextArea label="Comment (required)" bind:value=comment/>
                <div class="ln-dialog-actions">
                    <Button variant="ghost" on:click=move |_| close(ConfirmOutcome::Cancelled)>"Cancel"</Button>
                    <Button variant="primary" disabled=Signal::derive(move || !ok.get())
                            on:click=move |_| close(ConfirmOutcome::Confirmed { comment: comment.get() })>
                        {r.cta.clone()}
                    </Button>
                </div>
            </Dialog>
        </ShowLet>
    }
}
```

---

## 8. Accessibility and keyboard

Target: WCAG 2.2 AA.

- **Matrix is an ARIA grid**: `role="grid"`, rows `role="row"`, cells `role="gridcell"`, one roving tab stop. Arrows move between cells, `Home`/`End` to row start/end, `PageUp/PageDown` by 10 rows. `Space` toggles the focused cell, `Enter` opens the flag page on that environment, `Shift+Space` adds the cell to a multi-selection, `Esc` clears the selection.
- Switches are `role="switch"` with `aria-checked` and a full label ("Toggle checkout_ab in prod"); disabled ones explain why via `aria-describedby`. On/off is shown by text and position, never colour alone; protected columns are marked by text (`protected`) as well as the `--signal` underline.
- Dialogs: focus moves in, is trapped, `Esc` closes, focus returns to the opener; `Ctrl/⌘+Enter` submits when the primary button is enabled.
- Toasts: `role="status"` in a polite live region; the Undo button is reachable by keyboard (`Ctrl/⌘+Z` as well); the timer pauses on focus.
- Every loading region sets `aria-busy`; skeletons are `aria-hidden`.
- Visible focus ring (`2px var(--focus)`, offset 2 px) on everything focusable; targets ≥ 24 × 24 px.
- `prefers-reduced-motion`: flashes, slides and the toast timer animation are disabled (the toast still lasts 5 s).
- Contrast: `--ink-muted` on `--bg` is ≥ 6.5:1 in night and ≥ 6:1 in day; status colours are used with text.
- Language and labels: every input has a visible `<label>`; error messages are tied with `aria-describedby` and announced (`role="alert"`).

**Global shortcuts** (shown with `?`): `/` focus search · `c` create flag · `g f` flags · `g s` segments · `g e` evaluate · `g a` audit · `g t` tokens · `g k` environments and keys · `t` toggle theme. Shortcuts are ignored while typing in an input.

---

## 9. Performance targets

| Metric | Target |
|---|---|
| WASM bundle | ≤ 1.5 MB gzip |
| First render of the matrix (100 flags × 13 envs) on a mid laptop | ≤ 1.0 s after the API response |
| Toggle feedback (optimistic) | next frame (< 16 ms) |
| Re-render on a single remote change | one cell |
| Rows | virtualised above 300 rows |

---

## 10. Open points and proposed API additions

| # | Item | Proposed resolution |
|---|---|---|
| U1 | Role names for the role strip | **Accepted (D12.10)**: `/me/permissions` returns the effective `role` per project/environment (05 §4). |
| U2 | Atomic "create in two projects" | **Accepted (D12.10)**: `create_feature` op in `/changes` (05 §10). |
| U3 | Undo of multi-object writes | **Accepted (D12.10)**: `POST /audit/groups/{group_id}/revert` (05 §17). |
| U4 | *Request Editor access* and *Ping owner* | **Deferred (D12.10).** Later: `POST /projects/{p}/access-requests` and `POST /projects/{p}/features/{f}/ping` creating in-app notifications; email only if SMTP is configured. |
| U5 | Feature usage on the flag page | Open. Data comes from Prometheus (D12.1); proposed `usage` block (last requested per env) on `GET /projects/{p}/features/{f}`, `null` without `VEXIL_PROMETHEUS_URL`. |
| U6 | Snapshot age on the environments page | Open. Proposed `snapshot: {revision, age_ms}` on the environment GET. |
| U7 | Shadow diff from the UI | **Deferred (D12.10)**: CLI only (`vexil shadow`). |
| U8 | Archived flags and the SDK | **Resolved (D12.5)**: archived flags keep being served unchanged; delete is allowed only after `archive_min_days` (default 30), and only delete removes a flag from SDK responses. |
| U9 | `none` role ("No access") | **Deferred (D12.10)**. |
