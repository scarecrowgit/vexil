# 04 · Runtime API (Flagsmith-compatible)

Status: **draft for review** · builds on [00-decisions.md](00-decisions.md) (D4, D5, D7, D8) · machine-readable contract: [`openapi/runtime.yaml`](../../openapi/runtime.yaml).

The runtime is the public, read-only half of Vexil. It must be indistinguishable from self-hosted Flagsmith **to `@flagsmith/flagsmith` 12.2–12.4** (`/isomorphic`, `/react`), which is the only client in use. Anything the SDK does not read is out of contract, and is listed as a deliberate difference in §9.

Everything below was checked against the published SDK sources (`src/flagsmith-core.ts` inside the npm tarballs of 12.2.0, 12.3.0 and 12.4.0). Line numbers refer to **12.4.0** unless marked otherwise; §8 lists every SDK behaviour the contract depends on.

---

## 1. Base URL, routing and authentication

- Consumers configure `api = "https://flags.example.com/api/v1/"`. The SDK only appends a trailing slash if one is missing (`utils/ensureTrailingSlash.ts`), then concatenates `flags/`, `identities/` and `analytics/flags/`. So all runtime routes live under **`/api/v1/`** (configurable: `VEXIL_RUNTIME_BASE_PATH`, default `/api/v1`, for deployments behind a path-prefixing proxy).
- Routes are matched **with and without** the trailing slash. Flagsmith (Django `APPEND_SLASH`) would 301 a slash-less GET and break a slash-less POST. Vexil serves both directly, which is strictly more lenient. The SDK always sends the slash.
- Every request authenticates with the header `X-Environment-Key: <key>`:
  - **client key**: imported Flagsmith keys as is, or new `vx_c_…`. Looked up in a `HashMap<Box<str>, Arc<EnvironmentDocument>>`. During a rotation grace period (D12.3) the map holds both the current and the previous key; the previous one stops resolving at `previous_client_key_expires_at` (checked per request, then dropped at the next snapshot rebuild).
  - **server key**: imported Flagsmith `ser.…` keys, or new `vx_s_…`. Stored hashed (D7), so the runtime hashes the header with SHA-256 **only when it has a server-key prefix** and looks the hash up in a second map. Server keys work on every endpoint, as in Flagsmith. The environment document (§5) *requires* a server key.
- The runtime never reads cookies or `Authorization`, and grants nothing beyond reading flags (D4).

| Situation | Status | Body (Flagsmith/DRF style) |
|---|---|---|
| Header missing, or key unknown | `403` | `{"detail":"Invalid or missing Environment Key"}` |
| Client key on `/environment-document/` | `403` | `{"detail":"Invalid or missing Environment Key"}` |
| Snapshot not loaded yet (cold start, DB down) | `503` + `Retry-After: 1` | `{"detail":"Service warming up"}` |
| Unknown path | `404` | `{"detail":"Not found."}` |
| Wrong method | `405` + `Allow` | `{"detail":"Method \"PUT\" not allowed."}` |

The SDK turns every non-2xx into a rejected promise (`getJSON`, l. 928–938), which consumers already treat as "every flag off" (fail-soft). Exact status codes therefore matter for logs and dashboards, not for behaviour.

---

## 2. `GET /api/v1/flags/` — environment defaults

Called by `init()`/`getFlags()` when **no identity** is set (l. 244–249). Returns the environment's state for every feature. No segment or identity overrides are applied, because there are no traits, which is also what Flagsmith does.

Request headers sent by the SDK: `X-Environment-Key`, `Flagsmith-SDK-User-Agent: flagsmith-js-sdk/<version>`, optionally `Flagsmith-Application-Name` / `-Version`, plus any `headers` from `init()`. Fetch option `cache: 'no-cache'` (l. 878) makes browsers revalidate with `If-None-Match`.

**200 response** (a JSON array, ordered by `feature.name` so the body and ETag are stable):

```json
[
  {
    "feature": { "id": 101, "name": "wallet_credit_exchange", "type": "STANDARD" },
    "enabled": true,
    "feature_state_value": null
  },
  {
    "feature": { "id": 102, "name": "checkout_ab", "type": "STANDARD" },
    "enabled": true,
    "feature_state_value": 30
  },
  {
    "feature": { "id": 103, "name": "promo_video_url", "type": "STANDARD" },
    "enabled": false,
    "feature_state_value": "https://cdn.example.com/promo.mp4"
  },
  {
    "feature": { "id": 104, "name": "new_locales", "type": "STANDARD" },
    "enabled": true,
    "feature_state_value": "de,fr,pt-BR"
  },
  {
    "feature": { "id": 105, "name": "plan_weights", "type": "STANDARD" },
    "enabled": true,
    "feature_state_value": "{\"year_1\":0,\"month_1\":0,\"month_3\":100}"
  }
]
```

