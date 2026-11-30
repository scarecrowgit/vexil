//! `POST /evaluate`: what an identity sees, with reasons (05 §16). Uses the same `vexil-core`
//! engine and the same snapshot loader (`vexil-store`) as the runtime, so the answer is what the
//! runtime serves at this revision.

use axum::Json;
use axum::extract::State;
use chrono::Utc;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;
use vexil_core::segment::CompiledSegment;
use vexil_core::wire::TraitJson;
use vexil_core::{EnvironmentDocument, Reason};

use crate::auth::Auth;
use crate::error::{ApiError, ApiResult};
use crate::http::Body;
use crate::model;
use crate::state::AppState;
use crate::validate;

#[derive(Deserialize)]
pub struct EvalInput {
    project: String,
    environment: String,
    #[serde(default)]
    identifier: Option<String>,
    #[serde(default)]
    traits: Option<Value>,
    #[serde(default)]
    features: Option<Vec<String>>,
    #[serde(default)]
    explain: bool,
}

pub async fn evaluate(
    State(state): State<AppState>,
    auth: Auth,
    Body(b): Body<EvalInput>,
) -> ApiResult<Json<Value>> {
    let mut conn = state.pool.acquire().await?;
    let p = model::project(&mut conn, &auth, &b.project).await?;
    let e = model::env(&mut conn, &auth, &p, &b.environment).await?;
    auth.authz.require_env(
        "evaluate.run",
        p.id,
        e.id,
        &format!("{}/{}", p.slug, e.slug),
    )?;
    if let Some(id) = &b.identifier {
        validate::identifier(id)?;
    }
    let data = vexil_store::snapshot::load_environment(&state.pool, e.id)
        .await?
        .ok_or_else(|| ApiError::not_found("environment"))?;
    let doc = EnvironmentDocument::compile(data)
        .map_err(|err| ApiError::internal(format!("snapshot: {err}")))?;
    let traits: Vec<_> = validate::traits(&b.traits)?
        .into_iter()
        .filter(|t| doc.trait_allowed(&t.key))
        .collect();
    let now = Utc::now();
    let ident = b.identifier.as_deref();
    let data = doc.data();
    let flags = vexil_core::eval::evaluate(&doc, ident, &traits, now);
    let mut out = Vec::with_capacity(flags.len());
    for f in &flags {
        if b.features
            .as_ref()
            .is_some_and(|list| !list.iter().any(|n| n == &f.name))
        {
            continue;
        }
        let (value, reason) = match &f.reason {
            Reason::Default => {
                let v = data
                    .features
                    .iter()
                    .find(|x| x.id == f.feature_id)
                    .and_then(|x| x.value.clone());
                (v, json!({ "kind": "default" }))
            }
            Reason::Segment {
                segment_name,
                override_id,
                ..
            } => {
                let so = data.segment_overrides.iter().find(|o| o.id == *override_id);
                (
                    so.and_then(|o| o.value.clone()),
                    json!({ "kind": "segment_override", "segment": segment_name.as_ref(), "priority": so.map(|o| o.priority) }),
                )
            }
            Reason::Identity { override_id } => {
                let io = data
                    .identity_overrides
                    .iter()
                    .find(|o| o.id == *override_id);
                let comment: Option<String> =
                    sqlx::query("SELECT comment FROM identity_override WHERE id = $1")
                        .bind(override_id)
                        .fetch_optional(&mut *conn)
                        .await?
                        .map(|r| r.get("comment"));
                (
                    io.and_then(|o| o.value.clone()),
                    json!({ "kind": "identity_override", "comment": comment, "expires_at": io.and_then(|o| o.expires_at) }),
                )
            }
        };
        out.push(json!({ "feature": f.name, "enabled": f.enabled, "value": value, "wire_value": f.value, "reason": reason }));
    }
    let segments: Vec<Value> = match ident {
        Some(id) => data
            .segments
            .iter()
            .map(|s| json!({ "name": s.name, "matches": CompiledSegment::compile_or_never(s).matches(Some(id), &data.client_key, &traits) }))
            .collect(),
        None => vec![],
    };
    let mut body = json!({
        "environment_revision": data.revision, "identifier": ident, "flags": out, "segments": segments,
        "evaluated_at": now,
    });
    if b.explain {
        let resolved = vexil_core::eval::resolve(&doc, ident, &traits, now);
        let mut buf = Vec::new();
        match ident {
            Some(id) => {
                let tj: Vec<TraitJson> = traits
                    .iter()
                    .map(|t| TraitJson {
                        trait_key: t.key.clone(),
                        trait_value: t.value.to_json(),
                        transient: None,
                    })
                    .collect();
                vexil_core::wire::write_identity_response(id, &resolved, &tj, &mut buf);
            }
            None => vexil_core::wire::write_flags_array(&resolved, &mut buf),
        }
        body["wire"] = serde_json::from_slice(&buf)?;
    }
    Ok(Json(body))
}
