//! In-browser fixture backend (`--features mock`). Answers the Admin API calls the UI makes with
//! the same shapes as `openapi/admin.yaml`, keeps state for the session, enforces the role's
//! permissions (so role variants render exactly as they would against the real API), writes audit
//! events and supports Undo. Sample data uses the generic names from 00-decisions.md D11.

use super::{ApiError, Method, Resp, problem_to_error, types::*};
use serde_json::{Map, Value, json};
use std::cell::RefCell;
use std::collections::BTreeMap;

thread_local! {
    static DB: RefCell<Db> = RefCell::new(Db::seed());
}

const ROLE_KEY: &str = "vexil.mock.role";

pub fn current_role() -> String {
    crate::util::storage_get(ROLE_KEY).unwrap_or_else(|| "owner".into())
}

pub fn set_role(role: &str) {
    crate::util::storage_set(ROLE_KEY, role);
    DB.with(|d| d.borrow_mut().signed_in = true);
}

pub async fn handle(
    method: Method,
    path: &str,
    body: Option<Value>,
    if_match: Option<i64>,
) -> Result<Resp, ApiError> {
    // A little latency so pending states are visible.
    let ms = if method == Method::Get { 120 } else { 350 };
    gloo_timers::future::TimeoutFuture::new(ms).await;
    let (path, query) = path.split_once('?').unwrap_or((path, ""));
    let q: BTreeMap<String, String> = query
        .split('&')
        .filter_map(|kv| kv.split_once('='))
        .map(|(k, v)| {
            (
                k.to_string(),
                js_sys::decode_uri_component(v)
                    .ok()
                    .and_then(|s| s.as_string())
                    .unwrap_or_default(),
            )
        })
        .collect();
    let segs: Vec<String> = path
        .trim_matches('/')
        .split('/')
        .map(|s| {
            js_sys::decode_uri_component(s)
                .ok()
                .and_then(|s| s.as_string())
                .unwrap_or_default()
        })
        .collect();
    let body = body.unwrap_or(Value::Null);
    DB.with(|d| {
        let mut db = d.borrow_mut();
        let r = db.route(
            method,
            &segs.iter().map(String::as_str).collect::<Vec<_>>(),
            &q,
            &body,
            if_match,
        );
        match r {
            Ok((status, body, group)) => Ok(Resp {
                status,
                etag: body.get("version").map(|v| v.to_string()),
                body,
                audit_group: group,
            }),
            Err((status, problem)) => Err(problem_to_error(status, &problem)),
        }
    })
}

/// Maps an environment slug to the mock user's role in it.
type EnvRoleFn = Box<dyn Fn(&str) -> &'static str>;

type R = Result<(u16, Value, Option<String>), (u16, Value)>;

fn ok(v: Value) -> R {
    Ok((200, v, None))
}
fn prob(status: u16, slug: &str, detail: impl Into<String>) -> (u16, Value) {
    (
        status,
        json!({"type": format!("https://vexil.dev/problems/{slug}"), "title": slug, "status": status, "detail": detail.into()}),
    )
}
fn forbidden(perm: &str) -> (u16, Value) {
    let mut p = prob(403, "forbidden", format!("Your role lacks {perm}."));
    p.1["permission"] = json!(perm);
    p
}
fn not_found() -> (u16, Value) {
    prob(404, "not-found", "Not found.")
}
fn now() -> String {
    js_sys::Date::new_0()
        .to_iso_string()
        .as_string()
        .unwrap_or_default()
}
fn days_ago(d: f64) -> String {
    crate::util::iso_in_days(-d)
}

struct Feat {
    id: i64,
    project: String,
    name: String,
    description: String,
    owners: Vec<i64>,
    kind: String,
    schema: Option<Value>,
    legacy_name: bool,
    archived_at: Option<String>,
    created_at: String,
    last_changed_at: String,
    version: i64,
    states: BTreeMap<String, St>,
}

#[derive(Clone)]
struct St {
    enabled: bool,
    value: Value,
    version: i64,
    updated_at: String,
    updated_by: String,
}

struct SegOv {
    project: String,
    feature: String,
    env: String,
    o: SegmentOverride,
}

struct Db {
    signed_in: bool,
    totp_pending: bool,
    me_totp: bool,
    require_2fa: bool,
    projects: Vec<Project>,
    features: Vec<Feat>,
    segments: Vec<Segment>,
    seg_ovs: Vec<SegOv>,
    id_ovs: Vec<(String, IdentityOverride)>,
    audit: Vec<AuditEvent>,
    members: Vec<Member>,
    bindings: Vec<RoleBinding>,
    tokens: Vec<Token>,
    keys: BTreeMap<(String, String), EnvironmentKeys>,
    import: Option<FlagsmithImport>,
    sessions: Vec<Session>,
    next: i64,
    next_group: i64,
}

fn env(
    id: i64,
    project: &str,
    slug: &str,
    name: &str,
    protected: bool,
    group: &str,
    order: i64,
) -> Environment {
    Environment {
        id,
        project: project.into(),
        slug: slug.into(),
        name: name.into(),
        protected,
        approval_required: false,
        description: None,
        ui_group: Some(group.into()),
        sort_order: order,
        revision: 1200 + id * 7,
        version: 3,
    }
}

fn member(
    id: i64,
    name: &str,
    email: &str,
    role: &str,
    totp: bool,
    kind: &str,
    last: f64,
) -> Member {
    Member {
        id,
        kind: kind.into(),
        email: (kind == "human").then(|| email.to_string()),
        name: name.into(),
        org_role: role.into(),
        disabled: false,
        totp_enabled: totp,
        auth_methods: if kind == "human" {
            vec!["password".into()]
        } else {
            vec![]
        },
        last_login_at: Some(crate::util::iso_in_days(-last)),
        version: 1,
    }
}

fn cond(t: &str, op: &str, v: &str) -> Condition {
    Condition {
        trait_key: t.into(),
        operator: op.into(),
        value: Some(v.into()),
        values: vec![],
        compare_as: None,
    }
}

