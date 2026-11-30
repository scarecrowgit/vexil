//! Leptos port of the boards' design system ("LedgerNight"): the markup and class names match
//! the boards' React components one to one, so `style/ds.css` applies unchanged.

use crate::state::toasts;
use leptos::prelude::*;
use wasm_bindgen::JsCast;

// ───────────── Button ─────────────

#[component]
pub fn Button(
    #[prop(optional, into)] variant: Option<&'static str>,
    #[prop(optional)] small: bool,
    #[prop(optional, into)] loading: Signal<bool>,
    #[prop(optional, into)] disabled: Signal<bool>,
    #[prop(optional)] submit: bool,
    #[prop(optional, into)] title: Option<String>,
    #[prop(optional, into)] on_click: Option<Callback<()>>,
    children: Children,
) -> impl IntoView {
    let class = move || {
        let mut c = format!("ln-btn ln-btn-{}", variant.unwrap_or("secondary"));
        if small {
            c.push_str(" ln-btn-sm");
        }
        if loading.get() {
            c.push_str(" is-loading");
        }
        c
    };
    view! {
        <button
            type=if submit { "submit" } else { "button" }
            class=class
            title=title
            aria-busy=move || loading.get().then_some("true")
            disabled=move || disabled.get() || loading.get()
            on:click=move |_| if let Some(cb) = on_click { cb.run(()) }
        >
            <span class="ln-btn-text">{children()}</span>
            {move || loading.get().then(|| view! { <span class="ln-spinner" aria-hidden="true"></span> })}
        </button>
    }
}

// ───────────── Switch (the flag toggle) ─────────────

#[component]
pub fn Switch(
    #[prop(into)] checked: Signal<bool>,
    #[prop(optional, into)] pending: Signal<bool>,
    #[prop(optional, into)] disabled: Signal<bool>,
    #[prop(into)] label: String,
    #[prop(optional)] show_label: bool,
    #[prop(optional, into)] reason: Option<String>,
    #[prop(optional, into)] on_change: Option<Callback<bool>>,
) -> impl IntoView {
    let aria_label = (!show_label).then(|| label.clone());
    let title = reason.clone();
    let sw = view! {
        <button
            type="button"
            role="switch"
            class=move || if pending.get() { "ln-switch is-pending" } else { "ln-switch" }
            aria-checked=move || if checked.get() { "true" } else { "false" }
            aria-label=aria_label
            aria-busy=move || pending.get().then_some("true")
            title=title
            disabled=move || disabled.get()
            on:click=move |_| {
                if disabled.get_untracked() || pending.get_untracked() {
                    return;
                }
                if let Some(cb) = on_change {
                    cb.run(!checked.get_untracked());
                }
            }
        >
            <span class="ln-switch-knob" aria-hidden="true"></span>
        </button>
    };
    if show_label {
        view! { <label class="ln-switch-field">{sw}<span>{label}</span></label> }.into_any()
    } else {
        sw.into_any()
    }
}

// ───────────── StatusBadge / Chip / Avatar ─────────────

#[component]
pub fn StatusBadge(#[prop(into)] status: Signal<String>, children: Children) -> impl IntoView {
    view! {
        <span class=move || format!("ln-badge ln-badge-{}", status.get())>
            <span class="ln-badge-dot" aria-hidden="true"></span>
            <span style="color: var(--ink);">{children()}</span>
        </span>
    }
}

#[component]
pub fn Chip(#[prop(optional)] strong: bool, children: Children) -> impl IntoView {
    view! {
        <span class="vx-chip" style=strong.then_some("color: var(--ink); border-color: var(--rule-strong);")>{children()}</span>
    }
}

#[component]
pub fn Avatar(#[prop(into)] name: Signal<String>, #[prop(optional)] small: bool) -> impl IntoView {
    view! {
        <span class=if small { "vx-av vx-av-sm" } else { "vx-av" } aria-hidden="true" title=move || name.get()>
            {move || crate::util::initials(&name.get())}
        </span>
    }
}

