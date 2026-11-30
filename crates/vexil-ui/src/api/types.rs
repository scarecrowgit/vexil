//! DTOs for the Admin API (`openapi/admin.yaml`). Fields the UI does not read are left out;
//! everything optional is `#[serde(default)]` so the UI tolerates additive API changes.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct UserRef {
    pub id: i64,
    #[serde(default)]
    pub email: Option<String>,
    pub name: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Actor {
    pub kind: String, // user | token | system | import
    #[serde(default)]
    pub id: Option<i64>,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub owner: Option<UserRef>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Page<T> {
    #[serde(default = "Vec::new")]
    pub items: Vec<T>,
    #[serde(default)]
    pub next_cursor: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LoginResult {
    pub status: String, // ok | totp_required
    #[serde(default)]
    pub challenge: Option<String>,
    #[serde(default)]
    pub me: Option<Me>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Me {
    pub kind: String,
    #[serde(default)]
    pub user: Option<UserRef>,
    pub org_role: String,
    #[serde(default)]
    pub totp_enabled: bool,
    #[serde(default)]
    pub session_expires_at: Option<String>,
    #[serde(default)]
    pub version: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct EnvPerms {
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub permissions: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ProjectPerms {
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub project: Vec<String>,
    #[serde(default)]
    pub environments: BTreeMap<String, EnvPerms>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct EffectivePermissions {
    #[serde(default)]
    pub org_role: String,
    #[serde(default)]
    pub org: Vec<String>,
    #[serde(default)]
    pub projects: BTreeMap<String, ProjectPerms>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Session {
    pub id: String,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub last_seen_at: String,
    #[serde(default)]
    pub expires_at: String,
    #[serde(default)]
    pub ip: String,
    #[serde(default)]
    pub user_agent: String,
    #[serde(default)]
    pub current: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct OrgSettings {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub require_2fa: bool,
    #[serde(default)]
    pub lockout_threshold: i64,
    #[serde(default)]
    pub archive_min_days: i64,
    #[serde(default)]
    pub version: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Member {
    pub id: i64,
    pub kind: String, // human | service
    #[serde(default)]
    pub email: Option<String>,
    pub name: String,
    pub org_role: String,
    #[serde(default)]
    pub disabled: bool,
    #[serde(default)]
    pub totp_enabled: bool,
    #[serde(default)]
    pub auth_methods: Vec<String>,
    #[serde(default)]
    pub last_login_at: Option<String>,
    #[serde(default)]
    pub version: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RoleBinding {
    pub user: UserRef,
    pub project: String,
    #[serde(default)]
    pub environment: Option<String>,
    pub role: String,
    #[serde(default)]
    pub version: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Invite {
    #[serde(default)]
    pub id: i64,
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub org_role: String,
    #[serde(default)]
    pub expires_at: String,
    /// Only in the create response, shown once.
    #[serde(default)]
    pub url: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Environment {
    pub id: i64,
    #[serde(default)]
    pub project: String,
    pub slug: String,
    pub name: String,
    pub protected: bool,
    #[serde(default)]
    pub approval_required: bool,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub ui_group: Option<String>,
    #[serde(default)]
    pub sort_order: i64,
    #[serde(default)]
    pub revision: i64,
    #[serde(default)]
    pub version: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Project {
    pub id: i64,
    pub slug: String,
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub environments: Vec<Environment>,
    #[serde(default)]
    pub version: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ServerKeyMeta {
    pub prefix: String,
    #[serde(default)]
    pub created_at: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct EnvironmentKeys {
    #[serde(default)]
    pub client_key: Option<String>,
    #[serde(default)]
    pub previous_client_key: Option<String>,
    #[serde(default)]
    pub previous_client_key_expires_at: Option<String>,
    #[serde(default)]
    pub server_key: Option<ServerKeyMeta>,
    /// SDK `api` URL of the runtime (VEXIL_PUBLIC_RUNTIME_URL); `None` when not configured.
    #[serde(default)]
    pub runtime_url: Option<String>,
    /// Only in the rotate response, shown once.
    #[serde(default)]
    pub server_key_secret: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Feature {
    pub id: i64,
    #[serde(default)]
    pub project: String,
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub owners: Vec<UserRef>,
    pub value_kind: String,
    #[serde(default)]
    pub value_schema: Option<Value>,
    #[serde(default)]
    pub legacy_name: bool,
    #[serde(default)]
    pub archived: bool,
    #[serde(default)]
    pub archived_at: Option<String>,
    #[serde(default)]
    pub deletable_after: Option<String>,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub last_changed_at: Option<String>,
    #[serde(default)]
    pub version: i64,
    #[serde(default)]
    pub states: Vec<FeatureState>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FeatureState {
    #[serde(default)]
    pub project: String,
    #[serde(default)]
    pub feature: String,
    pub environment: String,
    pub enabled: bool,
    #[serde(default)]
    pub value: Value,
    #[serde(default)]
    pub segment_overrides_count: i64,
    #[serde(default)]
    pub identity_overrides_count: i64,
    #[serde(default)]
    pub updated_at: Option<String>,
    #[serde(default)]
    pub updated_by: Option<Actor>,
    pub version: i64,
    #[serde(default)]
    pub segment_overrides: Vec<SegmentOverride>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Condition {
    #[serde(default, rename = "trait", skip_serializing_if = "String::is_empty")]
    pub trait_key: String,
    pub operator: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub values: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compare_as: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Rule {
    #[serde(rename = "type")]
    pub kind: String, // ALL | ANY | NONE
    #[serde(default)]
    pub conditions: Vec<Condition>,
    #[serde(default)]
    pub rules: Vec<Rule>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SegmentUse {
    pub feature: String,
    pub environment: String,
    #[serde(default)]
    pub priority: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Segment {
    pub id: i64,
    #[serde(default)]
    pub project: String,
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    pub rules: Rule,
    #[serde(default)]
    pub used_by: Vec<SegmentUse>,
    #[serde(default)]
    pub updated_at: Option<String>,
    #[serde(default)]
    pub version: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SegmentTestResult {
    pub matches: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SegmentOverride {
    pub segment: String,
    pub enabled: bool,
    #[serde(default)]
    pub value: Value,
    pub priority: i64,
    #[serde(default)]
    pub updated_at: Option<String>,
    #[serde(default)]
    pub version: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct IdentityOverride {
    pub identifier: String,
    #[serde(default)]
    pub feature: String,
    #[serde(default)]
    pub environment: String,
    pub enabled: bool,
    #[serde(default)]
    pub value: Value,
    #[serde(default)]
    pub comment: Option<String>,
    #[serde(default)]
    pub expires_at: Option<String>,
    #[serde(default)]
    pub version: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct MatrixEnv {
    pub slug: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub protected: bool,
    #[serde(default)]
    pub ui_group: Option<String>,
    #[serde(default)]
    pub revision: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct MatrixCell {
    pub enabled: bool,
    #[serde(default)]
    pub value: Value,
    pub version: i64,
    #[serde(default)]
    pub segment_overrides: i64,
    #[serde(default)]
    pub identity_overrides: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct MatrixFeature {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    pub value_kind: String,
    #[serde(default)]
    pub owners: Vec<i64>,
    #[serde(default)]
    pub archived: bool,
    #[serde(default)]
    pub last_changed_at: Option<String>,
    #[serde(default)]
    pub cells: BTreeMap<String, MatrixCell>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Matrix {
    pub project: String,
    pub environments: Vec<MatrixEnv>,
    pub features: Vec<MatrixFeature>,
    #[serde(default)]
    pub next_cursor: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Reason {
    pub kind: String, // default | segment_override | identity_override
    #[serde(default)]
    pub segment: Option<String>,
    #[serde(default)]
    pub priority: Option<i64>,
    #[serde(default)]
    pub comment: Option<String>,
    #[serde(default)]
    pub expires_at: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct EvaluatedFlag {
    pub feature: String,
    pub enabled: bool,
    #[serde(default)]
    pub value: Value,
    pub reason: Reason,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SegmentMatch {
    pub name: String,
    pub matches: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct EvaluateResult {
    #[serde(default)]
    pub environment_revision: i64,
    #[serde(default)]
    pub identifier: Option<String>,
    pub flags: Vec<EvaluatedFlag>,
    #[serde(default)]
    pub segments: Vec<SegmentMatch>,
    #[serde(default)]
    pub wire: Option<Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AuditObject {
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub project: Option<String>,
    #[serde(default)]
    pub environment: Option<String>,
    #[serde(default)]
    pub feature: Option<String>,
    #[serde(default)]
    pub segment: Option<String>,
    #[serde(default)]
    pub identifier: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AuditEvent {
    pub id: i64,
    pub at: String,
    #[serde(default)]
    pub group_id: Option<String>,
    pub actor: Actor,
    pub action: String,
    pub object: AuditObject,
    #[serde(default)]
    pub before: Option<Value>,
    #[serde(default)]
    pub after: Option<Value>,
    #[serde(default)]
    pub comment: Option<String>,
    #[serde(default)]
    pub ip: Option<String>,
    #[serde(default)]
    pub user_agent: Option<String>,
    #[serde(default)]
    pub revert_of: Option<i64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct StaleState {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub value: Value,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct StaleItem {
    pub feature: String,
    #[serde(default)]
    pub owners: Vec<i64>,
    #[serde(default)]
    pub value_kind: String,
    #[serde(default)]
    pub last_changed_at: Option<String>,
    #[serde(default)]
    pub days_unchanged: i64,
    /// `None` when the prod environments differ.
    #[serde(default)]
    pub state: Option<StaleState>,
    #[serde(default)]
    pub last_requested_at: Option<BTreeMap<String, Option<String>>>,
    #[serde(default)]
    pub suggestion: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct StaleReport {
    #[serde(default)]
    pub days: i64,
    #[serde(default)]
    pub environments: Vec<String>,
    #[serde(default)]
    pub items: Vec<StaleItem>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TokenEnv {
    pub project: String,
    pub environment: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TokenScope {
    pub access: String, // read | write
    pub max_role: String,
    #[serde(default)]
    pub projects: Option<Vec<String>>,
    #[serde(default)]
    pub environments: Option<Vec<TokenEnv>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub org: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Token {
    pub id: i64,
    pub name: String,
    pub kind: String,
    pub prefix: String,
    pub scope: TokenScope,
    pub owner: UserRef,
    #[serde(default)]
    pub created_by: Option<UserRef>,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub expires_at: Option<String>,
    #[serde(default)]
    pub last_used_at: Option<String>,
    #[serde(default)]
    pub revoked_at: Option<String>,
    /// Only in the create response, shown once.
    #[serde(default)]
    pub secret: Option<String>,
    #[serde(default)]
    pub version: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ServiceAccount {
    pub id: i64,
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    pub org_role: String,
    #[serde(default)]
    pub tokens_count: i64,
    #[serde(default)]
    pub version: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct InvalidName {
    pub project: String,
    pub name: String,
    #[serde(default)]
    pub suggestion: Option<String>,
    #[serde(default)]
    pub reason: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ImportPlan {
    #[serde(default)]
    pub invalid_names: Vec<InvalidName>,
    #[serde(default)]
    pub users_to_invite: Vec<String>,
    #[serde(default)]
    pub counts: BTreeMap<String, i64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FlagsmithImport {
    pub id: String,
    pub status: String, // analyzing | ready | applying | applied | failed
    #[serde(default)]
    pub plan: ImportPlan,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TotpEnrollment {
    pub secret: String,
    pub otpauth_uri: String,
    #[serde(default)]
    pub recovery_codes: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ChangeSetResult {
    #[serde(default)]
    pub group_id: Option<String>,
    pub applied: bool,
}