impl Db {
    fn seed() -> Self {
        let site_envs = vec![
            env(1, "site", "dev", "Development", false, "site", 1),
            env(2, "site", "stage", "Staging", false, "site", 2),
            env(3, "site", "prod", "Production", true, "site", 3),
            env(
                4,
                "site",
                "brand-b-stage",
                "Brand B staging",
                false,
                "brand-b",
                4,
            ),
            env(
                5,
                "site",
                "brand-b-prod",
                "Brand B production",
                true,
                "brand-b",
                5,
            ),
            env(
                6,
                "site",
                "brand-c-stage",
                "Brand C staging",
                false,
                "brand-c",
                6,
            ),
            env(
                7,
                "site",
                "brand-c-prod",
                "Brand C production",
                true,
                "brand-c",
                7,
            ),
        ];
        let admin_envs = vec![
            env(8, "admin", "development", "Development", false, "admin", 1),
            env(9, "admin", "production", "Production", true, "admin", 2),
        ];
        let sandbox_envs = vec![env(
            10,
            "sandbox",
            "dev",
            "Development",
            false,
            "sandbox",
            1,
        )];
        let projects = vec![
            Project {
                id: 1,
                slug: "site".into(),
                name: "Site".into(),
                description: None,
                environments: site_envs,
                version: 4,
            },
            Project {
                id: 2,
                slug: "admin".into(),
                name: "Admin".into(),
                description: None,
                environments: admin_envs,
                version: 2,
            },
            Project {
                id: 3,
                slug: "sandbox".into(),
                name: "Sandbox".into(),
                description: None,
                environments: sandbox_envs,
                version: 1,
            },
        ];
        let members = vec![
            member(
                1,
                "Jordan Lee",
                "jordan@example.com",
                "owner",
                true,
                "human",
                0.01,
            ),
            member(
                2,
                "Robin Diaz",
                "robin@example.com",
                "admin",
                true,
                "human",
                0.2,
            ),
            member(
                3,
                "Alex Chen",
                "alex@example.com",
                "member",
                true,
                "human",
                0.05,
            ),
            member(
                4,
                "Sam Ortiz",
                "sam@example.com",
                "member",
                false,
                "human",
                1.0,
            ),
            member(
                5,
                "Kim Novak",
                "kim@example.com",
                "viewer",
                false,
                "human",
                3.0,
            ),
            member(
                6,
                "Taylor Reed",
                "taylor@example.com",
                "member",
                true,
                "human",
                6.0,
            ),
            member(20, "release-agent", "", "member", false, "service", 0.01),
            member(21, "report-agent", "", "viewer", false, "service", 0.1),
            member(22, "qa-agent", "", "member", false, "service", 2.0),
        ];
        let ur = |id: i64, name: &str| UserRef {
            id,
            email: None,
            name: name.into(),
        };
        let mut bindings = vec![];
        for (env, role) in [
            ("dev", "editor"),
            ("stage", "editor"),
            ("brand-b-stage", "editor"),
            ("brand-c-stage", "editor"),
        ] {
            bindings.push(RoleBinding {
                user: ur(3, "Alex Chen"),
                project: "site".into(),
                environment: Some(env.into()),
                role: role.into(),
                version: 1,
            });
        }
        bindings.push(RoleBinding {
            user: ur(3, "Alex Chen"),
            project: "site".into(),
            environment: None,
            role: "viewer".into(),
            version: 1,
        });
        bindings.push(RoleBinding {
            user: ur(3, "Alex Chen"),
            project: "admin".into(),
            environment: None,
            role: "editor".into(),
            version: 1,
        });
        bindings.push(RoleBinding {
            user: ur(4, "Sam Ortiz"),
            project: "site".into(),
            environment: None,
            role: "toggler".into(),
            version: 1,
        });
        bindings.push(RoleBinding {
            user: ur(4, "Sam Ortiz"),
            project: "admin".into(),
            environment: None,
            role: "toggler".into(),
            version: 1,
        });
        bindings.push(RoleBinding {
            user: ur(6, "Taylor Reed"),
            project: "site".into(),
            environment: None,
            role: "editor".into(),
            version: 1,
        });
        bindings.push(RoleBinding {
            user: ur(20, "release-agent"),
            project: "site".into(),
            environment: None,
            role: "toggler".into(),
            version: 1,
        });
        bindings.push(RoleBinding {
            user: ur(22, "qa-agent"),
            project: "site".into(),
            environment: None,
            role: "toggler".into(),
            version: 1,
        });

        let site_env_slugs = [
            "dev",
            "stage",
            "prod",
            "brand-b-stage",
            "brand-b-prod",
            "brand-c-stage",
            "brand-c-prod",
        ];
        let mut features = vec![];
        let mut id = 100;
        let mut add = |project: &str,
                       name: &str,
                       desc: &str,
                       kind: &str,
                       owner: i64,
                       days: f64,
                       on: &str,
                       vals: Vec<Value>,
                       envs: &[&str]| {
            id += 1;
            let mut states = BTreeMap::new();
            for (i, e) in envs.iter().enumerate() {
                let v = vals.get(i).cloned().unwrap_or(Value::Null);
                states.insert(
                    e.to_string(),
                    St {
                        enabled: on.as_bytes().get(i) == Some(&b'1'),
                        value: v,
                        version: 3 + (id % 40) + i as i64,
                        updated_at: days_ago(days + i as f64 * 0.1),
                        updated_by: "Robin Diaz".into(),
                    },
                );
            }
            features.push(Feat {
                id,
                project: project.into(),
                name: name.into(),
                description: desc.into(),
                owners: vec![owner],
                kind: kind.into(),
                schema: (kind == "json").then(|| json!({"type": "object", "additionalProperties": {"type": "integer", "minimum": 0, "maximum": 100}})),
                legacy_name: false,
                archived_at: None,
                created_at: days_ago(days + 60.0),
                last_changed_at: days_ago(days),
                version: 5 + id % 9,
                states,
            });
        };
        let n = |a: &[i64]| a.iter().map(|x| json!(x)).collect::<Vec<_>>();
        let s = |a: &[&str]| a.iter().map(|x| json!(x)).collect::<Vec<_>>();
        let se = &site_env_slugs;
        add(
            "site",
            "wallet_credit_exchange",
            "Exchange wallet credits for subscription days",
            "boolean_only",
            2,
            2.0,
            "1100000",
            vec![],
            se,
        );
        add(
            "site",
            "creator_template_boost",
            "Boost new creator templates in the feed",
            "percent",
            1,
            6.0,
            "1111100",
            n(&[100, 100, 25, 100, 10, 0, 0]),
            se,
        );
        add(
            "site",
            "notification_center_ab",
            "Notification center A/B, bucketed by the A/B id",
            "percent",
            3,
            13.0,
            "1111111",
            n(&[50, 50, 50, 50, 50, 50, 50]),
            se,
        );
        add(
            "site",
            "subscription_plan_weights",
            "Plan weights on the paywall",
            "json",
            6,
            21.0,
            "1110000",
            vec![
                json!({"year_1": 0, "month_1": 0, "month_3": 100}),
                json!({"year_1": 0, "month_1": 0, "month_3": 100}),
                json!({"year_1": 0, "month_1": 0, "month_3": 100}),
                json!({"year_1": 50, "month_1": 50, "month_3": 0}),
                json!({"year_1": 50, "month_1": 50, "month_3": 0}),
                Value::Null,
                Value::Null,
            ],
            se,
        );
        add(
            "site",
            "email_login_disabled",
            "Hides email login, sets a request header",
            "boolean_only",
            2,
            40.0,
            "0001101",
            vec![],
            se,
        );
        add(
            "site",
            "email_otp_captcha_enabled",
            "Captcha check on email one-time codes",
            "boolean_only",
            3,
            58.0,
            "1111111",
            vec![],
            se,
        );
        add(
            "site",
            "new_locales",
            "Comma-separated locales offered in the switcher",
            "string",
            4,
            9.0,
            "1111111",
            s(&[
                "de,es,pt-BR",
                "de,es,pt-BR",
                "de,es",
                "de,es",
                "de",
                "de,es",
                "de",
            ]),
            se,
        );
        add(
            "site",
            "promo_video_url",
            "Landing hero video",
            "string",
            6,
            17.0,
            "1111111",
            s(&[
                "hero-v4.mp4",
                "hero-v4.mp4",
                "hero-v3.mp4",
                "hero-v3.mp4",
                "hero-v3.mp4",
                "hero-v3.mp4",
                "hero-v3.mp4",
            ]),
            se,
        );
        add(
            "site",
            "checkout_ab",
            "Checkout headline test",
            "percent",
            3,
            4.0,
            "1110000",
            n(&[10, 10, 10, 0, 0, 0, 0]),
            se,
        );
        add(
            "site",
            "promo_banner_seasonal",
            "Seasonal banner, ends 1 Dec",
            "boolean_only",
            4,
            1.0,
            "1111111",
            vec![],
            se,
        );
        add(
            "site",
            "explore_feed_v2",
            "New ranking for the explore feed",
            "boolean_only",
            6,
            27.0,
            "1100000",
            vec![],
            se,
        );
        add(
            "site",
            "legacy_checkout_fallback",
            "Old checkout as a fallback route",
            "boolean_only",
            2,
            94.0,
            "1111111",
            vec![],
            se,
        );
        add(
            "site",
            "max_upload_mb",
            "Upload size limit",
            "int",
            2,
            120.0,
            "1111111",
            n(&[200, 200, 100, 100, 100, 100, 100]),
            se,
        );
        add(
            "site",
            "search_suggestions",
            "Typeahead suggestions in search",
            "boolean_only",
            6,
            71.0,
            "0000000",
            vec![],
            se,
        );
        let ae = &["development", "production"];
        add(
            "admin",
            "wallet_credit_exchange",
            "Credit exchange tools for support",
            "boolean_only",
            2,
            2.0,
            "10",
            vec![],
            ae,
        );
        add(
            "admin",
            "creator_template_boost",
            "Boost controls in the admin",
            "boolean_only",
            1,
            6.0,
            "11",
            vec![],
            ae,
        );
        add(
            "admin",
            "notification_center_ab",
            "Notification center preview",
            "boolean_only",
            3,
            13.0,
            "11",
            vec![],
            ae,
        );
        add(
            "admin",
            "bulk_refunds",
            "Bulk refund tool",
            "boolean_only",
            2,
            33.0,
            "10",
            vec![],
            ae,
        );
        add(
            "sandbox",
            "playground_flag",
            "Try things here",
            "boolean_only",
            1,
            3.0,
            "1",
            vec![],
            &["dev"],
        );

        let segments = vec![
            Segment {
                id: 11,
                project: "site".into(),
                name: "brand-a".into(),
                description: Some("Brand A traffic".into()),
                rules: Rule {
                    kind: "ALL".into(),
                    conditions: vec![],
                    rules: vec![Rule {
                        kind: "ANY".into(),
                        conditions: vec![cond("brand", "EQUAL", "a")],
                        rules: vec![],
                    }],
                },
                used_by: vec![],
                updated_at: Some(days_ago(30.0)),
                version: 2,
            },
            Segment {
                id: 12,
                project: "site".into(),
                name: "brand-b".into(),
                description: Some("Brand B traffic".into()),
                rules: Rule {
                    kind: "ALL".into(),
                    conditions: vec![],
                    rules: vec![Rule {
                        kind: "ANY".into(),
                        conditions: vec![cond("brand", "EQUAL", "b")],
                        rules: vec![],
                    }],
                },
                used_by: vec![],
                updated_at: Some(days_ago(30.0)),
                version: 2,
            },
            Segment {
                id: 13,
                project: "site".into(),
                name: "brand-c".into(),
                description: Some("Brand C traffic".into()),
                rules: Rule {
                    kind: "ALL".into(),
                    conditions: vec![],
                    rules: vec![Rule {
                        kind: "ANY".into(),
                        conditions: vec![cond("brand", "EQUAL", "c")],
                        rules: vec![],
                    }],
                },
                used_by: vec![],
                updated_at: Some(days_ago(30.0)),
                version: 2,
            },
            Segment {
                id: 14,
                project: "site".into(),
                name: "beta-testers".into(),
                description: Some("Internal and opted-in testers on a recent app".into()),
                rules: Rule {
                    kind: "ALL".into(),
                    conditions: vec![Condition {
                        trait_key: "app_version".into(),
                        operator: "GTE".into(),
                        value: Some("3.18.0".into()),
                        values: vec![],
                        compare_as: Some("semver".into()),
                    }],
                    rules: vec![Rule {
                        kind: "ANY".into(),
                        conditions: vec![
                            cond("email", "REGEX", "@example\\.com$"),
                            cond("beta_opt_in", "EQUAL", "true"),
                        ],
                        rules: vec![],
                    }],
                },
                used_by: vec![],
                updated_at: Some(days_ago(5.0)),
                version: 6,
            },
        ];
        let so = |f: &str, e: &str, seg: &str, p: i64, en: bool, v: Value| SegOv {
            project: "site".into(),
            feature: f.into(),
            env: e.into(),
            o: SegmentOverride {
                segment: seg.into(),
                enabled: en,
                value: v,
                priority: p,
                updated_at: Some(days_ago(8.0)),
                version: 2,
            },
        };
        let seg_ovs = vec![
            so(
                "creator_template_boost",
                "prod",
                "brand-a",
                1,
                true,
                json!(50),
            ),
            so(
                "creator_template_boost",
                "prod",
                "brand-b",
                2,
                true,
                json!(10),
            ),
            so(
                "creator_template_boost",
                "prod",
                "beta-testers",
                3,
                true,
                json!(100),
            ),
            so(
                "email_otp_captcha_enabled",
                "prod",
                "beta-testers",
                1,
                false,
                Value::Null,
            ),
            so(
                "promo_banner_seasonal",
                "prod",
                "brand-b",
                1,
                false,
                Value::Null,
            ),
            so(
                "promo_banner_seasonal",
                "prod",
                "brand-c",
                2,
                false,
                Value::Null,
            ),
        ];
        let io = |ident: &str, f: &str, e: &str, en: bool, v: Value, c: &str, exp: Option<f64>| {
            (
                "site".to_string(),
                IdentityOverride {
                    identifier: ident.into(),
                    feature: f.into(),
                    environment: e.into(),
                    enabled: en,
                    value: v,
                    comment: Some(c.into()),
                    expires_at: exp.map(crate::util::iso_in_days),
                    version: 1,
                },
            )
        };
        let id_ovs = vec![
            io(
                "user:184467",
                "notification_center_ab",
                "dev",
                true,
                json!(100),
                "QA: force group B",
                Some(2.0),
            ),
            io(
                "user:2207",
                "notification_center_ab",
                "dev",
                true,
                json!(0),
                "QA: force group A",
                Some(0.4),
            ),
            io(
                "user:9001",
                "notification_center_ab",
                "dev",
                false,
                json!(50),
                "Support repro",
                None,
            ),
        ];
        let mut keys = BTreeMap::new();
        for p in &projects {
            for e in &p.environments {
                keys.insert(
                    (p.slug.clone(), e.slug.clone()),
                    EnvironmentKeys {
                        client_key: Some(format!(
                            "ser_{}{}",
                            e.slug.replace('-', "").chars().take(6).collect::<String>(),
                            "Q4mW8zR2kLp9TxV"
                        )),
                        previous_client_key: None,
                        previous_client_key_expires_at: None,
                        server_key: e.protected.then(|| ServerKeyMeta {
                            prefix: "vx_s_7Hq2".into(),
                            created_at: days_ago(40.0),
                        }),
                        runtime_url: Some("https://flags.example.com/api/v1/".into()),
                        server_key_secret: None,
                    },
                );
            }
        }
        let ur2 = |id: i64, n: &str| UserRef {
            id,
            email: None,
            name: n.into(),
        };
        let tokens = vec![
            Token {
                id: 1,
                name: "release-agent".into(),
                kind: "service".into(),
                prefix: "Rk2m9QpA".into(),
                scope: TokenScope {
                    access: "write".into(),
                    max_role: "toggler".into(),
                    projects: Some(vec!["site".into(), "admin".into()]),
                    environments: None,
                    org: None,
                },
                owner: ur2(20, "release-agent"),
                created_by: Some(ur2(1, "Jordan Lee")),
                created_at: days_ago(40.0),
                expires_at: Some(crate::util::iso_in_days(50.0)),
                last_used_at: Some(days_ago(0.01)),
                revoked_at: None,
                secret: None,
                version: 1,
            },
            Token {
                id: 2,
                name: "report-agent".into(),
                kind: "service".into(),
                prefix: "Pp71ZxcW".into(),
                scope: TokenScope {
                    access: "read".into(),
                    max_role: "viewer".into(),
                    projects: None,
                    environments: None,
                    org: Some("read".into()),
                },
                owner: ur2(21, "report-agent"),
                created_by: Some(ur2(2, "Robin Diaz")),
                created_at: days_ago(80.0),
                expires_at: Some(crate::util::iso_in_days(280.0)),
                last_used_at: Some(days_ago(0.1)),
                revoked_at: None,
                secret: None,
                version: 1,
            },
            Token {
                id: 3,
                name: "qa-agent".into(),
                kind: "service".into(),
                prefix: "Qa0b3nTe".into(),
                scope: TokenScope {
                    access: "write".into(),
                    max_role: "toggler".into(),
                    projects: Some(vec!["site".into()]),
                    environments: Some(vec![
                        TokenEnv {
                            project: "site".into(),
                            environment: "dev".into(),
                        },
                        TokenEnv {
                            project: "site".into(),
                            environment: "stage".into(),
                        },
                    ]),
                    org: None,
                },
                owner: ur2(22, "qa-agent"),
                created_by: Some(ur2(2, "Robin Diaz")),
                created_at: days_ago(12.0),
                expires_at: Some(crate::util::iso_in_days(18.0)),
                last_used_at: Some(days_ago(2.0)),
                revoked_at: None,
                secret: None,
                version: 1,
            },
            Token {
                id: 4,
                name: "alex-laptop".into(),
                kind: "personal".into(),
                prefix: "Ax4LpT0p".into(),
                scope: TokenScope {
                    access: "write".into(),
                    max_role: "editor".into(),
                    projects: Some(vec!["site".into()]),
                    environments: None,
                    org: None,
                },
                owner: ur2(3, "Alex Chen"),
                created_by: Some(ur2(3, "Alex Chen")),
                created_at: days_ago(20.0),
                expires_at: Some(crate::util::iso_in_days(70.0)),
                last_used_at: Some(days_ago(1.5)),
                revoked_at: None,
                secret: None,
                version: 1,
            },
            Token {
                id: 5,
                name: "old-master-key".into(),
                kind: "service".into(),
                prefix: "Mk00Old1".into(),
                scope: TokenScope {
                    access: "write".into(),
                    max_role: "admin".into(),
                    projects: None,
                    environments: None,
                    org: None,
                },
                owner: ur2(20, "release-agent"),
                created_by: Some(ur2(1, "Jordan Lee")),
                created_at: days_ago(300.0),
                expires_at: None,
                last_used_at: Some(days_ago(9.0)),
                revoked_at: Some(days_ago(9.0)),
                secret: None,
                version: 2,
            },
        ];
        let sessions = vec![
            Session {
                id: "s1".into(),
                created_at: days_ago(0.2),
                last_seen_at: days_ago(0.0),
                expires_at: crate::util::iso_in_days(0.4),
                ip: "203.0.113.10".into(),
                user_agent: "Firefox · Linux".into(),
                current: true,
            },
            Session {
                id: "s2".into(),
                created_at: days_ago(1.0),
                last_seen_at: days_ago(0.3),
                expires_at: crate::util::iso_in_days(0.2),
                ip: "198.51.100.7".into(),
                user_agent: "Safari · iOS".into(),
                current: false,
            },
        ];
        let mut db = Db {
            signed_in: true,
            totp_pending: false,
            me_totp: true,
            require_2fa: false,
            projects,
            features,
            segments,
            seg_ovs,
            id_ovs,
            audit: vec![],
            members,
            bindings,
            tokens,
            keys,
            import: None,
            sessions,
            next: 5000,
            next_group: 880_100,
        };
        db.seed_audit();
        db
    }

