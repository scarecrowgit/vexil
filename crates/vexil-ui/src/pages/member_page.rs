//! One member: org role and per-project / per-environment access, edited in place.

use crate::api::{self, Method, types::*};
use crate::state::{session, toasts};
use crate::util;
use leptos::prelude::*;
use leptos_router::hooks::use_params_map;
use serde_json::json;

const PROJECT_ROLES: [&str; 4] = ["viewer", "toggler", "editor", "admin"];

/// A row of mutually exclusive options that saves on click (a segmented switch).
#[component]
fn RoleSwitch(
    #[prop(into)] label: String,
    options: Vec<(String, String)>,
    #[prop(into)] value: Signal<String>,
    #[prop(into)] disabled: Signal<bool>,
    on_change: Callback<String>,
) -> impl IntoView {
    let n = options.len().max(1);
    let ids = StoredValue::new(options.iter().map(|o| o.0.clone()).collect::<Vec<_>>());
    let pos = move || ids.with_value(|ids| ids.iter().position(|i| *i == value.get()));
    view! {
        <div role="radiogroup" aria-label=label class="ln-seg vx-roleswitch" aria-disabled=move || disabled.get().to_string()>
            <span
                class="ln-seg-thumb"
                aria-hidden="true"
                style=move || format!("width: calc((100% - 6px) / {n}); transform: translateX({}%);{}", pos().unwrap_or(0) * 100, if pos().is_none() { " opacity: 0;" } else { "" })
            ></span>
            {options.into_iter().map(|(id, l)| {
                let id2 = id.clone();
                let id3 = id.clone();
                view! {
                    <button
                        type="button"
                        role="radio"
                        class="ln-seg-opt"
                        aria-checked=move || (value.get() == id2).to_string()
                        aria-pressed=move || (value.get() == id3).to_string()
                        disabled=move || disabled.get()
                        on:click=move |_| if value.get_untracked() != id { on_change.run(id.clone()) }
                    >
                        {l}
                    </button>
                }
            }).collect_view()}
        </div>
    }
}