Value encoding follows D8: `boolean_only` → `null`; `bool` → JSON boolean (D12.2); `int`/`percent` → JSON number; `string` → JSON string; `json` → **compact JSON text as a string** (consumers call `getValue(name, {json:true})`, which does `JSON.parse`, l. 711–717). Off-state values are still returned (`enabled:false` + the last value), as in Flagsmith.

Which features are listed: every feature of the project that is not deleted, **archived ones included**. Archiving is an admin-UI concept; dropping an archived flag from the response would silently activate client fallbacks such as `hasFeature(x, {fallback:true})` (l. 823). Deleting a feature is the only way to make it disappear from the response, and the admin allows it only after the feature has been archived for `archive_min_days` (D12.5).

**Response headers**

| Header | Value |
|---|---|
| `Content-Type` | `application/json` |
| `ETag` | `"<env_id>.<revision>"`, strong; the body is a pure function of the environment revision |
| `Cache-Control` | `private, no-cache` (store, but always revalidate; no shared caches, since the body depends on a header) |
| `Vary` | `X-Environment-Key, Origin` (`Origin` only when per-environment CORS is configured, §6) |
| `X-Flagsmith-Document-Updated-At` | Environment `updated_at` as Unix seconds with fraction, e.g. `1764540000.123`. Must parse with `parseFloat`, otherwise the SDK **rejects the response** (l. 915–921). |

`If-None-Match` matching the current ETag → **`304 Not Modified`**, empty body, same headers. Browsers turn the 304 back into the cached 200 transparently, so the SDK never sees it. Node's `fetch` (undici) has no HTTP cache and never sends `If-None-Match`, so server-side consumers always get a 200.

---

## 3. `/api/v1/identities/` — evaluation for an identity

### 3.1 When the SDK uses GET vs POST

From `getFlags()` (l. 215–236):

```
if identity has ≥1 trait  OR  identity has no identifier  → POST identities/  {identifier, transient, traits:[…]}
else                                                         → GET  identities/?identifier=<enc>[&transient=true]
```

After any identity response the SDK **replaces its trait context with the `traits` array from the response** (l. 138–157, after clearing it at l. 238). Its next refresh therefore POSTs those traits again. Hence the hard rule:

> **Vexil echoes every accepted request trait back in `traits`.** If it did not, the SDK's second call for the same user would degrade to a trait-less GET, and brand segments would stop matching.

### 3.2 `POST /api/v1/identities/`

Request (`Content-Type: application/json; charset=utf-8`, l. 884):

```json
{
  "identifier": "user:42",
  "transient": false,
  "traits": [
    { "trait_key": "brand", "trait_value": "a" },
    { "trait_key": "plan", "trait_value": 3, "transient": true }
  ]
}
```

- `identifier`: string, 1..200 Unicode scalar values, no control characters. **May be absent** (the SDK POSTs when it has traits but no identifier, l. 217). Then Vexil generates `"<uuid v4>"` and returns it, as Flagsmith does for transient identities. The SDK stores the returned identifier (l. 153–156).
- `transient` (top level and per trait): accepted, echoed per trait, otherwise ignored. Vexil never persists identities or traits, so every identity is effectively transient.
- `trait_value`: string | number | boolean | null. The SDK drops `undefined` values before sending (l. 227–233). `null` means "trait not set" (`IS_NOT_SET` matches). Flagsmith uses `null` to delete a stored trait, and since nothing is stored here the effect for evaluation is the same.
- Duplicate `trait_key`: the last one wins.
- Unknown JSON fields are ignored. A missing `Content-Type` is tolerated: the body is parsed as JSON regardless.

Evaluation: [03-evaluation.md](03-evaluation.md). Identity override → segment override (lowest `priority`) → environment state, using **only the traits in this request**.

**200 response**:

```json
{
  "identifier": "user:42",
  "flags": [
    {
      "feature": { "id": 101, "name": "wallet_credit_exchange", "type": "STANDARD" },
      "enabled": true,
      "feature_state_value": null
    },
    {
      "feature": { "id": 102, "name": "checkout_ab", "type": "STANDARD" },
      "enabled": true,
      "feature_state_value": 50
    }
  ],
  "traits": [
    { "trait_key": "brand", "trait_value": "a" },
    { "trait_key": "plan", "trait_value": 3, "transient": true }
  ]
}
```