    fn seed_audit(&mut self) {
        let mk = |id: i64,
                  d: f64,
                  actor: Actor,
                  action: &str,
                  f: &str,
                  e: &str,
                  before: Value,
                  after: Value,
                  comment: Option<&str>| AuditEvent {
            id,
            at: days_ago(d),
            group_id: Some(format!("{}", 870_000 + id)),
            actor,
            action: action.into(),
            object: AuditObject {
                kind: action.split('.').next().unwrap_or_default().into(),
                project: Some("site".into()),
                environment: (!e.is_empty()).then(|| e.into()),
                feature: (!f.is_empty()).then(|| f.into()),
                ..Default::default()
            },
            before: Some(before),
            after: Some(after),
            comment: comment.map(str::to_string),
            ip: Some("203.0.113.10".into()),
            user_agent: Some(if id % 3 == 0 {
                "vexil-agent/1.4".into()
            } else {
                "Firefox · Linux".into()
            }),
            revert_of: None,
        };
        let user = |id: i64, n: &str| Actor {
            kind: "user".into(),
            id: Some(id),
            name: n.into(),
            owner: None,
        };
        let token = |n: &str, owner: &str| Actor {
            kind: "token".into(),
            id: Some(1),
            name: n.into(),
            owner: Some(UserRef {
                id: 20,
                email: None,
                name: owner.into(),
            }),
        };
        self.audit = vec![
            mk(
                41,
                0.02,
                user(2, "Robin Diaz"),
                "feature_state.update",
                "wallet_credit_exchange",
                "stage",
                json!({"enabled": false}),
                json!({"enabled": true}),
                None,
            ),
            mk(
                40,
                0.08,
                token("release-agent", "release-agent"),
                "feature_state.update",
                "creator_template_boost",
                "prod",
                json!({"value": 10}),
                json!({"value": 25}),
                Some("Ramp brand A to 25% after release 3.18"),
            ),
            mk(
                39,
                0.3,
                user(3, "Alex Chen"),
                "identity_override.create",
                "notification_center_ab",
                "dev",
                Value::Null,
                json!({"identifier": "user:184467", "enabled": true, "value": 100}),
                Some("QA: force group B"),
            ),
            mk(
                38,
                0.9,
                token("qa-agent", "qa-agent"),
                "feature_state.update",
                "checkout_ab",
                "stage",
                json!({"value": 0}),
                json!({"value": 10}),
                None,
            ),
            mk(
                37,
                1.2,
                user(1, "Jordan Lee"),
                "segment_override.update",
                "promo_banner_seasonal",
                "prod",
                json!({"enabled": true}),
                json!({"enabled": false}),
                Some("Brand C campaign ended"),
            ),
            mk(
                36,
                2.0,
                user(2, "Robin Diaz"),
                "feature.create",
                "wallet_credit_exchange",
                "",
                Value::Null,
                json!({"name": "wallet_credit_exchange", "value_kind": "boolean_only"}),
                None,
            ),
            mk(
                35,
                4.0,
                token("release-agent", "release-agent"),
                "feature_state.update",
                "checkout_ab",
                "prod",
                json!({"enabled": false}),
                json!({"enabled": true}),
                Some("Start headline test"),
            ),
            mk(
                34,
                6.0,
                user(6, "Taylor Reed"),
                "segment.update",
                "",
                "",
                json!({"rules": "app_version >= 3.17.0"}),
                json!({"rules": "app_version >= 3.18.0"}),
                None,
            ),
            mk(
                33,
                9.0,
                user(4, "Sam Ortiz"),
                "feature_state.update",
                "new_locales",
                "prod",
                json!({"value": "de"}),
                json!({"value": "de,es"}),
                Some("Spanish copy approved"),
            ),
            mk(
                32,
                13.0,
                user(3, "Alex Chen"),
                "feature_state.update",
                "notification_center_ab",
                "dev",
                json!({"value": 20}),
                json!({"value": 50}),
                None,
            ),
        ];
    }

    // ───────────── identity / permissions ─────────────

    fn role(&self) -> String {
        current_role()
    }

    fn me_id(&self) -> i64 {
        match self.role().as_str() {
            "editor" => 3,
            "toggler" => 4,
            "viewer" => 5,
            _ => 1,
        }
    }

    fn me_name(&self) -> String {
        self.members
            .iter()
            .find(|m| m.id == self.me_id())
            .map(|m| m.name.clone())
            .unwrap_or_default()
    }

    fn perms(&self) -> EffectivePermissions {
        let role = self.role();
        let mut p = EffectivePermissions {
            org_role: "member".into(),
            ..Default::default()
        };
        let read_proj = [
            "project.read",
            "audit.read",
            "report.read",
            "evaluate.run",
            "export.read",
        ];
        match role.as_str() {
            "owner" => {
                p.org_role = "owner".into();
                return p;
            }
            "viewer" => {
                p.org_role = "viewer".into();
                p.org = vec!["org.read".into(), "token.manage_own".into()];
            }
            _ => {
                p.org = vec![
                    "org.read".into(),
                    "member.read".into(),
                    "token.manage_own".into(),
                ]
            }
        }
        let env_perms = |r: &str| -> Vec<String> {
            let v: &[&str] = match r {
                "admin" | "editor" => &[
                    "state.toggle",
                    "state.edit_value",
                    "segment_override.write",
                    "identity_override.write",
                    "evaluate.run",
                    "key.read_client",
                    "change_request.create",
                ],
                "toggler" => &[
                    "state.toggle",
                    "state.edit_value",
                    "identity_override.write",
                    "evaluate.run",
                    "key.read_client",
                    "change_request.create",
                ],
                _ => &["evaluate.run"],
            };
            v.iter().map(|s| s.to_string()).collect()
        };
        for proj in &self.projects {
            let (prole, per_env): (&str, EnvRoleFn) = match (role.as_str(), proj.slug.as_str()) {
                ("editor", "site") => (
                    "editor",
                    Box::new(|e: &str| {
                        if e.ends_with("prod") {
                            "viewer"
                        } else {
                            "editor"
                        }
                    }),
                ),
                ("editor", _) => ("editor", Box::new(|_| "editor")),
                ("toggler", "sandbox") => ("viewer", Box::new(|_| "viewer")),
                ("toggler", _) => ("toggler", Box::new(|_| "toggler")),
                _ => ("viewer", Box::new(|_| "viewer")),
            };
            let mut project: Vec<String> = read_proj.iter().map(|s| s.to_string()).collect();
            if prole == "editor" {
                project.extend(
                    [
                        "feature.create",
                        "feature.edit",
                        "feature.archive",
                        "segment.write",
                    ]
                    .iter()
                    .map(|s| s.to_string()),
                );
            }
            let environments = proj
                .environments
                .iter()
                .map(|e| {
                    let r = per_env(&e.slug);
                    (
                        e.slug.clone(),
                        EnvPerms {
                            role: Some(r.into()),
                            permissions: env_perms(r),
                        },
                    )
                })
                .collect();
            p.projects.insert(
                proj.slug.clone(),
                ProjectPerms {
                    role: Some(prole.into()),
                    project,
                    environments,
                },
            );
        }
        p
    }