// ───────────── TextField / TextArea / Select ─────────────

static FIELD_SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

pub fn field_id() -> String {
    format!(
        "vx-f{}",
        FIELD_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    )
}

#[component]
pub fn TextField(
    #[prop(into)] label: String,
    value: RwSignal<String>,
    #[prop(optional, into)] helper: Option<String>,
    #[prop(optional, into)] error: Signal<Option<String>>,
    #[prop(optional)] mono: bool,
    #[prop(optional, into)] placeholder: Option<String>,
    #[prop(optional, into)] input_type: Option<&'static str>,
    #[prop(optional, into)] autocomplete: Option<&'static str>,
    #[prop(optional, into)] disabled: Signal<bool>,
) -> impl IntoView {
    let id = field_id();
    let help_id = format!("{id}-help");
    let err_id = format!("{id}-err");
    let described = {
        let (h, e, has_help) = (help_id.clone(), err_id.clone(), helper.is_some());
        move || {
            if error.with(Option::is_some) {
                Some(e.clone())
            } else if has_help {
                Some(h.clone())
            } else {
                None
            }
        }
    };
    view! {
        <div class="ln-field">
            <label for=id.clone() class="ln-field-label">{label}</label>
            <input
                id=id
                class=if mono { "ln-input is-mono" } else { "ln-input" }
                type=input_type.unwrap_or("text")
                autocomplete=autocomplete
                placeholder=placeholder
                prop:value=move || value.get()
                on:input=move |ev| value.set(event_target_value(&ev))
                aria-invalid=move || error.with(Option::is_some).then_some("true")
                aria-describedby=described
                disabled=move || disabled.get()
            />
            {move || match error.get() {
                Some(e) => view! { <span id=err_id.clone() role="alert" class="ln-field-error">{e}</span> }.into_any(),
                None => match helper.clone() {
                    Some(h) => view! { <span id=help_id.clone() class="ln-field-help">{h}</span> }.into_any(),
                    None => ().into_any(),
                },
            }}
        </div>
    }
}

#[component]
pub fn TextArea(
    #[prop(into)] label: String,
    value: RwSignal<String>,
    #[prop(optional, into)] helper: Option<String>,
    #[prop(optional, into)] error: Signal<Option<String>>,
    #[prop(optional)] mono: bool,
    #[prop(optional, into)] placeholder: Option<String>,
    #[prop(optional, into)] disabled: Signal<bool>,
) -> impl IntoView {
    let id = field_id();
    view! {
        <div class="ln-field">
            <label for=id.clone() class="ln-field-label">{label}</label>
            <textarea
                id=id
                class=if mono { "ln-input vx-textarea is-mono" } else { "ln-input vx-textarea" }
                placeholder=placeholder
                prop:value=move || value.get()
                on:input=move |ev| value.set(event_target_value(&ev))
                aria-invalid=move || error.with(Option::is_some).then_some("true")
                disabled=move || disabled.get()
            ></textarea>
            {move || match error.get() {
                Some(e) => view! { <span role="alert" class="ln-field-error">{e}</span> }.into_any(),
                None => match helper.clone() {
                    Some(h) => view! { <span class="ln-field-help">{h}</span> }.into_any(),
                    None => ().into_any(),
                },
            }}
        </div>
    }
}

/// Native select styled as `.ln-input`. `options` = (value, label).
#[component]
pub fn Select(
    #[prop(optional, into)] label: Option<String>,
    value: RwSignal<String>,
    #[prop(into)] options: Signal<Vec<(String, String)>>,
    #[prop(optional, into)] aria_label: Option<String>,
    #[prop(optional, into)] style: Option<String>,
    #[prop(optional)] small: bool,
    #[prop(optional, into)] disabled: Signal<bool>,
) -> impl IntoView {
    let id = field_id();
    let sel = view! {
        <select
            id=id.clone()
            class=if small { "ln-input vx-select-sm" } else { "ln-input" }
            aria-label=aria_label
            style=style
            disabled=move || disabled.get()
            on:change=move |ev| value.set(event_target_value(&ev))
            prop:value=move || value.get()
        >
            <For each=move || options.get() key=|o| o.0.clone() let((v, l))>
                <option value=v.clone() selected=move || value.get() == v>{l}</option>
            </For>
        </select>
    };
    match label {
        Some(l) => view! { <div class="ln-field"><label class="ln-field-label" for=id>{l}</label>{sel}</div> }.into_any(),
        None => sel.into_any(),
    }
}

