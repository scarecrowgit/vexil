//! Roles, permissions and their resolution (06-rbac-security.md §2–§5).

use std::collections::{BTreeMap, HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::error::ApiError;

/// Project/environment role. Total order: viewer < toggler < editor < admin.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Viewer = 1,
    Toggler = 2,
    Editor = 3,
    Admin = 4,
}

impl Role {
    pub fn parse(s: &str) -> Option<Role> {
        Some(match s {
            "viewer" => Role::Viewer,
            "toggler" => Role::Toggler,
            "editor" => Role::Editor,
            "admin" => Role::Admin,
            _ => return None,
        })
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Role::Viewer => "viewer",
            Role::Toggler => "toggler",
            Role::Editor => "editor",
            Role::Admin => "admin",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OrgRole {
    Viewer = 1,
    Member = 2,
    Admin = 3,
    Owner = 4,
}

impl OrgRole {
    pub fn parse(s: &str) -> Option<OrgRole> {
        Some(match s {
            "owner" => OrgRole::Owner,
            "admin" => OrgRole::Admin,
            "member" => OrgRole::Member,
            "viewer" => OrgRole::Viewer,
            _ => return None,
        })
    }
    pub fn as_str(self) -> &'static str {
        match self {
            OrgRole::Owner => "owner",
            OrgRole::Admin => "admin",
            OrgRole::Member => "member",
            OrgRole::Viewer => "viewer",
        }
    }
}

/// Scope level of a permission (05 §1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Org,
    Project,
    Env,
}

/// Canonical permission list (05 §1) with scope level and the lowest role that holds it
/// (`None` for org permissions, which come from the org role).
pub const PERMISSIONS: &[(&str, Level, Option<Role>)] = &[
    ("org.read", Level::Org, None),
    ("org.manage", Level::Org, None),
    ("org.transfer_ownership", Level::Org, None),
    ("member.read", Level::Org, None),
    ("member.manage", Level::Org, None),
    ("project.create", Level::Org, None),
    ("token.manage_own", Level::Org, None),
    ("token.manage_service", Level::Org, None),
    ("token.manage_all", Level::Org, None),
    ("project.read", Level::Project, Some(Role::Viewer)),
    ("report.read", Level::Project, Some(Role::Viewer)),
    ("audit.read", Level::Project, Some(Role::Viewer)),
    ("evaluate.run", Level::Env, Some(Role::Viewer)),
    ("state.toggle", Level::Env, Some(Role::Toggler)),
    ("state.edit_value", Level::Env, Some(Role::Toggler)),
    ("identity_override.write", Level::Env, Some(Role::Toggler)),
    ("key.read_client", Level::Env, Some(Role::Toggler)),
    ("change_request.create", Level::Env, Some(Role::Toggler)),
    ("feature.create", Level::Project, Some(Role::Editor)),
    ("feature.edit", Level::Project, Some(Role::Editor)),
    ("feature.archive", Level::Project, Some(Role::Editor)),
    ("segment.write", Level::Project, Some(Role::Editor)),
    ("segment_override.write", Level::Env, Some(Role::Editor)),
    ("export.read", Level::Project, Some(Role::Editor)),
    ("feature.delete", Level::Project, Some(Role::Admin)),
    ("key.manage_server", Level::Env, Some(Role::Admin)),
    ("key.rotate_client", Level::Env, Some(Role::Admin)),
    ("environment.manage", Level::Project, Some(Role::Admin)),
    ("change_request.approve", Level::Env, Some(Role::Admin)),
    ("project.manage", Level::Project, Some(Role::Admin)),
];

/// Permissions a `read` token keeps (06 §5.1).
const READ_ONLY: &[&str] = &[
    "org.read",
    "member.read",
    "project.read",
    "report.read",
    "audit.read",
    "evaluate.run",
    "export.read",
    "key.read_client",
];

/// Permissions a token never gets, whatever its owner holds (06 §5.2).
const NEVER_FOR_TOKENS: &[&str] = &[
    "org.manage",
    "org.transfer_ownership",
    "member.manage",
    "token.manage_own",
    "token.manage_service",
    "token.manage_all",
    "change_request.approve",
];

