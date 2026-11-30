# 08 · Migration from Flagsmith

Status: **draft for review** · builds on [00-decisions.md](00-decisions.md) (D5 snapshot, D7 ids and keys, D8 value kinds).

The migration has three tools and one procedure:

| Piece | Command | Purpose |
|---|---|---|
| Importer | `vexil import flagsmith` | Copies configuration (not runtime identities) from Flagsmith into Vexil. Re-runnable. |
| Decision file | `import-decisions.yaml` | Every ambiguous or non-conforming item is written here for a human to decide. Nothing is dropped or renamed silently. |
| Shadow diff | `vexil shadow` | Calls Flagsmith and Vexil with the same requests and diffs the answers. Target: 0 differences. |
| Cutover | runbook below | Freeze → final import → shadow = 0 → DNS switch → watch → keep Flagsmith read-only for 2 weeks. |

---

## 1. Importer: `vexil import flagsmith`

### 1.1 Sources

```
vexil import flagsmith \
  --source postgres://readonly@flagsmith-db/flagsmith   # or --source-dump ./flagsmith.dump
  [--source-api https://flagsmith.example/api/v1/ --source-api-key-file ./master.key]
  --decisions ./import-decisions.yaml
  --mode fresh|sync
  [--dry-run] [--projects site,admin] [--report ./import-report.json]
```

- **Postgres (primary).** A read-only connection to the Flagsmith database, or a `pg_dump` custom-format file. With `--source-dump` the importer restores the dump into a throwaway schema in a temporary Postgres (testcontainers locally, or a given `--scratch-db` URL) and reads from it. This is the only source that can efficiently find identities **with** overrides among ~2 million identities without enumerating all of them.
- **Admin API (fallback).** Uses the Flagsmith Admin API with a master key: `/projects/`, `/environments/?project=`, `/projects/{id}/features/`, `/projects/{id}/segments/`, `/environments/{key}/featurestates/`, `/features/feature-segments/?environment=&feature=`, and identity overrides through `featurestates/?feature={id}&anyIdentity=1` per feature (verify against the deployed Flagsmith version during the first rehearsal). The API source cannot import the audit log faithfully and is slower; use it only if the DB is unreachable.

The importer never writes to Flagsmith.

### 1.2 Mapping, table by table

Flagsmith table names below are from its Django models; the importer pins the Flagsmith schema version it was tested against (`django_migrations` max per app) and refuses to run on an unknown schema unless `--force-schema`.

