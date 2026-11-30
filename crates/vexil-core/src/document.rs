//! Environment snapshots (02-data-model.md §5, D5).
//!
//! [`EnvironmentData`] is the plain serde form: what `vexil-store` loads, what the optional
//! on-disk cache holds, what the admin `/evaluate` and the UI preview use.
//! [`EnvironmentDocument`] is the compiled, immutable form the runtime serves from, and
//! [`Snapshot`] indexes documents by environment id and by key.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

use crate::segment::{CompiledSegment, SegmentData, SegmentError};
use crate::value::{ValueKind, to_wire};
use crate::wire;

/// Format version of [`EnvironmentData`] (bump on incompatible changes to the on-disk cache).
pub const FORMAT: u16 = 1;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EnvironmentData {
    pub format: u16,
    pub environment_id: i64,
    pub project_id: i64,
    #[serde(default)]
    pub project_slug: String,
    #[serde(default)]
    pub slug: String,
    #[serde(default)]
    pub name: String,
    pub revision: i64,
    /// Latest change time of the environment, its states and overrides. Sent to SDKs as
    /// `X-Flagsmith-Document-Updated-At`; deterministic for a given revision.
    pub updated_at: DateTime<Utc>,
    pub client_key: String,
    /// Old client key still accepted until the instant (D12.3).
    #[serde(default)]
    pub previous_client_key: Option<(String, DateTime<Utc>)>,
    /// SHA-256 of the server key, if one was issued.
    #[serde(default)]
    pub server_key_hash: Option<[u8; 32]>,
    /// `None` = accept any trait key.
    #[serde(default)]
    pub trait_allowlist: Option<Vec<String>>,
    /// Every feature of the project (archived ones included), any order.
    pub features: Vec<FeatureData>,
    /// Segments referenced by this environment's overrides.
    #[serde(default)]
    pub segments: Vec<SegmentData>,
    #[serde(default)]
    pub segment_overrides: Vec<SegmentOverrideData>,
    #[serde(default)]
    pub identity_overrides: Vec<IdentityOverrideData>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FeatureData {
    pub id: i64,
    pub name: String,
    pub kind: ValueKind,
    /// `feature_state.id`; `0` when the row is missing (treated as off, no value).
    pub state_id: i64,
    pub enabled: bool,
    pub value: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SegmentOverrideData {
    pub id: i64,
    pub feature_id: i64,
    pub segment_id: i64,
    pub priority: i32,
    pub enabled: bool,
    pub value: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IdentityOverrideData {
    pub id: i64,
    pub feature_id: i64,
    pub identifier: String,
    pub enabled: bool,
    pub value: Option<Value>,
    #[serde(default)]
    pub expires_at: Option<DateTime<Utc>>,
}

/// One possible outcome for a feature: the environment default or an override.
#[derive(Debug, Clone)]
pub struct CompiledChoice {
    pub enabled: bool,
    /// `feature_state_value` as sent on the wire (D8).
    pub value: Value,
    /// The whole pre-serialised flag object: `{"feature":{..},"enabled":..,"feature_state_value":..}`.
    pub fragment: Box<[u8]>,
}

#[derive(Debug, Clone)]
pub struct CompiledFeature {
    pub id: i64,
    pub name: Arc<str>,
    pub kind: ValueKind,
    pub state_id: i64,
    pub default: CompiledChoice,
    /// Sorted by `(priority, id)`: the first matching one wins.
    pub segment_overrides: Box<[CompiledSegmentOverride]>,
}

#[derive(Debug, Clone)]
pub struct CompiledSegmentOverride {
    pub id: i64,
    /// Index into [`EnvironmentDocument::segments`].
    pub segment: usize,
    pub priority: i32,
    pub choice: CompiledChoice,
}

#[derive(Debug, Clone)]
pub struct CompiledIdentityOverride {
    pub id: i64,
    /// Index into [`EnvironmentDocument::features`].
    pub feature: usize,
    pub expires_at: Option<DateTime<Utc>>,
    pub choice: CompiledChoice,
}

/// Compiled, immutable environment, shared behind an `Arc`.
#[derive(Debug)]
pub struct EnvironmentDocument {
    pub environment_id: i64,
    pub project_id: i64,
    pub revision: i64,
    pub client_key: Box<str>,
    /// Features ordered by name (the order of every flags array on the wire).
    pub features: Box<[CompiledFeature]>,
    pub segments: Box<[CompiledSegment]>,
    pub identity_overrides: HashMap<Box<str>, Box<[CompiledIdentityOverride]>>,
    pub trait_allowlist: Option<HashSet<Box<str>>>,
    /// Earliest identity-override or previous-key expiry still in the future at build time
    /// (the runtime rebuilds the document from [`Self::data`] then; no query needed).
    pub next_expiry: Option<DateTime<Utc>>,
    /// Pre-serialised `GET /api/v1/flags/` body.
    pub flags_body: Arc<[u8]>,
    /// Strong ETag `"<env_id>.<revision>"` (quotes included).
    pub flags_etag: Box<str>,
    /// `X-Flagsmith-Document-Updated-At` value (Unix seconds with fraction).
    pub updated_at_header: Box<str>,
    /// Segments whose stored rules failed to compile (they never match).
    pub compile_errors: Vec<(i64, SegmentError)>,
    data: EnvironmentData,
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum DocumentError {
    #[error("unsupported snapshot format {0} (expected {FORMAT})")]
    Format(u16),
}

impl EnvironmentDocument {
    /// Compiles an environment. Malformed segments never fail the document: they are compiled
    /// as "never matches" and listed in `compile_errors`. Overrides pointing at unknown features
    /// or segments are skipped. Expired identity overrides are kept and filtered per request.
    pub fn compile(data: EnvironmentData) -> Result<EnvironmentDocument, DocumentError> {
        if data.format != FORMAT {
            return Err(DocumentError::Format(data.format));
        }

        // Segments.
        let mut segments = Vec::with_capacity(data.segments.len());
        let mut segment_idx = HashMap::with_capacity(data.segments.len());
        let mut compile_errors = Vec::new();
        for s in &data.segments {
            let c = CompiledSegment::compile_or_never(s);
            if let Some(e) = &c.compile_error {
                compile_errors.push((s.id, e.clone()));
            }
            segment_idx.insert(s.id, segments.len());
            segments.push(c);
        }

        // Features, ordered by name (byte order = code point order).
        let mut feats: Vec<&FeatureData> = data.features.iter().collect();
        feats.sort_by(|a, b| a.name.cmp(&b.name).then(a.id.cmp(&b.id)));
        let feature_idx: HashMap<i64, usize> =
            feats.iter().enumerate().map(|(i, f)| (f.id, i)).collect();

        let mut seg_ovr: Vec<Vec<CompiledSegmentOverride>> = vec![Vec::new(); feats.len()];
        for o in &data.segment_overrides {
            let (Some(&fi), Some(&si)) = (
                feature_idx.get(&o.feature_id),
                segment_idx.get(&o.segment_id),
            ) else {
                continue;
            };
            let f = feats[fi];
            seg_ovr[fi].push(CompiledSegmentOverride {
                id: o.id,
                segment: si,
                priority: o.priority,
                choice: choice(f, o.enabled, &o.value),
            });
        }

        let features: Box<[CompiledFeature]> = feats
            .iter()
            .zip(seg_ovr)
            .map(|(f, mut so)| {
                so.sort_by_key(|o| (o.priority, o.id));
                CompiledFeature {
                    id: f.id,
                    name: f.name.as_str().into(),
                    kind: f.kind,
                    state_id: f.state_id,
                    default: choice(f, f.enabled, &f.value),
                    segment_overrides: so.into(),
                }
            })
            .collect();

        // Identity overrides grouped by identifier.
        let mut by_ident: HashMap<Box<str>, Vec<CompiledIdentityOverride>> = HashMap::new();
        let mut next_expiry: Option<DateTime<Utc>> = None;
        for o in &data.identity_overrides {
            let Some(&fi) = feature_idx.get(&o.feature_id) else {
                continue;
            };
            if let Some(t) = o.expires_at {
                next_expiry = Some(next_expiry.map_or(t, |n| n.min(t)));
            }
            by_ident
                .entry(o.identifier.as_str().into())
                .or_default()
                .push(CompiledIdentityOverride {
                    id: o.id,
                    feature: fi,
                    expires_at: o.expires_at,
                    choice: choice(feats[fi], o.enabled, &o.value),
                });
        }
        if let Some((_, t)) = &data.previous_client_key {
            next_expiry = Some(next_expiry.map_or(*t, |n| n.min(*t)));
        }
        let identity_overrides = by_ident
            .into_iter()
            .map(|(k, mut v)| {
                v.sort_by_key(|o| (o.feature, o.id));
                (k, v.into_boxed_slice())
            })
            .collect();

        let mut flags_body = Vec::with_capacity(
            features
                .iter()
                .map(|f| f.default.fragment.len() + 1)
                .sum::<usize>()
                + 2,
        );
        flags_body.push(b'[');
        for (i, f) in features.iter().enumerate() {
            if i > 0 {
                flags_body.push(b',');
            }
            flags_body.extend_from_slice(&f.default.fragment);
        }
        flags_body.push(b']');

        Ok(EnvironmentDocument {
            environment_id: data.environment_id,
            project_id: data.project_id,
            revision: data.revision,
            client_key: data.client_key.as_str().into(),
            features,
            segments: segments.into(),
            identity_overrides,
            trait_allowlist: data
                .trait_allowlist
                .as_ref()
                .map(|l| l.iter().map(|k| k.as_str().into()).collect()),
            next_expiry,
            flags_body: flags_body.into(),
            flags_etag: wire::etag(data.environment_id, data.revision).into(),
            updated_at_header: wire::updated_at_header(data.updated_at).into(),
            compile_errors,
            data,
        })
    }

    /// The data this document was compiled from.
    pub fn data(&self) -> &EnvironmentData {
        &self.data
    }

    /// Re-compiles from the in-memory data (e.g. at `next_expiry`), dropping identity overrides
    /// and a previous client key that have expired by `now`.
    pub fn recompile_at(&self, now: DateTime<Utc>) -> Result<EnvironmentDocument, DocumentError> {
        let mut data = self.data.clone();
        data.identity_overrides
            .retain(|o| o.expires_at.is_none_or(|t| t > now));
        if data
            .previous_client_key
            .as_ref()
            .is_some_and(|(_, t)| *t <= now)
        {
            data.previous_client_key = None;
        }
        EnvironmentDocument::compile(data)
    }

    pub fn feature_index(&self, name: &str) -> Option<usize> {
        self.features.binary_search_by(|f| (*f.name).cmp(name)).ok()
    }

    /// Is the trait key accepted by the environment's allow list?
    pub fn trait_allowed(&self, key: &str) -> bool {
        self.trait_allowlist
            .as_ref()
            .is_none_or(|l| l.contains(key))
    }
}

fn choice(f: &FeatureData, enabled: bool, value: &Option<Value>) -> CompiledChoice {
    let wire_value = to_wire(f.kind, value);
    let fragment = wire::flag_fragment(f.id, &f.name, enabled, &wire_value);
    CompiledChoice {
        enabled,
        value: wire_value,
        fragment,
    }
}

// ---------------------------------------------------------------------------------------------
// Snapshot
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct ClientKeyEntry {
    pub doc: Arc<EnvironmentDocument>,
    /// Set for a previous (rotated-out) key: it stops resolving at this instant.
    pub expires_at: Option<DateTime<Utc>>,
}

/// What a replica holds behind `ArcSwap`: every environment, indexed by id and by key.
#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    pub by_env: HashMap<i64, Arc<EnvironmentDocument>>,
    /// Current **and** previous (until expiry) client keys.
    pub by_client_key: HashMap<Box<str>, ClientKeyEntry>,
    pub by_server_key_hash: HashMap<[u8; 32], Arc<EnvironmentDocument>>,
}

impl Snapshot {
    pub fn from_documents(docs: impl IntoIterator<Item = Arc<EnvironmentDocument>>) -> Snapshot {
        let by_env = docs.into_iter().map(|d| (d.environment_id, d)).collect();
        Snapshot::index(by_env)
    }

    fn index(by_env: HashMap<i64, Arc<EnvironmentDocument>>) -> Snapshot {
        let mut by_client_key = HashMap::with_capacity(by_env.len() * 2);
        let mut by_server_key_hash = HashMap::new();
        for doc in by_env.values() {
            if let Some((k, t)) = &doc.data.previous_client_key {
                by_client_key.insert(
                    k.as_str().into(),
                    ClientKeyEntry {
                        doc: doc.clone(),
                        expires_at: Some(*t),
                    },
                );
            }
            // Current keys win over a previous key with the same value (cannot happen: UNIQUE).
            by_client_key.insert(
                doc.client_key.clone(),
                ClientKeyEntry {
                    doc: doc.clone(),
                    expires_at: None,
                },
            );
            if let Some(h) = doc.data.server_key_hash {
                by_server_key_hash.insert(h, doc.clone());
            }
        }
        Snapshot {
            by_env,
            by_client_key,
            by_server_key_hash,
        }
    }

    /// Resolves an `X-Environment-Key` client key at `now`.
    #[inline]
    pub fn client_key(&self, key: &str, now: DateTime<Utc>) -> Option<&Arc<EnvironmentDocument>> {
        let e = self.by_client_key.get(key)?;
        match e.expires_at {
            Some(t) if t <= now => None,
            _ => Some(&e.doc),
        }
    }

    /// Resolves a server key by its SHA-256.
    #[inline]
    pub fn server_key(&self, hash: &[u8; 32]) -> Option<&Arc<EnvironmentDocument>> {
        self.by_server_key_hash.get(hash)
    }

    /// A new snapshot with `doc` inserted or replacing its environment.
    pub fn with_document(&self, doc: Arc<EnvironmentDocument>) -> Snapshot {
        let mut by_env = self.by_env.clone();
        by_env.insert(doc.environment_id, doc);
        Snapshot::index(by_env)
    }

    /// A new snapshot without the environment.
    pub fn without_environment(&self, env_id: i64) -> Snapshot {
        let mut by_env = self.by_env.clone();
        by_env.remove(&env_id);
        Snapshot::index(by_env)
    }

    /// `(environment_id, revision)` of every environment.
    pub fn revisions(&self) -> impl Iterator<Item = (i64, i64)> + '_ {
        self.by_env.values().map(|d| (d.environment_id, d.revision))
    }

    pub fn revision_of(&self, env_id: i64) -> Option<i64> {
        self.by_env.get(&env_id).map(|d| d.revision)
    }

    pub fn len(&self) -> usize {
        self.by_env.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_env.is_empty()
    }
}
