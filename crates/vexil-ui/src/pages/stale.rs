//! Stale flags (board "Stale flags").

use super::project_param;
use crate::api::{self, Method, types::*};
use crate::ds::*;
use crate::state::{session, toasts};
use crate::util;
use leptos::prelude::*;
use serde_json::json;

#[component]
pub fn StaleFlags() -> impl IntoView {
    let project = project_param();
    let s = session();
    let t = toasts();
    let age = RwSignal::new("30".to_string());
    let identical = RwSignal::new(true);
    let unrequested = RwSignal::new(false);
    let report = RwSignal::new(None::<StaleReport>);
    let leaving = RwSignal::new(None::<String>);
    let refresh = RwSignal::new(0u64);

    Effect::new(move |_| {
        let (p, a) = (project.get(), age.get());
        let _ = (refresh.get(), t.reverted.get());
        leptos::task::spawn_local(async move {
            match api::get::<StaleReport>(&format!(
                "/projects/{}/reports/stale?days={a}",
                api::enc(&p)
            ))
            .await
            {
                Ok(r) => {
                    if a == "30" {
                        s.stale_count.set(Some(r.items.len()));
                    }
                    report.set(Some(r));
                }
                Err(e) => t.error(&e),
            }
        });
    });
    let has_usage = Memo::new(move |_| {
        report.with(|r| {
            r.as_ref()
                .is_some_and(|r| r.items.iter().any(|i| i.last_requested_at.is_some()))
        })
    });
    let last_req = |i: &StaleItem| -> Option<f64> {
        i.last_requested_at
            .as_ref()?
            .values()
            .filter_map(|v| v.as_deref().and_then(util::parse_ms))
            .reduce(f64::max)
    };
    let rows = Memo::new(move |_| {
        report.with(|r| {
            r.as_ref()
                .map(|r| {
                    r.items
                        .iter()
                        .filter(|i| !identical.get() || i.state.is_some())
                        .filter(|i| {
                            !unrequested.get()
                                || last_req(i)
                                    .is_none_or(|t| util::now_ms() - t > 7.0 * 86_400_000.0)
                        })
                        .cloned()
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        })
    });
    let archive = move |name: String| {
        let p = project.get_untracked();
        leaving.set(Some(name.clone()));
        leptos::task::spawn_local(async move {
            match api::write(
                Method::Post,
                &format!(
                    "/projects/{}/features/{}/archive",
                    api::enc(&p),
                    api::enc(&name)
                ),
                Some(json!({"comment": "Stale report"})),
                None,
            )
            .await
            {
                Ok(r) => {
                    t.undoable(format!("{name} archived"), r.audit_group);
                    refresh.update(|n| *n += 1);
                }
                Err(e) => t.error(&e),
            }
            leaving.set(None);
        });
    };
    let can_archive = Memo::new(move |_| {
        let _ = s.perms.get();
        s.can_project(&project.get(), "feature.archive")
    });
    let grid = "grid-template-columns: minmax(240px, 2fr) 1.3fr 120px 140px 110px 160px; min-width: 940px;";

    view! {
        <div class="vx-col g8" style="max-width: 720px;">
            <p class="ln-label">{move || format!("Project · {}", s.project(&project.get()).map(|p| p.name).unwrap_or_default())}</p>
            <h1 class="vx-h1">"Stale flags"</h1>
            <p class="vx-p ln-muted">"A flag that hasn't changed for a while and is identical in every prod environment is probably finished. Remove it from code, then archive it here."</p>
        </div>
        <div class="vx-sheet" style="padding: 16px 24px; display: flex; flex-wrap: wrap; gap: 24px; align-items: center;">
            <div style="width: 300px; max-width: 100%;">
                <SegmentedControl label="Unchanged for" options=vec![("30", "30 days"), ("60", "60 days"), ("90", "90 days")] value=age/>
            </div>
            <label class="vx-check-row"><input type="checkbox" prop:checked=move || identical.get() on:change=move |ev| identical.set(event_target_checked(&ev))/>"Identical in every prod environment"</label>
            <Show when=move || has_usage.get()>
                <label class="vx-check-row"><input type="checkbox" prop:checked=move || unrequested.get() on:change=move |ev| unrequested.set(event_target_checked(&ev))/>"Not requested in 7 days"</label>
            </Show>
            <span class="ln-muted" style="margin-left: auto;">{move || format!("{} candidates", rows.with(Vec::len))}</span>
        </div>
        <div class="vx-sheet vx-scroll" role="table" aria-label="Stale flag candidates">
            <div class="vx-tr" role="row" style=grid>
                <div class="vx-th" role="columnheader">"Flag"</div>
                <div class="vx-th" role="columnheader">"In every prod"</div>
                <div class="vx-th" role="columnheader">"Unchanged"</div>
                <div class="vx-th" role="columnheader">"Last requested"</div>
                <div class="vx-th" role="columnheader">"Owner"</div>
                <div class="vx-th" role="columnheader"></div>
            </div>
            <For each=move || rows.get() key=|i| i.feature.clone() let(i)>
                {
                    let n = i.feature.clone();
                    let n2 = i.feature.clone();
                    let state = match &i.state {
                        None => "differs between prods".to_string(),
                        Some(st) if i.value_kind == "boolean_only" => if st.enabled { "on everywhere".into() } else { "off everywhere".into() },
                        Some(st) if i.value_kind == "percent" && st.enabled => format!("on · {} everywhere", util::value_label("percent", true, &st.value)),
                        Some(st) => format!("{} · {}", if st.enabled { "on" } else { "off" }, util::json_summary(&st.value)),
                    };
                    let hint = match i.suggestion.as_str() {
                        "remove_flag_keep_code_path_on" => "On everywhere: hard-code the on path, then archive",
                        "remove_flag_and_dead_code" => "Off everywhere: remove the dead code, then archive",
                        _ => "Differs between prods: not a candidate",
                    };
                    let req = match (&i.last_requested_at, last_req(&i)) {
                        (None, _) => "unknown".to_string(),
                        (Some(_), None) => "never in 30 days".to_string(),
                        (Some(_), Some(t)) => util::ago(Some(&js_sys::Date::new(&t.into()).to_iso_string().as_string().unwrap_or_default())),
                    };
                    let oid = i.owners.first().copied();
                    let owner = Signal::derive(move || { let _ = s.members.with(Vec::len); oid.map(|o| s.member_name(o)).unwrap_or_else(|| "—".into()) });
                    view! {
                        <div class=move || if leaving.get().as_deref() == Some(n.as_str()) { "vx-tr ln-flagrow vx-leave" } else { "vx-tr ln-flagrow" } role="row" style=grid>
                            <div class="vx-td" role="cell" style="display: flex; flex-direction: column; gap: 2px;">
                                <a href=format!("/p/{}/flags/{}", project.get_untracked(), i.feature) class="ln-mono">{i.feature.clone()}</a>
                                <span class="ln-muted vx-sm">{hint}</span>
                            </div>
                            <div class="vx-td ln-mono vx-sm" role="cell">{state}</div>
                            <div class="vx-td" role="cell"><StatusBadge status="stale">{format!("{} days", i.days_unchanged)}</StatusBadge></div>
                            <div class="vx-td ln-mono vx-sm" role="cell">{req}</div>
                            <div class="vx-td" role="cell"><Avatar name=owner/></div>
                            <div class="vx-td" role="cell" style="display: flex; justify-content: flex-end; gap: 8px;">
                                <Show when=move || can_archive.get()>
                                    <Button small=true on_click=Callback::new({ let n2 = n2.clone(); move |_| archive(n2.clone()) })>"Archive"</Button>
                                </Show>
                            </div>
                        </div>
                    }
                }
            </For>
            <Show when=move || rows.with(Vec::is_empty)>
                <div class="vx-empty">"No candidates. Nice."</div>
            </Show>
        </div>
        <p class="vx-p ln-muted vx-sm">
            "\"Last requested\" comes from runtime metrics (Prometheus, VEXIL_PROMETHEUS_URL); without it the column shows unknown. "
            "Archived flags keep answering the SDK with their last state, so a default-on flag never flips; they can be deleted after 30 days."
        </p>
    }
}