| Flagsmith | Vexil | Notes |
|---|---|---|
| `organisations_organisation` | (installation) | One org per installation. If the source has several orgs, `--organisation <id>` is required. |
| `projects_project` | `project` | **id preserved.** `slug` derived from name (`site`, `admin`, …) and recorded in the decision file for confirmation. |
| `environments_environment` | `environment` | **id preserved.** `api_key` → `client_key` **verbatim** (D7). `slug` from name (`dev`, `stage`, `prod`, `production` …). `protected` is not a Flagsmith concept: the decision file proposes `protected: true` for names matching `prod|production|live` and asks for confirmation. |
| `environments_environmentapikey` (server-side keys, `ser.…`) | `environment.server_key_hash` | Imported only if `active` and not expired; the clear key is hashed (D7) and never stored. Unused today — imported so a future backend SDK keeps working with the same key. |
| `features_feature` | `feature` | **id preserved.** `name`, `description`, `created_date` → `created_at`. `is_archived` (if present) → `archived_at` = import time (archived features keep being served, as in Flagsmith — D12.5). `default_enabled` and `initial_value` are Flagsmith project defaults for *new* environments only; they are not copied as state (every environment already has a feature state). They are stored in the import report for reference. `type = MULTIVARIATE` with options → decision item (not supported in MVP; see §1.5). |
| `features_feature_owners` (M2M to users) | `feature_owner` | Owners resolve to pre-created users in `invited` status (§1.4). Group owners (`features_feature_group_owners`) → expanded to their members, listed in the report. |
| `features_featurestate` where `identity_id IS NULL AND feature_segment_id IS NULL` | `feature_state` | One row per feature × environment. **Live version only**: for v1 versioning pick, per (feature, environment), the row with the highest `version` whose `live_from <= now()`; for environments with v2 versioning (`use_v2_feature_versioning`), pick states of the latest published `feature_versioning_environmentfeatureversion` with `live_from <= now()`. Future `live_from` (scheduled changes) and unpublished versions / open change requests → decision items, not imported. |
| `features_featurestatevalue` | `feature_state.value` | `type` ∈ `int` / `bool` / `unicode` with `integer_value` / `boolean_value` / `string_value`. Value kind inference in §1.3. |
| `features_featuresegment` | `segment_override.priority` | `priority` copied as is (Flagsmith: lower number wins — same rule as Vexil, D6). Ties are broken by Flagsmith id, which Vexil also uses as the tie-breaker (override id = feature segment id). |
| `features_featurestate` where `feature_segment_id IS NOT NULL` | `segment_override` (`enabled`, `value`) | Same live-version rule as above. |
| `segments_segment` | `segment` | **id preserved.** Feature-specific segments (`feature_id IS NOT NULL`) are imported as normal project segments named `<feature>__<segment>` and listed in the report. |
| `segments_segmentrule` (tree via `segment_id` / `rule_id`) | `segment.rules` (JSON tree) | `type` `ALL` / `ANY` / `NONE` map 1:1. Flagsmith always wraps conditions in `ALL → ANY`; the importer keeps the tree as is (no "simplification"), so evaluation is structurally identical. |
| `segments_condition` | rule conditions | Operator mapping in §1.3.2. |
| `environments_identities_identity` + `features_featurestate` where `identity_id IS NOT NULL` | `identity_override` | **Only identities that own at least one feature state** are imported (≈ tens of rows). `comment` = `imported from Flagsmith`, `expires_at` = null (the decision file offers a default TTL for dev/QA environments). |
| `environments_identities_identity` without overrides, `environments_identities_trait` | — | **Not imported** (~2 million rows). Traits are request-time only in Vexil. See §1.6 for the stored-trait risk check. |
| `users_ffadminuser` + `organisations_userorganisation` | `app_user` (status `invited`) + `invite` | Email, first/last name. **No passwords, no 2FA secrets.** Org role `ADMIN` → `admin`; `USER` → `member`. The decision file names the initial `owner`(s). Users whose Flagsmith account is inactive → skipped, listed. |
| `audit_auditlog` | `audit_event` (action `legacy.flagsmith`) | Best effort, §1.4. |
| `api_keys_masterapikey` | — | Not imported. Each agent gets its own scoped Vexil token after cutover (06-rbac-security.md). The report lists master keys with `last_used`/name so owners know which agents to re-provision. |
| tags, webhooks, integrations, change requests, user groups/permissions | — | Out of MVP scope; counted in the report so nothing disappears unnoticed. |

### 1.3 Value kind inference

`feature.value_kind` is project-level but Flagsmith stores a typed value per feature state. The importer collects every value of a feature across **all** environments and all override states, then decides:

| Observed values (all states, all environments) | value_kind | Notes |
|---|---|---|
| all `string_value` null / no value row | `boolean_only` | Wire value `null`, as today. |
| all `int`, all within 0..=100, **and** the name or description signals a rollout (`_ab`, `_percent`, `rollout`, `split`, `%`) | `percent` | Wire value stays a number. |
| all `int`, within 0..=100, no rollout signal | `int` + decision item `percent_candidate` | A human picks `int` or `percent`; both serialise identically on the wire, so the choice only affects UI and validation. |
| all `int` (any range) | `int` | |
| all `unicode`, every non-empty value parses as a JSON **object or array** | `json` | Wire value stays a compact JSON **string** (D8), byte-for-byte as Flagsmith stored it is not guaranteed, so the importer stores the parsed value and the shadow diff compares JSON semantically for `json` features. Weight maps such as `{"year_1":0,"month_1":0,"month_3":100}` land here. The decision file may attach a JSON Schema inferred from the observed keys (`additionalProperties: false`, values `integer 0..100`). |
| all `unicode` otherwise (URLs, comma-separated lists, free text) | `string` | Empty string `""` is preserved as `""` (not converted to null), because `getValue(..., {fallback})` behaves differently for `""` and `null`. |
| mixed types across states (e.g. `int` in dev, `unicode` in prod) | decision item `mixed_types` | Options: coerce to `string` (wire changes from number to string where it was int — shadow will show it), or pick the majority type and convert/flag the outliers. |
| all non-null values are `bool` | `bool` (D12.2) | Wire value stays a JSON `true/false`, exactly as Flagsmith returns it. |
| `bool` mixed with other types | decision item `mixed_types` | As above. |

