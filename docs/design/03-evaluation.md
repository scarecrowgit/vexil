# 03 · Flag evaluation

Status: **draft for review** · builds on [00-decisions.md](00-decisions.md) (D6, D8) and [02-data-model.md](02-data-model.md) (snapshot format).

Evaluation lives in `vexil-core` and is a pure function of `(EnvironmentDocument, EvalContext, now)`: no IO, no allocation beyond the response, deterministic. The same code runs in the runtime, in the admin `POST /evaluate`, in the shadow-diff tool, and (compiled to WASM) in the UI's segment preview and "what does identity X see".

## 1. Inputs

```rust
pub struct EvalContext<'a> {
    pub identifier: Option<&'a str>,        // None for GET /api/v1/flags/
    pub traits: &'a Traits,                 // normalised, see §5
    pub now: DateTime<Utc>,
}

pub enum TraitValue { Str(Box<str>), Int(i64), Float(f64), Bool(bool) }
pub struct Traits(SmallVec<[(Box<str>, TraitValue); 8]>);   // ≤ 20 entries, unique keys
```

Traits come only from the request. They are never stored and never merged with anything server-side.

## 2. Algorithm

Precedence per feature: **identity override → segment override (lowest `priority`, then lowest id) → environment state.** An override replaces both `enabled` and `value`.

```rust
pub enum Reason {
    Default,
    Segment  { segment_id: i64, override_id: i64 },
    Identity { override_id: i64 },
}

pub struct Evaluated<'d> {
    pub feature: &'d CompiledFeature,
    pub enabled: bool,
    pub value: &'d CompiledValue,     // pre-rendered wire JSON (§7)
    pub reason: Reason,
}

pub fn evaluate<'d>(doc: &'d EnvironmentDocument, ctx: &EvalContext)
    -> impl Iterator<Item = Evaluated<'d>>
{
    // Identity overrides for this identifier: FeatureIdx -> override. One hash lookup per request.
    let id_ovr = ctx.identifier.and_then(|id| doc.identity_overrides.get(id));

    // Each segment is evaluated at most once per request, lazily, even if many features use it.
    let mut seg = SegmentMemo::new(doc.segments.len());      // tri-state bitset: unknown/yes/no

    doc.features.iter().enumerate().map(move |(fi, f)| {
        // 1. identity override (expiry re-checked here, so it is exact to the second)
        if let Some(o) = id_ovr.and_then(|v| v.iter().find(|o| o.feature == fi)) {
            if o.meta.expires_at.map_or(true, |t| t > ctx.now) {
                return Evaluated { feature: f, enabled: o.enabled, value: &o.value,
                                   reason: Reason::Identity { override_id: o.meta.id } };
            }
        }
        // 2. segment overrides, already sorted by (priority, id); first match wins.
        //    Segments need an identity: GET /flags/ (identifier = None) skips this step.
        if ctx.identifier.is_some() {
            for so in f.segment_overrides.iter() {
                if seg.matches(so.segment, || doc.segments[so.segment].matches(ctx)) {
                    return Evaluated { feature: f, enabled: so.enabled, value: &so.value,
                                       reason: Reason::Segment { segment_id: doc.segments[so.segment].id,
                                                                 override_id: so.meta.id } };
                }
            }
        }
        // 3. environment state
        Evaluated { feature: f, enabled: f.enabled, value: &f.value, reason: Reason::Default }
    })
}
```

Notes:

