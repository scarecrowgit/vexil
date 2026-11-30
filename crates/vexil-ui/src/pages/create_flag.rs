//! Create flag (boards "Create flag", "Create flag as Toggler").

use super::project_param;
use crate::api::{self, ApiError, Method, types::*};
use crate::ds::*;
use crate::state::{session, toasts};
use crate::util;
use leptos::prelude::*;
use serde_json::{Map, Value, json};

#[component]
pub fn CreateFlag() -> impl IntoView {
    let project = project_param();
    let s = session();
    let t = toasts();

    let key = RwSignal::new(String::new());
    let description = RwSignal::new(String::new());
    let kind = RwSignal::new("boolean_only".to_string());
    let pct = RwSignal::new("25".to_string());
    let schema = RwSignal::new("{ \"type\": \"object\",\n  \"additionalProperties\": { \"type\": \"integer\", \"minimum\": 0, \"maximum\": 100 } }".to_string());
    let on_dev = RwSignal::new(true);
    let on_stage = RwSignal::new(false);
    let also = RwSignal::new(true);
    let owners = RwSignal::new(Vec::<i64>::new());
    let owner_pick = RwSignal::new(String::new());
    let saving = RwSignal::new(false);
    let created = RwSignal::new(None::<Vec<String>>);
    let req_sent = RwSignal::new(false);
    let taken = RwSignal::new(Vec::<String>::new());

    // Default owner = me.
    Effect::new(move |_| {
        if let Some(id) = s.user_id() {
            owners.update(|o| {
                if o.is_empty() {
                    o.push(id);
                }
            });
        }
    });
    // Existing names in this project and the linked one, for the uniqueness check.
    Effect::new(move |_| {
        let p = project.get();
        let _ = s.projects.with(Vec::len);
        leptos::task::spawn_local(async move {
            let mut names = vec![];
            for slug in s.projects.get_untracked().into_iter().map(|x| x.slug) {
                if slug != p && slug != "admin" {
                    continue;
                }
                if let Ok(m) = api::get::<Matrix>(&format!(
                    "/projects/{}/matrix?archived=all",
                    api::enc(&slug)
                ))
                .await
                {
                    names.extend(m.features.into_iter().map(|f| f.name));
                }
            }
            taken.set(names);
        });
    });

    let other = Memo::new(move |_| {
        let p = project.get();
        s.projects.with(|ps| {
            ps.iter()
                .find(|x| x.slug != p && x.slug == "admin")
                .map(|x| (x.slug.clone(), x.name.clone()))
        })
    });
    let can_create = Memo::new(move |_| {
        let _ = s.perms.get();
        s.can_project(&project.get(), "feature.create")
    });
    let can_other = Memo::new(move |_| {
        let _ = s.perms.get();
        other
            .get()
            .is_some_and(|(o, _)| s.can_project(&o, "feature.create"))
    });
    let project_name = move || {
        s.project(&project.get())
            .map(|p| p.name)
            .unwrap_or_default()
    };
    let role = move || util::role_title(&s.project_role(&project.get()));

    let fmt_ok = Memo::new(move |_| util::feature_name_ok(&key.get()));
    let unique = Memo::new(move |_| !taken.with(|t| t.contains(&key.get())));
    let has_owner = Memo::new(move |_| owners.with(|o| !o.is_empty()));
    let key_error = Signal::derive(move || {
        let k = key.get();
        if k.is_empty() {
            None
        } else if !fmt_ok.get() {
            Some(match util::suggest_name(&k) {
                Some(sg) => {
                    format!("Use lowercase letters, digits and underscores only. Try {sg}.")
                }
                None => "Use lowercase letters, digits and underscores only.".into(),
            })
        } else if !unique.get() {
            Some(format!(
                "{} already has a flag with this key.",
                project_name()
            ))
        } else {
            None
        }
    });
    let schema_error = Signal::derive(move || {
        (kind.get() == "json")
            .then(|| {
                serde_json::from_str::<Value>(&schema.get())
                    .err()
                    .map(|e| format!("Not valid JSON: {e}"))
            })
            .flatten()
    });
    let invalid = Signal::derive(move || {
        key.with(String::is_empty)
            || key_error.with(Option::is_some)
            || schema_error.with(Option::is_some)
            || !has_owner.get()
    });

    let envs = Memo::new(move |_| {
        s.project(&project.get())
            .map(|p| p.environments)
            .unwrap_or_default()
    });
    let stage_label = Memo::new(move |_| {
        let st: Vec<String> = envs
            .get()
            .into_iter()
            .filter(|e| !e.protected && e.slug != "dev" && e.slug != "development")
            .map(|e| e.slug)
            .collect();
        format!("On in {}", st.join(", "))
    });

    let submit = move || {
        if invalid.get_untracked() {
            return;
        }
        let p = project.get_untracked();
        let name = key.get_untracked();
        let k = kind.get_untracked();
        let value = match k.as_str() {
            "percent" => json!(pct.get_untracked().parse::<i64>().unwrap_or(0)),
            "int" => json!(0),
            "string" => json!(""),
            "json" => json!({}),
            _ => Value::Null,
        };
        let mut initial = Map::new();
        for e in envs.get_untracked() {
            let on = !e.protected
                && if e.slug == "dev" || e.slug == "development" {
                    on_dev.get_untracked()
                } else {
                    on_stage.get_untracked()
                };
            initial.insert(e.slug.clone(), json!({"enabled": on, "value": value}));
        }
        let schema_v = (k == "json")
            .then(|| serde_json::from_str::<Value>(&schema.get_untracked()).ok())
            .flatten();
        let base = json!({
            "name": name, "description": description.get_untracked(), "owners": owners.get_untracked(),
            "value_kind": k, "value_schema": schema_v, "initial_states": initial,
        });
        let linked = (also.get_untracked() && can_other.get_untracked())
            .then(|| other.get_untracked())
            .flatten();
        saving.set(true);
        leptos::task::spawn_local(async move {
            let r: Result<(Option<String>, Vec<String>), ApiError> = match linked {
                None => api::write(
                    Method::Post,
                    &format!("/projects/{}/features", api::enc(&p)),
                    Some(base),
                    None,
                )
                .await
                .map(|r| (r.audit_group, vec![p.clone()])),
                Some((o, _)) => {
                    let mut op1 = base.clone();
                    op1["op"] = json!("create_feature");
                    op1["project"] = json!(p);
                    let mut op2 = base.clone();
                    op2["op"] = json!("create_feature");
                    op2["project"] = json!(o);
                    op2["initial_states"] = json!({});
                    api::send::<ChangeSetResult>(
                        Method::Post,
                        "/changes",
                        json!({"ops": [op1, op2], "comment": "Created from the UI"}),
                        None,
                    )
                    .await
                    .map(|(r, _)| (r.group_id, vec![p.clone(), o.clone()]))
                }
            };
            saving.set(false);
            match r {
                Ok((group, projects)) => {
                    t.undoable(format!("{name} created"), group);
                    created.set(Some(projects));
                }
                Err(e) => t.error(&e),
            }
        });
    };

    let member_opts = Signal::derive(move || {
        let mut v = vec![(String::new(), "Add owner…".to_string())];
        v.extend(
            s.members
                .get()
                .into_iter()
                .filter(|m| m.kind == "human" && !owners.with(|o| o.contains(&m.id)))
                .map(|m| (m.id.to_string(), m.name)),
        );
        v
    });
    Effect::new(move |_| {
        let v = owner_pick.get();
        if let Ok(id) = v.parse::<i64>() {
            owners.update(|o| o.push(id));
            owner_pick.set(String::new());
        }
    });

    let check = move |ok: Signal<bool>, text: Signal<String>| {
        view! {
            <div class="vx-sm" style="display: flex; gap: 8px; align-items: center; min-height: 24px;">
                <span class=move || if ok.get() { "ln-badge ln-badge-live" } else { "ln-badge ln-badge-error" }>
                    <span class="ln-badge-dot"></span>
                    <span style="color: var(--ink);">{move || if ok.get() { "Pass" } else { "Fail" }}</span>
                </span>
                <span>{move || text.get()}</span>
            </div>
        }
    };

    view! {
        <div class="vx-col g8">
            <p class="ln-label"><a href=move || format!("/p/{}/flags", project.get()) style="color: var(--ink-muted);">"Flags"</a>" / New"</p>
            <h1 class="vx-h1">"Create flag"</h1>
        </div>
        <Show
            when=move || can_create.get()
            fallback=move || view! {
                <div class="vx-sheet vx-reveal vx-blocked">
                    <svg class="vx-icon vx-bigicon" viewBox="0 0 24 24" aria-hidden="true"><path d="M5 11h14v10H5zM8 11V7a4 4 0 0 1 8 0v4"></path></svg>
                    <h2 class="vx-h2">{move || format!("You can't create flags in {}", project_name())}</h2>
                    <p class="vx-p" style="color: var(--ink-muted);">
                        "Your role here is "<span class="ln-mono" style="color: var(--ink);">{role}</span>
                        ": you can switch flags, change values and set identity overrides. Creating flags and segments needs Editor or Admin."
                    </p>
                    <pre class="vx-code">{move || format!("POST /admin/api/v1/projects/{}/features\n403 Forbidden · feature.create", project.get())}</pre>
                    <div class="ln-row">
                        <Button variant="primary" disabled=req_sent on_click=Callback::new(move |_| req_sent.set(true))>"Request Editor access"</Button>
                        <a class="ln-btn" href=format!("/p/{}/flags", project.get_untracked())>"Back to flags"</a>
                    </div>
                    <Show when=move || req_sent.get()>
                        <p class="vx-p vx-sm vx-enter" style="color: var(--ink-muted);">
                            <StatusBadge status="scheduled">"Ask"</StatusBadge>
                            {move || {
                                let admins: Vec<String> = s.members.get().into_iter().filter(|m| m.org_role == "owner" || m.org_role == "admin").map(|m| m.name).collect();
                                format!(" Access requests are not built yet. Ask a project Admin: {}.", crate::state::join_human(&admins))
                            }}
                        </p>
                    </Show>
                </div>
            }
        >
            <div class="vx-split">
                <form class="vx-sheet vx-form" on:submit=move |ev| { ev.prevent_default(); submit(); }>
                    <TextField
                        label="Key"
                        mono=true
                        value=key
                        placeholder="account_page_enabled"
                        helper="Lowercase letters, digits and underscores. Starts with a letter. Can't be changed later."
                        error=key_error
                    />
                    <TextArea label="Description" value=description placeholder="Shows the account page entry in the profile menu." helper="Say what turns on, for whom, and when it can be removed."/>
                    <div class="ln-field">
                        <span class="ln-field-label">"Owners"</span>
                        <div class="ln-row">
                            {move || owners.get().into_iter().map(|id| {
                                let name = s.member_name(id);
                                view! {
                                    <span class="vx-chip" style="color: var(--ink);">
                                        <Avatar name=name.clone() small=true/>{name.clone()}
                                        <button type="button" class="vx-tablebtn" aria-label=format!("Remove {name}") on:click=move |_| owners.update(|o| o.retain(|x| *x != id))>"×"</button>
                                    </span>
                                }
                            }).collect_view()}
                            <Select value=owner_pick options=member_opts aria_label="Add owner" small=true style="width: 160px;"/>
                        </div>
                    </div>
                    <Select
                        label="Value type"
                        value=kind
                        options=vec![
                            ("boolean_only".to_string(), "Boolean only (kill switch)".to_string()),
                            ("percent".into(), "Percent 0–100 (A/B bucket)".into()),
                            ("int".into(), "Integer".into()),
                            ("string".into(), "String".into()),
                            ("bool".into(), "True / false value".into()),
                            ("json".into(), "JSON with schema".into()),
                        ]
                    />
                    <Show when=move || kind.get() == "percent">
                        <div class="ln-field vx-reveal">
                            <label class="ln-field-label" for="vx-pct">"Default percent"</label>
                            <div style="display: flex; gap: 16px; align-items: center;">
                                <input id="vx-pct" type="range" min="0" max="100" step="5" class="vx-range" prop:value=move || pct.get() on:input=move |ev| pct.set(event_target_value(&ev))/>
                                <div style="flex: 1;"><RolloutBar value=Signal::derive(move || pct.get().parse::<i64>().unwrap_or(0)) label="Default rollout"/></div>
                            </div>
                            <span class="ln-field-help">"Bucketing stays in the front end (hash of the A/B id + salt). Vexil only stores the number."</span>
                        </div>
                    </Show>
                    <Show when=move || kind.get() == "json">
                        <div class="vx-reveal">
                            <TextArea label="JSON Schema" value=schema mono=true helper="Every value write is validated against it, in the UI and the Admin API." error=schema_error/>
                        </div>
                    </Show>
                    <fieldset class="vx-fieldset">
                        <legend class="ln-field-label vx-legend">"Starts as"</legend>
                        <Switch checked=on_dev show_label=true label="On in dev" on_change=Callback::new(move |v| on_dev.set(v))/>
                        {move || view! { <Switch checked=on_stage show_label=true label=stage_label.get() on_change=Callback::new(move |v| on_stage.set(v))/> }}
                        <Switch checked=false disabled=true show_label=true label="Off in protected environments (turn on from the matrix)"/>
                    </fieldset>
                    <Show when=move || can_other.get()>
                        <label class="vx-check-row">
                            <input type="checkbox" prop:checked=move || also.get() on:change=move |ev| also.set(event_target_checked(&ev))/>
                            "Also create "<span class="ln-mono">{move || if key.with(String::is_empty) { "this key".to_string() } else { key.get() }}</span>
                            {move || format!(" in the {} project", other.get().map(|o| o.1).unwrap_or_default())}
                        </label>
                    </Show>
                    <div class="vx-formfoot">
                        <a class="ln-btn" href=move || format!("/p/{}/flags", project.get())>"Cancel"</a>
                        <Button variant="primary" submit=true loading=saving disabled=invalid>"Create flag"</Button>
                    </div>
                </form>
                <aside class="vx-aside">
                    {move || created.get().map(|projects| {
                        let names: Vec<String> = projects.iter().map(|p| s.project(p).map(|x| x.name).unwrap_or_else(|| p.clone())).collect();
                        view! {
                            <div class="vx-sheet vx-reveal vx-flash" style="padding: 20px; display: flex; flex-direction: column; gap: 8px;">
                                <StatusBadge status="live">"Created"</StatusBadge>
                                <p class="vx-p"><span class="ln-mono">{key.get_untracked()}</span>{format!(" exists in {}, off in protected environments.", crate::state::join_human(&names))}</p>
                                <a href=format!("/p/{}/flags/{}", project.get_untracked(), key.get_untracked()) class="vx-sm">"Open flag page"</a>
                            </div>
                        }
                    })}
                    <div class="vx-col g8">
                        <p class="ln-label">"Read it in code"</p>
                        <pre class="vx-code">{move || { let k = key.get(); format!("flagsmith.hasFeature('{k}')\nflagsmith.getValue('{k}')") }}</pre>
                    </div>
                    <div class="vx-col g8">
                        <p class="ln-label">"Checks"</p>
                        {check(fmt_ok.into(), Signal::derive(|| "Matches ^[a-z][a-z0-9_]{1,99}$".to_string()))}
                        {check(Signal::derive(move || unique.get() && !key.with(String::is_empty)), Signal::derive(move || {
                            match other.get() {
                                Some((_, o)) if also.get() && can_other.get() => format!("Unique in {} and {o}", project_name()),
                                _ => format!("Unique in {}", project_name()),
                            }
                        }))}
                        {check(has_owner.into(), Signal::derive(|| "Has at least one owner".to_string()))}
                    </div>
                </aside>
            </div>
        </Show>
    }
}
