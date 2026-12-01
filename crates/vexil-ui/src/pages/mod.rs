pub mod audit;
mod create_flag;
mod environments;
mod evaluate;
pub mod flag_page;
mod flags;
mod import;
mod login;
mod member_page;
mod members;
mod security;
mod segments;
mod stale;
mod tokens;

pub use audit::AuditLog;
pub use create_flag::CreateFlag;
pub use environments::Environments;
pub use evaluate::EvaluateIdentity;
pub use flag_page::FlagPage;
pub use flags::FlagsMatrix;
pub use import::ImportFlagsmith;
pub use login::{AcceptInvite, SignIn};
pub use member_page::MemberPage;
pub use members::Members;
pub use security::AccountSecurity;
pub use segments::Segments;
pub use stale::StaleFlags;
pub use tokens::Tokens;

use leptos::prelude::*;
use leptos_router::hooks::use_params_map;

/// `:project` route param.
pub fn project_param() -> Memo<String> {
    let p = use_params_map();
    Memo::new(move |_| p.read().get("project").unwrap_or_default())
}

/// A write to a protected environment waiting for confirmation (diff + required comment).
#[derive(Clone)]
pub struct ConfirmReq {
    pub title: String,
    pub env: String,
    pub lines: Vec<(String, String)>,
    pub cta: String,
    pub on_confirm: Callback<String>,
}

/// The protected-change dialog (07-admin-ui.md §6), shared by every page that writes.
#[component]
pub fn ConfirmProtected(
    req: RwSignal<Option<ConfirmReq>>,
    #[prop(into)] busy: Signal<bool>,
) -> impl IntoView {
    use crate::ds::{Button, Dialog, Diff, TextField};
    let comment = RwSignal::new(String::new());
    // A comment belongs to one change: start every dialog empty.
    Effect::new(move |_| {
        if req.with(Option::is_some) {
            comment.set(String::new());
        }
    });
    let close = Callback::new(move |_| req.set(None));
    let no_comment = Signal::derive(move || comment.with(|c| c.trim().len() < 3));
    view! {
        <Dialog
            open=Signal::derive(move || req.with(Option::is_some))
            eyebrow=Signal::derive(move || req.with(|r| r.as_ref().map(|r| format!("{} · protected", r.env)).unwrap_or_default()))
            title=Signal::derive(move || req.with(|r| r.as_ref().map(|r| r.title.clone()).unwrap_or_default()))
            on_close=close
        >
            <div class="vx-col g16">
                <p class="vx-p" style="color: var(--ink-muted);">
                    "Live users in "<span class="ln-mono" style="color: var(--ink);">{move || req.with(|r| r.as_ref().map(|r| r.env.clone()).unwrap_or_default())}</span>
                    " get the new state within 5 seconds. You can undo it from the toast or the audit log."
                </p>
                <Diff lines=Signal::derive(move || req.with(|r| r.as_ref().map(|r| r.lines.clone()).unwrap_or_default()))/>
                <TextField label="Comment" value=comment placeholder="Why are you changing this?" helper="Required in protected environments. Shown in the audit log."/>
                <div class="ln-dialog-actions">
                    <Button on_click=close>"Cancel"</Button>
                    <Button
                        variant="primary"
                        loading=busy
                        disabled=no_comment
                        on_click=Callback::new(move |_| {
                            let c = comment.get_untracked();
                            if let Some(r) = req.get_untracked() {
                                r.on_confirm.run(c);
                            }
                        })
                    >
                        {move || req.with(|r| r.as_ref().map(|r| r.cta.clone()).unwrap_or_default())}
                    </Button>
                </div>
            </div>
        </Dialog>
    }
}

/// Value editor by `value_kind` (07-admin-ui.md §3 `ValueEditor`).
#[component]
pub fn ValueEditor(
    #[prop(into)] kind: Signal<String>,
    text: RwSignal<String>,
    #[prop(into)] disabled: Signal<bool>,
    #[prop(into)] label: Signal<String>,
    #[prop(optional, into)] help: Option<Signal<String>>,
) -> impl IntoView {
    use crate::ds::RolloutBar;
    let error = Signal::derive(move || {
        let k = kind.get();
        if k == "boolean_only" {
            None
        } else {
            crate::util::input_to_value(&k, &text.get()).err()
        }
    });
    let id = crate::ds::field_id();
    view! {
        {move || {
            let k = kind.get();
            let id = id.clone();
            let field = match k.as_str() {
                "boolean_only" => return view! { <p class="vx-p ln-muted vx-sm">"Kill switch: no value, only enabled."</p> }.into_any(),
                "percent" => view! {
                    <div style="display: flex; flex-wrap: wrap; gap: 16px; align-items: center;">
                        <input id=id.clone() type="range" min="0" max="100" step="5" class="vx-range" style="flex: 0 1 240px;"
                            prop:value=move || text.get() disabled=move || disabled.get()
                            on:input=move |ev| text.set(event_target_value(&ev))/>
                        <input type="number" min="0" max="100" class="ln-input is-mono" style="width: 88px;" aria-label="Percent"
                            prop:value=move || text.get() disabled=move || disabled.get()
                            on:input=move |ev| text.set(event_target_value(&ev))/>
                        <div style="flex: 1 1 200px;"><RolloutBar value=Signal::derive(move || text.get().parse::<i64>().unwrap_or(0))/></div>
                    </div>
                }.into_any(),
                "bool" => view! {
                    <select id=id.clone() class="ln-input" style="width: 160px;" prop:value=move || text.get() disabled=move || disabled.get()
                        on:change=move |ev| text.set(event_target_value(&ev))>
                        <option value="true">"true"</option>
                        <option value="false">"false"</option>
                    </select>
                }.into_any(),
                "json" => view! {
                    <textarea id=id.clone() class="ln-input vx-textarea is-mono" prop:value=move || text.get() disabled=move || disabled.get()
                        on:input=move |ev| text.set(event_target_value(&ev))></textarea>
                }.into_any(),
                _ => view! {
                    <input id=id.clone() class="ln-input is-mono" prop:value=move || text.get() disabled=move || disabled.get()
                        on:input=move |ev| text.set(event_target_value(&ev))/>
                }.into_any(),
            };
            view! {
                <div class="ln-field">
                    <label class="ln-field-label" for=id>{move || label.get()}</label>
                    {field}
                    {move || match error.get() {
                        Some(e) => view! { <span role="alert" class="ln-field-error">{e}</span> }.into_any(),
                        None => help.map(|h| view! { <span class="ln-field-help">{move || h.get()}</span> }.into_any()).unwrap_or_else(|| ().into_any()),
                    }}
                </div>
            }.into_any()
        }}
    }
}
