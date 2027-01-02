//! 槽位域数据表（P2-1 / P2-3 / P2-4）：`slots`、`slot_events`、`slot_key_bindings`。
//!
//! 纯 schema 扩展，独立于现有表；`slots.enabled=false` 时只建空表，不写任何行。
//! 槽位主键 = credential_id（一账号一槽位，重建容器不换身份，对齐 vm2api
//! "停止/恢复 ≠ 重建"原则）。

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Row};

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS slots (
    credential_id BIGINT PRIMARY KEY REFERENCES credentials(id) ON DELETE CASCADE,
    name TEXT NOT NULL UNIQUE,
    desired_state TEXT NOT NULL DEFAULT 'on',
    container_id TEXT,
    image_tag TEXT NOT NULL DEFAULT '',
    cli_version TEXT NOT NULL DEFAULT '',
    egress_proxy_resource_id BIGINT REFERENCES proxy_resources(id) ON DELETE SET NULL,
    profile JSONB NOT NULL DEFAULT '{}'::jsonb,
    profile_version TEXT NOT NULL DEFAULT '',
    lifecycle_state TEXT NOT NULL DEFAULT 'creating',
    schedule_state TEXT NOT NULL DEFAULT 'unschedulable',
    schedule_reason TEXT,
    schedule_reason_detail JSONB,
    hold_until TIMESTAMPTZ,
    last_health_at TIMESTAMPTZ,
    health JSONB,
    revision BIGINT NOT NULL DEFAULT 1,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    deleted_at TIMESTAMPTZ
);

CREATE TABLE IF NOT EXISTS slot_events (
    id BIGSERIAL PRIMARY KEY,
    slot_id BIGINT NOT NULL REFERENCES credentials(id) ON DELETE CASCADE,
    at TIMESTAMPTZ NOT NULL DEFAULT now(),
    from_state TEXT,
    to_state TEXT NOT NULL,
    reason_code TEXT,
    detail JSONB
);

CREATE INDEX IF NOT EXISTS slot_events_slot_at_idx ON slot_events (slot_id, at DESC, id DESC);

