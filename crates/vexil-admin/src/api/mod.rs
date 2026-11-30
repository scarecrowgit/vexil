//! Route table for `/admin/api/v1` (05 §3).

pub mod audit;
pub mod changes;
pub mod evaluate;
pub mod export;
pub mod features;
pub mod matrix;
pub mod members;
pub mod org;
pub mod projects;
pub mod segments;
pub mod tokens;

use axum::Router;
use axum::routing::{delete, get, post, put};

use crate::auth::{login, me, oidc};
use crate::state::AppState;

pub fn routes() -> Router<AppState> {
    let p = "/projects/{project}";
    let e = "/projects/{project}/environments/{env}";
    let f = "/projects/{project}/features/{feature}";
    let s = "/projects/{project}/features/{feature}/states/{env}";
    Router::new()
        // auth
        .route("/auth/login", post(login::login))
        .route("/auth/login/totp", post(login::login_totp))
        .route("/auth/oidc/{provider}/start", get(oidc::start))
        .route("/auth/oidc/{provider}/callback", get(oidc::callback))
        .route("/auth/logout", post(login::logout))
        .route("/auth/logout-everywhere", post(login::logout_everywhere))
        .route("/invites/{token}/accept", post(login::accept_invite))
        // org and me
        .route("/org", get(org::get_org).patch(org::patch_org))
        .route("/org/transfer-ownership", post(org::transfer_ownership))
        .route("/me", get(me::get_me).patch(me::patch_me))
        .route("/me/permissions", get(me::permissions))
        .route("/me/password", post(me::change_password))
        .route("/me/totp", post(me::totp_enroll).delete(me::totp_disable))
        .route("/me/totp/confirm", post(me::totp_confirm))
        .route("/me/sessions", get(me::sessions))
        .route("/me/sessions/{session_id}", delete(me::delete_session))
        // members, invites, bindings, service accounts, tokens
        .route("/members", get(members::list_members))
        .route(
            "/members/{user_id}",
            get(members::get_member)
                .patch(members::patch_member)
                .delete(members::delete_member),
        )
        .route(
            "/invites",
            get(members::list_invites).post(members::create_invite),
        )
        .route("/invites/{invite_id}", delete(members::revoke_invite))
        .route(&format!("{p}/role-bindings"), get(members::list_bindings))
        .route(
            &format!("{p}/role-bindings/{{user_id}}"),
            put(members::put_project_binding).delete(members::delete_project_binding),
        )
        .route(
            &format!("{e}/role-bindings/{{user_id}}"),
            put(members::put_env_binding).delete(members::delete_env_binding),
        )
        .route(
            "/service-accounts",
            get(members::list_service_accounts).post(members::create_service_account),
        )
        .route(
            "/service-accounts/{user_id}",
            axum::routing::patch(members::patch_service_account)
                .delete(members::delete_service_account),
        )
        .route(
            "/tokens",
            get(tokens::list_tokens).post(tokens::create_token),
        )
        .route(
            "/tokens/{token_id}",
            get(tokens::get_token)
                .patch(tokens::patch_token)
                .delete(tokens::revoke_token),
        )
        // projects and environments
        .route(
            "/projects",
            get(projects::list_projects).post(projects::create_project),
        )
        .route(
            p,
            get(projects::get_project)
                .patch(projects::patch_project)
                .delete(projects::delete_project),
        )
        .route(
            &format!("{p}/environments"),
            get(projects::list_envs).post(projects::create_env),
        )
        .route(
            e,
            get(projects::get_env)
                .patch(projects::patch_env)
                .delete(projects::delete_env),
        )
        .route(&format!("{e}/clone"), post(projects::clone_env))
        .route(&format!("{e}/keys"), get(projects::get_keys))
        .route(
            &format!("{e}/keys/client/rotate"),
            post(projects::rotate_client_key),
        )
        .route(
            &format!("{e}/keys/client/previous"),
            delete(projects::expire_previous_key),
        )
        .route(
            &format!("{e}/keys/server/rotate"),
            post(projects::rotate_server_key),
        )
        .route(
            &format!("{e}/keys/server"),
            delete(projects::delete_server_key),
        )
        .route(&format!("{e}/states"), get(features::env_states))
        .route(&format!("{e}/identities"), get(features::list_identities))
        .route(
            &format!("{e}/identities/{{identifier}}"),
            get(features::get_identity).delete(features::delete_identity),
        )
        // features, states, overrides
        .route(
            &format!("{p}/features"),
            get(features::list_features).post(features::create_feature),
        )
        .route(
            f,
            get(features::get_feature)
                .patch(features::patch_feature)
                .delete(features::delete_feature),
        )
        .route(&format!("{f}/archive"), post(features::archive))
        .route(&format!("{f}/unarchive"), post(features::unarchive))
        .route(&format!("{f}/states"), get(features::feature_states))
        .route(s, get(features::get_state).patch(features::patch_state))
        .route(
            &format!("{s}/segment-overrides"),
            get(features::list_segment_overrides),
        )
        .route(
            &format!("{s}/segment-overrides/reorder"),
            post(features::reorder_segment_overrides),
        )
        .route(
            &format!("{s}/segment-overrides/{{segment}}"),
            put(features::put_segment_override).delete(features::delete_segment_override),
        )
        .route(
            &format!("{s}/identity-overrides"),
            get(features::list_identity_overrides),
        )
        .route(
            &format!("{s}/identity-overrides/{{identifier}}"),
            put(features::put_identity_override).delete(features::delete_identity_override),
        )
        // segments
        .route(
            &format!("{p}/segments"),
            get(segments::list).post(segments::create),
        )
        .route(
            &format!("{p}/segments/{{segment}}"),
            get(segments::get_one)
                .patch(segments::patch)
                .delete(segments::delete_one),
        )
        .route(
            &format!("{p}/segments/{{segment}}/test"),
            post(segments::test),
        )
        .route(&format!("{p}/segment-test"), post(segments::test_draft))
        // matrix, reports, export/import
        .route(&format!("{p}/matrix"), get(matrix::matrix))
        .route(&format!("{p}/reports/stale"), get(matrix::stale))
        .route(&format!("{p}/export"), get(export::export))
        .route(&format!("{p}/import"), post(export::import_into))
        .route("/project-imports", post(export::import_new))
        .route("/imports/flagsmith", post(export::flagsmith_not_here))
        .route("/imports/{import_id}", get(export::flagsmith_not_here))
        .route(
            "/imports/{import_id}/apply",
            post(export::flagsmith_not_here),
        )
        // changes, change requests, evaluate, audit
        .route("/changes", post(changes::apply_changes))
        .route(
            "/change-requests",
            get(changes::list_crs).post(changes::create_cr),
        )
        .route(
            "/change-requests/{cr_id}",
            get(changes::get_cr)
                .patch(changes::patch_cr)
                .delete(changes::withdraw_cr),
        )
        .route(
            "/change-requests/{cr_id}/approve",
            post(changes::approve_cr),
        )
        .route("/change-requests/{cr_id}/reject", post(changes::reject_cr))
        .route("/change-requests/{cr_id}/apply", post(changes::apply_cr))
        .route("/evaluate", post(evaluate::evaluate))
        .route("/audit", get(audit::list))
        .route("/audit/{audit_id}", get(audit::get_one))
        .route("/audit/{audit_id}/revert", post(audit::revert_one))
        .route("/audit/groups/{group_id}/revert", post(audit::revert_group))
}
