//! Environments and keys (boards "Environments and keys", "Environments as Viewer").

use super::project_param;
use crate::api::{self, Method, types::*};
use crate::ds::*;
use crate::state::{session, toasts};
use crate::util;
use leptos::prelude::*;
use serde_json::json;
use std::collections::BTreeMap;

#[component]
pub fn Environments() -> impl IntoView {
    let project = project_param();
    let s = session();
    let t = toasts();
    let envs = RwSignal::new(Vec::<Environment>::new());
    let keys = RwSignal::new(BTreeMap::<String, EnvironmentKeys>::new());
    let flags_on = RwSignal::new(BTreeMap::<String, (usize, usize)>::new());
    let refresh = RwSignal::new(0u64);
    let cloning = RwSignal::new(false);
    let secret = RwSignal::new(None::<(String, String)>);
    let rotate_env = RwSignal::new(None::<String>);
    let grace = RwSignal::new("24".to_string());
    let loaded_at = RwSignal::new(util::now_ms());

    Effect::new(move |_| {
        let p = project.get();
        let _ = refresh.get();
        let _ = s.perms.get();
        leptos::task::spawn_local(async move {
            let Ok(pg) =
                api::get::<Page<Environment>>(&format!("/projects/{}/environments", api::enc(&p)))
                    .await
            else {
                return;
            };
            let mut k = BTreeMap::new();
            for e in &pg.items {
                if s.can_env(&p, &e.slug, "key.read_client")
                    && let Ok(x) = api::get::<EnvironmentKeys>(&format!(
                        "/projects/{}/environments/{}/keys",
                        api::enc(&p),
                        api::enc(&e.slug)
                    ))
                    .await
                {
                    k.insert(e.slug.clone(), x);
                }
            }
            if let Ok(m) = api::get::<Matrix>(&format!("/projects/{}/matrix", api::enc(&p))).await {
                let mut on = BTreeMap::new();
                for e in &m.environments {
                    let total = m
                        .features
                        .iter()
                        .filter(|f| f.cells.contains_key(&e.slug))
                        .count();
                    let n = m
                        .features
                        .iter()
                        .filter(|f| f.cells.get(&e.slug).is_some_and(|c| c.enabled))
                        .count();
                    on.insert(e.slug.clone(), (n, total));
                }
                flags_on.set(on);
            }
            keys.set(k);
            loaded_at.set(util::now_ms());
            envs.set(pg.items);
        });
    });

    let is_admin = Memo::new(move |_| {
        let _ = s.perms.get();
        let r = s.project_role(&project.get());
        r == "owner" || r == "admin"
    });
    let can_client = Memo::new(move |_| {
        let _ = s.perms.get();
        let p = project.get();
        envs.with(|es| es.iter().any(|e| s.can_env(&p, &e.slug, "key.read_client")))
    });
    let notice = Memo::new(move |_| {
        if is_admin.get() {
            None
        } else if can_client.get() {
            Some(format!(
                "{}: you can copy client keys. Server keys, protection and cloning need Admin.",
                util::role_title(&s.project_role(&project.get()))
            ))
        } else {
            Some("Viewer: keys are hidden. Ask a project Admin if you need one.".to_string())
        }
    });

    let patch_env = move |slug: String, body: serde_json::Value, msg: String| {
        let p = project.get_untracked();
        let v = envs.with_untracked(|es| es.iter().find(|e| e.slug == slug).map(|e| e.version));
        leptos::task::spawn_local(async move {
            match api::write(
                Method::Patch,
                &format!(
                    "/projects/{}/environments/{}",
                    api::enc(&p),
                    api::enc(&slug)
                ),
                Some(body),
                v,
            )
            .await
            {
                Ok(r) => {
                    t.undoable(msg, r.audit_group);
                    refresh.update(|n| *n += 1);
                    s.reload_context().await;
                }
                Err(e) => t.error(&e),
            }
        });
    };
    let clone = Callback::new(move |_| {
        let p = project.get_untracked();
        let src = envs
            .with_untracked(|es| {
                es.iter()
                    .find(|e| e.protected)
                    .or(es.first())
                    .map(|e| e.slug.clone())
            })
            .unwrap_or_default();
        cloning.set(true);
        leptos::task::spawn_local(async move {
            let slug = format!("{src}-rehearsal");
            match api::write(
                Method::Post,
                &format!(
                    "/projects/{}/environments/{}/clone",
                    api::enc(&p),
                    api::enc(&src)
                ),
                Some(json!({"slug": slug, "name": format!("Copy of {src}")})),
                None,
            )
            .await
            {
                Ok(_) => {
                    t.info(format!(
                        "{src} cloned to {slug}. It is not protected and has its own client key."
                    ));
                    refresh.update(|n| *n += 1);
                    s.reload_context().await;
                }
                Err(e) => t.error(&e),
            }
            cloning.set(false);
        });
    });
    let rotate_server = move |slug: String| {
        let p = project.get_untracked();
        leptos::task::spawn_local(async move {
            match api::send::<EnvironmentKeys>(
                Method::Post,
                &format!(
                    "/projects/{}/environments/{}/keys/server/rotate",
                    api::enc(&p),
                    api::enc(&slug)
                ),
                json!({}),
                None,
            )
            .await
            {
                Ok((k, _)) => {
                    secret.set(k.server_key_secret.map(|sk| (slug, sk)));
                    refresh.update(|n| *n += 1);
                }
                Err(e) => t.error(&e),
            }
        });
    };
    let do_rotate_client = Callback::new(move |_| {
        let p = project.get_untracked();
        let Some(slug) = rotate_env.get_untracked() else {
            return;
        };
        let hours: f64 = grace.get_untracked().parse().unwrap_or(24.0);
        leptos::task::spawn_local(async move {
            match api::write(
                Method::Post,
                &format!(
                    "/projects/{}/environments/{}/keys/client/rotate",
                    api::enc(&p),
                    api::enc(&slug)
                ),
                Some(json!({"grace_hours": hours})),
                None,
            )
            .await
            {
                Ok(_) => {
                    rotate_env.set(None);
                    t.info(format!(
                        "New client key for {slug}. The previous key works for {hours} more hours."
                    ));
                    refresh.update(|n| *n += 1);
                }
                Err(e) => t.error(&e),
            }
        });
    });
    let expire_previous = move |slug: String| {
        let p = project.get_untracked();
        leptos::task::spawn_local(async move {
            match api::write(
                Method::Delete,
                &format!(
                    "/projects/{}/environments/{}/keys/client/previous",
                    api::enc(&p),
                    api::enc(&slug)
                ),
                None,
                None,
            )
            .await
            {
                Ok(_) => {
                    t.info(format!("Previous client key of {slug} expired."));
                    refresh.update(|n| *n += 1);
                }
                Err(e) => t.error(&e),
            }
        });
    };

    let grid = "grid-template-columns: minmax(180px, 1.3fr) 110px minmax(220px, 1.6fr) minmax(200px, 1.4fr) 90px 140px; min-width: 1000px;";
    // The runtime may live on another host than the admin: prefer the configured public URL.
    let runtime = move || {
        let api = keys
            .with(|k| k.values().find_map(|x| x.runtime_url.clone()))
            .unwrap_or_else(|| {
                format!(
                    "{}/api/v1/",
                    util::window().location().origin().unwrap_or_default()
                )
            });
        format!("FLAGSMITH_API_URL={api}\nX-Environment-Key: <client key>")
    };

    view! {
        <div class="vx-head">
            <div class="vx-headtext">
                <p class="ln-label">{move || format!("Project · {}", s.project(&project.get()).map(|p| p.name).unwrap_or_default())}</p>
                <h1 class="vx-h1">"Environments"</h1>
                <p class="vx-p ln-muted">"Client keys were migrated from Flagsmith unchanged, so the values in your secret store don't change. A client key only reads flags: it never opens the Admin API."</p>
            </div>
            <Show when=move || is_admin.get()>
                <Button variant="primary" loading=cloning on_click=clone>"Clone prod"</Button>
            </Show>
        </div>
        {move || notice.get().map(|n| view! {
            <div class="vx-sheet vx-reveal vx-sm" style="padding: 12px 16px; display: flex; gap: 12px; align-items: center; color: var(--ink-muted);"><Icon name="lock"/><span>{n}</span></div>
        })}
        <div class="vx-sheet vx-scroll" role="table" aria-label="Environments">
            <div class="vx-tr" role="row" style=grid>
                <div class="vx-th" role="columnheader">"Environment"</div>
                <div class="vx-th" role="columnheader">"Protected"</div>
                <div class="vx-th" role="columnheader">"Client key"</div>
                <div class="vx-th" role="columnheader">"Server key"</div>
                <div class="vx-th" role="columnheader">"Flags on"</div>
                <div class="vx-th" role="columnheader">"Snapshot"</div>
            </div>
            <For each=move || envs.get() key=|e| (e.slug.clone(), e.version, e.revision) let(e)>
                {
                    let slug = e.slug.clone();
                    let k = keys.with_untracked(|k| k.get(&slug).cloned());
                    let (s1, s2, s3, s4) = (slug.clone(), slug.clone(), slug.clone(), slug.clone());
                    let prot = e.protected;
                    let on = flags_on.with_untracked(|m| m.get(&slug).copied()).map(|(a, b)| format!("{a} / {b}")).unwrap_or_default();
                    view! {
                        <div class=if slug.ends_with("-rehearsal") { "vx-tr ln-flagrow is-flash vx-reveal" } else { "vx-tr ln-flagrow" } role="row" style=grid>
                            <div class="vx-td" role="cell" style="display: flex; flex-direction: column; gap: 2px;">
                                <span class="ln-mono" style="font-weight: 600;">{slug.clone()}</span>
                                <span class="ln-muted vx-sm">{e.name.clone()}</span>
                            </div>
                            <div class="vx-td" role="cell">
                                <Switch checked=prot disabled=Signal::derive(move || !is_admin.get()) label=format!("Protect {slug}")
                                    on_change=Callback::new(move |v: bool| patch_env(s1.clone(), json!({"protected": v}), format!("{} is {} protected", s1, if v { "now" } else { "no longer" })))/>
                            </div>
                            <div class="vx-td" role="cell" style="display: flex; flex-direction: column; gap: 4px;">
                                {match k.as_ref().and_then(|k| k.client_key.clone()) {
                                    Some(ck) => {
                                        let shown = mask(&ck);
                                        let ck2 = ck.clone();
                                        view! {
                                            <div style="display: flex; align-items: center; gap: 4px;">
                                                <span class="ln-mono vx-sm">{shown}</span>
                                                <button type="button" class="ln-btn ln-btn-ghost ln-btn-sm" on:click=move |_| { util::copy(&ck2); t.info("Client key copied."); }><span class="ln-btn-text">"Copy"</span></button>
                                                <Show when=move || is_admin.get()>
                                                    <button type="button" class="ln-btn ln-btn-ghost ln-btn-sm" on:click={let s = s2.clone(); move |_| rotate_env.set(Some(s.clone()))}><span class="ln-btn-text">"Rotate"</span></button>
                                                </Show>
                                            </div>
                                        }.into_any()
                                    }
                                    None => view! { <span class="ln-mono vx-sm ln-muted">"••••••••"</span> }.into_any(),
                                }}
                                {k.as_ref().and_then(|k| k.previous_client_key_expires_at.clone()).map(|exp| view! {
                                    <span class="vx-sm vx-warn">{format!("Previous key works until {}", util::short_time(&exp))}
                                        " "<button type="button" class="vx-tablebtn" style="text-decoration: underline;" on:click={let s = s3.clone(); move |_| expire_previous(s.clone())}>"Expire now"</button>
                                    </span>
                                })}
                            </div>
                            <div class="vx-td" role="cell" style="display: flex; align-items: center; gap: 6px; flex-wrap: wrap;">
                                {move || if is_admin.get() {
                                    let meta = k.as_ref().and_then(|k| k.server_key.clone());
                                    let s4 = s4.clone();
                                    view! {
                                        <span class="ln-mono vx-sm">{meta.as_ref().map(|m| format!("{}…", m.prefix)).unwrap_or_else(|| "—".into())}</span>
                                        <button type="button" class="ln-btn ln-btn-ghost ln-btn-sm" on:click=move |_| rotate_server(s4.clone())>
                                            <span class="ln-btn-text">{if meta.is_some() { "Rotate" } else { "Issue" }}</span>
                                        </button>
                                    }.into_any()
                                } else {
                                    view! { <span class="ln-mono vx-sm ln-muted">"••••••••••••"</span><span class="ln-muted vx-sm">"Needs Admin"</span> }.into_any()
                                }}
                            </div>
                            <div class="vx-td ln-mono vx-sm" role="cell">{on}</div>
                            <div class="vx-td" role="cell">
                                <span class="ln-badge ln-badge-live"><span class="ln-badge-dot"></span>
                                    <span style="color: var(--ink);">{format!("v{} · {} s", e.revision, ((util::now_ms() - loaded_at.get_untracked()) / 1000.0).max(1.0) as i64)}</span>
                                </span>
                            </div>
                        </div>
                    }
                }
            </For>
        </div>
        <div class="vx-split" style="gap: 16px;">
            <div class="vx-sheet" style="flex: 1 1 420px; padding: 24px; display: flex; flex-direction: column; gap: 12px;">
                <h2 class="vx-h3">"Runtime endpoint"</h2>
                <CodeSnippet copy=true code=Signal::derive(runtime)/>
                <p class="vx-p ln-muted vx-sm">"Changes reach every replica in under 5 seconds. If Postgres is down, the runtime keeps serving the last snapshot."</p>
            </div>
            <div class="vx-sheet" style="flex: 1 1 420px; padding: 24px; display: flex; flex-direction: column; gap: 12px;">
                <h2 class="vx-h3">"Protected environments"</h2>
                <p class="vx-p ln-muted vx-sm">"Changes ask for a comment and show a diff. Turn on 4-eyes approval to require a second Admin."</p>
                <For each={move || envs.get().into_iter().filter(|e| e.protected).collect::<Vec<_>>()} key=|e| (e.slug.clone(), e.approval_required) let(e)>
                    {
                        let slug = e.slug.clone();
                        view! {
                            <Switch checked=e.approval_required disabled=Signal::derive(move || !is_admin.get()) show_label=true
                                label=format!("Require a second Admin for {} changes", e.slug)
                                on_change=Callback::new(move |v: bool| patch_env(slug.clone(), json!({"approval_required": v}), format!("4-eyes approval {} for {}", if v { "on" } else { "off" }, slug)))/>
                        }
                    }
                </For>
            </div>
        </div>

        <Dialog open=Signal::derive(move || secret.with(Option::is_some)) eyebrow="Shown once" title=Signal::derive(move || secret.with(|s| s.as_ref().map(|s| format!("Server key for {}", s.0)).unwrap_or_default())) on_close=Callback::new(move |_| secret.set(None))>
            <div class="vx-col g16">
                <p class="vx-p">"Copy it now: it won't be shown again. Vexil stores only its hash."</p>
                <CodeSnippet copy=true code=Signal::derive(move || secret.with(|s| s.as_ref().map(|s| s.1.clone()).unwrap_or_default()))/>
                <div class="ln-dialog-actions"><Button variant="primary" on_click=Callback::new(move |_| secret.set(None))>"I saved it"</Button></div>
            </div>
        </Dialog>
        <Dialog open=Signal::derive(move || rotate_env.with(Option::is_some)) eyebrow="Client key" title=Signal::derive(move || format!("Rotate the client key of {}?", rotate_env.get().unwrap_or_default())) on_close=Callback::new(move |_| rotate_env.set(None))>
            <div class="vx-col g16">
                <p class="vx-p">"Consumers keep working with the previous key during the grace period. Update the key in your secret store, then let the old one expire."</p>
                <Select label="Previous key keeps working for" value=grace options=vec![("1".to_string(), "1 hour".to_string()), ("24".into(), "24 hours".into()), ("168".into(), "7 days".into())]/>
                <div class="ln-dialog-actions">
                    <Button on_click=Callback::new(move |_| rotate_env.set(None))>"Cancel"</Button>
                    <Button variant="primary" on_click=do_rotate_client>"Rotate key"</Button>
                </div>
            </div>
        </Dialog>
    }
}

fn mask(k: &str) -> String {
    let n = k.chars().count();
    if n <= 10 {
        return k.to_string();
    }
    let head: String = k.chars().take(4).collect();
    let tail: String = k.chars().skip(n - 4).collect();
    format!("{head}…{tail}")
}
