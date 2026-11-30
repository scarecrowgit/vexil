//! Import from Flagsmith (board "Import from Flagsmith").

use crate::api::{self, Method, types::*};
use crate::ds::*;
use crate::state::toasts;
use leptos::prelude::*;
use serde_json::json;
use std::collections::BTreeMap;

#[component]
pub fn ImportFlagsmith() -> impl IntoView {
    let t = toasts();
    let source = RwSignal::new("postgres://readonly@flagsmith-db:5432/flagsmith".to_string());
    let imp = RwSignal::new(None::<FlagsmithImport>);
    let analyzing = RwSignal::new(false);
    let decisions = RwSignal::new(BTreeMap::<String, String>::new());
    let dry_done = RwSignal::new(false);
    let applying = RwSignal::new(false);
    let checks = RwSignal::new([false; 4]);

    let analyze = Callback::new(move |_| {
        analyzing.set(true);
        let body = json!({"source": {"kind": "postgres", "url": source.get_untracked()}});
        leptos::task::spawn_local(async move {
            match api::send::<FlagsmithImport>(Method::Post, "/imports/flagsmith", body, None).await
            {
                Ok((i, _)) => {
                    decisions.set(
                        i.plan
                            .invalid_names
                            .iter()
                            .map(|n| (n.name.clone(), String::new()))
                            .collect(),
                    );
                    imp.set(Some(i));
                }
                Err(e) => t.error(&e),
            }
            analyzing.set(false);
        });
    });
    let decided = Memo::new(move |_| {
        decisions.with(|d| (d.values().filter(|v| !v.is_empty()).count(), d.len()))
    });
    let run = move |dry: bool| {
        let Some(id) = imp.with_untracked(|i| i.as_ref().map(|i| i.id.clone())) else {
            return;
        };
        let names: Vec<serde_json::Value> = imp.with_untracked(|i| {
            i.as_ref()
                .map(|i| {
                    i.plan
                        .invalid_names
                        .iter()
                        .map(|n| {
                            let d = decisions.with_untracked(|d| d.get(&n.name).cloned().unwrap_or_default());
                            json!({"project": n.project, "name": n.name, "action": d, "rename_to": n.suggestion})
                        })
                        .collect()
                })
                .unwrap_or_default()
        });
        applying.set(true);
        leptos::task::spawn_local(async move {
            match api::write(
                Method::Post,
                &format!("/imports/{}/apply", api::enc(&id)),
                Some(json!({"dry_run": dry, "decisions": {"names": names}})),
                None,
            )
            .await
            {
                Ok(_) => {
                    if dry {
                        dry_done.set(true);
                        t.info("Dry run done: nothing was written.");
                    } else {
                        imp.update(|i| {
                            if let Some(i) = i {
                                i.status = "applied".into();
                            }
                        });
                        t.info("Imported. Run the shadow diff before the cutover.");
                    }
                }
                Err(e) => t.error(&e),
            }
            applying.set(false);
        });
    };

    let at = Memo::new(move |_| match imp.get() {
        None => 1,
        Some(i) if i.status == "applied" => 4,
        Some(_) if dry_done.get() => 3,
        Some(_) => 2,
    });
    let steps = move || {
        let names = imp.with(|i| i.as_ref().map(|i| i.plan.invalid_names.len()).unwrap_or(0));
        let applied = imp.with(|i| i.as_ref().is_some_and(|i| i.status == "applied"));
        [
            (
                "Connect",
                if imp.with(Option::is_some) {
                    "Source read".to_string()
                } else {
                    "Not connected".into()
                },
            ),
            ("Review", format!("{names} names to fix")),
            (
                "Import",
                if applied {
                    "Applied".into()
                } else if dry_done.get() {
                    "Dry run done".into()
                } else {
                    "Dry run first".into()
                },
            ),
            ("Shadow diff", "Run vexil shadow".to_string()),
            ("Cutover", "DNS switch".to_string()),
        ]
    };
    let count = move |k: &str| {
        imp.with(|i| i.as_ref().and_then(|i| i.plan.counts.get(k).copied()))
            .map(fmt_n)
            .unwrap_or_else(|| "—".into())
    };
    let summary: [(&str, &str, &str, bool); 9] = [
        ("Projects", "", "projects", false),
        ("Environments", "same client keys", "environments", false),
        (
            "Features",
            "value type inferred from data",
            "features",
            false,
        ),
        ("Segments", "with rules", "segments", false),
        (
            "Segment overrides",
            "with priorities",
            "segment_overrides",
            false,
        ),
        (
            "Identity overrides",
            "get an expiry",
            "identity_overrides",
            false,
        ),
        ("Users", "as invites, no passwords", "users", false),
        (
            "Audit entries",
            "best effort, marked legacy",
            "audit_events",
            false,
        ),
        (
            "Identities without overrides",
            "not imported, not needed",
            "identities_skipped",
            true,
        ),
    ];

    view! {
        <div class="vx-col g8" style="max-width: 760px;">
            <p class="ln-label">"Organisation"</p>
            <h1 class="vx-h1">"Import from Flagsmith"</h1>
            <p class="vx-p ln-muted">"Reads a Flagsmith Postgres database (read-only), keeps environment client keys and feature ids, and never imports identities that have no overrides."</p>
        </div>
        <ol style="list-style: none; margin: 0; padding: 0; display: grid; grid-template-columns: repeat(auto-fit, minmax(150px, 1fr)); border: 1px solid var(--rule); background: var(--surface);">
            {move || steps().into_iter().enumerate().map(|(i, (label, sub))| view! {
                <li style=format!("padding: 16px; display: flex; flex-direction: column; gap: 4px; border-right: 1px solid var(--rule);{}", if i + 1 == at.get() { " background: var(--surface-2); box-shadow: inset 0 2px 0 var(--ink);" } else { "" })>
                    <span class="ln-label">{format!("{:02}", i + 1)}</span>
                    <span style="font-weight: 600;">{label}</span>
                    <span class="ln-muted vx-sm">{sub}</span>
                </li>
            }).collect_view()}
        </ol>
        <Show when=move || imp.with(Option::is_none)>
            <form class="vx-sheet" style="padding: 24px; display: flex; flex-wrap: wrap; gap: 16px; align-items: flex-end;" on:submit=move |ev| { ev.prevent_default(); analyze.run(()); }>
                <div style="flex: 1 1 420px;"><TextField label="Flagsmith database (read-only role)" mono=true value=source helper="Or run `vexil import flagsmith --source …` from the CLI. Nothing is written until you apply."/></div>
                <div style="padding-bottom: 28px;"><Button variant="primary" submit=true loading=analyzing>"Read source"</Button></div>
            </form>
        </Show>
        <Show when=move || imp.with(Option::is_some)>
            <div class="vx-split" style="gap: 24px;">
                <section style="flex: 1 1 420px; display: flex; flex-direction: column; gap: 12px;">
                    <h2 class="vx-h3">"What comes over"</h2>
                    <div class="vx-sheet" role="table" aria-label="Import summary">
                        {summary.into_iter().map(|(what, note, key, strike)| view! {
                            <div class="vx-tr" role="row" style="grid-template-columns: 1fr 120px;">
                                <div class="vx-td" role="cell" style="display: flex; flex-direction: column;">
                                    <span>{what}</span><span class="ln-muted vx-sm">{note}</span>
                                </div>
                                <div class="vx-td ln-mono" role="cell" style=if strike { "text-align: right; color: var(--ink-muted); text-decoration: line-through;" } else { "text-align: right;" }>{move || count(key)}</div>
                            </div>
                        }).collect_view()}
                    </div>
                </section>
                <section style="flex: 1 1 520px; display: flex; flex-direction: column; gap: 12px;">
                    <div class="vx-head">
                        <h2 class="vx-h3">"Names that need a decision"</h2>
                        <span class="ln-muted">{move || { let (a, b) = decided.get(); format!("{a} of {b} decided") }}</span>
                    </div>
                    <div class="vx-sheet" role="table" aria-label="Invalid flag names">
                        {move || imp.get().map(|i| i.plan.invalid_names.into_iter().map(|n| {
                            let choice = RwSignal::new(decisions.with_untracked(|d| d.get(&n.name).cloned().unwrap_or_default()));
                            let key = n.name.clone();
                            Effect::new(move |_| {
                                let c = choice.get();
                                decisions.update(|d| { d.insert(key.clone(), c); });
                            });
                            view! {
                                <div role="row" style="padding: 16px; display: flex; flex-direction: column; gap: 12px; border-bottom: 1px solid var(--rule);">
                                    <div style="display: flex; flex-wrap: wrap; gap: 8px; align-items: center;">
                                        <span class="ln-mono vx-del">{n.name.clone()}</span>
                                        <span class="ln-muted">"→"</span>
                                        <span class="ln-mono vx-add">{n.suggestion.clone().unwrap_or_else(|| "(no suggestion)".into())}</span>
                                        <span class="ln-muted vx-sm">{format!("{} · {}", n.project, n.reason)}</span>
                                    </div>
                                    <SegmentedControl label=format!("Decision for {}", n.name) options=vec![("rename", "Rename"), ("keep_legacy", "Keep legacy name"), ("skip", "Skip")] value=choice/>
                                </div>
                            }
                        }).collect_view())}
                    </div>
                    <div class="ln-row">
                        <Button loading=Signal::derive(move || applying.get() && !dry_done.get()) disabled=Signal::derive(move || { let (a, b) = decided.get(); a < b }) on_click=Callback::new(move |_| run(true))>"Dry run"</Button>
                        <Button variant="primary" loading=Signal::derive(move || applying.get() && dry_done.get())
                            disabled=Signal::derive(move || !dry_done.get() || imp.with(|i| i.as_ref().is_some_and(|i| i.status == "applied")))
                            on_click=Callback::new(move |_| run(false))>"Apply import"</Button>
                        <span class="ln-muted vx-sm">"Apply stays disabled until every name is decided and a dry run passed."</span>
                    </div>
                </section>
            </div>
        </Show>
        <section class="vx-sheet" style="padding: 24px; display: flex; flex-direction: column; gap: 16px;">
            <div class="vx-head">
                <div class="vx-col g4">
                    <h2 class="vx-h3">"Shadow diff"</h2>
                    <p class="vx-p ln-muted">"Calls Flagsmith and Vexil with the same identity in every environment and compares the flags. Target: 0 differences."</p>
                </div>
            </div>
            <CodeSnippet copy=true code="vexil shadow \\\n  --flagsmith-api https://<flagsmith-host>/api/v1/ \\\n  --vexil-api https://<vexil-runtime>/api/v1/ \\\n  --flagsmith-db $FLAGSMITH_DATABASE_URL --sample 500 --out shadow-report.json"/>
            <p class="vx-p ln-muted vx-sm">"Identities: the brand identities (brand:a, brand:b, brand:c), app:admin, every identity with overrides, and a sample of user:* in every environment. The CLI exits 0 only when there are no differences."</p>
        </section>
        <section class="vx-section">
            <h2 class="vx-h3">"Cutover"</h2>
            <div class="vx-sheet vx-sm" style="padding: 8px 16px; display: flex; flex-direction: column;">
                {[
                    "Contract tests on @flagsmith/flagsmith 12.2–12.4 pass",
                    "Load test: 500 rps POST /identities/, p99 under 20 ms",
                    "Point the Flagsmith DNS record at the Vexil runtime",
                    "Keep Flagsmith read-only for 2 weeks (rollback = point DNS back)",
                ].into_iter().enumerate().map(|(i, label)| view! {
                    <label class="vx-check-row">
                        <input type="checkbox" prop:checked=move || checks.get()[i] on:change=move |ev| checks.update(|c| c[i] = event_target_checked(&ev))/>
                        <span>{label}</span>
                    </label>
                }).collect_view()}
            </div>
        </section>
    }
}

fn fmt_n(n: i64) -> String {
    if n >= 1_000_000 {
        format!("{:.2}M", n as f64 / 1e6)
    } else if n >= 1000 {
        format!("{},{:03}", n / 1000, n % 1000)
    } else {
        n.to_string()
    }
}