#### 1.3.2 Segment operators

| Flagsmith operator | Vexil operator | Notes |
|---|---|---|
| `EQUAL`, `NOT_EQUAL` | `EQUAL`, `NOT_EQUAL` | Flagsmith compares as string unless the trait is numeric/bool; the evaluation doc (03) defines identical coercion. |
| `IN` | `IN` | Comma-separated value → list. |
| `CONTAINS`, `REGEX` | `CONTAINS`, `REGEX` | Regexes are compiled by the importer; an invalid regex → decision item. |
| `GREATER_THAN`, `GREATER_THAN_INCLUSIVE`, `LESS_THAN`, `LESS_THAN_INCLUSIVE` | `GT`, `GTE`, `LT`, `LTE` | Values with Flagsmith's `:semver` suffix → semver comparison. |
| `IS_SET`, `IS_NOT_SET` | `IS_SET`, `IS_NOT_SET` | |
| `PERCENTAGE_SPLIT` | `PERCENTAGE_SPLIT` (nice-to-have) | Must reproduce Flagsmith's hashing (`md5(segment_id + identity key)`) bit-for-bit or the cohort reshuffles. If not implemented at cutover → decision item and the segment is not imported. Expected count: 0. |
| `NOT_CONTAINS`, `MODULO` | — | Not in Vexil's operator set. Decision item; expected count: 0. |

### 1.4 Users, owners and audit history

- **Users** are created in `invited` status with no credentials. `vexil import` writes invite links to `--invites-out ./invites.csv` (file mode `0600`, never logged); with SMTP configured it can email them instead (`--send-invites`). Feature owners link to these users immediately, so ownership is correct before anyone signs in.
- **Audit log.** Each `audit_auditlog` row becomes an `audit_event` with:
  - `action = 'legacy.flagsmith'`, `occurred_at = created_date`;
  - actor: the mapped user, or `legacy-api-key:<master key name>` for master-key changes, or `legacy-system`;
  - `project_id`, `environment_id`, and the object reference from `related_object_type` / `related_object_id` mapped to the preserved id;
  - `before` / `after` = null; `payload = {"log": "<Flagsmith log text>", "related_object_type": …}`;
  - `imported = true`.

  Imported events are written through the same append-only path as live events (the importer runs as the DB owner during `--mode fresh`; see 06 for audit immutability), so they cannot be edited later either. The UI shows them with a "Flagsmith" badge and no diff.
- The importer itself also audits: one `import.run` event (actor `system:importer`, counts, source fingerprint) plus one `import.create` / `import.update` event per object, so every Vexil object's history starts with its import.

### 1.5 Junk names and the decision file

Every item the importer cannot map with certainty goes into `import-decisions.yaml`. The importer **refuses to apply** (`--mode` without `--dry-run`) while any decision is unresolved.

```yaml
# import-decisions.yaml — generated by `vexil import flagsmith --dry-run`, edited by a human
source_fingerprint: sha256:…        # changes if the source changed since generation
projects:
  - flagsmith_id: 1
    name: "Site"
    slug: site                       # confirm or edit
environments:
  - flagsmith_id: 7
    project: site
    name: "prod"
    slug: prod
    protected: true                  # proposed from name; confirm
features:
  - flagsmith_id: 214
    project: site
    name: "account_page_enabled."    # fails ^[a-z][a-z0-9_]{1,99}$
    problem: invalid_name
    consumers_may_read_this_name: true
    action: rename                   # rename | skip | keep_legacy
    rename_to: account_page_enabled  # suggested; must not clash with an existing name
  - flagsmith_id: 215
    project: site
    name: "explore_card:"
    problem: invalid_name
    action: skip
  - flagsmith_id: 230
    project: site
    name: "test_tempate_prices"      # valid name, but no state changed for 180+ days, off everywhere
    problem: stale_candidate
    action: import                   # import | skip | import_archived
  - flagsmith_id: 102
    project: site
    name: checkout_ab
    problem: percent_candidate
    value_kind: percent              # int | percent
segments: []
identity_overrides:
  default_expires_in: null           # e.g. 30d for dev/QA environments
unsupported: []                      # multivariate, scheduled states, NOT_CONTAINS, … each with action skip|abort
users:
  owners: ["owner@example.com"]
```

