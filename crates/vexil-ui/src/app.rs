use crate::ds::{Icon, ToastRegion};
use crate::pages::*;
use crate::state::{SessionCtx, Toasts, session};
use leptos::prelude::*;
use leptos_router::components::{A, Outlet, ParentRoute, Route, Router, Routes};
use leptos_router::hooks::{use_location, use_navigate};
use leptos_router::path;

#[component]
pub fn App() -> impl IntoView {
    provide_context(Toasts::new());
    let s = SessionCtx::new();
    provide_context(s);
    s.load();

    view! {
        <Router>
            <Routes fallback=|| view! { <NotFound/> }>
                <Route path=path!("/login") view=SignIn/>
                <Route path=path!("/invite/:token") view=AcceptInvite/>
                <ParentRoute path=path!("") view=AuthedShell>
                    <Route path=path!("") view=HomeRedirect/>
                    <Route path=path!("/p/:project/flags") view=FlagsMatrix/>
                    <Route path=path!("/p/:project/flags/new") view=CreateFlag/>
                    <Route path=path!("/p/:project/flags/:feature") view=FlagPage/>
                    <Route path=path!("/p/:project/segments") view=Segments/>
                    <Route path=path!("/p/:project/segments/:segment") view=Segments/>
                    <Route path=path!("/p/:project/evaluate") view=EvaluateIdentity/>
                    <Route path=path!("/p/:project/audit") view=AuditLog/>
                    <Route path=path!("/p/:project/stale") view=StaleFlags/>
                    <Route path=path!("/p/:project/environments") view=Environments/>
                    <Route path=path!("/org/members") view=Members/>
                    <Route path=path!("/org/members/:id") view=MemberPage/>
                    <Route path=path!("/org/tokens") view=Tokens/>
                    <Route path=path!("/org/audit") view=AuditLog/>
                    <Route path=path!("/org/import") view=ImportFlagsmith/>
                    <Route path=path!("/account/security") view=AccountSecurity/>
                </ParentRoute>
            </Routes>
        </Router>
        <ToastRegion/>
    }
}

/// Current project slug from the URL (`/p/:project/...`), else the remembered one.
pub fn current_project() -> Memo<String> {
    let loc = use_location();
    let s = session();
    Memo::new(move |_| {
        let path = loc.pathname.get();
        let mut parts = path.trim_start_matches('/').split('/');
        if parts.next() == Some("p")
            && let Some(p) = parts.next()
        {
            return p.to_string();
        }
        crate::util::storage_get("vexil.project")
            .filter(|p| s.projects.with(|ps| ps.iter().any(|x| &x.slug == p)))
            .or_else(|| s.projects.with(|ps| ps.first().map(|p| p.slug.clone())))
            .unwrap_or_default()
    })
}

#[component]
fn AuthedShell() -> impl IntoView {
    let s = session();
    let loc = use_location();
    let navigate = use_navigate();
    Effect::new(move |_| {
        if s.checked.get() && s.me.with(Option::is_none) {
            let next = loc.pathname.get_untracked();
            navigate(
                &format!("/login?next={}", crate::api::enc(&next)),
                Default::default(),
            );
        }
    });
    view! {
        <Show
            when=move || s.me.with(Option::is_some)
            fallback=|| view! { <div class="vx-signin"><span class="ln-muted">"Loading…"</span></div> }
        >
            <div class="vx-page" data-theme="night">
                <div class="vx-side"><SideMenu/></div>
                <main class="vx-main"><Outlet/></main>
            </div>
        </Show>
    }
}

