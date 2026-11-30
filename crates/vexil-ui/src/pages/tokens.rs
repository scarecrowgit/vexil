//! API tokens and service accounts (boards "API tokens", "API tokens as Editor").

use crate::api::{self, Method, types::*};
use crate::ds::*;
use crate::state::{join_human, session, toasts};
use crate::util;
use leptos::prelude::*;
use serde_json::json;

#[component]
pub fn Tokens() -> impl IntoView {
    let s = session();
    let t = toasts();
    let tokens = RwSignal::new(Vec::<Token>::new());
    let accounts = RwSignal::new(Vec::<ServiceAccount>::new());
    let refresh = RwSignal::new(0u64);
    let flash = RwSignal::new((0i64, 0u64));

    let can_service = Memo::new(move |_| {
        let _ = s.perms.get();
        s.can_org("token.manage_service")
    });
    let name = RwSignal::new("report-agent".to_string());
    let kind = RwSignal::new(String::new());
    let owner = RwSignal::new(String::new());
    let new_account = RwSignal::new(String::new());
    let proj = RwSignal::new(String::new());
    let envsel = RwSignal::new("all".to_string());
    let access = RwSignal::new("write".to_string());
    let max_role = RwSignal::new("toggler".to_string());
    let expires = RwSignal::new("90".to_string());
    let making = RwSignal::new(false);
    let secret = RwSignal::new(None::<String>);

    Effect::new(move |_| {
        kind.set(if can_service.get() {
            "service".into()
        } else {
            "personal".into()
        })
    });
    Effect::new(move |_| {
        if proj.with(String::is_empty)
            && let Some(p) = s.projects.with(|p| p.first().map(|x| x.slug.clone()))
        {
            proj.set(p);
        }
    });
    Effect::new(move |_| {
        let _ = refresh.get();
        let svc = can_service.get();
        leptos::task::spawn_local(async move {
            if let Ok(pg) = api::get::<Page<Token>>(if svc {
                "/tokens?kind=service"
            } else {
                "/tokens"
            })
            .await
            {
                tokens.set(pg.items);
            }
            if svc && let Ok(pg) = api::get::<Page<ServiceAccount>>("/service-accounts").await {
                if owner.with_untracked(String::is_empty)
                    && let Some(a) = pg.items.first()
                {
                    owner.set(a.id.to_string());
                }
                accounts.set(pg.items);
            }
        });
    });

    // The cap preview: which of the chosen environments can the creator not write to?
    let chosen_envs = Memo::new(move |_| {
        let ps: Vec<Project> = s
            .projects
            .get()
            .into_iter()
            .filter(|p| proj.get() == "all" || p.slug == proj.get())
            .collect();
        let mode = envsel.get();
        ps.into_iter()
            .flat_map(|p| {
                let slug = p.slug.clone();
                p.environments
                    .into_iter()
                    .filter(|e| match mode.as_str() {
                        "nonprot" => !e.protected,
                        "prot" => e.protected,
                        _ => true,
                    })
                    .map(move |e| (slug.clone(), e.slug))
            })
            .collect::<Vec<_>>()
    });
    let capped = Memo::new(move |_| {
        let _ = s.perms.get();
        if access.get() != "write" {
            return (vec![], vec![]);
        }
        chosen_envs
            .get()
            .into_iter()
            .partition::<Vec<_>, _>(|(p, e)| s.can_env(p, e, "state.toggle"))
    });
    let cap_msg = Signal::derive(move || {
        let (ok, no) = capped.get();
        if no.is_empty() {
            return None;
        }
        let role = no
            .first()
            .map(|(p, e)| s.env_role(p, e))
            .unwrap_or_default();
        let noe: Vec<String> = no.iter().map(|x| x.1.clone()).collect();
        let oke: Vec<String> = ok.iter().map(|x| x.1.clone()).collect();
        Some(if oke.is_empty() {
            format!(
                "You're {} on {}, so this token can't write there. Choose Read only.",
                util::role_title(&role),
                join_human(&noe)
            )
        } else {
            format!(
                "You're {} on {}, so this token can't write there. It will write to {} only.",
                util::role_title(&role),
                join_human(&noe),
                join_human(&oke)
            )
        })
    });

    let create = move || {
        let (ok, no) = capped.get_untracked();
        let all_envs = envsel.get_untracked() == "all" && no.is_empty();
        let environments = if all_envs {
            serde_json::Value::Null
        } else {
            let list: Vec<(String, String)> = if access.get_untracked() == "write" {
                ok
            } else {
                chosen_envs.get_untracked()
            };
            json!(
                list.into_iter()
                    .map(|(p, e)| json!({"project": p, "environment": e}))
                    .collect::<Vec<_>>()
            )
        };
        let projects = if proj.get_untracked() == "all" {
            serde_json::Value::Null
        } else {
            json!([proj.get_untracked()])
        };
        let mut body = json!({
            "name": name.get_untracked(),
            "kind": kind.get_untracked(),
            "expires_at": util::iso_in_days(expires.get_untracked().parse().unwrap_or(90.0)),
            "scope": {"access": access.get_untracked(), "max_role": max_role.get_untracked(), "projects": projects, "environments": environments, "org": "none"},
        });
        let account_name = new_account.get_untracked();
        let svc = kind.get_untracked() == "service";
        making.set(true);
        leptos::task::spawn_local(async move {
            if svc {
                let mut owner_id = owner.get_untracked().parse::<i64>().ok();
                if !account_name.trim().is_empty() {
                    match api::send::<ServiceAccount>(
                        Method::Post,
                        "/service-accounts",
                        json!({"name": account_name.trim(), "org_role": "member"}),
                        None,
                    )
                    .await
                    {
                        Ok((a, _)) => owner_id = Some(a.id),
                        Err(e) => {
                            t.error(&e);
                            making.set(false);
                            return;
                        }
                    }
                }
                body["owner_user_id"] = json!(owner_id);
            }
            match api::send::<Token>(Method::Post, "/tokens", body, None).await {
                Ok((tok, _)) => {
                    secret.set(tok.secret.clone());
                    flash.update(|f| *f = (tok.id, f.1 + 1));
                    new_account.set(String::new());
                    refresh.update(|n| *n += 1);
                }
                Err(e) => t.error(&e),
            }
            making.set(false);
        });
    };
    let revoke = move |tok: Token| {
        leptos::task::spawn_local(async move {
            match api::write(Method::Delete, &format!("/tokens/{}", tok.id), None, None).await {
                Ok(_) => {
                    t.info(format!(
                        "{} revoked. Requests with it now get 401.",
                        tok.name
                    ));
                    flash.update(|f| *f = (tok.id, f.1 + 1));
                    refresh.update(|n| *n += 1);
                }
                Err(e) => t.error(&e),
            }
        });
    };

    let grid =
        "grid-template-columns: minmax(170px, 1.4fr) 1.3fr 76px 84px 104px 84px; min-width: 700px;";
    let project_opts = Signal::derive(move || {
        let mut v: Vec<(String, String)> = s
            .projects
            .get()
            .into_iter()
            .map(|p| (p.slug, p.name))
            .collect();
        if v.len() > 1 {
            v.push(("all".into(), "All projects".into()));
        }
        v
    });
    let account_opts = Signal::derive(move || {
        accounts
            .get()
            .into_iter()
            .map(|a| {
                (
                    a.id.to_string(),
                    format!("{} · {} tokens", a.name, a.tokens_count),
                )
            })
            .collect::<Vec<_>>()
    });

    view! {
        <div class="vx-col g8" style="max-width: 760px;">
            <p class="ln-label">"Organisation"</p>
            <h1 class="vx-h1">"API tokens"</h1>
            <p class="vx-p ln-muted">"One token per agent or job instead of a shared master key. Each token is scoped to projects and environments, read or write, expires, and shows when it was last used."</p>
        </div>
        <Show when=move || !can_service.get()>
            <div class="vx-sheet vx-reveal vx-sm" style="padding: 12px 16px; display: flex; gap: 12px; align-items: center; color: var(--ink-muted);">
                <Icon name="lock"/><span>"You see and create your own personal tokens. Service tokens for agents need an org Admin."</span>
            </div>
        </Show>
        <div class="vx-split" style="gap: 24px;">
            <div class="vx-sheet vx-scroll" role="table" aria-label="Tokens" style="flex: 999 1 640px; min-width: 0;">
                <div class="vx-tr" role="row" style=grid>
                    <div class="vx-th" role="columnheader">"Token"</div>
                    <div class="vx-th" role="columnheader">"Scope"</div>
                    <div class="vx-th" role="columnheader">"Access"</div>
                    <div class="vx-th" role="columnheader">"Expires"</div>
                    <div class="vx-th" role="columnheader">"Last used"</div>
                    <div class="vx-th" role="columnheader"></div>
                </div>
                <For each=move || tokens.get() key=|x| (x.id, x.revoked_at.clone()) let(tk)>
                    {
                        let id = tk.id;
                        let off = tk.revoked_at.is_some();
                        let scope = scope_text(&tk.scope);
                        let tk2 = tk.clone();
                        view! {
                            <div class=move || { let (f, n) = flash.get(); if f == id && n > 0 { if n % 2 == 1 { "vx-tr ln-flagrow is-flash" } else { "vx-tr ln-flagrow is-flash-alt" } } else { "vx-tr ln-flagrow" } } role="row" style=grid>
                                <div class="vx-td" role="cell" style="display: flex; flex-direction: column; gap: 2px;">
                                    <span class="ln-mono" style="font-weight: 600;">{tk.name.clone()}</span>
                                    <span class="ln-muted vx-sm">{format!("{} · {} · by {}", tk.kind, format_args!("vx_t_{}…", tk.prefix), tk.created_by.as_ref().map(|u| u.name.clone()).unwrap_or_default())}</span>
                                </div>
                                <div class="vx-td ln-mono vx-sm" role="cell">{scope}</div>
                                <div class="vx-td" role="cell"><span class="vx-chip" style=(tk.scope.access == "write").then_some("color: var(--ink); border-color: var(--rule-strong);")>{tk.scope.access.clone()}</span></div>
                                <div class="vx-td vx-sm" role="cell">{if off { "Revoked".to_string() } else { tk.expires_at.as_deref().map(util::short_time).map(|x| x.rsplit_once(' ').map(|y| y.0.to_string()).unwrap_or(x)).unwrap_or_else(|| "Never".into()) }}</div>
                                <div class="vx-td" role="cell">
                                    <span class=if off { "ln-badge ln-badge-error" } else { "ln-badge ln-badge-archived" }><span class="ln-badge-dot"></span><span style="color: var(--ink);">{util::ago(tk.last_used_at.as_deref())}</span></span>
                                </div>
                                <div class="vx-td" role="cell" style="text-align: right;">
                                    {(!off).then(|| view! { <Button small=true variant="ghost" on_click=Callback::new(move |_| revoke(tk2.clone()))>"Revoke"</Button> })}
                                </div>
                            </div>
                        }
                    }
                </For>
                <Show when=move || tokens.with(Vec::is_empty)>
                    <div class="vx-empty">"No tokens yet."</div>
                </Show>
            </div>
            <form class="vx-sheet" style="flex: 1 1 340px; padding: 24px; display: flex; flex-direction: column; gap: 16px;" on:submit=move |ev| { ev.prevent_default(); create(); }>
                <h2 class="vx-h3">"New token"</h2>
                <TextField label="Name" mono=true value=name helper="Shown in the audit log as the actor."/>
                <Show when=move || can_service.get()>
                    <SegmentedControl label="Token type" options=vec![("service", "Service"), ("personal", "Personal")] value=kind/>
                </Show>
                <Show when=move || kind.get() == "service">
                    <Select label="Service account (one per agent)" value=owner options=account_opts/>
                    <TextField label="…or a new service account" mono=true value=new_account placeholder="flag-janitor"/>
                </Show>
                <Select label="Project" value=proj options=project_opts/>
                <Select label="Environments" value=envsel options=vec![("all".to_string(), "All environments".to_string()), ("nonprot".into(), "Not protected only".into()), ("prot".into(), "Protected only".into())]/>
                <div class="ln-field">
                    <span class="ln-field-label">"Access"</span>
                    <SegmentedControl label="Access" options=vec![("read", "Read only"), ("write", "Read and write")] value=access/>
                    {move || cap_msg.get().map(|m| view! { <span class="ln-field-error" role="alert">{m}</span> })}
                </div>
                <Select label="Role ceiling" value=max_role options=vec![("viewer".to_string(), "Viewer".to_string()), ("toggler".into(), "Toggler".into()), ("editor".into(), "Editor".into()), ("admin".into(), "Admin".into())]/>
                <Select label="Expires" value=expires options=vec![("90".to_string(), "In 90 days".to_string()), ("30".into(), "In 30 days".into()), ("365".into(), "In 1 year".into())]/>
                <Button variant="primary" submit=true loading=making disabled=Signal::derive(move || name.with(|n| n.trim().is_empty()) || capped.with(|(ok, no)| ok.is_empty() && !no.is_empty()))>"Create token"</Button>
                {move || secret.get().map(|sec| view! {
                    <div class="vx-enter vx-flash" style="display: flex; flex-direction: column; gap: 8px;">
                        <span class="ln-field-label">"Copy it now: it won't be shown again"</span>
                        <CodeSnippet copy=true code=sec/>
                    </div>
                })}
            </form>
        </div>
    }
}

fn scope_text(sc: &TokenScope) -> String {
    let projects = sc
        .projects
        .as_ref()
        .map(|p| p.join(", "))
        .unwrap_or_else(|| "all projects".into());
    let envs = sc
        .environments
        .as_ref()
        .map(|e| {
            e.iter()
                .map(|x| x.environment.clone())
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_else(|| "all envs".into());
    format!("{projects} · {envs} · ≤ {}", sc.max_role)
}
