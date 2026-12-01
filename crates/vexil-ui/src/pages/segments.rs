//! Segment editor with a live "does an identity with these traits match?" preview (board "Segment editor").

use super::project_param;
use crate::api::{self, ApiError, Method, types::*};
use crate::ds::*;
use crate::preview;
use crate::state::{session, toasts};
use leptos::prelude::*;
use leptos_router::hooks::{use_location, use_navigate, use_params_map};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

const OPS: [&str; 13] = [
    "EQUAL",
    "NOT_EQUAL",
    "IN",
    "NOT_IN",
    "CONTAINS",
    "REGEX",
    "GT",
    "GTE",
    "LT",
    "LTE",
    "IS_SET",
    "IS_NOT_SET",
    "PERCENTAGE_SPLIT",
];

#[derive(Clone, Debug, PartialEq)]
struct Group {
    id: u32,
    kind: String,
    conds: Vec<(u32, Condition)>,
}

fn to_groups(rule: &Rule, seq: &mut u32) -> Vec<Group> {
    let mut next = || {
        *seq += 1;
        *seq
    };
    let mut out = vec![];
    if !rule.conditions.is_empty() {
        let id = next();
        out.push(Group {
            id,
            kind: rule.kind.clone(),
            conds: rule
                .conditions
                .iter()
                .map(|c| (next(), c.clone()))
                .collect(),
        });
    }
    for r in &rule.rules {
        let id = next();
        out.push(Group {
            id,
            kind: r.kind.clone(),
            conds: r.conditions.iter().map(|c| (next(), c.clone())).collect(),
        });
    }
    out
}

fn to_rule(groups: &[Group]) -> Rule {
    Rule {
        kind: "ALL".into(),
        conditions: vec![],
        rules: groups
            .iter()
            .map(|g| Rule {
                kind: g.kind.clone(),
                conditions: g.conds.iter().map(|c| c.1.clone()).collect(),
                rules: vec![],
            })
            .collect(),
    }
}