CREATE TABLE IF NOT EXISTS slot_key_bindings (
    slot_id BIGINT NOT NULL REFERENCES credentials(id) ON DELETE CASCADE,
    credential_id BIGINT NOT NULL,
    key_id TEXT NOT NULL,
    state TEXT NOT NULL,
    injected_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    planned_expiry_at TIMESTAMPTZ,
    PRIMARY KEY (slot_id, key_id)
);
"#;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SlotRecord {
    pub credential_id: u64,
    pub name: String,
    pub desired_state: String,
    pub container_id: Option<String>,
    pub image_tag: String,
    pub cli_version: String,
    pub egress_proxy_resource_id: Option<u64>,
    pub profile: serde_json::Value,
    pub profile_version: String,
    pub lifecycle_state: String,
    pub schedule_state: String,
    pub schedule_reason: Option<String>,
    pub schedule_reason_detail: Option<serde_json::Value>,
    pub hold_until: Option<DateTime<Utc>>,
    pub last_health_at: Option<DateTime<Utc>>,
    pub health: Option<serde_json::Value>,
    pub revision: i64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub deleted_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SlotEventRecord {
    pub id: i64,
    pub slot_id: u64,
    pub at: DateTime<Utc>,
    pub from_state: Option<String>,
    pub to_state: String,
    pub reason_code: Option<String>,
    pub detail: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SlotKeyBinding {
    pub slot_id: u64,
    pub credential_id: u64,
    pub key_id: String,
    pub state: String,
    pub injected_at: DateTime<Utc>,
    pub planned_expiry_at: Option<DateTime<Utc>>,
}

fn slot_from_row(row: &sqlx::postgres::PgRow) -> Result<SlotRecord> {
    Ok(SlotRecord {
        credential_id: u64::try_from(row.try_get::<i64, _>("credential_id")?)?,
        name: row.try_get("name")?,
        desired_state: row.try_get("desired_state")?,
        container_id: row.try_get("container_id")?,
        image_tag: row.try_get("image_tag")?,
        cli_version: row.try_get("cli_version")?,
        egress_proxy_resource_id: row
            .try_get::<Option<i64>, _>("egress_proxy_resource_id")?
            .map(u64::try_from)
            .transpose()?,
        profile: row.try_get("profile")?,
        profile_version: row.try_get("profile_version")?,
        lifecycle_state: row.try_get("lifecycle_state")?,
        schedule_state: row.try_get("schedule_state")?,
        schedule_reason: row.try_get("schedule_reason")?,
        schedule_reason_detail: row.try_get("schedule_reason_detail")?,
        hold_until: row.try_get("hold_until")?,
        last_health_at: row.try_get("last_health_at")?,
        health: row.try_get("health")?,
        revision: row.try_get("revision")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
        deleted_at: row.try_get("deleted_at")?,
    })
}

fn event_from_row(row: &sqlx::postgres::PgRow) -> Result<SlotEventRecord> {
    Ok(SlotEventRecord {
        id: row.try_get("id")?,
        slot_id: u64::try_from(row.try_get::<i64, _>("slot_id")?)?,
        at: row.try_get("at")?,
        from_state: row.try_get("from_state")?,
        to_state: row.try_get("to_state")?,
        reason_code: row.try_get("reason_code")?,
        detail: row.try_get("detail")?,
    })
}

fn binding_from_row(row: &sqlx::postgres::PgRow) -> Result<SlotKeyBinding> {
    Ok(SlotKeyBinding {
        slot_id: u64::try_from(row.try_get::<i64, _>("slot_id")?)?,
        credential_id: u64::try_from(row.try_get::<i64, _>("credential_id")?)?,
        key_id: row.try_get("key_id")?,
        state: row.try_get("state")?,
        injected_at: row.try_get("injected_at")?,
        planned_expiry_at: row.try_get("planned_expiry_at")?,
    })
}

pub async fn ensure_schema(pool: &PgPool) -> Result<()> {
    for statement in SCHEMA.split(';') {
        let statement = statement.trim();
        if statement.is_empty() {
            continue;
        }
        sqlx::query(statement)
            .execute(pool)
            .await
            .with_context(|| {
                format!(
                    "初始化槽位表失败: {}",
                    statement.lines().next().unwrap_or("")
                )
            })?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub async fn upsert_slot(
    pool: &PgPool,
    credential_id: u64,
    name: &str,
    image_tag: &str,
    cli_version: &str,
    egress_proxy_resource_id: Option<u64>,
    profile: &serde_json::Value,
    profile_version: &str,
    lifecycle_state: &str,
    schedule_state: &str,
    schedule_reason: Option<&str>,
) -> Result<SlotRecord> {
    let row = sqlx::query(
        "INSERT INTO slots
            (credential_id, name, image_tag, cli_version, egress_proxy_resource_id,
             profile, profile_version, lifecycle_state, schedule_state, schedule_reason)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)
         ON CONFLICT (credential_id) DO UPDATE SET
            name = EXCLUDED.name,
            image_tag = EXCLUDED.image_tag,
            cli_version = EXCLUDED.cli_version,
            egress_proxy_resource_id = EXCLUDED.egress_proxy_resource_id,
            profile = EXCLUDED.profile,
            profile_version = EXCLUDED.profile_version,
            lifecycle_state = EXCLUDED.lifecycle_state,
            schedule_state = EXCLUDED.schedule_state,
            schedule_reason = EXCLUDED.schedule_reason,
            deleted_at = NULL,
            revision = slots.revision + 1,
            updated_at = now()
         RETURNING *",
    )
    .bind(i64::try_from(credential_id)?)
    .bind(name)
    .bind(image_tag)
    .bind(cli_version)
    .bind(egress_proxy_resource_id.map(i64::try_from).transpose()?)
    .bind(profile)
    .bind(profile_version)
    .bind(lifecycle_state)
    .bind(schedule_state)
    .bind(schedule_reason)
    .fetch_one(pool)
    .await
    .context("写入槽位记录失败")?;
    slot_from_row(&row)
}

pub async fn get_slot(pool: &PgPool, credential_id: u64) -> Result<Option<SlotRecord>> {
    let row = sqlx::query("SELECT * FROM slots WHERE credential_id = $1")
        .bind(i64::try_from(credential_id)?)
        .fetch_optional(pool)
        .await?;
    row.as_ref().map(slot_from_row).transpose()
}

pub async fn list_slots(pool: &PgPool) -> Result<Vec<SlotRecord>> {
    let rows = sqlx::query("SELECT * FROM slots WHERE deleted_at IS NULL ORDER BY credential_id")
        .fetch_all(pool)
        .await?;
    rows.iter().map(slot_from_row).collect()
}

pub async fn set_desired_state(
    pool: &PgPool,
    credential_id: u64,
    desired_state: &str,
) -> Result<bool> {
    let result = sqlx::query(
        "UPDATE slots SET desired_state = $2, revision = revision + 1, updated_at = now()
         WHERE credential_id = $1 AND deleted_at IS NULL AND desired_state IS DISTINCT FROM $2",
    )
    .bind(i64::try_from(credential_id)?)
    .bind(desired_state)
    .execute(pool)
    .await?;
    Ok(result.rows_affected() > 0)
}

pub async fn set_container_id(
    pool: &PgPool,
    credential_id: u64,
    container_id: Option<&str>,
) -> Result<()> {
    sqlx::query(
        "UPDATE slots SET container_id = $2, revision = revision + 1, updated_at = now()
         WHERE credential_id = $1",
    )
    .bind(i64::try_from(credential_id)?)
    .bind(container_id)
    .execute(pool)
    .await?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub async fn update_observed_state(
    pool: &PgPool,
    credential_id: u64,
    lifecycle_state: &str,
    schedule_state: &str,
    schedule_reason: Option<&str>,
    schedule_reason_detail: Option<&serde_json::Value>,
    health: Option<&serde_json::Value>,
    last_health_at: Option<DateTime<Utc>>,
) -> Result<bool> {
    let result = sqlx::query(
        "UPDATE slots SET
            lifecycle_state = $2,
            schedule_state = $3,
            schedule_reason = $4,
            schedule_reason_detail = $5,
            health = COALESCE($6, health),
            last_health_at = COALESCE($7, last_health_at),
            revision = revision + 1,
            updated_at = now()
         WHERE credential_id = $1 AND deleted_at IS NULL
           AND (lifecycle_state IS DISTINCT FROM $2
                OR schedule_state IS DISTINCT FROM $3
                OR schedule_reason IS DISTINCT FROM $4
                OR schedule_reason_detail IS DISTINCT FROM $5)",
    )
    .bind(i64::try_from(credential_id)?)
    .bind(lifecycle_state)
    .bind(schedule_state)
    .bind(schedule_reason)
    .bind(schedule_reason_detail)
    .bind(health)
    .bind(last_health_at)
    .execute(pool)
    .await?;
    Ok(result.rows_affected() > 0)
}

pub async fn mark_destroyed(pool: &PgPool, credential_id: u64) -> Result<()> {
    sqlx::query(
        "UPDATE slots SET desired_state = 'destroyed', lifecycle_state = 'destroyed',
            schedule_state = 'off', schedule_reason = NULL, container_id = NULL,
            deleted_at = now(), revision = revision + 1, updated_at = now()
         WHERE credential_id = $1",
    )
    .bind(i64::try_from(credential_id)?)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn record_event(
    pool: &PgPool,
    slot_id: u64,
    from_state: Option<&str>,
    to_state: &str,
    reason_code: Option<&str>,
    detail: Option<&serde_json::Value>,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO slot_events (slot_id, from_state, to_state, reason_code, detail)
         VALUES ($1,$2,$3,$4,$5)",
    )
    .bind(i64::try_from(slot_id)?)
    .bind(from_state)
    .bind(to_state)
    .bind(reason_code)
    .bind(detail)
    .execute(pool)
    .await?;
    prune_slot_events(pool, slot_id).await?;
    Ok(())
}

pub async fn list_events(
    pool: &PgPool,
    slot_id: u64,
    limit: i64,
    offset: i64,
) -> Result<Vec<SlotEventRecord>> {
    let rows = sqlx::query(
        "SELECT * FROM slot_events WHERE slot_id = $1
         ORDER BY at DESC, id DESC LIMIT $2 OFFSET $3",
    )
    .bind(i64::try_from(slot_id)?)
    .bind(limit.clamp(1, 500))
    .bind(offset.max(0))
    .fetch_all(pool)
    .await?;
    rows.iter().map(event_from_row).collect()
}

async fn prune_slot_events(pool: &PgPool, slot_id: u64) -> Result<()> {
    sqlx::query(
        "DELETE FROM slot_events
         WHERE slot_id = $1
           AND id NOT IN (
               SELECT id FROM slot_events WHERE slot_id = $1 ORDER BY id DESC LIMIT 500
           )",
    )
    .bind(i64::try_from(slot_id)?)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn bind_key(
    pool: &PgPool,
    slot_id: u64,
    credential_id: u64,
    key_id: &str,
    state: &str,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO slot_key_bindings (slot_id, credential_id, key_id, state)
         VALUES ($1,$2,$3,$4)
         ON CONFLICT (slot_id, key_id) DO UPDATE SET
            state = EXCLUDED.state,
            injected_at = CASE WHEN slot_key_bindings.state = 'active' AND EXCLUDED.state = 'active'
                               THEN slot_key_bindings.injected_at ELSE now() END",
    )
    .bind(i64::try_from(slot_id)?)
    .bind(i64::try_from(credential_id)?)
    .bind(key_id)
    .bind(state)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn update_key_binding_state(
    pool: &PgPool,
    slot_id: u64,
    key_id: &str,
    state: &str,
) -> Result<()> {
    sqlx::query("UPDATE slot_key_bindings SET state = $3 WHERE slot_id = $1 AND key_id = $2")
        .bind(i64::try_from(slot_id)?)
        .bind(key_id)
        .bind(state)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn active_key_binding(pool: &PgPool, slot_id: u64) -> Result<Option<SlotKeyBinding>> {
    let row = sqlx::query(
        "SELECT * FROM slot_key_bindings WHERE slot_id = $1 AND state = 'active'
         ORDER BY injected_at DESC LIMIT 1",
    )
    .bind(i64::try_from(slot_id)?)
    .fetch_optional(pool)
    .await?;
    row.as_ref().map(binding_from_row).transpose()
}

pub async fn list_key_bindings(pool: &PgPool, slot_id: u64) -> Result<Vec<SlotKeyBinding>> {
    let rows =
        sqlx::query("SELECT * FROM slot_key_bindings WHERE slot_id = $1 ORDER BY injected_at DESC")
            .bind(i64::try_from(slot_id)?)
            .fetch_all(pool)
            .await?;
    rows.iter().map(binding_from_row).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema_declares_all_slot_tables_and_cascade_rules() {
        assert!(SCHEMA.contains("CREATE TABLE IF NOT EXISTS slots"));
        assert!(SCHEMA.contains("CREATE TABLE IF NOT EXISTS slot_events"));
        assert!(SCHEMA.contains("CREATE TABLE IF NOT EXISTS slot_key_bindings"));
        assert!(SCHEMA.contains("REFERENCES credentials(id) ON DELETE CASCADE"));
        assert!(SCHEMA.contains(
            "egress_proxy_resource_id BIGINT REFERENCES proxy_resources(id) ON DELETE SET NULL"
        ));
    }
}