#[component]
fn SideMenu() -> impl IntoView {
    let s = session();
    let loc = use_location();
    let navigate = use_navigate();
    let project = current_project();
    Effect::new(move |_| {
        let p = project.get();
        if !p.is_empty() {
            crate::util::storage_set("vexil.project", &p);
        }
    });
    // Stale count badge.
    Effect::new(move |_| {
        let p = project.get();
        if p.is_empty() {
            return;
        }
        leptos::task::spawn_local(async move {
            if let Ok(r) = crate::api::get::<crate::api::types::StaleReport>(&format!(
                "/projects/{}/reports/stale?days=30",
                crate::api::enc(&p)
            ))
            .await
            {
                s.stale_count.set(Some(r.items.len()));
            }
        });
    });
    let sel = RwSignal::new(String::new());
    Effect::new(move |_| sel.set(project.get()));
    let nav2 = navigate.clone();
    Effect::new(move |prev: Option<String>| {
        let v = sel.get();
        if let Some(prev) = prev
            && !v.is_empty()
            && v != prev
            && v != project.get_untracked()
        {
            nav2(&format!("/p/{v}/flags"), Default::default());
        }
        v
    });
    let active = move |key: &'static str| {
        let path = loc.pathname.get();
        let seg: Vec<&str> = path.trim_start_matches('/').split('/').collect();
        let cur = match seg.as_slice() {
            ["p", _, "flags", ..] => "flags",
            ["p", _, "segments", ..] => "segments",
            ["p", _, "evaluate", ..] => "evaluate",
            ["p", _, "audit", ..] => "audit",
            ["p", _, "stale", ..] => "stale",
            ["p", _, "environments", ..] => "envs",
            ["org", "members", ..] => "members",
            ["org", "tokens", ..] => "tokens",
            ["org", "import", ..] => "migration",
            _ => "",
        };
        (cur == key).then_some("page")
    };
    let link = move |sub: &'static str| move || format!("/p/{}/{sub}", project.get());
    let user_line = move || {
        let p = project.get();
        let role = s.project_role(&p);
        let pname = s.project(&p).map(|x| x.name).unwrap_or_default();
        match role.as_str() {
            "owner" | "admin" if s.org_role() == role => crate::util::role_title(&role),
            r => format!("{} · {}", crate::util::role_title(r), pname),
        }
    };
    let projects = Signal::derive(move || {
        s.projects
            .get()
            .into_iter()
            .map(|p| (p.slug, p.name))
            .collect::<Vec<_>>()
    });
    view! {
        <nav aria-label="Main" style="width: 100%; min-height: 100vh; box-sizing: border-box; padding: 24px 16px; display: flex; flex-direction: column; gap: 24px; font-family: var(--font-sans); color: var(--ink);">
            <A href="/" attr:style="display: flex; align-items: center; gap: 10px; padding: 0 12px; text-decoration: none; color: var(--ink);">
                <span aria-hidden="true" style="width: 10px; height: 10px; background: var(--signal);"></span>
                <span style="font: 600 20px/28px var(--font-sans); letter-spacing: -0.01em;">"Vexil"</span>
            </A>
            <div style="display: flex; flex-direction: column; gap: 6px; padding: 0 12px;">
                <label class="ln-label" for="vx-project">"Project"</label>
                <select id="vx-project" class="ln-input" style="height: 40px;" on:change=move |ev| sel.set(event_target_value(&ev)) prop:value=move || sel.get()>
                    <For each=move || projects.get() key=|p| p.0.clone() let((slug, name))>
                        <option value=slug.clone() selected=move || sel.get() == slug>{name}</option>
                    </For>
                </select>
            </div>
            <div class="vx-nav">
                <a href=link("flags") aria-current=move || active("flags")><Icon name="flags"/>"Flags"</a>
                <a href=link("segments") aria-current=move || active("segments")><Icon name="segments"/>"Segments"</a>
                <a href=link("evaluate") aria-current=move || active("evaluate")><Icon name="evaluate"/>"Evaluate identity"</a>
                <a href=link("audit") aria-current=move || active("audit")><Icon name="audit"/>"Audit log"</a>
                <a href=link("stale") aria-current=move || active("stale")>
                    <Icon name="stale"/>"Stale flags"
                    <span class="ln-tab-count" style="margin-left: auto;">{move || s.stale_count.get().map(|n| n.to_string())}</span>
                </a>
                <a href=link("environments") aria-current=move || active("envs")><Icon name="envs"/>"Environments"</a>
            </div>
            <div class="vx-nav">
                <p class="ln-label" style="padding: 0 12px 6px;">"Organisation"</p>
                <Show when=move || s.can_org("member.read")>
                    <a href="/org/members" aria-current=move || active("members")><Icon name="members"/>"Members and roles"</a>
                </Show>
                <a href="/org/tokens" aria-current=move || active("tokens")><Icon name="tokens"/>"API tokens"</a>
                <Show when=move || s.can_org("project.create")>
                    <a href="/org/import" aria-current=move || active("migration")><Icon name="import"/>"Import from Flagsmith"</a>
                </Show>
            </div>
            <div style="margin-top: auto; display: flex; flex-direction: column; gap: 12px;">
                {mock_role_switcher()}
                <a href="/account/security" aria-label="Account security" style="display: flex; align-items: center; gap: 10px; padding: 16px 12px 0; border-top: 1px solid var(--rule); text-decoration: none; color: var(--ink);">
                    <span class="vx-av">{move || crate::util::initials(&s.user_name())}</span>
                    <div style="display: flex; flex-direction: column; min-width: 0;">
                        <span style="font: 600 14px/20px var(--font-sans);">{move || s.user_name()}</span>
                        <span class="ln-muted">{user_line}</span>
                    </div>
                </a>
            </div>
        </nav>
    }
}

#[cfg(feature = "mock")]
fn mock_role_switcher() -> impl IntoView {
    let s = session();
    let role = RwSignal::new(crate::api::mock::current_role());
    Effect::new(move |prev: Option<String>| {
        let r = role.get();
        if prev.is_some_and(|p| p != r) {
            crate::api::mock::set_role(&r);
            s.load();
        }
        r
    });
    view! {
        <div class="vx-mockbar">
            <label class="ln-label" for="vx-mockrole">"Mock · sign in as"</label>
            <select id="vx-mockrole" class="ln-input vx-select-sm" on:change=move |ev| role.set(event_target_value(&ev))>
                {["owner", "editor", "toggler", "viewer"].into_iter().map(|r| view! {
                    <option value=r selected=move || role.get() == r>{crate::util::role_title(r)}</option>
                }).collect_view()}
            </select>
        </div>
    }
}

#[cfg(not(feature = "mock"))]
fn mock_role_switcher() -> impl IntoView {}

#[component]
fn HomeRedirect() -> impl IntoView {
    let s = session();
    let navigate = use_navigate();
    let project = current_project();
    Effect::new(move |_| {
        let p = project.get();
        if !p.is_empty() {
            navigate(&format!("/p/{p}/flags"), Default::default());
        }
    });
    let _ = s;
    view! { <p class="ln-muted">"Loading projects…"</p> }
}

#[component]
fn NotFound() -> impl IntoView {
    view! {
        <div class="vx-signin">
            <div class="vx-sheet vx-signin-card">
                <p class="ln-label">"404"</p>
                <h1 class="vx-h2">"Nothing here"</h1>
                <a class="ln-btn ln-btn-primary" href="/">"Back to flags"</a>
            </div>
        </div>
    }
}
