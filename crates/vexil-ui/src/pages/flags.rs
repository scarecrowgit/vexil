//! Flags matrix (board "Flags · matrix", role variants Owner/Editor/Toggler/Viewer) and the
//! change-in-several-environments dialog (board "Protected change across projects").

use super::project_param;
use crate::api::{self, ApiError, Method, types::*};
use crate::ds::*;
use crate::state::{session, toasts};
use crate::util;
use leptos::prelude::*;
use leptos_router::NavigateOptions;
use leptos_router::hooks::{use_navigate, use_query_map};
use serde_json::json;
use std::collections::{BTreeMap, HashMap};

type CellKey = (String, String); // (project, feature, env) flattened as ("feature", "env") within the page project

#[derive(Clone, Debug, PartialEq)]
struct Op {
    project: String,
    project_name: String,
    feature: String,
    env: String,
    env_name: String,
    protected: bool,
    from: bool,
    to: bool,
    version: i64,
}

#[component]
pub fn FlagsMatrix() -> impl IntoView {
    let project = project_param();
    let s = session();
    let t = toasts();
    let navigate = use_navigate();
    let query = use_query_map();

    // ── filters (initialised from the URL, written back with replace) ──
    let qp = |k: &str| query.with_untracked(|q| q.get(k)).unwrap_or_default();
    let search = RwSignal::new(qp("q"));
    let kind = RwSignal::new(if qp("kind").is_empty() {
        "all".to_string()
    } else {
        qp("kind")
    });
    let owner = RwSignal::new(if qp("owner").is_empty() {
        "anyone".to_string()
    } else {
        qp("owner")
    });
    let stale_on = RwSignal::new(qp("stale") == "1");
    let full_on = RwSignal::new(qp("full") == "1");
    {
        let navigate = navigate.clone();
        Effect::new(move |first: Option<()>| {
            let mut qs = vec![];
            let sq = search.get();
            if !sq.is_empty() {
                qs.push(format!("q={}", api::enc(&sq)));
            }
            if kind.get() != "all" {
                qs.push(format!("kind={}", kind.get()));
            }
            if owner.get() != "anyone" {
                qs.push(format!("owner={}", owner.get()));
            }
            if stale_on.get() {
                qs.push("stale=1".into());
            }
            if full_on.get() {
                qs.push("full=1".into());
            }
            if first.is_some() {
                let url = format!(
                    "/p/{}/flags{}{}",
                    project.get_untracked(),
                    if qs.is_empty() { "" } else { "?" },
                    qs.join("&")
                );
                navigate(
                    &url,
                    NavigateOptions {
                        replace: true,
                        scroll: false,
                        ..Default::default()
                    },
                );
            }
        });
    }

    // ── data ──
    let matrix = RwSignal::new(None::<Matrix>);
    let load_error = RwSignal::new(None::<String>);
    let cells: StoredValue<HashMap<CellKey, RwSignal<MatrixCell>>> =
        StoredValue::new(HashMap::new());
    let linked: RwSignal<BTreeMap<String, Matrix>> = RwSignal::new(BTreeMap::new()); // other projects' matrices
    let refresh = RwSignal::new(0u64);
    let flash = RwSignal::new((String::new(), 0u64));

    let merge = move |m: &Matrix| {
        cells.update_value(|map| {
            for f in &m.features {
                for (e, c) in &f.cells {
                    let k = (f.name.clone(), e.clone());
                    match map.get(&k) {
                        Some(sig) => {
                            if sig.get_untracked() != *c {
                                sig.set(c.clone());
                            }
                        }
                        None => {
                            map.insert(k, RwSignal::new(c.clone()));
                        }
                    }
                }
            }
        });
    };

    Effect::new(move |_| {
        let p = project.get();
        let _ = refresh.get();
        let _ = t.reverted.get();
        let _ = s.projects.with(Vec::len);
        leptos::task::spawn_local(async move {
            match api::get::<Matrix>(&format!(
                "/projects/{}/matrix?include=overrides_count",
                api::enc(&p)
            ))
            .await
            {
                Ok(m) => {
                    merge(&m);
                    matrix.set(Some(m));
                    load_error.set(None);
                }
                Err(e) => load_error.set(Some(e.message())),
            }
            // Same-name flags in other projects ("+ admin project") and their state for linked changes.
            let others: Vec<String> = s.projects.with_untracked(|ps| {
                ps.iter()
                    .filter(|x| x.slug != p)
                    .map(|x| x.slug.clone())
                    .collect()
            });
            let mut out = BTreeMap::new();
            for o in others {
                if let Ok(m) =
                    api::get::<Matrix>(&format!("/projects/{}/matrix", api::enc(&o))).await
                {
                    out.insert(o, m);
                }
            }
            linked.set(out);
        });
    });
    // Refetch every 10 s while the page is visible.
    let poll = set_interval_with_handle(
        move || {
            let visible = util::window()
                .document()
                .is_some_and(|d| d.visibility_state() == web_sys::VisibilityState::Visible);
            if visible {
                refresh.update(|n| *n += 1);
            }
        },
        std::time::Duration::from_secs(10),
    )
    .ok();
    on_cleanup(move || {
        if let Some(h) = poll {
            h.clear();
        }
    });

    let envs = Memo::new(move |_| {
        matrix.with(|m| {
            m.as_ref()
                .map(|m| m.environments.clone())
                .unwrap_or_default()
        })
    });
    let groups = Memo::new(move |_| {
        let mut out: Vec<(String, usize)> = vec![];
        for e in envs.get() {
            let g = e.ui_group.clone().unwrap_or_default();
            match out.last_mut() {
                Some((lg, n)) if *lg == g => *n += 1,
                _ => out.push((g, 1)),
            }
        }
        out
    });
    let grid = Memo::new(move |_| {
        let n = envs.with(Vec::len).max(1);
        format!(
            "grid-template-columns: minmax(240px,2.2fr) 112px repeat({n}, minmax(92px,1fr)); min-width: {}px;",
            352 + n * 96
        )
    });

    let linked_names = Memo::new(move |_| {
        linked.with(|l| {
            let mut m: BTreeMap<String, Vec<String>> = BTreeMap::new();
            for (proj, mx) in l {
                for f in &mx.features {
                    m.entry(f.name.clone()).or_default().push(proj.clone());
                }
            }
            m
        })
    });

    let me_id = move || s.user_id().unwrap_or_default();
    let rows = Memo::new(move |_| {
        let ql = search.get().trim().to_lowercase();
        let k = kind.get();
        let ow = owner.get();
        let stale = stale_on.get();
        let full = full_on.get();
        matrix.with(|m| {
            let Some(m) = m else { return vec![] };
            m.features
                .iter()
                .filter(|f| {
                    if !ql.is_empty()
                        && !f.name.contains(&ql)
                        && !f
                            .description
                            .clone()
                            .unwrap_or_default()
                            .to_lowercase()
                            .contains(&ql)
                    {
                        return false;
                    }
                    let fk = match f.value_kind.as_str() {
                        "boolean_only" | "bool" => "kill",
                        "percent" => "percent",
                        _ => "config",
                    };
                    if k != "all" && fk != k {
                        return false;
                    }
                    match ow.as_str() {
                        "anyone" => {}
                        "me" => {
                            if !f.owners.contains(&me_id()) {
                                return false;
                            }
                        }
                        id => {
                            if !f.owners.iter().any(|o| o.to_string() == id) {
                                return false;
                            }
                        }
                    }
                    if stale && util::days_since(f.last_changed_at.as_deref()).unwrap_or(0) < 30 {
                        return false;
                    }
                    if full {
                        let all_on = f.cells.values().all(|c| {
                            c.enabled
                                && (f.value_kind != "percent" || c.value.as_i64() == Some(100))
                        });
                        if !all_on {
                            return false;
                        }
                    }
                    true
                })
                .cloned()
                .collect::<Vec<_>>()
        })
    });
    let total =
        Memo::new(move |_| matrix.with(|m| m.as_ref().map(|m| m.features.len()).unwrap_or(0)));

    // ── change flow ──
    let pending: RwSignal<Option<CellKey>> = RwSignal::new(None);
    let ask: RwSignal<Option<Vec<Op>>> = RwSignal::new(None);
    let selection: RwSignal<Vec<Op>> = RwSignal::new(vec![]);
    let comment = RwSignal::new(String::new());
    // A comment belongs to one change: start every dialog empty.
    Effect::new(move |_| {
        if ask.with(Option::is_some) {
            comment.set(String::new());
        }
    });
    let saving = RwSignal::new(false);
    let also_linked = RwSignal::new(true);

    let env_meta =
        move |slug: &str| envs.with_untracked(|es| es.iter().find(|e| e.slug == slug).cloned());
    let project_name = move |slug: &str| {
        s.project(slug)
            .map(|p| p.name)
            .unwrap_or_else(|| slug.to_string())
    };

    let apply_single =
        move |feature: String, env: String, to: bool, version: i64, comment: Option<String>| {
            let p = project.get_untracked();
            let key = (feature.clone(), env.clone());
            let sig = cells.with_value(|m| m.get(&key).copied());
            let protected = env_meta(&env).is_some_and(|e| e.protected);
            if let (Some(sig), false) = (sig, protected) {
                sig.update(|c| c.enabled = to); // optimistic (non-protected only)
            }
            pending.set(Some(key.clone()));
            leptos::task::spawn_local(async move {
                let path = format!(
                    "/projects/{}/features/{}/states/{}",
                    api::enc(&p),
                    api::enc(&feature),
                    api::enc(&env)
                );
                let mut body = json!({"enabled": to});
                if let Some(c) = comment {
                    body["comment"] = json!(c);
                }
                let r = api::send::<FeatureState>(Method::Patch, &path, body, Some(version)).await;
                pending.set(None);
                match r {
                    Ok((st, resp)) => {
                        if let Some(sig) = sig {
                            sig.update(|c| {
                                c.enabled = st.enabled;
                                c.version = st.version;
                            });
                        }
                        flash.update(|f| *f = (feature.clone(), f.1 + 1));
                        t.undoable(
                            format!(
                                "{feature} {} in {env}",
                                if to { "enabled" } else { "disabled" }
                            ),
                            resp.audit_group,
                        );
                    }
                    Err(e) => {
                        if let (
                            Some(sig),
                            ApiError::VersionMismatch {
                                current: Some(cur), ..
                            },
                        ) = (sig, &e)
                        {
                            if let Ok(st) = serde_json::from_value::<FeatureState>(cur.clone()) {
                                sig.update(|c| {
                                    c.enabled = st.enabled;
                                    c.version = st.version;
                                    c.value = st.value.clone();
                                });
                            }
                        } else if let Some(sig) = sig {
                            sig.update(|c| c.enabled = !to);
                        }
                        t.error(&e);
                    }
                }
            });
        };

    let on_toggle = move |feature: String, env: String, to: bool, shift: bool| {
        let Some(sig) = cells.with_value(|m| m.get(&(feature.clone(), env.clone())).copied())
        else {
            return;
        };
        let cell = sig.get_untracked();
        let meta = env_meta(&env).unwrap_or_default();
        let p = project.get_untracked();
        let op = Op {
            project: p.clone(),
            project_name: project_name(&p),
            feature: feature.clone(),
            env: env.clone(),
            env_name: env.clone(),
            protected: meta.protected,
            from: cell.enabled,
            to,
            version: cell.version,
        };
        if shift {
            selection.update(|sel| {
                if let Some(i) = sel
                    .iter()
                    .position(|o| o.feature == op.feature && o.env == op.env)
                {
                    sel.remove(i);
                } else {
                    sel.push(op);
                }
            });
            return;
        }
        if meta.protected {
            pending.set(Some((feature.clone(), env.clone())));
            let mut ops = vec![op];
            // Offer the same change for the same-name flag in other projects' protected environments.
            linked.with_untracked(|l| {
                for (proj, mx) in l {
                    let Some(f) = mx.features.iter().find(|f| f.name == feature) else {
                        continue;
                    };
                    for e in mx.environments.iter().filter(|e| e.protected) {
                        if let Some(c) = f.cells.get(&e.slug)
                            && c.enabled != to
                        {
                            ops.push(Op {
                                project: proj.clone(),
                                project_name: project_name(proj),
                                feature: feature.clone(),
                                env: e.slug.clone(),
                                env_name: e.name.clone(),
                                protected: true,
                                from: c.enabled,
                                to,
                                version: c.version,
                            });
                        }
                    }
                }
            });
            also_linked.set(false);
            ask.set(Some(ops));
        } else {
            apply_single(feature, env, to, cell.version, None);
        }
    };

    let close_dialog = Callback::new(move |_| {
        ask.set(None);
        pending.set(None);
    });

    let confirm = move || {
        let Some(ops) = ask.get_untracked() else {
            return;
        };
        let c = comment.get_untracked();
        let chosen: Vec<Op> = if also_linked.get_untracked() || ops.len() == 1 {
            ops.clone()
        } else {
            ops[..1].to_vec()
        };
        if chosen.len() == 1 && chosen[0].project == project.get_untracked() {
            let o = chosen[0].clone();
            ask.set(None);
            apply_single(o.feature, o.env, o.to, o.version, Some(c));
            return;
        }
        saving.set(true);
        leptos::task::spawn_local(async move {
            let body = json!({
                "comment": c,
                "ops": chosen.iter().map(|o| json!({"op": "set_state", "project": o.project, "feature": o.feature, "environment": o.env, "enabled": o.to, "expected_version": o.version})).collect::<Vec<_>>(),
            });
            let r = api::send::<ChangeSetResult>(Method::Post, "/changes", body, None).await;
            saving.set(false);
            pending.set(None);
            match r {
                Ok((res, _)) => {
                    ask.set(None);
                    selection.set(vec![]);
                    let envs: Vec<String> = chosen.iter().map(|o| o.env_name.clone()).collect();
                    t.undoable(
                        format!(
                            "{} {} in {}",
                            chosen[0].feature,
                            if chosen[0].to { "enabled" } else { "disabled" },
                            crate::state::join_human(&envs)
                        ),
                        res.group_id,
                    );
                    refresh.update(|n| *n += 1);
                }
                Err(e) => t.error(&e),
            }
        });
    };

    let open_selection = move |_| {
        let sel = selection.get_untracked();
        if !sel.is_empty() {
            also_linked.set(true);
            ask.set(Some(sel));
        }
    };

    let dialog_title = Signal::derive(move || {
        ask.with(|a| match a {
            Some(ops) => {
                let n = if also_linked.get() { ops.len() } else { 1 };
                let o = &ops[0];
                let verb = if o.to { "Enable" } else { "Disable" };
                let same_feature = ops.iter().all(|x| x.feature == o.feature);
                if n == 1 {
                    format!("{verb} {} in {}?", o.feature, o.env)
                } else if same_feature {
                    format!("{verb} {} in {n} environments?", o.feature)
                } else {
                    format!("Change {n} cells?")
                }
            }
            None => String::new(),
        })
    });
    let eyebrow = Signal::derive(move || {
        ask.with(|a| match a {
            Some(ops) => {
                let n = if also_linked.get() { ops.len() } else { 1 };
                let projects: std::collections::BTreeSet<&String> =
                    ops.iter().take(n).map(|o| &o.project).collect();
                let prot = ops.iter().take(n).any(|o| o.protected);
                match (projects.len(), prot) {
                    (1, true) if n == 1 => format!("{} · protected", ops[0].env),
                    (1, true) => "Protected".to_string(),
                    (k, true) if k > 1 => format!("Protected · {k} projects"),
                    (k, _) if k > 1 => format!("{k} projects"),
                    _ => String::new(),
                }
            }
            None => String::new(),
        })
    });
    let needs_comment = Memo::new(move |_| {
        ask.with(|a| {
            a.as_ref()
                .is_some_and(|ops| ops.iter().any(|o| o.protected))
        })
    });
    let no_comment =
        Signal::derive(move || needs_comment.get() && comment.with(|c| c.trim().len() < 3));

    let can_create = Memo::new(move |_| {
        let _ = s.perms.get();
        s.can_project(&project.get(), "feature.create")
    });
    let owners_opts = Signal::derive(move || {
        let mut v = vec![
            ("anyone".to_string(), "Owner: anyone".to_string()),
            ("me".into(), "Owner: me".into()),
        ];
        v.extend(
            s.members
                .get()
                .into_iter()
                .filter(|m| m.kind == "human")
                .map(|m| (m.id.to_string(), m.name)),
        );
        v
    });

    view! {
        <PageHead
            label=Signal::derive(move || format!("Project · {}", project_name(&project.get())))
            title="Flags"
            hint=Signal::derive(|| "Every flag across every environment. Prod columns are protected: a change asks for a comment, and you get 5 seconds to undo it.".to_string())
            actions=Box::new(move || view! {
                <a class="ln-btn" href=move || format!("/p/{}/evaluate", project.get())>"Evaluate identity"</a>
                {move || if can_create.get() {
                    view! { <a class="ln-btn ln-btn-primary" href=format!("/p/{}/flags/new", project.get())>"Create flag"</a> }.into_any()
                } else {
                    view! { <Button variant="primary" disabled=true title="Needs Editor">"Create flag"</Button> }.into_any()
                }}
            }.into_any())
        />
        <RoleStrip project=project/>
        <div class="vx-section">
            <div class="vx-filters">
                <div style="flex: 1 1 240px; max-width: 320px;">
                    <TextField label="Search" value=search mono=true placeholder="wallet_"/>
                </div>
                <div style="width: 380px; max-width: 100%;">
                    <SegmentedControl label="Value type" options=vec![("all", "All"), ("kill", "Kill switch"), ("percent", "Percent"), ("config", "Config")] value=kind/>
                </div>
                <Select value=owner options=owners_opts aria_label="Owner" style="width: 160px;"/>
                <button type="button" class="vx-filter" aria-pressed=move || stale_on.get().to_string() on:click=move |_| stale_on.update(|v| *v = !*v)>"Unchanged 30+ days"</button>
                <button type="button" class="vx-filter" aria-pressed=move || full_on.get().to_string() on:click=move |_| full_on.update(|v| *v = !*v)>"On at 100% everywhere"</button>
                <span class="ln-muted vx-count">{move || format!("{} of {} flags", rows.with(Vec::len), total.get())}</span>
            </div>
            {move || load_error.get().map(|e| view! { <div class="vx-sheet vx-pad vx-bad">{e}</div> })}
            <Show when=move || matrix.with(Option::is_some) fallback=|| view! { <Skeleton rows=8/> }>
                <div class="vx-sheet vx-scroll" role="table" aria-label="Flags by environment">
                    <div class="vx-tr vx-matrix" role="row" style=move || grid.get()>
                        <div class="vx-th" role="columnheader" style="grid-row: span 2;">"Flag"</div>
                        <div class="vx-th" role="columnheader" style="grid-row: span 2; border-left: 1px solid var(--rule);">"Owner"</div>
                        {move || groups.get().into_iter().map(|(g, n)| view! {
                            <div class="vx-th is-group" style=format!("grid-column: span {n};")>{group_title(&g)}</div>
                        }).collect_view()}
                        {move || envs.get().into_iter().map(|e| {
                            let ro = !s.can_env(&project.get_untracked(), &e.slug, "state.toggle");
                            view! {
                                <div class=if e.protected { "vx-th vx-th-env is-prod" } else { "vx-th vx-th-env" } role="columnheader" title=e.name.clone()>
                                    {e.slug.clone()}
                                    {e.protected.then(|| view! { <svg class="vx-icon" viewBox="0 0 24 24" role="img" aria-label="Protected" style="width: 14px; height: 14px;"><path d="M5 11h14v10H5zM8 11V7a4 4 0 0 1 8 0v4"></path></svg> })}
                                    {ro.then(|| view! { <span class="vx-ro">"view only"</span> })}
                                </div>
                            }
                        }).collect_view()}
                    </div>
                    <For each=move || rows.get() key=|f| f.name.clone() let(f)>
                        <MatrixRow
                            f=f
                            project=project
                            envs=envs
                            grid=grid
                            cells=cells
                            pending=pending
                            selection=selection
                            flash=flash
                            linked=linked_names
                            on_toggle=Callback::new(move |(feature, env, to, shift): (String, String, bool, bool)| on_toggle(feature, env, to, shift))
                        />
                    </For>
                    <Show when=move || rows.with(Vec::is_empty)>
                        <div class="vx-empty">"No flags match these filters."</div>
                    </Show>
                </div>
            </Show>
            <p class="vx-p ln-muted">
                "Off-state values are kept, so a flag comes back with the value it had. "
                "Chips in a cell: "<span class="vx-ov">"+N seg"</span>" = segment overrides, "<span class="vx-ov">"N id"</span>" = identity overrides. Shift+click switches to change several cells at once."
            </p>
        </div>

        <Show when=move || selection.with(|s| !s.is_empty())>
            <div style="position: fixed; right: 24px; bottom: 24px; z-index: 25; display: flex; gap: 8px;" class="vx-enter">
                <Button on_click=Callback::new(move |_| selection.set(vec![]))>"Clear"</Button>
                <button type="button" class="ln-btn ln-btn-primary" on:click=open_selection>
                    <span class="ln-btn-text">{move || format!("Change {} cells", selection.with(Vec::len))}</span>
                </button>
            </div>
        </Show>

        <Dialog open=Signal::derive(move || ask.with(Option::is_some)) eyebrow=eyebrow title=dialog_title on_close=close_dialog wide=true>
            {move || {
                let ops = ask.get().unwrap_or_default();
                let multi = ops.len() > 1;
                let first = ops.first().cloned();
                let linked_ops = ops.iter().skip(1).cloned().collect::<Vec<_>>();
                view! {
                    <div class="vx-col g16">
                        {match (multi, first.clone()) {
                            (false, Some(o)) => view! {
                                <p class="vx-p" style="color: var(--ink-muted);">
                                    "Live users in "<span class="ln-mono" style="color: var(--ink);">{o.env.clone()}</span>
                                    " get the new state within 5 seconds. You can undo it from the toast or the audit log."
                                </p>
                                <Diff lines=vec![(format!("enabled: {}", o.from), format!("enabled: {}", o.to))]/>
                            }.into_any(),
                            _ => view! {
                                <p class="vx-p" style="color: var(--ink-muted);">"All changes are written in one transaction. If any write fails, nothing changes."</p>
                                <OpsTable ops=ops.clone() show_all=Signal::derive(move || also_linked.get())/>
                            }.into_any(),
                        }}
                        {(!linked_ops.is_empty() && first.as_ref().is_some_and(|f| f.project == project.get_untracked()) && ops.iter().all(|o| o.feature == ops[0].feature)).then(|| {
                            let names = crate::state::join_human(&linked_ops.iter().map(|o| format!("{} · {}", o.project_name, o.env_name)).collect::<Vec<_>>());
                            view! {
                                <label class="vx-check-row">
                                    <input type="checkbox" prop:checked=move || also_linked.get() on:change=move |ev| also_linked.set(event_target_checked(&ev))/>
                                    <span>"Also change "<span class="ln-mono">{first.clone().map(|f| f.feature).unwrap_or_default()}</span>" in "{names}</span>
                                </label>
                            }
                        })}
                        <div class="ln-row">
                            <span class="vx-chip">{move || {
                                let n = if also_linked.get() { ask.with(|a| a.as_ref().map(Vec::len).unwrap_or(0)) } else { 1 };
                                let vs: Vec<String> = ask.with(|a| a.as_ref().map(|ops| ops.iter().take(n).map(|o| format!("v{}", o.version)).collect()).unwrap_or_default());
                                format!("If-Match: {}", vs.join(", "))
                            }}</span>
                            <span class="vx-chip">"No approval needed"</span>
                        </div>
                        <Show when=move || needs_comment.get()>
                            <TextField
                                label="Comment"
                                value=comment
                                placeholder="Why are you changing this?"
                                helper="Required in protected environments. Shown in the audit log."
                            />
                        </Show>
                        <div class="ln-dialog-actions">
                            <Button on_click=close_dialog>"Cancel"</Button>
                            <Button variant="primary" loading=saving disabled=no_comment on_click=Callback::new(move |_| confirm())>
                                {move || {
                                    let ops = ask.get().unwrap_or_default();
                                    let n = if also_linked.get() { ops.len() } else { 1.min(ops.len()) };
                                    match ops.first() {
                                        Some(o) if n == 1 => format!("{} in {}", if o.to { "Enable" } else { "Disable" }, o.env),
                                        Some(o) if ops.iter().all(|x| x.to == o.to) => format!("{} in {n} environments", if o.to { "Enable" } else { "Disable" }),
                                        _ => format!("Apply {n} changes"),
                                    }
                                }}
                            </Button>
                        </div>
                    </div>
                }
            }}
        </Dialog>
    }
}

