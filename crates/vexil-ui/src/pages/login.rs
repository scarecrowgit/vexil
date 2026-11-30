//! Sign in with optional 2FA (board "Sign in · 2FA if turned on") and invite acceptance.

use crate::api::{self, ApiError, Method, types::*};
use crate::ds::*;
use crate::state::{session, toasts};
use leptos::prelude::*;
use leptos_router::hooks::{use_navigate, use_params_map, use_query_map};
use serde_json::json;

#[component]
fn Logo() -> impl IntoView {
    view! {
        <div style="display: flex; align-items: center; gap: 10px;">
            <span aria-hidden="true" style="width: 10px; height: 10px; background: var(--signal);"></span>
            <span style="font: 600 20px/28px var(--font-sans); letter-spacing: -0.01em;">"Vexil"</span>
        </div>
    }
}

const SHELL: &str = "min-height: 100vh; box-sizing: border-box; padding: 64px 24px; background: var(--bg); color: var(--ink); font-family: var(--font-sans); display: flex; flex-direction: column; align-items: center; gap: 32px;";
const CARD: &str = "width: 100%; max-width: 420px; box-sizing: border-box; padding: 32px; display: flex; flex-direction: column; gap: 20px;";

#[component]
pub fn SignIn() -> impl IntoView {
    let s = session();
    let t = toasts();
    let query = use_query_map();
    let navigate = use_navigate();
    let step = RwSignal::new(1u8);
    let email = RwSignal::new(String::new());
    let password = RwSignal::new(String::new());
    let code = RwSignal::new(String::new());
    let busy = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let challenge = RwSignal::new(String::new());
    let recovery = RwSignal::new(false);

    let finish = move || {
        step.set(3);
        s.load();
    };
    let submit_pw = move || {
        busy.set(true);
        error.set(None);
        let body = json!({"email": email.get_untracked(), "password": password.get_untracked()});
        leptos::task::spawn_local(async move {
            match api::send::<LoginResult>(Method::Post, "/auth/login", body, None).await {
                Ok((r, _)) if r.status == "totp_required" => {
                    challenge.set(r.challenge.unwrap_or_default());
                    step.set(2);
                }
                Ok(_) => finish(),
                Err(ApiError::Unauthenticated) | Err(ApiError::Invalid { .. }) => {
                    error.set(Some("Wrong email or password.".into()))
                }
                Err(e) => error.set(Some(e.message())),
            }
            busy.set(false);
        });
    };
    let submit_code = move || {
        busy.set(true);
        error.set(None);
        let body =
            json!({"challenge": challenge.get_untracked(), "code": code.get_untracked().trim()});
        leptos::task::spawn_local(async move {
            match api::send::<LoginResult>(Method::Post, "/auth/login/totp", body, None).await {
                Ok(_) => finish(),
                Err(ApiError::RateLimited { .. }) => {
                    error.set(Some("Too many attempts. Try again in 15 minutes.".into()))
                }
                Err(e) => error.set(Some(match e {
                    ApiError::Unauthenticated => "That code didn't work.".into(),
                    other => other.message(),
                })),
            }
            busy.set(false);
        });
    };
    let first_name = move || {
        s.user_name()
            .split(' ')
            .next()
            .unwrap_or_default()
            .to_string()
    };
    let next = move || {
        query
            .with(|q| q.get("next"))
            .filter(|n| n.starts_with('/') && !n.starts_with("//"))
            .unwrap_or_else(|| "/".into())
    };
    let _ = t;

    view! {
        <div data-theme="night" style=SHELL>
            <Logo/>
            <Show when=move || step.get() == 1>
                <form class="vx-sheet vx-reveal" style=CARD on:submit=move |ev| { ev.prevent_default(); submit_pw(); }>
                    <h1 class="vx-h2">"Sign in"</h1>
                    <TextField label="Email" value=email input_type="email" autocomplete="username"/>
                    <TextField label="Password" value=password input_type="password" autocomplete="current-password" error=Signal::derive(move || error.get())/>
                    <Button variant="primary" submit=true loading=busy>"Sign in"</Button>
                    <p class="vx-p ln-muted vx-sm">"No public sign-up: ask an Admin for an invite link. 5 wrong attempts lock sign-in for 15 minutes."</p>
                    {cfg!(feature = "mock").then(|| view! { <p class="vx-p vx-hint">"Mock: any email, password vexil, code 123456."</p> })}
                </form>
            </Show>
            <Show when=move || step.get() == 2>
                <form class="vx-sheet vx-reveal" style=CARD on:submit=move |ev| { ev.prevent_default(); submit_code(); }>
                    <p class="ln-label">"Step 2 of 2 · 2FA is on for this account"</p>
                    <h1 class="vx-h2">{move || if recovery.get() { "Enter a recovery code" } else { "Enter your code" }}</h1>
                    <p class="vx-p ln-muted">{move || if recovery.get() { "Each recovery code works once." } else { "Open your authenticator app and enter the 6-digit code for Vexil." }}</p>
                    <TextField label="Code" mono=true value=code autocomplete="one-time-code" error=Signal::derive(move || error.get())/>
                    <Button variant="primary" submit=true loading=busy disabled=Signal::derive(move || code.with(|c| c.trim().len() < 6))>"Verify"</Button>
                    <Button variant="ghost" on_click=Callback::new(move |_| { recovery.update(|r| *r = !*r); code.set(String::new()); })>
                        {move || if recovery.get() { "Use the authenticator app" } else { "Use a recovery code" }}
                    </Button>
                </form>
            </Show>
            <Show when=move || step.get() == 3>
                <div class="vx-sheet vx-reveal" style=CARD>
                    <StatusBadge status="live">"Signed in"</StatusBadge>
                    <h1 class="vx-h2">{move || format!("Welcome back, {}", first_name())}</h1>
                    <p class="vx-p ln-muted">"Session lasts 12 hours. You can turn 2FA on or off and sign out of every device in "<a href="/account/security">"Account security"</a>"."</p>
                    <button type="button" class="ln-btn ln-btn-primary" on:click={let navigate = navigate.clone(); move |_| navigate(&next(), Default::default())}>
                        <span class="ln-btn-text">"Open flags"</span>
                    </button>
                </div>
            </Show>
        </div>
    }
}