`flags` contains the same feature set and ordering as `/flags/`. `traits` echoes the accepted traits in request order. `transient` is present only when it was `true` in the request. Headers: `Cache-Control: no-store`, `Content-Type: application/json`, `X-Flagsmith-Document-Updated-At`.

**Zero writes**: the handler touches only the in-memory snapshot (D5). Load-test acceptance (spec §11.3) asserts that `pg_stat_database.xact_commit` does not move during a 500 rps run.

### 3.3 `GET /api/v1/identities/?identifier=<id>[&transient=true]`

Same response shape. Evaluated with **no traits**: identity overrides apply, segments that need traits do not match, and `traits` is `[]`.

This is the one real semantic difference from Flagsmith, which evaluates GET with the identity's **stored** traits. When it happens with SDK 12.x:

- `identify(id)` without traits for a *new* identity, or `init({identity})` without `traits`.
- Hydration through `serverState` whose `evaluationContext.identity.traits` is empty, followed by a refresh.

None of the current consumers do this: every identity call carries `brand` or `app`. To make sure of it before cutover:

1. The runtime counts `vexil_runtime_requests_total{endpoint="identities",method="GET"}`, labelled by `Flagsmith-SDK-User-Agent` major.minor.
2. The shadow tool (08-migration.md) replays GET for every identity with overrides.
3. Open question Q1 (§13): an optional per-environment `implicit_traits` map, merged under request traits, if a GET-only consumer appears.

### 3.4 Errors (identities)

| Case | Status | Body |
|---|---|---|
| Body > 16 KiB | `413` | `{"detail":"Request body too large (max 16384 bytes)."}` |
| Not JSON / wrong top-level type | `400` | `{"detail":"JSON parse error - <reason>"}` |
| `identifier` > 200 chars or contains control chars | `400` | `{"identifier":["Ensure this field has no more than 200 characters."]}` |
| GET without `identifier` | `400` | `{"detail":"Missing identifier"}` |
| > 20 traits | `400` | `{"traits":["Ensure this field has no more than 20 elements."]}` |
| `trait_key` empty or > 64 chars | `400` | `{"traits":[{"trait_key":["Ensure this field has no more than 64 characters."]}]}` |
| `trait_value` string > 1024 bytes, or an object/array | `400` | `{"traits":[{"trait_value":["Invalid trait value."]}]}` |

Limits are configurable per installation (`VEXIL_LIMIT_*`). Rejecting with 400 instead of truncating is deliberate: the SDK fails soft, and truncated traits could silently mis-match segments.

**Trait allow list** (optional, per environment, `environment.allowed_trait_keys`): traits not on the list are **dropped silently**. They are not evaluated, not echoed, and counted in `vexil_runtime_traits_dropped_total{env}`. Dropping instead of returning 400 keeps a mis-configured consumer working.

---

## 4. `POST /api/v1/analytics/flags/` — accepted and counted into metrics

The SDK posts per-flag read counts here only with `enableAnalytics: true` (l. 252–279, 946). No consumer enables it today, but it is the only source of real per-flag "last read" data (the SDK fetches all flags in one request, so the server cannot see which flag is read). Vexil returns `200 {}`, validates the body as `{"<feature_name>": <int>}` (≤ 16 KiB), drops names that are not features of the key's environment (bounding cardinality by the feature count), and adds the counts to the in-memory per-feature counters exported as `vexil_runtime_flag_reads_total{environment,feature}` (09-operations.md). **Nothing is written to Postgres** (D12.1); the stale-flag report reads these counters from Prometheus via `VEXIL_PROMETHEUS_URL`.

---

## 5. `GET /api/v1/environment-document/` — server key only

For a future backend SDK in **local evaluation** mode. Returns the environment in the **Flagsmith engine document format**, so the official Flagsmith server-side SDKs (Node, Python, Go…) can be pointed at Vexil without code changes.

- Auth: `X-Environment-Key: <server key>`. A client key returns `403`.
- Response: `200`, `Cache-Control: private, no-cache`, `ETag` as for `/flags/`, with 304 support. The body is pre-serialised at snapshot build time.
- Shape (abridged; full schema is open in `openapi/runtime.yaml`, `additionalProperties: true`):

