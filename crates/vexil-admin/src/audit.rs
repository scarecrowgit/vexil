//! Audit writer: one `audit_event` row per changed object, in the caller's transaction (05 §17, 06 §10).

use serde_json::{Map, Value, json};
use sqlx::PgConnection;

use crate::error::ApiError;
use crate::http::RequestMeta;

/// Who performed a change.
#[derive(Clone, Debug)]
pub struct Actor {
    pub kind: &'static str,
    pub user_id: Option<i64>,
    pub token_id: Option<i64>,
    pub label: String,
    pub meta: RequestMeta,
}

impl Actor {
    pub fn system() -> Self {
        Actor {
            kind: "system",
            user_id: None,
            token_id: None,
            label: "system".into(),
            meta: RequestMeta::default(),
        }
    }
}

/// Denormalised description of the changed object (kept in `after._meta.object` so the log stays
/// readable after renames and deletions).
#[derive(Clone, Debug, Default)]
pub struct Obj {
    pub kind: &'static str,
    pub id: Option<i64>,
    pub project: Option<String>,
    pub environment: Option<String>,
    pub feature: Option<String>,
    pub segment: Option<String>,
    pub identifier: Option<String>,
    pub name: Option<String>,
    pub project_id: Option<i64>,
    pub environment_id: Option<i64>,
    pub feature_id: Option<i64>,
}

impl Obj {
    pub fn label(&self) -> String {
        let parts: Vec<&str> = [
            &self.project,
            &self.environment,
            &self.feature,
            &self.segment,
            &self.identifier,
            &self.name,
        ]
        .into_iter()
        .filter_map(|p| p.as_deref())
        .collect();
        if parts.is_empty() {
            self.kind.to_owned()
        } else {
            parts.join("/")
        }
    }

    fn json(&self) -> Value {
        json!({
            "kind": self.kind, "id": self.id, "project": self.project, "environment": self.environment,
            "feature": self.feature, "segment": self.segment, "identifier": self.identifier, "name": self.name,
        })
    }
}

#[derive(Clone, Debug, Default)]
pub struct Extra {
    pub comment: Option<String>,
    pub change_request_id: Option<i64>,
    pub revert_of: Option<i64>,
}

/// Inserts one audit event. `before`/`after` are object snapshots (None for create/delete).
pub async fn record(
    conn: &mut PgConnection,
    actor: &Actor,
    action: &str,
    obj: &Obj,
    before: Option<Value>,
    after: Option<Value>,
    extra: &Extra,
) -> Result<i64, ApiError> {
    let mut meta = Map::new();
    meta.insert("object".into(), obj.json());
    if let Some(r) = extra.revert_of {
        meta.insert("revert_of".into(), r.into());
    }
    let after = match after {
        Some(Value::Object(mut m)) => {
            m.insert("_meta".into(), Value::Object(meta));
            Value::Object(m)
        }
        Some(other) => json!({ "value": other, "_meta": meta }),
        None => json!({ "_deleted": true, "_meta": meta }),
    };
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO audit_event (request_id, actor_kind, actor_user_id, actor_token_id, actor_label, action,
                                  object_type, object_id, object_label, project_id, environment_id, feature_id,
                                  change_request_id, before, after, comment, ip, user_agent)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17::text::inet,$18)
         RETURNING id",
    )
    .bind(actor.meta.request_id.as_deref())
    .bind(actor.kind)
    .bind(actor.user_id)
    .bind(actor.token_id)
    .bind(&actor.label)
    .bind(action)
    .bind(obj.kind)
    .bind(obj.id)
    .bind(obj.label())
    .bind(obj.project_id)
    .bind(obj.environment_id)
    .bind(obj.feature_id)
    .bind(extra.change_request_id)
    .bind(before)
    .bind(after)
    .bind(extra.comment.as_deref().filter(|c| !c.trim().is_empty()))
    .bind(actor.meta.ip.as_deref())
    .bind(actor.meta.user_agent.as_deref())
    .fetch_one(conn)
    .await?;
    Ok(id)
}

/// The audit group of the current transaction (05 §2: one request = one transaction = one group).
pub async fn group_id(conn: &mut PgConnection) -> Result<String, ApiError> {
    Ok(sqlx::query_scalar("SELECT pg_current_xact_id()::text")
        .fetch_one(conn)
        .await?)
}

/// Strips the internal `_meta` / `_deleted` keys from a stored `after`.
pub fn public_after(after: &Option<Value>) -> Option<Value> {
    match after {
        Some(Value::Object(m)) if m.contains_key("_deleted") => None,
        Some(Value::Object(m)) => {
            let mut m = m.clone();
            m.remove("_meta");
            Some(Value::Object(m))
        }
        other => other.clone(),
    }
}

pub fn meta_of(after: &Option<Value>) -> Value {
    after
        .as_ref()
        .and_then(|a| a.get("_meta"))
        .cloned()
        .unwrap_or(Value::Null)
}

/// Shallow RFC 6902 diff of two objects (top-level keys).
pub fn diff(before: &Option<Value>, after: &Option<Value>) -> Vec<Value> {
    let empty = Map::new();
    let b = before.as_ref().and_then(Value::as_object).unwrap_or(&empty);
    let a = after.as_ref().and_then(Value::as_object).unwrap_or(&empty);
    let mut out = Vec::new();
    for (k, av) in a {
        if k == "version" || k.starts_with('_') {
            continue;
        }
        match b.get(k) {
            None => out.push(json!({ "op": "add", "path": format!("/{k}"), "value": av })),
            Some(bv) if bv != av => out
                .push(json!({ "op": "replace", "path": format!("/{k}"), "from": bv, "value": av })),
            _ => {}
        }
    }
    for (k, bv) in b {
        if k == "version" || k.starts_with('_') {
            continue;
        }
        if !a.contains_key(k) {
            out.push(json!({ "op": "remove", "path": format!("/{k}"), "from": bv }));
        }
    }
    out
}