Actions for invalid names:

- **`rename`** — import under the new valid name. Safe only if no consumer reads the old name: consumers look flags up **by name**, so a renamed flag silently reads as off/fallback in every consumer that still uses the old name. The report lists, per invalid name, whether it is enabled anywhere; a typical junk name is a duplicate created by accident and is off everywhere.
- **`skip`** — not imported; the shadow diff then reports it as `missing_in_vexil` and that line is auto-accepted only if the decision is `skip`.
- **`keep_legacy`** — imported verbatim with `feature.legacy_name = true`, which exempts it from the regex on import only; the UI shows a "legacy name" badge and offers rename/archive. Use when a consumer depends on the exact name and cannot be changed before cutover. The column exists (`feature.legacy_name`, D12.4); only the importer sets it. Aliases (serving one flag under two names) are out of the MVP.

### 1.6 Stored-trait risk check

Flagsmith persists identity traits and merges them with traits sent in a request; Vexil does not store traits (spec §4). A segment that matches on a trait the consumer does **not** resend on every request would therefore evaluate differently. The importer reports:

- every trait key used in a segment condition, per project;
- for each such key, whether the consumers' known request trait sets (configured in `shadow.yaml`, e.g. `{brand}` for site environments and `{app}` for admin) include it;
- the number of Flagsmith identities that have the key stored.

Expected result: segment conditions use only `brand`, which every consumer sends. Anything else is a blocker to resolve before cutover.

### 1.7 Dry run, modes and idempotency

- **`--dry-run`** reads the source, builds the full import plan in memory, validates it against Vexil's rules (names, value kinds, schemas, segment compilation), writes `import-report.json` and the decision file, and writes **nothing** to the Vexil DB.
- **`--mode fresh`** requires an empty Vexil DB (no projects). It inserts everything with preserved ids inside **one transaction**, then `setval`s every sequence above `max(id)`, bumps all environment revisions and sends one `NOTIFY` per environment. A failure rolls back everything.
- **`--mode sync`** re-imports onto an already imported DB (rehearsals, final import at cutover). Objects are matched by preserved id. For each object:
  - unchanged → no-op (no audit event, no revision bump);
  - changed in Flagsmith and **not** changed in Vexil since the last import (its `updated_by` is still `system:importer`) → updated, audited as `import.update`;
  - changed in Vexil by a person or token → **conflict**: not overwritten, listed in the report; `--on-conflict=flagsmith` overwrites explicitly.
  - deleted in Flagsmith → archived in Vexil (never hard-deleted), listed. Archived flags are still served (D12.5), so `vexil shadow` reports them as `extra_in_vexil` until an admin deletes them (allowed after `archive_min_days`, or immediately during the pre-cutover window with `vexil import flagsmith --delete-removed`, which is audited).
- Re-running with the same source and decisions produces no changes (tested: second run reports `0 created, 0 updated`).
- `source_fingerprint` in the decision file guards against applying decisions made for an older snapshot of the source; the importer re-generates new items and keeps existing answers.

### 1.8 Output

`import-report.json` (machine-readable) and a short Markdown summary on stdout:

```
projects 3 · environments 12 · features 80 (2 skipped, 1 renamed, 1 legacy)
feature states 960 · segments 3 · segment overrides 30 · identity overrides 10
users 15 invited · owners on 70 features · audit events 1000 (legacy)
not imported: identities without overrides ~2M, stored traits ~4M, master keys 2, tags 0, webhooks 0
(illustrative numbers)
decisions: 0 open
```

---

## 2. Shadow diff: `vexil shadow`

### 2.1 What it compares

For **every environment** (client keys are identical in both systems, so one list drives both):