#[component]
pub fn AcceptInvite() -> impl IntoView {
    let params = use_params_map();
    let token = Memo::new(move |_| params.read().get("token").unwrap_or_default());
    let s = session();
    let navigate = use_navigate();
    let name = RwSignal::new(String::new());
    let password = RwSignal::new(String::new());
    let busy = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let accept = move || {
        busy.set(true);
        let body = json!({"name": name.get_untracked(), "password": password.get_untracked()});
        let tk = token.get_untracked();
        let navigate = navigate.clone();
        leptos::task::spawn_local(async move {
            match api::write(
                Method::Post,
                &format!("/invites/{}/accept", api::enc(&tk)),
                Some(body),
                None,
            )
            .await
            {
                Ok(_) => {
                    s.load();
                    navigate("/", Default::default());
                }
                Err(e) => error.set(Some(e.message())),
            }
            busy.set(false);
        });
    };
    let accept = StoredValue::new(accept);
    view! {
        <div data-theme="night" style=SHELL>
            <Logo/>
            <form class="vx-sheet vx-reveal" style=CARD on:submit=move |ev| { ev.prevent_default(); accept.with_value(|f| f()); }>
                <p class="ln-label">"Invite"</p>
                <h1 class="vx-h2">"Join Vexil"</h1>
                <TextField label="Your name" value=name autocomplete="name"/>
                <TextField label="Password" value=password input_type="password" autocomplete="new-password" helper="At least 12 characters." error=Signal::derive(move || error.get())/>
                <Button variant="primary" submit=true loading=busy disabled=Signal::derive(move || password.with(|p| p.len() < 12) || name.with(String::is_empty))>"Create account"</Button>
            </form>
        </div>
    }
}