fn group_title(g: &str) -> String {
    g.split('-')
        .map(util::role_title)
        .collect::<Vec<_>>()
        .join(" ")
}

#[component]
fn OpsTable(ops: Vec<Op>, show_all: Signal<bool>) -> impl IntoView {
    let one_flag = ops.iter().all(|o| o.feature == ops[0].feature);
    let cols = if one_flag {
        "grid-template-columns: 1fr 1fr 96px;"
    } else {
        "grid-template-columns: 1fr 1fr 1fr 96px;"
    };
    view! {
        <div class="vx-sheet" role="table" aria-label="Changes">
            <div class="vx-tr" role="row" style=cols>
                <div class="vx-th" role="columnheader">"Project"</div>
                {(!one_flag).then(|| view! { <div class="vx-th" role="columnheader">"Flag"</div> })}
                <div class="vx-th" role="columnheader">"Environment"</div>
                <div class="vx-th" role="columnheader">"Enabled"</div>
            </div>
            {ops.into_iter().enumerate().map(|(i, o)| view! {
                <Show when=move || i == 0 || show_all.get()>
                    <div class="vx-tr" role="row" style=cols>
                        <div class="vx-td vx-sm" role="cell">{o.project_name.clone()}</div>
                        {(!one_flag).then(|| view! { <div class="vx-td ln-mono" role="cell" style="overflow: hidden; text-overflow: ellipsis;">{o.feature.clone()}</div> })}
                        <div class="vx-td" role="cell">
                            <span class="ln-mono">{o.env_name.clone()}</span>
                            {o.protected.then(|| view! { " " <Icon name="lock" size=12/> })}
                        </div>
                        <div class="vx-td ln-mono" role="cell">
                            <span class="vx-del">{if o.from { "on" } else { "off" }}</span>" → "<span class="vx-add">{if o.to { "on" } else { "off" }}</span>
                        </div>
                    </div>
                </Show>
            }).collect_view()}
        </div>
    }
}