| Identity class | Requests | Traits sent |
|---|---|---|
| none | `GET /api/v1/flags/` | — |
| brand identities `brand:a`, `brand:b`, `brand:c` | `POST /api/v1/identities/` | `{brand: a|b|c}` — and, for a stronger check, the full cross product (every brand identity with every brand trait value) |
| app identity `app:admin` | `POST /api/v1/identities/` | `{app: admin}` |
| every identity that has an override (from the Vexil DB **and** from Flagsmith's `features_featurestate.identity_id`, unioned) | `POST /api/v1/identities/` | the trait set its consumer would send |
| sample of `user:*` | `POST /api/v1/identities/` | `{brand: <stored brand trait>}` |

The sample is drawn from Flagsmith's identity table with `TABLESAMPLE SYSTEM` (default 2 000 per environment, `--sample`), plus edge identifiers (longest, non-ASCII, numeric-looking). Trait templates per environment come from `shadow.yaml`:

```yaml
flagsmith: { url: https://flagsmith.example/api/v1/ }
vexil:     { url: https://flags-vexil.example/api/v1/ }
source_db: postgres://readonly@flagsmith-db/flagsmith   # for sampling identities
concurrency: 16
rate_limit_rps: 50                                       # be gentle with the old service
environments:
  - client_key_from: vexil_db                            # or an explicit list
traits:
  site/*:  { brand: "{identity_brand}" }                 # brand of the identity, or each brand value
  admin/*: { app: admin }
```

**Side effects in Flagsmith.** `POST /identities/` creates or updates identities and traits in Flagsmith. The shadow tool sends `transient: true` when the Flagsmith version supports it (detected on start); otherwise it only uses identities that already exist and sends exactly their stored traits, so the write is a no-op. It never invents new identifiers against Flagsmith.

### 2.2 Normalisation

Both responses are parsed and normalised before comparison:

- flags keyed by `feature.name`; order ignored;
- compared per flag: presence, `enabled`, `feature_state_value` **including JSON type** (number vs string vs null — a type change is a diff);
- `json` features: string values compared as parsed JSON (key order and whitespace ignored), reported as `json_equivalent` info if the text differs;
- `feature.id`: compared only with `--strict-ids` (ids are preserved, so this is expected to pass, but it is not what consumers read);
- ignored: feature-state `id`, `feature.created_date`, `feature.description`, `feature.initial_value`, `default_enabled`, `multivariate_feature_state_values` (empty in both), response `traits` (Flagsmith returns stored + sent traits; Vexil echoes the sent traits; `--compare-traits` turns it on), header order;
- HTTP status and `Content-Type` compared; CORS headers checked on a preflight per environment.

Items resolved by the decision file (`skip`ped flags, renames) are matched through the rename map and shown as `accepted` instead of `diff`.

### 2.3 Report

- `shadow-report.jsonl` — one line per difference:
  ```json
  {"env":"site/prod","request":"POST /identities/","identifier":"user:12345","traits":{"brand":"a"},
   "feature":"checkout_ab","field":"feature_state_value","flagsmith":40,"vexil":"40",
   "kind":"type_mismatch","hint":"value_kind=string but Flagsmith int"}
  ```
  Identifiers of sampled users are hashed in the file (`user:#9f2c…`) unless `--plain-identifiers`; the report is an operational artifact, not a place for personal data.
- `shadow-summary.md` — matrix environment × identity class with `requests / diffs / accepted`, top diff kinds, p50/p99 latency of both systems.
- Exit code `0` only when `diffs == 0`; CI and the cutover checklist rely on it.

---

## 3. Cutover

### 3.1 Preconditions

- Vexil deployed in production (runtime public host, admin behind the allow list), TLS certificate for the **current Flagsmith hostname** already installed on the Vexil ingress, CORS configured for every browser consumer origin.
- Contract tests green against the deployed version (10-testing.md, AC1).
- Load test passed on the production node size (AC3).
- Every human has accepted their invite and set up 2FA/OIDC; every AI agent has its own scoped token (no shared master key).
- DNS TTL of the Flagsmith hostname lowered to 60 s at least 48 h before T0.

### 3.2 Timeline

| When | Step | Done when |
|---|---|---|
| T-14d | `--mode fresh` import into production Vexil; nightly `--mode sync` + `vexil shadow` from now on | Nightly shadow report published; diffs trend to 0 |
| T-10d | Point **dev/stage** consumers at Vexil via `FLAGSMITH_API_URL` (no DNS change); QA uses Vexil admin for dev/stage, Flagsmith stays the source for prod | Dev/stage e2e green; no consumer errors |
| T-7d | Agents and people rehearse their routine operations in Vexil (read-only on prod) | Feedback triaged |
| T-2d | DNS TTL → 60 s; announce the freeze window | |
| **T0 − 30 min** | **Freeze Flagsmith writes**: remove every user's org access except one break-glass admin, revoke master API keys | No new `audit_auditlog` rows |
| T0 − 20 min | Final `vexil import flagsmith --mode sync`; 0 conflicts expected (Vexil prod was read-only) | Report clean |
| T0 − 10 min | `vexil shadow` against every environment | Exit 0 |
| **T0** | Switch the Flagsmith hostname's DNS record to Vexil (or change `FLAGSMITH_API_URL` where consumers allow it) | |
| T0 → T0 + 1 h | Watch: request rate on Vexil ramps to the old rate (~5 rps average, higher at peaks), 4xx `unknown_key` ≈ 0, 5xx = 0, p99 < 20 ms, consumer error rates and A/B cohort sizes unchanged. Flagsmith request rate decays to ~0 after TTL + SWR cache (60 s) | Go/no-go at T0 + 1 h |
| T0 + 1 h | Unfreeze: Vexil prod becomes writable; Flagsmith stays **read-only** | |
| T0 + 14 d | Decommission Flagsmith: final DB dump archived, service stopped | |

### 3.3 Rollback

Rollback is a DNS change: point the hostname back at Flagsmith (TTL 60 s + consumers' 60 s SWR cache ≈ 2 min to converge). Flagsmith was frozen, not modified, so it serves the pre-cutover state.

Changes made in Vexil after T0 must then be back-ported, otherwise they are lost:

1. Freeze Vexil writes (`vexil admin freeze --reason rollback`: the Admin API answers `423 Locked` to all writes).
2. `vexil export changes --since <T0> --format flagsmith-plan > backport.json` — built from `audit_event` (every event carries `before`/`after`): net effect per object (feature state enabled/value, segment overrides, identity overrides, new features), collapsed so that toggled-and-toggled-back changes disappear.
3. Review the plan, temporarily re-enable one Flagsmith master key, run `vexil backport flagsmith --plan backport.json --dry-run`, then without `--dry-run`. It applies the plan through the Flagsmith Admin API and records which operations succeeded.
4. `vexil shadow` (Flagsmith now the reference) → 0 diffs, then revoke the temporary key.

Objects Vexil has but Flagsmith cannot express (identity override TTLs, JSON schemas, `protected`) are listed as `not_backportable` and simply dropped.

### 3.4 Checklist (copy into the cutover ticket)

- [ ] Vexil prod deployed, `/ready` green on all replicas, snapshot age < 5 s
- [ ] TLS for the old hostname on the Vexil ingress; CORS origins verified by preflight
- [ ] Contract tests (SDK 12.2–12.4) green against prod build
- [ ] Load test report attached
- [ ] All users onboarded, agent tokens issued, master keys inventory reviewed
- [ ] `import-decisions.yaml` has 0 open items and is committed to the ops repo
- [ ] Stored-trait risk check: no segment depends on a non-resent trait
- [ ] DNS TTL 60 s for ≥ 48 h
- [ ] Freeze Flagsmith → final sync import → shadow exit 0
- [ ] DNS switched; dashboards watched for 1 h; go/no-go recorded
- [ ] Unfreeze Vexil; Flagsmith read-only; decommission date set (T0 + 14 d)

---

## Open questions

- **Q1.** Resolved (D12.2): Flagsmith `bool` values import as value kind `bool` and stay JSON booleans on the wire.
- **Q2.** Resolved (D12.4): `feature.legacy_name` exists and exempts `keep_legacy` names from the regex; aliases are out of the MVP.
- **Q3.** Does the deployed Flagsmith version support `transient` identities? Determines how gentle the shadow tool can be.
- **Q4.** Resolved (D12.5): archived features are served unchanged, as Flagsmith does.