pub fn level_of(perm: &str) -> Option<Level> {
    PERMISSIONS.iter().find(|p| p.0 == perm).map(|p| p.1)
}

pub fn role_has(role: Role, perm: &str) -> bool {
    PERMISSIONS
        .iter()
        .any(|(p, _, min)| *p == perm && min.is_some_and(|m| role >= m))
}

pub fn org_role_perms(r: OrgRole) -> &'static [&'static str] {
    match r {
        OrgRole::Owner => &[
            "org.read",
            "org.manage",
            "org.transfer_ownership",
            "member.read",
            "member.manage",
            "project.create",
            "token.manage_own",
            "token.manage_service",
            "token.manage_all",
        ],
        OrgRole::Admin => &[
            "org.read",
            "member.read",
            "member.manage",
            "project.create",
            "token.manage_own",
            "token.manage_service",
            "token.manage_all",
        ],
        OrgRole::Member | OrgRole::Viewer => &["org.read", "token.manage_own"],
    }
}

/// `api_token.scope` (stored with ids).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct TokenScope {
    pub access: Access,
    pub max_role: Role,
    #[serde(default)]
    pub project_ids: Option<Vec<i64>>,
    #[serde(default)]
    pub environment_ids: Option<Vec<i64>>,
    #[serde(default = "default_org_scope")]
    pub org: OrgScope,
}