- `GET /api/v1/flags/` returns environment states only (no identity → no identity overrides, no segments), exactly like Flagsmith. Its body is pre-serialised in the snapshot (`flags_body`) and served with an ETag; nothing is evaluated per request.
- **Response cache for identities** (optimisation, not semantics): when an identifier has no identity overrides, the flags array depends only on which segments matched. The runtime may cache the serialised flags array keyed by `(revision, matched-segment bitset)` in a small LRU and splice in `identifier`/`traits`. Must be proven equal to the uncached path by a property test.
- Cost per request: one hash lookup + at most (#segments used in this environment) segment evaluations, each bounded by §4/§6 limits. Typical: 3 brand segments × 1 condition.

## 3. Segment rule tree

Stored in `segment.rules` (jsonb), same shape Flagsmith uses, so import is a straight copy:

```json
{
  "type": "ALL",
  "conditions": [],
  "rules": [
    { "type": "ANY",
      "conditions": [ { "property": "brand", "operator": "EQUAL", "value": "a" } ],
      "rules": [] }
  ]
}
```

```rust
pub enum RuleType { All, Any, None }
pub struct RuleNode { pub ty: RuleType, pub conditions: Vec<Condition>, pub rules: Vec<RuleNode> }
pub struct Condition { pub property: String, pub operator: Operator, pub value: Option<String> }
```

Semantics — a node evaluates its conditions **and** its child rules as one list of booleans, then combines them:

| Type | Result | On an empty list |
|---|---|---|
| `ALL` | every item true | `true` |
| `ANY` | at least one item true | `false` |
| `NONE` | no item true | `true` |

A segment matches iff its root node is true **and** the tree contains at least one condition anywhere (an empty segment never matches — same guard as Flagsmith's "segment has rules"). Evaluation short-circuits left to right.

Write-time validation (admin API, `vexil-core::segment::validate`): depth ≤ 4, ≤ 100 conditions in total, property 1..=64 chars, operator known, value parses for its operator (regex compiles, semver valid, `MODULO` is `divisor|remainder`, `PERCENTAGE_SPLIT` is 0..=100), serialized size ≤ 32 KiB.

## 4. Operators

Condition values are **strings** (as in Flagsmith); they are coerced to the trait's type at compile time where possible. Rules common to every operator:

- **Missing trait → false** for every operator except `IS_NOT_SET`. In particular `NOT_EQUAL`, `NOT_IN` and `NOT_CONTAINS` are *false* when the trait is absent (Flagsmith behaviour; the UI points this out).
- A condition value that cannot be coerced to the trait's type → **false** (for negative operators too).
- `:semver` suffix on the condition value (`"2.9.0:semver"`) switches `EQUAL/NOT_EQUAL/GT/GTE/LT/LTE` to semantic-version comparison of a **string** trait; a trait that is not valid semver → false.

| Operator | Condition value | String trait | Int / Float trait | Bool trait |
|---|---|---|---|---|
| `EQUAL` | scalar | exact, case-sensitive | numeric equality (value parsed as i64, else f64) | value `true/1` or `false/0` (case-insensitive) |
| `NOT_EQUAL` | scalar | negation of `EQUAL` (trait present) | negation (parse ok) | negation (parse ok) |
| `GT` `GTE` `LT` `LTE` | number, or `x.y.z:semver` | **lexicographic** (Unicode code point order) unless `:semver` | numeric | false |
| `CONTAINS` | substring | substring, case-sensitive | false | false |
| `NOT_CONTAINS`¹ | substring | trait present and not a substring | false | false |
| `IN` | comma-separated list (`a,b,c`, no trimming) or a JSON array of strings | element equality | decimal string form is in the list (`30` matches `"30"`) | `"true"`/`"false"` in the list |
| `NOT_IN` | same | trait present and not `IN` | same, negated | same, negated |
| `REGEX` | pattern | match **anchored at the start** (Python `re.match` semantics: `^(?:pattern)`), not at the end | matched against decimal string form | matched against `"true"`/`"false"` |
| `IS_SET` | — | trait key present | ← | ← |
| `IS_NOT_SET` | — | trait key absent | ← | ← |
| `MODULO`¹ | `divisor\|remainder` | false | `trait % divisor == remainder` (f64) | false |
| `PERCENTAGE_SPLIT` *(nice-to-have)* | `0..=100` | — uses the identifier, not a trait (below) | | |

¹ Not in the spec's required list; supported because Flagsmith has them and the importer must not drop rules. The current data only uses `EQUAL`.

**Lexicographic string comparison** for `GT`-family on string traits is deliberate: it matches the Flagsmith engine (Python compares `str` to `str`), and shadow mode must show zero differences. The segment editor warns: "string trait compared alphabetically — send a number, or add `:semver`".

**Float formatting** in `IN`/`REGEX` string forms uses Rust's shortest round-trip representation (`1.5`, `1e21`); Python prints some floats differently. Floats in traits are not used by our consumers; noted as a known divergence.

**PERCENTAGE_SPLIT** (optional): Flagsmith's core API hashes the identity's *database id*, which we do not have (identities are not stored). We use the Edge-API form, which is stable without storage:

```text
key   = "{segment_id},{client_key}_{identifier}"
h     = md5(key) as u128
pct   = (h % 9999) as f64 / 9998.0 * 100.0      // if pct == 100.0: rehash with key repeated (iterations+1)
match = identifier.is_some() && pct <= condition_value
```

Buckets therefore differ from those of the old Flagsmith core API; since percentage split is not used today this has no migration impact. A/B bucketing in our consumers happens in front-end code (hash of a client id + salt) using the flag's `percent` value, and is unaffected.

**Conformance.** Flagsmith publishes engine test vectors (`engine-test-data`). `vexil-core` runs the subset that applies (no stored traits, no multivariate) as a test suite; any intentional divergence is listed in this document.

## 5. Trait normalisation and input limits

Applied by the runtime before evaluation (limits from the spec; violations → `400` in the Flagsmith error shape, see 04-runtime-api.md; body too large → `413`):

| Input | Limit / rule |
|---|---|
| Request body | ≤ 16 KiB (enforced by the body-limit layer before parsing) |
| `identifier` | 1..=200 Unicode chars, no control characters |
| Number of traits | ≤ 20 after de-duplication |
| `trait_key` | 1..=64 chars, no control characters |
| `trait_value` string | ≤ 1 KiB (bytes) |
| `trait_value` JSON type | string → `Str`; `true/false` → `Bool`; integral number within i64 → `Int`; other number → `Float`; **`null` → trait removed** (Flagsmith's "delete trait" semantics); object/array → 400 |
| Duplicate keys | last one wins |
| `transient` (body flag) | accepted and ignored — nothing is ever persisted |
| Allow list | if the environment has `trait_allowlist`, unknown keys are **dropped silently** (fail-soft for consumers) and counted in `vexil_traits_dropped_total{environment}` |

Traits are echoed back in the identities response (after normalisation), as Flagsmith does.

## 6. Regex safety

- Rust's `regex` crate guarantees linear-time matching (no backtracking), so there is no catastrophic-backtracking ReDoS.
- Patterns are compiled once per snapshot with `RegexBuilder::size_limit(256 KiB)` and `dfa_size_limit(1 MiB)`; pattern length ≤ 1000 chars. Lookaround and backreferences are not supported by the crate and are rejected at save time with a clear error (importer reports such Flagsmith rules for manual rewrite).
- Input is bounded by the 1 KiB trait limit, so worst-case time per condition is O(1 KiB × automaton).

## 7. Values on the wire (D8)

`CompiledValue` is the value pre-rendered as the JSON fragment for `feature_state_value`, built once per snapshot:

| value_kind | stored | `feature_state_value` |
|---|---|---|
| `boolean_only` | `NULL` | `null` |
| `bool` | `true` | `true` (JSON boolean) — for Flagsmith states that held boolean values (D12.2) |
| `int` | `42` | `42` (number) |
| `percent` | `25` | `25` (number) |
| `string` | `"de,fr"` | `"de,fr"` |
| `json` | `{"year_1":0,"month_3":100}` | `"{\"year_1\":0,\"month_3\":100}"` — compact JSON **text**, as Flagsmith returns today |
| any kind, no value | `NULL` | `null` |

Values are returned even when `enabled = false` (Flagsmith does the same; consumers use `hasFeature` for the switch and `getValue` for the value).

## 8. Worked examples

Environment `site/prod`. Segments: `brand-a` = `ALL[ANY[brand EQUAL "a"]]`, `brand-b` = `ALL[ANY[brand EQUAL "b"]]`, `app-ver-new` = `ALL[app_version GTE "2.9.0:semver"]`.

| # | Feature (kind) and configuration | Request | Result | Reason |
|---|---|---|---|---|
| 1 | `email_login_disabled` (boolean_only): env `enabled=false` | `GET /flags/` | `enabled=false`, `null` | default |
| 2 | `new_locales` (string): env `false`, `null`; override `brand-b` p=1 → `true`, `"de,fr"` | `POST /identities/` `brand:b`, `{brand:"b"}` | `true`, `"de,fr"` | segment `brand-b` |
| 3 | same as #2 | `brand:a`, `{brand:"a"}` | `false`, `null` | default |
| 4 | same as #2 | `GET /flags/` | `false`, `null` | default (no segments without identity) |
| 5 | same as #2 | `GET /identities/?identifier=brand:b` (no traits) | `false`, `null` | default — traits are not stored, so a GET without traits does not match `brand-b` |
| 6 | `checkout_ab` (percent): env `true`, `0`; override `brand-a` p=1 → `true`, `50`; identity override `user:42` → `true`, `100`, comment "QA forced to variant", expires in 7 d | `user:42`, `{brand:"a"}` | `true`, `100` | identity override (beats segment) |
| 7 | same as #6, identity override expired 1 min ago | `user:42`, `{brand:"a"}` | `true`, `50` | segment `brand-a` |
| 8 | `promo_video_url` (string): env `true`, `"https://cdn.example.com/a.mp4"`; overrides `brand-a` p=2 → `false`, `brand-b` p=1 → `true`, `"…/b.mp4"` | `{brand:"b"}` | `true`, `"…/b.mp4"` | segment `brand-b` (p=1 is checked first) |
| 9 | `plan_weights` (json): env `true`, `{"year_1":0,"month_1":0,"month_3":100}` | any | `true`, `"{\"year_1\":0,\"month_1\":0,\"month_3\":100}"` | default |
| 10 | `new_player` (boolean_only): env `false`; override `app-ver-new` → `true` | `{app_version:"2.10.0"}` | `true` | segment (`2.10.0 ≥ 2.9.0` as semver) |
| 11 | same, condition written without `:semver` (`GTE "2.9.0"`) | `{app_version:"2.10.0"}` | `false` | default — lexicographic `"2.10.0" < "2.9.0"`; the editor warns about this |
| 12 | segment `not-brand-a` = `brand NOT_EQUAL "a"` | no `brand` trait | not matched | missing trait → false even for `NOT_EQUAL` |
| 13 | segment `adults` = `age GTE "18"` | `{age: 30}` (number) / `{age:"30"}` (string) / `{age:"9"}` | match / match (`"30" ≥ "18"` lexically) / **match** (`"9" > "18"` lexically) | shows why numeric traits should be sent as numbers |
| 14 | segment `qa-users` = `REGEX "user:4[0-9]"` | identifier is not a trait; `{uid:"user:42x"}` | match (anchored at start only) | |
| 15 | `wallet_credit_exchange` (boolean_only) on env `true`; trait `brand` with `null` value | `{brand:null}` | trait removed → `IS_NOT_SET brand` segments match | |

## 9. Open questions

1. Should `GET /identities/?identifier=X` (no traits) be documented as unsupported for segment-dependent flags, or should consumers be checked to always `POST` with traits? (Our consumers send traits; see 04-runtime-api.md SDK notes.)
2. Lexicographic `GT` on strings is kept for Flagsmith parity. After cutover we may want a `strict_numeric` switch per condition; not in the MVP.
3. Percentage split hashing differs from Flagsmith core (identity DB id unavailable). Acceptable while unused; revisit if anyone wants to migrate an existing split.