```json
{
  "api_key": "<client key>",
  "name": "prod",
  "updated_at": "2026-11-30T12:00:00Z",
  "project": {
    "id": 1, "name": "site", "hide_disabled_flags": false,
    "organisation": { "id": 1, "name": "default", "feature_analytics": false, "stop_serving_flags": false, "persist_trait_data": false },
    "segments": [
      { "id": 7, "name": "brand-a",
        "rules": [ { "type": "ALL", "conditions": [], "rules": [
          { "type": "ANY", "rules": [], "conditions": [ { "operator": "EQUAL", "property_": "brand", "value": "a" } ] } ] } ],
        "feature_states": [
          { "feature": {"id":102,"name":"checkout_ab","type":"STANDARD"}, "enabled": true, "feature_state_value": 50,
            "django_id": 9001, "featurestate_uuid": "…", "feature_segment": {"priority": 0}, "multivariate_feature_state_values": [] } ] } ]
  },
  "feature_states": [
    { "feature": {"id":101,"name":"wallet_credit_exchange","type":"STANDARD"}, "enabled": true, "feature_state_value": null,
      "django_id": 501, "featurestate_uuid": "…", "multivariate_feature_state_values": [] } ],
  "identity_overrides": [
    { "identifier": "user:42", "identity_uuid": "…", "environment_api_key": "<client key>",
      "identity_features": [ { "feature": {"id":102,"name":"checkout_ab","type":"STANDARD"}, "enabled": true, "feature_state_value": 100,
        "featurestate_uuid": "…", "multivariate_feature_state_values": [] } ] } ]
}
```

Operator mapping, Vexil → Flagsmith engine: `EQUAL`, `NOT_EQUAL`, `IN`, `CONTAINS`, `REGEX`, `IS_SET`, `IS_NOT_SET`, `PERCENTAGE_SPLIT` map 1:1. `GT/GTE/LT/LTE` map to `GREATER_THAN`, `GREATER_THAN_INCLUSIVE`, `LESS_THAN`, `LESS_THAN_INCLUSIVE`. Semver comparisons append `:semver` to `value`. `NOT_IN` becomes a nested `NONE` rule wrapping an `IN` condition. `NONE` rules are native. Expired identity overrides (`expires_at` in the past) are left out.

Priority: P2. Ships in the MVP behind `VEXIL_ENV_DOCUMENT=on`, which is off by default. See Q2.

---

## 6. CORS

Browser consumers (the sites and the admin SPA) call the runtime cross-origin. `Content-Type: application/json` and the custom headers make **every browser call preflighted**.

