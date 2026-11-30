//! Periodic housekeeping, run by the binary every minute on admin replicas: expired identity
//! overrides (audited as `identity_override.expire` by `system`), finished key grace periods and
//! stale sessions. Safe to run on several replicas at once (row locks, `SKIP LOCKED`).

use serde_json::{Value, json};
use sqlx::{PgPool, Row};

use crate::audit::{self, Actor, Extra, Obj};

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct SweepReport {
    pub identity_overrides: u64,
    pub previous_keys: u64,
    pub sessions: u64,
}

pub async fn sweep(pool: &PgPool) -> anyhow::Result<SweepReport> {
    let mut rep = SweepReport::default();
    let mut tx = pool.begin().await?;
    let rows = sqlx::query(
        "DELETE FROM identity_override io USING project p, environment e, feature f
          WHERE io.id IN (SELECT id FROM identity_override WHERE expires_at <= now() FOR UPDATE SKIP LOCKED LIMIT 500)
            AND p.id = io.project_id AND e.id = io.environment_id AND f.id = io.feature_id
      RETURNING io.id, io.identifier, io.enabled, io.value, io.comment, io.expires_at, io.version,
                p.id AS pid, p.slug AS pslug, e.id AS eid, e.slug AS eslug, f.id AS fid, f.name AS fname",
    )
    .fetch_all(&mut *tx)
    .await?;
    let actor = Actor::system();
    for r in &rows {
        let obj = Obj {
            kind: "identity_override",
            id: Some(r.get("id")),
            project: Some(r.get("pslug")),
            environment: Some(r.get("eslug")),
            feature: Some(r.get("fname")),
            identifier: Some(r.get("identifier")),
            project_id: Some(r.get("pid")),
            environment_id: Some(r.get("eid")),
            feature_id: Some(r.get("fid")),
            ..Default::default()
        };
        let before = json!({
            "enabled": r.get::<bool, _>("enabled"), "value": r.get::<Option<Value>, _>("value"),
            "comment": r.get::<String, _>("comment"), "expires_at": r.get::<Option<chrono::DateTime<chrono::Utc>>, _>("expires_at"),
            "version": r.get::<i64, _>("version"),
        });
        audit::record(
            &mut tx,
            &actor,
            "identity_override.expire",
            &obj,
            Some(before),
            None,
            &Extra::default(),
        )
        .await
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    }
    rep.identity_overrides = rows.len() as u64;
    rep.previous_keys = sqlx::query(
        "UPDATE environment SET previous_client_key = NULL, previous_client_key_expires_at = NULL
          WHERE previous_client_key_expires_at <= now()",
    )
    .execute(&mut *tx)
    .await?
    .rows_affected();
    rep.sessions = sqlx::query(
        "DELETE FROM user_session s USING organisation o WHERE s.expires_at <= now() OR s.last_seen_at + o.session_idle_ttl <= now()",
    )
    .execute(&mut *tx)
    .await?
    .rows_affected();
    tx.commit().await?;
    Ok(rep)
}
