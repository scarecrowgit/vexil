//! Flag page (boards "Flag page", "Flag page as Toggler", "Flag page as Viewer").

use super::{ConfirmProtected, ConfirmReq, ValueEditor, project_param};
use crate::api::{self, ApiError, Method, types::*};
use crate::ds::*;
use crate::preview;
use crate::state::{session, toasts};
use crate::util;
use leptos::prelude::*;
use leptos_router::NavigateOptions;
use leptos_router::hooks::{use_navigate, use_params_map, use_query_map};
use serde_json::{Value, json};

#[component]
pub fn FlagPage() -> impl IntoView {
    let project = project_param();
    let params = use_params_map();
    let feature_name = Memo::new(move |_| params.read().get("feature").unwrap_or_default());
    let query = use_query_map();
    let navigate = use_navigate();
    let s = session();
    let t = toasts();

    let feature = RwSignal::new(None::<Feature>);
    let error = RwSignal::new(None::<String>);
    let env = RwSignal::new(query.with_untracked(|q| q.get("env")).unwrap_or_default());
    let state = RwSignal::new(None::<FeatureState>);
    let id_ovs = RwSignal::new(Vec::<IdentityOverride>::new());
    let segments = RwSignal::new(Vec::<Segment>::new());
    let history = RwSignal::new(Vec::<AuditEvent>::new());
    let refresh = RwSignal::new(0u64);
    let flash = RwSignal::new(0u64);
    let draft = RwSignal::new(String::new());
    let saving = RwSignal::new(false);
    let confirm = RwSignal::new(None::<ConfirmReq>);
    let other_projects = RwSignal::new(Vec::<String>::new());

    // Feature + states.
    Effect::new(move |_| {
        let (p, f) = (project.get(), feature_name.get());
        let _ = (refresh.get(), t.reverted.get());
        leptos::task::spawn_local(async move {
            match api::get::<Feature>(&format!(
                "/projects/{}/features/{}",
                api::enc(&p),
                api::enc(&f)
            ))
            .await
            {
                Ok(feat) => {
                    if env.get_untracked().is_empty()
                        || !feat
                            .states
                            .iter()
                            .any(|s| s.environment == env.get_untracked())
                    {
                        let first = feat
                            .states
                            .iter()
                            .find(|s| s.environment.ends_with("prod"))
                            .or(feat.states.first())
                            .map(|s| s.environment.clone());
                        env.set(first.unwrap_or_default());
                    }
                    feature.set(Some(feat));
                }
                Err(e) => error.set(Some(e.message())),
            }
            if let Ok(sg) =
                api::get::<Page<Segment>>(&format!("/projects/{}/segments", api::enc(&p))).await
            {
                segments.set(sg.items);
            }
            let mut ids = vec![];
            let envs: Vec<String> = s
                .project(&p)
                .map(|x| x.environments.into_iter().map(|e| e.slug).collect())
                .unwrap_or_default();
            for e in envs {
                if let Ok(pg) = api::get::<Page<IdentityOverride>>(&format!(
                    "/projects/{}/features/{}/states/{}/identity-overrides",
                    api::enc(&p),
                    api::enc(&f),
                    api::enc(&e)
                ))
                .await
                {
                    ids.extend(pg.items.into_iter().map(|mut o| {
                        o.environment = e.clone();
                        o
                    }));
                }
            }
            id_ovs.set(ids);
            if let Ok(h) = api::get::<Page<AuditEvent>>(&format!(
                "/audit?project={}&feature={}&limit=5",
                api::enc(&p),
                api::enc(&f)
            ))
            .await
            {
                history.set(h.items);
            }
            let mut others = vec![];
            for op in s
                .projects
                .get_untracked()
                .into_iter()
                .filter(|x| x.slug != p)
            {
                // Substring search, then an exact-name check: no 404s for projects without the flag.
                let url = format!(
                    "/projects/{}/features?q={}&archived=all&limit=50",
                    api::enc(&op.slug),
                    api::enc(&f)
                );
                if let Ok(pg) = api::get::<Page<Feature>>(&url).await
                    && pg.items.iter().any(|x| x.name == f)
                {
                    others.push(op.slug);
                }
            }
            other_projects.set(others);
        });
    });
    // State of the selected environment (with segment overrides).
    Effect::new(move |_| {
        let (p, f, e) = (project.get(), feature_name.get(), env.get());
        let _ = (refresh.get(), t.reverted.get());
        if e.is_empty() {
            return;
        }
        leptos::task::spawn_local(async move {
            if let Ok(st) = api::get::<FeatureState>(&format!(
                "/projects/{}/features/{}/states/{}",
                api::enc(&p),
                api::enc(&f),
                api::enc(&e)
            ))
            .await
            {
                let kind = feature
                    .with_untracked(|f| f.as_ref().map(|f| f.value_kind.clone()))
                    .unwrap_or_default();
                draft.set(util::value_to_input(&kind, &st.value));
                state.set(Some(st));
            }
        });
    });
    // Keep ?env= in the URL.
    {
        let navigate = navigate.clone();
        Effect::new(move |prev: Option<String>| {
            let e = env.get();
            if prev.is_some_and(|p| p != e) {
                navigate(
                    &format!(
                        "/p/{}/flags/{}?env={}",
                        project.get_untracked(),
                        api::enc(&feature_name.get_untracked()),
                        e
                    ),
                    NavigateOptions {
                        replace: true,
                        scroll: false,
                        ..Default::default()
                    },
                );
            }
            e
        });
    }

    let kind = Memo::new(move |_| {
        feature.with(|f| f.as_ref().map(|f| f.value_kind.clone()).unwrap_or_default())
    });
    let env_meta = move |e: &str| {
        s.project(&project.get_untracked())
            .and_then(|p| p.environments.into_iter().find(|x| x.slug == e))
    };
    let protected = Memo::new(move |_| env_meta(&env.get()).is_some_and(|e| e.protected));
    let can = move |perm: &'static str| {
        Signal::derive(move || {
            let _ = s.perms.get();
            s.can_env(&project.get(), &env.get(), perm)
        })
    };
    let can_toggle = can("state.toggle");
    let can_value = can("state.edit_value");
    let can_segov = can("segment_override.write");
    let can_idov = can("identity_override.write");
    let can_archive = Signal::derive(move || {
        let _ = s.perms.get();
        s.can_project(&project.get(), "feature.archive")
    });

    let tabs = Signal::derive(move || {
        let names = feature.with(|f| {
            f.as_ref()
                .map(|f| {
                    f.states
                        .iter()
                        .map(|s| s.environment.clone())
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        });
        let order: Vec<Environment> = s
            .project(&project.get())
            .map(|p| p.environments)
            .unwrap_or_default();
        order
            .into_iter()
            .filter(|e| names.contains(&e.slug))
            .map(|e| TabItem {
                id: e.slug.clone(),
                label: e.slug,
                protected: e.protected,
                count: None,
            })
            .collect::<Vec<_>>()
    });

    let notice = Memo::new(move |_| {
        let _ = s.perms.get();
        let p = project.get();
        let role = s.project_role(&p);
        let envs: Vec<String> = s
            .project(&p)
            .map(|x| x.environments.into_iter().map(|e| e.slug).collect())
            .unwrap_or_default();
        let w: Vec<String> = envs
            .iter()
            .filter(|e| s.can_env(&p, e, "state.toggle"))
            .cloned()
            .collect();
        let ro: Vec<String> = envs.iter().filter(|e| !w.contains(e)).cloned().collect();
        match role.as_str() {
            "owner" | "admin" => None,
            "editor" if !ro.is_empty() => Some(format!("Editor in {}. {} {} view only for you.", crate::state::join_human(&w), crate::state::join_human(&ro), if ro.len() == 1 { "is" } else { "are" })),
            "editor" => None,
            "toggler" => Some("Toggler: you can change enabled, the value and identity overrides. Segment overrides and archiving need Editor.".to_string()),
            _ => Some("Read only. Ask a project Admin for Editor or Toggler access.".to_string()),
        }
    });

    // ── writes ──
    let patch_state = move |body: Value, comment: Option<String>, msg: String| {
        let Some(st) = state.get_untracked() else {
            return;
        };
        let (p, f, e) = (
            project.get_untracked(),
            feature_name.get_untracked(),
            env.get_untracked(),
        );
        let mut body = body;
        if let Some(c) = comment {
            body["comment"] = json!(c);
        }
        saving.set(true);
        leptos::task::spawn_local(async move {
            let r = api::send::<FeatureState>(
                Method::Patch,
                &format!(
                    "/projects/{}/features/{}/states/{}",
                    api::enc(&p),
                    api::enc(&f),
                    api::enc(&e)
                ),
                body,
                Some(st.version),
            )
            .await;
            saving.set(false);
            confirm.set(None);
            match r {
                Ok((_, resp)) => {
                    flash.update(|n| *n += 1);
                    t.undoable(msg, resp.audit_group);
                    refresh.update(|n| *n += 1);
                }
                Err(e) => {
                    t.error(&e);
                    if matches!(e, ApiError::VersionMismatch { .. }) {
                        refresh.update(|n| *n += 1);
                    }
                }
            }
        });
    };

    let on_toggle = Callback::new(move |to: bool| {
        let f = feature_name.get_untracked();
        let e = env.get_untracked();
        let msg = format!("{f} {} in {e}", if to { "enabled" } else { "disabled" });
        if protected.get_untracked() {
            confirm.set(Some(ConfirmReq {
                title: format!("{} {f} in {e}?", if to { "Enable" } else { "Disable" }),
                env: e.clone(),
                lines: vec![(format!("enabled: {}", !to), format!("enabled: {to}"))],
                cta: format!("{} in {e}", if to { "Enable" } else { "Disable" }),
                on_confirm: Callback::new(move |c: String| {
                    patch_state(json!({"enabled": to}), Some(c), msg.clone())
                }),
            }));
        } else {
            patch_state(json!({"enabled": to}), None, msg);
        }
    });

    let dirty = Memo::new(move |_| {
        state.with(|st| {
            st.as_ref().is_some_and(|st| {
                util::input_to_value(&kind.get(), &draft.get())
                    .ok()
                    .is_some_and(|v| v != st.value)
            })
        })
    });
    let draft_valid = Memo::new(move |_| util::input_to_value(&kind.get(), &draft.get()).is_ok());
    let save_label = Signal::derive(move || {
        let e = env.get();
        let v = match kind.get().as_str() {
            "percent" => format!("Set {}% in {e}", draft.get()),
            _ => format!("Save value in {e}"),
        };
        if protected.get() {
            format!("{v}…")
        } else {
            v
        }
    });
    let save_value = Callback::new(move |_| {
        let Ok(v) = util::input_to_value(&kind.get_untracked(), &draft.get_untracked()) else {
            return;
        };
        let before = state
            .with_untracked(|s| s.as_ref().map(|s| s.value.clone()))
            .unwrap_or_default();
        let f = feature_name.get_untracked();
        let e = env.get_untracked();
        let shown = util::value_label(&kind.get_untracked(), true, &v);
        let msg = format!("{f} set to {shown} in {e}");
        if protected.get_untracked() {
            let v2 = v.clone();
            confirm.set(Some(ConfirmReq {
                title: format!("Set {f} to {shown} in {e}?"),
                env: e.clone(),
                lines: vec![(
                    format!("value: {}", util::json_summary(&before)),
                    format!("value: {}", util::json_summary(&v)),
                )],
                cta: format!("Set {shown} in {e}"),
                on_confirm: Callback::new(move |c: String| {
                    patch_state(json!({"value": v2.clone()}), Some(c), msg.clone())
                }),
            }));
        } else {
            patch_state(json!({"value": v}), None, msg);
        }
    });

    let copy_key = Callback::new(move |_| {
        util::copy(&feature_name.get_untracked());
        t.info("Key copied.");
    });
    let archive = Callback::new(move |_| {
        let (p, f) = (project.get_untracked(), feature_name.get_untracked());
        let archived = feature.with_untracked(|x| x.as_ref().is_some_and(|x| x.archived));
        leptos::task::spawn_local(async move {
            let op = if archived { "unarchive" } else { "archive" };
            match api::write(
                Method::Post,
                &format!("/projects/{}/features/{}/{op}", api::enc(&p), api::enc(&f)),
                Some(json!({})),
                None,
            )
            .await
            {
                Ok(r) => {
                    t.undoable(
                        format!("{f} {op}d. SDKs still get it unchanged."),
                        r.audit_group,
                    );
                    refresh.update(|n| *n += 1);
                }
                Err(e) => t.error(&e),
            }
        });
    });

    // ── segment overrides ──
    let seg_rows = Memo::new(move |_| {
        state.with(|s| {
            s.as_ref()
                .map(|s| s.segment_overrides.clone())
                .unwrap_or_default()
        })
    });
    let seg_rule = move |name: &str| {
        segments.with(|sg| {
            sg.iter()
                .find(|s| s.name == name)
                .map(|s| preview::summary(&s.rules))
                .unwrap_or_default()
        })
    };
    let reorder = move |name: String, delta: i64| {
        let mut order: Vec<String> = seg_rows
            .get_untracked()
            .into_iter()
            .map(|o| o.segment)
            .collect();
        let Some(i) = order.iter().position(|x| *x == name) else {
            return;
        };
        let j = i as i64 + delta;
        if j < 0 || j as usize >= order.len() {
            return;
        }
        order.swap(i, j as usize);
        let (p, f, e) = (
            project.get_untracked(),
            feature_name.get_untracked(),
            env.get_untracked(),
        );
        leptos::task::spawn_local(async move {
            let path = format!(
                "/projects/{}/features/{}/states/{}/segment-overrides/reorder",
                api::enc(&p),
                api::enc(&f),
                api::enc(&e)
            );
            match api::write(Method::Post, &path, Some(json!({"order": order})), None).await {
                Ok(r) => {
                    t.undoable("Segment override order changed", r.audit_group);
                    refresh.update(|n| *n += 1);
                }
                Err(e) => t.error(&e),
            }
        });
    };
    let delete_seg = move |name: String, version: i64| {
        let (p, f, e) = (
            project.get_untracked(),
            feature_name.get_untracked(),
            env.get_untracked(),
        );
        leptos::task::spawn_local(async move {
            let path = format!(
                "/projects/{}/features/{}/states/{}/segment-overrides/{}",
                api::enc(&p),
                api::enc(&f),
                api::enc(&e),
                api::enc(&name)
            );
            match api::write(Method::Delete, &path, None, Some(version)).await {
                Ok(r) => {
                    t.undoable(
                        format!("Segment override {name} removed in {e}"),
                        r.audit_group,
                    );
                    refresh.update(|n| *n += 1);
                }
                Err(e) => t.error(&e),
            }
        });
    };
    let add_seg_open = RwSignal::new(false);
    let new_seg = RwSignal::new(String::new());
    let new_seg_on = RwSignal::new(true);
    let new_seg_val = RwSignal::new(String::new());
    let add_seg = Callback::new(move |_| {
        let (p, f, e) = (
            project.get_untracked(),
            feature_name.get_untracked(),
            env.get_untracked(),
        );
        let seg = new_seg.get_untracked();
        let v = util::input_to_value(&kind.get_untracked(), &new_seg_val.get_untracked())
            .unwrap_or(Value::Null);
        leptos::task::spawn_local(async move {
            let path = format!(
                "/projects/{}/features/{}/states/{}/segment-overrides/{}",
                api::enc(&p),
                api::enc(&f),
                api::enc(&e),
                api::enc(&seg)
            );
            match api::write(Method::Put, &path, Some(json!({"enabled": new_seg_on.get_untracked(), "value": v, "comment": "Added from the flag page"})), None).await {
                Ok(r) => {
                    add_seg_open.set(false);
                    t.undoable(format!("Segment override {seg} added in {e}"), r.audit_group);
                    refresh.update(|n| *n += 1);
                }
                Err(e) => t.error(&e),
            }
        });
    });

    // ── identity overrides ──
    let add_id_open = RwSignal::new(false);
    let new_ident = RwSignal::new(String::new());
    let new_id_on = RwSignal::new(true);
    let new_id_val = RwSignal::new(String::new());
    let new_id_comment = RwSignal::new(String::new());
    let new_id_exp = RwSignal::new("7".to_string());
    let add_id = Callback::new(move |_| {
        let (p, f, e) = (
            project.get_untracked(),
            feature_name.get_untracked(),
            env.get_untracked(),
        );
        let ident = new_ident.get_untracked().trim().to_string();
        if ident.is_empty() {
            return;
        }
        let v = util::input_to_value(&kind.get_untracked(), &new_id_val.get_untracked())
            .unwrap_or(Value::Null);
        let exp = new_id_exp.get_untracked();
        let expires =
            (exp != "never").then(|| util::iso_in_days(exp.parse::<f64>().unwrap_or(7.0)));
        leptos::task::spawn_local(async move {
            let path = format!(
                "/projects/{}/features/{}/states/{}/identity-overrides/{}",
                api::enc(&p),
                api::enc(&f),
                api::enc(&e),
                api::enc(&ident)
            );
            let body = json!({"enabled": new_id_on.get_untracked(), "value": v, "comment": new_id_comment.get_untracked(), "expires_at": expires});
            match api::write(Method::Put, &path, Some(body), None).await {
                Ok(r) => {
                    add_id_open.set(false);
                    new_ident.set(String::new());
                    t.undoable(
                        format!("Identity override for {ident} set in {e}"),
                        r.audit_group,
                    );
                    refresh.update(|n| *n += 1);
                }
                Err(e) => t.error(&e),
            }
        });
    });
    let delete_id = move |o: IdentityOverride| {
        let (p, f) = (project.get_untracked(), feature_name.get_untracked());
        leptos::task::spawn_local(async move {
            let path = format!(
                "/projects/{}/features/{}/states/{}/identity-overrides/{}",
                api::enc(&p),
                api::enc(&f),
                api::enc(&o.environment),
                api::enc(&o.identifier)
            );
            match api::write(Method::Delete, &path, None, Some(o.version)).await {
                Ok(r) => {
                    t.undoable(
                        format!("Identity override for {} removed", o.identifier),
                        r.audit_group,
                    );
                    refresh.update(|n| *n += 1);
                }
                Err(e) => t.error(&e),
            }
        });
    };

    let kind_chip = move || match kind.get().as_str() {
        "percent" => "percent · 0–100".to_string(),
        k => util::kind_label(k).to_string(),
    };
    let project_name = move || {
        s.project(&project.get())
            .map(|p| p.name)
            .unwrap_or_default()
    };
    let segment_opts = Signal::derive(move || {
        segments
            .get()
            .into_iter()
            .map(|s| (s.name.clone(), s.name))
            .collect::<Vec<_>>()
    });
    let pct_help = Signal::derive(move || {
        match kind.get().as_str() {
        "percent" => "Changing the percent moves people between groups: A/B analytics rebuilds groups from events, so this is safe mid-test.".to_string(),
        "json" => "Must be valid JSON. The Admin API checks it against the value schema on save.".to_string(),
        _ => String::new(),
    }
    });
    let value_label = Signal::derive(move || match kind.get().as_str() {
        "percent" => "Percent".to_string(),
        "json" => "Value (JSON)".to_string(),
        _ => "Value".to_string(),
    });

    view! {
        {move || error.get().map(|e| view! { <div class="vx-sheet vx-pad vx-bad">{e}</div> })}
        <Show when=move || feature.with(Option::is_some) fallback=|| view! { <Skeleton rows=6/> }>
            {move || feature.get().map(|f| {
                let archived = f.archived;
                view! {
                    <div class="vx-head">
                        <div style="display: flex; flex-direction: column; gap: 8px; min-width: 0;">
                            <p class="ln-label"><a href=format!("/p/{}/flags", project.get_untracked()) style="color: var(--ink-muted);">"Flags"</a>" / "{project_name}</p>
                            <h1 style="margin: 0; font: 600 32px/40px var(--font-mono); letter-spacing: -0.02em; overflow-wrap: anywhere;">{f.name.clone()}</h1>
                            <div class="ln-row">
                                {if archived {
                                    view! { <StatusBadge status="archived">"Archived"</StatusBadge> }.into_any()
                                } else {
                                    view! { <StatusBadge status="live">"Live"</StatusBadge> }.into_any()
                                }}
                                <span class="vx-chip">{kind_chip}</span>
                                {move || other_projects.get().into_iter().map(|p| view! { <span class="vx-chip">{format!("+ {p} project")}</span> }).collect_view()}
                                {f.legacy_name.then(|| view! { <span class="vx-chip vx-warn">"legacy name"</span> })}
                                <span class="vx-chip">{format!("v{}", f.version)}</span>
                            </div>
                        </div>
                        <div class="ln-row">
                            <Button variant="ghost" on_click=copy_key>"Copy key"</Button>
                            <Show when=move || can_archive.get()>
                                <Button on_click=archive>{if archived { "Unarchive flag" } else { "Archive flag" }}</Button>
                            </Show>
                        </div>
                    </div>
                    {archived.then(|| view! {
                        <div class="vx-sheet vx-strip vx-sm">
                            <StatusBadge status="archived">"Archived"</StatusBadge>
                            <span class="vx-strip-text">{format!(
                                "Still served to SDKs unchanged. Can be deleted after {}.",
                                f.deletable_after.as_deref().map(util::short_time).unwrap_or_else(|| "30 days".into())
                            )}</span>
                        </div>
                    })}
                }
            })}
            {move || notice.get().map(|n| view! {
                <div class="vx-sheet vx-reveal vx-sm" style="padding: 12px 16px; display: flex; gap: 12px; align-items: center; color: var(--ink-muted);">
                    <Icon name="lock"/>
                    <span>{n}</span>
                </div>
            })}
            <div class="vx-split">
                <div style="flex: 999 1 600px; min-width: 0; display: flex; flex-direction: column; gap: 32px;">
                    <section class="vx-section">
                        <h2 class="vx-h3">"State"</h2>
                        <EnvTabs items=tabs value=env/>
                        <div
                            class=move || match flash.get() { 0 => "vx-sheet", n if n % 2 == 1 => "vx-sheet vx-flash", _ => "vx-sheet vx-flash-alt" }
                            style="padding: 24px; display: flex; flex-direction: column; gap: 20px;"
                        >
                            {move || state.get().map(|st| {
                                let when = st.updated_at.as_deref().map(|x| util::ago(Some(x))).unwrap_or_default();
                                let by = st.updated_by.as_ref().map(|a| a.name.clone()).unwrap_or_default();
                                view! {
                                    <div style="display: flex; flex-wrap: wrap; justify-content: space-between; gap: 16px; align-items: center;">
                                        <Switch
                                            checked=st.enabled
                                            pending=Signal::derive(move || saving.get() && confirm.with(Option::is_none))
                                            disabled=Signal::derive(move || !can_toggle.get())
                                            show_label=true
                                            label=format!("Enabled in {}", st.environment)
                                            on_change=on_toggle
                                        />
                                        <span class="ln-muted">{format!("Updated {when} by {by} · v{}", st.version)}</span>
                                    </div>
                                }
                            })}
                            <ValueEditor kind=kind text=draft disabled=Signal::derive(move || !can_value.get()) label=value_label help=pct_help/>
                            <Show when=move || kind.get() != "boolean_only">
                                <div style="display: flex; justify-content: flex-end; gap: 8px;">
                                    <Button disabled=Signal::derive(move || !dirty.get()) on_click=Callback::new(move |_| {
                                        let v = state.with_untracked(|s| s.as_ref().map(|s| s.value.clone())).unwrap_or_default();
                                        draft.set(util::value_to_input(&kind.get_untracked(), &v));
                                    })>"Discard"</Button>
                                    <Button
                                        variant="primary"
                                        loading=Signal::derive(move || saving.get() && confirm.with(Option::is_none))
                                        disabled=Signal::derive(move || !can_value.get() || !dirty.get() || !draft_valid.get())
                                        on_click=save_value
                                    >{move || save_label.get()}</Button>
                                </div>
                            </Show>
                        </div>
                    </section>

                    <section class="vx-section">
                        <div class="vx-head">
                            <h2 class="vx-h3">{move || format!("Segment overrides · {}", env.get())}</h2>
                            <Show when=move || can_segov.get()>
                                <Button small=true on_click=Callback::new(move |_| {
                                    new_seg.set(segments.with_untracked(|s| s.first().map(|s| s.name.clone()).unwrap_or_default()));
                                    new_seg_val.set(draft.get_untracked());
                                    add_seg_open.set(true);
                                })>"Add segment override"</Button>
                            </Show>
                        </div>
                        <div class="vx-sheet vx-scroll" role="table" aria-label="Segment overrides">
                            <div class="vx-tr" role="row" style="grid-template-columns: 72px 1.2fr 90px 1.3fr 1.3fr 112px; min-width: 640px;">
                                <div class="vx-th" role="columnheader">"Priority"</div>
                                <div class="vx-th" role="columnheader">"Segment"</div>
                                <div class="vx-th" role="columnheader">"Enabled"</div>
                                <div class="vx-th" role="columnheader">"Value"</div>
                                <div class="vx-th" role="columnheader">"Rule"</div>
                                <div class="vx-th" role="columnheader"></div>
                            </div>
                            <For each=move || seg_rows.get() key=|o| (o.segment.clone(), o.priority, o.version) let(o)>
                                {
                                    let (n1, n2, n3) = (o.segment.clone(), o.segment.clone(), o.segment.clone());
                                    let v = o.version;
                                    view! {
                                        <div class="vx-tr" role="row" style="grid-template-columns: 72px 1.2fr 90px 1.3fr 1.3fr 112px; min-width: 640px;">
                                            <div class="vx-td ln-mono" role="cell">{o.priority}</div>
                                            <div class="vx-td" role="cell"><a href=format!("/p/{}/segments/{}", project.get_untracked(), o.segment) class="ln-mono">{o.segment.clone()}</a></div>
                                            <div class="vx-td" role="cell">
                                                {if o.enabled { view! { <StatusBadge status="live">"On"</StatusBadge> }.into_any() } else { view! { <StatusBadge status="archived">"Off"</StatusBadge> }.into_any() }}
                                            </div>
                                            <div class="vx-td" role="cell">
                                                {if kind.get_untracked() == "percent" {
                                                    view! { <RolloutBar value=o.value.as_i64().unwrap_or(0)/> }.into_any()
                                                } else {
                                                    view! { <span class="ln-mono">{util::json_summary(&o.value)}</span> }.into_any()
                                                }}
                                            </div>
                                            <div class="vx-td ln-mono ln-muted vx-sm" role="cell">{let sn = o.segment.clone(); move || seg_rule(&sn)}</div>
                                            <div class="vx-td" role="cell" style="display: flex; gap: 2px;">
                                                <Show when=move || can_segov.get()>
                                                    <button type="button" class="ln-btn ln-btn-ghost ln-btn-sm" title="Move up (lower number wins)" aria-label="Move up" on:click={let n = n1.clone(); move |_| reorder(n.clone(), -1)}><Icon name="up" size=14/></button>
                                                    <button type="button" class="ln-btn ln-btn-ghost ln-btn-sm" title="Move down" aria-label="Move down" on:click={let n = n2.clone(); move |_| reorder(n.clone(), 1)}><Icon name="down" size=14/></button>
                                                    <button type="button" class="ln-btn ln-btn-ghost ln-btn-sm" title="Remove" aria-label="Remove" on:click={let n = n3.clone(); move |_| delete_seg(n.clone(), v)}><Icon name="x" size=14/></button>
                                                </Show>
                                            </div>
                                        </div>
                                    }
                                }
                            </For>
                            <Show when=move || seg_rows.with(Vec::is_empty)>
                                <div class="vx-empty vx-sm">{move || format!("No segment overrides in {}.", env.get())}</div>
                            </Show>
                        </div>
                        <p class="vx-p ln-muted vx-sm">"Evaluation order: identity override → segment override (lowest priority number wins) → environment value."</p>
                    </section>

                    <section class="vx-section">
                        <div class="vx-head">
                            <h2 class="vx-h3">"Identity overrides"</h2>
                            <Show when=move || can_idov.get()>
                                <Button small=true on_click=Callback::new(move |_| {
                                    new_id_val.set(draft.get_untracked());
                                    new_id_exp.set("7".into());
                                    add_id_open.set(true);
                                })>"Add identity override"</Button>
                            </Show>
                        </div>
                        <div class="vx-sheet vx-scroll" role="table" aria-label="Identity overrides">
                            <div class="vx-tr" role="row" style="grid-template-columns: 1.3fr 110px 90px 1.8fr 1.2fr 48px; min-width: 720px;">
                                <div class="vx-th" role="columnheader">"Identifier"</div>
                                <div class="vx-th" role="columnheader">"Env"</div>
                                <div class="vx-th" role="columnheader">"Value"</div>
                                <div class="vx-th" role="columnheader">"Comment"</div>
                                <div class="vx-th" role="columnheader">"Expires"</div>
                                <div class="vx-th" role="columnheader"></div>
                            </div>
                            <For each=move || id_ovs.get() key=|o| (o.identifier.clone(), o.environment.clone(), o.version) let(o)>
                                {
                                    let exp = util::expires(o.expires_at.as_deref());
                                    let soon = o.expires_at.as_deref().and_then(util::parse_ms).is_some_and(|t| t - util::now_ms() < 86_400_000.0);
                                    let o2 = o.clone();
                                    let can_del = s.can_env(&project.get_untracked(), &o.environment, "identity_override.write");
                                    view! {
                                        <div class="vx-tr" role="row" style="grid-template-columns: 1.3fr 110px 90px 1.8fr 1.2fr 48px; min-width: 720px;">
                                            <div class="vx-td ln-mono" role="cell">{o.identifier.clone()}</div>
                                            <div class="vx-td ln-mono" role="cell">{o.environment.clone()}</div>
                                            <div class="vx-td ln-mono" role="cell">{if o.enabled { util::json_summary(&o.value) } else { "off".into() }}</div>
                                            <div class="vx-td vx-sm" role="cell">{o.comment.clone().unwrap_or_default()}</div>
                                            <div class="vx-td vx-sm" role="cell">
                                                {if soon { view! { <StatusBadge status="stale">{exp.clone()}</StatusBadge> }.into_any() } else if o.expires_at.is_none() { view! { <span class="ln-muted">"Never"</span> }.into_any() } else { view! { <span>{exp.clone()}</span> }.into_any() }}
                                            </div>
                                            <div class="vx-td" role="cell">
                                                {can_del.then(|| view! { <button type="button" class="ln-btn ln-btn-ghost ln-btn-sm" aria-label="Remove" title="Remove" on:click=move |_| delete_id(o2.clone())><Icon name="x" size=14/></button> })}
                                            </div>
                                        </div>
                                    }
                                }
                            </For>
                            <Show when=move || id_ovs.with(Vec::is_empty)>
                                <div class="vx-empty vx-sm">"No identity overrides."</div>
                            </Show>
                        </div>
                    </section>

                    <section class="vx-section">
                        <div class="vx-head"><h2 class="vx-h3">"History"</h2><a href=move || format!("/p/{}/audit?feature={}", project.get(), feature_name.get()) class="vx-sm">"Full audit log"</a></div>
                        <For each=move || history.get() key=|h| h.id let(h)>
                            <HistoryItem h=h/>
                        </For>
                        <Show when=move || history.with(Vec::is_empty)>
                            <p class="ln-muted vx-sm">"No changes yet."</p>
                        </Show>
                    </section>
                </div>
                <aside class="vx-aside" style="gap: 24px;">
                    {move || feature.get().map(|f| view! {
                        <div class="vx-col g8">
                            <p class="ln-label">"Description"</p>
                            <p class="vx-p">{f.description.clone().filter(|d| !d.is_empty()).unwrap_or_else(|| "No description yet.".into())}</p>
                        </div>
                        <div class="vx-col g8">
                            <p class="ln-label">"Owners"</p>
                            <div class="ln-row">
                                {f.owners.iter().map(|o| view! { <span class="vx-chip" style="color: var(--ink);">{o.name.clone()}</span> }).collect_view()}
                                {f.owners.is_empty().then(|| view! { <span class="ln-muted">"None"</span> })}
                            </div>
                        </div>
                        <div class="vx-col g8">
                            <p class="ln-label">"Value schema"</p>
                            <pre class="vx-code">{match (&f.value_schema, f.value_kind.as_str()) {
                                (Some(s), _) => serde_json::to_string_pretty(s).unwrap_or_default(),
                                (None, "percent") => "{ \"type\": \"integer\",\n  \"minimum\": 0, \"maximum\": 100 }".into(),
                                (None, "int") => "{ \"type\": \"integer\" }".into(),
                                (None, "string") => "{ \"type\": \"string\", \"maxLength\": 1024 }".into(),
                                (None, "bool") => "{ \"type\": \"boolean\" }".into(),
                                (None, _) => "No value (kill switch)".into(),
                            }}</pre>
                        </div>
                        <div class="vx-col g8">
                            <p class="ln-label">"Usage · 24 h"</p>
                            <div style="display: grid; grid-template-columns: repeat(2, minmax(0, 1fr)); gap: 1px; background: var(--rule); border: 1px solid var(--rule);">
                                <div style="background: var(--surface); padding: 12px;"><div class="ln-label">"Last requested"</div><div class="ln-mono">"unknown"</div></div>
                                <div style="background: var(--surface); padding: 12px;"><div class="ln-label">"Evaluations"</div><div class="ln-mono">"unknown"</div></div>
                            </div>
                            <span class="vx-hint">"Needs VEXIL_PROMETHEUS_URL on the server."</span>
                        </div>
                        <div class="vx-col g8">
                            <p class="ln-label">"In code"</p>
                            <CodeSnippet copy=true code=if f.value_kind == "boolean_only" { format!("flagsmith.hasFeature('{}')", f.name) } else { format!("flagsmith.getValue('{}')", f.name) }/>
                        </div>
                    })}
                </aside>
            </div>
        </Show>

        <ConfirmProtected req=confirm busy=saving/>

        <Dialog open=add_seg_open title=Signal::derive(move || format!("Add segment override in {}", env.get())) on_close=Callback::new(move |_| add_seg_open.set(false))>
            <div class="vx-col g16">
                <Select label="Segment" value=new_seg options=segment_opts/>
                <Switch checked=new_seg_on show_label=true label="Enabled for this segment" on_change=Callback::new(move |v| new_seg_on.set(v))/>
                <ValueEditor kind=kind text=new_seg_val disabled=false label="Value for this segment"/>
                <p class="vx-p vx-sm ln-muted">{move || format!("Added with the lowest priority ({}); reorder it in the table.", seg_rows.with(Vec::len) + 1)}</p>
                <div class="ln-dialog-actions">
                    <Button on_click=Callback::new(move |_| add_seg_open.set(false))>"Cancel"</Button>
                    <Button variant="primary" disabled=Signal::derive(move || new_seg.with(String::is_empty)) on_click=add_seg>"Add override"</Button>
                </div>
            </div>
        </Dialog>

        <Dialog open=add_id_open title=Signal::derive(move || format!("Add identity override in {}", env.get())) on_close=Callback::new(move |_| add_id_open.set(false))>
            <div class="vx-col g16">
                <TextField label="Identifier" value=new_ident mono=true placeholder="user:184467"/>
                <Switch checked=new_id_on show_label=true label="Enabled for this identity" on_change=Callback::new(move |v| new_id_on.set(v))/>
                <ValueEditor kind=kind text=new_id_val disabled=false label="Value for this identity"/>
                <TextField label="Comment" value=new_id_comment placeholder="QA: force group B"/>
                <Select
                    label="Expires"
                    value=new_id_exp
                    options=Signal::derive(move || {
                        let mut v = vec![("1".to_string(), "In 1 day".to_string()), ("7".into(), "In 7 days".into()), ("30".into(), "In 30 days".into())];
                        if !protected.get() {
                            v.push(("never".into(), "Never".into()));
                        }
                        v
                    })
                />
                <div class="ln-dialog-actions">
                    <Button on_click=Callback::new(move |_| add_id_open.set(false))>"Cancel"</Button>
                    <Button variant="primary" disabled=Signal::derive(move || new_ident.with(|s| s.trim().is_empty())) on_click=add_id>"Add override"</Button>
                </div>
            </div>
        </Dialog>
    }
}

#[component]
pub fn HistoryItem(h: AuditEvent) -> impl IntoView {
    let via = if h.actor.kind == "token" {
        "API token"
    } else if h.actor.kind == "user" {
        "UI"
    } else {
        "system"
    };
    let what = describe(&h);
    let (minus, plus) = diff_lines(&h);
    view! {
        <div class="vx-sheet" style="padding: 16px; display: flex; flex-direction: column; gap: 10px;">
            <div style="display: flex; flex-wrap: wrap; gap: 10px; align-items: center;">
                <Avatar name=h.actor.name.clone()/>
                <span style="font-weight: 600;">{h.actor.name.clone()}</span>
                <span class="vx-chip">{via}</span>
                <span class="ln-muted">{what}</span>
                <span class="ln-muted" style="margin-left: auto;">{util::short_time(&h.at)}</span>
            </div>
            <pre class="vx-code vx-pre-wrap"><span class="vx-del">{minus}</span>"\n"<span class="vx-add">{plus}</span></pre>
            {h.comment.clone().filter(|c| !c.is_empty()).map(|c| view! { <p class="vx-p vx-sm" style="color: var(--ink-muted);">{format!("“{c}”")}</p> })}
        </div>
    }
}

/// "changed value in prod", "enabled in stage", "added identity override".
pub fn describe(h: &AuditEvent) -> String {
    let env = h
        .object
        .environment
        .clone()
        .map(|e| format!(" in {e}"))
        .unwrap_or_default();
    let before = h.before.clone().unwrap_or(Value::Null);
    let after = h.after.clone().unwrap_or(Value::Null);
    match h.action.as_str() {
        "feature_state.update" => {
            if before.get("enabled") != after.get("enabled") && after.get("enabled").is_some() {
                format!(
                    "{}{env}",
                    if after["enabled"].as_bool() == Some(true) {
                        "enabled"
                    } else {
                        "disabled"
                    }
                )
            } else {
                format!("changed value{env}")
            }
        }
        "identity_override.create" => format!("added identity override{env}"),
        "identity_override.update" => format!("changed identity override{env}"),
        "identity_override.delete" => format!("removed identity override{env}"),
        "segment_override.create" => format!("added segment override{env}"),
        "segment_override.update" => format!("changed segment override{env}"),
        "segment_override.delete" => format!("removed segment override{env}"),
        "segment_override.reorder" => format!("reordered segment overrides{env}"),
        "feature.create" => "created the flag".into(),
        "feature.archive" => "archived the flag".into(),
        "feature.unarchive" => "unarchived the flag".into(),
        "segment.update" => "changed segment rules".into(),
        "segment.create" => "created a segment".into(),
        a => a.replace(['.', '_'], " "),
    }
}

pub fn diff_lines(h: &AuditEvent) -> (String, String) {
    fn flat(v: &Option<Value>) -> Vec<(String, String)> {
        match v {
            Some(Value::Object(m)) => m
                .iter()
                .map(|(k, v)| (k.clone(), util::json_summary(v)))
                .collect(),
            Some(Value::Null) | None => vec![],
            Some(v) => vec![("value".into(), util::json_summary(v))],
        }
    }
    let b = flat(&h.before);
    let a = flat(&h.after);
    let keys: Vec<String> = {
        let mut k: Vec<String> = b.iter().chain(a.iter()).map(|x| x.0.clone()).collect();
        k.dedup();
        k
    };
    let get = |l: &Vec<(String, String)>, k: &str| l.iter().find(|x| x.0 == k).map(|x| x.1.clone());
    let changed: Vec<&String> = keys.iter().filter(|k| get(&b, k) != get(&a, k)).collect();
    let show = if changed.is_empty() {
        keys.iter().collect()
    } else {
        changed
    };
    let minus = show
        .iter()
        .map(|k| format!("- {k}: {}", get(&b, k).unwrap_or_else(|| "(none)".into())))
        .collect::<Vec<_>>()
        .join("\n");
    let plus = show
        .iter()
        .map(|k| format!("+ {k}: {}", get(&a, k).unwrap_or_else(|| "(none)".into())))
        .collect::<Vec<_>>()
        .join("\n");
    (
        if minus.is_empty() {
            "- (none)".into()
        } else {
            minus
        },
        if plus.is_empty() {
            "+ (none)".into()
        } else {
            plus
        },
    )
}