    fn can_org(&self, perm: &str) -> bool {
        let p = self.perms();
        p.org_role == "owner" || p.org_role == "admin" || p.org.iter().any(|x| x == perm)
    }
    fn can_project(&self, project: &str, perm: &str) -> bool {
        let p = self.perms();
        p.org_role == "owner"
            || p.projects
                .get(project)
                .is_some_and(|pp| pp.project.iter().any(|x| x == perm))
    }
    fn can_env(&self, project: &str, env: &str, perm: &str) -> bool {
        let p = self.perms();
        p.org_role == "owner"
            || p.projects
                .get(project)
                .and_then(|pp| pp.environments.get(env))
                .is_some_and(|e| e.permissions.iter().any(|x| x == perm))
    }

    fn env_meta(&self, project: &str, env: &str) -> Option<Environment> {
        self.projects
            .iter()
            .find(|p| p.slug == project)?
            .environments
            .iter()
            .find(|e| e.slug == env)
            .cloned()
    }

    fn bump(&mut self, project: &str, env: Option<&str>) {
        if let Some(p) = self.projects.iter_mut().find(|p| p.slug == project) {
            for e in p.environments.iter_mut() {
                if env.is_none_or(|x| x == e.slug) {
                    e.revision += 1;
                }
            }
        }
    }

    fn group(&mut self) -> String {
        self.next_group += 1;
        self.next_group.to_string()
    }

    #[allow(clippy::too_many_arguments)]
    fn log(
        &mut self,
        group: &str,
        action: &str,
        project: &str,
        env: Option<&str>,
        feature: Option<&str>,
        before: Value,
        after: Value,
        comment: Option<String>,
    ) -> i64 {
        self.next += 1;
        let actor = Actor {
            kind: "user".into(),
            id: Some(self.me_id()),
            name: self.me_name(),
            owner: None,
        };
        self.audit.insert(
            0,
            AuditEvent {
                id: self.next,
                at: now(),
                group_id: Some(group.to_string()),
                actor,
                action: action.into(),
                object: AuditObject {
                    kind: action.split('.').next().unwrap_or_default().into(),
                    project: Some(project.into()),
                    environment: env.map(str::to_string),
                    feature: feature.map(str::to_string),
                    ..Default::default()
                },
                before: Some(before),
                after: Some(after),
                comment,
                ip: Some("203.0.113.10".into()),
                user_agent: Some("Vexil UI (mock)".into()),
                revert_of: None,
            },
        );
        self.next
    }

    // ───────────── serialisation helpers ─────────────

    fn feature_json(&self, f: &Feat) -> Value {
        let owners: Vec<Value> = f
            .owners
            .iter()
            .filter_map(|id| self.members.iter().find(|m| m.id == *id))
            .map(|m| json!({"id": m.id, "email": m.email, "name": m.name}))
            .collect();
        json!({
            "id": f.id, "project": f.project, "name": f.name, "description": f.description, "owners": owners,
            "value_kind": f.kind, "value_schema": f.schema, "legacy_name": f.legacy_name,
            "archived": f.archived_at.is_some(), "archived_at": f.archived_at,
            "deletable_after": f.archived_at.as_ref().map(|_| crate::util::iso_in_days(30.0)),
            "created_at": f.created_at, "last_changed_at": f.last_changed_at, "updated_at": f.last_changed_at, "version": f.version,
        })
    }

    fn state_json(&self, f: &Feat, env: &str, st: &St) -> Value {
        let segs = self
            .seg_ovs
            .iter()
            .filter(|o| o.project == f.project && o.feature == f.name && o.env == env)
            .count();
        let ids = self
            .id_ovs
            .iter()
            .filter(|(p, o)| *p == f.project && o.feature == f.name && o.environment == env)
            .count();
        json!({
            "project": f.project, "feature": f.name, "environment": env, "enabled": st.enabled, "value": st.value,
            "segment_overrides_count": segs, "identity_overrides_count": ids, "updated_at": st.updated_at,
            "updated_by": {"kind": "user", "name": st.updated_by}, "version": st.version,
        })
    }

    fn find(&self, project: &str, name: &str) -> Option<usize> {
        self.features
            .iter()
            .position(|f| f.project == project && f.name == name)
    }

    // ───────────── router ─────────────

