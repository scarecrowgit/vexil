//! App-wide context: session, permissions, projects, members, toasts.

use crate::api::{self, ApiError, Method, types::*};
use leptos::prelude::*;

// ───────────── toasts ─────────────

#[derive(Clone, Debug, PartialEq)]
pub struct ToastItem {
    pub id: u64,
    pub text: String,
    /// Audit group to revert when Undo is pressed.
    pub undo_group: Option<String>,
    pub error: bool,
}

#[derive(Clone, Copy)]
pub struct Toasts {
    pub items: RwSignal<Vec<ToastItem>>,
    next: StoredValue<u64>,
    /// Bumped after a successful Undo, so pages refetch.
    pub reverted: RwSignal<u64>,
}

impl Toasts {
    pub fn new() -> Self {
        Self {
            items: RwSignal::new(vec![]),
            next: StoredValue::new(1),
            reverted: RwSignal::new(0),
        }
    }
    fn push_item(&self, text: String, undo_group: Option<String>, error: bool) {
        let id = self.next.get_value();
        self.next.set_value(id + 1);
        self.items.update(|v| {
            v.push(ToastItem {
                id,
                text,
                undo_group,
                error,
            });
            if v.len() > 3 {
                v.remove(0);
            }
        });
    }
    pub fn info(&self, text: impl Into<String>) {
        self.push_item(text.into(), None, false);
    }
    pub fn undoable(&self, text: impl Into<String>, group: Option<String>) {
        self.push_item(text.into(), group, false);
    }
    pub fn error(&self, e: &ApiError) {
        if matches!(e, ApiError::Unauthenticated)
            && let Some(s) = use_context::<SessionCtx>()
        {
            s.me.set(None);
            s.checked.set(true);
        }
        self.push_item(e.message(), None, true);
    }
    pub fn dismiss(&self, id: u64) {
        self.items.update(|v| v.retain(|t| t.id != id));
    }
    pub fn undo(&self, id: u64, group: String) {
        let this = *self;
        self.dismiss(id);
        leptos::task::spawn_local(async move {
            let path = format!("/audit/groups/{}/revert", api::enc(&group));
            match api::write(
                Method::Post,
                &path,
                Some(serde_json::json!({"comment": "Undo within 5 s"})),
                None,
            )
            .await
            {
                Ok(_) => {
                    this.reverted.update(|n| *n += 1);
                    this.info("Undone. The revert is in the audit log.");
                }
                Err(ApiError::Conflict { .. }) => {
                    this.info("Can't undo: it was changed since. See the audit log.")
                }
                Err(e) => this.error(&e),
            }
        });
    }
}

pub fn toasts() -> Toasts {
    expect_context::<Toasts>()
}

// ───────────── session ─────────────

#[derive(Clone, Copy)]
pub struct SessionCtx {
    pub me: RwSignal<Option<Me>>,
    /// `true` once `/me` has answered (either way).
    pub checked: RwSignal<bool>,
    pub perms: RwSignal<EffectivePermissions>,
    pub projects: RwSignal<Vec<Project>>,
    pub members: RwSignal<Vec<Member>>,
    pub stale_count: RwSignal<Option<usize>>,
}

impl SessionCtx {
    pub fn new() -> Self {
        Self {
            me: RwSignal::new(None),
            checked: RwSignal::new(false),
            perms: RwSignal::new(EffectivePermissions::default()),
            projects: RwSignal::new(vec![]),
            members: RwSignal::new(vec![]),
            stale_count: RwSignal::new(None),
        }
    }

    /// Load `/me`, permissions, projects and members. Called on boot and after sign-in.
    pub fn load(self) {
        leptos::task::spawn_local(async move {
            match api::get::<Me>("/me").await {
                Ok(me) => {
                    self.me.set(Some(me));
                    self.reload_context().await;
                }
                Err(_) => self.me.set(None),
            }
            self.checked.set(true);
        });
    }

    pub async fn reload_context(self) {
        if let Ok(p) = api::get::<EffectivePermissions>("/me/permissions").await {
            self.perms.set(p);
        }
        if let Ok(p) = api::get::<Page<Project>>("/projects").await {
            self.projects.set(p.items);
        }
        if let Ok(m) = api::get::<Page<Member>>("/members?limit=500").await {
            self.members.set(m.items);
        }
    }

    pub fn user_name(&self) -> String {
        self.me.with(|m| {
            m.as_ref()
                .and_then(|m| m.user.as_ref())
                .map(|u| u.name.clone())
                .unwrap_or_default()
        })
    }
    pub fn user_id(&self) -> Option<i64> {
        self.me
            .with(|m| m.as_ref().and_then(|m| m.user.as_ref()).map(|u| u.id))
    }