#[component]
pub fn MemberPage() -> impl IntoView {
    let s = session();
    let t = toasts();
    let params = use_params_map();
    let uid = Memo::new(move |_| params.read().get("id").and_then(|v| v.parse::<i64>().ok()));
    let bindings = RwSignal::new(Vec::<RoleBinding>::new());
    let loaded = RwSignal::new(false);
    let saving = RwSignal::new(None::<String>);

    Effect::new(move |_| {
        let Some(id) = uid.get() else { return };
        loaded.set(false);
        let projects: Vec<String> = s
            .projects
            .with(|p| p.iter().map(|x| x.slug.clone()).collect());
        leptos::task::spawn_local(async move {
            let mut out = vec![];
            for p in projects {
                if let Ok(pg) = api::get::<Page<RoleBinding>>(&format!(
                    "/projects/{}/role-bindings",
                    api::enc(&p)
                ))
                .await
                {
                    out.extend(pg.items.into_iter().filter(|b| b.user.id == id));
                }
            }
            bindings.set(out);
            if let Ok(m) = api::get::<Page<Member>>("/members?limit=500").await {
                s.members.set(m.items);
            }
            loaded.set(true);
        });
    });

    let member = Memo::new(move |_| {
        let id = uid.get()?;
        s.members.with(|ms| ms.iter().find(|m| m.id == id).cloned())
    });
    let can_manage = Memo::new(move |_| {
        let _ = s.perms.get();
        s.can_org("member.manage")
    });
    let is_self = Memo::new(move |_| uid.get().is_some() && uid.get() == s.user_id());
    let org_role = Memo::new(move |_| {
        member.with(|m| m.as_ref().map(|m| m.org_role.clone()).unwrap_or_default())
    });
    let org_admin = Memo::new(move |_| matches!(org_role.get().as_str(), "owner" | "admin"));

    // ── org role ──
    let org_locked = Memo::new(move |_| {
        !can_manage.get()
            || is_self.get()
            || saving.with(|k| k.as_deref() == Some("org"))
            || (org_role.get() == "owner" && s.org_role() != "owner")
    });
    let set_org_role = Callback::new(move |role: String| {
        let Some(m) = member.get_untracked() else {
            return;
        };
        saving.set(Some("org".into()));
        leptos::task::spawn_local(async move {
            let r = api::send::<Member>(
                Method::Patch,
                &format!("/members/{}", m.id),
                json!({"org_role": role}),
                Some(m.version),
            )
            .await;
            saving.set(None);
            match r {
                Ok((upd, _)) => {
                    t.info(format!(
                        "{} is now {} of the organisation.",
                        upd.name,
                        util::role_title(&upd.org_role)
                    ));
                    s.members.update(|ms| {
                        if let Some(x) = ms.iter_mut().find(|x| x.id == upd.id) {
                            *x = upd;
                        }
                    });
                }
                Err(e) => t.error(&e),
            }
        });
    });

    // ── bindings ──
    let role_of = move |project: &str, env: Option<&str>| -> Option<String> {
        bindings.with(|bs| {
            bs.iter()
                .find(|b| b.project == project && b.environment.as_deref() == env)
                .map(|b| b.role.clone())
        })
    };
    let set_binding = move |project: String, env: Option<String>, role: String| {
        let Some(m) = member.get_untracked() else {
            return;
        };
        let key = format!("{project}/{}", env.clone().unwrap_or_default());
        saving.set(Some(key));
        leptos::task::spawn_local(async move {
            let path = match &env {
                Some(e) => format!(
                    "/projects/{}/environments/{}/role-bindings/{}",
                    api::enc(&project),
                    api::enc(e),
                    m.id
                ),
                None => format!("/projects/{}/role-bindings/{}", api::enc(&project), m.id),
            };
            let r = if role == "inherit" {
                api::write(Method::Delete, &path, None, None).await
            } else {
                api::write(Method::Put, &path, Some(json!({"role": role})), None).await
            };
            saving.set(None);
            match r {
                Ok(_) => {
                    bindings.update(|bs| {
                        bs.retain(|b| !(b.project == project && b.environment == env));
                        if role != "inherit" {
                            bs.push(RoleBinding {
                                user: UserRef {
                                    id: m.id,
                                    email: m.email.clone(),
                                    name: m.name.clone(),
                                },
                                project: project.clone(),
                                environment: env.clone(),
                                role: role.clone(),
                                version: 1,
                            });
                        }
                    });
                    let scope = match &env {
                        Some(e) => format!("{project} / {e}"),
                        None => format!("all of {project}"),
                    };
                    t.info(if role == "inherit" {
                        format!("{}: {scope} binding removed.", m.name)
                    } else {
                        format!("{}: {} in {scope}.", m.name, util::role_title(&role))
                    });
                }
                Err(e) => t.error(&e),
            }
        });
    };

    let baseline = move || {
        if org_role.get() == "viewer" {
            Some("viewer".to_string())
        } else {
            None
        }
    };
    let effective_label = move |r: Option<String>| match r {
        Some(r) => util::role_title(&r),
        None => "No access".into(),
    };

    view! {
        <a class="ln-link vx-sm" href="/org/members">"← Members and roles"</a>
        {move || match member.get() {
            None => view! {
                <p class="vx-p ln-muted">{move || if loaded.get() { "No such member." } else { "Loading…" }}</p>
            }.into_any(),
            Some(m) => {
                let name = m.name.clone();
                view! {
                    <div class="vx-head">
                        <div class="vx-headtext">
                            <p class="ln-label">"Member"</p>
                            <h1 class="vx-h1">{name.clone()}</h1>
                            <p class="vx-p ln-muted">{m.email.clone().unwrap_or_default()}</p>
                        </div>
                        <div style="display: flex; gap: 8px; flex-wrap: wrap;">
                            <span class="vx-chip">{format!("2FA {}", if m.totp_enabled { "on" } else { "off" })}</span>
                            <span class="vx-chip">{format!("Last active {}", util::ago(m.last_login_at.as_deref()))}</span>
                            {m.disabled.then(|| view! { <span class="vx-chip">"Disabled"</span> })}
                        </div>
                    </div>
                }.into_any()
            }
        }}

        <Show when=move || member.with(Option::is_some)>
            <section class="vx-section">
                <div class="vx-head">
                    <h2 class="vx-h2">"Organisation role"</h2>
                </div>
                <div class="vx-sheet vx-acc">
                    <div class="vx-acc-row">
                        <div class="vx-acc-label">
                            <span style="font-weight: 600;">"Role"</span>
                            <span class="ln-muted vx-sm">{move || match org_role.get().as_str() {
                                "owner" => "Everything, including ownership. Change it with an ownership transfer.",
                                "admin" => "Admin in every project and environment, manages members and tokens.",
                                "viewer" => "Reads every project. Bindings below can give more.",
                                _ => "No access until a project or environment role is set below.",
                            }}</span>
                        </div>
                        {move || {
                            let mut opts = vec![("viewer".to_string(), "Viewer".to_string()), ("member".into(), "Member".into()), ("admin".into(), "Admin".into())];
                            if org_role.get() == "owner" { opts.push(("owner".into(), "Owner".into())); }
                            view! { <RoleSwitch label="Organisation role" options=opts value=org_role disabled=org_locked on_change=set_org_role/> }
                        }}
                    </div>
                    {move || is_self.get().then(|| view! { <p class="vx-acc-note ln-muted vx-sm">"You can't change your own role."</p> })}
                </div>
            </section>

            <section class="vx-section">
                <div class="vx-headtext">
                    <h2 class="vx-h2">"Project access"</h2>
                    <p class="vx-p ln-muted">"An environment role wins over the project role. \"Inherit\" uses the project role."</p>
                </div>
                {move || if !loaded.get() {
                    view! { <p class="vx-p ln-muted">"Loading roles…"</p> }.into_any()
                } else if org_admin.get() {
                    view! {
                        <div class="vx-sheet vx-acc"><p class="vx-acc-note">
                            {format!("{} is Admin in every project and environment as an org {}. To give access per environment, set the organisation role to Member or Viewer first.", member.with(|m| m.as_ref().map(|m| m.name.clone()).unwrap_or_default()), org_role.get())}
                        </p></div>
                    }.into_any()
                } else {
                    s.projects.get().into_iter().map(|p| {
                        let slug = p.slug.clone();
                        let slug_p = slug.clone();
                        let proj_value = Signal::derive(move || role_of(&slug_p, None).unwrap_or_else(|| "inherit".into()));
                        let mut proj_opts = vec![("inherit".to_string(), if org_role.get() == "viewer" { "Org (Viewer)".to_string() } else { "No access".to_string() })];
                        proj_opts.extend(PROJECT_ROLES.iter().map(|r| (r.to_string(), util::role_title(r))));
                        let key_p = format!("{slug}/");
                        let slug_c = slug.clone();
                        view! {
                            <div class="vx-sheet vx-acc" role="group" aria-label=format!("Access to {}", p.name)>
                                <div class="vx-acc-row vx-acc-head">
                                    <div class="vx-acc-label">
                                        <span style="font-weight: 700;">{p.name.clone()}</span>
                                        <span class="ln-muted vx-sm">"Project role · every environment"</span>
                                    </div>
                                    <RoleSwitch
                                        label=format!("Role in {}", p.name)
                                        options=proj_opts
                                        value=proj_value
                                        disabled=Signal::derive(move || !can_manage.get() || saving.with(|k| k.as_deref() == Some(key_p.as_str())))
                                        on_change=Callback::new(move |r: String| set_binding(slug_c.clone(), None, r))
                                    />
                                </div>
                                {p.environments.iter().map(|e| {
                                    let (sl, es) = (slug.clone(), e.slug.clone());
                                    let (sl2, es2) = (sl.clone(), es.clone());
                                    let value = Signal::derive(move || role_of(&sl2, Some(&es2)).unwrap_or_else(|| "inherit".into()));
                                    let (sl3, es3) = (sl.clone(), es.clone());
                                    let effective = move || {
                                        let r = role_of(&sl3, Some(&es3)).or_else(|| role_of(&sl3, None)).or_else(baseline);
                                        effective_label(r)
                                    };
                                    let mut opts = vec![("inherit".to_string(), "Inherit".to_string())];
                                    opts.extend(PROJECT_ROLES.iter().map(|r| (r.to_string(), util::role_title(r))));
                                    let key = format!("{sl}/{es}");
                                    view! {
                                        <div class="vx-acc-row">
                                            <div class="vx-acc-label">
                                                <span class="ln-mono">{e.slug.clone()}{e.protected.then_some(" · protected")}</span>
                                                <span class="ln-muted vx-sm">{move || format!("Effective: {}", effective())}</span>
                                            </div>
                                            <RoleSwitch
                                                label=format!("Role in {}", e.slug)
                                                options=opts
                                                value=value
                                                disabled=Signal::derive(move || !can_manage.get() || saving.with(|k| k.as_deref() == Some(key.as_str())))
                                                on_change=Callback::new(move |r: String| set_binding(sl.clone(), Some(es.clone()), r))
                                            />
                                        </div>
                                    }
                                }).collect_view()}
                            </div>
                        }
                    }).collect_view().into_any()
                }}
            </section>
        </Show>
    }
}