#[component]
#[allow(clippy::too_many_arguments)]
fn MatrixRow(
    f: MatrixFeature,
    project: Memo<String>,
    envs: Memo<Vec<MatrixEnv>>,
    grid: Memo<String>,
    cells: StoredValue<HashMap<CellKey, RwSignal<MatrixCell>>>,
    pending: RwSignal<Option<CellKey>>,
    selection: RwSignal<Vec<Op>>,
    flash: RwSignal<(String, u64)>,
    linked: Memo<BTreeMap<String, Vec<String>>>,
    on_toggle: Callback<(String, String, bool, bool)>,
) -> impl IntoView {
    let s = session();
    let navigate = use_navigate();
    let name = f.name.clone();
    let days = util::days_since(f.last_changed_at.as_deref()).unwrap_or(0);
    let owner_id = f.owners.first().copied();
    let owner = Signal::derive(move || {
        let _ = s.members.get();
        owner_id
            .map(|id| s.member_name(id))
            .unwrap_or_else(|| "—".into())
    });
    let n1 = name.clone();
    let row_class = move || {
        let (fl, tick) = flash.get();
        if fl == n1 && tick > 0 {
            if tick % 2 == 1 {
                "vx-tr vx-matrix ln-flagrow is-flash"
            } else {
                "vx-tr vx-matrix ln-flagrow is-flash-alt"
            }
        } else {
            "vx-tr vx-matrix ln-flagrow"
        }
    };
    let n2 = name.clone();
    let other_projects = move || {
        let p = project.get();
        linked.with(|l| {
            l.get(&n2)
                .map(|v| v.iter().filter(|x| **x != p).cloned().collect::<Vec<_>>())
                .unwrap_or_default()
        })
    };
    let href = format!("/p/{}/flags/{}", project.get_untracked(), api::enc(&name));
    view! {
        <div class=row_class role="row" style=move || grid.get()>
            <div class="vx-td" role="cell" style="display: flex; flex-direction: column; gap: 4px;">
                <div style="display: flex; align-items: center; gap: 8px; flex-wrap: wrap;">
                    <a href=href.clone() class="ln-mono" style="font-weight: 600;">{name.clone()}</a>
                    {(days >= 30).then(|| view! { <StatusBadge status="stale">{format!("Stale · {days}d")}</StatusBadge> })}
                    {f.archived.then(|| view! { <StatusBadge status="archived">"Archived"</StatusBadge> })}
                </div>
                <span class="ln-muted">{f.description.clone().unwrap_or_default()}</span>
                <div style="display: flex; gap: 6px; flex-wrap: wrap;">
                    <span class="vx-chip">{util::kind_label(&f.value_kind)}</span>
                    {move || other_projects().into_iter().map(|p| view! { <span class="vx-chip">{format!("+ {p} project")}</span> }).collect_view()}
                </div>
            </div>
            <div class="vx-td" role="cell" style="display: flex; align-items: center; gap: 8px; border-left: 1px solid var(--rule); align-self: stretch;">
                <Avatar name=owner/>
                <span class="ln-muted vx-sm">{util::ago(f.last_changed_at.as_deref())}</span>
            </div>
            {move || envs.get().into_iter().map(|e| {
                let key = (name.clone(), e.slug.clone());
                let sig = cells.with_value(|m| m.get(&key).copied());
                let Some(sig) = sig else {
                    return view! { <div class="vx-cell" role="cell"><span class="vx-val">"—"</span></div> }.into_any();
                };
                let kind = f.value_kind.clone();
                let can = s.can_env(&project.get_untracked(), &e.slug, "state.toggle");
                let reason = (!can).then(|| format!("You are {} in {}", s.env_role(&project.get_untracked(), &e.slug), e.slug));
                let (k1, k2, k3) = (key.clone(), key.clone(), key.clone());
                let (fname, eslug) = (name.clone(), e.slug.clone());
                let nav = navigate.clone();
                let detail = format!("{href}?env={}", e.slug);
                view! {
                    <div
                        class="vx-cell"
                        role="cell"
                        style=move || selection.with(|sel| sel.iter().any(|o| o.feature == k3.0 && o.env == k3.1)).then_some("box-shadow: inset 0 0 0 2px var(--signal);")
                        on:click=move |ev| {
                            // Shift+click on the cell (incl. the switch) selects it for a multi-cell change.
                            if ev.shift_key() && can {
                                ev.prevent_default();
                                ev.stop_propagation();
                                on_toggle.run((fname.clone(), eslug.clone(), !sig.get_untracked().enabled, true));
                            }
                        }
                    >
                        <Switch
                            checked=Signal::derive(move || sig.with(|c| c.enabled))
                            pending=Signal::derive(move || pending.with(|p| p.as_ref() == Some(&k1)))
                            disabled=!can
                            reason=reason.unwrap_or_default()
                            label=format!("Toggle {} in {}", key.0, key.1)
                            on_change=Callback::new(move |to: bool| on_toggle.run((k2.0.clone(), k2.1.clone(), to, false)))
                        />
                        <button type="button" class="vx-cellval" title="Open on the flag page" on:click=move |_| nav(&detail, Default::default())>
                            <span
                                class=move || if sig.with(|c| c.enabled) { "vx-val is-on" } else { "vx-val" }
                                title=move || sig.with(|c| util::json_summary(&c.value))
                            >
                                {move || sig.with(|c| util::value_label(&kind, c.enabled, &c.value))}
                            </span>
                        </button>
                        {move || {
                            let c = sig.get();
                            let mut chips = vec![];
                            if c.segment_overrides > 0 {
                                chips.push(format!("+{} seg", c.segment_overrides));
                            }
                            if c.identity_overrides > 0 {
                                chips.push(format!("{} id", c.identity_overrides));
                            }
                            chips.into_iter().map(|ch| view! { <span class="vx-ov">{ch}</span> }).collect_view()
                        }}
                    </div>
                }.into_any()
            }).collect_view()}
        </div>
    }
}