    pub fn org_role(&self) -> String {
        self.perms.with(|p| p.org_role.clone())
    }

    fn is_org_admin(p: &EffectivePermissions) -> bool {
        p.org_role == "owner" || p.org_role == "admin"
    }

    /// Org-level permission (e.g. `member.read`, `project.create`, `token.manage_service`).
    pub fn can_org(&self, perm: &str) -> bool {
        self.perms
            .with(|p| Self::is_org_admin(p) || p.org.iter().any(|x| x == perm))
    }

    /// Project-level permission (e.g. `feature.create`, `segment.write`).
    pub fn can_project(&self, project: &str, perm: &str) -> bool {
        self.perms.with(|p| {
            Self::is_org_admin(p)
                || p.projects
                    .get(project)
                    .is_some_and(|pp| pp.project.iter().any(|x| x == perm))
        })
    }

    /// Environment-level permission (e.g. `state.toggle`, `identity_override.write`).
    pub fn can_env(&self, project: &str, env: &str, perm: &str) -> bool {
        self.perms.with(|p| {
            Self::is_org_admin(p)
                || p.projects
                    .get(project)
                    .and_then(|pp| pp.environments.get(env))
                    .is_some_and(|e| e.permissions.iter().any(|x| x == perm))
        })
    }

    /// Effective role name in a project ("owner" for org owners).
    pub fn project_role(&self, project: &str) -> String {
        self.perms.with(|p| {
            if Self::is_org_admin(p) {
                p.org_role.clone()
            } else {
                p.projects
                    .get(project)
                    .and_then(|pp| pp.role.clone())
                    .unwrap_or_else(|| "viewer".into())
            }
        })
    }

    pub fn env_role(&self, project: &str, env: &str) -> String {
        self.perms.with(|p| {
            if Self::is_org_admin(p) {
                return "admin".into();
            }
            let pp = p.projects.get(project);
            pp.and_then(|pp| pp.environments.get(env))
                .and_then(|e| e.role.clone())
                .or_else(|| pp.and_then(|pp| pp.role.clone()))
                .unwrap_or_else(|| "viewer".into())
        })
    }

    pub fn member_name(&self, id: i64) -> String {
        self.members.with(|m| {
            m.iter()
                .find(|m| m.id == id)
                .map(|m| m.name.clone())
                .unwrap_or_else(|| format!("#{id}"))
        })
    }

    pub fn project(&self, slug: &str) -> Option<Project> {
        self.projects
            .with(|p| p.iter().find(|p| p.slug == slug).cloned())
    }
}

pub fn session() -> SessionCtx {
    expect_context::<SessionCtx>()
}

/// Role badge + one line, as on top of the matrix ("role strip").
pub fn role_strip(project: &str) -> (String, String) {
    let s = session();
    let role = s.project_role(project);
    let envs: Vec<String> = s.projects.with(|ps| {
        ps.iter()
            .find(|p| p.slug == project)
            .map(|p| p.environments.iter().map(|e| e.slug.clone()).collect())
            .unwrap_or_default()
    });
    let writable: Vec<String> = envs
        .iter()
        .filter(|e| s.can_env(project, e, "state.toggle"))
        .cloned()
        .collect();
    let pname = s
        .project(project)
        .map(|p| p.name)
        .unwrap_or_else(|| project.to_string());
    match role.as_str() {
        "owner" => ("Owner".into(), "Full access to every project, environment, key and member.".into()),
        "admin" => ("Admin".into(), format!("Full access to {pname}: flags, segments, environments and keys.")),
        "editor" if writable.len() < envs.len() => {
            let ro: Vec<&String> = envs.iter().filter(|e| !writable.contains(e)).collect();
            (
                format!("Editor · {}", writable.join(", ")),
                format!(
                    "You can edit flags, segments and overrides in {}. {} {} view only for you.",
                    join_human(&writable),
                    join_human(&ro.iter().map(|s| s.to_string()).collect::<Vec<_>>()),
                    if ro.len() == 1 { "is" } else { "are" }
                ),
            )
        }
        "editor" => ("Editor".into(), format!("You can edit flags, segments and overrides everywhere in {pname}.")),
        "toggler" => (
            "Toggler".into(),
            "You can switch flags, change values and set identity overrides. Creating flags or segments needs Editor.".into(),
        ),
        _ => ("Viewer".into(), "Read only. Ask a project Admin for Editor or Toggler access.".into()),
    }
}

pub fn join_human(items: &[String]) -> String {
    match items.len() {
        0 => String::new(),
        1 => items[0].clone(),
        n => format!("{} and {}", items[..n - 1].join(", "), items[n - 1]),
    }
}
