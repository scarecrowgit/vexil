//! Loading environments into [`EnvironmentData`] (02-data-model.md §5) and the change channel.
//!
//! Every load runs in one `REPEATABLE READ READ ONLY` transaction, so the data and the revision
//! are a consistent pair. The runtime role only needs `SELECT` on the flag tables.

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::postgres::PgPool;
use sqlx::{Postgres, Row, Transaction};
use vexil_core::document::{
    EnvironmentData, FORMAT, FeatureData, IdentityOverrideData, SegmentOverrideData,
};
use vexil_core::segment::SegmentData;
use vexil_core::value::ValueKind;

/// `LISTEN` channel. Payload: `"<env_id>:<revision>"` or `"<env_id>:deleted"`.
pub const CHANNEL: &str = "vexil_env_changed";

/// A parsed `vexil_env_changed` payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Notification {
    Changed { env_id: i64, revision: i64 },
    Deleted { env_id: i64 },
}

/// Parses a notification payload; `None` for anything unexpected.
pub fn parse_notification(payload: &str) -> Option<Notification> {
    let (id, rest) = payload.split_once(':')?;
    let env_id = id.parse().ok()?;
    if rest == "deleted" {
        return Some(Notification::Deleted { env_id });
    }
    Some(Notification::Changed {
        env_id,
        revision: rest.parse().ok()?,
    })
}

async fn read_only_tx(pool: &PgPool) -> sqlx::Result<Transaction<'static, Postgres>> {
    pool.begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .await
}

/// Loads one environment, or `None` if it does not exist.
pub async fn load_environment(
    pool: &PgPool,
    env_id: i64,
) -> anyhow::Result<Option<EnvironmentData>> {
    let mut tx = read_only_tx(pool).await?;
    let mut envs = load(&mut tx, Some(env_id)).await?;
    tx.commit().await?;
    Ok(envs.pop())
}

/// Loads every environment.
pub async fn load_all(pool: &PgPool) -> anyhow::Result<Vec<EnvironmentData>> {
    let mut tx = read_only_tx(pool).await?;
    let envs = load(&mut tx, None).await?;
    tx.commit().await?;
    Ok(envs)
}

/// `(environment_id, revision)` for every environment (the 2 s safety-net poll).
pub async fn revisions(pool: &PgPool) -> anyhow::Result<Vec<(i64, i64)>> {
    let rows = sqlx::query("SELECT id, revision FROM environment ORDER BY id")
        .fetch_all(pool)
        .await?;
    Ok(rows
        .into_iter()
        .map(|r| (r.get::<i64, _>(0), r.get::<i64, _>(1)))
        .collect())
}