fn default_org_scope() -> OrgScope {
    OrgScope::None
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Access {
    Read,
    Write,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OrgScope {
    None,
    /// `org.read` + `member.read`.
    Read,
    /// `Read` + `project.create` (seeding/CI agents), still capped by the owner's org role.
    Write,
}

/// Everything needed to answer "may this principal do X here?" for one request.
#[derive(Clone, Debug)]
pub struct Authz {
    pub org_role: OrgRole,
    /// (project_id, environment_id or None) -> role
    pub bindings: HashMap<(i64, Option<i64>), Role>,
    pub token: Option<TokenAuthz>,
}

#[derive(Clone, Debug)]
pub struct TokenAuthz {
    pub scope: TokenScope,
    /// environment id -> project id, for the environments in `scope.environment_ids`
    pub env_projects: HashMap<i64, i64>,
}

impl Authz {
    fn implicit_admin(&self) -> bool {
        matches!(self.org_role, OrgRole::Owner | OrgRole::Admin)
    }

    /// The user's own role (no token ceiling).
    fn user_project_role(&self, project_id: i64) -> Role {
        if self.implicit_admin() {
            return Role::Admin;
        }
        self.bindings
            .get(&(project_id, None))
            .copied()
            .unwrap_or(Role::Viewer)
    }

    fn user_env_role(&self, project_id: i64, env_id: i64) -> Role {
        if self.implicit_admin() {
            return Role::Admin;
        }
        if let Some(r) = self.bindings.get(&(project_id, Some(env_id))) {
            return *r;
        }
        self.user_project_role(project_id)
    }

    fn token_covers_project(&self, project_id: i64) -> bool {
        let Some(t) = &self.token else { return true };
        if let Some(ps) = &t.scope.project_ids
            && !ps.contains(&project_id)
        {
            return false;
        }
        if t.scope.environment_ids.is_some() {
            return t.env_projects.values().any(|p| *p == project_id);
        }
        true
    }

    fn token_covers_env(&self, project_id: i64, env_id: i64) -> bool {
        if !self.token_covers_project(project_id) {
            return false;
        }
        match &self.token {
            Some(t) => t
                .scope
                .environment_ids
                .as_ref()
                .is_none_or(|es| es.contains(&env_id)),
            None => true,
        }
    }

    /// Effective project role; `None` = the project is invisible (→ 404).
    pub fn project_role(&self, project_id: i64) -> Option<Role> {
        let r = self.user_project_role(project_id);
        match &self.token {
            None => Some(r),
            Some(t) => self
                .token_covers_project(project_id)
                .then(|| r.min(t.scope.max_role)),
        }
    }

    /// Effective environment role; `None` = the environment is invisible.
    pub fn env_role(&self, project_id: i64, env_id: i64) -> Option<Role> {
        let r = self.user_env_role(project_id, env_id);
        match &self.token {
            None => Some(r),
            Some(t) => self
                .token_covers_env(project_id, env_id)
                .then(|| r.min(t.scope.max_role)),
        }
    }

    fn token_allows(&self, perm: &str) -> bool {
        match &self.token {
            None => true,
            Some(t) => {
                !NEVER_FOR_TOKENS.contains(&perm)
                    && (t.scope.access == Access::Write || READ_ONLY.contains(&perm))
            }
        }
    }

    pub fn org_has(&self, perm: &str) -> bool {
        if !org_role_perms(self.org_role).contains(&perm) || !self.token_allows(perm) {
            return false;
        }
        match &self.token {
            None => true,
            Some(t) => match t.scope.org {
                OrgScope::None => false,
                OrgScope::Read => matches!(perm, "org.read" | "member.read"),
                OrgScope::Write => matches!(perm, "org.read" | "member.read" | "project.create"),
            },
        }
    }

    pub fn project_has(&self, perm: &str, project_id: i64) -> bool {
        self.token_allows(perm)
            && self
                .project_role(project_id)
                .is_some_and(|r| role_has(r, perm))
    }

    pub fn env_has(&self, perm: &str, project_id: i64, env_id: i64) -> bool {
        self.token_allows(perm)
            && self
                .env_role(project_id, env_id)
                .is_some_and(|r| role_has(r, perm))
    }

    /// Project visibility: any role at project level or in any environment (06 §2.3).
    pub fn can_see_project(&self, project_id: i64) -> bool {
        self.project_role(project_id).is_some()
    }

    pub fn require_org(&self, perm: &str) -> Result<(), ApiError> {
        if self.org_has(perm) {
            Ok(())
        } else {
            Err(ApiError::forbidden(perm, "organisation"))
        }
    }

    pub fn require_project(
        &self,
        perm: &str,
        project_id: i64,
        label: &str,
    ) -> Result<(), ApiError> {
        if self.project_has(perm, project_id) {
            Ok(())
        } else {
            Err(ApiError::forbidden(perm, format!("project {label}"))
                .with("your_role", self.project_role(project_id).map(Role::as_str)))
        }
    }

    pub fn require_env(
        &self,
        perm: &str,
        project_id: i64,
        env_id: i64,
        label: &str,
    ) -> Result<(), ApiError> {
        if self.env_has(perm, project_id, env_id) {
            Ok(())
        } else {
            Err(ApiError::forbidden(perm, format!("environment {label}"))
                .with("environment", label)
                .with(
                    "your_role",
                    self.env_role(project_id, env_id).map(Role::as_str),
                ))
        }
    }

    pub fn org_perms(&self) -> Vec<&'static str> {
        PERMISSIONS
            .iter()
            .filter(|p| p.1 == Level::Org && self.org_has(p.0))
            .map(|p| p.0)
            .collect()
    }

    pub fn project_perms(&self, project_id: i64) -> Vec<&'static str> {
        PERMISSIONS
            .iter()
            .filter(|p| p.1 == Level::Project && self.project_has(p.0, project_id))
            .map(|p| p.0)
            .collect()
    }

    pub fn env_perms(&self, project_id: i64, env_id: i64) -> Vec<&'static str> {
        PERMISSIONS
            .iter()
            .filter(|p| p.1 == Level::Env && self.env_has(p.0, project_id, env_id))
            .map(|p| p.0)
            .collect()
    }

    /// Every permission the principal holds, keyed for subset checks (token creation, invites).
    pub fn all_perms(&self, projects: &[(i64, Vec<i64>)]) -> HashSet<(String, i64, i64)> {
        let mut out = HashSet::new();
        for p in self.org_perms() {
            out.insert((p.to_owned(), 0, 0));
        }
        for (pid, envs) in projects {
            for p in self.project_perms(*pid) {
                out.insert((p.to_owned(), *pid, 0));
            }
            for e in envs {
                for p in self.env_perms(*pid, *e) {
                    out.insert((p.to_owned(), *pid, *e));
                }
            }
        }
        out
    }
}