// ───────────── SegmentedControl / EnvTabs ─────────────

#[component]
pub fn SegmentedControl(
    #[prop(into)] label: String,
    options: Vec<(&'static str, &'static str)>,
    value: RwSignal<String>,
) -> impl IntoView {
    let n = options.len().max(1);
    let ids = StoredValue::new(options.iter().map(|o| o.0).collect::<Vec<&'static str>>());
    let pos = move || ids.with_value(|ids| ids.iter().position(|i| *i == value.get()));
    let idx = move || pos().unwrap_or(0);
    view! {
        <div role="group" aria-label=label class="ln-seg">
            <span
                class="ln-seg-thumb"
                aria-hidden="true"
                style=move || format!("width: calc((100% - 6px) / {n}); transform: translateX({}%);{}", idx() * 100, if pos().is_none() { " opacity: 0;" } else { "" })
            ></span>
            {options
                .into_iter()
                .map(|(id, l)| {
                    view! {
                        <button
                            type="button"
                            class="ln-seg-opt"
                            aria-pressed=move || if value.get() == id { "true" } else { "false" }
                            on:click=move |_| value.set(id.to_string())
                        >
                            {l}
                        </button>
                    }
                })
                .collect_view()}
        </div>
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct TabItem {
    pub id: String,
    pub label: String,
    pub protected: bool,
    pub count: Option<String>,
}

#[component]
pub fn EnvTabs(
    #[prop(into)] items: Signal<Vec<TabItem>>,
    value: RwSignal<String>,
) -> impl IntoView {
    let ink = RwSignal::new((0.0f64, 0.0f64));
    let tablist = NodeRef::<leptos::html::Div>::new();
    // Measure the selected tab after render and move the indicator (transform only).
    Effect::new(move |_| {
        let sel = value.get();
        let _ = items.get();
        if let Some(root) = tablist.get() {
            let q = format!("[data-tab=\"{}\"]", sel.replace('"', ""));
            if let Ok(Some(el)) = root.query_selector(&q)
                && let Ok(el) = el.dyn_into::<web_sys::HtmlElement>()
            {
                ink.set((el.offset_left() as f64, el.offset_width() as f64));
            }
        }
    });
    let prod = move || items.with(|it| it.iter().any(|t| t.id == value.get() && t.protected));
    view! {
        <div
            node_ref=tablist
            role="tablist"
            aria-label="Environments"
            class=move || if prod() { "ln-tabs ln-env-prod" } else { "ln-tabs" }
        >
            <For each=move || items.get() key=|t| t.id.clone() let(t)>
                {
                    let id = t.id.clone();
                    let id2 = t.id.clone();
                    let id3 = t.id.clone();
                    view! {
                        <button
                            type="button"
                            role="tab"
                            class="ln-tab"
                            attr:data-tab=id.clone()
                            aria-selected=move || if value.get() == id { "true" } else { "false" }
                            tabindex=move || if value.get() == id2 { "0" } else { "-1" }
                            on:click=move |_| value.set(id3.clone())
                        >
                            {t.label.clone()}
                            {t.protected.then(|| view! { <Icon name="lock" size=12/> })}
                            {t.count.clone().map(|c| view! { <span class="ln-tab-count">{c}</span> })}
                        </button>
                    }
                }
            </For>
            <span
                class="ln-tabs-ink"
                aria-hidden="true"
                style=move || { let (x, w) = ink.get(); format!("transform: translateX({x}px) scaleX({});", w / 100.0) }
            ></span>
        </div>
    }
}

// ───────────── RolloutBar ─────────────

#[component]
pub fn RolloutBar(
    #[prop(into)] value: Signal<i64>,
    #[prop(optional, into)] label: Option<String>,
    #[prop(optional)] hide_value: bool,
) -> impl IntoView {
    let v = move || value.get().clamp(0, 100);
    view! {
        <div class="ln-rollout" role="meter" aria-valuemin="0" aria-valuemax="100" aria-valuenow=move || v().to_string() aria-label=label.unwrap_or_else(|| "Rollout".into())>
            <div class="ln-rollout-track" aria-hidden="true">
                <div class="ln-rollout-fill" style=move || format!("transform: scaleX({});", v() as f64 / 100.0)></div>
            </div>
            {(!hide_value).then(|| view! { <span class="ln-rollout-value">{move || format!("{}%", v())}</span> })}
        </div>
    }
}

// ───────────── Dialog ─────────────

#[component]
pub fn Dialog(
    #[prop(into)] open: Signal<bool>,
    #[prop(optional, into)] eyebrow: Signal<String>,
    #[prop(into)] title: Signal<String>,
    on_close: Callback<()>,
    #[prop(optional)] wide: bool,
    children: ChildrenFn,
) -> impl IntoView {
    let panel = NodeRef::<leptos::html::Div>::new();
    // Focus the first control when opened; Esc closes.
    Effect::new(move |_| {
        if open.get() {
            request_animation_frame(move || {
                if let Some(p) = panel.get()
                    && let Ok(Some(el)) = p.query_selector("input, textarea, select, button")
                    && let Ok(el) = el.dyn_into::<web_sys::HtmlElement>()
                {
                    let _ = el.focus();
                }
            });
        }
    });
    let keyh = window_event_listener(leptos::ev::keydown, move |e| {
        if open.get_untracked() && e.key() == "Escape" {
            on_close.run(());
        }
    });
    on_cleanup(move || keyh.remove());
    let children = StoredValue::new(children);
    view! {
        <Show when=move || open.get()>
            <div class="ln-scrim" on:mousedown=move |e| {
                if e.target() == e.current_target() { on_close.run(()) }
            }>
                <div node_ref=panel role="dialog" aria-modal="true" aria-labelledby="ln-dialog-title" class=if wide { "ln-dialog vx-overlay-panel" } else { "ln-dialog" }>
                    {move || { let e = eyebrow.get(); (!e.is_empty()).then(|| view! { <span class="ln-env-flag">{e}</span> }) }}
                    <h2 id="ln-dialog-title" class="ln-dialog-title">{move || title.get()}</h2>
                    <div class="ln-muted" style="font-size: 15px; line-height: 24px;">{children.read_value()()}</div>
                </div>
            </div>
        </Show>
    }
}

// ───────────── Toasts ─────────────

#[component]
pub fn ToastRegion() -> impl IntoView {
    let t = toasts();
    // Ctrl/⌘+Z triggers the newest Undo.
    let keyh = window_event_listener(leptos::ev::keydown, move |e| {
        if (e.ctrl_key() || e.meta_key()) && e.key().eq_ignore_ascii_case("z") {
            let last = t
                .items
                .with_untracked(|v| v.iter().rev().find(|x| x.undo_group.is_some()).cloned());
            if let Some(item) = last {
                e.prevent_default();
                t.undo(item.id, item.undo_group.unwrap_or_default());
            }
        }
    });
    on_cleanup(move || keyh.remove());
    view! {
        <div class="ln-toast-region" aria-live="polite">
            <For each=move || t.items.get() key=|x| x.id let(item)>
                <Toast item=item/>
            </For>
        </div>
    }
}

#[component]
fn Toast(item: crate::state::ToastItem) -> impl IntoView {
    let t = toasts();
    let leaving = RwSignal::new(false);
    let paused = RwSignal::new(false);
    let remaining = StoredValue::new(5000.0f64);
    let started = StoredValue::new(crate::util::now_ms());
    let id = item.id;
    let close = move || {
        if leaving.get_untracked() {
            return;
        }
        leaving.set(true);
        set_timeout(move || t.dismiss(id), std::time::Duration::from_millis(140));
    };
    // Timer that survives pausing on hover/focus.
    let arm = move || {
        started.set_value(crate::util::now_ms());
        let ms = remaining.get_value().max(0.0) as u64;
        set_timeout(
            move || {
                if !paused.get_untracked()
                    && crate::util::now_ms() - started.get_value() >= remaining.get_value() - 20.0
                {
                    close();
                }
            },
            std::time::Duration::from_millis(ms),
        );
    };
    arm();
    let pause = move || {
        if !paused.get_untracked() {
            paused.set(true);
            remaining.update_value(|r| *r -= crate::util::now_ms() - started.get_value());
        }
    };
    let resume = move || {
        if paused.get_untracked() {
            paused.set(false);
            arm();
        }
    };
    let group = item.undo_group.clone();
    view! {
        <div
            role="status"
            class=move || if leaving.get() { "ln-toast is-leaving" } else { "ln-toast" }
            style=item.error.then_some("box-shadow: 0 0 0 1px var(--danger), 0 24px 48px rgba(0,0,0,.6);")
            on:mouseenter=move |_| pause()
            on:mouseleave=move |_| resume()
            on:focusin=move |_| pause()
            on:focusout=move |_| resume()
        >
            <div class="ln-toast-body">{item.text.clone()}</div>
            {group.map(|g| {
                view! {
                    <button type="button" class="ln-btn ln-btn-ghost ln-btn-sm" on:click=move |_| t.undo(id, g.clone())>
                        <span class="ln-btn-text">"Undo"</span>
                    </button>
                }
            })}
            <button type="button" class="ln-btn ln-btn-ghost ln-btn-sm" aria-label="Dismiss" on:click=move |_| close()>
                <span class="ln-btn-text">"×"</span>
            </button>
            <span
                class="ln-toast-timer"
                aria-hidden="true"
                style=move || format!("animation-duration: 5000ms; animation-play-state: {};", if paused.get() { "paused" } else { "running" })
            ></span>
        </div>
    }
}

// ───────────── Icons (paths from the boards) ─────────────

#[component]
pub fn Icon(name: &'static str, #[prop(optional)] size: Option<u32>) -> impl IntoView {
    let d = match name {
        "flags" => "M5 21V4h12l-2 4 2 4H5",
        "segments" => "M3 7l9-4 9 4-9 4zM3 12l9 4 9-4M3 17l9 4 9-4",
        "evaluate" => {
            "M3 21c0-4 3-7 7-7M16 16l5 5M15 18a3 3 0 1 0 0-6 3 3 0 0 0 0 6zM10 12a4 4 0 1 0 0-8 4 4 0 0 0 0 8z"
        }
        "audit" => "M6 3h12v18H6zM9 8h6M9 12h6M9 16h3",
        "stale" => "M12 21a9 9 0 1 0 0-18 9 9 0 0 0 0 18zM12 7v5l3 2",
        "envs" => "M3 4h18v6H3zM3 14h18v6H3zM7 7h.01M7 17h.01",
        "members" => {
            "M9 12a4 4 0 1 0 0-8 4 4 0 0 0 0 8zM2 21c0-4 3-7 7-7s7 3 7 7M16 4a4 4 0 0 1 0 8M22 21c0-3-2-6-5-7"
        }
        "tokens" => "M8 20a5 5 0 1 0 0-10 5 5 0 0 0 0 10zM12 11l9-9M17 6l3 3",
        "import" => "M12 3v12M7 10l5 5 5-5M4 21h16",
        "lock" => "M5 11h14v10H5zM8 11V7a4 4 0 0 1 8 0v4",
        "shield" => "M12 3l8 3v6c0 5-3.5 8-8 9-4.5-1-8-4-8-9V6z",
        "copy" => "M8 8h12v12H8zM4 16V4h12",
        "plus" => "M12 5v14M5 12h14",
        "x" => "M6 6l12 12M18 6L6 18",
        "up" => "M12 19V5M5 12l7-7 7 7",
        "down" => "M12 5v14M19 12l-7 7-7-7",
        "check" => "M5 12l5 5 9-10",
        "chevron" => "M9 6l6 6-6 6",
        _ => "",
    };
    let s = size.unwrap_or(20);
    view! {
        <svg class="vx-icon" viewBox="0 0 24 24" aria-hidden="true" style=format!("width: {s}px; height: {s}px;")>
            <path d=d></path>
        </svg>
    }
}

// ───────────── Code snippet / Diff / Role strip ─────────────

#[component]
pub fn CodeSnippet(
    #[prop(into)] code: Signal<String>,
    #[prop(optional)] copy: bool,
) -> impl IntoView {
    let t = toasts();
    view! {
        <div style="position: relative;">
            <pre class="vx-code" style=copy.then_some("padding-right: 72px; white-space: pre-wrap; word-break: break-all;")>{move || code.get()}</pre>
            {copy.then(|| view! {
                <button
                    type="button"
                    class="ln-btn ln-btn-ghost ln-btn-sm"
                    style="position: absolute; top: 4px; right: 4px;"
                    on:click=move |_| { crate::util::copy(&code.get_untracked()); t.info("Copied."); }
                >
                    <span class="ln-btn-text">"Copy"</span>
                </button>
            })}
        </div>
    }
}

/// `- before` / `+ after` lines.
#[component]
pub fn Diff(#[prop(into)] lines: Signal<Vec<(String, String)>>) -> impl IntoView {
    view! {
        <pre class="vx-code">
            {move || {
                lines
                    .get()
                    .into_iter()
                    .enumerate()
                    .map(|(i, (from, to))| {
                        view! {
                            {(i > 0).then_some("\n")}
                            <span class="vx-del">"- "{from}</span>"\n"
                            <span class="vx-add">"+ "{to}</span>
                        }
                    })
                    .collect_view()
            }}
        </pre>
    }
}

#[component]
pub fn RoleStrip(#[prop(into)] project: Signal<String>) -> impl IntoView {
    let s = crate::state::session();
    let data = Memo::new(move |_| {
        let _ = s.perms.get();
        let _ = s.projects.get();
        crate::state::role_strip(&project.get())
    });
    view! {
        <div class="vx-sheet vx-reveal vx-strip">
            <span style="color: var(--ink-muted); display: inline-flex;"><Icon name="shield"/></span>
            <Chip strong=true>{move || data.get().0}</Chip>
            <span class="vx-sm vx-strip-text">{move || data.get().1}</span>
            <Show when=move || s.can_org("member.read")>
                <a href="/org/members" class="vx-sm">"Role matrix"</a>
            </Show>
        </div>
    }
}

/// Spinner-like placeholder rows while a resource loads.
#[component]
pub fn Skeleton(#[prop(optional)] rows: Option<usize>) -> impl IntoView {
    let n = rows.unwrap_or(4);
    view! {
        <div class="vx-sheet vx-pad vx-col g12" aria-busy="true">
            {(0..n).map(|i| view! { <span class="ln-skel" aria-hidden="true" style=format!("width: {}%; height: 14px;", 90 - (i * 13) % 40)></span> }).collect_view()}
        </div>
    }
}

/// Page header: label, h1, hint, actions.
#[component]
pub fn PageHead(
    #[prop(into)] label: Signal<String>,
    #[prop(into)] title: Signal<String>,
    #[prop(optional, into)] hint: Option<Signal<String>>,
    #[prop(optional)] actions: Option<Children>,
) -> impl IntoView {
    view! {
        <div class="vx-head">
            <div class="vx-headtext">
                <p class="ln-label">{move || label.get()}</p>
                <h1 class="vx-h1">{move || title.get()}</h1>
                {hint.map(|h| view! { <p class="vx-p ln-muted">{move || h.get()}</p> })}
            </div>
            {actions.map(|a| view! { <div class="ln-row">{a()}</div> })}
        </div>
    }
}