async fn load(
    tx: &mut Transaction<'static, Postgres>,
    env: Option<i64>,
) -> anyhow::Result<Vec<EnvironmentData>> {
    // 1. environments, with the latest change time of anything that affects their output
    let env_rows = sqlx::query(
        r#"
        SELECT e.id, e.project_id, p.slug AS project_slug, e.slug, e.name, e.revision,
               e.client_key, e.previous_client_key, e.previous_client_key_expires_at,
               e.server_key_hash, e.trait_allowlist,
               greatest(e.updated_at,
                        (SELECT max(updated_at) FROM feature_state     s WHERE s.environment_id = e.id),
                        (SELECT max(updated_at) FROM segment_override  o WHERE o.environment_id = e.id),
                        (SELECT max(updated_at) FROM identity_override i WHERE i.environment_id = e.id)
               ) AS changed_at
          FROM environment e JOIN project p ON p.id = e.project_id
         WHERE $1::bigint IS NULL OR e.id = $1
         ORDER BY e.id
        "#,
    )
    .bind(env)
    .fetch_all(&mut **tx)
    .await?;
    if env_rows.is_empty() {
        return Ok(Vec::new());
    }

    let mut envs: Vec<EnvironmentData> = Vec::with_capacity(env_rows.len());
    let mut idx: HashMap<i64, usize> = HashMap::with_capacity(env_rows.len());
    for r in &env_rows {
        let server_key_hash: Option<Vec<u8>> = r.get("server_key_hash");
        let prev_key: Option<String> = r.get("previous_client_key");
        let prev_exp: Option<DateTime<Utc>> = r.get("previous_client_key_expires_at");
        let id: i64 = r.get("id");
        idx.insert(id, envs.len());
        envs.push(EnvironmentData {
            format: FORMAT,
            environment_id: id,
            project_id: r.get("project_id"),
            project_slug: r.get("project_slug"),
            slug: r.get("slug"),
            name: r.get("name"),
            revision: r.get("revision"),
            updated_at: r.get("changed_at"),
            client_key: r.get("client_key"),
            previous_client_key: prev_key.zip(prev_exp),
            server_key_hash: server_key_hash.and_then(|h| <[u8; 32]>::try_from(h.as_slice()).ok()),
            trait_allowlist: r.get("trait_allowlist"),
            features: Vec::new(),
            segments: Vec::new(),
            segment_overrides: Vec::new(),
            identity_overrides: Vec::new(),
        });
    }

    // 2. every feature of each environment's project, with its state (missing row = off, no value)
    let rows = sqlx::query(
        r#"
        SELECT e.id AS env_id, f.id, f.name, f.value_kind,
               coalesce(fs.id, 0) AS state_id, coalesce(fs.enabled, false) AS enabled, fs.value
          FROM environment e
          JOIN feature f ON f.project_id = e.project_id
          LEFT JOIN feature_state fs ON fs.feature_id = f.id AND fs.environment_id = e.id
         WHERE $1::bigint IS NULL OR e.id = $1
         ORDER BY e.id, f.id
        "#,
    )
    .bind(env)
    .fetch_all(&mut **tx)
    .await?;
    for r in rows {
        let Some(&i) = idx.get(&r.get::<i64, _>("env_id")) else {
            continue;
        };
        let kind: String = r.get("value_kind");
        envs[i].features.push(FeatureData {
            id: r.get("id"),
            name: r.get("name"),
            kind: kind.parse::<ValueKind>()?,
            state_id: r.get("state_id"),
            enabled: r.get("enabled"),
            value: r.get::<Option<Value>, _>("value"),
        });
    }

    // 3. segment overrides
    let rows = sqlx::query(
        r#"
        SELECT environment_id, id, feature_id, segment_id, priority, enabled, value
          FROM segment_override
         WHERE $1::bigint IS NULL OR environment_id = $1
         ORDER BY environment_id, feature_id, priority, id
        "#,
    )
    .bind(env)
    .fetch_all(&mut **tx)
    .await?;
    for r in rows {
        let Some(&i) = idx.get(&r.get::<i64, _>("environment_id")) else {
            continue;
        };
        envs[i].segment_overrides.push(SegmentOverrideData {
            id: r.get("id"),
            feature_id: r.get("feature_id"),
            segment_id: r.get("segment_id"),
            priority: r.get("priority"),
            enabled: r.get("enabled"),
            value: r.get::<Option<Value>, _>("value"),
        });
    }

    // 4. segments used by those overrides, per environment
    let rows = sqlx::query(
        r#"
        SELECT DISTINCT o.environment_id, s.id, s.name, s.rules
          FROM segment_override o JOIN segment s ON s.id = o.segment_id
         WHERE $1::bigint IS NULL OR o.environment_id = $1
         ORDER BY o.environment_id, s.id
        "#,
    )
    .bind(env)
    .fetch_all(&mut **tx)
    .await?;
    for r in rows {
        let Some(&i) = idx.get(&r.get::<i64, _>("environment_id")) else {
            continue;
        };
        envs[i].segments.push(SegmentData {
            id: r.get("id"),
            name: r.get("name"),
            rules: r.get("rules"),
        });
    }

    // 5. live identity overrides
    let rows = sqlx::query(
        r#"
        SELECT environment_id, id, feature_id, identifier, enabled, value, expires_at
          FROM identity_override
         WHERE ($1::bigint IS NULL OR environment_id = $1)
           AND (expires_at IS NULL OR expires_at > now())
         ORDER BY environment_id, identifier, feature_id
        "#,
    )
    .bind(env)
    .fetch_all(&mut **tx)
    .await?;
    for r in rows {
        let Some(&i) = idx.get(&r.get::<i64, _>("environment_id")) else {
            continue;
        };
        envs[i].identity_overrides.push(IdentityOverrideData {
            id: r.get("id"),
            feature_id: r.get("feature_id"),
            identifier: r.get("identifier"),
            enabled: r.get("enabled"),
            value: r.get::<Option<Value>, _>("value"),
            expires_at: r.get("expires_at"),
        });
    }

    Ok(envs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notifications() {
        assert_eq!(
            parse_notification("3:17"),
            Some(Notification::Changed {
                env_id: 3,
                revision: 17
            })
        );
        assert_eq!(
            parse_notification("3:deleted"),
            Some(Notification::Deleted { env_id: 3 })
        );
        assert_eq!(parse_notification("x:1"), None);
        assert_eq!(parse_notification("3"), None);
        assert_eq!(parse_notification("3:abc"), None);
    }
}