/// The permission table rendered as a matrix (for docs/tests): role -> permissions.
pub fn role_matrix() -> BTreeMap<&'static str, Vec<&'static str>> {
    let mut m = BTreeMap::new();
    for r in [Role::Viewer, Role::Toggler, Role::Editor, Role::Admin] {
        m.insert(
            r.as_str(),
            PERMISSIONS
                .iter()
                .filter(|p| role_has(r, p.0))
                .map(|p| p.0)
                .collect(),
        );
    }
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    fn member(bindings: &[((i64, Option<i64>), Role)]) -> Authz {
        Authz {
            org_role: OrgRole::Member,
            bindings: bindings.iter().copied().collect(),
            token: None,
        }
    }

    #[test]
    fn env_binding_beats_project_binding() {
        let a = member(&[((1, None), Role::Editor), ((1, Some(3)), Role::Viewer)]);
        assert!(a.env_has("state.toggle", 1, 2));
        assert!(!a.env_has("state.toggle", 1, 3));
        assert!(a.project_has("feature.create", 1));
    }

    #[test]
    fn env_editor_does_not_grant_project_perms() {
        let a = member(&[((1, Some(2)), Role::Editor)]);
        assert!(a.env_has("segment_override.write", 1, 2));
        assert!(!a.project_has("feature.create", 1));
    }

    #[test]
    fn org_admin_is_admin_everywhere() {
        let a = Authz {
            org_role: OrgRole::Admin,
            bindings: [((1, Some(2)), Role::Viewer)].into_iter().collect(),
            token: None,
        };
        assert!(a.env_has("key.manage_server", 1, 2));
        assert!(!a.org_has("org.manage"));
    }

    #[test]
    fn token_ceiling_and_read_access() {
        let mut a = member(&[((1, None), Role::Editor)]);
        a.token = Some(TokenAuthz {
            scope: TokenScope {
                access: Access::Write,
                max_role: Role::Toggler,
                project_ids: Some(vec![1]),
                environment_ids: None,
                org: OrgScope::None,
            },
            env_projects: HashMap::new(),
        });
        assert!(a.env_has("state.toggle", 1, 5));
        assert!(!a.project_has("feature.create", 1));
        assert!(!a.project_has("segment.write", 1));
        assert!(a.project_role(2).is_none());
        assert!(!a.org_has("org.read"));
        a.token.as_mut().unwrap().scope.access = Access::Read;
        assert!(!a.env_has("state.toggle", 1, 5));
        assert!(a.project_has("project.read", 1));
    }

    #[test]
    fn token_org_write_is_capped_by_owner() {
        let scope = TokenScope {
            access: Access::Write,
            max_role: Role::Admin,
            project_ids: None,
            environment_ids: None,
            org: OrgScope::Write,
        };
        let mut a = Authz {
            org_role: OrgRole::Admin,
            bindings: HashMap::new(),
            token: Some(TokenAuthz {
                scope: scope.clone(),
                env_projects: HashMap::new(),
            }),
        };
        assert!(a.org_has("project.create"));
        assert!(!a.org_has("member.manage"));
        a.org_role = OrgRole::Member;
        assert!(
            !a.org_has("project.create"),
            "a member owner cannot pass project.create to a token"
        );
        a.token.as_mut().unwrap().scope.access = Access::Read;
        a.org_role = OrgRole::Admin;
        assert!(
            !a.org_has("project.create"),
            "read tokens never create projects"
        );
    }

    #[test]
    fn token_env_scope() {
        let mut a = member(&[((1, None), Role::Editor)]);
        a.token = Some(TokenAuthz {
            scope: TokenScope {
                access: Access::Write,
                max_role: Role::Editor,
                project_ids: None,
                environment_ids: Some(vec![10]),
                org: OrgScope::None,
            },
            env_projects: [(10, 1)].into_iter().collect(),
        });
        assert!(a.env_has("state.toggle", 1, 10));
        assert!(a.env_role(1, 11).is_none());
        assert!(a.project_has("feature.create", 1));
        assert!(a.project_role(2).is_none());
    }

    #[test]
    fn every_permission_has_a_level() {
        for p in crate::rbac::PERMISSIONS {
            assert!(level_of(p.0).is_some());
        }
        assert_eq!(
            role_matrix()["viewer"],
            vec!["project.read", "report.read", "audit.read", "evaluate.run"]
        );
    }
}
