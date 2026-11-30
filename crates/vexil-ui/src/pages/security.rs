//! Account security: optional 2FA, password, sessions (board "Account security · optional 2FA").

use crate::api::{self, Method, types::*};
use crate::ds::*;
use crate::state::{session, toasts};
use crate::util;
use leptos::prelude::*;
use leptos_router::hooks::use_navigate;
use serde_json::json;

#[component]
pub fn AccountSecurity() -> impl IntoView {
    let s = session();
    let t = toasts();
    let navigate = use_navigate();
    let enabled = Memo::new(move |_| s.me.with(|m| m.as_ref().is_some_and(|m| m.totp_enabled)));
    let enrollment = RwSignal::new(None::<TotpEnrollment>);
    let codes = RwSignal::new(Vec::<String>::new());
    let code = RwSignal::new(String::new());
    let busy = RwSignal::new(false);
    let ask_off = RwSignal::new(false);
    let off_code = RwSignal::new(String::new());
    let sessions = RwSignal::new(Vec::<Session>::new());
    let refresh = RwSignal::new(0u64);
    let pw_open = RwSignal::new(false);
    let pw_old = RwSignal::new(String::new());
    let pw_new = RwSignal::new(String::new());

    Effect::new(move |_| {
        let _ = refresh.get();
        leptos::task::spawn_local(async move {
            if let Ok(pg) = api::get::<Page<Session>>("/me/sessions").await {
                sessions.set(pg.items);
            }
        });
    });
    let toggle = Callback::new(move |on: bool| {
        if on {
            leptos::task::spawn_local(async move {
                match api::send::<TotpEnrollment>(Method::Post, "/me/totp", json!({}), None).await {
                    Ok((e, _)) => enrollment.set(Some(e)),
                    Err(e) => t.error(&e),
                }
            });
        } else {
            off_code.set(String::new());
            ask_off.set(true);
        }
    });
    let verify = move || {
        busy.set(true);
        leptos::task::spawn_local(async move {
            match api::write(
                Method::Post,
                "/me/totp/confirm",
                Some(json!({"code": code.get_untracked().trim()})),
                None,
            )
            .await
            {
                Ok(_) => {
                    codes.set(
                        enrollment
                            .get_untracked()
                            .map(|e| e.recovery_codes)
                            .unwrap_or_default(),
                    );
                    enrollment.set(None);
                    code.set(String::new());
                    s.me.update(|m| {
                        if let Some(m) = m {
                            m.totp_enabled = true
                        }
                    });
                    t.info("2FA is on.");
                }
                Err(e) => t.error(&e),
            }
            busy.set(false);
        });
    };
    let turn_off = Callback::new(move |_| {
        leptos::task::spawn_local(async move {
            match api::write(
                Method::Delete,
                "/me/totp",
                Some(json!({"code": off_code.get_untracked()})),
                None,
            )
            .await
            {
                Ok(_) => {
                    ask_off.set(false);
                    s.me.update(|m| {
                        if let Some(m) = m {
                            m.totp_enabled = false
                        }
                    });
                    t.info("2FA is off. Your recovery codes no longer work.");
                }
                Err(e) => t.error(&e),
            }
        });
    });
    let sign_out_all = Callback::new(move |_| {
        let navigate = navigate.clone();
        leptos::task::spawn_local(async move {
            if api::write(
                Method::Post,
                "/auth/logout-everywhere",
                Some(json!({})),
                None,
            )
            .await
            .is_ok()
            {
                s.me.set(None);
                navigate("/login", Default::default());
            }
        });
    });
    let sign_out_one = move |id: String| {
        leptos::task::spawn_local(async move {
            match api::write(
                Method::Delete,
                &format!("/me/sessions/{}", api::enc(&id)),
                None,
                None,
            )
            .await
            {
                Ok(_) => refresh.update(|n| *n += 1),
                Err(e) => t.error(&e),
            }
        });
    };
    let change_pw = Callback::new(move |_| {
        leptos::task::spawn_local(async move {
            match api::write(Method::Post, "/me/password", Some(json!({"current_password": pw_old.get_untracked(), "new_password": pw_new.get_untracked()})), None).await {
                Ok(_) => {
                    pw_open.set(false);
                    t.info("Password changed. Other sessions were signed out.");
                }
                Err(e) => t.error(&e),
            }
        });
    });
    let email = move || {
        s.me.with(|m| {
            m.as_ref()
                .and_then(|m| m.user.as_ref())
                .and_then(|u| u.email.clone())
                .unwrap_or_default()
        })
    };

    view! {
        <div class="vx-col g8">
            <p class="ln-label">{move || format!("Your account · {}", email())}</p>
            <h1 class="vx-h1">"Account security"</h1>
        </div>
        <section class="vx-sheet" style="padding: 24px; display: flex; flex-direction: column; gap: 20px;">
            <div style="display: flex; flex-wrap: wrap; gap: 16px; justify-content: space-between; align-items: flex-start;">
                <div style="display: flex; flex-direction: column; gap: 4px; max-width: 560px;">
                    <div class="ln-row">
                        <h2 class="vx-h3">"Two-factor authentication"</h2>
                        <span class=move || if enabled.get() { "ln-badge ln-badge-live" } else { "ln-badge ln-badge-archived" }>
                            <span class="ln-badge-dot"></span><span style="color: var(--ink);">{move || if enabled.get() { "On" } else { "Off" }}</span>
                        </span>
                    </div>
                    <p class="vx-p ln-muted">"Optional unless your organisation requires it. A code from an authenticator app protects you if your password leaks."</p>
                </div>
                <Switch
                    checked=Signal::derive(move || enabled.get() || enrollment.with(Option::is_some))
                    pending=Signal::derive(move || enrollment.with(Option::is_some))
                    label="Two-factor authentication"
                    on_change=toggle
                />
            </div>
            {move || enrollment.get().map(|e| {
                let key = e.secret.chars().collect::<Vec<_>>().chunks(4).map(|c| c.iter().collect::<String>()).collect::<Vec<_>>().join(" ");
                view! {
                    <div class="vx-reveal" style="display: flex; flex-wrap: wrap; gap: 24px; border-top: 1px solid var(--rule); padding-top: 20px;">
                        <div style="flex: 0 0 168px; display: flex; flex-direction: column; gap: 8px;">
                            <div role="img" aria-label="QR code for your authenticator app" style="width: 168px; height: 168px; box-sizing: border-box; border: 1px solid var(--rule-strong); background: var(--surface-2); display: grid; place-items: center;">
                                <QrPlaceholder seed=e.otpauth_uri.clone()/>
                            </div>
                            <span class="ln-muted vx-sm">"Or enter the key:"</span>
                            <span class="ln-mono vx-sm">{key}</span>
                        </div>
                        <form style="flex: 1 1 280px; display: flex; flex-direction: column; gap: 16px;" on:submit=move |ev| { ev.prevent_default(); verify(); }>
                            <p class="ln-label">"01 · Scan with your authenticator app"</p>
                            <p class="ln-label">"02 · Enter the 6-digit code it shows"</p>
                            <TextField label="Code" mono=true value=code autocomplete="one-time-code"/>
                            <div class="ln-row">
                                <Button variant="primary" submit=true loading=busy disabled=Signal::derive(move || code.with(|c| c.trim().len() != 6))>"Turn on 2FA"</Button>
                                <Button variant="ghost" on_click=Callback::new(move |_| enrollment.set(None))>"Cancel"</Button>
                            </div>
                        </form>
                    </div>
                }
            })}
            <Show when=move || codes.with(|c| !c.is_empty())>
                <div class="vx-reveal vx-flash" style="display: flex; flex-direction: column; gap: 12px; border-top: 1px solid var(--rule); padding-top: 20px;">
                    <p class="vx-p" style="font-weight: 600;">"Save your recovery codes"</p>
                    <p class="vx-p ln-muted vx-sm">"Each code works once if you lose your phone. They won't be shown again."</p>
                    <div style="display: grid; grid-template-columns: repeat(auto-fit, minmax(140px, 1fr)); gap: 8px;">
                        {move || codes.get().into_iter().map(|c| view! { <span class="vx-code">{c}</span> }).collect_view()}
                    </div>
                    <div class="ln-row">
                        <Button on_click=Callback::new(move |_| crate::pages::audit::download("vexil-recovery-codes.txt", &codes.get_untracked().join("\n")))>"Download codes"</Button>
                        <Button variant="ghost" on_click=Callback::new(move |_| codes.set(vec![]))>"I saved them"</Button>
                    </div>
                </div>
            </Show>
        </section>
        <section class="vx-sheet" style="padding: 24px; display: flex; flex-direction: column; gap: 16px;">
            <div class="vx-head"><h2 class="vx-h3">"Password"</h2><Button on_click=Callback::new(move |_| pw_open.set(true))>"Change password"</Button></div>
            <p class="vx-p ln-muted vx-sm">"5 wrong attempts lock sign-in for 15 minutes."</p>
        </section>
        <section class="vx-sheet" style="padding: 24px; display: flex; flex-direction: column; gap: 16px;">
            <div class="vx-head"><h2 class="vx-h3">"Sessions"</h2><Button variant="danger" on_click=sign_out_all>"Sign out everywhere"</Button></div>
            <div role="table" aria-label="Sessions" style="border: 1px solid var(--rule);">
                <For each=move || sessions.get() key=|x| x.id.clone() let(se)>
                    {
                        let id = se.id.clone();
                        view! {
                            <div class="vx-tr" role="row" style="grid-template-columns: 1.6fr 1fr 1fr 110px;">
                                <div class="vx-td" role="cell">{se.user_agent.clone()}" "{se.current.then(|| view! { <span class="vx-chip">"This device"</span> })}</div>
                                <div class="vx-td ln-mono vx-sm" role="cell">{se.ip.clone()}</div>
                                <div class="vx-td ln-muted" role="cell">{util::ago(Some(&se.last_seen_at))}</div>
                                <div class="vx-td" role="cell" style="text-align: right;">
                                    {(!se.current).then(|| view! { <Button small=true variant="ghost" on_click=Callback::new(move |_| sign_out_one(id.clone()))>"Sign out"</Button> })}
                                </div>
                            </div>
                        }
                    }
                </For>
            </div>
        </section>
        <Dialog open=ask_off title="Turn off 2FA?" on_close=Callback::new(move |_| ask_off.set(false))>
            <div class="vx-col g16">
                <p class="vx-p">"You'll sign in with your password only. Your recovery codes stop working."</p>
                <TextField label="Current code" mono=true value=off_code autocomplete="one-time-code"/>
                <div class="ln-dialog-actions">
                    <Button on_click=Callback::new(move |_| ask_off.set(false))>"Keep 2FA on"</Button>
                    <Button variant="danger" disabled=Signal::derive(move || off_code.with(|c| c.trim().len() < 6)) on_click=turn_off>"Turn off 2FA"</Button>
                </div>
            </div>
        </Dialog>
        <Dialog open=pw_open title="Change password" on_close=Callback::new(move |_| pw_open.set(false))>
            <div class="vx-col g16">
                <TextField label="Current password" value=pw_old input_type="password" autocomplete="current-password"/>
                <TextField label="New password" value=pw_new input_type="password" autocomplete="new-password" helper="At least 12 characters. Other sessions are signed out."/>
                <div class="ln-dialog-actions">
                    <Button on_click=Callback::new(move |_| pw_open.set(false))>"Cancel"</Button>
                    <Button variant="primary" disabled=Signal::derive(move || pw_new.with(|p| p.len() < 12)) on_click=change_pw>"Change password"</Button>
                </div>
            </div>
        </Dialog>
    }
}