| Header | Value |
|---|---|
| `Access-Control-Allow-Origin` | `*` by default, as Flagsmith does: the key is public and no credentials are used. With per-environment origins configured, the request's `Origin` is echoed when allowed (+ `Vary: Origin`) and the header is omitted when not |
| `Access-Control-Allow-Methods` | `GET, POST, OPTIONS` |
| `Access-Control-Allow-Headers` | `X-Environment-Key, Content-Type, Flagsmith-SDK-User-Agent, Flagsmith-Application-Name, Flagsmith-Application-Version, If-None-Match` + `VEXIL_CORS_EXTRA_HEADERS` (for custom `init({headers})`). Comparison is case-insensitive |
| `Access-Control-Expose-Headers` | `ETag, X-Flagsmith-Document-Updated-At` |
| `Access-Control-Max-Age` | `7200` (Chromium's cap; Firefox allows 86400) |
| `Access-Control-Allow-Credentials` | never sent |

**Preflight cannot be per-environment.** `OPTIONS` carries the *names* of the requested headers but not the `X-Environment-Key` value. So preflight is answered from the **installation-wide** origin policy: `*`, or the union of all environments' `allowed_origins`. The per-environment origin list (`environment.allowed_origins`, empty = any) is enforced on the actual GET/POST. A disallowed origin gets a normal 200 **without** `Access-Control-Allow-Origin`, so the browser blocks it. Requests without `Origin` (server-side consumers, curl) are never restricted by CORS. This is defence in depth only: the client key is public by design.

`OPTIONS` returns `204` with no body, and is exempt from authentication and from the per-key rate limit. It is limited per IP.

---

## 7. Protection: limits and rate limiting

**Body and parsing**: `DefaultBodyLimit::max(16 * 1024)`, mapped to the JSON 413 above. Request timeout 2 s (`tower_http::timeout`), header read timeout 5 s, HTTP/1.1 keep-alive and h2c enabled. Server-side consumers reuse connections.

**Rate limiting** with `governor`: in-process per replica, so the effective limit is N × the configured value. That is acceptable because the limits are for protection, not quotas.

| Limiter | Key | Default | Applies to |
|---|---|---|---|
| per IP | client IP | 50 rps, burst 200 | all runtime routes incl. `OPTIONS`; not `/health`, `/ready` |
| per key | environment key | 2 000 rps, burst 4 000 | `/flags/`, `/identities/`, `/analytics/flags/`, `/environment-document/` |
| unknown-key | client IP | 5 rps, burst 20 | requests that end in 403: slows down key scanning |

- Client IP comes from `X-Forwarded-For` / `CF-Connecting-IP` **only if the TCP peer is in `VEXIL_TRUSTED_PROXIES`** (CIDR list), otherwise from the socket address.
- `VEXIL_RL_IP_EXEMPT` (CIDR list, e.g. the cluster pod network) exempts SSR servers. Server-side rendering funnels many users through a few IPs.
- Keyed state lives in `governor`'s `DashMap` store, pruned every 60 s with `retain_recent()`, so memory stays bounded under IP-spraying scanners.
- 429 response: `Retry-After: <s>`, body `{"detail":"Request was throttled. Expected available in <s> seconds."}` (DRF wording). Counted in `vexil_runtime_rate_limited_total{limiter}`.

---

## 8. SDK compatibility notes (what the contract relies on)

Source: `@flagsmith/flagsmith` 12.4.0 `src/flagsmith-core.ts`. 12.2.0 and 12.3.0 are identical on every point below unless noted.

| # | SDK behaviour | Where | Consequence for Vexil |
|---|---|---|---|
| S1 | `api` only gets a trailing slash appended; default is the Flagsmith cloud URL | `utils/ensureTrailingSlash.ts`; l. 53, 323, 360 | Routes under `/api/v1/`; consumers **must** set `api` (they already do) |
| S2 | No identity → `GET {api}flags/`; identity with traits or no identifier → `POST {api}identities/`; else `GET {api}identities/?identifier=…[&transient=true]` | l. 215–249 (12.2: l. 210, 227, 237) | §2, §3.1 |
| S3 | Headers: `X-Environment-Key`; `Content-Type: application/json; charset=utf-8` on non-GET; `Flagsmith-SDK-User-Agent: flagsmith-js-sdk/<v>`; optional `Flagsmith-Application-Name/-Version`; user `headers` merged last | l. 881–901 | CORS allow list (§6). Custom `headers` need `VEXIL_CORS_EXTRA_HEADERS` |
| S4 | `fetch(url, {cache:'no-cache'})` | l. 878 | Browsers revalidate → ETag/304 on `/flags/` is useful. Node never sends conditionals |
| S5 | Response parsing reads only `flags[].feature.name`, `.feature.id`, `.enabled`, `.feature_state_value`, optional `.variant`, `.reason`, `.metadata.experiment`; `traits[].trait_key`, `.trait_value`, `.transient`; `identifier` | l. 113–157 | Minimal wire shape (§2, §3). Extra Flagsmith fields (`id`, `environment`, `identity`, `feature_segment`, feature `created_date`/`description`/…) are not needed and are left out |
| S6 | Flag map key = `feature.name.toLowerCase().replace(/ /g,'_')` | l. 123 | Names that collide after normalising would shadow each other. The name regex prevents it for new flags; the importer reports legacy collisions |
| S7 | Trait keys: 12.2 **lowercases** response trait keys; 12.3+ keep case | 12.2 l. 131; 12.4 l. 139 | Echo keys exactly as received. Segment matching on trait keys is case-sensitive (03-evaluation.md) |
| S8 | After an identity call, request traits are cleared and replaced by response `traits` | l. 238, 148–157 | **Must echo traits** (§3.1) |
| S9 | `identify(id)` keeps old traits only if `id` is unchanged; a different id starts with `{}` | l. 619–641 | Account switch with `identify("user:2",{brand})` POSTs fresh traits. Fine |
| S10 | Response for a stale identity is discarded client-side (identity changed in flight) | l. 108–111, 907–914 | No server requirement; consumers additionally serialise calls |
| S11 | `x-flagsmith-document-updated-at` header, if present, must `parseFloat` to a number or the response is **rejected** | l. 915–926 | Emit Unix seconds as a float only (§2). Shadow/contract tests cover it |
| S12 | Non-2xx → `Promise.reject(new Error(parsedBody))`; empty 2xx body → resolves with `"API Response: <status>"` string | l. 928–938 | Errors fail soft on the consumer side. Every 2xx endpoint returns a JSON body |
| S13 | `hasFeature(k,{fallback})` uses the fallback **only when the flag is absent**; `getValue` falls back only when value is `null` | l. 818–842, 696–724 | Archived features stay in responses (§2); `boolean_only` value is `null` (D8) |
| S14 | `getState()` = `{api, flags, ts, evaluationContext, identity, evaluationEvent}`; `setState()` overwrites `this.api` with `state.api` | l. 643–671 | serverState is produced by the SDK, so no server work. **Gotcha:** if SSR uses an internal URL and the browser `FlagsmithProvider` gets `serverState` without `options.api`, the browser will call the internal URL. Consumers pass `options.api` (verify in contract test C5) |
| S15 | No built-in request timeout | `getJSON` | The 3 s timeout is the consumers' own fetch/AbortController. The runtime p99 target is far below it |
| S16 | `POST {api}analytics/flags/` every 10 s when `enableAnalytics` | l. 252–279, 434–444 | Accepted, counted into Prometheus metrics (§4) |
| S17 | `realtime: true` uses an SSE stream at `realtime.flagsmith.com`; `enableEvents` posts to `events.api.flagsmith.com` | l. 335, 399; `event-processor.d.ts` | Out of scope (spec §1). Neither touches the runtime URL |
| S18 | 12.4 adds `metadata.experiment` parsing | 12.4 l. 122–135 | Not emitted (no experiments). The field is optional |

---

## 9. Deliberate differences from Flagsmith

1. **Traits are not stored** (spec §4). POST evaluates request traits only; GET evaluates with none (§3.3). Flagsmith merges stored and request traits.
2. **Identities are not created.** Admin-side identity lists contain only identities with overrides.
3. **Minimal flag objects** (S5). Shadow diff compares the SDK-visible projection: `{name → (id, enabled, feature_state_value)}`, plus `identifier` and the trait echo.
4. **Lenient routing** (no slash redirects) and **stricter input limits** (§3.4).
5. **No multivariate / percentage split** on the wire: `variant` and `multivariate_feature_state_values` are never populated.

---

## 10. Hot path implementation (axum)

```rust
// vexil-runtime/src/lib.rs (sketch)
pub struct Snapshot {
    by_client_key: HashMap<Box<str>, Arc<EnvDoc>, foldhash::fast::RandomState>,
    by_server_key_hash: HashMap<[u8; 32], Arc<EnvDoc>, foldhash::fast::RandomState>,
}

pub struct EnvDoc {                 // built once per (env, revision), immutable
    env_id: i64,
    revision: i64,
    etag: HeaderValue,              // "\"<env_id>.<revision>\""
    updated_at_hdr: HeaderValue,    // "1764540000.123"
    flags_body: Bytes,              // full pre-serialised GET /flags/ body
    flags_array: Bytes,             // same bytes, reused inside identity responses
    fragments: Box<[Bytes]>,        // per feature: serialised default flag object
    engine: vexil_core::CompiledEnv,// segments (regexes pre-built), overrides by priority,
                                    // identity overrides: HashMap<Box<str>, Box<[(usize, Bytes)]>>
    env_document: Option<Bytes>,    // §5, when enabled
    counters: Box<[AtomicU64]>,     // per-feature evaluation counts, indexed like `fragments`
    cors: CorsPolicy,
    allowed_trait_keys: Option<HashSet<Box<str>>>,
}

pub struct RuntimeState { snap: ArcSwap<Snapshot> /* + limiters, metrics handles */ }

async fn get_flags(State(st): State<Arc<RuntimeState>>, h: HeaderMap) -> Response {
    let snap = st.snap.load();                       // lock-free, no refcount bump
    let Some(env) = resolve_key(&snap, &h) else { return forbidden() };
    if h.get(IF_NONE_MATCH).is_some_and(|v| etag_matches(v, &env.etag)) {
        return not_modified(env);
    }
    env.count_all();                                 // relaxed atomic adds
    ok_json(env.flags_body.clone(), env)             // Bytes clone = refcount++, zero copy
}

async fn post_identity(State(st): State<Arc<RuntimeState>>, h: HeaderMap, body: Bytes) -> Response {
    let snap = st.snap.load();
    let Some(env) = resolve_key(&snap, &h) else { return forbidden() };
    let req: IdentityReq<'_> = match serde_json::from_slice(&body) {   // borrows &str from `body`
        Ok(r) => r, Err(e) => return bad_request_parse(e),
    };
    let req = match validate(req, &env.allowed_trait_keys) { Ok(r) => r, Err(p) => return p };
    // Evaluation returns, per feature, either "default" or a pointer to an override fragment.
    // Fast path: no identity override and no segment override in env → reuse flags_array.
    SCRATCH.with_borrow_mut(|buf| {                  // thread-local Vec<u8>, reused, never shrinks below 16 KiB
        buf.clear();
        buf.extend_from_slice(br#"{"identifier":"#);
        serde_json::to_writer(&mut *buf, req.identifier()).unwrap();
        buf.extend_from_slice(br#","flags":"#);
        env.engine.write_flags(buf, &env.fragments, &env.flags_array, &req.traits, req.identifier());
        buf.extend_from_slice(br#","traits":"#);
        serde_json::to_writer(&mut *buf, &req.traits_echo()).unwrap();
        buf.push(b'}');
        ok_json_nostore(Bytes::copy_from_slice(buf), env)   // one exact-size allocation per response
    })
}
```

Points that keep p99 < 20 ms at 500 rps on 2 vCPU with margin (the expected cost is tens of µs per request):

- **No DB, no locks, no awaits** after the body is read. `ArcSwap::load()` returns a guard without touching the refcount.
- **Pre-serialised fragments**: an identity response is mostly `memcpy` of fragments that were built when the snapshot was compiled. Only the identifier and trait echo are serialised per request.
- **Borrowed deserialisation** (`#[serde(borrow)] &str` / `Cow`) and a `SmallVec<[Trait; 8]>` for traits, so no allocation per trait.
- **Regexes and semver values** are compiled at snapshot build. A `REGEX` condition uses `regex::Regex` with a size limit (03-evaluation.md).
- **Metrics without labels on the hot path**: per-feature counters are plain `AtomicU64`s inside `EnvDoc`. They are exported only to Prometheus (scrape-time read of the atomics); the runtime never writes to Postgres (D12.1). "Last requested" in the stale-flag report is a Prometheus query made by the admin (`VEXIL_PROMETHEUS_URL`). Endpoint latency histograms use `metrics` with static label sets.
- Snapshot swap (D5) builds the new `EnvDoc` on a blocking task and swaps a new `Snapshot` map. Requests already in flight keep the old `Arc` until they finish.

---

## 11. Health and readiness

| Endpoint | Purpose | Responses |
|---|---|---|
| `GET /health` | liveness: the process is up and the event loop answers | always `200 {"status":"ok"}` |
| `GET /ready` | readiness: can serve correct flags | `200 {"status":"ready","environments":6,"snapshot_age_seconds":0.8,"db":"up"}`; `503 {"status":"not_ready","reason":"snapshot not loaded"}` before the first full load, or when `snapshot_age_seconds > VEXIL_SNAPSHOT_MAX_AGE` (if set) |

`db: "down"` does **not** make `/ready` fail. The runtime keeps serving the last snapshot (D5). Neither endpoint is rate-limited or requires a key. Both live on the runtime listener. The admin listener has its own `/health` and `/ready`.

---

## 12. Contract test plan

Goal (spec §11.1): prove the real SDK cannot tell Vexil from Flagsmith.

### 12.1 Harness

- `tests/contract/` is a Node 22 + Vitest project. It installs three SDK versions side by side through npm aliases, `sdk122: npm:@flagsmith/flagsmith@12.2.0`, `sdk123: …@12.3.0` and `sdk124: …@12.4.0`, pinned in the lockfile. Every test runs once per version (`describe.each`).
- Global setup: start Postgres (testcontainers), run `vexil migrate`, load the fixture project with `vexil import json tests/contract/fixture.json`, start `vexil serve --mode runtime` on a random port, and wait for `/ready`. The fixture has two environments, 6 features covering every `value_kind`, segments `brand-a`/`brand-b`, segment overrides with priorities, and identity overrides, one of them expired.
- SDK instances come from `createFlagsmithInstance()` (`/isomorphic`) with `api: http://127.0.0.1:<port>/api/v1/` and Node's global `fetch`. Browser behaviour (CORS, 304) runs in Playwright (Chromium) against a static page loading the SDK UMD build.
- A request-recording proxy in front of Vexil asserts the **wire**, not only the SDK outcome.

### 12.2 Cases

| ID | Scenario | Assertions |
|---|---|---|
| C1 | `init({environmentID, api})`, no identity | One `GET flags/`; `hasFeature`/`getValue` for every kind match the fixture; `json` value round-trips via `getValue(k,{json:true})` |
| C2 | `init` with `identity:"brand:a", traits:{brand:"a"}` | One `POST identities/` with the trait; segment override applied; `getAllTraits()` = `{brand:"a"}` |
| C3 | Refresh after C2 (`getFlags()`) | Second call is again a **POST** carrying the echoed trait (S8) |
| C4 | `identify("user:1",{brand:"a"})` then `identify("user:2",{brand:"b"})`, plus an overlapping in-flight switch with a delayed proxy | Second POST has only `brand:"b"`; final flags are user:2's; a late user:1 response is discarded (S10) |
| C5 | Server `getState()` → client `FlagsmithProvider serverState` (React 18 + jsdom) with and without `options.api` | `useFlags` renders server flags before any fetch; with `options` exactly one refresh goes to the **public** api (S14) |
| C6 | `hasFeature(k,{fallback:true})` when Vexil is stopped, when it returns 503, and when `k` is absent | Fallback `true`; when `k` is present with `enabled:false` → `false` |
| C7 | Timeout / fail-soft: proxy delays 5 s, consumer-style 3 s `AbortController` fetch | `init` rejects; flags read as off / fallback; no unhandled rejection |
| C8 | Identity override (incl. expired) and segment priority | Override wins; expired override ignored; lower `priority` wins |
| C9 | `identify("user:1")` with no traits | GET path, `traits:[]`, identity override still applies (documents §3.3) |
| C10 | Traits with no identifier (`setTraits` before identify) | POST without `identifier`; response has a generated identifier; SDK adopts it |
| C11 | `X-Flagsmith-Document-Updated-At` | Present, parses as float, SDK resolves |
| C12 | Browser: preflight + GET/POST from another origin; 2nd `GET flags/` | Preflight 204 with the headers of §6; 2nd call revalidates, server logs a 304, SDK flags unchanged |
| C13 | Limits: 21 traits, 201-char identifier, 17 KiB body, bad key | 400/400/413/403 with the bodies of §1/§3.4; the SDK rejects, flags stay at defaults |
| C14 | Propagation | Admin API toggles a flag; within 5 s `getFlags()` sees it (with ≥ 2 runtime replicas) |

### 12.3 Consumer mocks replayed

The consumers' e2e suites (Playwright + MSW) mock `GET`/`POST …/identities/`. Their mock payloads are copied into `tests/contract/consumer-mocks/*.json`, with names and data genericised. For each mock, the fixture seeds the same state, and the test asserts that Vexil's real response, run through the SDK, produces the **same `getAllFlags()` and `getAllTraits()`** as the mock. The test fails if a mock depends on a field Vexil does not emit. Then the consumers' suites run once in CI with MSW disabled, pointed at a Vexil container.

### 12.4 Schema and golden tests (Rust side)

- `insta` snapshot tests of every runtime response for the fixture.
- Every response in integration tests is validated against `openapi/runtime.yaml` (`jsonschema` crate). CI fails if the `utoipa`-generated spec differs from the committed file.
- Golden files recorded from the live Flagsmith during the shadow phase (08-migration.md) replay through the comparator with the SDK-visible projection from §9 item 3.

### 12.5 Load (spec §11.3)

`oha`/k6: 500 rps `POST /identities/` with random `user:<n>` and `brand` traits, 10 min, 2 vCPU limit. Pass: server-side p99 < 20 ms (from `vexil_runtime_request_duration_seconds`), 0 errors, and **0 DB writes**: `xact_commit` and `tup_inserted` deltas from `pg_stat_database` stay at 0 (the runtime has no write path at all, D12.1).

---

## 13. Open questions

- **Q1** GET `/identities/` without stored traits (§3.3): is the runtime counter plus shadow replay enough, or should per-environment `implicit_traits` ship in the MVP?
- **Q2** Environment document (§5): commit to Flagsmith-engine-format parity so the official server SDKs work, or define a smaller Vexil-native document? Parity needs 03-evaluation.md to match engine semantics for `PERCENTAGE_SPLIT` hashing and regex dialect.
- **Q3** Exact Flagsmith status/body for a missing identifier and for an invalid key (DRF 403 vs 401): confirm against the live instance in the shadow phase. The SDK does not care.
- **Q4** Should `/identities/` also emit Flagsmith's `reason` field (e.g. `"SEGMENT:brand-a"`)? The SDK passes it through to `flag.reason` (S5), which would be handy for QA, but it breaks the zero-diff shadow projection unless excluded.
