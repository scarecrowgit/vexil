//! "What does this identity see?" (board "Evaluate identity").

use super::project_param;
use crate::api::{self, Method, types::*};
use crate::ds::*;
use crate::preview;
use crate::state::{session, toasts};
use crate::util;
use leptos::prelude::*;
use leptos_router::NavigateOptions;
use leptos_router::hooks::{use_navigate, use_query_map};
use serde_json::{Value, json};

#[component]
pub fn EvaluateIdentity() -> impl IntoView {
    let project = project_param();
    let query = use_query_map();
    let navigate = use_navigate();
    let s = session();
    let t = toasts();

    let q = |k: &str| query.with_untracked(|q| q.get(k)).unwrap_or_default();
    let env = RwSignal::new(q("env"));
    let identifier = RwSignal::new(if q("id").is_empty() {
        "user:184467".to_string()
    } else {
        q("id")
    });
    let traits = RwSignal::new(if q("traits").is_empty() {
        "brand=a, app_version=3.20.1".to_string()
    } else {
        q("traits")
    });
    let loading = RwSignal::new(false);
    let result = RwSignal::new(None::<EvaluateResult>);
    let ran_for = RwSignal::new((String::new(), String::new()));

    let envs = Memo::new(move |_| {
        s.project(&project.get())
            .map(|p| p.environments)
            .unwrap_or_default()
    });
    Effect::new(move |_| {
        let es = envs.get();
        if env.with_untracked(|e| e.is_empty() || !es.iter().any(|x| &x.slug == e))
            && let Some(first) = es.iter().find(|e| e.slug == "prod").or(es.first())
        {
            env.set(first.slug.clone());
        }
    });
    let env_opts = Signal::derive(move || {
        envs.get()
            .into_iter()
            .map(|e| (e.slug.clone(), e.slug))
            .collect::<Vec<_>>()
    });

    let run = move || {
        let (p, e, id, tr) = (
            project.get_untracked(),
            env.get_untracked(),
            identifier.get_untracked(),
            traits.get_untracked(),
        );
        if e.is_empty() {
            return;
        }
        navigate(
            &format!(
                "/p/{p}/evaluate?env={e}&id={}&traits={}",
                api::enc(&id),
                api::enc(&tr)
            ),
            NavigateOptions {
                replace: true,
                scroll: false,
                ..Default::default()
            },
        );
        let parsed = preview::parse_traits(&tr.replace(',', "\n"));
        loading.set(true);
        leptos::task::spawn_local(async move {
            let body = json!({"project": p, "environment": e, "identifier": id, "traits": parsed, "explain": true});
            let r = api::send::<EvaluateResult>(Method::Post, "/evaluate", body, None).await;
            loading.set(false);
            match r {
                Ok((res, _)) => {
                    ran_for.set((id, e));
                    result.set(Some(res));
                }
                Err(err) => t.error(&err),
            }
        });
    };
    let run = StoredValue::new(run);
    // Run once on open.
    Effect::new(move |done: Option<bool>| {
        if done == Some(true) {
            return true;
        }
        if !env.get().is_empty() {
            run.with_value(|f| f());
            return true;
        }
        false
    });

    let counts = Memo::new(move |_| {
        result.with(|r| {
            let Some(r) = r else { return String::new() };
            let n = |k: &str| r.flags.iter().filter(|f| f.reason.kind == k).count();
            format!(
                "{} identity · {} segment · {} default",
                n("identity_override"),
                n("segment_override"),
                n("default")
            )
        })
    });
    let wire = Memo::new(move |_| {
        result.with(|r| {
            r.as_ref()
                .and_then(|r| r.wire.clone())
                .map(|w| serde_json::to_string_pretty(&w).unwrap_or_default())
                .unwrap_or_default()
        })
    });
    let copy_curl = Callback::new(move |_| {
        let (p, e) = (project.get_untracked(), env.get_untracked());
        let parsed = preview::parse_traits(&traits.get_untracked().replace(',', "\n"));
        let tl: Vec<Value> = parsed
            .iter()
            .map(|(k, v)| json!({"trait_key": k, "trait_value": v}))
            .collect();
        let body = json!({"identifier": identifier.get_untracked(), "traits": tl});
        let key = if s.can_env(&p, &e, "key.read_client") {
            "$CLIENT_KEY".to_string()
        } else {
            "<client key>".into()
        };
        let origin = util::window().location().origin().unwrap_or_default();
        util::copy(&format!(
            "curl -s -X POST '{origin}/api/v1/identities/' \\\n  -H 'X-Environment-Key: {key}' \\\n  -H 'Content-Type: application/json' \\\n  -d '{}'",
            body
        ));
        t.info("curl command copied.");
    });

    view! {
        <div class="vx-col g8" style="max-width: 720px;">
            <p class="ln-label">{move || format!("Project · {}", s.project(&project.get()).map(|p| p.name).unwrap_or_default())}</p>
            <h1 class="vx-h1">"What does this identity see?"</h1>
            <p class="vx-p ln-muted">
                "Runs the same evaluation as "<span class="ln-mono">"POST /api/v1/identities/"</span>
                ", without saving the identity, and tells you why each flag came out the way it did."
            </p>
        </div>
        <form class="vx-sheet" style="padding: 24px; display: flex; flex-wrap: wrap; gap: 16px; align-items: flex-end;" on:submit=move |ev| { ev.prevent_default(); run.with_value(|f| f()); }>
            <div style="flex: 0 1 180px;"><Select label="Environment" value=env options=env_opts/></div>
            <div style="flex: 1 1 220px;"><TextField label="Identifier" mono=true value=identifier/></div>
            <div style="flex: 1 1 260px;"><TextField label="Traits" mono=true value=traits/></div>
            <div><Button variant="primary" submit=true loading=loading>"Evaluate"</Button></div>
            <p class="vx-sm ln-muted" style="flex-basis: 100%; margin: 0;">"Traits: key=value, comma-separated. Nothing is stored."</p>
        </form>
        <div class="vx-split" style="gap: 24px;">
            <div style="flex: 999 1 560px; min-width: 0; display: flex; flex-direction: column; gap: 12px;">
                <div class="vx-head">
                    <h2 class="vx-h3">{move || { let (i, e) = ran_for.get(); if i.is_empty() { "Result".to_string() } else { format!("{i} in {e}") } }}</h2>
                    <div class="ln-row">
                        <span class="vx-chip">{move || counts.get()}</span>
                        <Button small=true variant="ghost" on_click=copy_curl>"Copy as curl"</Button>
                    </div>
                </div>
                <div class="vx-sheet vx-scroll" role="table" aria-label="Evaluated flags" aria-busy=move || loading.get().to_string()>
                    <div class="vx-tr" role="row" style="grid-template-columns: 1.6fr 100px 1fr 1.8fr; min-width: 640px;">
                        <div class="vx-th" role="columnheader">"Flag"</div>
                        <div class="vx-th" role="columnheader">"Enabled"</div>
                        <div class="vx-th" role="columnheader">"Value"</div>
                        <div class="vx-th" role="columnheader">"Why"</div>
                    </div>
                    <Show when=move || loading.get()>
                        {(0..6).map(|_| view! {
                            <div class="vx-tr" role="row" style="grid-template-columns: 1.6fr 100px 1fr 1.8fr; min-width: 640px;">
                                <div class="vx-td"><span class="ln-skel" style="width: 70%; height: 12px;"></span></div>
                                <div class="vx-td"><span class="ln-skel" style="width: 40px; height: 12px;"></span></div>
                                <div class="vx-td"><span class="ln-skel" style="width: 50%; height: 12px;"></span></div>
                                <div class="vx-td"><span class="ln-skel" style="width: 80%; height: 12px;"></span></div>
                            </div>
                        }).collect_view()}
                    </Show>
                    <Show when=move || !loading.get()>
                        {move || result.get().map(|r| {
                            let p = project.get_untracked();
                            let e = env.get_untracked();
                            r.flags.into_iter().map(|f| {
                                let (source, chip, detail) = match f.reason.kind.as_str() {
                                    "identity_override" => (
                                        "identity",
                                        "color: var(--ink); border-color: var(--ink);",
                                        format!(
                                            "override {}{}",
                                            f.reason.expires_at.as_deref().map(|x| format!("until {}", util::short_time(x))).unwrap_or_else(|| "with no expiry".into()),
                                            f.reason.comment.clone().map(|c| format!(" · {c}")).unwrap_or_default()
                                        ),
                                    ),
                                    "segment_override" => (
                                        "segment",
                                        "color: var(--ink); border-color: var(--rule-strong);",
                                        format!("{} · priority {}", f.reason.segment.clone().unwrap_or_default(), f.reason.priority.unwrap_or_default()),
                                    ),
                                    _ => ("default", "", format!("{e} value")),
                                };
                                view! {
                                    <div class="vx-tr vx-reveal" role="row" style="grid-template-columns: 1.6fr 100px 1fr 1.8fr; min-width: 640px;">
                                        <div class="vx-td" role="cell"><a href=format!("/p/{p}/flags/{}?env={e}", f.feature) class="ln-mono">{f.feature.clone()}</a></div>
                                        <div class="vx-td" role="cell">
                                            <span class=if f.enabled { "ln-badge ln-badge-live" } else { "ln-badge ln-badge-archived" }>
                                                <span class="ln-badge-dot"></span><span style="color: var(--ink);">{if f.enabled { "On" } else { "Off" }}</span>
                                            </span>
                                        </div>
                                        <div class="vx-td ln-mono" role="cell" style="overflow-wrap: anywhere;">{util::json_summary(&f.value)}</div>
                                        <div class="vx-td vx-sm" role="cell" style="display: flex; gap: 8px; align-items: center; flex-wrap: wrap;">
                                            <span class="vx-chip" style=chip>{source}</span><span class="ln-muted">{detail}</span>
                                        </div>
                                    </div>
                                }
                            }).collect_view()
                        })}
                    </Show>
                </div>
            </div>
            <aside style="flex: 1 1 320px; min-width: 0; display: flex; flex-direction: column; gap: 12px;">
                <p class="ln-label">"Response the SDK gets"</p>
                <pre class="vx-code" style="white-space: pre-wrap; max-height: 640px; overflow: auto;">{move || wire.get()}</pre>
                <p class="vx-p ln-muted vx-sm">"int values come back as numbers, everything else as strings, same as Flagsmith."</p>
            </aside>
        </div>
    }
}