    fn route(
        &mut self,
        m: Method,
        s: &[&str],
        q: &BTreeMap<String, String>,
        body: &Value,
        if_match: Option<i64>,
    ) -> R {
        use Method::*;
        let public = matches!(s, ["auth", ..] | ["invites", _, "accept"]);
        if !public && !self.signed_in {
            return Err(prob(401, "unauthenticated", "Sign in first."));
        }
        match (m, s) {
            // auth
            (Post, ["auth", "login"]) => {
                let pw = body["password"].as_str().unwrap_or_default();
                if pw != "vexil" {
                    return Err(prob(
                        401,
                        "invalid-credentials",
                        "Wrong email or password. 4 attempts left before a 15-minute lockout.",
                    ));
                }
                if self.me_totp {
                    self.totp_pending = true;
                    return ok(json!({"status": "totp_required", "challenge": "c1"}));
                }
                self.signed_in = true;
                ok(json!({"status": "ok", "me": self.me()}))
            }
            (Post, ["auth", "login", "totp"]) => {
                let code = body["code"].as_str().unwrap_or_default();
                if !self.totp_pending {
                    return Err(prob(401, "unauthenticated", "Start again."));
                }
                if code != "123456" && !code.contains('-') {
                    return Err(prob(
                        401,
                        "totp-invalid",
                        "That code didn't work. 4 attempts left before a 15-minute lockout.",
                    ));
                }
                self.totp_pending = false;
                self.signed_in = true;
                ok(json!({"status": "ok", "me": self.me()}))
            }
            (Post, ["auth", "logout"]) | (Post, ["auth", "logout-everywhere"]) => {
                self.signed_in = false;
                Ok((204, Value::Null, None))
            }
            (Post, ["invites", _, "accept"]) => {
                self.signed_in = true;
                ok(json!({"status": "ok", "me": self.me()}))
            }
            (Get, ["me"]) => ok(self.me()),
            (Get, ["me", "permissions"]) => {
                ok(serde_json::to_value(self.perms()).unwrap_or_default())
            }
            (Get, ["me", "sessions"]) => ok(json!({"items": self.sessions})),
            (Delete, ["me", "sessions", id]) => {
                self.sessions.retain(|x| x.id != *id);
                Ok((204, Value::Null, None))
            }
            (Post, ["me", "totp"]) => ok(json!({
                "secret": "JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PXP",
                "otpauth_uri": "otpauth://totp/Vexil:me?secret=JBSWY3DPEHPK3PXP&issuer=Vexil",
                "recovery_codes": ["7f3k-2m9q", "x8pd-41za", "c2rt-9wqe", "m5nb-0kxa", "q1lv-7tye", "z9sd-3hfu", "b4gw-6pqi", "n0ce-8rmo", "h7ux-5jzl", "t3ka-1yvd"],
            })),
            (Post, ["me", "totp", "confirm"]) => {
                if body["code"].as_str().unwrap_or_default().len() != 6 {
                    return Err(prob(
                        422,
                        "totp-invalid",
                        "Enter the 6-digit code from the app.",
                    ));
                }
                self.me_totp = true;
                Ok((204, Value::Null, None))
            }
            (Delete, ["me", "totp"]) => {
                if self.require_2fa {
                    return Err(prob(409, "2fa-required", "Your organisation requires 2FA."));
                }
                self.me_totp = false;
                Ok((204, Value::Null, None))
            }
            (Post, ["me", "password"]) => Ok((204, Value::Null, None)),
            (Get, ["org"]) => ok(
                json!({"name": "Example", "require_2fa": self.require_2fa, "lockout_threshold": 5, "archive_min_days": 30, "version": 3}),
            ),
            (Patch, ["org"]) => {
                if !self.can_org("org.manage") {
                    return Err(forbidden("org.manage"));
                }
                if let Some(b) = body["require_2fa"].as_bool() {
                    self.require_2fa = b;
                }
                ok(json!({"name": "Example", "require_2fa": self.require_2fa, "version": 4}))
            }

            // members, invites, bindings
            (Get, ["members"]) => ok(json!({"items": self.members, "next_cursor": null})),
            (Patch, ["members", id]) => {
                if !self.can_org("member.manage") {
                    return Err(forbidden("member.manage"));
                }
                let id: i64 = id.parse().unwrap_or_default();
                let mm = self
                    .members
                    .iter_mut()
                    .find(|m| m.id == id)
                    .ok_or_else(not_found)?;
                if let Some(r) = body["org_role"].as_str() {
                    mm.org_role = r.into();
                }
                mm.version += 1;
                ok(serde_json::to_value(mm.clone()).unwrap_or_default())
            }
            (Get, ["invites"]) => ok(json!({"items": [
                {"id": 1, "email": "casey@example.com", "org_role": "member", "expires_at": crate::util::iso_in_days(2.0)}
            ]})),
            (Post, ["invites"]) => {
                if !self.can_org("member.manage") {
                    return Err(forbidden("member.manage"));
                }
                let hours = body["ttl_hours"].as_i64().unwrap_or(72) as f64;
                Ok((
                    201,
                    json!({"id": 2, "email": body["email"], "org_role": body["org_role"], "expires_at": crate::util::iso_in_days(hours / 24.0),
                    "url": "https://vexil.example.com/invite/inv_3kQ9zT2mW8pL5xR1"}),
                    None,
                ))
            }
            (Get, ["projects", p, "role-bindings"]) => {
                let items: Vec<&RoleBinding> =
                    self.bindings.iter().filter(|b| b.project == *p).collect();
                ok(json!({"items": items}))
            }
            (Put, ["projects", p, "role-bindings", uid])
            | (Put, ["projects", p, "environments", _, "role-bindings", uid]) => {
                if !self.can_org("member.manage") {
                    return Err(forbidden("member.manage"));
                }
                let env = if s.len() == 6 {
                    Some(s[3].to_string())
                } else {
                    None
                };
                let uid: i64 = uid.parse().unwrap_or_default();
                let name = self
                    .members
                    .iter()
                    .find(|m| m.id == uid)
                    .map(|m| m.name.clone())
                    .unwrap_or_default();
                let role = body["role"].as_str().unwrap_or("viewer").to_string();
                self.bindings
                    .retain(|b| !(b.user.id == uid && b.project == *p && b.environment == env));
                let b = RoleBinding {
                    user: UserRef {
                        id: uid,
                        email: None,
                        name,
                    },
                    project: p.to_string(),
                    environment: env,
                    role,
                    version: 1,
                };
                self.bindings.push(b.clone());
                ok(serde_json::to_value(b).unwrap_or_default())
            }
            (Delete, ["projects", p, "role-bindings", uid])
            | (Delete, ["projects", p, "environments", _, "role-bindings", uid]) => {
                if !self.can_org("member.manage") {
                    return Err(forbidden("member.manage"));
                }
                let env = if s.len() == 6 {
                    Some(s[3].to_string())
                } else {
                    None
                };
                let uid: i64 = uid.parse().unwrap_or_default();
                self.bindings
                    .retain(|b| !(b.user.id == uid && b.project == *p && b.environment == env));
                Ok((204, Value::Null, None))
            }

            // projects and environments
            (Get, ["projects"]) => ok(json!({"items": self.projects})),
            (Get, ["projects", p, "environments"]) => {
                let pr = self
                    .projects
                    .iter()
                    .find(|x| x.slug == *p)
                    .ok_or_else(not_found)?;
                ok(json!({"items": pr.environments}))
            }
            (Get, ["projects", p, "environments", e, "keys"]) => {
                if !self.can_env(p, e, "key.read_client") {
                    return Err(forbidden("key.read_client"));
                }
                let mut k = self
                    .keys
                    .get(&(p.to_string(), e.to_string()))
                    .cloned()
                    .ok_or_else(not_found)?;
                if !self.can_project(p, "key.manage_server") && self.role() != "owner" {
                    k.server_key = None;
                }
                ok(serde_json::to_value(k).unwrap_or_default())
            }
            (Patch, ["projects", p, "environments", e]) => {
                if !self.can_project(p, "environment.manage") {
                    return Err(forbidden("environment.manage"));
                }
                let pr = self
                    .projects
                    .iter_mut()
                    .find(|x| x.slug == *p)
                    .ok_or_else(not_found)?;
                let en = pr
                    .environments
                    .iter_mut()
                    .find(|x| x.slug == *e)
                    .ok_or_else(not_found)?;
                if let Some(b) = body["protected"].as_bool() {
                    en.protected = b;
                }
                if let Some(b) = body["approval_required"].as_bool() {
                    en.approval_required = b;
                }
                en.version += 1;
                en.revision += 1;
                ok(serde_json::to_value(en.clone()).unwrap_or_default())
            }
            (Post, ["projects", p, "environments", e, "clone"]) => {
                if !self.can_project(p, "environment.manage") {
                    return Err(forbidden("environment.manage"));
                }
                let slug = body["slug"]
                    .as_str()
                    .unwrap_or("prod-rehearsal")
                    .to_string();
                let base = self.env_meta(p, e).ok_or_else(not_found)?;
                let mut ne = base.clone();
                ne.id += 100;
                ne.slug = slug.clone();
                ne.name = format!("{} (clone)", base.name);
                ne.protected = false;
                ne.sort_order += 1;
                if let Some(pr) = self.projects.iter_mut().find(|x| x.slug == *p) {
                    pr.environments.push(ne.clone());
                }
                for f in self.features.iter_mut().filter(|f| f.project == *p) {
                    if let Some(st) = f.states.get(*e).cloned() {
                        f.states.insert(slug.clone(), St { version: 1, ..st });
                    }
                }
                let k = self
                    .keys
                    .get(&(p.to_string(), e.to_string()))
                    .cloned()
                    .unwrap_or_default();
                self.keys.insert(
                    (p.to_string(), slug),
                    EnvironmentKeys {
                        client_key: Some("ser_cloneN3wK3yZ9qT".into()),
                        server_key: None,
                        ..k
                    },
                );
                Ok((201, serde_json::to_value(ne).unwrap_or_default(), None))
            }
            (Post, ["projects", p, "environments", e, "keys", "client", "rotate"]) => {
                if !self.can_project(p, "key.rotate_client") {
                    return Err(forbidden("key.rotate_client"));
                }
                let hours = body["grace_hours"].as_f64().unwrap_or(24.0);
                let k = self
                    .keys
                    .get_mut(&(p.to_string(), e.to_string()))
                    .ok_or_else(not_found)?;
                k.previous_client_key = k.client_key.take();
                k.previous_client_key_expires_at = Some(crate::util::iso_in_days(hours / 24.0));
                k.client_key = Some("ser_r0tat3dK3yVq8mW2".into());
                let k = k.clone();
                self.bump(p, Some(e));
                ok(serde_json::to_value(k).unwrap_or_default())
            }
            (
                Delete,
                [
                    "projects",
                    p,
                    "environments",
                    e,
                    "keys",
                    "client",
                    "previous",
                ],
            ) => {
                let k = self
                    .keys
                    .get_mut(&(p.to_string(), e.to_string()))
                    .ok_or_else(not_found)?;
                k.previous_client_key = None;
                k.previous_client_key_expires_at = None;
                Ok((204, Value::Null, None))
            }
            (Post, ["projects", p, "environments", e, "keys", "server", "rotate"]) => {
                if !self.can_project(p, "key.manage_server") {
                    return Err(forbidden("key.manage_server"));
                }
                let k = self
                    .keys
                    .get_mut(&(p.to_string(), e.to_string()))
                    .ok_or_else(not_found)?;
                k.server_key = Some(ServerKeyMeta {
                    prefix: "vx_s_N3w9".into(),
                    created_at: now(),
                });
                let mut out = k.clone();
                out.server_key_secret = Some("vx_s_N3w9Lq2ZxT8mR4pW6kY1cV0bH5jD3sF7".into());
                ok(serde_json::to_value(out).unwrap_or_default())
            }

            // matrix and features
            (Get, ["projects", p, "matrix"]) => {
                let pr = self
                    .projects
                    .iter()
                    .find(|x| x.slug == *p)
                    .ok_or_else(not_found)?;
                let envs: Vec<Value> = pr
                    .environments
                    .iter()
                    .map(|e| json!({"slug": e.slug, "name": e.name, "protected": e.protected, "ui_group": e.ui_group, "revision": e.revision}))
                    .collect();
                let archived = q.get("archived").map(String::as_str).unwrap_or("false");
                let feats: Vec<Value> = self
                    .features
                    .iter()
                    .filter(|f| f.project == *p)
                    .filter(|f| match archived {
                        "all" => true,
                        "true" => f.archived_at.is_some(),
                        _ => f.archived_at.is_none(),
                    })
                    .map(|f| {
                        let cells: Map<String, Value> = f
                            .states
                            .iter()
                            .map(|(e, st)| {
                                let v = self.state_json(f, e, st);
                                (
                                    e.clone(),
                                    json!({"enabled": st.enabled, "value": st.value, "version": st.version,
                                        "segment_overrides": v["segment_overrides_count"], "identity_overrides": v["identity_overrides_count"]}),
                                )
                            })
                            .collect();
                        json!({"name": f.name, "description": f.description, "value_kind": f.kind, "owners": f.owners,
                            "archived": f.archived_at.is_some(), "last_changed_at": f.last_changed_at, "cells": cells})
                    })
                    .collect();
                ok(
                    json!({"project": p, "environments": envs, "features": feats, "next_cursor": null}),
                )
            }
            (Post, ["projects", p, "features"]) => {
                if !self.can_project(p, "feature.create") {
                    return Err(forbidden("feature.create"));
                }
                let group = self.group();
                let v = self.create_feature(p, body, &group)?;
                Ok((201, v, Some(group)))
            }
            (Get, ["projects", p, "features", f]) => {
                let i = self.find(p, f).ok_or_else(not_found)?;
                let feat = &self.features[i];
                let mut v = self.feature_json(feat);
                let states: Vec<Value> = feat
                    .states
                    .iter()
                    .map(|(e, st)| self.state_json(feat, e, st))
                    .collect();
                v["states"] = json!(states);
                ok(v)
            }
            (Patch, ["projects", p, "features", f]) => {
                if !self.can_project(p, "feature.edit") {
                    return Err(forbidden("feature.edit"));
                }
                let i = self.find(p, f).ok_or_else(not_found)?;
                if if_match.is_some_and(|v| v != self.features[i].version) {
                    return Err(prob(
                        412,
                        "version-mismatch",
                        "The flag changed since you opened it.",
                    ));
                }
                let group = self.group();
                let before = self.feature_json(&self.features[i]);
                {
                    let ft = &mut self.features[i];
                    if let Some(d) = body.get("description") {
                        ft.description = d.as_str().unwrap_or_default().into();
                    }
                    if let Some(n) = body["name"].as_str() {
                        ft.name = n.into();
                        ft.legacy_name = false;
                    }
                    ft.version += 1;
                }
                let after = self.feature_json(&self.features[i]);
                let fname = self.features[i].name.clone();
                self.log(
                    &group,
                    "feature.update",
                    p,
                    None,
                    Some(&fname),
                    before,
                    after.clone(),
                    None,
                );
                Ok((200, after, Some(group)))
            }
            (Post, ["projects", p, "features", f, op @ ("archive" | "unarchive")]) => {
                if !self.can_project(p, "feature.archive") {
                    return Err(forbidden("feature.archive"));
                }
                let i = self.find(p, f).ok_or_else(not_found)?;
                let group = self.group();
                self.features[i].archived_at = (*op == "archive").then(now);
                self.features[i].version += 1;
                let after = self.feature_json(&self.features[i]);
                self.log(
                    &group,
                    &format!("feature.{op}"),
                    p,
                    None,
                    Some(f),
                    json!({"archived": *op != "archive"}),
                    json!({"archived": *op == "archive"}),
                    body["comment"].as_str().map(str::to_string),
                );
                Ok((200, after, Some(group)))
            }
            (Get, ["projects", p, "features", f, "states", e]) => {
                let i = self.find(p, f).ok_or_else(not_found)?;
                let feat = &self.features[i];
                let st = feat.states.get(*e).ok_or_else(not_found)?;
                let mut v = self.state_json(feat, e, st);
                let mut ovs: Vec<&SegmentOverride> = self
                    .seg_ovs
                    .iter()
                    .filter(|o| o.project == *p && o.feature == *f && o.env == *e)
                    .map(|o| &o.o)
                    .collect();
                ovs.sort_by_key(|o| o.priority);
                v["segment_overrides"] = json!(ovs);
                ok(v)
            }
            (Patch, ["projects", p, "features", f, "states", e]) => {
                let group = self.group();
                let v = self.set_state(
                    p,
                    f,
                    e,
                    body,
                    if_match,
                    body["comment"].as_str().map(str::to_string),
                    &group,
                )?;
                Ok((200, v, Some(group)))
            }
            (
                Get,
                [
                    "projects",
                    p,
                    "features",
                    f,
                    "states",
                    e,
                    "identity-overrides",
                ],
            ) => {
                let items: Vec<&IdentityOverride> = self
                    .id_ovs
                    .iter()
                    .filter(|(pp, o)| pp == p && o.feature == *f && o.environment == *e)
                    .map(|(_, o)| o)
                    .collect();
                ok(json!({"items": items, "next_cursor": null}))
            }
            (
                Put,
                [
                    "projects",
                    p,
                    "features",
                    f,
                    "states",
                    e,
                    "identity-overrides",
                    ident,
                ],
            ) => {
                if !self.can_env(p, e, "identity_override.write") {
                    return Err(forbidden("identity_override.write"));
                }
                let group = self.group();
                let o = IdentityOverride {
                    identifier: ident.to_string(),
                    feature: f.to_string(),
                    environment: e.to_string(),
                    enabled: body["enabled"].as_bool().unwrap_or(true),
                    value: body["value"].clone(),
                    comment: body["comment"].as_str().map(str::to_string),
                    expires_at: body["expires_at"].as_str().map(str::to_string),
                    version: 1,
                };
                let existed = self.id_ovs.iter().any(|(pp, x)| {
                    pp == p && x.feature == *f && x.environment == *e && x.identifier == *ident
                });
                self.id_ovs.retain(|(pp, x)| {
                    !(pp == p && x.feature == *f && x.environment == *e && x.identifier == *ident)
                });
                self.id_ovs.push((p.to_string(), o.clone()));
                let after = serde_json::to_value(&o).unwrap_or_default();
                self.log(
                    &group,
                    if existed {
                        "identity_override.update"
                    } else {
                        "identity_override.create"
                    },
                    p,
                    Some(e),
                    Some(f),
                    Value::Null,
                    after.clone(),
                    o.comment.clone(),
                );
                self.bump(p, Some(e));
                Ok((if existed { 200 } else { 201 }, after, Some(group)))
            }
            (
                Delete,
                [
                    "projects",
                    p,
                    "features",
                    f,
                    "states",
                    e,
                    "identity-overrides",
                    ident,
                ],
            ) => {
                if !self.can_env(p, e, "identity_override.write") {
                    return Err(forbidden("identity_override.write"));
                }
                let group = self.group();
                self.id_ovs.retain(|(pp, x)| {
                    !(pp == p && x.feature == *f && x.environment == *e && x.identifier == *ident)
                });
                self.log(
                    &group,
                    "identity_override.delete",
                    p,
                    Some(e),
                    Some(f),
                    json!({"identifier": ident}),
                    Value::Null,
                    None,
                );
                self.bump(p, Some(e));
                Ok((204, Value::Null, Some(group)))
            }
            (
                Put,
                [
                    "projects",
                    p,
                    "features",
                    f,
                    "states",
                    e,
                    "segment-overrides",
                    seg,
                ],
            ) => {
                if !self.can_env(p, e, "segment_override.write") {
                    return Err(forbidden("segment_override.write"));
                }
                let group = self.group();
                let prio = body["priority"].as_i64().unwrap_or_else(|| {
                    self.seg_ovs
                        .iter()
                        .filter(|o| o.project == *p && o.feature == *f && o.env == *e)
                        .count() as i64
                        + 1
                });
                self.seg_ovs.retain(|o| {
                    !(o.project == *p && o.feature == *f && o.env == *e && o.o.segment == *seg)
                });
                let o = SegmentOverride {
                    segment: seg.to_string(),
                    enabled: body["enabled"].as_bool().unwrap_or(true),
                    value: body["value"].clone(),
                    priority: prio,
                    updated_at: Some(now()),
                    version: 1,
                };
                self.seg_ovs.push(SegOv {
                    project: p.to_string(),
                    feature: f.to_string(),
                    env: e.to_string(),
                    o: o.clone(),
                });
                let after = serde_json::to_value(&o).unwrap_or_default();
                self.log(
                    &group,
                    "segment_override.create",
                    p,
                    Some(e),
                    Some(f),
                    Value::Null,
                    after.clone(),
                    body["comment"].as_str().map(str::to_string),
                );
                self.bump(p, Some(e));
                Ok((201, after, Some(group)))
            }
            (
                Delete,
                [
                    "projects",
                    p,
                    "features",
                    f,
                    "states",
                    e,
                    "segment-overrides",
                    seg,
                ],
            ) => {
                if !self.can_env(p, e, "segment_override.write") {
                    return Err(forbidden("segment_override.write"));
                }
                let group = self.group();
                self.seg_ovs.retain(|o| {
                    !(o.project == *p && o.feature == *f && o.env == *e && o.o.segment == *seg)
                });
                self.log(
                    &group,
                    "segment_override.delete",
                    p,
                    Some(e),
                    Some(f),
                    json!({"segment": seg}),
                    Value::Null,
                    None,
                );
                self.bump(p, Some(e));
                Ok((204, Value::Null, Some(group)))
            }
            (
                Post,
                [
                    "projects",
                    p,
                    "features",
                    f,
                    "states",
                    e,
                    "segment-overrides",
                    "reorder",
                ],
            ) => {
                if !self.can_env(p, e, "segment_override.write") {
                    return Err(forbidden("segment_override.write"));
                }
                let order: Vec<String> = body["order"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|x| x.as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default();
                for o in self
                    .seg_ovs
                    .iter_mut()
                    .filter(|o| o.project == *p && o.feature == *f && o.env == *e)
                {
                    if let Some(i) = order.iter().position(|s| *s == o.o.segment) {
                        o.o.priority = i as i64 + 1;
                    }
                }
                let group = self.group();
                self.log(
                    &group,
                    "segment_override.reorder",
                    p,
                    Some(e),
                    Some(f),
                    Value::Null,
                    json!({"order": order}),
                    None,
                );
                self.bump(p, Some(e));
                Ok((200, json!({"ok": true}), Some(group)))
            }
            (Post, ["changes"]) => self.changes(body),

            // segments
            (Get, ["projects", p, "segments"]) => {
                let mut items = vec![];
                for sg in self.segments.iter().filter(|x| x.project == *p) {
                    let mut sg = sg.clone();
                    sg.used_by = self
                        .seg_ovs
                        .iter()
                        .filter(|o| o.project == *p && o.o.segment == sg.name)
                        .map(|o| SegmentUse {
                            feature: o.feature.clone(),
                            environment: o.env.clone(),
                            priority: o.o.priority,
                        })
                        .collect();
                    items.push(sg);
                }
                ok(json!({"items": items}))
            }
            (Post, ["projects", p, "segments"]) => {
                if !self.can_project(p, "segment.write") {
                    return Err(forbidden("segment.write"));
                }
                self.next += 1;
                let sg = Segment {
                    id: self.next,
                    project: p.to_string(),
                    name: body["name"].as_str().unwrap_or("new-segment").into(),
                    description: body["description"].as_str().map(str::to_string),
                    rules: serde_json::from_value(body["rules"].clone()).unwrap_or_default(),
                    used_by: vec![],
                    updated_at: Some(now()),
                    version: 1,
                };
                if self
                    .segments
                    .iter()
                    .any(|x| x.project == *p && x.name == sg.name)
                {
                    return Err(prob(409, "conflict", "A segment with this name exists."));
                }
                self.segments.push(sg.clone());
                let group = self.group();
                self.log(
                    &group,
                    "segment.create",
                    p,
                    None,
                    None,
                    Value::Null,
                    json!({"name": sg.name}),
                    None,
                );
                Ok((
                    201,
                    serde_json::to_value(sg).unwrap_or_default(),
                    Some(group),
                ))
            }
            (Patch, ["projects", p, "segments", name]) => {
                if !self.can_project(p, "segment.write") {
                    return Err(forbidden("segment.write"));
                }
                let used_prot: Vec<String> = self
                    .seg_ovs
                    .iter()
                    .filter(|o| o.project == *p && o.o.segment == *name)
                    .filter(|o| self.env_meta(p, &o.env).is_some_and(|e| e.protected))
                    .map(|o| o.env.clone())
                    .collect();
                if !used_prot.is_empty()
                    && body["comment"].as_str().unwrap_or_default().trim().len() < 3
                {
                    return Err(prob(
                        422,
                        "comment-required",
                        "Used in a protected environment: add a comment.",
                    ));
                }
                let sg = self
                    .segments
                    .iter_mut()
                    .find(|x| x.project == *p && x.name == *name)
                    .ok_or_else(not_found)?;
                if if_match.is_some_and(|v| v != sg.version) {
                    return Err(prob(
                        412,
                        "version-mismatch",
                        "The segment changed since you opened it.",
                    ));
                }
                let before = serde_json::to_value(&sg.rules).unwrap_or_default();
                if let Ok(r) = serde_json::from_value::<Rule>(body["rules"].clone()) {
                    sg.rules = r;
                }
                if let Some(d) = body["description"].as_str() {
                    sg.description = Some(d.into());
                }
                sg.version += 1;
                sg.updated_at = Some(now());
                let after = serde_json::to_value(sg.clone()).unwrap_or_default();
                let group = self.group();
                self.log(
                    &group,
                    "segment.update",
                    p,
                    None,
                    None,
                    json!({"rules": before}),
                    json!({"rules": after["rules"]}),
                    body["comment"].as_str().map(str::to_string),
                );
                self.bump(p, None);
                Ok((200, after, Some(group)))
            }
            (Delete, ["projects", p, "segments", name]) => {
                if !self.can_project(p, "segment.write") {
                    return Err(forbidden("segment.write"));
                }
                if self
                    .seg_ovs
                    .iter()
                    .any(|o| o.project == *p && o.o.segment == *name)
                {
                    return Err(prob(409, "segment-in-use", "Remove its overrides first."));
                }
                self.segments
                    .retain(|x| !(x.project == *p && x.name == *name));
                Ok((204, Value::Null, None))
            }
            (Post, ["projects", _p, "segment-test"]) => {
                let rules: Rule = serde_json::from_value(body["rules"].clone()).unwrap_or_default();
                let traits = body["traits"].as_object().cloned().unwrap_or_default();
                let id = body["identifier"].as_str().unwrap_or_default();
                ok(json!({"matches": crate::preview::matches(&rules, 0, id, &traits)}))
            }
            (Post, ["evaluate"]) => self.evaluate(body),

            // audit
            (Get, ["audit"]) => {
                let items: Vec<&AuditEvent> = self
                    .audit
                    .iter()
                    .filter(|a| {
                        q.get("project")
                            .is_none_or(|p| a.object.project.as_deref() == Some(p))
                    })
                    .filter(|a| {
                        q.get("environment").is_none_or(|e| {
                            e.is_empty() || a.object.environment.as_deref() == Some(e)
                        })
                    })
                    .filter(|a| {
                        q.get("feature")
                            .is_none_or(|f| f.is_empty() || a.object.feature.as_deref() == Some(f))
                    })
                    .filter(|a| {
                        q.get("actor_kind")
                            .is_none_or(|k| k.is_empty() || a.actor.kind == *k)
                    })
                    .filter(|a| {
                        q.get("from")
                            .and_then(|f| crate::util::parse_ms(f))
                            .is_none_or(|f| crate::util::parse_ms(&a.at).unwrap_or(0.0) >= f)
                    })
                    .take(q.get("limit").and_then(|l| l.parse().ok()).unwrap_or(50))
                    .collect();
                ok(json!({"items": items, "next_cursor": null}))
            }
            (Post, ["audit", "groups", g, "revert"]) => self.revert_group(g),
            (Post, ["audit", id, "revert"]) => {
                let g = self
                    .audit
                    .iter()
                    .find(|a| a.id.to_string() == *id)
                    .and_then(|a| a.group_id.clone())
                    .ok_or_else(not_found)?;
                self.revert_group(&g)
            }

            // reports
            (Get, ["projects", p, "reports", "stale"]) => {
                let days: i64 = q.get("days").and_then(|d| d.parse().ok()).unwrap_or(30);
                let prods: Vec<String> = self
                    .projects
                    .iter()
                    .find(|x| x.slug == *p)
                    .map(|x| {
                        x.environments
                            .iter()
                            .filter(|e| e.protected)
                            .map(|e| e.slug.clone())
                            .collect()
                    })
                    .unwrap_or_default();
                let items: Vec<Value> = self
                    .features
                    .iter()
                    .filter(|f| f.project == *p && f.archived_at.is_none())
                    .filter_map(|f| {
                        let d = crate::util::days_since(Some(&f.last_changed_at)).unwrap_or(0);
                        if d < days {
                            return None;
                        }
                        let ps: Vec<&St> = prods.iter().filter_map(|e| f.states.get(e)).collect();
                        let same = ps.windows(2).all(|w| w[0].enabled == w[1].enabled && w[0].value == w[1].value);
                        let state = same.then(|| ps.first().map(|s| json!({"enabled": s.enabled, "value": s.value}))).flatten();
                        let on = ps.first().is_some_and(|s| s.enabled);
                        let suggestion = if !same { "review_value" } else if on { "remove_flag_keep_code_path_on" } else { "remove_flag_and_dead_code" };
                        let lr: Map<String, Value> = prods
                            .iter()
                            .map(|e| (e.clone(), if f.name == "search_suggestions" { Value::Null } else { json!(crate::util::iso_in_days(-0.02)) }))
                            .collect();
                        Some(json!({"feature": f.name, "owners": f.owners, "value_kind": f.kind, "last_changed_at": f.last_changed_at,
                            "days_unchanged": d, "state": state, "last_requested_at": lr, "suggestion": suggestion}))
                    })
                    .collect();
                ok(json!({"days": days, "environments": prods, "items": items}))
            }

            // tokens and service accounts
            (Get, ["tokens"]) => {
                let me = self.me_id();
                let all =
                    q.get("all").is_some_and(|v| v == "true") && self.can_org("token.manage_all");
                let svc = self.can_org("token.manage_service");
                let items: Vec<&Token> = self
                    .tokens
                    .iter()
                    .filter(|t| all || t.owner.id == me || (svc && t.kind == "service"))
                    .collect();
                ok(json!({"items": items}))
            }
            (Post, ["tokens"]) => {
                let kind = body["kind"].as_str().unwrap_or("personal");
                if kind == "service" && !self.can_org("token.manage_service") {
                    return Err(forbidden("token.manage_service"));
                }
                if !self.can_org("token.manage_own") {
                    return Err(forbidden("token.manage_own"));
                }
                self.next += 1;
                let owner_id = if kind == "service" {
                    body["owner_user_id"].as_i64().unwrap_or(20)
                } else {
                    self.me_id()
                };
                let owner_name = self
                    .members
                    .iter()
                    .find(|m| m.id == owner_id)
                    .map(|m| m.name.clone())
                    .unwrap_or_default();
                let t = Token {
                    id: self.next,
                    name: body["name"].as_str().unwrap_or("token").into(),
                    kind: kind.into(),
                    prefix: "N3wT0k3n".into(),
                    scope: serde_json::from_value(body["scope"].clone()).unwrap_or_default(),
                    owner: UserRef {
                        id: owner_id,
                        email: None,
                        name: owner_name,
                    },
                    created_by: Some(UserRef {
                        id: self.me_id(),
                        email: None,
                        name: self.me_name(),
                    }),
                    created_at: now(),
                    expires_at: body["expires_at"].as_str().map(str::to_string),
                    last_used_at: None,
                    revoked_at: None,
                    secret: None,
                    version: 1,
                };
                self.tokens.insert(0, t.clone());
                let mut out = serde_json::to_value(t).unwrap_or_default();
                out["secret"] = json!("vx_t_N3wT0k3nqM8wZ2rLk9TxV4pB7yC1dF6gH0jK");
                Ok((201, out, None))
            }
            (Delete, ["tokens", id]) => {
                let me = self.me_id();
                let svc = self.can_org("token.manage_service");
                let t = self
                    .tokens
                    .iter_mut()
                    .find(|t| t.id.to_string() == *id)
                    .ok_or_else(not_found)?;
                if t.owner.id != me && !(svc && t.kind == "service") {
                    return Err(forbidden("token.manage_service"));
                }
                t.revoked_at = Some(now());
                Ok((204, Value::Null, None))
            }
            (Get, ["service-accounts"]) => {
                let items: Vec<Value> = self
                    .members
                    .iter()
                    .filter(|m| m.kind == "service")
                    .map(|m| json!({"id": m.id, "name": m.name, "org_role": m.org_role, "tokens_count": self.tokens.iter().filter(|t| t.owner.id == m.id && t.revoked_at.is_none()).count(), "version": 1}))
                    .collect();
                ok(json!({"items": items}))
            }
            (Post, ["service-accounts"]) => {
                if !self.can_org("token.manage_service") {
                    return Err(forbidden("token.manage_service"));
                }
                self.next += 1;
                let m = member(
                    self.next,
                    body["name"].as_str().unwrap_or("new-agent"),
                    "",
                    "member",
                    false,
                    "service",
                    0.0,
                );
                self.members.push(m.clone());
                Ok((
                    201,
                    json!({"id": m.id, "name": m.name, "org_role": "member", "tokens_count": 0, "version": 1}),
                    None,
                ))
            }

            // import
            (Post, ["imports", "flagsmith"]) => {
                if !self.can_org("project.create") {
                    return Err(forbidden("project.create"));
                }
                let imp = FlagsmithImport {
                    id: "imp_1".into(),
                    status: "ready".into(),
                    plan: ImportPlan {
                        invalid_names: vec![
                            InvalidName {
                                project: "site".into(),
                                name: "account_page_enabled.".into(),
                                suggestion: Some("account_page_enabled".into()),
                                reason: "trailing dot".into(),
                            },
                            InvalidName {
                                project: "site".into(),
                                name: "explore_card:".into(),
                                suggestion: Some("explore_card".into()),
                                reason: "trailing colon".into(),
                            },
                            InvalidName {
                                project: "admin".into(),
                                name: "Test-Template-Prices".into(),
                                suggestion: Some("test_template_prices".into()),
                                reason: "uppercase and dashes".into(),
                            },
                        ],
                        users_to_invite: vec!["alex@example.com".into(), "sam@example.com".into()],
                        counts: [
                            ("projects", 3),
                            ("environments", 13),
                            ("features", 83),
                            ("segments", 3),
                            ("segment_overrides", 31),
                            ("identity_overrides", 10),
                            ("users", 14),
                            ("audit_events", 1037),
                            ("identities_skipped", 2_150_000),
                        ]
                        .into_iter()
                        .map(|(k, v)| (k.to_string(), v))
                        .collect(),
                    },
                    error: None,
                };
                self.import = Some(imp.clone());
                Ok((202, serde_json::to_value(imp).unwrap_or_default(), None))
            }
            (Get, ["imports", _]) => ok(serde_json::to_value(
                self.import.clone().ok_or_else(not_found)?,
            )
            .unwrap_or_default()),
            (Post, ["imports", _, "apply"]) => {
                let imp = self.import.as_mut().ok_or_else(not_found)?;
                if body["dry_run"].as_bool() != Some(true) {
                    imp.status = "applied".into();
                }
                ok(
                    json!({"dry_run": body["dry_run"], "created": imp.plan.counts, "warnings": [], "errors": []}),
                )
            }

            _ => Err(prob(
                404,
                "not-found",
                format!("mock: no route for {} /{}", m.as_str(), s.join("/")),
            )),
        }
    }

    fn me(&self) -> Value {
        json!({"kind": "user", "user": {"id": self.me_id(), "email": format!("{}@example.com", self.me_name().split(' ').next().unwrap_or_default().to_lowercase()), "name": self.me_name()},
            "org_role": self.perms().org_role, "totp_enabled": self.me_totp, "session_expires_at": crate::util::iso_in_days(0.5), "version": 1})
    }

    fn create_feature(
        &mut self,
        p: &str,
        body: &Value,
        group: &str,
    ) -> Result<Value, (u16, Value)> {
        let name = body["name"].as_str().unwrap_or_default().to_string();
        if !crate::util::feature_name_ok(&name) {
            let mut pr = prob(
                422,
                "invalid-name",
                "Use lowercase letters, digits and underscores only.",
            );
            pr.1["errors"] =
                json!([{"path": "name", "message": "must match ^[a-z][a-z0-9_]{1,99}$"}]);
            return Err(pr);
        }
        if self.find(p, &name).is_some() {
            return Err(prob(
                409,
                "conflict",
                format!("{p} already has a flag with this key."),
            ));
        }
        let kind = body["value_kind"]
            .as_str()
            .unwrap_or("boolean_only")
            .to_string();
        let pr = self
            .projects
            .iter()
            .find(|x| x.slug == p)
            .ok_or_else(not_found)?
            .clone();
        let init = &body["initial_states"];
        let mut states = BTreeMap::new();
        for e in &pr.environments {
            let i = &init[&e.slug];
            let default_val = match kind.as_str() {
                "percent" | "int" => json!(0),
                "string" => json!(""),
                "bool" => json!(false),
                "json" => json!({}),
                _ => Value::Null,
            };
            states.insert(
                e.slug.clone(),
                St {
                    enabled: !e.protected && i["enabled"].as_bool().unwrap_or(false),
                    value: if i["value"].is_null() {
                        default_val
                    } else {
                        i["value"].clone()
                    },
                    version: 1,
                    updated_at: now(),
                    updated_by: self.me_name(),
                },
            );
        }
        self.next += 1;
        let f = Feat {
            id: self.next,
            project: p.into(),
            name: name.clone(),
            description: body["description"].as_str().unwrap_or_default().into(),
            owners: body["owners"]
                .as_array()
                .map(|a| a.iter().filter_map(Value::as_i64).collect())
                .unwrap_or_default(),
            kind,
            schema: body.get("value_schema").cloned().filter(|v| !v.is_null()),
            legacy_name: false,
            archived_at: None,
            created_at: now(),
            last_changed_at: now(),
            version: 1,
            states,
        };
        let v = self.feature_json(&f);
        self.features.push(f);
        self.log(
            group,
            "feature.create",
            p,
            None,
            Some(&name),
            Value::Null,
            json!({"name": name, "value_kind": v["value_kind"]}),
            body["comment"].as_str().map(str::to_string),
        );
        self.bump(p, None);
        Ok(v)
    }

    #[allow(clippy::too_many_arguments)]
    fn set_state(
        &mut self,
        p: &str,
        f: &str,
        e: &str,
        body: &Value,
        if_match: Option<i64>,
        comment: Option<String>,
        group: &str,
    ) -> Result<Value, (u16, Value)> {
        if body.get("enabled").is_some() && !self.can_env(p, e, "state.toggle") {
            return Err(forbidden("state.toggle"));
        }
        if body.get("value").is_some() && !self.can_env(p, e, "state.edit_value") {
            return Err(forbidden("state.edit_value"));
        }
        let meta = self.env_meta(p, e).ok_or_else(not_found)?;
        if meta.protected && comment.as_deref().unwrap_or_default().trim().len() < 3 {
            return Err(prob(
                422,
                "comment-required",
                "A comment is required in protected environments.",
            ));
        }
        if meta.approval_required {
            return Err(prob(
                409,
                "approval-required",
                "This environment needs approval: open a change request.",
            ));
        }
        let i = self.find(p, f).ok_or_else(not_found)?;
        let kind = self.features[i].kind.clone();
        let st = self.features[i]
            .states
            .get(e)
            .cloned()
            .ok_or_else(not_found)?;
        match if_match {
            None => {
                return Err(prob(
                    428,
                    "precondition-required",
                    "Send If-Match with the version you saw.",
                ));
            }
            Some(v) if v != st.version => {
                let mut pr = prob(
                    412,
                    "version-mismatch",
                    format!("{} changed this in {e} since you loaded it.", st.updated_by),
                );
                pr.1["current"] = self.state_json(&self.features[i], e, &st);
                return Err(pr);
            }
            _ => {}
        }
        if let Some(v) = body.get("value")
            && let Err(msg) = check_value(&kind, v)
        {
            let mut pr = prob(422, "value-invalid", msg.clone());
            pr.1["errors"] = json!([{"path": "value", "message": msg}]);
            return Err(pr);
        }
        let before = json!({"enabled": st.enabled, "value": st.value});
        let me = self.me_name();
        let new = {
            let s2 = self.features[i].states.get_mut(e).ok_or_else(not_found)?;
            if let Some(b) = body["enabled"].as_bool() {
                s2.enabled = b;
            }
            if let Some(v) = body.get("value") {
                s2.value = v.clone();
            }
            s2.version += 1;
            s2.updated_at = now();
            s2.updated_by = me;
            s2.clone()
        };
        self.features[i].last_changed_at = now();
        let after = json!({"enabled": new.enabled, "value": new.value});
        self.log(
            group,
            "feature_state.update",
            p,
            Some(e),
            Some(f),
            before,
            after,
            comment,
        );
        self.bump(p, Some(e));
        Ok(self.state_json(&self.features[i], e, &new))
    }

    fn changes(&mut self, body: &Value) -> R {
        let ops = body["ops"].as_array().cloned().unwrap_or_default();
        let dry = body["dry_run"].as_bool().unwrap_or(false);
        let comment = body["comment"].as_str().map(str::to_string);
        // Validate everything first: all or nothing.
        for (idx, op) in ops.iter().enumerate() {
            let p = op["project"].as_str().unwrap_or_default();
            let fail = |mut e: (u16, Value)| {
                e.1["op_index"] = json!(idx);
                e
            };
            match op["op"].as_str().unwrap_or_default() {
                "set_state" => {
                    let e = op["environment"].as_str().unwrap_or_default();
                    let f = op["feature"].as_str().unwrap_or_default();
                    if op.get("enabled").is_some() && !self.can_env(p, e, "state.toggle") {
                        return Err(fail(forbidden("state.toggle")));
                    }
                    let i = self.find(p, f).ok_or_else(|| fail(not_found()))?;
                    let v = self.features[i]
                        .states
                        .get(e)
                        .map(|s| s.version)
                        .ok_or_else(|| fail(not_found()))?;
                    if op["expected_version"].as_i64() != Some(v) {
                        return Err(fail(prob(
                            412,
                            "version-mismatch",
                            format!("{p}/{e} changed since you loaded it."),
                        )));
                    }
                    if self.env_meta(p, e).is_some_and(|m| m.protected)
                        && comment.as_deref().unwrap_or_default().trim().len() < 3
                    {
                        return Err(fail(prob(
                            422,
                            "comment-required",
                            "A comment is required in protected environments.",
                        )));
                    }
                }
                "create_feature" => {
                    if !self.can_project(p, "feature.create") {
                        return Err(fail(forbidden("feature.create")));
                    }
                    let n = op["name"].as_str().unwrap_or_default();
                    if self.find(p, n).is_some() {
                        return Err(fail(prob(409, "conflict", format!("{p} already has {n}."))));
                    }
                }
                _ => {}
            }
        }
        if dry {
            return ok(json!({"applied": false, "group_id": null, "results": []}));
        }
        let group = self.group();
        for op in ops.iter() {
            let p = op["project"].as_str().unwrap_or_default().to_string();
            match op["op"].as_str().unwrap_or_default() {
                "set_state" => {
                    let e = op["environment"].as_str().unwrap_or_default().to_string();
                    let f = op["feature"].as_str().unwrap_or_default().to_string();
                    let mut b = json!({});
                    if let Some(x) = op.get("enabled") {
                        b["enabled"] = x.clone();
                    }
                    if let Some(x) = op.get("value") {
                        b["value"] = x.clone();
                    }
                    let c = comment.clone().or_else(|| Some("bulk change".into()));
                    self.set_state(&p, &f, &e, &b, op["expected_version"].as_i64(), c, &group)?;
                }
                "create_feature" => {
                    self.create_feature(&p, op, &group)?;
                }
                _ => {}
            }
        }
        Ok((
            200,
            json!({"applied": true, "group_id": group, "results": []}),
            Some(group),
        ))
    }

    fn revert_group(&mut self, g: &str) -> R {
        let events: Vec<AuditEvent> = self
            .audit
            .iter()
            .filter(|a| a.group_id.as_deref() == Some(g))
            .cloned()
            .collect();
        if events.is_empty() {
            return Err(not_found());
        }
        let group = self.group();
        for ev in events {
            let (Some(p), Some(f)) = (ev.object.project.clone(), ev.object.feature.clone()) else {
                continue;
            };
            match ev.action.as_str() {
                "feature_state.update" => {
                    let e = ev.object.environment.clone().unwrap_or_default();
                    let Some(i) = self.find(&p, &f) else { continue };
                    let before = ev.before.clone().unwrap_or_default();
                    let me = self.me_name();
                    if let Some(st) = self.features[i].states.get_mut(&e) {
                        let cur = json!({"enabled": st.enabled, "value": st.value});
                        if let Some(b) = before["enabled"].as_bool() {
                            st.enabled = b;
                        }
                        if before.get("value").is_some() {
                            st.value = before["value"].clone();
                        }
                        st.version += 1;
                        st.updated_at = now();
                        st.updated_by = me;
                        let after = json!({"enabled": st.enabled, "value": st.value});
                        self.next += 1;
                        let id = self.log(
                            &group,
                            "feature_state.update",
                            &p,
                            Some(&e),
                            Some(&f),
                            cur,
                            after,
                            Some(format!("Undo of #{}", ev.id)),
                        );
                        if let Some(a) = self.audit.iter_mut().find(|a| a.id == id) {
                            a.revert_of = Some(ev.id);
                        }
                    }
                    self.bump(&p, Some(&e));
                }
                "feature.archive" | "feature.unarchive" => {
                    if let Some(i) = self.find(&p, &f) {
                        self.features[i].archived_at = if ev.action == "feature.archive" {
                            None
                        } else {
                            Some(now())
                        };
                    }
                }
                "identity_override.create" => {
                    let e = ev.object.environment.clone().unwrap_or_default();
                    let ident = ev
                        .after
                        .as_ref()
                        .and_then(|a| a["identifier"].as_str().map(str::to_string))
                        .unwrap_or_default();
                    self.id_ovs.retain(|(pp, x)| {
                        !(*pp == p && x.feature == f && x.environment == e && x.identifier == ident)
                    });
                }
                "feature.create" => {
                    self.features.retain(|x| !(x.project == p && x.name == f));
                }
                _ => {}
            }
        }
        ok(json!({"reverted": true, "group_id": group}))
    }

    fn evaluate(&self, body: &Value) -> R {
        let p = body["project"].as_str().unwrap_or_default();
        let e = body["environment"].as_str().unwrap_or_default();
        if !self.can_env(p, e, "evaluate.run") {
            return Err(forbidden("evaluate.run"));
        }
        let ident = body["identifier"].as_str().unwrap_or_default();
        let traits = body["traits"].as_object().cloned().unwrap_or_default();
        let seg_match = |name: &str| {
            self.segments
                .iter()
                .find(|s| s.project == p && s.name == name)
                .is_some_and(|s| crate::preview::matches(&s.rules, s.id, ident, &traits))
        };
        let mut flags = vec![];
        let mut wire = vec![];
        for f in self.features.iter().filter(|f| f.project == p) {
            let Some(st) = f.states.get(e) else { continue };
            let idov = self.id_ovs.iter().find(|(pp, o)| {
                pp == p
                    && o.feature == f.name
                    && o.environment == e
                    && o.identifier == ident
                    && o.expires_at
                        .as_deref()
                        .and_then(crate::util::parse_ms)
                        .is_none_or(|t| t > crate::util::now_ms())
            });
            let (enabled, value, reason) = if let Some((_, o)) = idov {
                (
                    o.enabled,
                    o.value.clone(),
                    json!({"kind": "identity_override", "comment": o.comment, "expires_at": o.expires_at}),
                )
            } else {
                let mut ovs: Vec<&SegOv> = self
                    .seg_ovs
                    .iter()
                    .filter(|o| o.project == p && o.feature == f.name && o.env == e)
                    .collect();
                ovs.sort_by_key(|o| o.o.priority);
                match ovs.into_iter().find(|o| seg_match(&o.o.segment)) {
                    Some(o) => (
                        o.o.enabled,
                        if o.o.value.is_null() {
                            st.value.clone()
                        } else {
                            o.o.value.clone()
                        },
                        json!({"kind": "segment_override", "segment": o.o.segment, "priority": o.o.priority}),
                    ),
                    None => (st.enabled, st.value.clone(), json!({"kind": "default"})),
                }
            };
            let wire_value = match (&f.kind[..], &value) {
                (_, Value::Null) => Value::Null,
                ("int" | "percent", v) => v.clone(),
                ("bool", v) => v.clone(),
                (_, Value::String(s)) => json!(s),
                (_, v) => json!(serde_json::to_string(v).unwrap_or_default()),
            };
            wire.push(json!({"feature": {"id": f.id, "name": f.name, "type": "STANDARD"}, "enabled": enabled, "feature_state_value": wire_value}));
            flags.push(
                json!({"feature": f.name, "enabled": enabled, "value": value, "reason": reason}),
            );
        }
        let segments: Vec<Value> = self
            .segments
            .iter()
            .filter(|s| s.project == p)
            .map(|s| json!({"name": s.name, "matches": seg_match(&s.name)}))
            .collect();
        let trait_list: Vec<Value> = traits
            .iter()
            .map(|(k, v)| json!({"trait_key": k, "trait_value": v}))
            .collect();
        let rev = self.env_meta(p, e).map(|m| m.revision).unwrap_or_default();
        ok(
            json!({"environment_revision": rev, "identifier": ident, "flags": flags, "segments": segments,
            "wire": {"identifier": ident, "flags": wire, "traits": trait_list}}),
        )
    }
}

fn check_value(kind: &str, v: &Value) -> Result<(), String> {
    match kind {
        "percent" => match v.as_i64() {
            Some(n) if (0..=100).contains(&n) => Ok(()),
            _ => Err("must be an integer from 0 to 100".into()),
        },
        "int" => v
            .as_i64()
            .map(|_| ())
            .ok_or_else(|| "must be an integer".into()),
        "bool" => v
            .as_bool()
            .map(|_| ())
            .ok_or_else(|| "must be true or false".into()),
        "string" => v
            .as_str()
            .map(|_| ())
            .ok_or_else(|| "must be a string".into()),
        "json" => {
            if let Some(o) = v.as_object() {
                if o.values()
                    .all(|x| x.as_i64().is_some_and(|n| (0..=100).contains(&n)))
                {
                    return Ok(());
                }
                return Err("every weight must be an integer 0..100 (schema)".into());
            }
            Err("must be a JSON object (schema)".into())
        }
        _ => Ok(()),
    }
}