#[component]
pub fn Segments() -> impl IntoView {
    let project = project_param();
    let params = use_params_map();
    let selected = Memo::new(move |_| params.read().get("segment").unwrap_or_default());
    let navigate = use_navigate();
    let loc = use_location();
    let s = session();
    let t = toasts();

    let list = RwSignal::new(Vec::<Segment>::new());
    let refresh = RwSignal::new(0u64);
    let name = RwSignal::new(String::new());
    let description = RwSignal::new(String::new());
    let groups = RwSignal::new(Vec::<Group>::new());
    let seq = StoredValue::new(0u32);
    let is_new = RwSignal::new(false);
    let version = RwSignal::new(0i64);
    let saving = RwSignal::new(false);
    let comment = RwSignal::new(String::new());
    let identifier = RwSignal::new("user:184467".to_string());
    let trait_vals: RwSignal<BTreeMap<String, RwSignal<String>>> = RwSignal::new(BTreeMap::new());
    let server_says = RwSignal::new(None::<bool>);

    Effect::new(move |_| {
        let p = project.get();
        let _ = (refresh.get(), t.reverted.get());
        leptos::task::spawn_local(async move {
            if let Ok(pg) =
                api::get::<Page<Segment>>(&format!("/projects/{}/segments", api::enc(&p))).await
            {
                list.set(pg.items);
            }
        });
    });
    // Load the selected segment into the editor.
    let load = move |sg: &Segment| {
        name.set(sg.name.clone());
        description.set(sg.description.clone().unwrap_or_default());
        version.set(sg.version);
        is_new.set(false);
        seq.update_value(|q| groups.set(to_groups(&sg.rules, q)));
    };
    {
        let navigate = navigate.clone();
        Effect::new(move |_| {
            let sel = selected.get();
            let l = list.get();
            if l.is_empty() || is_new.get_untracked() {
                return;
            }
            match l.iter().find(|x| x.name == sel) {
                Some(sg) => load(sg),
                // Only an empty selection jumps to the first segment: a just-created segment may
                // not be in the (still reloading) list yet.
                // Only on the bare /segments route: while leaving the page the params already lack
                // `segment`, and jumping back here would fight the navigation away.
                None if sel.is_empty()
                    && loc.pathname.get_untracked().trim_end_matches('/')
                        == format!("/p/{}/segments", project.get_untracked()) =>
                {
                    if let Some(first) = l.first() {
                        navigate(
                            &format!("/p/{}/segments/{}", project.get_untracked(), first.name),
                            Default::default(),
                        );
                    }
                }
                None => {}
            }
        });
    }
    // Trait inputs follow the trait keys used in the rules. Their signals are created under the
    // page's owner: signals created inside the effect would be disposed on its next run.
    let page_owner = Owner::current().expect("component owner");
    Effect::new(move |_| {
        let keys: Vec<String> = groups.with(|gs| {
            let mut k: Vec<String> = gs
                .iter()
                .flat_map(|g| g.conds.iter().map(|c| c.1.trait_key.clone()))
                .filter(|k| !k.is_empty())
                .collect();
            k.dedup();
            k
        });
        trait_vals.update(|m| {
            for k in &keys {
                m.entry(k.clone())
                    .or_insert_with(|| page_owner.with(|| RwSignal::new(sample_trait(k))));
            }
            m.retain(|k, _| keys.contains(k));
        });
    });
    let traits = Memo::new(move |_| {
        let text: String = trait_vals.with(|m| {
            m.iter()
                .map(|(k, v)| format!("{k}={}\n", v.get()))
                .collect()
        });
        preview::parse_traits(&text)
    });
    let seg_id = Memo::new(move |_| {
        list.with(|l| {
            l.iter()
                .find(|x| x.name == name.get())
                .map(|x| x.id)
                .unwrap_or(0)
        })
    });
    let trace = Memo::new(move |_| {
        groups.with(|gs| {
            preview::evaluate(&to_rule(gs), seg_id.get(), &identifier.get(), &traits.get())
        })
    });

    // Server confirmation, debounced.
    let seqn = StoredValue::new(0u64);
    Effect::new(move |_| {
        let rule = groups.with(|gs| to_rule(gs));
        let tr: Map<String, Value> = traits.get();
        let id = identifier.get();
        let p = project.get_untracked();
        seqn.update_value(|g| *g += 1);
        let my = seqn.get_value();
        server_says.set(None);
        set_timeout(
            move || {
                if seqn.get_value() != my {
                    return;
                }
                leptos::task::spawn_local(async move {
                    let body = json!({"rules": rule, "traits": tr, "identifier": id});
                    if let Ok((r, _)) = api::send::<SegmentTestResult>(
                        Method::Post,
                        &format!("/projects/{}/segment-test", api::enc(&p)),
                        body,
                        None,
                    )
                    .await
                        && seqn.get_value() == my
                    {
                        server_says.set(Some(r.matches));
                    }
                });
            },
            std::time::Duration::from_millis(400),
        );
    });

    let can_write = Memo::new(move |_| {
        let _ = s.perms.get();
        s.can_project(&project.get(), "segment.write")
    });
    let used_by = Memo::new(move |_| {
        list.with(|l| {
            l.iter()
                .find(|x| x.name == name.get())
                .map(|x| x.used_by.clone())
                .unwrap_or_default()
        })
    });
    let used_in_protected = Memo::new(move |_| {
        let envs = s
            .project(&project.get())
            .map(|p| p.environments)
            .unwrap_or_default();
        used_by
            .get()
            .iter()
            .any(|u| envs.iter().any(|e| e.slug == u.environment && e.protected))
    });

    let add_group = move |kind: &str| {
        let kind = kind.to_string();
        seq.update_value(|q| {
            *q += 2;
            let id = *q;
            groups.update(|g| {
                g.push(Group {
                    id,
                    kind,
                    conds: vec![(
                        id + 1,
                        Condition {
                            operator: "EQUAL".into(),
                            ..Default::default()
                        },
                    )],
                })
            });
        });
    };
    let add_cond = move |gid: u32| {
        seq.update_value(|q| {
            *q += 1;
            let id = *q;
            groups.update(|gs| {
                if let Some(g) = gs.iter_mut().find(|g| g.id == gid) {
                    g.conds.push((
                        id,
                        Condition {
                            operator: "EQUAL".into(),
                            ..Default::default()
                        },
                    ));
                }
            });
        });
    };
    let edit = move |gid: u32, cid: u32, f: Box<dyn FnOnce(&mut Condition)>| {
        groups.update(|gs| {
            if let Some(c) = gs
                .iter_mut()
                .find(|g| g.id == gid)
                .and_then(|g| g.conds.iter_mut().find(|c| c.0 == cid))
            {
                f(&mut c.1);
            }
        });
    };
    let remove_cond = move |gid: u32, cid: u32| {
        groups.update(|gs| {
            if let Some(g) = gs.iter_mut().find(|g| g.id == gid) {
                g.conds.retain(|c| c.0 != cid);
            }
            gs.retain(|g| !g.conds.is_empty());
        });
    };

    let save = move || {
        let p = project.get_untracked();
        let rule = groups.with_untracked(|gs| to_rule(gs));
        let n = name.get_untracked();
        let body = json!({"name": n, "description": description.get_untracked(), "rules": rule, "comment": comment.get_untracked()});
        let new = is_new.get_untracked();
        saving.set(true);
        let navigate = navigate.clone();
        leptos::task::spawn_local(async move {
            let r = if new {
                api::write(
                    Method::Post,
                    &format!("/projects/{}/segments", api::enc(&p)),
                    Some(body),
                    None,
                )
                .await
            } else {
                api::write(
                    Method::Patch,
                    &format!("/projects/{}/segments/{}", api::enc(&p), api::enc(&n)),
                    Some(body),
                    Some(version.get_untracked()),
                )
                .await
            };
            saving.set(false);
            match r {
                Ok(resp) => {
                    t.undoable(format!("Segment {n} saved"), resp.audit_group);
                    is_new.set(false);
                    comment.set(String::new());
                    refresh.update(|x| *x += 1);
                    navigate(&format!("/p/{p}/segments/{n}"), Default::default());
                }
                Err(ApiError::CommentRequired) => t.info(
                    "This segment is used in a protected environment: add a comment before saving.",
                ),
                Err(e) => t.error(&e),
            }
        });
    };
    let save = StoredValue::new(save);

    let new_segment = move |_| {
        is_new.set(true);
        name.set("new-segment".into());
        description.set(String::new());
        version.set(0);
        groups.set(vec![]);
        add_group("ALL");
    };

    view! {
        <div class="vx-head">
            <div class="vx-headtext">
                <p class="ln-label">{move || format!("Project · {}", s.project(&project.get()).map(|p| p.name).unwrap_or_default())}</p>
                <h1 class="vx-h1">"Segments"</h1>
            </div>
            <Show when=move || can_write.get()>
                <button type="button" class="ln-btn ln-btn-primary" on:click=new_segment><span class="ln-btn-text">"Create segment"</span></button>
            </Show>
        </div>
        <div class="vx-split" style="gap: 24px;">
            <div class="vx-sheet" style="flex: 1 1 260px; max-width: 300px;" role="list" aria-label="Segments">
                <For each=move || list.get() key=|x| (x.name.clone(), x.used_by.len()) let(sg)>
                    {
                        let n = sg.name.clone();
                        let envs: Vec<String> = {
                            let mut e: Vec<String> = sg.used_by.iter().map(|u| u.environment.clone()).collect();
                            e.sort();
                            e.dedup();
                            e
                        };
                        let meta = format!("{} override{}{}", sg.used_by.len(), if sg.used_by.len() == 1 { "" } else { "s" }, if envs.is_empty() { String::new() } else { format!(" · {}", envs.join(", ")) });
                        view! {
                            <a role="listitem" href=format!("/p/{}/segments/{}", project.get_untracked(), sg.name)
                                style=move || if selected.get() == n && !is_new.get() { "display: block; text-decoration: none; color: inherit; background: var(--surface-2); box-shadow: inset 2px 0 0 var(--ink); border-bottom: 1px solid var(--rule);" } else { "display: block; text-decoration: none; color: inherit; border-bottom: 1px solid var(--rule);" }>
                                <div style="display: flex; flex-direction: column; gap: 2px; padding: 12px 16px;">
                                    <span class="ln-mono" style="font-weight: 600;">{sg.name.clone()}</span>
                                    <span class="ln-muted">{meta}</span>
                                </div>
                            </a>
                        }
                    }
                </For>
            </div>
            <div style="flex: 999 1 520px; min-width: 0; display: flex; flex-direction: column; gap: 24px;">
                <div class="vx-sheet" style="padding: 24px; display: flex; flex-direction: column; gap: 20px;">
                    <div style="display: flex; flex-wrap: wrap; gap: 16px;">
                        <div style="flex: 1 1 240px;"><TextField label="Name" mono=true value=name disabled=Signal::derive(move || !is_new.get())/></div>
                        <div style="flex: 2 1 300px;"><TextField label="Description" value=description disabled=Signal::derive(move || !can_write.get())/></div>
                    </div>
                    <For each={move || groups.get().into_iter().enumerate().collect::<Vec<_>>()} key={|x: &(usize, Group)| (x.0, x.1.id, x.1.kind.clone(), x.1.conds.iter().map(|c| c.0).collect::<Vec<_>>())} let((gi, g))>
                        {
                            let gid = g.id;
                            let (op, hint) = match g.kind.as_str() {
                                "ANY" => ("Any of", "at least one must pass"),
                                "NONE" => ("None of", "no condition may pass"),
                                _ => ("All of", "every condition must pass"),
                            };
                            let negate = g.kind == "NONE";
                            view! {
                                <fieldset style="margin: 0; border: 1px solid var(--rule); padding: 16px; display: flex; flex-direction: column; gap: 12px;">
                                    <legend style="padding: 0 8px; display: flex; gap: 8px; align-items: center;">
                                        <span class="ln-label" style="color: var(--ink);">{op}</span><span class="ln-muted">{hint}</span>
                                    </legend>
                                    {g.conds.iter().enumerate().map(|(ci, (cid, c))| {
                                        let cid = *cid;
                                        let pass = Signal::derive(move || {
                                            let r = trace.with(|t| t.children.get(gi).and_then(|g| g.conditions.get(ci)).copied().unwrap_or(false));
                                            if negate { !r } else { r }
                                        });
                                        let key = RwSignal::new(c.trait_key.clone());
                                        let val = RwSignal::new(if c.values.is_empty() { c.value.clone().unwrap_or_default() } else { c.values.join(",") });
                                        let opv = RwSignal::new(c.operator.clone());
                                        let cmp = RwSignal::new(c.compare_as.clone().unwrap_or_else(|| "string".into()));
                                        Effect::new(move |first: Option<()>| {
                                            let (k, v, o, cm) = (key.get(), val.get(), opv.get(), cmp.get());
                                            if first.is_some() {
                                                edit(gid, cid, Box::new(move |c: &mut Condition| {
                                                    c.trait_key = k;
                                                    c.operator = o.clone();
                                                    c.values = vec![];
                                                    c.value = (!v.is_empty()).then_some(v);
                                                    c.compare_as = matches!(o.as_str(), "GT" | "GTE" | "LT" | "LTE").then_some(cm);
                                                }));
                                            }
                                        });
                                        view! {
                                            <div style="display: grid; grid-template-columns: 24px minmax(120px, 1fr) 150px minmax(160px, 1.6fr) 44px; gap: 8px; align-items: center;">
                                                <span class=move || if pass.get() { "ln-mono vx-check vx-add vx-mark" } else { "ln-mono vx-check vx-del vx-mark" } role="img" aria-label=move || if pass.get() { "Passes" } else { "Fails" }>
                                                    {move || if pass.get() { "✓" } else { "×" }}
                                                </span>
                                                <input class="ln-input is-mono" aria-label="Trait key" placeholder="trait" prop:value=move || key.get() on:change=move |ev| key.set(event_target_value(&ev)) disabled=move || !can_write.get()/>
                                                <select class="ln-input" aria-label="Operator" on:change=move |ev| opv.set(event_target_value(&ev)) disabled=move || !can_write.get()>
                                                    {OPS.iter().map(|o| view! { <option value=*o selected=move || opv.get() == *o>{*o}</option> }).collect_view()}
                                                </select>
                                                <div style="display: flex; gap: 6px;">
                                                    <input class="ln-input is-mono" aria-label="Value" prop:value=move || val.get() on:input=move |ev| val.set(event_target_value(&ev)) disabled=move || !can_write.get() || matches!(opv.get().as_str(), "IS_SET" | "IS_NOT_SET")/>
                                                    <Show when=move || matches!(opv.get().as_str(), "GT" | "GTE" | "LT" | "LTE")>
                                                        <select class="ln-input" style="width: 96px;" aria-label="Compare as" on:change=move |ev| cmp.set(event_target_value(&ev))>
                                                            {["string", "number", "semver"].into_iter().map(|o| view! { <option value=o selected=move || cmp.get() == o>{o}</option> }).collect_view()}
                                                        </select>
                                                    </Show>
                                                </div>
                                                <Show when=move || can_write.get()>
                                                    <button type="button" class="ln-btn ln-btn-ghost" aria-label="Remove condition" style="padding: 0; min-width: 44px; text-decoration: none;" on:click=move |_| remove_cond(gid, cid)><Icon name="x"/></button>
                                                </Show>
                                            </div>
                                        }
                                    }).collect_view()}
                                    <Show when=move || can_write.get()>
                                        <div><Button small=true variant="ghost" on_click=Callback::new(move |_| add_cond(gid))>"Add condition"</Button></div>
                                    </Show>
                                </fieldset>
                            }
                        }
                    </For>
                    <div class="ln-row">
                        <Show when=move || can_write.get()>
                            <Button small=true on_click=Callback::new(move |_| add_group("ALL"))>"Add All group"</Button>
                            <Button small=true on_click=Callback::new(move |_| add_group("ANY"))>"Add Any group"</Button>
                            <Button small=true on_click=Callback::new(move |_| add_group("NONE"))>"Add None group"</Button>
                        </Show>
                        <span class="ln-muted vx-sm">"Operators: EQUAL, NOT_EQUAL, IN, NOT_IN, CONTAINS, REGEX, GT/GTE/LT/LTE (numbers and semver), IS_SET, IS_NOT_SET, PERCENTAGE_SPLIT"</span>
                    </div>
                </div>
                <div class="vx-sheet" style="padding: 24px; display: flex; flex-direction: column; gap: 16px;">
                    <div class="vx-head">
                        <h2 class="vx-h3">"Does an identity with these traits match?"</h2>
                        <span class=move || if trace.with(|t| t.result) { "ln-badge vx-check ln-badge-live" } else { "ln-badge vx-check ln-badge-error" } aria-live="polite">
                            <span class="ln-badge-dot"></span>
                            <span style="color: var(--ink);">{move || if trace.with(|t| t.result) { format!("Matches {}", name.get()) } else { "Does not match".to_string() }}</span>
                        </span>
                    </div>
                    <div style="display: grid; grid-template-columns: repeat(auto-fit, minmax(160px, 1fr)); gap: 12px;">
                        <TextField label="identifier" mono=true value=identifier/>
                        <For each={move || trait_vals.get().into_iter().collect::<Vec<_>>()} key=|x| x.0.clone() let((k, v))>
                            <TextField label=k mono=true value=v/>
                        </For>
                    </div>
                    <p class="vx-p ln-muted">
                        "Traits are only used for this check. Vexil never stores traits from the runtime API. "
                        {move || match server_says.get() {
                            Some(m) if m == trace.with(|t| t.result) => "The server agrees.".to_string(),
                            Some(m) => format!("The server says {}: its answer wins.", if m { "it matches" } else { "it does not match" }),
                            None => String::new(),
                        }}
                    </p>
                </div>
                <Show when=move || used_in_protected.get() && can_write.get()>
                    <TextField label="Comment" value=comment placeholder="Why are you changing this segment?" helper="Required: this segment is used in a protected environment."/>
                </Show>
                <div style="display: flex; justify-content: space-between; flex-wrap: wrap; gap: 16px; align-items: center;">
                    <span class="ln-muted">
                        {move || {
                            let u = used_by.get();
                            if u.is_empty() {
                                return view! { "Not used by any override yet." }.into_any();
                            }
                            view! {
                                {format!("Used by {} override{}: ", u.len(), if u.len() == 1 { "" } else { "s" })}
                                {u.into_iter().enumerate().map(|(i, x)| view! {
                                    {(i > 0).then_some(", ")}
                                    <a href=format!("/p/{}/flags/{}?env={}", project.get_untracked(), x.feature, x.environment) class="ln-mono">{x.feature.clone()}</a>
                                    {format!(" ({})", x.environment)}
                                }).collect_view()}
                            }.into_any()
                        }}
                    </span>
                    <Show when=move || can_write.get()>
                        <div class="ln-row">
                            <Button on_click=Callback::new(move |_| {
                                if let Some(sg) = list.with_untracked(|l| l.iter().find(|x| x.name == selected.get_untracked()).cloned()) {
                                    load(&sg);
                                }
                            })>"Discard"</Button>
                            <Button
                                variant="primary"
                                loading=saving
                                disabled=Signal::derive(move || used_in_protected.get() && comment.with(|c| c.trim().len() < 3))
                                on_click=Callback::new(move |_| save.with_value(|f| f()))
                            >{move || if is_new.get() { "Create segment" } else { "Save segment" }}</Button>
                        </div>
                    </Show>
                </div>
            </div>
        </div>
    }
}

fn sample_trait(k: &str) -> String {
    match k {
        "brand" => "a".into(),
        "app_version" => "3.20.1".into(),
        "email" => "kim@example.com".into(),
        "beta_opt_in" => "true".into(),
        "plan" => "month_3".into(),
        _ => String::new(),
    }
}
