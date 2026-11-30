//! Audit log (board "Audit log"). Project scope at /p/:project/audit, org scope at /org/audit.

use crate::api::{self, Method, types::*};
use crate::ds::*;
use crate::pages::flag_page::{describe, diff_lines};
use crate::state::{session, toasts};
use crate::util;
use leptos::prelude::*;
use leptos_router::hooks::{use_params_map, use_query_map};

#[component]
pub fn AuditLog() -> impl IntoView {
    let params = use_params_map();
    let project = Memo::new(move |_| params.read().get("project"));
    let query = use_query_map();
    let s = session();
    let t = toasts();

    let actor = RwSignal::new("all".to_string());
    let feature = RwSignal::new(
        query
            .with_untracked(|q| q.get("feature"))
            .unwrap_or_default(),
    );
    let env = RwSignal::new(String::new());
    let period = RwSignal::new("7d".to_string());
    let items = RwSignal::new(Vec::<AuditEvent>::new());
    let cursor = RwSignal::new(None::<String>);
    let open = RwSignal::new(None::<i64>);
    let loading = RwSignal::new(false);
    let refresh = RwSignal::new(0u64);

    let build = move |cur: Option<String>| {
        let mut q = vec!["limit=50".to_string()];
        if let Some(p) = project.get_untracked() {
            q.push(format!("project={}", api::enc(&p)));
        }
        match actor.get_untracked().as_str() {
            "people" => q.push("actor_kind=user".into()),
            "tokens" => q.push("actor_kind=token".into()),
            _ => {}
        }
        let f = feature.get_untracked();
        if !f.trim().is_empty() {
            q.push(format!("feature={}", api::enc(f.trim())));
        }
        let e = env.get_untracked();
        if !e.is_empty() {
            q.push(format!("environment={}", api::enc(&e)));
        }
        let days = match period.get_untracked().as_str() {
            "24h" => Some(1.0),
            "7d" => Some(7.0),
            "30d" => Some(30.0),
            _ => None,
        };
        if let Some(d) = days {
            q.push(format!("from={}", api::enc(&util::iso_in_days(-d))));
        }
        if let Some(c) = cur {
            q.push(format!("cursor={}", api::enc(&c)));
        }
        format!("/audit?{}", q.join("&"))
    };
    Effect::new(move |_| {
        let _ = (
            actor.get(),
            feature.get(),
            env.get(),
            period.get(),
            project.get(),
            refresh.get(),
            t.reverted.get(),
        );
        let url = build(None);
        loading.set(true);
        leptos::task::spawn_local(async move {
            match api::get::<Page<AuditEvent>>(&url).await {
                Ok(p) => {
                    items.set(p.items);
                    cursor.set(p.next_cursor);
                }
                Err(e) => t.error(&e),
            }
            loading.set(false);
        });
    });
    let load_older = Callback::new(move |_| {
        let url = build(cursor.get_untracked());
        leptos::task::spawn_local(async move {
            if let Ok(p) = api::get::<Page<AuditEvent>>(&url).await {
                items.update(|v| v.extend(p.items));
                cursor.set(p.next_cursor);
            }
        });
    });
    let export = Callback::new(move |_| {
        let nd: String = items.with_untracked(|v| {
            v.iter()
                .map(|e| serde_json::to_string(e).unwrap_or_default() + "\n")
                .collect()
        });
        download("vexil-audit.ndjson", &nd);
    });

    let protected_envs = Memo::new(move |_| {
        s.projects.with(|ps| {
            ps.iter()
                .flat_map(|p| {
                    p.environments
                        .iter()
                        .filter(|e| e.protected)
                        .map(|e| e.slug.clone())
                })
                .collect::<Vec<_>>()
        })
    });
    let stats = Memo::new(move |_| {
        items.with(|v| {
            let ui = v.iter().filter(|e| e.actor.kind == "user").count();
            let tok = v.iter().filter(|e| e.actor.kind == "token").count();
            let prot = v
                .iter()
                .filter(|e| {
                    e.object
                        .environment
                        .as_ref()
                        .is_some_and(|x| protected_envs.with(|p| p.contains(x)))
                })
                .count();
            (v.len(), ui, tok, prot)
        })
    });
    let env_opts = Signal::derive(move || {
        let mut v = vec![(String::new(), "Any".to_string())];
        let ps = s.projects.get();
        for p in ps
            .iter()
            .filter(|p| project.get().is_none_or(|x| x == p.slug))
        {
            for e in &p.environments {
                if !v.iter().any(|x| x.0 == e.slug) {
                    v.push((e.slug.clone(), e.slug.clone()));
                }
            }
        }
        v
    });
    let revert = move |ev: AuditEvent| {
        leptos::task::spawn_local(async move {
            match api::write(
                Method::Post,
                &format!("/audit/{}/revert", ev.id),
                Some(serde_json::json!({"comment": format!("Revert of #{}", ev.id)})),
                None,
            )
            .await
            {
                Ok(r) => {
                    t.undoable(format!("Reverted #{}", ev.id), r.audit_group);
                    refresh.update(|n| *n += 1);
                }
                Err(e) => t.error(&e),
            }
        });
    };

    view! {
        <div class="vx-head">
            <div class="vx-headtext">
                <p class="ln-label">{move || match project.get() { Some(p) => format!("Project · {}", s.project(&p).map(|x| x.name).unwrap_or(p)), None => "Organisation".into() }}</p>
                <h1 class="vx-h1">"Audit log"</h1>
                <p class="vx-p ln-muted">"Every change from the UI and the Admin API, with the actor and the diff. Entries can't be edited or deleted."</p>
            </div>
            <Button on_click=export>"Export JSON"</Button>
        </div>
        <div style="display: grid; grid-template-columns: repeat(auto-fit, minmax(180px, 1fr)); gap: 1px; background: var(--rule); border: 1px solid var(--rule);">
            {[("Entries", 0usize), ("From the UI", 1), ("From API tokens", 2), ("In protected envs", 3)].into_iter().map(|(l, i)| view! {
                <div style="background: var(--surface); padding: 16px;">
                    <p class="ln-label">{l}</p>
                    <p class="vx-p" style="font: 700 28px/34px var(--font-sans);">{move || { let s = stats.get(); [s.0, s.1, s.2, s.3][i].to_string() }}</p>
                </div>
            }).collect_view()}
        </div>
        <div class="vx-filters">
            <div style="flex: 0 1 200px;">
                <Select label="Actor" value=actor options=vec![("all".to_string(), "Anyone".to_string()), ("people".into(), "People".into()), ("tokens".into(), "API tokens".into())]/>
            </div>
            <div style="flex: 0 1 240px;"><TextField label="Feature" mono=true value=feature placeholder="notification_"/></div>
            <div style="flex: 0 1 160px;"><Select label="Environment" value=env options=env_opts/></div>
            <div style="width: 320px; max-width: 100%;">
                <SegmentedControl label="Period" options=vec![("24h", "24 h"), ("7d", "7 days"), ("30d", "30 days"), ("all", "All")] value=period/>
            </div>
        </div>
        <div class="vx-sheet" role="list" aria-label="Audit entries" aria-busy=move || loading.get().to_string()>
            <For each=move || items.get() key=|e| e.id let(e)>
                {
                    let id = e.id;
                    let is_open = Memo::new(move |_| open.get() == Some(id));
                    let env_txt = e.object.environment.clone().unwrap_or_else(|| "—".into());
                    let prot = e.object.environment.as_ref().is_some_and(|x| protected_envs.with_untracked(|p| p.contains(x)));
                    let obj = e.object.feature.clone().or(e.object.segment.clone()).or(e.object.name.clone()).unwrap_or_else(|| e.object.kind.clone());
                    let (minus, plus) = diff_lines(&e);
                    let mut meta = vec![];
                    if let Some(c) = &e.comment { meta.push(format!("Comment: {c}")); }
                    if e.actor.kind == "token" { meta.push(format!("Token {}", e.actor.name)); }
                    if let Some(ip) = &e.ip { meta.push(format!("IP {ip}")); }
                    if let Some(ua) = &e.user_agent { meta.push(ua.clone()); }
                    if let Some(g) = &e.group_id { meta.push(format!("group {g}")); }
                    if let Some(r) = e.revert_of { meta.push(format!("reverts #{r}")); }
                    let ev = e.clone();
                    let can_revert = e.action.starts_with("feature_state.") || e.action.starts_with("feature.archive") || e.action.starts_with("identity_override.create");
                    view! {
                        <div role="listitem" style="border-bottom: 1px solid var(--rule);">
                            <button type="button" class="vx-rowbtn" aria-expanded=move || is_open.get().to_string() on:click=move |_| open.update(|o| *o = if *o == Some(id) { None } else { Some(id) })>
                                <div style="display: grid; grid-template-columns: 120px minmax(180px, 1.2fr) minmax(220px, 2fr) 120px 24px; gap: 16px; align-items: center; padding: 14px 16px; width: 100%; box-sizing: border-box;">
                                    <span class="ln-mono ln-muted vx-sm">{util::short_time(&e.at)}</span>
                                    <span style="display: flex; gap: 8px; align-items: center; min-width: 0;">
                                        <Avatar name=e.actor.name.clone()/>
                                        <span style="font-weight: 600; overflow: hidden; text-overflow: ellipsis; white-space: nowrap;">{e.actor.name.clone()}</span>
                                        <span class="vx-chip">{if e.actor.kind == "token" { "API token" } else if e.actor.kind == "user" { "UI" } else { "system" }}</span>
                                    </span>
                                    <span style="min-width: 0;">{describe(&e).split(" in ").next().unwrap_or_default().to_string()}" "<span class="ln-mono">{obj}</span></span>
                                    <span class="ln-mono vx-sm" style=if prot { "color: var(--ink); box-shadow: inset 0 -2px 0 var(--signal); justify-self: start;" } else { "color: var(--ink-muted); justify-self: start;" }>{env_txt}</span>
                                    <span style=move || format!("color: var(--ink-muted); transition: transform var(--duration-base) var(--ease-standard);{}", if is_open.get() { " transform: rotate(90deg);" } else { "" })><Icon name="chevron"/></span>
                                </div>
                            </button>
                            <Show when=move || is_open.get()>
                                <div class="vx-reveal" style="padding: 0 16px 16px 152px; display: flex; flex-direction: column; gap: 8px;">
                                    <pre class="vx-code vx-pre-wrap"><span class="vx-del">{minus.clone()}</span>"\n"<span class="vx-add">{plus.clone()}</span></pre>
                                    <p class="vx-p ln-muted vx-sm">{meta.join(" · ")}</p>
                                    {can_revert.then(|| { let ev = ev.clone(); view! { <div><Button small=true on_click=Callback::new(move |_| revert(ev.clone()))>"Revert"</Button></div> } })}
                                </div>
                            </Show>
                        </div>
                    }
                }
            </For>
            <Show when=move || items.with(Vec::is_empty) && !loading.get()>
                <div class="vx-empty">"No entries for these filters."</div>
            </Show>
            <div style="padding: 12px 16px; display: flex; justify-content: space-between; align-items: center;">
                <span class="ln-muted">{move || format!("Showing {}", items.with(Vec::len))}</span>
                <Button small=true disabled=Signal::derive(move || cursor.with(Option::is_none)) on_click=load_older>"Load older"</Button>
            </div>
        </div>
    }
}

pub fn download(name: &str, text: &str) {
    use wasm_bindgen::JsCast;
    let parts = js_sys::Array::of1(&text.into());
    let opts = web_sys::BlobPropertyBag::new();
    opts.set_type("application/x-ndjson");
    let Ok(blob) = web_sys::Blob::new_with_str_sequence_and_options(&parts, &opts) else {
        return;
    };
    let Ok(url) = web_sys::Url::create_object_url_with_blob(&blob) else {
        return;
    };
    if let Some(a) = util::window()
        .document()
        .and_then(|d| d.create_element("a").ok())
        .and_then(|e| e.dyn_into::<web_sys::HtmlAnchorElement>().ok())
    {
        a.set_href(&url);
        a.set_download(name);
        a.click();
    }
    let _ = web_sys::Url::revoke_object_url(&url);
}
