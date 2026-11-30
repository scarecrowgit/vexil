//! Flag evaluation (03-evaluation.md §2).
//!
//! Precedence per feature: identity override → segment override (lowest `priority`, then lowest
//! id) → environment state. Traits come only from the request.

use std::sync::Arc;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::document::{CompiledChoice, CompiledFeature, EnvironmentDocument};
use crate::traits::Trait;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Reason {
    Default,
    Segment {
        segment_id: i64,
        segment_name: Arc<str>,
        override_id: i64,
    },
    Identity {
        override_id: i64,
    },
}

/// A resolved flag that borrows the pre-rendered outcome from the document (hot path).
#[derive(Debug, Clone)]
pub struct Resolved<'d> {
    pub feature: &'d CompiledFeature,
    pub choice: &'d CompiledChoice,
    pub reason: Reason,
}

/// An owned evaluation result (admin `/evaluate`, UI preview, shadow tool).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvaluatedFlag {
    pub feature_id: i64,
    pub name: String,
    pub state_id: i64,
    pub enabled: bool,
    /// `feature_state_value` as sent on the wire (D8).
    pub value: Value,
    pub reason: Reason,
}

const UNKNOWN: u8 = 0;
const YES: u8 = 1;
const NO: u8 = 2;

/// Resolves every feature of the environment, in wire order (by name).
///
/// `identifier = None` is `GET /flags/`: no identity overrides and no segments.
pub fn resolve<'d>(
    doc: &'d EnvironmentDocument,
    identifier: Option<&str>,
    traits: &[Trait],
    now: DateTime<Utc>,
) -> Vec<Resolved<'d>> {
    let id_ovr = identifier.and_then(|id| doc.identity_overrides.get(id));
    // Each segment is evaluated at most once per request, lazily.
    let mut memo = vec![
        UNKNOWN;
        if identifier.is_some() {
            doc.segments.len()
        } else {
            0
        }
    ];
    let env_key: &str = &doc.client_key;

    doc.features
        .iter()
        .enumerate()
        .map(|(fi, f)| {
            if let Some(o) = id_ovr.and_then(|v| {
                v.iter()
                    .find(|o| o.feature == fi && o.expires_at.is_none_or(|t| t > now))
            }) {
                return Resolved {
                    feature: f,
                    choice: &o.choice,
                    reason: Reason::Identity { override_id: o.id },
                };
            }
            if identifier.is_some() {
                for so in f.segment_overrides.iter() {
                    let state = &mut memo[so.segment];
                    if *state == UNKNOWN {
                        *state = if doc.segments[so.segment].matches(identifier, env_key, traits) {
                            YES
                        } else {
                            NO
                        };
                    }
                    if *state == YES {
                        let seg = &doc.segments[so.segment];
                        return Resolved {
                            feature: f,
                            choice: &so.choice,
                            reason: Reason::Segment {
                                segment_id: seg.id,
                                segment_name: seg.name.clone(),
                                override_id: so.id,
                            },
                        };
                    }
                }
            }
            Resolved {
                feature: f,
                choice: &f.default,
                reason: Reason::Default,
            }
        })
        .collect()
}

/// Owned evaluation of every feature (see [`resolve`]).
pub fn evaluate(
    doc: &EnvironmentDocument,
    identifier: Option<&str>,
    traits: &[Trait],
    now: DateTime<Utc>,
) -> Vec<EvaluatedFlag> {
    resolve(doc, identifier, traits, now)
        .into_iter()
        .map(|r| EvaluatedFlag {
            feature_id: r.feature.id,
            name: r.feature.name.to_string(),
            state_id: r.feature.state_id,
            enabled: r.choice.enabled,
            value: r.choice.value.clone(),
            reason: r.reason,
        })
        .collect()
}