/// A deterministic block pattern standing in for the QR code. A real QR encoder (e.g. the
/// `qrcode` crate rendering to SVG) replaces it; the secret below it is always shown as text.
#[component]
fn QrPlaceholder(seed: String) -> impl IntoView {
    let mut h: u64 = 1469598103934665603;
    let cells: Vec<bool> = (0..441)
        .map(|i| {
            for b in format!("{seed}{i}").bytes() {
                h ^= b as u64;
                h = h.wrapping_mul(1099511628211);
            }
            let (x, y) = (i % 21, i / 21);
            let finder = |cx: usize, cy: usize| x >= cx && x < cx + 7 && y >= cy && y < cy + 7;
            if finder(0, 0) || finder(14, 0) || finder(0, 14) {
                let (lx, ly) = (x % 14 % 7, y % 14 % 7);
                lx == 0
                    || lx == 6
                    || ly == 0
                    || ly == 6
                    || ((2..=4).contains(&lx) && (2..=4).contains(&ly))
            } else {
                h.is_multiple_of(2)
            }
        })
        .collect();
    view! {
        <div style="width: 148px; height: 148px; display: grid; grid-template-columns: repeat(21, 1fr); background: #fff; padding: 6px; box-sizing: border-box;">
            {cells.into_iter().map(|on| view! { <span style=if on { "background: #111;" } else { "" }></span> }).collect_view()}
        </div>
    }
}
