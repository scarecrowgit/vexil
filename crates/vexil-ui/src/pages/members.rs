//! Members and roles (board "Members and roles").

use crate::api::{self, Method, types::*};
use crate::ds::*;
use crate::state::{session, toasts};
use crate::util;
use leptos::prelude::*;
use serde_json::json;
use std::collections::BTreeMap;

const ROLES: [&str; 4] = ["admin", "editor", "toggler", "viewer"];

/// The compressed roles × actions matrix from 06-rbac-security.md.
const CAN: [(&str, &str); 9] = [
    (
        "View flags, values and history",
        "admin editor toggler viewer",
    ),
    (
        "Turn flags on and off, change values",
        "admin editor toggler",
    ),
    ("Set identity overrides", "admin editor toggler"),
    ("Create, edit and archive flags", "admin editor"),
    ("Edit segments and segment overrides", "admin editor"),
    ("See client keys", "admin editor toggler"),
    ("Issue and rotate server keys", "admin"),
    ("Create, clone and protect environments", "admin"),
    ("Approve changes in protected environments", "admin"),
];

#[component]
pub fn Members() -> impl IntoView {
    let s = session();
    let t = toasts();
    let tab = RwSignal::new("people".to_string());
    let bindings = RwSignal::new(BTreeMap::<String, Vec<RoleBinding>>::new());
    let org = RwSignal::new(None::<OrgSettings>);
    let highlight = RwSignal::new("editor".to_string());
    let refresh = RwSignal::new(0u64);

    let invite_open = RwSignal::new(false);
    let inv_email = RwSignal::new(String::new());
    let inv_role = RwSignal::new("member".to_string());
    let inv_ttl = RwSignal::new("48".to_string());
    let inv_url = RwSignal::new(None::<String>);
    let inv_busy = RwSignal::new(false);

    Effect::new(move |_| {
        let _ = refresh.get();
        let projects: Vec<String> = s
            .projects
            .with(|p| p.iter().map(|x| x.slug.clone()).collect());
        leptos::task::spawn_local(async move {
            if let Ok(o) = api::get::<OrgSettings>("/org").await {
                org.set(Some(o));
            }
            let mut out = BTreeMap::new();
            for p in projects {
                if let Ok(pg) = api::get::<Page<RoleBinding>>(&format!(
                    "/projects/{}/role-bindings",
                    api::enc(&p)
                ))
                .await
                {
                    out.insert(p, pg.items);
                }
            }
            bindings.set(out);
            if let Ok(m) = api::get::<Page<Member>>("/members?limit=500").await {
                s.members.set(m.items);
            }
        });
    });
    let can_manage = Memo::new(move |_| {
        let _ = s.perms.get();
        s.can_org("member.manage")
    });
    let can_org_manage = Memo::new(move |_| {
        let _ = s.perms.get();
        s.can_org("org.manage")
    });
    let humans = Memo::new(move |_| {
        s.members.with(|m| {
            m.iter()
                .filter(|m| m.kind == "human")
                .cloned()
                .collect::<Vec<_>>()
        })
    });
    let services = Memo::new(move |_| {
        s.members.with(|m| {
            m.iter()
                .filter(|m| m.kind == "service")
                .cloned()
                .collect::<Vec<_>>()
        })
    });
    let shown = Memo::new(move |_| {
        if tab.get() == "people" {
            humans.get()
        } else {
            services.get()
        }
    });
    let projects = Memo::new(move |_| s.projects.get());

    let summary = move |m: &Member, project: &str| -> String {
        if m.org_role == "owner" || m.org_role == "admin" {
            return "Admin everywhere".into();
        }
        let envs: Vec<Environment> = s
            .project(project)
            .map(|p| p.environments)
            .unwrap_or_default();
        let bs: Vec<RoleBinding> = bindings.with(|b| {
            b.get(project)
                .map(|v| v.iter().filter(|x| x.user.id == m.id).cloned().collect())
                .unwrap_or_default()
        });
        let proj_role = bs
            .iter()
            .find(|b| b.environment.is_none())
            .map(|b| b.role.clone());
        if bs.is_empty() {
            return if m.org_role == "viewer" {
                "Viewer".into()
            } else {
                "No access".into()
            };
        }
        let mut by_role: Vec<(String, Vec<String>)> = vec![];
        for e in &envs {
            let r = bs
                .iter()
                .find(|b| b.environment.as_deref() == Some(&e.slug))
                .map(|b| b.role.clone())
                .or(proj_role.clone())
                .unwrap_or_else(|| "none".into());
            match by_role.iter_mut().find(|x| x.0 == r) {
                Some(x) => x.1.push(e.slug.clone()),
                None => by_role.push((r, vec![e.slug.clone()])),
            }
        }
        if by_role.len() == 1 {
            return format!("{} everywhere", util::role_title(&by_role[0].0));
        }
        by_role
            .into_iter()
            .map(|(r, es)| format!("{} {}", util::role_title(&r), es.join("/")))
            .collect::<Vec<_>>()
            .join(" · ")
    };

    let set_2fa = Callback::new(move |v: bool| {
        let ver = org.with_untracked(|o| o.as_ref().map(|o| o.version));
        leptos::task::spawn_local(async move {
            match api::write(Method::Patch, "/org", Some(json!({"require_2fa": v})), ver).await {
                Ok(_) => {
                    t.info(if v {
                        "2FA is now required for every member."
                    } else {
                        "2FA is optional again."
                    });
                    refresh.update(|n| *n += 1);
                }
                Err(e) => t.error(&e),
            }
        });
    });
    let send_invite = Callback::new(move |_| {
        inv_busy.set(true);
        let body = json!({"email": inv_email.get_untracked(), "org_role": inv_role.get_untracked(), "ttl_hours": inv_ttl.get_untracked().parse::<i64>().unwrap_or(48)});
        leptos::task::spawn_local(async move {
            match api::send::<Invite>(Method::Post, "/invites", body, None).await {
                Ok((inv, _)) => inv_url
                    .set(Some(inv.url.unwrap_or_else(|| {
                        "(the server did not return a link)".into()
                    }))),
                Err(e) => t.error(&e),
            }
            inv_busy.set(false);
        });
    });

    let header = move || {
        let h = humans.get();
        let on = h.iter().filter(|m| m.totp_enabled).count();
        let req = org.with(|o| o.as_ref().is_some_and(|o| o.require_2fa));
        format!(
            "{} members · {} service accounts · no public sign-up · 2FA is {}: {on} of {} turned it on. Open a member to change their roles.",
            h.len(),
            services.with(Vec::len),
            if req { "required" } else { "optional" },
            h.len()
        )
    };
    let grid_cols = move || {
        format!(
            "grid-template-columns: minmax(220px, 2fr) 110px repeat({}, 1.5fr) 70px 120px; min-width: 900px;",
            projects.with(Vec::len).max(1)
        )
    };
    view! {
        <div class="vx-head">
            <div class="vx-headtext">
                <p class="ln-label">"Organisation"</p>
                <h1 class="vx-h1">"Members and roles"</h1>
                <p class="vx-p ln-muted">{header}</p>
            </div>
            <Show when=move || can_manage.get()>
                <Button variant="primary" on_click=Callback::new(move |_| { inv_url.set(None); inv_email.set(String::new()); invite_open.set(true); })>"Invite member"</Button>
            </Show>
        </div>
        <div class="vx-sheet" style="padding: 16px 24px; display: flex; flex-wrap: wrap; gap: 16px; align-items: center; justify-content: space-between;">
            <div style="display: flex; flex-direction: column; gap: 2px; max-width: 640px;">
                <span style="font-weight: 600;">"Two-factor authentication"</span>
                <span class="ln-muted">"Optional by default: each member turns it on in Account security. Require it if the admin is reachable from the internet."</span>
            </div>
            {move || {
                let req = org.with(|o| o.as_ref().is_some_and(|o| o.require_2fa));
                view! { <Switch checked=req disabled=Signal::derive(move || !can_org_manage.get()) show_label=true label="Require 2FA for every member" on_change=set_2fa/> }
            }}
        </div>
        <div style="width: 320px; max-width: 100%;">
            <SegmentedControl label="Members" options=vec![("people", "People"), ("service", "Service accounts")] value=tab/>
        </div>
        <div class="vx-sheet vx-scroll" role="table" aria-label="Members">
            <div class="vx-tr" role="row" style=grid_cols>
                <div class="vx-th" role="columnheader">"Member"</div>
                <div class="vx-th" role="columnheader">"Org role"</div>
                {move || projects.get().into_iter().map(|p| view! { <div class="vx-th" role="columnheader">{p.name}</div> }).collect_view()}
                <div class="vx-th" role="columnheader">"2FA"</div>
                <div class="vx-th" role="columnheader">"Last active"</div>
            </div>
            <For each=move || shown.get() key=|m| (m.id, m.org_role.clone(), m.totp_enabled) let(m)>
                {
                    let id = m.id;
                    let m2 = m.clone();
                    view! {
                        <div role="row" style="border-bottom: 1px solid var(--rule);">
                            <a class="vx-rowbtn" href=(m.kind == "human").then(|| format!("/org/members/{id}")) title=(m.kind == "human").then_some("Open roles and access")>
                                <div style=move || format!("display: grid; {} width: 100%; align-items: center;", grid_cols())>
                                    <div class="vx-td" style="display: flex; gap: 10px; align-items: center;">
                                        <Avatar name=m.name.clone()/>
                                        <span style="display: flex; flex-direction: column; min-width: 0;">
                                            <span style="font-weight: 600;">{m.name.clone()}</span>
                                            <span class="ln-muted vx-sm">{m.email.clone().unwrap_or_else(|| "service account · no sign-in".into())}</span>
                                        </span>
                                    </div>
                                    <div class="vx-td"><span class="vx-chip" style=(m.org_role == "owner" || m.org_role == "admin").then_some("color: var(--ink); border-color: var(--rule-strong);")>{util::role_title(&m.org_role)}</span></div>
                                    {move || projects.get().into_iter().map(|p| { let txt = summary(&m2, &p.slug); view! { <div class="vx-td vx-sm">{txt}</div> } }).collect_view()}
                                    <div class="vx-td ln-mono vx-sm">{if m.kind == "service" { "—" } else if m.totp_enabled { "On" } else { "Off" }}</div>
                                    <div class="vx-td ln-muted vx-sm">{util::ago(m.last_login_at.as_deref())}</div>
                                </div>
                            </a>
                        </div>
                    }
                }
            </For>
        </div>

        <section class="vx-section">
            <div class="vx-head">
                <h2 class="vx-h2">"What each role can do"</h2>
                <div style="width: 360px; max-width: 100%;">
                    <SegmentedControl label="Highlight role" options=vec![("admin", "Admin"), ("editor", "Editor"), ("toggler", "Toggler"), ("viewer", "Viewer")] value=highlight/>
                </div>
            </div>
            <div class="vx-sheet vx-scroll" role="table" aria-label="Permission matrix">
                <div class="vx-tr" role="row" style="grid-template-columns: minmax(280px, 2fr) repeat(4, minmax(110px, 1fr)); min-width: 720px;">
                    <div class="vx-th" role="columnheader">"Action"</div>
                    {ROLES.into_iter().map(|r| view! {
                        <div class="vx-th" role="columnheader" style=move || hl(r == highlight.get())>{r}</div>
                    }).collect_view()}
                </div>
                {CAN.into_iter().map(|(label, who)| view! {
                    <div class="vx-tr" role="row" style="grid-template-columns: minmax(280px, 2fr) repeat(4, minmax(110px, 1fr)); min-width: 720px;">
                        <div class="vx-td" role="rowheader">{label}</div>
                        {ROLES.into_iter().map(|r| {
                            let yes = who.split(' ').any(|x| x == r);
                            view! {
                                <div class="vx-td" role="cell" style=move || hl(r == highlight.get())>
                                    {if yes {
                                        view! { <svg class="vx-icon" viewBox="0 0 24 24" role="img" aria-label="Allowed"><path d="M5 12l5 5 9-10"></path></svg> }.into_any()
                                    } else {
                                        view! { <span class="ln-muted" aria-label="Not allowed">"—"</span> }.into_any()
                                    }}
                                </div>
                            }
                        }).collect_view()}
                    </div>
                }).collect_view()}
            </div>
            <p class="vx-p ln-muted vx-sm">"API tokens inherit these rules and can never have more rights than the person who made them."</p>
        </section>

        <Dialog open=invite_open title="Invite member" on_close=Callback::new(move |_| invite_open.set(false))>
            <div class="vx-col g16">
                {move || match inv_url.get() {
                    Some(url) => view! {
                        <span class="ln-field-label">"Invite link · shown once"</span>
                        <CodeSnippet copy=true code=url/>
                        <p class="vx-p vx-sm">"Send it over a private channel. It works once and expires."</p>
                        <div class="ln-dialog-actions"><Button variant="primary" on_click=Callback::new(move |_| invite_open.set(false))>"Done"</Button></div>
                    }.into_any(),
                    None => view! {
                        <TextField label="Email" value=inv_email input_type="email" placeholder="name@example.com" helper="Leave empty for a single-use link anyone can open."/>
                        <Select label="Org role" value=inv_role options=Signal::derive(move || {
                            let mut v = vec![("member".to_string(), "Member".to_string()), ("viewer".into(), "Viewer".into())];
                            if s.org_role() == "owner" || s.org_role() == "admin" { v.push(("admin".into(), "Admin".into())); }
                            v
                        })/>
                        <Select label="Link expires" value=inv_ttl options=vec![("48".to_string(), "In 48 hours".to_string()), ("168".into(), "In 7 days".into())]/>
                        <div class="ln-dialog-actions">
                            <Button on_click=Callback::new(move |_| invite_open.set(false))>"Cancel"</Button>
                            <Button variant="primary" loading=inv_busy on_click=send_invite>"Create invite link"</Button>
                        </div>
                    }.into_any(),
                }}
            </div>
        </Dialog>
    }
}

fn hl(on: bool) -> &'static str {
    if on {
        "background: var(--surface-2); box-shadow: inset 0 0 0 1px var(--rule-strong); transition: background-color var(--duration-base) var(--ease-standard);"
    } else {
        "transition: background-color var(--duration-base) var(--ease-standard);"
    }
}
