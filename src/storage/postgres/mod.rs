//! PostgreSQL 存储（原 `storage/postgres.rs`，按 docs/platform-refactor/03-模块设计.md 第 10 节拆分）。

use crate::common::contracts::platform::Platform;
use crate::common::contracts::upstream_usage::RawUsageSource;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use chrono::{DateTime, Datelike, Duration as ChronoDuration, TimeZone, Timelike, Utc};
use serde::Serialize;
use sha2::{Digest, Sha256};
use sqlx::{
    Connection, PgPool, Postgres, QueryBuilder, Row, Transaction,
    postgres::{PgConnection, PgPoolOptions, PgRow},
};

use crate::accounts::{
    Account, AccountAuthType, AccountEligibility, AccountHeaderProfile, AccountTlsProfile,
    AccountWireProfile, AutoDisablePolicy, CreateAccountRequest, ModelMappingMode, StreamRetryMode,
    UpdateAccountRequest, UsageProjectionMode, mask_account_key,
    normalize_account_header_overrides,
};

use crate::billing::catalog::{ModelPriceItem, PricingStatus};
use crate::billing::pricing::ModelPricing;
use crate::models::catalog::{MANUAL_SOURCE, ModelCapabilitiesStatus, ModelCapabilityItem};
use crate::models::mapping::normalize_mapping_rules as normalize_account_model_mapping_rules;
const MANUAL_PRICING_SOURCE: &str = "manual";
use crate::config::{
    Config, ModelMappingRule, RouteRuleMode, StreamResponseMode, normalize_route_rules,
};
use crate::usage::{
    REALTIME_USAGE_WINDOW_SECS, USAGE_DEFAULT_ROUTE_KEY, UsageAccountBillingByPool,
    UsageAccountBillingSummary, UsageAccountLatencyResponse, UsageAccountLatencyRow,
    UsageAccountRiskBucket, UsageAccountRiskCacheStats, UsageAccountRiskCostConfig,
    UsageAccountRiskCostStats, UsageAccountRiskFilters, UsageAccountRiskGroup,
    UsageAccountRiskQuery, UsageAccountRiskResponse, UsageAccountRiskSample,
    UsageAccountRiskThresholds, UsageAccountRiskTotals, UsageAccountRiskWindow, UsageAggregate,
    UsageBreakdownItem, UsageDashboardResponse, UsageDashboardSeries, UsageDashboardSummary,
    UsageDashboardTop, UsageDashboardWindow, UsageDashboardWindowSpec, UsageOverviewExternal,
    UsageOverviewMetrics, UsageOverviewPoolRow, UsageOverviewRankRow, UsageOverviewResponse,
    UsageOverviewRouteRow, UsageOverviewSeriesBreakdown, UsageOverviewSeriesGroup,
    UsageOverviewSeriesGroups, UsageOverviewSeriesMetrics, UsageOverviewSeriesPoint,
    UsageOverviewSpec, UsageOverviewTotals, UsageRealtimeStats, UsageRecord, UsageRecordQuery,
    UsageRecordStatus, UsageRecordsPageResult, UsageRecordsResult, UsageRouteKind,
    UsageRouteLatencyResponse, UsageRouteLatencyRow, UsageRouteSubtype, UsageSeriesPoint,
    UsageSource, UsageSummary, UsageTopAggregate, normalize_usage_route_filter,
    usage_dashboard_daily_windows, usage_dashboard_hourly_windows, usage_dashboard_timezone,
    usage_dashboard_window_spec_for_key, usage_dashboard_windows, usage_route_prefix_for_endpoint,
};

mod account_storage;
mod account_storage_read;
#[cfg(test)]
mod account_storage_tests;
mod accounts;
mod audit;
mod catalog;
mod config;
mod configuration_fields;
mod route_relational;
mod scenario_storage;
mod schema;
mod usage_cleanup;
mod usage_cleanup_platform;
mod usage_platform;
mod usage_query;
mod usage_rollup;
mod usage_storage;
mod usage_write;

#[allow(unused_imports)]
pub use accounts::*;
#[allow(unused_imports)]
pub use audit::*;
#[allow(unused_imports)]
pub use catalog::*;
#[allow(unused_imports)]
pub use config::*;
#[allow(unused_imports)]
pub use schema::*;
#[allow(unused_imports)]
pub use usage_cleanup::*;
#[allow(unused_imports)]
pub use usage_platform::*;
#[allow(unused_imports)]
pub use usage_query::*;
use usage_rollup::*;
#[allow(unused_imports)]
pub use usage_write::*;

const POSTGRES_MIGRATION_LOCK_ID: i64 = 4_950_531_234_001;
const USAGE_CLEANUP_COMMIT_LOCK_ID: i64 = 4_950_531_234_003;
const USAGE_OFFLINE_MAINTENANCE_LOCK_ID: i64 = 4_950_531_234_004;
const USAGE_RECORD_COMMIT_LOCK_DOMAIN: i64 = 0x0055_5341_4745_4944;
const USAGE_INDEX_STARTUP_MAX_BYTES: i64 = 64 * 1024 * 1024;
const ADMIN_AUDIT_CLEANUP_MAX_BATCH: usize = 5_000;
const ADMIN_AUDIT_CLEANUP_LOCK_TIMEOUT_MS: u64 = 250;
const ADMIN_AUDIT_CLEANUP_STATEMENT_TIMEOUT_MS: u64 = 5_000;
const USAGE_SOFT_DELETE_WATERMARK_SCOPE: &str = "soft_delete_created_at";
const USAGE_CLEANUP_LOCK_TIMEOUT_MS: u64 = 250;
/// Rows per batch for the automatic usage detail retention job.
const USAGE_RETENTION_MAX_BATCH: usize = 2_000;
/// Startup backfill of the overview total columns only runs when the detail table is small;
/// bigger deployments run `maintenance usage-overview-totals-backfill` off-peak.
const USAGE_OVERVIEW_TOTALS_STARTUP_MAX_BYTES: i64 = 256 * 1024 * 1024;
const USAGE_OVERVIEW_TOTALS_BACKFILL_VERSION: &str = "usage-overview-totals-backfill-v1";
const USAGE_CLEANUP_STATEMENT_TIMEOUT_MS: u64 = 10_000;
const USAGE_DASHBOARD_STATEMENT_TIMEOUT_MS: u64 = 115_000;
const USAGE_DASHBOARD_LOCK_TIMEOUT_MS: u64 = 250;

fn sha256_hex(input: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    format!("{:x}", hasher.finalize())
}

#[derive(Debug, Clone)]
pub struct PostgresStore {
    pool: PgPool,
    #[cfg(test)]
    test_schema: Option<String>,
}

pub struct PostgresUsageLifecycleGuard {
    connection: Option<PgConnection>,
    exclusive: bool,
}

impl PostgresUsageLifecycleGuard {
    pub async fn acquire_service(config: &Config) -> anyhow::Result<Self> {
        Self::acquire(config, false).await
    }

    pub async fn acquire_offline_maintenance(config: &Config) -> anyhow::Result<Self> {
        Self::acquire(config, true).await
    }

    async fn acquire(config: &Config, exclusive: bool) -> anyhow::Result<Self> {
        let url = config
            .postgres
            .url
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("必须配置 postgres.url"))?;
        let mut connection = PgConnection::connect(url).await?;
        let lock_sql = if exclusive {
            "SELECT pg_try_advisory_lock($1)"
        } else {
            "SELECT pg_try_advisory_lock_shared($1)"
        };
        let acquired: bool = sqlx::query_scalar(lock_sql)
            .bind(USAGE_OFFLINE_MAINTENANCE_LOCK_ID)
            .fetch_one(&mut connection)
            .await?;
        if !acquired {
            connection.close().await?;
            if exclusive {
                anyhow::bail!(
                    "usage maintenance requires every gateway instance to be stopped and its usage writer drained; an active current-version service still holds the PostgreSQL runtime fence"
                );
            }
            anyhow::bail!(
                "the gateway cannot start while offline usage maintenance holds the PostgreSQL runtime fence"
            );
        }
        Ok(Self {
            connection: Some(connection),
            exclusive,
        })
    }

    pub async fn release(mut self) -> anyhow::Result<()> {
        let Some(mut connection) = self.connection.take() else {
            return Ok(());
        };
        let unlock_sql = if self.exclusive {
            "SELECT pg_advisory_unlock($1)"
        } else {
            "SELECT pg_advisory_unlock_shared($1)"
        };
        let unlock_result = sqlx::query_scalar(unlock_sql)
            .bind(USAGE_OFFLINE_MAINTENANCE_LOCK_ID)
            .fetch_one(&mut connection)
            .await;
        let close_result = connection.close().await;
        let unlocked: bool = unlock_result?;
        close_result?;
        if !unlocked {
            anyhow::bail!("PostgreSQL usage lifecycle fence was not held during release");
        }
        Ok(())
    }
}

impl Drop for PostgresUsageLifecycleGuard {
    fn drop(&mut self) {
        let Some(connection) = self.connection.take() else {
            return;
        };
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                let _ = connection.close_hard().await;
            });
        }
    }
}

#[cfg(test)]
fn postgres_drop_schema_error_is_retryable(error: &sqlx::Error) -> bool {
    error.as_database_error().is_some_and(|database_error| {
        database_error
            .code()
            .is_some_and(|code| matches!(code.as_ref(), "40P01" | "55P03"))
    })
}

impl PostgresStore {
    pub async fn connect(config: &Config) -> anyhow::Result<Self> {
        if config.postgres.compress_usage_rollups_on_start {
            anyhow::bail!(
                "postgres.compressUsageRollupsOnStart is no longer supported because online compression can drop blocked usage writes; stop and drain every service instance, then run `maintenance usage-rollup-compression`"
            );
        }
        let url = config
            .postgres
            .url
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("必须配置 postgres.url"))?;
        let pool = production_pool_options(config.postgres.max_connections)
            .connect(url)
            .await?;
        let store = Self {
            pool,
            #[cfg(test)]
            test_schema: None,
        };
        if config.postgres.migrate_on_start {
            store.migrate_with_options(false).await?;
        }
        store
            .verify_required_schema_compatibility(config.postgres.migrate_on_start)
            .await?;
        Ok(store)
    }

    pub async fn connect_usage(config: &Config) -> anyhow::Result<Self> {
        let url = config
            .postgres
            .url
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("必须配置 postgres.url"))?;
        let pool = production_pool_options(config.postgres.usage_max_connections)
            .connect(url)
            .await?;
        let store = Self {
            pool,
            #[cfg(test)]
            test_schema: None,
        };
        store.verify_required_schema_compatibility(false).await?;
        Ok(store)
    }

    #[cfg(test)]
    pub async fn connect_test(config: &Config) -> anyhow::Result<Self> {
        let url = config
            .postgres
            .url
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("必须配置 postgres.url"))?;
        let schema = format!("claude_pool_test_{}", uuid::Uuid::new_v4().simple());
        let bootstrap_pool = PgPoolOptions::new().max_connections(1).connect(url).await?;
        sqlx::query(&format!(r#"CREATE SCHEMA "{}""#, schema))
            .execute(&bootstrap_pool)
            .await?;
        bootstrap_pool.close().await;

        let schema_for_connect = schema.clone();
        let pool = PgPoolOptions::new()
            .max_connections(config.postgres.max_connections.max(1))
            .after_connect(move |conn, _meta| {
                let schema = schema_for_connect.clone();
                Box::pin(async move {
                    sqlx::query(&format!(r#"SET search_path TO "{}""#, schema))
                        .execute(&mut *conn)
                        .await?;
                    sqlx::query(&format!(
                        "SET idle_in_transaction_session_timeout = {IDLE_IN_TRANSACTION_SESSION_TIMEOUT_MS}"
                    ))
                    .execute(&mut *conn)
                    .await?;
                    Ok(())
                })
            })
            .after_release(|conn, _meta| Box::pin(async move { outside_transaction(conn).await }))
            .connect(url)
            .await?;
        let store = Self {
            pool,
            test_schema: Some(schema),
        };
        store.migrate_with_options(false).await?;
        store.verify_required_schema_compatibility(true).await?;
        Ok(store)
    }

    #[cfg(test)]
    pub(crate) async fn connect_test_peer(
        config: &Config,
        owner: &PostgresStore,
    ) -> anyhow::Result<Self> {
        let url = config
            .postgres
            .url
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("必须配置 postgres.url"))?;
        let schema = owner
            .test_schema
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("PostgreSQL test peer requires a test schema owner"))?
            .clone();
        let schema_for_connect = schema.clone();
        let pool = PgPoolOptions::new()
            .max_connections(config.postgres.max_connections.max(1))
            .after_connect(move |conn, _meta| {
                let schema = schema_for_connect.clone();
                Box::pin(async move {
                    sqlx::query(&format!(r#"SET search_path TO "{}""#, schema))
                        .execute(&mut *conn)
                        .await?;
                    sqlx::query(&format!(
                        "SET idle_in_transaction_session_timeout = {IDLE_IN_TRANSACTION_SESSION_TIMEOUT_MS}"
                    ))
                    .execute(&mut *conn)
                    .await?;
                    Ok(())
                })
            })
            .after_release(|conn, _meta| Box::pin(async move { outside_transaction(conn).await }))
            .connect(url)
            .await?;
        Ok(Self {
            pool,
            test_schema: None,
        })
    }

    #[cfg(test)]
    pub(crate) async fn connect_usage_test_peer(
        config: &Config,
        owner: &PostgresStore,
    ) -> anyhow::Result<Self> {
        let url = config
            .postgres
            .url
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("必须配置 postgres.url"))?;
        let schema = owner
            .test_schema
            .as_ref()
            .ok_or_else(|| {
                anyhow::anyhow!("PostgreSQL usage test peer requires a test schema owner")
            })?
            .clone();
        let schema_for_connect = schema.clone();
        let pool = PgPoolOptions::new()
            .max_connections(config.postgres.usage_max_connections.max(1))
            .after_connect(move |conn, _meta| {
                let schema = schema_for_connect.clone();
                Box::pin(async move {
                    sqlx::query(&format!(r#"SET search_path TO "{}""#, schema))
                        .execute(&mut *conn)
                        .await?;
                    sqlx::query(&format!(
                        "SET idle_in_transaction_session_timeout = {IDLE_IN_TRANSACTION_SESSION_TIMEOUT_MS}"
                    ))
                    .execute(&mut *conn)
                    .await?;
                    Ok(())
                })
            })
            .after_release(|conn, _meta| Box::pin(async move { outside_transaction(conn).await }))
            .connect(url)
            .await?;
        Ok(Self {
            pool,
            test_schema: None,
        })
    }

    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    pub async fn ping(&self) -> anyhow::Result<()> {
        sqlx::query("SELECT 1").execute(&self.pool).await?;
        Ok(())
    }

    #[cfg(test)]
    pub(super) async fn retire_platform_detail_views_for_legacy_test_schema(
        &self,
    ) -> anyhow::Result<()> {
        let schema = self
            .test_schema
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("legacy fixture requires an owned test schema"))?;
        let quoted_schema = format!("\"{}\"", schema.replace('"', "\"\""));
        let mut tx = self.pool.begin().await?;
        for view in ["usage_records_p_claude", "usage_records_p_gemini"] {
            sqlx::query(&format!("DROP VIEW IF EXISTS {quoted_schema}.{view}"))
                .execute(&mut *tx)
                .await?;
        }
        sqlx::query(&format!(
            "DELETE FROM {quoted_schema}.schema_migrations WHERE version='usage-platform-rollups-v1'"
        ))
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    #[cfg(test)]
    pub async fn drop_test_schema(&self) -> anyhow::Result<()> {
        let Some(schema) = &self.test_schema else {
            self.pool.close().await;
            return Ok(());
        };
        let query = format!(r#"DROP SCHEMA IF EXISTS "{}" CASCADE"#, schema);
        let mut delay = std::time::Duration::from_millis(25);
        let mut result = Ok(());
        for attempt in 0..5 {
            match sqlx::query(&query).execute(&self.pool).await {
                Ok(_) => break,
                Err(error) if postgres_drop_schema_error_is_retryable(&error) && attempt < 4 => {
                    tokio::time::sleep(delay).await;
                    delay = delay.saturating_mul(2);
                }
                Err(error) => {
                    result = Err(error.into());
                    break;
                }
            }
        }
        self.pool.close().await;
        result
    }
}

/// A transaction left open this long without a statement is ended by PostgreSQL itself.
/// Every transaction in this code base is a short burst of statements, so an idle open
/// transaction can only be one whose client future was cancelled mid-way.
const IDLE_IN_TRANSACTION_SESSION_TIMEOUT_MS: u64 = 60_000;

/// Pool options for the production pools.
///
/// sqlx 0.8 cannot always roll back a transaction whose future is cancelled while `BEGIN` is
/// in flight (for example by an outer `tokio::time::timeout`): the connection goes back to the
/// pool inside an open transaction, the next user's `BEGIN` warns "there is already a
/// transaction in progress", and its statements join the stale transaction. Two guards:
/// - the server ends such a transaction after `IDLE_IN_TRANSACTION_SESSION_TIMEOUT_MS`;
/// - a connection returned to the pool inside a transaction is closed instead of reused.
fn production_pool_options(max_connections: u32) -> PgPoolOptions {
    PgPoolOptions::new()
        .max_connections(max_connections.max(1))
        .after_connect(|conn, _meta| {
            Box::pin(async move {
                sqlx::query(&format!(
                    "SET idle_in_transaction_session_timeout = {IDLE_IN_TRANSACTION_SESSION_TIMEOUT_MS}"
                ))
                .execute(conn)
                .await?;
                Ok(())
            })
        })
        .after_release(|conn, _meta| {
            Box::pin(async move {
                outside_transaction(conn).await
            })
        })
}

/// Whether the connection is outside any transaction. Inside one, `now()` stays at the
/// transaction start while `statement_timestamp()` moves with each statement. This must run
/// over the simple query protocol: with the extended protocol the Execute message moves
/// `statement_timestamp()` past the start of the implicit transaction even when no explicit
/// transaction is open.
async fn outside_transaction(conn: &mut PgConnection) -> Result<bool, sqlx::Error> {
    // A plain `&str` carries no arguments, so sqlx sends it as a simple Query message.
    let row = sqlx::Executor::fetch_one(conn, "SELECT now() = statement_timestamp()").await?;
    let outside_transaction: bool = row.try_get(0)?;
    if !outside_transaction {
        tracing::warn!("PgSQL 连接归还时仍处于未结束的事务中，关闭该连接而不是放回连接池");
    }
    Ok(outside_transaction)
}

async fn configure_usage_cleanup_transaction(
    tx: &mut Transaction<'_, Postgres>,
) -> anyhow::Result<()> {
    sqlx::query(&format!(
        "SET LOCAL lock_timeout = '{}ms'",
        USAGE_CLEANUP_LOCK_TIMEOUT_MS
    ))
    .execute(&mut **tx)
    .await?;
    sqlx::query(&format!(
        "SET LOCAL statement_timeout = '{}ms'",
        USAGE_CLEANUP_STATEMENT_TIMEOUT_MS
    ))
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn configure_usage_dashboard_read_transaction(
    tx: &mut Transaction<'_, Postgres>,
) -> anyhow::Result<()> {
    sqlx::query("SET TRANSACTION READ ONLY")
        .execute(&mut **tx)
        .await?;
    sqlx::query(&format!(
        "SET LOCAL statement_timeout = '{}ms'",
        USAGE_DASHBOARD_STATEMENT_TIMEOUT_MS
    ))
    .execute(&mut **tx)
    .await?;
    sqlx::query(&format!(
        "SET LOCAL lock_timeout = '{}ms'",
        USAGE_DASHBOARD_LOCK_TIMEOUT_MS
    ))
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn acquire_usage_writer_commit_guard(
    tx: &mut Transaction<'_, Postgres>,
) -> anyhow::Result<()> {
    let lock_id = usage_cleanup_commit_lock_id(tx).await?;
    sqlx::query("SELECT pg_advisory_xact_lock_shared($1)")
        .bind(lock_id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Advisory locks are database-wide, but every test runs in its own schema. Scope the migration
/// lock by schema in tests so parallel tests do not queue behind each other's migrations;
/// production keeps the single global lock id.
#[cfg(test)]
async fn postgres_migration_lock_id(conn: &mut PgConnection) -> anyhow::Result<i64> {
    let schema: String = sqlx::query_scalar("SELECT current_schema()")
        .fetch_one(&mut *conn)
        .await?;
    let digest = Sha256::digest(schema.as_bytes());
    let mut bytes = [0_u8; 8];
    bytes.copy_from_slice(&digest[..8]);
    Ok(POSTGRES_MIGRATION_LOCK_ID ^ i64::from_be_bytes(bytes))
}

#[cfg(not(test))]
async fn postgres_migration_lock_id(_conn: &mut PgConnection) -> anyhow::Result<i64> {
    Ok(POSTGRES_MIGRATION_LOCK_ID)
}

#[cfg(test)]
async fn usage_advisory_lock_scope(tx: &mut Transaction<'_, Postgres>) -> anyhow::Result<i64> {
    let schema: String = sqlx::query_scalar("SELECT current_schema()")
        .fetch_one(&mut **tx)
        .await?;
    let digest = Sha256::digest(schema.as_bytes());
    let mut bytes = [0_u8; 8];
    bytes.copy_from_slice(&digest[..8]);
    Ok(i64::from_be_bytes(bytes))
}

#[cfg(not(test))]
async fn usage_advisory_lock_scope(_tx: &mut Transaction<'_, Postgres>) -> anyhow::Result<i64> {
    Ok(0)
}

#[cfg(test)]
mod tests {
    async fn assert_postgres_usage_cleanup_authorities_empty(
        store: &PostgresStore,
        usage_store: &PostgresUsageStore,
        context: &str,
    ) {
        let active_rows: i64 = sqlx::query_scalar(
            "SELECT COUNT(*)::bigint FROM usage_records WHERE deleted_at IS NULL",
        )
        .fetch_one(store.pool())
        .await
        .unwrap();
        assert_eq!(active_rows, 0, "{context}: active detail rows");

        let summary = usage_store.summary(500).await.unwrap();
        assert_eq!(summary.total_requests, 0, "{context}: summary requests");
        assert_eq!(
            summary.total_input_tokens, 0,
            "{context}: summary input tokens"
        );
        assert!(
            summary.total_estimated_cost_usd.abs() < 1e-12,
            "{context}: summary cost was {}",
            summary.total_estimated_cost_usd
        );

        let dashboard = usage_store.dashboard(Some("UTC"), 500).await.unwrap();
        for window in dashboard.windows {
            assert_eq!(
                window.summary.total_requests, 0,
                "{context}: dashboard {} requests",
                window.key
            );
            assert!(
                window.summary.total_estimated_cost_usd.abs() < 1e-12,
                "{context}: dashboard {} cost was {}",
                window.key,
                window.summary.total_estimated_cost_usd
            );
        }
    }
    use std::collections::{HashMap, HashSet};
    use std::sync::Arc;

    use super::*;
    use crate::usage::{
        AccountAttempt, AccountBilling, AccountUsageSnapshot, UsageRecordStatus, UsageRouteKind,
        UsageRouteSubtype, UsageSource,
    };
    use serde_json::json;

    #[tokio::test]
    async fn production_pool_discards_connections_left_inside_a_transaction() {
        let Some(config) = test_config() else {
            eprintln!("跳过 PgSQL 集成测试：未设置 CLAUDE_POOL_TEST_POSTGRES_URL");
            return;
        };
        let url = config.postgres.url.clone().unwrap();
        let pool = production_pool_options(1).connect(&url).await.unwrap();

        let mut conn = pool.acquire().await.unwrap();
        let timeout: String = sqlx::query_scalar("SHOW idle_in_transaction_session_timeout")
            .fetch_one(&mut *conn)
            .await
            .unwrap();
        assert_eq!(timeout, "1min");
        let first_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *conn)
            .await
            .unwrap();
        // What a cancelled `begin()` leaves behind: BEGIN ran, sqlx never counted it.
        sqlx::query("BEGIN").execute(&mut *conn).await.unwrap();
        drop(conn);

        let mut conn = pool.acquire().await.unwrap();
        let second_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *conn)
            .await
            .unwrap();
        assert_ne!(
            first_pid, second_pid,
            "the dangling connection must not be reused"
        );
        assert!(outside_transaction(&mut conn).await.unwrap());
        drop(conn);

        // A clean connection is kept.
        let mut conn = pool.acquire().await.unwrap();
        let third_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *conn)
            .await
            .unwrap();
        assert_eq!(second_pid, third_pid);
        drop(conn);
        pool.close().await;
    }

    fn test_config() -> Option<Config> {
        let url = crate::storage::integration_test_url("CLAUDE_POOL_TEST_POSTGRES_URL")?;
        let mut config = Config::default();
        config.postgres.url = Some(url);
        config.postgres.max_connections = 2;
        Some(config)
    }

    #[test]
    fn new_account_model_and_usage_columns_are_in_create_table_definitions() {
        for (table, columns) in [
            (
                "accounts",
                vec![
                    "tags TEXT[]",
                    "proxy_url TEXT",
                    "cost_multiplier DOUBLE PRECISION",
                    "overrides JSONB",
                ],
            ),
            (
                "model_capabilities",
                vec!["listed BOOLEAN NOT NULL DEFAULT true"],
            ),
            (
                "usage_records",
                vec!["account_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0"],
            ),
            (
                "usage_rollup_totals",
                vec![
                    "account_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0",
                    "account_raw_tokens BIGINT NOT NULL DEFAULT 0",
                ],
            ),
            (
                "usage_rollup_time_buckets",
                vec![
                    "account_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0",
                    "account_raw_tokens BIGINT NOT NULL DEFAULT 0",
                ],
            ),
        ] {
            let create = SCHEMA_SQL
                .split(&format!("CREATE TABLE IF NOT EXISTS {table} ("))
                .nth(1)
                .unwrap()
                .split("\n);")
                .next()
                .unwrap();
            for column in columns {
                assert!(create.contains(column), "{table}: {column}");
            }
        }
    }

    #[test]
    fn required_postgres_schema_columns_cover_known_upgrade_breakers() {
        let required: HashSet<(&str, &str)> = REQUIRED_POSTGRES_SCHEMA_COLUMNS
            .iter()
            .map(|column| (column.table_name, column.column_name))
            .collect();
        for pair in [
            ("accounts", "revision"),
            ("accounts", "pre_output_stream_retry_mode"),
            ("accounts", "route_mode"),
            ("accounts", "route_rules"),
            ("usage_records", "rollup_active"),
            ("usage_cleanup_jobs", "batch_size"),
            ("usage_records", "original_cost_usd"),
            ("account_quality_samples", "sample_count"),
        ] {
            assert!(
                required.contains(&pair),
                "missing required schema guard for {pair:?}"
            );
        }
    }

    #[test]
    fn required_postgres_schema_missing_columns_reports_table_and_column() {
        let present: HashSet<(String, String)> = REQUIRED_POSTGRES_SCHEMA_COLUMNS
            .iter()
            .filter(|required| {
                !(required.table_name == "accounts" && required.column_name == "revision")
            })
            .map(|required| {
                (
                    required.table_name.to_string(),
                    required.column_name.to_string(),
                )
            })
            .collect();

        let missing = required_postgres_schema_missing_columns(&present);
        assert_eq!(missing, vec!["accounts.revision"]);
    }

    #[tokio::test]
    async fn account_change_log_filters_summarizes_and_expires() {
        let Some(config) = test_config() else {
            eprintln!("跳过 PgSQL 集成测试：未设置 CLAUDE_POOL_TEST_POSTGRES_URL");
            return;
        };
        let store = PostgresStore::connect_test(&config).await.unwrap();
        let event = |kind: &str, source: &str, label: &str| json!({ "accountEvent": kind, "accountSource": source, "accountLabel": label });
        for (actor, action, object_type, object_id, detail) in [
            (
                "system-scheduler",
                "auto_disable_credential",
                "credential",
                "1",
                event("quota_exhausted", "local", "a@example.com"),
            ),
            (
                "system-scheduler",
                "auto_disable_credential",
                "credential",
                "2",
                event("quota_exhausted", "local", "b@example.com"),
            ),
            (
                "system-scheduler",
                "auto_disable_credential",
                "credential",
                "2",
                event("auto_disabled", "local", "b@example.com"),
            ),
            (
                "system-account",
                "account_account_event",
                "account",
                "9",
                event("quota_exhausted", "external", "pool-nine"),
            ),
            (
                "admin-api",
                "update_runtime_config",
                "runtime_config",
                "",
                json!({}),
            ),
        ] {
            store
                .record_admin_audit_log(
                    actor,
                    action,
                    object_type,
                    Some(object_id).filter(|id| !id.is_empty()),
                    true,
                    None,
                    detail,
                )
                .await
                .unwrap();
        }
        // One old account event that retention should remove.
        sqlx::query(
            "INSERT INTO admin_audit_logs (actor, action, object_type, object_id, success, detail, created_at) VALUES ('system-scheduler', 'auto_disable_credential', 'credential', '3', true, $1, now() - interval '20 days')",
        )
        .bind(event("auto_disabled", "local", "old@example.com"))
        .execute(store.pool())
        .await
        .unwrap();

        let page = |filter: AdminAuditLogFilter| {
            let store = &store;
            async move {
                store
                    .query_admin_audit_logs_filtered(1, 50, &filter)
                    .await
                    .unwrap()
            }
        };
        let all = page(AdminAuditLogFilter::default()).await;
        assert_eq!(all.records.len(), 6);
        let events = page(AdminAuditLogFilter {
            account_events_only: true,
            ..Default::default()
        })
        .await;
        assert_eq!(events.records.len(), 5);
        let quota = page(AdminAuditLogFilter {
            account_event: Some("quota_exhausted".into()),
            ..Default::default()
        })
        .await;
        assert_eq!(quota.records.len(), 3);
        let local_quota = page(AdminAuditLogFilter {
            account_event: Some("quota_exhausted".into()),
            account_source: Some("local".into()),
            ..Default::default()
        })
        .await;
        assert_eq!(local_quota.records.len(), 2);
        let by_label = page(AdminAuditLogFilter {
            account_query: Some("B@EXAMPLE".into()),
            ..Default::default()
        })
        .await;
        assert_eq!(by_label.records.len(), 2);
        let by_id = page(AdminAuditLogFilter {
            account_query: Some("#9".into()),
            ..Default::default()
        })
        .await;
        assert_eq!(by_id.records.len(), 1);
        // LIKE wildcards in the search are literal.
        let wildcard = page(AdminAuditLogFilter {
            account_query: Some("%".into()),
            ..Default::default()
        })
        .await;
        assert!(wildcard.records.is_empty());
        let recent = page(AdminAuditLogFilter {
            account_events_only: true,
            since: Some(Utc::now() - chrono::Duration::days(1)),
            ..Default::default()
        })
        .await;
        assert_eq!(recent.records.len(), 4);
        // 分类 = 动作列表；全文搜索覆盖 action / actor / object / 错误与账号标签，服务端执行。
        let by_actions = page(AdminAuditLogFilter {
            actions: Some(vec![
                "auto_disable_credential".into(),
                "missing_action".into(),
            ]),
            ..Default::default()
        })
        .await;
        assert!(!by_actions.records.is_empty());
        assert!(
            by_actions
                .records
                .iter()
                .all(|row| row.action == "auto_disable_credential")
        );
        let empty_actions = page(AdminAuditLogFilter {
            actions: Some(vec![" ".into()]),
            ..Default::default()
        })
        .await;
        assert_eq!(
            empty_actions.records.len(),
            6,
            "blank action list means no filter"
        );
        let by_text = page(AdminAuditLogFilter {
            text_query: Some("OLD@EXAMPLE".into()),
            ..Default::default()
        })
        .await;
        assert_eq!(
            by_text.records.len(),
            1,
            "account label inside detail is searchable"
        );
        let by_actor = page(AdminAuditLogFilter {
            text_query: Some("scheduler".into()),
            ..Default::default()
        })
        .await;
        assert!(
            by_actor
                .records
                .iter()
                .all(|row| row.actor.contains("scheduler"))
        );
        assert!(!by_actor.records.is_empty());
        let like_escaped = page(AdminAuditLogFilter {
            text_query: Some("%".into()),
            ..Default::default()
        })
        .await;
        assert!(like_escaped.records.is_empty(), "wildcards are literal");
        // Paging stays exact under a filter.
        let first = store
            .query_admin_audit_logs_filtered(
                1,
                2,
                &AdminAuditLogFilter {
                    account_events_only: true,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(first.records.len(), 2);
        assert!(first.has_next);

        let mut summary = store
            .summarize_account_events(Utc::now() - chrono::Duration::days(1), None, None, None)
            .await
            .unwrap();
        summary.sort_by(|a, b| a.event.cmp(&b.event));
        let summary: Vec<_> = summary
            .iter()
            .map(|row| (row.event.as_str(), row.events, row.accounts))
            .collect();
        assert_eq!(
            summary,
            vec![("auto_disabled", 1, 1), ("quota_exhausted", 3, 3)]
        );
        // 按账号过滤：只统计 #9 的异动。
        let only_nine = store
            .summarize_account_events(Utc::now() - chrono::Duration::days(1), None, None, Some(9))
            .await
            .unwrap();
        assert_eq!(
            only_nine
                .iter()
                .map(|row| (row.event.as_str(), row.events))
                .collect::<Vec<_>>(),
            vec![("quota_exhausted", 1)]
        );
        // 窗口终点早于全部事件时为空（与查询窗口对齐，而不是从现在往前数）。
        let before = store
            .summarize_account_events(
                Utc::now() - chrono::Duration::days(1),
                Some(Utc::now() - chrono::Duration::hours(1)),
                None,
                None,
            )
            .await
            .unwrap();
        assert!(before.is_empty(), "{before:?}");
        let local = store
            .summarize_account_events(
                Utc::now() - chrono::Duration::days(1),
                None,
                Some("local"),
                None,
            )
            .await
            .unwrap();
        assert_eq!(
            local
                .iter()
                .find(|row| row.event == "quota_exhausted")
                .unwrap()
                .events,
            2
        );

        let retention = std::time::Duration::from_secs(15 * 24 * 60 * 60);
        assert_eq!(
            store
                .delete_expired_admin_audit_logs(retention, 100)
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            store
                .delete_expired_admin_audit_logs(retention, 100)
                .await
                .unwrap(),
            0
        );
        assert_eq!(page(AdminAuditLogFilter::default()).await.records.len(), 5);

        store.drop_test_schema().await.unwrap();
    }

    async fn clean(store: &PostgresStore) {
        for statement in [
            "TRUNCATE TABLE admin_audit_logs",
            "TRUNCATE TABLE account_quality_samples",
            "TRUNCATE TABLE usage_cleanup_jobs",
            "TRUNCATE TABLE usage_cleanup_watermarks",
            "TRUNCATE TABLE usage_duration_rollup_time_buckets",
            "TRUNCATE TABLE usage_cache_read_rollup_time_buckets",
            "TRUNCATE TABLE usage_cache_read_totals",
            "TRUNCATE TABLE usage_rollup_time_buckets",
            "TRUNCATE TABLE usage_rollup_totals",
            "TRUNCATE TABLE usage_records CASCADE",
            "TRUNCATE TABLE model_pricing_sync_status",
            "TRUNCATE TABLE model_pricing",
            "TRUNCATE TABLE accounts CASCADE",
            "TRUNCATE TABLE runtime_config",
        ] {
            sqlx::query(statement).execute(store.pool()).await.unwrap();
        }
    }

    #[tokio::test]
    async fn postgres_schema_compatibility_check_rejects_missing_upgrade_column() {
        let Some(config) = test_config() else {
            eprintln!("跳过 PgSQL 集成测试：未设置 CLAUDE_POOL_TEST_POSTGRES_URL");
            return;
        };
        let store = PostgresStore::connect_test(&config).await.unwrap();

        sqlx::query("ALTER TABLE accounts DROP COLUMN revision")
            .execute(store.pool())
            .await
            .unwrap();

        let error = store
            .verify_required_schema_compatibility(false)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("accounts.revision"));
        assert!(error.contains("CLAUDE_POOL_POSTGRES_MIGRATE_ON_START=true"));
        assert!(error.contains("startup migration is disabled"));

        store.drop_test_schema().await.unwrap();
    }

    #[tokio::test]
    async fn postgres_usage_pool_isolated_from_exhausted_main_pool_for_three_rounds() {
        let Some(mut config) = test_config() else {
            eprintln!("跳过 PgSQL 集成测试：未设置 CLAUDE_POOL_TEST_POSTGRES_URL");
            return;
        };
        config.postgres.max_connections = 1;
        config.postgres.usage_max_connections = 1;

        let main_store = Arc::new(PostgresStore::connect_test(&config).await.unwrap());
        clean(&main_store).await;
        let usage_store = Arc::new(
            PostgresStore::connect_usage_test_peer(&config, main_store.as_ref())
                .await
                .unwrap(),
        );
        let usage = PostgresUsageStore::new(usage_store);

        for round in 0..3 {
            let holder = main_store.pool().acquire().await.unwrap();
            let mut record = usage_record(&format!("isolated-usage-pool-{round}"), round);
            record.conversation_id = Some(format!("usage-pool-isolation-{round}"));
            let write = tokio::time::timeout(
                std::time::Duration::from_secs(1),
                usage.record_batch(vec![record]),
            )
            .await;
            drop(holder);

            let result = write.unwrap_or_else(|_| {
                panic!("round {round}: usage write waited on the exhausted main PgSQL pool")
            });
            assert!(
                result.is_ok(),
                "round {round}: isolated usage PgSQL pool write failed: {result:?}"
            );
        }

        main_store.drop_test_schema().await.unwrap();
    }

    #[tokio::test]
    async fn postgres_startup_migration_repairs_usage_dashboard_upgrade_columns() {
        let Some(config) = test_config() else {
            eprintln!("跳过 PgSQL 集成测试：未设置 CLAUDE_POOL_TEST_POSTGRES_URL");
            return;
        };
        let store = PostgresStore::connect_test(&config).await.unwrap();
        clean(&store).await;
        store
            .retire_platform_detail_views_for_legacy_test_schema()
            .await
            .unwrap();

        for statement in [
            "ALTER TABLE usage_records DROP COLUMN pricing_available",
            "ALTER TABLE usage_records DROP COLUMN duration_ms",
            "ALTER TABLE usage_records DROP COLUMN data",
            "ALTER TABLE usage_rollup_totals DROP COLUMN account_reported_cost_usd",
            "ALTER TABLE usage_rollup_totals DROP COLUMN duration_ms_sum",
            "ALTER TABLE usage_rollup_time_buckets DROP COLUMN account_reported_cost_usd",
            "ALTER TABLE usage_rollup_time_buckets DROP COLUMN duration_ms_sum",
        ] {
            sqlx::query(statement).execute(store.pool()).await.unwrap();
        }

        let missing_before = store
            .verify_required_schema_compatibility(false)
            .await
            .unwrap_err()
            .to_string();
        assert!(missing_before.contains("usage_records.pricing_available"));
        assert!(missing_before.contains("usage_rollup_totals.account_reported_cost_usd"));
        assert!(missing_before.contains("usage_rollup_time_buckets.duration_ms_sum"));

        store.migrate_with_options(false).await.unwrap();
        store
            .verify_required_schema_compatibility(true)
            .await
            .unwrap();

        let usage = PostgresUsageStore::new(Arc::new(store.clone()));
        usage
            .record_batch(vec![usage_record("dashboard-upgrade-repaired", 750)])
            .await
            .unwrap();
        let dashboard = usage.dashboard(Some("UTC"), 500).await.unwrap();
        assert!(
            dashboard
                .windows
                .iter()
                .any(|window| window.summary.total_requests >= 1),
            "dashboard should load after usage dashboard upgrade-column repair"
        );

        store.drop_test_schema().await.unwrap();
    }

    #[tokio::test]
    async fn postgres_startup_migration_expands_usage_cleanup_batch_size_constraint() {
        let Some(config) = test_config() else {
            eprintln!("跳过 PgSQL 集成测试：未设置 CLAUDE_POOL_TEST_POSTGRES_URL");
            return;
        };
        let store = PostgresStore::connect_test(&config).await.unwrap();
        clean(&store).await;

        sqlx::query(
            "DELETE FROM schema_migrations WHERE version IN ('usage-cleanup-batch-size-limit-v1', 'usage-cleanup-batch-size-limit-v2')",
        )
        .execute(store.pool())
        .await
        .unwrap();
        sqlx::query(
            r#"
            ALTER TABLE usage_cleanup_jobs
                DROP CONSTRAINT IF EXISTS usage_cleanup_jobs_batch_size_check
            "#,
        )
        .execute(store.pool())
        .await
        .unwrap();
        sqlx::query(
            r#"
            ALTER TABLE usage_cleanup_jobs
                ADD CONSTRAINT usage_cleanup_jobs_batch_size_check
                CHECK (batch_size > 0 AND batch_size <= 500)
            "#,
        )
        .execute(store.pool())
        .await
        .unwrap();

        let old_constraint_error = sqlx::query(
            r#"
            INSERT INTO usage_cleanup_jobs (
                job_id, mode, cutoff_at, batch_size, max_batches,
                pause_ms_between_batches, status
            )
            VALUES ($1, 'soft_delete', now(), 501, 100, 0, 'queued')
            "#,
        )
        .bind("cleanup-old-limit-rejected")
        .execute(store.pool())
        .await
        .unwrap_err()
        .to_string();
        assert!(old_constraint_error.contains("usage_cleanup_jobs_batch_size_check"));

        let compatibility_error = store
            .verify_required_schema_compatibility(false)
            .await
            .unwrap_err()
            .to_string();
        assert!(compatibility_error.contains("usage_cleanup_jobs.batch_size_check<=10000"));

        store.migrate_with_options(false).await.unwrap();
        store
            .verify_required_schema_compatibility(true)
            .await
            .unwrap();
        let usage_store = PostgresUsageStore::new(Arc::new(store.clone()));
        assert!(
            usage_store
                .create_cleanup_job(NewUsageCleanupJob {
                    platform: None,
                    job_id: "cleanup-new-limit-accepted",
                    mode: "soft_delete",
                    include_summary: false,
                    cutoff_at: Utc::now(),
                    batch_size: 10_000,
                    max_batches: 100,
                    max_rows: None,
                    pause_ms_between_batches: 0,
                })
                .await
                .unwrap(),
            "expanded cleanup batch-size constraint must accept 10000"
        );

        store.drop_test_schema().await.unwrap();
    }

    fn usage_record(id: &str, cache_read: i32) -> UsageRecord {
        UsageRecord {
            route_id: None,
            config_generation: None,
            platform: crate::common::contracts::platform::Platform::Claude,
            account_cost_usd: 0.0,
            id: id.to_string(),
            created_at: Utc::now().to_rfc3339(),
            endpoint: "/claude/v1/messages".to_string(),
            stream: false,
            model: "claude-sonnet-4-5".to_string(),
            requested_max_tokens: None,
            downstream_stop_reason: None,
            upstream_model: None,
            external_outbound_model: None,
            upstream_response_model: None,
            model_resolution_source: None,
            model_resolution_note: None,
            conversation_id: Some("session-a".to_string()),
            request_api_key_id: Some("request-key-a".to_string()),
            credential_id: Some(7),
            credential_label: Some("alpha@example.com".to_string()),
            status: UsageRecordStatus::Success,
            usage_source: UsageSource::LocalPromptCache,
            raw_usage: None,
            raw_upstream_usage: None,
            total_input_tokens: 100,
            compat_input_tokens: 10,
            billable_input_tokens: 10,
            output_tokens: 20,
            cache_read_input_tokens: cache_read,
            cache_creation_input_tokens: 5,
            cache_creation_5m_input_tokens: 5,
            cache_creation_1h_input_tokens: 0,
            estimated_cost_usd: 0.001,
            original_cost_usd: 0.001,

            pricing_available: true,
            pricing_model: Some("claude-sonnet-4-5".to_string()),
            duration_ms: 30,
            first_token_latency_ms: None,
            response_latency_ms: Some(30),
            latency_trace: None,
            simulated: true,

            route_kind: None,
            route_subtype: None,

            account_id: None,
            account_name: None,
            external_attempts: Vec::new(),
            usage_projection_applied: None,
            account_billing: None,

            error_type: None,
            error_message: None,
            error_detail: None,
            error_status_code: None,
            error_source: None,
            error_id: None,
            error_metadata: None,
            raw_upstream_error: None,
            public_error_status_code: None,
            public_error_type: None,
            public_error_message: None,
            payload_breakdown: None,
            payload_guard_report: None,
        }
    }

    #[test]
    fn usage_rollup_metrics_track_uncached_input_in_both_directions() {
        let mut record = usage_record("compat-input", 300);
        record.compat_input_tokens = 120;
        let added = UsageRollupMetrics::from_record(&record, 1);
        let removed = UsageRollupMetrics::from_record(&record, -1);
        assert_eq!(added.total_compat_input_tokens, 120);
        assert_eq!(removed.total_compat_input_tokens, -120);
        let mut net = added;
        net.add(removed);
        assert_eq!(net.total_compat_input_tokens, 0);
        assert_eq!(net.total_cache_read_input_tokens, 0);
    }

    /// 压缩会 TRUNCATE 时间桶表再插回去：插回的列必须覆盖表上的每一列，
    /// 否则漏掉的列会按默认值写成 0（v2 漏了账号成本与原始 token）。
    #[test]
    fn usage_rollup_hour_compression_v3_carries_every_time_bucket_column() {
        let table_start = SCHEMA_SQL
            .find("CREATE TABLE IF NOT EXISTS usage_rollup_time_buckets (")
            .expect("time bucket table");
        let table_end = SCHEMA_SQL[table_start..]
            .find(");")
            .map(|offset| table_start + offset)
            .unwrap();
        let columns = SCHEMA_SQL[table_start..table_end]
            .lines()
            .skip(1)
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with("PRIMARY KEY"))
            .filter_map(|line| line.split_whitespace().next())
            .map(str::to_string)
            .collect::<Vec<_>>();
        assert!(
            columns.contains(&"account_cost_usd".to_string()),
            "{columns:?}"
        );
        let insert_start = USAGE_ROLLUP_HOUR_BUCKET_COMPRESSION_V3_SQL
            .find("INSERT INTO usage_rollup_time_buckets (")
            .unwrap();
        let insert_end = USAGE_ROLLUP_HOUR_BUCKET_COMPRESSION_V3_SQL[insert_start..]
            .find(")\nSELECT")
            .map(|offset| insert_start + offset)
            .unwrap();
        let inserted = USAGE_ROLLUP_HOUR_BUCKET_COMPRESSION_V3_SQL[insert_start..insert_end]
            .split(['(', ',', '\n'])
            .map(str::trim)
            .filter(|token| !token.is_empty())
            .collect::<Vec<_>>();
        for column in &columns {
            assert!(
                inserted.contains(&column.as_str()),
                "compression v3 drops column {column}"
            );
            assert!(
                USAGE_ROLLUP_HOUR_BUCKET_COMPRESSION_V3_SQL.contains(&format!("AS {column},"))
                    || USAGE_ROLLUP_HOUR_BUCKET_COMPRESSION_V3_SQL
                        .contains(&format!("AS {column}\n"))
                    || [
                        "bucket_start",
                        "dimension",
                        "dimension_key",
                        "dimension_label"
                    ]
                    .contains(&column.as_str()),
                "compression v3 does not aggregate column {column}"
            );
        }
    }

    #[test]
    fn usage_rollup_hour_compression_v2_only_adds_the_compat_input_column() {
        let v1 = USAGE_ROLLUP_HOUR_BUCKET_COMPRESSION_SQL;
        let v2 = USAGE_ROLLUP_HOUR_BUCKET_COMPRESSION_V2_SQL;
        assert!(!v1.contains("total_compat_input_tokens"));
        assert_eq!(
            v2.matches("total_compat_input_tokens").count(),
            4,
            "v2 must sum the column and carry it through the temp-table insert"
        );
        let stripped = v2
            .replace(
                "    COALESCE(SUM(total_compat_input_tokens), 0)::bigint AS total_compat_input_tokens,\n",
                "",
            )
            .replace("    total_compat_input_tokens,\n", "");
        assert_eq!(
            stripped, v1,
            "v2 must not drift from v1 beyond the new column"
        );
    }

    fn fixed_utc(value: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(value)
            .expect("fixed test timestamp")
            .with_timezone(&Utc)
    }

    #[test]
    fn dashboard_window_basic_fallback_preserves_core_series_metrics() {
        let window = usage_dashboard_window_from_series_point(UsageSeriesPoint {
            key: "today".to_string(),
            label: "今日".to_string(),
            from: "2026-07-26T00:00:00Z".to_string(),
            to: "2026-07-26T01:00:00Z".to_string(),
            requests: 100,
            success_requests: 97,
            error_requests: 3,
            total_input_tokens: 12_345,
            billable_input_tokens: 2_345,
            total_output_tokens: 678,
            total_estimated_cost_usd: 1.25,
            total_original_cost_usd: 2.5,
        });

        assert_eq!(window.key, "today");
        assert_eq!(window.summary.total_requests, 100);
        assert_eq!(window.summary.success_requests, 97);
        assert_eq!(window.summary.error_requests, 3);
        assert!((window.summary.error_rate - 0.03).abs() < f64::EPSILON);
        assert_eq!(window.summary.total_input_tokens, 12_345);
        assert_eq!(window.summary.billable_input_tokens, 2_345);
        assert_eq!(window.summary.total_output_tokens, 678);
        assert_eq!(window.summary.p95_duration_ms, 0);
        assert_eq!(window.summary.high_cache_requests, 0);
    }

    fn postgres_timestamp_precision(value: DateTime<Utc>) -> DateTime<Utc> {
        let nanos = value.timestamp_subsec_nanos();
        value
            .with_nanosecond((nanos / 1_000) * 1_000)
            .expect("valid PostgreSQL microsecond-precision timestamp")
    }

    fn dashboard_test_window(
        key: &str,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
    ) -> UsageDashboardWindowSpec {
        UsageDashboardWindowSpec {
            key: key.to_string(),
            label: key.to_string(),
            from,
            to,
        }
    }

    #[tokio::test]
    async fn postgres_usage_cleanup_job_is_persistent_exclusive_and_recoverable() {
        let Some(config) = test_config() else {
            eprintln!("跳过 PgSQL 集成测试：未设置 CLAUDE_POOL_TEST_POSTGRES_URL");
            return;
        };
        let store = Arc::new(PostgresStore::connect_test(&config).await.unwrap());
        clean(&store).await;
        let usage_store = PostgresUsageStore::new(store.clone());
        let cutoff = Utc::now() - chrono::Duration::days(7);

        assert!(
            usage_store
                .create_cleanup_job(NewUsageCleanupJob {
                    platform: None,
                    job_id: "cleanup-job-a",
                    mode: "soft_delete",
                    include_summary: false,
                    cutoff_at: cutoff,
                    batch_size: 250,
                    max_batches: 100,
                    max_rows: None,
                    pause_ms_between_batches: 10,
                })
                .await
                .unwrap()
        );
        assert!(
            !usage_store
                .create_cleanup_job(NewUsageCleanupJob {
                    platform: None,
                    job_id: "cleanup-job-b",
                    mode: "soft_delete",
                    include_summary: false,
                    cutoff_at: cutoff,
                    batch_size: 250,
                    max_batches: 100,
                    max_rows: None,
                    pause_ms_between_batches: 10,
                })
                .await
                .unwrap(),
            "partial unique index must reject a second active job"
        );

        let claimed = usage_store
            .claim_cleanup_job("cleanup-job-a", "worker-a", 30)
            .await
            .unwrap()
            .expect("first worker claims queued job");
        assert_eq!(claimed.status, "running");
        assert!(
            usage_store
                .claim_cleanup_job("cleanup-job-a", "worker-b", 30)
                .await
                .unwrap()
                .is_none(),
            "an unexpired lease cannot be stolen"
        );

        let cancelled = usage_store
            .request_cleanup_cancel("cleanup-job-a")
            .await
            .unwrap()
            .expect("running job can be cancelled");
        assert!(cancelled.cancel_requested);
        assert_eq!(cancelled.status, "running");
        let cancel_seen = usage_store
            .update_cleanup_job_progress(
                UsageCleanupJobProgress {
                    job_id: "cleanup-job-a",
                    worker_id: "worker-a",
                    status: "cancelled",
                    phase: "postgres",
                    processed_rows: 17,
                    last_batch_rows: 0,
                    batches: 1,
                    remaining_rows: None,
                    stop_reason: Some("cancel_requested"),
                    last_error: None,
                    redis_deleted_keys: 0,
                    redis_delete_commands: 0,
                    redis_max_command_keys: 0,
                    redis_scan_passes: 8,
                    redis_used_del_fallback: false,
                    redis_pass_limit_reached: true,
                    finished: true,
                },
                30,
            )
            .await
            .unwrap();
        assert_eq!(cancel_seen, Some(true));

        let requeued = usage_store
            .requeue_cleanup_job("cleanup-job-a")
            .await
            .unwrap()
            .expect("cancelled job can be requeued idempotently");
        assert_eq!(requeued.status, "queued");
        assert_eq!(requeued.processed_rows, 17);
        assert_eq!(requeued.redis_scan_passes, 8, "scan passes are cumulative");
        assert!(
            !requeued.redis_pass_limit_reached,
            "a retry must get a fresh convergence result"
        );
        usage_store
            .claim_cleanup_job("cleanup-job-a", "worker-b", 30)
            .await
            .unwrap()
            .expect("requeued job can be claimed");
        sqlx::query(
            "UPDATE usage_cleanup_jobs SET lease_until = now() - interval '1 second' WHERE job_id = $1",
        )
        .bind("cleanup-job-a")
        .execute(store.pool())
        .await
        .unwrap();
        let recovered = usage_store
            .claim_cleanup_job("cleanup-job-a", "worker-c", 30)
            .await
            .unwrap()
            .expect("expired worker lease can be recovered");
        assert_eq!(recovered.processed_rows, 17);

        usage_store
            .update_cleanup_job_progress(
                UsageCleanupJobProgress {
                    job_id: "cleanup-job-a",
                    worker_id: "worker-c",
                    status: "completed",
                    phase: "complete",
                    processed_rows: 17,
                    last_batch_rows: 0,
                    batches: 1,
                    remaining_rows: Some(0),
                    stop_reason: Some("no_more_rows"),
                    last_error: None,
                    redis_deleted_keys: 321,
                    redis_delete_commands: 6,
                    redis_max_command_keys: 64,
                    redis_scan_passes: 2,
                    redis_used_del_fallback: false,
                    redis_pass_limit_reached: false,
                    finished: true,
                },
                30,
            )
            .await
            .unwrap();
        let completed = usage_store
            .cleanup_job("cleanup-job-a")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(completed.status, "completed");
        assert_eq!(completed.matched_rows, Some(17));
        assert_eq!(completed.remaining_rows, Some(0));
        assert_eq!(completed.redis_max_command_keys, 64);
        assert!(completed.finished_at.is_some());
        assert!(completed.lease_until.is_none());

        store.drop_test_schema().await.unwrap();
    }

    #[tokio::test]
    async fn postgres_usage_cleanup_supervisor_only_sees_claimable_jobs_for_three_rounds() {
        let Some(config) = test_config() else {
            eprintln!("跳过 PgSQL 集成测试：未设置 CLAUDE_POOL_TEST_POSTGRES_URL");
            return;
        };
        let store = Arc::new(PostgresStore::connect_test(&config).await.unwrap());
        clean(&store).await;
        let usage_store = PostgresUsageStore::new(store.clone());

        for round in 0..3 {
            sqlx::query("TRUNCATE TABLE usage_cleanup_jobs")
                .execute(store.pool())
                .await
                .unwrap();
            let job_id = format!("cleanup-supervisor-round-{round}");
            let worker_a = format!("worker-a-{round}");
            let worker_b = format!("worker-b-{round}");
            usage_store
                .create_cleanup_job(NewUsageCleanupJob {
                    platform: None,
                    job_id: &job_id,
                    mode: "soft_delete",
                    include_summary: false,
                    cutoff_at: Utc::now() - chrono::Duration::days(7),
                    batch_size: 250,
                    max_batches: 100,
                    max_rows: None,
                    pause_ms_between_batches: 10,
                })
                .await
                .unwrap();
            usage_store
                .claim_cleanup_job(&job_id, &worker_a, 30)
                .await
                .unwrap()
                .expect("first worker claims queued job");

            assert!(
                usage_store
                    .recoverable_cleanup_job()
                    .await
                    .unwrap()
                    .is_none(),
                "round {round}: an unexpired running lease is not supervisor-recoverable"
            );

            sqlx::query(
                "UPDATE usage_cleanup_jobs SET lease_until = now() - interval '1 second' WHERE job_id = $1",
            )
            .bind(&job_id)
            .execute(store.pool())
            .await
            .unwrap();
            let recoverable = usage_store
                .recoverable_cleanup_job()
                .await
                .unwrap()
                .expect("expired running job becomes supervisor-recoverable");
            assert_eq!(recoverable.job_id, job_id);
            let reclaimed = usage_store
                .claim_cleanup_job(&job_id, &worker_b, 30)
                .await
                .unwrap()
                .expect("second worker reclaims expired lease");
            assert_eq!(reclaimed.status, "running");
        }

        store.drop_test_schema().await.unwrap();
    }

    #[tokio::test]
    async fn postgres_usage_cleanup_cancel_resume_and_expired_recovery_for_three_rounds() {
        let Some(config) = test_config() else {
            eprintln!("跳过 PgSQL 集成测试：未设置 CLAUDE_POOL_TEST_POSTGRES_URL");
            return;
        };
        let store = Arc::new(PostgresStore::connect_test(&config).await.unwrap());
        clean(&store).await;
        let usage_store = PostgresUsageStore::new(store.clone());

        for round in 0..3 {
            sqlx::query("TRUNCATE TABLE usage_cleanup_jobs")
                .execute(store.pool())
                .await
                .unwrap();
            let job_id = format!("cleanup-cancel-recovery-round-{round}");
            let first_worker = format!("cancel-worker-{round}");
            let expired_worker = format!("expired-worker-{round}");
            let recovered_worker = format!("recovered-worker-{round}");
            usage_store
                .create_cleanup_job(NewUsageCleanupJob {
                    platform: None,
                    job_id: &job_id,
                    mode: "soft_delete",
                    include_summary: false,
                    cutoff_at: Utc::now(),
                    batch_size: 10,
                    max_batches: 10,
                    max_rows: None,
                    pause_ms_between_batches: 0,
                })
                .await
                .unwrap();
            usage_store
                .claim_cleanup_job(&job_id, &first_worker, 30)
                .await
                .unwrap()
                .expect("queued job is claimed");
            assert!(
                usage_store
                    .request_cleanup_cancel(&job_id)
                    .await
                    .unwrap()
                    .expect("running job accepts cancellation")
                    .cancel_requested
            );
            usage_store
                .update_cleanup_job_progress(
                    UsageCleanupJobProgress {
                        job_id: &job_id,
                        worker_id: &first_worker,
                        status: "cancelled",
                        phase: "postgres",
                        processed_rows: round as u64,
                        last_batch_rows: 0,
                        batches: round,
                        remaining_rows: None,
                        stop_reason: Some("cancel_requested"),
                        last_error: None,
                        redis_deleted_keys: 0,
                        redis_delete_commands: 0,
                        redis_max_command_keys: 0,
                        redis_scan_passes: 0,
                        redis_used_del_fallback: false,
                        redis_pass_limit_reached: false,
                        finished: true,
                    },
                    30,
                )
                .await
                .unwrap()
                .expect("lease owner persists cancellation");
            usage_store
                .requeue_cleanup_job(&job_id)
                .await
                .unwrap()
                .expect("cancelled job resumes");
            usage_store
                .claim_cleanup_job(&job_id, &expired_worker, 30)
                .await
                .unwrap()
                .expect("resumed job is claimed");
            sqlx::query(
                "UPDATE usage_cleanup_jobs SET lease_until = now() - interval '1 second' WHERE job_id = $1",
            )
            .bind(&job_id)
            .execute(store.pool())
            .await
            .unwrap();
            let recovered = usage_store
                .claim_cleanup_job(&job_id, &recovered_worker, 30)
                .await
                .unwrap()
                .expect("expired resumed job is recovered");
            assert_eq!(recovered.processed_rows, round as u64, "round {round}");
            assert!(!recovered.cancel_requested, "round {round}");
        }

        store.drop_test_schema().await.unwrap();
    }

    #[tokio::test]
    async fn postgres_usage_cleanup_batches_are_bounded_idempotent_and_skip_locked() {
        let Some(config) = test_config() else {
            eprintln!("跳过 PgSQL 集成测试：未设置 CLAUDE_POOL_TEST_POSTGRES_URL");
            return;
        };
        let store = Arc::new(PostgresStore::connect_test(&config).await.unwrap());
        clean(&store).await;
        let usage_store = PostgresUsageStore::new(store.clone());
        let old = Utc::now() - chrono::Duration::days(30);
        let mut records = Vec::new();
        for index in 0..5 {
            let mut record = usage_record(&format!("cleanup-row-{index}"), index);
            record.created_at = (old + chrono::Duration::seconds(index as i64)).to_rfc3339();
            records.push(record);
        }
        usage_store.record_batch(records).await.unwrap();

        let mut blocker = store.pool().begin().await.unwrap();
        sqlx::query("SELECT id FROM usage_records WHERE id = $1 FOR UPDATE")
            .bind("cleanup-row-0")
            .fetch_one(&mut *blocker)
            .await
            .unwrap();
        assert_eq!(
            usage_store
                .soft_delete_cleanup_batch(Utc::now(), 2)
                .await
                .unwrap()
                .processed_rows,
            2,
            "the batch must skip a locked oldest row instead of waiting on it"
        );
        blocker.rollback().await.unwrap();

        for expected in [2, 1, 0] {
            assert_eq!(
                usage_store
                    .soft_delete_cleanup_batch(Utc::now(), 2)
                    .await
                    .unwrap()
                    .processed_rows,
                expected
            );
        }
        assert_eq!(
            usage_store
                .preview_soft_delete_cleanup(Utc::now())
                .await
                .unwrap()
                .matched_rows,
            0
        );

        let hard_cutoff = sqlx::query_scalar::<_, DateTime<Utc>>(
            "SELECT clock_timestamp() + INTERVAL '1 second'",
        )
        .fetch_one(store.pool())
        .await
        .unwrap();
        for expected in [2, 2, 1, 0] {
            assert_eq!(
                usage_store
                    .hard_delete_cleanup_batch(hard_cutoff, 2)
                    .await
                    .unwrap()
                    .processed_rows,
                expected
            );
        }

        store.drop_test_schema().await.unwrap();
    }

    #[tokio::test]
    async fn postgres_usage_cleanup_locked_rows_remain_visible_until_release_for_three_rounds() {
        let Some(config) = test_config() else {
            eprintln!("跳过 PgSQL 集成测试：未设置 CLAUDE_POOL_TEST_POSTGRES_URL");
            return;
        };
        let store = Arc::new(PostgresStore::connect_test(&config).await.unwrap());
        clean(&store).await;
        let usage_store = PostgresUsageStore::new(store.clone());

        for round in 0..3 {
            let row_id = format!("cleanup-locked-only-round-{round}");
            let mut record = usage_record(&row_id, round);
            record.created_at = Utc::now().to_rfc3339();
            usage_store.record(record).await.unwrap();

            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
            let soft_cutoff = Utc::now();
            let mut soft_blocker = store.pool().begin().await.unwrap();
            sqlx::query("SELECT id FROM usage_records WHERE id = $1 FOR UPDATE")
                .bind(&row_id)
                .fetch_one(&mut *soft_blocker)
                .await
                .unwrap();
            for attempt in 0..3 {
                let result = usage_store
                    .soft_delete_cleanup_batch(soft_cutoff, 2)
                    .await
                    .unwrap();
                assert_eq!(result.processed_rows, 0, "round {round}, attempt {attempt}");
                assert_eq!(
                    result.has_remaining,
                    Some(true),
                    "round {round}, attempt {attempt}: a locked matching row must not look complete"
                );
            }
            soft_blocker.rollback().await.unwrap();

            let soft_recovered = usage_store
                .soft_delete_cleanup_batch(soft_cutoff, 2)
                .await
                .unwrap();
            assert_eq!(soft_recovered.processed_rows, 1, "round {round}");
            assert_eq!(soft_recovered.has_remaining, Some(false), "round {round}");

            let hard_cutoff = sqlx::query_scalar::<_, DateTime<Utc>>(
                "SELECT clock_timestamp() + INTERVAL '1 second'",
            )
            .fetch_one(store.pool())
            .await
            .unwrap();
            let mut hard_blocker = store.pool().begin().await.unwrap();
            sqlx::query("SELECT id FROM usage_records WHERE id = $1 FOR UPDATE")
                .bind(&row_id)
                .fetch_one(&mut *hard_blocker)
                .await
                .unwrap();
            for attempt in 0..3 {
                let result = usage_store
                    .hard_delete_cleanup_batch(hard_cutoff, 2)
                    .await
                    .unwrap();
                assert_eq!(result.processed_rows, 0, "round {round}, attempt {attempt}");
                assert_eq!(
                    result.has_remaining,
                    Some(true),
                    "round {round}, attempt {attempt}: a locked tombstone must not look complete"
                );
            }
            hard_blocker.rollback().await.unwrap();

            let hard_recovered = usage_store
                .hard_delete_cleanup_batch(hard_cutoff, 2)
                .await
                .unwrap();
            assert_eq!(hard_recovered.processed_rows, 1, "round {round}");
            assert_eq!(hard_recovered.has_remaining, Some(false), "round {round}");
        }

        store.drop_test_schema().await.unwrap();
    }

    #[tokio::test]
    async fn postgres_usage_cleanup_advisory_guards_are_test_schema_scoped() {
        let Some(config) = test_config() else {
            eprintln!("跳过 PgSQL 集成测试：未设置 CLAUDE_POOL_TEST_POSTGRES_URL");
            return;
        };
        let store_a = Arc::new(PostgresStore::connect_test(&config).await.unwrap());
        let store_b = Arc::new(PostgresStore::connect_test(&config).await.unwrap());
        clean(&store_a).await;
        clean(&store_b).await;
        let usage_b = PostgresUsageStore::new(store_b.clone());

        let mut record = usage_record("schema-scoped-cleanup-row", 123);
        record.created_at = Utc::now().to_rfc3339();
        usage_b.record(record).await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        let cutoff = Utc::now();

        let mut writer_in_other_schema = store_a.pool().begin().await.unwrap();
        acquire_usage_writer_commit_guard(&mut writer_in_other_schema)
            .await
            .unwrap();

        let cleaned = usage_b.soft_delete_cleanup_batch(cutoff, 10).await.unwrap();
        assert_eq!(
            cleaned.processed_rows, 1,
            "a writer guard in another test schema must not trigger cleanup contention"
        );
        assert_eq!(cleaned.has_remaining, Some(false));

        writer_in_other_schema.rollback().await.unwrap();
        store_b.drop_test_schema().await.unwrap();
        store_a.drop_test_schema().await.unwrap();
    }

    async fn zero_stored_usage_json_original_cost(store: &PostgresStore, id: &str) {
        let updated = sqlx::query(
            r#"
            UPDATE usage_records
            SET data = jsonb_set(
                    data,
                    '{originalCostUsd}',
                    to_jsonb(0.0::double precision)
                ),
                updated_at = now()
            WHERE id = $1
            "#,
        )
        .bind(id)
        .execute(store.pool())
        .await
        .unwrap();
        assert_eq!(updated.rows_affected(), 1, "historical fixture row exists");
    }

    #[tokio::test]
    async fn postgres_cleanup_rollup_update_subtracts_legacy_cost_for_three_rounds() {
        let Some(config) = test_config() else {
            eprintln!("跳过 PgSQL 集成测试：未设置 CLAUDE_POOL_TEST_POSTGRES_URL");
            return;
        };
        let store = Arc::new(PostgresStore::connect_test(&config).await.unwrap());
        let usage_store = PostgresUsageStore::new(store.clone());

        for round in 0..3 {
            clean(&store).await;
            let local_id = format!("legacy-local-update-round-{round}");
            let mut old_local = usage_record(&local_id, 800);
            old_local.estimated_cost_usd = 0.8;
            old_local.original_cost_usd = 0.8;
            old_local.duration_ms = 900;
            usage_store.record(old_local.clone()).await.unwrap();
            zero_stored_usage_json_original_cost(&store, &local_id).await;

            let mut new_local = usage_record(&local_id, 120);
            new_local.created_at = old_local.created_at;
            new_local.estimated_cost_usd = 0.2;
            new_local.original_cost_usd = 0.2;
            new_local.duration_ms = 120;
            usage_store.record(new_local).await.unwrap();

            let local_rollup: (i64, f64, f64, i64) = sqlx::query_as(
                r#"
                SELECT requests, total_estimated_cost_usd,
                       total_original_cost_usd, duration_ms_max
                FROM usage_rollup_totals
                WHERE dimension = 'global' AND dimension_key = 'all'
                "#,
            )
            .fetch_one(store.pool())
            .await
            .unwrap();
            assert_eq!(local_rollup.0, 1, "local round {round}");
            assert!((local_rollup.1 - 0.2).abs() < 1e-12, "local round {round}");
            assert!((local_rollup.2 - 0.2).abs() < 1e-12, "local round {round}");
            assert_eq!(local_rollup.3, 120, "local round {round}");

            clean(&store).await;
            let external_id = format!("legacy-external-update-round-{round}");
            let mut old_external = external_usage_record(&external_id, 0.7, 0.8, 0.9);
            old_external.duration_ms = 800;
            usage_store.record(old_external.clone()).await.unwrap();
            zero_stored_usage_json_original_cost(&store, &external_id).await;

            let mut new_external = external_usage_record(&external_id, 0.15, 0.18, 0.2);
            new_external.created_at = old_external.created_at;
            new_external.duration_ms = 80;
            usage_store.record(new_external).await.unwrap();

            let external_rollup: (i64, f64, f64, f64, i64) = sqlx::query_as(
                r#"
                SELECT requests, total_estimated_cost_usd, total_original_cost_usd,
                       account_raw_cost_usd, duration_ms_max
                FROM usage_rollup_totals
                WHERE dimension = 'global' AND dimension_key = 'all'
                "#,
            )
            .fetch_one(store.pool())
            .await
            .unwrap();
            assert_eq!(external_rollup.0, 1, "external round {round}");
            assert!(
                (external_rollup.1 - 0.2).abs() < 1e-12,
                "external round {round}"
            );
            assert!(
                (external_rollup.2 - 0.15).abs() < 1e-12,
                "external round {round}"
            );
            assert!(
                (external_rollup.3 - 0.15).abs() < 1e-12,
                "external round {round}"
            );
            assert_eq!(external_rollup.4, 80, "external round {round}");
        }

        store.drop_test_schema().await.unwrap();
    }

    #[tokio::test]
    async fn postgres_account_usage_risk_reports_cache_and_cost_risks() {
        let Some(config) = test_config() else {
            eprintln!("跳过 PgSQL 集成测试：未设置 CLAUDE_POOL_TEST_POSTGRES_URL");
            return;
        };
        let store = Arc::new(PostgresStore::connect_test(&config).await.unwrap());
        clean(&store).await;
        let usage_store = PostgresUsageStore::new(store.clone());

        let mut high_cache = external_usage_record("external-risk-high-cache", 0.20, 0.18, 0.19);
        high_cache.account_billing.as_mut().unwrap().raw_usage =
            external_usage_snapshot(1_000, 20, 910_000, 120_000);
        high_cache.raw_usage = high_cache
            .account_billing
            .as_ref()
            .map(|billing| billing.raw_usage);
        usage_store.record(high_cache).await.unwrap();

        let ok = external_usage_record("external-risk-ok", 0.10, 0.11, 0.12);
        usage_store.record(ok).await.unwrap();

        let response = usage_store
            .account_usage_risk(
                UsageAccountRiskQuery {
                    timezone: "UTC".to_string(),
                    window_key: "custom".to_string(),
                    window_label: "自定义".to_string(),
                    from: Utc::now() - chrono::Duration::minutes(5),
                    to: Utc::now() + chrono::Duration::minutes(5),
                    warning_threshold_tokens: 800_000,
                    critical_threshold_tokens: 1_000_000,
                    pool_id: Some(42),
                    endpoint: None,
                    model: None,
                    stream: None,
                    limit: 10,
                },
                UsageAccountRiskCostConfig {
                    cost_floor_enabled: true,
                    cost_floor_margin_percent: 10,
                },
            )
            .await
            .unwrap();

        assert_eq!(response.totals.records, 2);
        assert_eq!(response.raw_cache.read_warning_count, 1);
        assert_eq!(response.raw_cache.read_critical_count, 0);
        assert_eq!(response.reported_cache.either_warning_count, 0);
        assert_eq!(response.cost.below_raw_count, 1);
        assert_eq!(response.cost.below_target_count, 1);
        assert!(response.cost.total_target_gap_usd > 0.02);
        assert!(
            response
                .buckets
                .iter()
                .any(|bucket| bucket.key == "800k_1m" && bucket.raw_read_count == 1)
        );
        assert_eq!(response.by_pool[0].key, "42");
        assert!(response.samples.iter().any(|sample| {
            sample.id == "external-risk-high-cache"
                && sample
                    .risk_reasons
                    .iter()
                    .any(|reason| reason == "raw_cache_warning")
                && sample
                    .risk_reasons
                    .iter()
                    .any(|reason| reason == "below_target_cost")
        }));

        store.drop_test_schema().await.unwrap();
    }

    #[tokio::test]
    async fn postgres_soft_cleanup_removes_rollups_and_costs_for_three_rounds() {
        let Some(config) = test_config() else {
            eprintln!("跳过 PgSQL 集成测试：未设置 CLAUDE_POOL_TEST_POSTGRES_URL");
            return;
        };
        let store = Arc::new(PostgresStore::connect_test(&config).await.unwrap());
        clean(&store).await;
        let usage_store = PostgresUsageStore::new(store.clone());

        for round in 0..3 {
            let mut record = usage_record(&format!("cleanup-soft-rollup-round-{round}"), 600);
            record.created_at = Utc::now().to_rfc3339();
            usage_store.record(record).await.unwrap();
            assert_eq!(usage_store.summary(500).await.unwrap().total_requests, 1);
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
            let cutoff = Utc::now();
            let result = usage_store
                .soft_delete_cleanup_batch(cutoff, 10)
                .await
                .unwrap();
            assert_eq!(result.processed_rows, 1, "round {round}");
            assert_eq!(result.has_remaining, Some(false), "round {round}");
            assert_postgres_usage_cleanup_authorities_empty(
                &store,
                &usage_store,
                &format!("soft round {round}"),
            )
            .await;
        }

        store.drop_test_schema().await.unwrap();
    }

    /// 总览的账号成本与原始 token 直接来自汇总表；写入、负向抵消、回填三条路径口径一致。
    #[tokio::test]
    async fn postgres_overview_totals_come_from_rollups_and_backfill_matches() {
        let Some(config) = test_config() else {
            eprintln!("跳过 PgSQL 集成测试：未设置 CLAUDE_POOL_TEST_POSTGRES_URL");
            return;
        };
        let store = Arc::new(PostgresStore::connect_test(&config).await.unwrap());
        clean(&store).await;
        let usage_store = PostgresUsageStore::new(store.clone());

        let now = Utc::now();
        let mut first = external_usage_record("overview-totals-1", 1.0, 0.8, 1.2);
        first.account_cost_usd = 1.5;
        first.created_at = now.to_rfc3339();
        let mut second = external_usage_record("overview-totals-2", 2.0, 1.6, 2.4);
        second.account_cost_usd = 3.0;
        second.created_at = now.to_rfc3339();
        // 本地记录没有账号计费：不贡献账号成本与原始 token。
        let mut local = usage_record("overview-totals-local", 10);
        local.created_at = now.to_rfc3339();
        usage_store
            .record_batch(vec![first.clone(), second.clone(), local])
            .await
            .unwrap();

        let expected_raw_tokens = [&first, &second]
            .iter()
            .map(|record| usage_record_raw_tokens(record))
            .sum::<i64>();
        assert!(expected_raw_tokens > 0, "fixture must carry raw usage");

        let spec = crate::usage::resolve_usage_overview_spec(
            Utc::now(),
            Some("UTC"),
            Some("today"),
            None,
            None,
            Some("hour"),
            Some(10),
        )
        .unwrap();
        let overview = usage_store.dashboard_overview(&spec).await.unwrap();
        assert!(
            (overview.external.account_cost_usd - 4.5).abs() < 1e-9,
            "{overview:?}"
        );
        assert_eq!(overview.external.raw_tokens, expected_raw_tokens);
        // 排行里的“账号”就是账号池：两条外部记录同一个池 #42。
        assert_eq!(overview.top_accounts.len(), 1);
        assert_eq!(overview.top_accounts[0].key, "42");
        assert_eq!(overview.top_accounts[0].label, "backup-a");
        assert_eq!(overview.top_accounts[0].requests, 2);

        // 把列清零后用回填重建，必须得到同样的数字。
        for table in ["usage_rollup_totals", "usage_rollup_time_buckets"] {
            sqlx::query(&format!(
                "UPDATE {table} SET account_cost_usd = 0, account_raw_tokens = 0"
            ))
            .execute(store.pool())
            .await
            .unwrap();
        }
        let scanned = usage_store.backfill_usage_overview_totals().await.unwrap();
        assert_eq!(scanned, 3);
        let rebuilt = usage_store.dashboard_overview(&spec).await.unwrap();
        assert!((rebuilt.external.account_cost_usd - 4.5).abs() < 1e-9);
        assert_eq!(rebuilt.external.raw_tokens, expected_raw_tokens);
        let marker: Option<String> =
            sqlx::query_scalar("SELECT version FROM schema_migrations WHERE version = $1")
                .bind(USAGE_OVERVIEW_TOTALS_BACKFILL_VERSION)
                .fetch_optional(store.pool())
                .await
                .unwrap();
        assert!(marker.is_some(), "backfill must record its marker");

        // 软删一条后合计跟着减少（负向增量同样带着这两列）。
        let cutoff = Utc::now();
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        let mut newer = external_usage_record("overview-totals-3", 1.0, 0.8, 1.2);
        newer.account_cost_usd = 0.25;
        newer.created_at = Utc::now().to_rfc3339();
        usage_store.record(newer).await.unwrap();
        let result = usage_store
            .soft_delete_cleanup_batch(cutoff, 10)
            .await
            .unwrap();
        assert_eq!(result.processed_rows, 3);
        let after = usage_store.dashboard_overview(&spec).await.unwrap();
        assert!(
            (after.external.account_cost_usd - 0.25).abs() < 1e-9,
            "{after:?}"
        );

        store.drop_test_schema().await.unwrap();
    }

    /// 账号尝试维度：一条记录两次尝试（一次失败被切走、一次成功）→ 尝试请求 2、尝试错误 1、
    /// 最终成功 1；软删抵消后归零；维护命令重建后恢复。
    /// 拿到响应头就记成 success 的最后一次尝试，流中途出错时要按失败计，
    /// 耗时取整个请求减去前面的尝试，和账号维度同一口径。
    #[test]
    fn attempt_entries_follow_the_final_record_status() {
        let attempt = |pool_id: u64, action: &str, duration_ms: u64| AccountAttempt {
            attempt: 1,
            pool_id,
            pool_name: format!("pool-{pool_id}"),
            outbound_model: None,
            status: Some(200),
            action: action.to_string(),
            duration_ms,
            error_type: None,
            error_message: None,
            raw_upstream_error: None,
        };
        let mut record = external_usage_record("attempt-final", 1.0, 0.8, 1.2);
        record.duration_ms = 2_000;
        record.external_attempts = vec![attempt(7, "retry_next", 300), attempt(42, "success", 120)];

        let summarize = |record: &UsageRecord| {
            usage_rollup_attempt_entries(record, 1)
                .into_iter()
                .map(|(dimension, metrics)| {
                    (
                        dimension.key,
                        metrics.success_requests,
                        metrics.error_requests,
                        metrics.duration_ms_sum,
                    )
                })
                .collect::<Vec<_>>()
        };
        record.status = UsageRecordStatus::Success;
        assert_eq!(
            summarize(&record),
            vec![
                ("7".to_string(), 0, 1, 300),
                ("42".to_string(), 1, 0, 1_700)
            ]
        );
        record.status = UsageRecordStatus::StreamError;
        assert_eq!(
            summarize(&record),
            vec![
                ("7".to_string(), 0, 1, 300),
                ("42".to_string(), 0, 1, 1_700)
            ]
        );
        // 负向增量（软删）同样按最终状态抵消。
        let negative = usage_rollup_attempt_entries(&record, -1);
        assert_eq!(negative[1].1.error_requests, -1);
        assert_eq!(negative[1].1.duration_ms_sum, -1_700);
    }

    #[tokio::test]
    async fn postgres_account_attempt_dimension_counts_failed_attempts_and_reconciles() {
        let Some(config) = test_config() else {
            eprintln!("跳过 PgSQL 集成测试：未设置 CLAUDE_POOL_TEST_POSTGRES_URL");
            return;
        };
        let store = Arc::new(PostgresStore::connect_test(&config).await.unwrap());
        clean(&store).await;
        let usage_store = PostgresUsageStore::new(store.clone());

        let now = Utc::now();
        let mut record = external_usage_record("attempt-1", 1.0, 0.8, 1.2);
        record.created_at = now.to_rfc3339();
        record.duration_ms = 500;
        record.external_attempts = vec![
            AccountAttempt {
                attempt: 1,
                pool_id: 7,
                pool_name: "flaky".to_string(),
                outbound_model: None,
                status: Some(529),
                action: "retry_next".to_string(),
                duration_ms: 300,
                error_type: Some("overloaded".to_string()),
                error_message: Some("overloaded".to_string()),
                raw_upstream_error: None,
            },
            AccountAttempt {
                attempt: 2,
                pool_id: 42,
                pool_name: "backup-a".to_string(),
                outbound_model: None,
                status: Some(200),
                action: "success".to_string(),
                duration_ms: 200,
                error_type: None,
                error_message: None,
                raw_upstream_error: None,
            },
        ];
        usage_store.record(record).await.unwrap();

        let spec = crate::usage::resolve_usage_overview_spec(
            Utc::now(),
            Some("UTC"),
            Some("today"),
            None,
            None,
            Some("hour"),
            Some(10),
        )
        .unwrap();
        let overview = usage_store.dashboard_overview(&spec).await.unwrap();
        let pool = |id: u64| {
            overview
                .external
                .pools
                .iter()
                .find(|pool| pool.pool_id == id)
                .cloned()
                .unwrap_or_else(|| panic!("pool {id} missing: {overview:?}"))
        };
        // 最终落到 #42：最终口径 1 请求 0 错误；尝试口径 1 次成功。
        let winner = pool(42);
        assert_eq!(winner.metrics.requests, 1);
        assert_eq!(winner.metrics.error_requests, 0);
        assert_eq!(winner.attempt_requests, 1);
        assert_eq!(winner.attempt_error_requests, 0);
        assert!((winner.attempt_average_duration_ms - 200.0).abs() < 1e-9);
        assert!((winner.account_cost_usd - 0.0).abs() < 1e-9);
        // 被切走的 #7：最终口径没有请求，尝试口径 1 次失败，错误率 100%。
        let loser = pool(7);
        assert_eq!(loser.pool_name, "flaky");
        assert_eq!(loser.metrics.requests, 0);
        assert_eq!(loser.attempt_requests, 1);
        assert_eq!(loser.attempt_error_requests, 1);
        assert!((loser.attempt_error_rate - 1.0).abs() < 1e-9);
        assert!((loser.attempt_average_duration_ms - 300.0).abs() < 1e-9);
        // 排行里的账号只看最终口径：#7 没有请求不进排行。
        assert_eq!(overview.top_accounts.len(), 1);
        assert_eq!(overview.top_accounts[0].key, "42");

        let attempt_rows = |table: &str| {
            let store = store.clone();
            let sql = format!(
                "SELECT COALESCE(SUM(requests), 0)::bigint, COALESCE(SUM(error_requests), 0)::bigint \
                 FROM {table} WHERE dimension = 'account_attempt'"
            );
            async move {
                sqlx::query_as::<_, (i64, i64)>(&sql)
                    .fetch_one(store.pool())
                    .await
                    .unwrap()
            }
        };
        assert_eq!(attempt_rows("usage_rollup_totals").await, (2, 1));
        assert_eq!(attempt_rows("usage_rollup_time_buckets").await, (2, 1));

        // 维护命令：删掉尝试维度再从明细重建，结果一致。
        let scanned = usage_store.rebuild_usage_route_dimensions().await.unwrap();
        assert_eq!(scanned, 1);
        assert_eq!(attempt_rows("usage_rollup_totals").await, (2, 1));
        assert_eq!(attempt_rows("usage_rollup_time_buckets").await, (2, 1));

        // 软删抵消：负向增量同样走尝试维度，空行被回收。
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        let result = usage_store
            .soft_delete_cleanup_batch(Utc::now(), 10)
            .await
            .unwrap();
        assert_eq!(result.processed_rows, 1);
        assert_eq!(attempt_rows("usage_rollup_totals").await, (0, 0));
        assert_eq!(attempt_rows("usage_rollup_time_buckets").await, (0, 0));
        let after = usage_store.dashboard_overview(&spec).await.unwrap();
        assert!(after.external.pools.is_empty(), "{after:?}");

        store.drop_test_schema().await.unwrap();
    }

    /// 排行行带完整指标（成功数、缓存命中率分子分母、原始计费、平均耗时）；
    /// 账号成本按账号拆到总览账号表；密钥积分限额按账号成本计数。
    #[tokio::test]
    async fn postgres_overview_rank_rows_and_pool_rows_carry_full_metrics() {
        let Some(config) = test_config() else {
            eprintln!("跳过 PgSQL 集成测试：未设置 CLAUDE_POOL_TEST_POSTGRES_URL");
            return;
        };
        let store = Arc::new(PostgresStore::connect_test(&config).await.unwrap());
        clean(&store).await;
        let usage_store = PostgresUsageStore::new(store.clone());

        let now = Utc::now();
        let mut ok = external_usage_record("rank-ok", 1.0, 0.8, 1.2);
        ok.created_at = now.to_rfc3339();
        ok.duration_ms = 100;
        ok.account_cost_usd = 1.5;
        let mut failed = external_usage_record("rank-fail", 0.5, 0.4, 0.6);
        failed.created_at = now.to_rfc3339();
        failed.duration_ms = 300;
        failed.status = UsageRecordStatus::Error;
        failed.error_type = Some("overloaded".to_string());
        failed.account_cost_usd = 0.5;
        usage_store
            .record_batch(vec![ok.clone(), failed.clone()])
            .await
            .unwrap();

        let spec = crate::usage::resolve_usage_overview_spec(
            Utc::now(),
            Some("UTC"),
            Some("today"),
            None,
            None,
            Some("hour"),
            Some(10),
        )
        .unwrap();
        let overview = usage_store.dashboard_overview(&spec).await.unwrap();

        let path = overview
            .top_paths
            .iter()
            .find(|row| row.key == "/claude/cc/v1/messages")
            .expect("path rank row");
        assert_eq!(path.requests, 2);
        assert_eq!(path.success_requests, 1);
        assert_eq!(path.error_requests, 1);
        assert!((path.average_duration_ms - 200.0).abs() < 1e-9);
        assert!((path.original_cost_usd - 1.5).abs() < 1e-9, "{path:?}");
        assert!((path.estimated_cost_usd - 1.8).abs() < 1e-9, "{path:?}");
        // 账号成本（原始成本 × 账号倍率）也按排行维度拆出，用来对照估算计费看差额。
        assert!((path.account_cost_usd - 2.0).abs() < 1e-9, "{path:?}");
        assert_eq!(
            path.uncached_input_tokens,
            i64::from(ok.compat_input_tokens) + i64::from(failed.compat_input_tokens)
        );
        assert_eq!(
            path.cache_read_input_tokens,
            i64::from(ok.cache_read_input_tokens) + i64::from(failed.cache_read_input_tokens)
        );
        assert_eq!(
            path.cache_creation_input_tokens,
            i64::from(ok.cache_creation_input_tokens)
                + i64::from(failed.cache_creation_input_tokens)
        );
        // 模型 / 密钥页签同一套列。
        let model = overview.top_models.first().expect("model row");
        assert_eq!(model.success_requests, 1);
        assert!((model.original_cost_usd - 1.5).abs() < 1e-9);
        assert!((model.account_cost_usd - 2.0).abs() < 1e-9, "{model:?}");
        let key = overview
            .top_keys
            .iter()
            .find(|row| row.key == "request-key-external")
            .expect("key row");
        assert_eq!(key.requests, 2);
        assert!((key.average_duration_ms - 200.0).abs() < 1e-9);
        assert!((key.account_cost_usd - 2.0).abs() < 1e-9, "{key:?}");
        let account_rank = overview
            .top_accounts
            .iter()
            .find(|row| row.key == "42")
            .expect("account rank row");
        assert!(
            (account_rank.account_cost_usd - 2.0).abs() < 1e-9,
            "{account_rank:?}"
        );
        // 账号表：账号成本按账号拆出。
        let pool = overview
            .external
            .pools
            .iter()
            .find(|pool| pool.pool_id == 42)
            .expect("pool row");
        assert!((pool.account_cost_usd - 2.0).abs() < 1e-9, "{pool:?}");
        // 时序：成功数与平均耗时。
        let point = overview
            .series
            .iter()
            .find(|point| point.all.requests > 0)
            .expect("series point");
        assert_eq!(point.all.success_requests, 1);
        assert!((point.all.average_duration_ms - 200.0).abs() < 1e-9);

        // 密钥限额的积分槽位 = 账号成本之和。
        let totals = store
            .request_key_usage_since("request-key-external", None)
            .await
            .unwrap();
        assert!((totals.credits - 2.0).abs() < 1e-9, "{totals:?}");
        assert!((totals.cost_usd - 1.8).abs() < 1e-9, "{totals:?}");
        let since_now = store
            .request_key_usage_since("request-key-external", Some(now - ChronoDuration::hours(2)))
            .await
            .unwrap();
        assert!((since_now.credits - 2.0).abs() < 1e-9, "{since_now:?}");

        store.drop_test_schema().await.unwrap();
    }

    /// 路由页签：入口维度按路由前缀合并出完整指标与成本，时序按路由拆分，
    /// 延迟分位与明细筛选用同一个前缀口径（按最后一个版本段切分，默认路由不吞其它路由）。
    #[tokio::test]
    async fn postgres_overview_groups_endpoints_by_route_prefix() {
        let Some(config) = test_config() else {
            eprintln!("跳过 PgSQL 集成测试：未设置 CLAUDE_POOL_TEST_POSTGRES_URL");
            return;
        };
        let store = Arc::new(PostgresStore::connect_test(&config).await.unwrap());
        clean(&store).await;
        let usage_store = PostgresUsageStore::new(store.clone());

        let now = Utc::now();
        let record = |id: &str, endpoint: &str, duration_ms: u64, account_cost: f64| {
            let mut record = external_usage_record(id, 1.0, 0.8, 1.2);
            record.created_at = now.to_rfc3339();
            record.endpoint = endpoint.to_string();
            record.duration_ms = duration_ms;
            record.account_cost_usd = account_cost;
            record
        };
        let cc_messages = record("route-cc-1", "/claude/cc/v1/messages", 100, 1.5);
        let mut cc_failed = record(
            "route-cc-2",
            "/claude/cc/v1/messages/count_tokens",
            300,
            0.5,
        );
        cc_failed.status = UsageRecordStatus::Error;
        cc_failed.error_type = Some("overloaded".to_string());
        let default_route = record("route-default", "/claude/v1/messages", 50, 1.0);
        // 路由键之后有两个版本段的入口路径：按最后一个版本段归到 /claude/v1，用来验证各处口径一致。
        let custom = record("route-custom", "/claude/v1/v1/messages", 70, 1.0);
        usage_store
            .record_batch(vec![
                cc_messages.clone(),
                cc_failed.clone(),
                default_route.clone(),
                custom.clone(),
            ])
            .await
            .unwrap();

        let spec = crate::usage::resolve_usage_overview_spec(
            Utc::now(),
            Some("UTC"),
            Some("today"),
            None,
            None,
            Some("hour"),
            Some(10),
        )
        .unwrap();
        let overview = usage_store.dashboard_overview(&spec).await.unwrap();
        let route = |key: &str| {
            overview
                .routes
                .iter()
                .find(|row| row.route == key)
                .unwrap_or_else(|| panic!("route {key} missing: {:?}", overview.routes))
                .clone()
        };
        assert_eq!(overview.routes.len(), 3, "{:?}", overview.routes);
        let cc = route("/claude/cc");
        assert_eq!(
            cc.endpoints,
            vec![
                "/claude/cc/v1/messages".to_string(),
                "/claude/cc/v1/messages/count_tokens".to_string()
            ]
        );
        assert_eq!(cc.metrics.requests, 2);
        assert_eq!(cc.metrics.success_requests, 1);
        assert_eq!(cc.metrics.error_requests, 1);
        assert!((cc.metrics.average_duration_ms - 200.0).abs() < 1e-9);
        assert!((cc.account_cost_usd - 2.0).abs() < 1e-9, "{cc:?}");
        let billing = cc_messages.account_billing.as_ref().expect("billing");
        assert!(
            (cc.raw_cost_usd - billing.raw_cost_usd * 2.0).abs() < 1e-9,
            "{cc:?}"
        );
        assert!(
            (cc.billable_cost_usd - billing.billable_cost_usd * 2.0).abs() < 1e-9,
            "{cc:?}"
        );
        assert_eq!(route("/claude").metrics.requests, 1);
        assert_eq!(route("/claude/v1").metrics.requests, 1);
        // 路由合计与全局一致：每条记录只落一个路由。
        let routed_requests: usize = overview.routes.iter().map(|row| row.metrics.requests).sum();
        assert_eq!(routed_requests, overview.totals.all.requests);

        // 时序：分组按可计费降序，/claude/cc 两条记录排第一；每个点按路由拆分。
        assert_eq!(
            overview
                .series_groups
                .routes
                .first()
                .map(|group| group.key.as_str()),
            Some("/claude/cc"),
            "{:?}",
            overview.series_groups.routes
        );
        let point = overview
            .series
            .iter()
            .find(|point| point.all.requests > 0)
            .expect("series point");
        let cc_point = point
            .routes
            .iter()
            .find(|item| item.key == "/claude/cc")
            .expect("cc breakdown");
        assert_eq!(cc_point.metrics.requests, 2);
        assert_eq!(
            point
                .routes
                .iter()
                .map(|item| item.metrics.requests)
                .sum::<usize>(),
            4
        );

        // 延迟分位：同一前缀口径。
        let latency = usage_store.route_latency(&spec).await.unwrap();
        let latency_cc = latency
            .routes
            .iter()
            .find(|row| row.route == "/claude/cc")
            .expect("cc latency");
        assert_eq!(latency_cc.samples, 2);
        assert!(
            (latency_cc.p50_duration_ms - 200.0).abs() < 1e-9,
            "{latency_cc:?}"
        );
        let mut latency_keys = latency
            .routes
            .iter()
            .map(|row| row.route.clone())
            .collect::<Vec<_>>();
        latency_keys.sort();
        assert_eq!(latency_keys, vec!["/claude", "/claude/cc", "/claude/v1"]);

        // 明细筛选：按前缀精确匹配，默认路由不吞掉其它路由。
        for (route_filter, expected) in [
            ("/claude/cc", vec!["route-cc-1", "route-cc-2"]),
            // /claude/v1/v1/messages 的 LIKE 也能命中 "/claude/v1/%"，必须靠精确前缀排除：
            // 默认路由 /claude 只匹配自己的记录。
            ("/claude", vec!["route-default"]),
            ("/claude/v1", vec!["route-custom"]),
            ("/claude/v1/", vec!["route-custom"]),
            // 版本段之前没有前缀的入口（迁移前的历史记录）这里没有。
            ("/", vec![]),
            ("/claude/ha", vec![]),
            ("/gemini", vec![]),
        ] {
            let page = usage_store
                .query_page(
                    UsageRecordQuery {
                        route: Some(route_filter.to_string()),
                        ..UsageRecordQuery::default()
                    },
                    1,
                    50,
                )
                .await
                .unwrap();
            let mut ids = page
                .records
                .iter()
                .map(|record| record.id.clone())
                .collect::<Vec<_>>();
            ids.sort();
            assert_eq!(ids, expected, "route filter {route_filter}");
        }

        store.drop_test_schema().await.unwrap();
    }

    /// 准入拒绝按请求密钥单独计数；普通错误不算；软删抵消后归零。
    #[tokio::test]
    async fn postgres_request_key_rejection_dimension_counts_only_rejections() {
        let Some(config) = test_config() else {
            eprintln!("跳过 PgSQL 集成测试：未设置 CLAUDE_POOL_TEST_POSTGRES_URL");
            return;
        };
        let store = Arc::new(PostgresStore::connect_test(&config).await.unwrap());
        clean(&store).await;
        let usage_store = PostgresUsageStore::new(store.clone());

        let now = Utc::now();
        let rejection = |id: &str| {
            let mut record = usage_record(id, 0);
            record.created_at = now.to_rfc3339();
            record.status = UsageRecordStatus::Error;
            record.error_type = Some("request_rejection".to_string());
            record.request_api_key_id = Some("key-limited".to_string());
            record
        };
        let mut plain_error = usage_record("plain-error", 0);
        plain_error.created_at = now.to_rfc3339();
        plain_error.status = UsageRecordStatus::Error;
        plain_error.error_type = Some("overloaded".to_string());
        plain_error.request_api_key_id = Some("key-limited".to_string());
        let mut other_key = rejection("rejected-other");
        other_key.request_api_key_id = Some("key-other".to_string());
        usage_store
            .record_batch(vec![
                rejection("rejected-1"),
                rejection("rejected-2"),
                plain_error,
                other_key,
            ])
            .await
            .unwrap();

        let rejections = store
            .request_key_rejections_since(now - ChronoDuration::hours(24))
            .await
            .unwrap();
        assert_eq!(rejections.get("key-limited").copied(), Some(2));
        assert_eq!(rejections.get("key-other").copied(), Some(1));
        assert_eq!(rejections.len(), 2);

        // 时间窗之外不算。
        let future = store
            .request_key_rejections_since(now + ChronoDuration::hours(2))
            .await
            .unwrap();
        assert!(future.is_empty());

        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        let result = usage_store
            .soft_delete_cleanup_batch(Utc::now(), 10)
            .await
            .unwrap();
        assert_eq!(result.processed_rows, 4);
        let after = store
            .request_key_rejections_since(now - ChronoDuration::hours(24))
            .await
            .unwrap();
        assert!(after.is_empty(), "{after:?}");

        store.drop_test_schema().await.unwrap();
    }

    /// 按账号的耗时 / 首字分位数直接扫明细；没有首字延迟的账号对应列为空。
    #[tokio::test]
    async fn postgres_account_latency_percentiles_come_from_detail_rows() {
        let Some(config) = test_config() else {
            eprintln!("跳过 PgSQL 集成测试：未设置 CLAUDE_POOL_TEST_POSTGRES_URL");
            return;
        };
        let store = Arc::new(PostgresStore::connect_test(&config).await.unwrap());
        clean(&store).await;
        let usage_store = PostgresUsageStore::new(store.clone());

        let now = Utc::now();
        let mut records = Vec::new();
        for (index, duration) in [100_u64, 200, 300, 400, 500].into_iter().enumerate() {
            let mut record = external_usage_record(&format!("latency-{index}"), 1.0, 0.8, 1.2);
            record.created_at = now.to_rfc3339();
            record.duration_ms = duration;
            record.first_token_latency_ms = Some(duration / 2);
            records.push(record);
        }
        // 另一个账号：没有首字延迟。
        let mut other = external_usage_record("latency-other", 1.0, 0.8, 1.2);
        other.created_at = now.to_rfc3339();
        other.account_id = Some(9);
        other.account_name = Some("quiet".to_string());
        other.duration_ms = 1_000;
        other.first_token_latency_ms = None;
        records.push(other);
        // 本地记录没有账号，不参与。
        let mut local = usage_record("latency-local", 10);
        local.created_at = now.to_rfc3339();
        records.push(local);
        usage_store.record_batch(records).await.unwrap();

        let spec = crate::usage::resolve_usage_overview_spec(
            Utc::now(),
            Some("UTC"),
            Some("today"),
            None,
            None,
            Some("hour"),
            Some(10),
        )
        .unwrap();
        let response = usage_store.account_latency(&spec, None).await.unwrap();
        assert_eq!(response.accounts.len(), 2, "{response:?}");
        let main = response
            .accounts
            .iter()
            .find(|row| row.account_id == 42)
            .expect("account 42");
        assert_eq!(main.account_name, "backup-a");
        assert_eq!(main.samples, 5);
        assert!((main.p50_duration_ms - 300.0).abs() < 1e-9, "{main:?}");
        assert!((main.p95_duration_ms - 480.0).abs() < 1e-6, "{main:?}");
        assert!((main.p99_duration_ms - 496.0).abs() < 1e-6, "{main:?}");
        assert_eq!(main.first_token_samples, 5);
        assert!((main.p50_first_token_latency_ms.unwrap() - 150.0).abs() < 1e-9);
        let quiet = response
            .accounts
            .iter()
            .find(|row| row.account_id == 9)
            .expect("account 9");
        assert_eq!(quiet.samples, 1);
        assert_eq!(quiet.first_token_samples, 0);
        assert!(quiet.p95_first_token_latency_ms.is_none());
        assert!((quiet.p50_duration_ms - 1_000.0).abs() < 1e-9);

        // 按账号过滤。
        let filtered = usage_store.account_latency(&spec, Some(9)).await.unwrap();
        assert_eq!(filtered.accounts.len(), 1);
        assert_eq!(filtered.accounts[0].account_id, 9);

        store.drop_test_schema().await.unwrap();
    }

    /// 质量采样快照：写入、按账号读取（升序）、过期清理。
    #[tokio::test]
    async fn postgres_account_quality_samples_round_trip_and_expire() {
        let Some(config) = test_config() else {
            eprintln!("跳过 PgSQL 集成测试：未设置 CLAUDE_POOL_TEST_POSTGRES_URL");
            return;
        };
        let store = Arc::new(PostgresStore::connect_test(&config).await.unwrap());
        clean(&store).await;

        let now = Utc::now();
        let sample = |minutes_ago: i64, error_rate: f64| AccountQualitySampleRow {
            account_id: 42,
            sampled_at: now - ChronoDuration::minutes(minutes_ago),
            recent_error_rate: error_rate,
            ttft_ewma_ms: Some(120.0),
            latency_ewma_ms: Some(900.0),
            sample_count: 10,
        };
        store
            .record_account_quality_sample(&sample(10, 0.2))
            .await
            .unwrap();
        store
            .record_account_quality_sample(&sample(5, 0.1))
            .await
            .unwrap();
        // 过期点（8 天前）与其它账号的点。
        let mut old = sample(8 * 24 * 60, 0.9);
        old.ttft_ewma_ms = None;
        store.record_account_quality_sample(&old).await.unwrap();
        let mut other = sample(1, 0.0);
        other.account_id = 7;
        store.record_account_quality_sample(&other).await.unwrap();

        let until = now + ChronoDuration::minutes(1);
        let history = store
            .account_quality_history(42, now - ChronoDuration::hours(24), until, 60)
            .await
            .unwrap();
        assert_eq!(history.len(), 2, "{history:?}");
        assert!(history[0].sampled_at < history[1].sampled_at, "ascending");
        assert!((history[0].recent_error_rate - 0.2).abs() < 1e-9);
        assert!((history[1].recent_error_rate - 0.1).abs() < 1e-9);
        assert_eq!(history[1].ttft_ewma_ms, Some(120.0));

        // 同一时刻重复写入是更新不是报错。
        let mut updated = sample(5, 0.3);
        updated.sample_count = 11;
        store.record_account_quality_sample(&updated).await.unwrap();
        let history = store
            .account_quality_history(42, now - ChronoDuration::hours(24), until, 60)
            .await
            .unwrap();
        assert_eq!(history.len(), 2);
        assert_eq!(history[1].sample_count, 11);

        // 长窗口降采样：同一个桶里的点取平均，桶起点作为时间。
        let bucket_secs = 864_000_u32;
        let bucket_of = |minutes_ago: i64| {
            (now - ChronoDuration::minutes(minutes_ago)).timestamp() / i64::from(bucket_secs)
        };
        let coarse = store
            .account_quality_history(42, now - ChronoDuration::hours(24), until, bucket_secs)
            .await
            .unwrap();
        if bucket_of(10) == bucket_of(5) {
            assert_eq!(coarse.len(), 1, "{coarse:?}");
            assert!(
                (coarse[0].recent_error_rate - 0.25).abs() < 1e-9,
                "{coarse:?}"
            );
            assert_eq!(coarse[0].sample_count, 11);
            assert_eq!(coarse[0].sampled_at.timestamp() % i64::from(bucket_secs), 0);
        } else {
            assert_eq!(coarse.len(), 2, "{coarse:?}");
        }
        // 窗口终点之后的点不返回。
        let bounded = store
            .account_quality_history(
                42,
                now - ChronoDuration::hours(24),
                now - ChronoDuration::minutes(7),
                60,
            )
            .await
            .unwrap();
        assert_eq!(bounded.len(), 1, "{bounded:?}");

        let removed = store
            .delete_expired_account_quality_samples(
                std::time::Duration::from_secs(7 * 24 * 60 * 60),
                100,
            )
            .await
            .unwrap();
        assert_eq!(removed, 1);
        let all: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM account_quality_samples")
            .fetch_one(store.pool())
            .await
            .unwrap();
        assert_eq!(all, 3);

        store.drop_test_schema().await.unwrap();
    }

    /// 用量明细保留只删 usage_records（含墓碑），汇总与总览保持不变。
    #[tokio::test]
    async fn postgres_usage_retention_deletes_detail_but_keeps_rollups() {
        let Some(config) = test_config() else {
            eprintln!("跳过 PgSQL 集成测试：未设置 CLAUDE_POOL_TEST_POSTGRES_URL");
            return;
        };
        let store = Arc::new(PostgresStore::connect_test(&config).await.unwrap());
        clean(&store).await;
        let usage_store = PostgresUsageStore::new(store.clone());

        let old_created = Utc::now() - chrono::Duration::days(10);
        let mut records = Vec::new();
        for index in 0..5 {
            let mut record = usage_record(&format!("retention-old-{index}"), 100);
            record.created_at = old_created.to_rfc3339();
            records.push(record);
        }
        let mut fresh = usage_record("retention-fresh", 100);
        fresh.created_at = Utc::now().to_rfc3339();
        records.push(fresh);
        usage_store.record_batch(records).await.unwrap();
        let summary_before = usage_store.summary(500).await.unwrap();
        assert_eq!(summary_before.total_requests, 6);

        // 7 天保留，批大小 2：三批删完 5 条旧的，新的留下。
        let retention = std::time::Duration::from_secs(7 * 24 * 60 * 60);
        let mut removed_total = 0;
        for _ in 0..4 {
            let removed = usage_store
                .delete_expired_usage_records(retention, 2)
                .await
                .unwrap();
            removed_total += removed;
            if removed < 2 {
                break;
            }
        }
        assert_eq!(removed_total, 5);
        let remaining: i64 = sqlx::query_scalar("SELECT COUNT(*)::bigint FROM usage_records")
            .fetch_one(store.pool())
            .await
            .unwrap();
        assert_eq!(remaining, 1);
        let summary_after = usage_store.summary(500).await.unwrap();
        assert_eq!(
            summary_after.total_requests, 6,
            "rollups must keep history after detail retention"
        );
        assert_eq!(
            usage_store
                .delete_expired_usage_records(retention, 2)
                .await
                .unwrap(),
            0
        );

        // 会话维度汇总按最后活跃时间裁剪：把两条会话行的 updated_at 做旧，其余不动。
        for key in ["conv-stale-1", "conv-stale-2", "conv-live"] {
            sqlx::query(
                r#"
                INSERT INTO usage_rollup_totals (dimension, dimension_key, requests, updated_at)
                VALUES ('conversation', $1, 1, now())
                ON CONFLICT (dimension, dimension_key) DO NOTHING
                "#,
            )
            .bind(key)
            .execute(store.pool())
            .await
            .unwrap();
        }
        sqlx::query(
            "UPDATE usage_rollup_totals SET updated_at = now() - interval '30 days' WHERE dimension = 'conversation' AND dimension_key LIKE 'conv-stale-%'",
        )
        .execute(store.pool())
        .await
        .unwrap();
        let pruned = usage_store
            .delete_stale_conversation_rollups(retention, 10)
            .await
            .unwrap();
        assert_eq!(pruned, 2);
        let live: i64 = sqlx::query_scalar(
            "SELECT COUNT(*)::bigint FROM usage_rollup_totals WHERE dimension = 'conversation' AND dimension_key = 'conv-live'",
        )
        .fetch_one(store.pool())
        .await
        .unwrap();
        assert_eq!(live, 1, "recently active conversations stay");
        let global: i64 = sqlx::query_scalar(
            "SELECT COUNT(*)::bigint FROM usage_rollup_totals WHERE dimension = 'global'",
        )
        .fetch_one(store.pool())
        .await
        .unwrap();
        assert_eq!(global, 1, "other dimensions are untouched");

        store.drop_test_schema().await.unwrap();
    }

    /// 明细保留任务删明细时保留汇总；之后"从明细重建"的维护命令必须拒绝执行，
    /// 否则已删明细对应的历史统计会被永久抹掉。
    #[tokio::test]
    async fn postgres_rebuild_commands_refuse_after_retention_deleted_details() {
        let Some(config) = test_config() else {
            eprintln!("跳过 PgSQL 集成测试：未设置 CLAUDE_POOL_TEST_POSTGRES_URL");
            return;
        };
        let store = Arc::new(PostgresStore::connect_test(&config).await.unwrap());
        clean(&store).await;
        let usage_store = PostgresUsageStore::new(store.clone());

        let mut old_record = usage_record("rebuild-guard-old", 800);
        old_record.created_at = (Utc::now() - chrono::Duration::days(2)).to_rfc3339();
        let mut fresh_record = usage_record("rebuild-guard-fresh", 900);
        // 留足余量：下面先跑两个重建命令，负载高时会超过 1 秒，清理截止时间不能扫到这条。
        fresh_record.created_at = (Utc::now() + chrono::Duration::hours(1)).to_rfc3339();
        usage_store
            .record_batch(vec![old_record, fresh_record])
            .await
            .unwrap();

        // 明细完整时两个命令照常执行。
        assert_eq!(
            usage_store.rebuild_usage_route_dimensions().await.unwrap(),
            2
        );
        assert_eq!(
            usage_store.backfill_usage_overview_totals().await.unwrap(),
            2
        );

        let result = usage_store
            .hard_delete_cleanup_batch_preserving_summary(Utc::now(), 10)
            .await
            .unwrap();
        assert_eq!(result.processed_rows, 1);

        for err in [
            usage_store
                .rebuild_usage_route_dimensions()
                .await
                .unwrap_err(),
            usage_store
                .backfill_usage_overview_totals()
                .await
                .unwrap_err(),
        ] {
            let message = err.to_string();
            assert!(message.contains("已拒绝执行"), "{message}");
            assert!(message.contains("2") && message.contains("1"), "{message}");
        }
        // 汇总没有被动过。
        let summary = usage_store.summary(500).await.unwrap();
        assert_eq!(summary.total_requests, 2);

        store.drop_test_schema().await.unwrap();
    }

    #[tokio::test]
    async fn postgres_physical_cleanup_preserves_rollups_for_active_rows_for_three_rounds() {
        let Some(config) = test_config() else {
            eprintln!("跳过 PgSQL 集成测试：未设置 CLAUDE_POOL_TEST_POSTGRES_URL");
            return;
        };
        let store = Arc::new(PostgresStore::connect_test(&config).await.unwrap());
        let usage_store = PostgresUsageStore::new(store.clone());

        for round in 0..3 {
            clean(&store).await;
            // 截止时间先定下来：新旧记录都相对它取时间，清理也用它。之前"新"记录只比现在
            // 晚 1 秒、清理截止取执行时的现在，负载高时中间的写入与汇总查询超过 1 秒，
            // 新记录也会被删掉。
            let cutoff = Utc::now();
            let mut old_record = usage_record(&format!("physical-old-round-{round}"), 800);
            old_record.created_at = (cutoff - chrono::Duration::days(2)).to_rfc3339();
            old_record.estimated_cost_usd = 0.31;
            old_record.original_cost_usd = 0.36;

            let mut fresh_record = usage_record(&format!("physical-fresh-round-{round}"), 900);
            fresh_record.created_at = (cutoff + chrono::Duration::hours(1)).to_rfc3339();
            fresh_record.estimated_cost_usd = 0.17;
            fresh_record.original_cost_usd = 0.19;
            usage_store
                .record_batch(vec![old_record, fresh_record])
                .await
                .unwrap();

            let before = usage_store.summary(500).await.unwrap();
            assert_eq!(before.total_requests, 2, "round {round}: summary before");
            assert!((before.total_estimated_cost_usd - 0.48).abs() < 1e-12);

            let result = usage_store
                .hard_delete_cleanup_batch_preserving_summary(cutoff, 10)
                .await
                .unwrap();
            assert_eq!(
                result.processed_rows, 1,
                "round {round}: physical row count"
            );
            assert_eq!(result.has_remaining, Some(false), "round {round}");

            let physical_rows: i64 =
                sqlx::query_scalar("SELECT COUNT(*)::bigint FROM usage_records")
                    .fetch_one(store.pool())
                    .await
                    .unwrap();
            assert_eq!(physical_rows, 1, "round {round}: fresh row remains");

            let after = usage_store.summary(500).await.unwrap();
            assert_eq!(
                after.total_requests, 2,
                "round {round}: physical cleanup preserves summary"
            );
            assert!((after.total_estimated_cost_usd - 0.48).abs() < 1e-12);
        }

        store.drop_test_schema().await.unwrap();
    }

    #[tokio::test]
    async fn postgres_cleanup_recomputes_global_duration_max_for_three_rounds() {
        let Some(config) = test_config() else {
            eprintln!("跳过 PgSQL 集成测试：未设置 CLAUDE_POOL_TEST_POSTGRES_URL");
            return;
        };
        let store = Arc::new(PostgresStore::connect_test(&config).await.unwrap());
        clean(&store).await;
        let usage_store = PostgresUsageStore::new(store.clone());

        for round in 0..3 {
            let old_created_at = Utc::now();
            let cutoff = old_created_at + chrono::Duration::milliseconds(1);
            let remaining_created_at = old_created_at + chrono::Duration::milliseconds(2);
            let mut removed_max = usage_record(&format!("duration-max-round-{round}"), 10);
            removed_max.created_at = old_created_at.to_rfc3339();
            removed_max.duration_ms = 900;
            let mut remaining = usage_record(&format!("duration-remaining-round-{round}"), 20);
            remaining.created_at = remaining_created_at.to_rfc3339();
            remaining.duration_ms = 120;
            usage_store
                .record_batch(vec![removed_max, remaining])
                .await
                .unwrap();

            let total_before: i64 = sqlx::query_scalar(
                "SELECT duration_ms_max FROM usage_rollup_totals WHERE dimension = 'global' AND dimension_key = 'all'",
            )
            .fetch_one(store.pool())
            .await
            .unwrap();
            let bucket_before: i64 = sqlx::query_scalar(
                r#"
                SELECT duration_ms_max
                FROM usage_rollup_time_buckets
                WHERE bucket_start = date_trunc('hour', $1::timestamptz)
                  AND dimension = 'global'
                  AND dimension_key = 'all'
                "#,
            )
            .bind(old_created_at)
            .fetch_one(store.pool())
            .await
            .unwrap();
            assert_eq!(total_before, 900, "round {round}");
            assert_eq!(bucket_before, 900, "round {round}");

            let result = usage_store
                .soft_delete_cleanup_batch(cutoff, 10)
                .await
                .unwrap();
            assert_eq!(result.processed_rows, 1, "round {round}");
            let total_after: i64 = sqlx::query_scalar(
                "SELECT duration_ms_max FROM usage_rollup_totals WHERE dimension = 'global' AND dimension_key = 'all'",
            )
            .fetch_one(store.pool())
            .await
            .unwrap();
            let bucket_after: i64 = sqlx::query_scalar(
                r#"
                SELECT duration_ms_max
                FROM usage_rollup_time_buckets
                WHERE bucket_start = date_trunc('hour', $1::timestamptz)
                  AND dimension = 'global'
                  AND dimension_key = 'all'
                "#,
            )
            .bind(old_created_at)
            .fetch_one(store.pool())
            .await
            .unwrap();
            assert_eq!(total_after, 120, "round {round}");
            assert_eq!(bucket_after, 120, "round {round}");

            usage_store
                .soft_delete_cleanup_batch(
                    remaining_created_at + chrono::Duration::milliseconds(1),
                    10,
                )
                .await
                .unwrap();
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }

        store.drop_test_schema().await.unwrap();
    }

    #[tokio::test]
    async fn postgres_hard_cleanup_removes_legacy_rollups_once_for_three_rounds() {
        let Some(config) = test_config() else {
            eprintln!("跳过 PgSQL 集成测试：未设置 CLAUDE_POOL_TEST_POSTGRES_URL");
            return;
        };
        let store = Arc::new(PostgresStore::connect_test(&config).await.unwrap());
        clean(&store).await;
        let usage_store = PostgresUsageStore::new(store.clone());

        for round in 0..3 {
            let id = format!("cleanup-hard-legacy-round-{round}");
            usage_store.record(usage_record(&id, 600)).await.unwrap();
            let deleted_at = Utc::now() - chrono::Duration::seconds(1);
            sqlx::query("UPDATE usage_records SET deleted_at = $2, updated_at = $2 WHERE id = $1")
                .bind(&id)
                .bind(deleted_at)
                .execute(store.pool())
                .await
                .unwrap();
            assert_eq!(usage_store.summary(500).await.unwrap().total_requests, 1);

            let result = usage_store
                .hard_delete_cleanup_batch(deleted_at + chrono::Duration::seconds(1), 10)
                .await
                .unwrap();
            assert_eq!(result.processed_rows, 1, "round {round}");
            assert_eq!(result.has_remaining, Some(false), "round {round}");
            assert_postgres_usage_cleanup_authorities_empty(
                &store,
                &usage_store,
                &format!("hard legacy round {round}"),
            )
            .await;
        }

        store.drop_test_schema().await.unwrap();
    }

    #[tokio::test]
    async fn postgres_cleanup_rejects_late_replay_but_accepts_newer_records_for_three_rounds() {
        let Some(config) = test_config() else {
            eprintln!("跳过 PgSQL 集成测试：未设置 CLAUDE_POOL_TEST_POSTGRES_URL");
            return;
        };
        let store = Arc::new(PostgresStore::connect_test(&config).await.unwrap());
        clean(&store).await;
        let usage_store = PostgresUsageStore::new(store.clone());

        for round in 0..3 {
            let old_id = format!("cleanup-replay-old-round-{round}");
            let mut old_record = usage_record(&old_id, 600);
            old_record.created_at = Utc::now().to_rfc3339();
            usage_store.record(old_record.clone()).await.unwrap();
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
            let cutoff = Utc::now();
            usage_store
                .soft_delete_cleanup_batch(cutoff, 10)
                .await
                .unwrap();
            assert_postgres_usage_cleanup_authorities_empty(
                &store,
                &usage_store,
                &format!("soft before replay round {round}"),
            )
            .await;

            usage_store.record(old_record.clone()).await.unwrap();
            assert_postgres_usage_cleanup_authorities_empty(
                &store,
                &usage_store,
                &format!("soft replay round {round}"),
            )
            .await;

            usage_store
                .hard_delete_cleanup_batch(Utc::now() + chrono::Duration::seconds(1), 10)
                .await
                .unwrap();
            usage_store.record(old_record).await.unwrap();
            assert_postgres_usage_cleanup_authorities_empty(
                &store,
                &usage_store,
                &format!("hard replay round {round}"),
            )
            .await;

            let new_id = format!("cleanup-replay-new-round-{round}");
            let mut new_record = usage_record(&new_id, 600);
            new_record.created_at = Utc::now().to_rfc3339();
            usage_store.record(new_record).await.unwrap();
            assert_eq!(
                usage_store.summary(500).await.unwrap().total_requests,
                1,
                "round {round}: a record newer than the cleanup cutoff remains valid"
            );

            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
            usage_store
                .soft_delete_cleanup_batch(Utc::now(), 10)
                .await
                .unwrap();
            usage_store
                .hard_delete_cleanup_batch(Utc::now() + chrono::Duration::seconds(1), 10)
                .await
                .unwrap();
        }

        store.drop_test_schema().await.unwrap();
    }

    #[tokio::test]
    async fn postgres_cleanup_is_consistent_with_concurrent_old_writes_for_three_rounds() {
        let Some(config) = test_config() else {
            eprintln!("跳过 PgSQL 集成测试：未设置 CLAUDE_POOL_TEST_POSTGRES_URL");
            return;
        };
        let store = Arc::new(PostgresStore::connect_test(&config).await.unwrap());
        clean(&store).await;
        let usage_store = PostgresUsageStore::new(store.clone());

        for round in 0..3 {
            let created_at = Utc::now();
            let records = (0..32)
                .map(|index| {
                    let mut record = usage_record(
                        &format!("cleanup-concurrent-round-{round}-record-{index}"),
                        600,
                    );
                    record.created_at = created_at.to_rfc3339();
                    record
                })
                .collect::<Vec<_>>();
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
            let cutoff = Utc::now();
            let barrier = Arc::new(tokio::sync::Barrier::new(2));

            let writer_store = usage_store.clone();
            let writer_barrier = barrier.clone();
            let writer = tokio::spawn(async move {
                writer_barrier.wait().await;
                writer_store.record_batch(records).await
            });
            let cleanup_store = usage_store.clone();
            let cleanup_barrier = barrier.clone();
            let cleanup = tokio::spawn(async move {
                cleanup_barrier.wait().await;
                cleanup_store.soft_delete_cleanup_batch(cutoff, 10).await
            });
            writer.await.unwrap().unwrap();
            cleanup.await.unwrap().unwrap();

            loop {
                let result = usage_store
                    .soft_delete_cleanup_batch(cutoff, 10)
                    .await
                    .unwrap();
                if result.has_remaining == Some(false) {
                    break;
                }
            }
            assert_postgres_usage_cleanup_authorities_empty(
                &store,
                &usage_store,
                &format!("concurrent write round {round}"),
            )
            .await;
        }

        store.drop_test_schema().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn postgres_cleanup_watermark_waits_for_inflight_usage_commit_for_three_rounds() {
        let Some(config) = test_config() else {
            eprintln!("跳过 PgSQL 集成测试：未设置 CLAUDE_POOL_TEST_POSTGRES_URL");
            return;
        };
        let store = Arc::new(PostgresStore::connect_test(&config).await.unwrap());
        clean(&store).await;
        let usage_store = PostgresUsageStore::new(store.clone());

        for round in 0..3 {
            let mut record = usage_record(
                &format!("cleanup-inflight-commit-round-{round}"),
                700 + round,
            );
            record.created_at = Utc::now().to_rfc3339();
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
            let cutoff = Utc::now();

            let mut writer_tx = store.pool().begin().await.unwrap();
            acquire_usage_writer_commit_guard(&mut writer_tx)
                .await
                .unwrap();
            assert!(
                upsert_usage_record_in_tx(&mut writer_tx, &record)
                    .await
                    .unwrap()
            );
            let mut rollups = UsageRollupBatchDelta::default();
            rollups.add_record(&record, 1);
            rollups.apply(&mut writer_tx).await.unwrap();

            let advancing_store = usage_store.clone();
            let mut advancing = tokio::spawn(async move {
                advancing_store
                    .advance_soft_delete_cleanup_watermark(cutoff)
                    .await
            });
            assert!(
                tokio::time::timeout(std::time::Duration::from_millis(50), &mut advancing)
                    .await
                    .is_err(),
                "round {round}: cleanup watermark advanced before an older usage transaction committed"
            );

            writer_tx.commit().await.unwrap();
            assert_eq!(
                advancing.await.unwrap().unwrap(),
                postgres_timestamp_precision(cutoff),
                "round {round}"
            );

            let result = usage_store
                .soft_delete_cleanup_batch(cutoff, 10)
                .await
                .unwrap();
            assert_eq!(result.processed_rows, 1, "round {round}");
            assert_eq!(result.has_remaining, Some(false), "round {round}");
            assert_postgres_usage_cleanup_authorities_empty(
                &store,
                &usage_store,
                &format!("inflight commit round {round}"),
            )
            .await;
        }

        store.drop_test_schema().await.unwrap();
    }

    #[tokio::test]
    async fn postgres_usage_cleanup_batches_return_contention_signal_while_writer_guard_is_held_for_three_rounds()
     {
        let Some(config) = test_config() else {
            eprintln!("跳过 PgSQL 集成测试：未设置 CLAUDE_POOL_TEST_POSTGRES_URL");
            return;
        };
        let store = Arc::new(PostgresStore::connect_test(&config).await.unwrap());
        clean(&store).await;
        let usage_store = PostgresUsageStore::new(store.clone());

        for round in 0..3 {
            let row_id = format!("cleanup-writer-guard-contention-round-{round}");
            let mut record = usage_record(&row_id, round);
            record.created_at = Utc::now().to_rfc3339();
            usage_store.record(record).await.unwrap();
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
            let soft_cutoff = Utc::now();

            let mut writer_tx = store.pool().begin().await.unwrap();
            acquire_usage_writer_commit_guard(&mut writer_tx)
                .await
                .unwrap();
            let started_at = std::time::Instant::now();
            let soft_contention = usage_store
                .soft_delete_cleanup_batch(soft_cutoff, 10)
                .await
                .unwrap();
            assert!(
                started_at.elapsed() < std::time::Duration::from_secs(1),
                "round {round}: soft cleanup contention must be bounded"
            );
            assert_eq!(soft_contention.processed_rows, 0, "round {round}");
            assert_eq!(soft_contention.has_remaining, Some(true), "round {round}");
            writer_tx.rollback().await.unwrap();

            let soft_recovered = usage_store
                .soft_delete_cleanup_batch(soft_cutoff, 10)
                .await
                .unwrap();
            assert_eq!(soft_recovered.processed_rows, 1, "round {round}");
            assert_eq!(soft_recovered.has_remaining, Some(false), "round {round}");

            let hard_cutoff = sqlx::query_scalar::<_, DateTime<Utc>>(
                "SELECT clock_timestamp() + INTERVAL '1 second'",
            )
            .fetch_one(store.pool())
            .await
            .unwrap();
            let mut writer_tx = store.pool().begin().await.unwrap();
            acquire_usage_writer_commit_guard(&mut writer_tx)
                .await
                .unwrap();
            let started_at = std::time::Instant::now();
            let hard_contention = usage_store
                .hard_delete_cleanup_batch(hard_cutoff, 10)
                .await
                .unwrap();
            assert!(
                started_at.elapsed() < std::time::Duration::from_secs(1),
                "round {round}: hard cleanup should use try-lock, got {:?}",
                started_at.elapsed()
            );
            assert_eq!(hard_contention.processed_rows, 0, "round {round}");
            assert_eq!(hard_contention.has_remaining, Some(true), "round {round}");
            writer_tx.rollback().await.unwrap();

            let hard_recovered = usage_store
                .hard_delete_cleanup_batch(hard_cutoff, 10)
                .await
                .unwrap();
            assert_eq!(hard_recovered.processed_rows, 1, "round {round}");
            assert_eq!(hard_recovered.has_remaining, Some(false), "round {round}");
        }

        store.drop_test_schema().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn postgres_cleanup_watermark_lock_wait_is_bounded_and_recovers() {
        let Some(config) = test_config() else {
            eprintln!("跳过 PgSQL 集成测试：未设置 CLAUDE_POOL_TEST_POSTGRES_URL");
            return;
        };
        let store = Arc::new(PostgresStore::connect_test(&config).await.unwrap());
        clean(&store).await;
        let usage_store = PostgresUsageStore::new(store.clone());
        let cutoff = Utc::now();

        let mut writer_tx = store.pool().begin().await.unwrap();
        acquire_usage_writer_commit_guard(&mut writer_tx)
            .await
            .unwrap();
        let started_at = std::time::Instant::now();
        let error = usage_store
            .advance_soft_delete_cleanup_watermark(cutoff)
            .await
            .unwrap_err();
        let elapsed = started_at.elapsed();
        assert!(
            error
                .chain()
                .any(|cause| cause.to_string().contains("lock timeout")),
            "expected a PostgreSQL lock timeout, got: {error:#}"
        );
        assert!(
            elapsed >= std::time::Duration::from_millis(150)
                && elapsed < std::time::Duration::from_secs(1),
            "watermark lock wait was not bounded near the 250ms contract: {elapsed:?}"
        );

        writer_tx.rollback().await.unwrap();
        assert_eq!(
            usage_store
                .advance_soft_delete_cleanup_watermark(cutoff)
                .await
                .unwrap(),
            postgres_timestamp_precision(cutoff)
        );
        store.drop_test_schema().await.unwrap();
    }

    #[tokio::test]
    async fn postgres_cleanup_prunes_high_cardinality_zero_rollups_for_three_rounds() {
        let Some(config) = test_config() else {
            eprintln!("跳过 PgSQL 集成测试：未设置 CLAUDE_POOL_TEST_POSTGRES_URL");
            return;
        };
        let store = Arc::new(PostgresStore::connect_test(&config).await.unwrap());
        let usage_store = PostgresUsageStore::new(store.clone());
        let base = DateTime::parse_from_rfc3339("2026-07-16T01:00:00Z")
            .unwrap()
            .with_timezone(&Utc);

        for round in 0..3 {
            clean(&store).await;
            let mut records = Vec::new();
            for index in 0..48 {
                let mut record = usage_record(
                    &format!("zero-rollup-old-round-{round}-record-{index}"),
                    10_000 + round * 100 + index,
                );
                record.created_at =
                    (base + chrono::Duration::milliseconds(index as i64)).to_rfc3339();
                record.conversation_id = Some(format!(
                    "zero-rollup-old-conversation-round-{round}-{index}"
                ));
                record.credential_id = Some((10_000 + round * 100 + index) as u64);
                record.credential_label = Some(format!("old-{round}-{index}@example.test"));
                record.duration_ms = (1_000 + index) as u64;
                records.push(record);
            }
            let new_id = format!("zero-rollup-new-round-{round}");
            let new_conversation = format!("zero-rollup-new-conversation-round-{round}");
            let new_credential = (90_000 + round) as u64;
            let new_cache_read = 20_000 + round;
            let new_duration = 222 + round as u64;
            let mut newer = usage_record(&new_id, new_cache_read);
            newer.created_at = (base + chrono::Duration::minutes(10)).to_rfc3339();
            newer.conversation_id = Some(new_conversation.clone());
            newer.credential_id = Some(new_credential);
            newer.credential_label = Some(format!("new-{round}@example.test"));
            newer.duration_ms = new_duration;
            records.push(newer);
            usage_store.record_batch(records).await.unwrap();

            let cutoff = base + chrono::Duration::minutes(5);
            let mut processed = 0;
            let mut batches = 0;
            loop {
                let result = usage_store
                    .soft_delete_cleanup_batch(cutoff, 7)
                    .await
                    .unwrap();
                processed += result.processed_rows;
                batches += 1;
                if result.has_remaining == Some(false) {
                    break;
                }
                assert!(batches < 20, "round {round}: cleanup did not converge");
            }
            assert_eq!(processed, 48, "round {round}");
            assert!(
                batches > 1,
                "round {round}: fixture must use multiple batches"
            );

            for table in [
                "usage_rollup_totals",
                "usage_rollup_time_buckets",
                "usage_cache_read_totals",
                "usage_cache_read_rollup_time_buckets",
                "usage_duration_rollup_time_buckets",
            ] {
                let query = format!("SELECT COUNT(*)::bigint FROM {table} WHERE requests <= 0");
                let zero_rows: i64 = sqlx::query_scalar(&query)
                    .fetch_one(store.pool())
                    .await
                    .unwrap();
                assert_eq!(zero_rows, 0, "round {round}: {table} retained zero rows");
            }

            let active_ids: Vec<String> = sqlx::query_scalar(
                "SELECT id FROM usage_records WHERE deleted_at IS NULL ORDER BY id",
            )
            .fetch_all(store.pool())
            .await
            .unwrap();
            assert_eq!(active_ids, vec![new_id], "round {round}");
            let conversation_requests: i64 = sqlx::query_scalar(
                r#"
                SELECT requests
                FROM usage_rollup_totals
                WHERE dimension = 'conversation' AND dimension_key = $1
                "#,
            )
            .bind(&new_conversation)
            .fetch_one(store.pool())
            .await
            .unwrap();
            assert_eq!(conversation_requests, 1, "round {round}");
            let conversation_rows: i64 = sqlx::query_scalar(
                "SELECT COUNT(*)::bigint FROM usage_rollup_totals WHERE dimension = 'conversation'",
            )
            .fetch_one(store.pool())
            .await
            .unwrap();
            assert_eq!(conversation_rows, 1, "round {round}");
            let cache_requests: i64 = sqlx::query_scalar(
                "SELECT requests FROM usage_cache_read_totals WHERE cache_read_input_tokens = $1",
            )
            .bind(new_cache_read)
            .fetch_one(store.pool())
            .await
            .unwrap();
            assert_eq!(cache_requests, 1, "round {round}");
            let duration_requests: i64 = sqlx::query_scalar(
                r#"
                SELECT requests
                FROM usage_duration_rollup_time_buckets
                WHERE bucket_start = date_trunc('hour', $1::timestamptz)
                  AND duration_ms = $2
                "#,
            )
            .bind(base)
            .bind(new_duration as i32)
            .fetch_one(store.pool())
            .await
            .unwrap();
            assert_eq!(duration_requests, 1, "round {round}");
            let global_bucket_requests: i64 = sqlx::query_scalar(
                r#"
                SELECT requests
                FROM usage_rollup_time_buckets
                WHERE bucket_start = date_trunc('hour', $1::timestamptz)
                  AND dimension = 'global'
                  AND dimension_key = 'all'
                "#,
            )
            .bind(base)
            .fetch_one(store.pool())
            .await
            .unwrap();
            assert_eq!(global_bucket_requests, 1, "round {round}");
        }

        store.drop_test_schema().await.unwrap();
    }

    #[test]
    fn usage_rollup_bucket_start_truncates_to_hour() {
        let created_at = DateTime::parse_from_rfc3339("2026-06-11T01:23:45.678Z")
            .unwrap()
            .with_timezone(&Utc);
        let bucket_start = usage_rollup_bucket_start(created_at);
        let expected = DateTime::parse_from_rfc3339("2026-06-11T01:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        assert_eq!(bucket_start, expected);
    }

    #[tokio::test]
    async fn postgres_usage_lifecycle_fence_requires_offline_maintenance() {
        let Some(config) = test_config() else {
            eprintln!("跳过 PgSQL 集成测试：未设置 CLAUDE_POOL_TEST_POSTGRES_URL");
            return;
        };

        let service_a = PostgresUsageLifecycleGuard::acquire_service(&config)
            .await
            .unwrap();
        let service_b = PostgresUsageLifecycleGuard::acquire_service(&config)
            .await
            .unwrap();
        let maintenance_error = PostgresUsageLifecycleGuard::acquire_offline_maintenance(&config)
            .await
            .err()
            .expect("online services must reject offline usage maintenance");
        assert!(
            maintenance_error
                .to_string()
                .contains("every gateway instance to be stopped")
        );

        service_a.release().await.unwrap();
        service_b.release().await.unwrap();
        let maintenance = PostgresUsageLifecycleGuard::acquire_offline_maintenance(&config)
            .await
            .unwrap();
        let service_error = PostgresUsageLifecycleGuard::acquire_service(&config)
            .await
            .err()
            .expect("offline maintenance must reject service startup");
        assert!(
            service_error
                .to_string()
                .contains("cannot start while offline usage maintenance")
        );

        maintenance.release().await.unwrap();
        PostgresUsageLifecycleGuard::acquire_service(&config)
            .await
            .unwrap()
            .release()
            .await
            .unwrap();
    }

    #[test]
    fn usage_legacy_cost_backfill_is_explicit_maintenance_sql() {
        for expected in [
            "UPDATE usage_records",
            "UPDATE usage_rollup_totals",
            "UPDATE usage_rollup_time_buckets",
        ] {
            assert!(
                USAGE_LEGACY_COST_FIELD_BACKFILL_SQL.contains(expected),
                "legacy cost backfill maintenance SQL should contain expected statement: {expected}"
            );
        }
    }

    #[tokio::test]
    async fn postgres_repeated_startup_migration_preserves_unchanged_inline_marker_time() {
        let Some(config) = test_config() else {
            eprintln!("跳过 PgSQL 集成测试：未设置 CLAUDE_POOL_TEST_POSTGRES_URL");
            return;
        };

        let store = PostgresStore::connect_test(&config).await.unwrap();
        let initial: (String, DateTime<Utc>) = sqlx::query_as(
            "SELECT checksum, applied_at FROM schema_migrations WHERE version = 'inline-schema'",
        )
        .fetch_one(store.pool())
        .await
        .unwrap();

        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        store.migrate_with_options(false).await.unwrap();
        let repeated: (String, DateTime<Utc>) = sqlx::query_as(
            "SELECT checksum, applied_at FROM schema_migrations WHERE version = 'inline-schema'",
        )
        .fetch_one(store.pool())
        .await
        .unwrap();
        assert_eq!(repeated, initial);

        sqlx::query(
            r#"
            UPDATE schema_migrations
            SET checksum = 'fixture-stale-inline-checksum',
                applied_at = now() - interval '1 day'
            WHERE version = 'inline-schema'
            "#,
        )
        .execute(store.pool())
        .await
        .unwrap();
        let stale_applied_at: DateTime<Utc> = sqlx::query_scalar(
            "SELECT applied_at FROM schema_migrations WHERE version = 'inline-schema'",
        )
        .fetch_one(store.pool())
        .await
        .unwrap();

        store.migrate_with_options(false).await.unwrap();
        let repaired: (String, DateTime<Utc>) = sqlx::query_as(
            "SELECT checksum, applied_at FROM schema_migrations WHERE version = 'inline-schema'",
        )
        .fetch_one(store.pool())
        .await
        .unwrap();
        assert_eq!(repaired.0, sha256_hex(SCHEMA_SQL));
        assert!(repaired.1 > stale_applied_at);

        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        store.migrate_with_options(false).await.unwrap();
        let final_marker: (String, DateTime<Utc>) = sqlx::query_as(
            "SELECT checksum, applied_at FROM schema_migrations WHERE version = 'inline-schema'",
        )
        .fetch_one(store.pool())
        .await
        .unwrap();
        assert_eq!(final_marker, repaired);

        store.drop_test_schema().await.unwrap();
    }

    #[test]
    fn legacy_usage_record_cost_compatibility_falls_back_to_estimated_cost() {
        let mut record = usage_record("legacy-cost", 10);
        record.estimated_cost_usd = 0.42;
        record.original_cost_usd = 0.0;

        apply_usage_record_legacy_cost_compatibility(&mut record);

        assert_eq!(record.original_cost_usd, 0.42);
    }

    #[tokio::test]
    async fn postgres_usage_rollup_writes_hour_buckets() {
        let Some(config) = test_config() else {
            eprintln!("跳过 PgSQL 集成测试：未设置 CLAUDE_POOL_TEST_POSTGRES_URL");
            return;
        };

        let store = PostgresStore::connect_test(&config).await.unwrap();
        clean(&store).await;
        let usage_store = PostgresUsageStore::new(Arc::new(store.clone()));

        let mut first = usage_record("hour-bucket-1", 10);
        first.created_at = "2026-06-11T01:10:35Z".to_string();
        let mut second = usage_record("hour-bucket-2", 20);
        second.created_at = "2026-06-11T01:59:59Z".to_string();
        usage_store.record(first).await.unwrap();
        usage_store.record(second).await.unwrap();

        let row = sqlx::query(
            r#"
            SELECT COUNT(*)::bigint AS rows,
                   MIN(bucket_start) AS bucket_start,
                   SUM(requests)::bigint AS requests
            FROM usage_rollup_time_buckets
            WHERE dimension = 'global' AND dimension_key = 'all'
            "#,
        )
        .fetch_one(store.pool())
        .await
        .unwrap();
        let rows: i64 = row.try_get("rows").unwrap();
        let bucket_start: DateTime<Utc> = row.try_get("bucket_start").unwrap();
        let requests: i64 = row.try_get("requests").unwrap();
        assert_eq!(rows, 1);
        assert_eq!(
            bucket_start,
            DateTime::parse_from_rfc3339("2026-06-11T01:00:00Z")
                .unwrap()
                .with_timezone(&Utc)
        );
        assert_eq!(requests, 2);

        let cache_bucket_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(DISTINCT bucket_start)::bigint FROM usage_cache_read_rollup_time_buckets",
        )
        .fetch_one(store.pool())
        .await
        .unwrap();
        assert_eq!(cache_bucket_count, 1);

        store.drop_test_schema().await.unwrap();
    }

    #[tokio::test]
    async fn postgres_usage_concurrent_writers_keep_rollup_lock_order_stable() {
        let Some(mut config) = test_config() else {
            eprintln!("跳过 PgSQL 集成测试：未设置 CLAUDE_POOL_TEST_POSTGRES_URL");
            return;
        };
        config.postgres.max_connections = 4;

        let store = Arc::new(PostgresStore::connect_test(&config).await.unwrap());
        clean(&store).await;
        let left_store = PostgresUsageStore::new(store.clone());
        let right_store = PostgresUsageStore::new(store.clone());

        for round in 0..3 {
            let ids = vec![format!("missing-id-guard-{round}")];
            let mut holder = store.pool().begin().await.unwrap();
            acquire_usage_writer_commit_guard(&mut holder)
                .await
                .unwrap();
            acquire_usage_record_commit_guards(&mut holder, &ids)
                .await
                .unwrap();

            let waiting_store = store.clone();
            let waiting_ids = ids.clone();
            let waiter = tokio::spawn(async move {
                let mut tx = waiting_store.pool().begin().await?;
                acquire_usage_writer_commit_guard(&mut tx).await?;
                acquire_usage_record_commit_guards(&mut tx, &waiting_ids).await?;
                tx.commit().await?;
                Ok::<(), anyhow::Error>(())
            });
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            assert!(
                !waiter.is_finished(),
                "round {round}: a second writer crossed the missing-ID advisory guard"
            );
            holder.commit().await.unwrap();
            tokio::time::timeout(std::time::Duration::from_secs(2), waiter)
                .await
                .expect("missing-ID waiter must recover after commit")
                .expect("missing-ID waiter task")
                .expect("missing-ID waiter transaction");
        }

        for round in 0..64 {
            let mut left = usage_record(&format!("concurrent-left-{round}"), round);
            left.conversation_id = Some(format!("left-session-{round}"));
            let mut right = usage_record(&format!("concurrent-right-{round}"), round + 1);
            right.conversation_id = Some(format!("right-session-{round}"));
            let gate = Arc::new(tokio::sync::Barrier::new(2));
            let left_gate = gate.clone();
            let right_gate = gate.clone();

            let (left_result, right_result) = tokio::join!(
                async {
                    left_gate.wait().await;
                    left_store.record_batch(vec![left]).await
                },
                async {
                    right_gate.wait().await;
                    right_store.record_batch(vec![right]).await
                },
            );
            assert!(
                left_result.is_ok(),
                "round {round}: left usage writer failed: {left_result:?}"
            );
            assert!(
                right_result.is_ok(),
                "round {round}: right usage writer failed: {right_result:?}"
            );
        }

        for round in 0..32 {
            let left_records = vec![
                usage_record("concurrent-shared-a", round),
                usage_record("concurrent-shared-b", round + 1),
            ];
            let right_records = vec![
                usage_record("concurrent-shared-b", round + 2),
                usage_record("concurrent-shared-a", round + 3),
            ];
            let gate = Arc::new(tokio::sync::Barrier::new(2));
            let left_gate = gate.clone();
            let right_gate = gate.clone();

            let (left_result, right_result) = tokio::join!(
                async {
                    left_gate.wait().await;
                    left_store.record_batch(left_records).await
                },
                async {
                    right_gate.wait().await;
                    right_store.record_batch(right_records).await
                },
            );
            assert!(
                left_result.is_ok(),
                "shared round {round}: left usage writer failed: {left_result:?}"
            );
            assert!(
                right_result.is_ok(),
                "shared round {round}: right usage writer failed: {right_result:?}"
            );
        }

        let requests: i64 = sqlx::query_scalar(
            "SELECT requests FROM usage_rollup_totals WHERE dimension = 'global' AND dimension_key = 'all'",
        )
        .fetch_one(store.pool())
        .await
        .unwrap();
        assert_eq!(requests, 130);

        store.drop_test_schema().await.unwrap();
    }

    #[tokio::test]
    async fn postgres_dashboard_duration_p95_uses_weighted_histogram_and_negative_deltas() {
        let Some(config) = test_config() else {
            eprintln!("跳过 PgSQL 集成测试：未设置 CLAUDE_POOL_TEST_POSTGRES_URL");
            return;
        };
        let store = Arc::new(PostgresStore::connect_test(&config).await.unwrap());
        clean(&store).await;
        let usage_store = PostgresUsageStore::new(store.clone());
        let base = fixed_utc("2026-07-15T10:00:00Z");
        let specs = [dashboard_test_window(
            "fixed",
            base,
            base + chrono::Duration::hours(2),
        )];

        let records = (1..=100)
            .map(|duration_ms| {
                let mut record = usage_record(&format!("duration-p95-{duration_ms}"), 0);
                record.created_at = (base
                    + chrono::Duration::hours(if duration_ms % 2 == 0 { 1 } else { 0 })
                    + chrono::Duration::seconds(duration_ms as i64))
                .to_rfc3339();
                record.duration_ms = duration_ms;
                record.response_latency_ms = Some(duration_ms);
                record
            })
            .collect::<Vec<_>>();
        usage_store.record_batch(records).await.unwrap();

        let windows = usage_store.dashboard_windows(&specs, 0).await.unwrap();
        assert_eq!(windows[0].summary.total_requests, 100);
        assert_eq!(windows[0].summary.p95_duration_ms, 95);
        assert!((windows[0].summary.average_duration_ms - 50.5).abs() < f64::EPSILON);

        let mut replacement = usage_record("duration-p95-100", 0);
        replacement.created_at =
            (base + chrono::Duration::hours(1) + chrono::Duration::seconds(1)).to_rfc3339();
        replacement.duration_ms = 1;
        replacement.response_latency_ms = Some(1);
        usage_store.record(replacement).await.unwrap();
        let windows = usage_store.dashboard_windows(&specs, 0).await.unwrap();
        assert_eq!(windows[0].summary.total_requests, 100);
        assert_eq!(windows[0].summary.p95_duration_ms, 94);

        clean(&store).await;
        let weighted = (0..100)
            .map(|index| {
                let mut record = usage_record(&format!("duration-weighted-{index}"), 0);
                record.created_at = (base
                    + chrono::Duration::hours(if index < 95 { 0 } else { 1 })
                    + chrono::Duration::seconds(index as i64))
                .to_rfc3339();
                record.duration_ms = if index < 95 { 10 } else { 1_000 };
                record.response_latency_ms = Some(record.duration_ms);
                record
            })
            .collect::<Vec<_>>();
        usage_store.record_batch(weighted).await.unwrap();
        let windows = usage_store.dashboard_windows(&specs, 0).await.unwrap();
        assert_eq!(windows[0].summary.total_requests, 100);
        assert_eq!(windows[0].summary.p95_duration_ms, 10);

        clean(&store).await;
        let weighted = (0..100)
            .map(|index| {
                let mut record = usage_record(&format!("duration-weighted-tail-{index}"), 0);
                record.created_at = (base
                    + chrono::Duration::hours(if index < 94 { 0 } else { 1 })
                    + chrono::Duration::seconds(index as i64))
                .to_rfc3339();
                record.duration_ms = if index < 94 { 10 } else { 1_000 };
                record.response_latency_ms = Some(record.duration_ms);
                record
            })
            .collect::<Vec<_>>();
        usage_store.record_batch(weighted).await.unwrap();
        let windows = usage_store.dashboard_windows(&specs, 0).await.unwrap();
        assert_eq!(windows[0].summary.total_requests, 100);
        assert_eq!(windows[0].summary.p95_duration_ms, 1_000);

        store.drop_test_schema().await.unwrap();
    }

    #[tokio::test]
    async fn postgres_dashboard_read_transaction_is_bounded_and_read_only() {
        let Some(config) = test_config() else {
            eprintln!("跳过 PgSQL 集成测试：未设置 CLAUDE_POOL_TEST_POSTGRES_URL");
            return;
        };
        let store = PostgresStore::connect_test(&config).await.unwrap();

        let mut tx = store.pool().begin().await.unwrap();
        configure_usage_dashboard_read_transaction(&mut tx)
            .await
            .unwrap();

        let statement_timeout: String = sqlx::query_scalar("SHOW statement_timeout")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        let lock_timeout: String = sqlx::query_scalar("SHOW lock_timeout")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        let read_only: String = sqlx::query_scalar("SHOW transaction_read_only")
            .fetch_one(&mut *tx)
            .await
            .unwrap();

        assert!(
            matches!(statement_timeout.as_str(), "115s" | "115000ms" | "1min 55s"),
            "unexpected dashboard statement_timeout: {statement_timeout}"
        );
        assert_eq!(lock_timeout, "250ms");
        assert_eq!(read_only, "on");

        tx.commit().await.unwrap();
        store.drop_test_schema().await.unwrap();
    }

    #[tokio::test]
    async fn postgres_dashboard_uses_exact_utc_boundary_population_for_every_window_metric() {
        let Some(config) = test_config() else {
            eprintln!("跳过 PgSQL 集成测试：未设置 CLAUDE_POOL_TEST_POSTGRES_URL");
            return;
        };
        let store = Arc::new(PostgresStore::connect_test(&config).await.unwrap());
        clean(&store).await;
        let usage_store = PostgresUsageStore::new(store.clone());
        let base = fixed_utc("2026-07-15T10:00:00Z");

        let mut before = external_usage_record("dashboard-before", 0.010, 0.006, 0.008);
        before.created_at = (base + chrono::Duration::minutes(10)).to_rfc3339();

        let mut at_from = external_usage_record("dashboard-at-from", 0.010, 0.006, 0.008);
        at_from.created_at = (base + chrono::Duration::minutes(15)).to_rfc3339();

        let mut first_boundary = usage_record("dashboard-first-boundary", 2_000);
        first_boundary.created_at = (base + chrono::Duration::minutes(30)).to_rfc3339();
        first_boundary.duration_ms = 30;

        let mut before_full_hour = usage_record("dashboard-before-full-hour", 0);
        before_full_hour.created_at =
            (base + chrono::Duration::minutes(59) + chrono::Duration::seconds(59)).to_rfc3339();
        before_full_hour.status = UsageRecordStatus::Error;
        before_full_hour.usage_source = UsageSource::RequestEstimate;
        before_full_hour.duration_ms = 40;

        let mut full_hour_start = usage_record("dashboard-full-hour-start", 2_000);
        full_hour_start.created_at = (base + chrono::Duration::hours(1)).to_rfc3339();
        full_hour_start.duration_ms = 50;

        let mut full_hour_external =
            external_usage_record("dashboard-full-hour-external", 0.010, 0.006, 0.008);
        full_hour_external.created_at =
            (base + chrono::Duration::hours(1) + chrono::Duration::minutes(30)).to_rfc3339();

        let mut tail_legacy = usage_record("dashboard-tail-legacy", 2_000);
        tail_legacy.created_at =
            (base + chrono::Duration::hours(2) + chrono::Duration::minutes(30)).to_rfc3339();
        tail_legacy.status = UsageRecordStatus::StreamError;
        tail_legacy.usage_source = UsageSource::ContextEstimate;
        tail_legacy.estimated_cost_usd = 0.123;
        tail_legacy.original_cost_usd = 0.0;
        tail_legacy.duration_ms = 60;

        let mut at_to = external_usage_record("dashboard-at-to", 1.0, 0.5, 0.75);
        at_to.created_at =
            (base + chrono::Duration::hours(2) + chrono::Duration::minutes(45)).to_rfc3339();

        usage_store
            .record_batch(vec![
                before,
                at_from,
                first_boundary,
                before_full_hour,
                full_hour_start,
                full_hour_external,
                tail_legacy,
                at_to,
            ])
            .await
            .unwrap();

        let specs = vec![
            dashboard_test_window(
                "same-hour",
                base + chrono::Duration::minutes(15),
                base + chrono::Duration::minutes(45),
            ),
            dashboard_test_window(
                "cross-hour",
                base + chrono::Duration::minutes(15),
                base + chrono::Duration::hours(2) + chrono::Duration::minutes(45),
            ),
            dashboard_test_window(
                "exact-hour",
                base + chrono::Duration::hours(1),
                base + chrono::Duration::hours(2),
            ),
            dashboard_test_window(
                "half-hour",
                base + chrono::Duration::minutes(30),
                base + chrono::Duration::hours(1) + chrono::Duration::minutes(30),
            ),
        ];

        let windows = usage_store.dashboard_windows(&specs, 1_000).await.unwrap();
        let by_key = windows
            .iter()
            .map(|window| (window.key.as_str(), window))
            .collect::<HashMap<_, _>>();
        assert_eq!(by_key["same-hour"].summary.total_requests, 2);
        assert_eq!(by_key["same-hour"].summary.high_cache_requests, 2);
        assert_eq!(by_key["same-hour"].summary.p95_duration_ms, 50);
        assert_eq!(by_key["cross-hour"].summary.total_requests, 6);
        assert_eq!(by_key["cross-hour"].summary.success_requests, 4);
        assert_eq!(by_key["cross-hour"].summary.error_requests, 2);
        assert_eq!(by_key["cross-hour"].summary.high_cache_requests, 5);
        assert_eq!(by_key["cross-hour"].summary.p95_duration_ms, 60);
        assert!((by_key["cross-hour"].summary.total_estimated_cost_usd - 0.142).abs() < 1e-12);
        assert!(
            (by_key["cross-hour"].summary.total_original_cost_usd - 0.146).abs() < 1e-12,
            "the boundary detail segment must preserve the legacy hourly original-cost fallback"
        );
        assert_eq!(by_key["exact-hour"].summary.total_requests, 2);
        assert_eq!(by_key["exact-hour"].summary.high_cache_requests, 2);
        assert_eq!(by_key["half-hour"].summary.total_requests, 3);

        let series = usage_store.dashboard_series(&specs).await.unwrap();
        let series_by_key = series
            .iter()
            .map(|point| (point.key.as_str(), point))
            .collect::<HashMap<_, _>>();
        assert_eq!(series_by_key["same-hour"].requests, 2);
        assert_eq!(series_by_key["cross-hour"].requests, 6);
        assert_eq!(series_by_key["exact-hour"].requests, 2);
        assert_eq!(series_by_key["half-hour"].requests, 3);

        let top_credentials = usage_store
            .dashboard_top_aggregates_for_window(&[specs[1].clone()], DashboardTopGroup::Credential)
            .await
            .unwrap();
        assert_eq!(top_credentials.items[0].key, "7");

        let status = usage_store
            .dashboard_breakdown(&specs, DashboardBreakdownColumn::Status)
            .await
            .unwrap();
        let cross_status = &status["cross-hour"];
        assert_eq!(
            cross_status.iter().map(|item| item.requests).sum::<usize>(),
            6
        );
        assert!(
            cross_status
                .iter()
                .all(|item| (item.ratio - item.requests as f64 / 6.0).abs() < f64::EPSILON)
        );

        let sources = usage_store
            .dashboard_breakdown(&specs, DashboardBreakdownColumn::UsageSource)
            .await
            .unwrap();
        let cross_sources = &sources["cross-hour"];
        assert_eq!(
            cross_sources
                .iter()
                .map(|item| item.requests)
                .sum::<usize>(),
            6
        );
        assert_eq!(
            cross_sources
                .iter()
                .find(|item| item.key == "upstream_metadata")
                .map(|item| item.requests),
            Some(2)
        );

        let billing = usage_store
            .dashboard_account_billing_by_pool(&specs)
            .await
            .unwrap();
        let cross_billing = &billing["cross-hour"];
        assert_eq!(cross_billing.len(), 1);
        assert_eq!(cross_billing[0].pool_id, 42);
        assert_eq!(cross_billing[0].requests, 2);
        assert_eq!(cross_billing[0].priced_requests, 2);
        assert_eq!(cross_billing[0].cost_floor_applied_requests, 2);
        assert!((cross_billing[0].raw_cost_usd - 0.020).abs() < 1e-12);
        assert!((cross_billing[0].shaped_cost_usd - 0.012).abs() < 1e-12);
        assert!((cross_billing[0].uplifted_cost_usd - 0.016).abs() < 1e-12);
        assert!((cross_billing[0].profit_usd + 0.004).abs() < 1e-12);
        assert_eq!(
            by_key["cross-hour"].summary.account_billing.requests,
            cross_billing[0].requests
        );

        let (_, half_hour_offset) = usage_dashboard_timezone(Some("UTC+05:30"));
        let timezone_windows =
            usage_dashboard_windows(fixed_utc("2026-07-16T00:20:00Z"), half_hour_offset);
        assert_eq!(
            timezone_windows
                .iter()
                .find(|window| window.key == "today")
                .unwrap()
                .from,
            fixed_utc("2026-07-15T18:30:00Z")
        );

        let mut moved = usage_record("dashboard-first-boundary", 2_000);
        moved.created_at = (base - chrono::Duration::hours(1)).to_rfc3339();
        moved.duration_ms = 30;
        usage_store.record(moved).await.unwrap();
        let windows = usage_store.dashboard_windows(&specs, 1_000).await.unwrap();
        assert_eq!(
            windows
                .iter()
                .find(|window| window.key == "cross-hour")
                .unwrap()
                .summary
                .total_requests,
            5,
            "same-ID replacement must subtract the old boundary population"
        );

        let cleanup_cutoff = base + chrono::Duration::hours(1) + chrono::Duration::minutes(1);
        loop {
            let result = usage_store
                .soft_delete_cleanup_batch(cleanup_cutoff, 100)
                .await
                .unwrap();
            if result.has_remaining == Some(false) || result.processed_rows == 0 {
                break;
            }
        }
        let windows = usage_store.dashboard_windows(&specs, 1_000).await.unwrap();
        let by_key = windows
            .iter()
            .map(|window| (window.key.as_str(), window))
            .collect::<HashMap<_, _>>();
        assert_eq!(by_key["cross-hour"].summary.total_requests, 2);
        assert_eq!(by_key["exact-hour"].summary.total_requests, 1);

        store.drop_test_schema().await.unwrap();
    }

    #[tokio::test]
    async fn postgres_dashboard_applies_legacy_cost_fallback_after_utc_hour_regrouping() {
        let Some(config) = test_config() else {
            eprintln!("跳过 PgSQL 集成测试：未设置 CLAUDE_POOL_TEST_POSTGRES_URL");
            return;
        };
        let store = Arc::new(PostgresStore::connect_test(&config).await.unwrap());
        clean(&store).await;
        let usage_store = PostgresUsageStore::new(store.clone());
        let base = fixed_utc("2026-07-15T10:00:00Z");

        for (offset_minutes, estimated, original) in
            [(10, 1.0_f64, 0.0_f64), (40, 2.0_f64, 4.0_f64)]
        {
            sqlx::query(
                r#"
                INSERT INTO usage_rollup_time_buckets (
                    bucket_start, dimension, dimension_key, requests,
                    total_estimated_cost_usd, total_original_cost_usd
                )
                VALUES ($1, 'global', 'all', 1, $2, $3)
                "#,
            )
            .bind(base + chrono::Duration::minutes(offset_minutes))
            .bind(estimated)
            .bind(original)
            .execute(store.pool())
            .await
            .unwrap();
        }
        for (offset_minutes, raw, shaped, uplifted, profit, reported) in [
            (10, 0.5_f64, 0.0_f64, 0.0_f64, 0.0_f64, 1.0_f64),
            (40, 1.0_f64, 4.0_f64, 6.0_f64, 5.0_f64, 2.0_f64),
        ] {
            sqlx::query(
                r#"
                INSERT INTO usage_rollup_time_buckets (
                    bucket_start, dimension, dimension_key, dimension_label,
                    requests, account_requests, account_priced_requests,
                    account_raw_cost_usd, account_shaped_cost_usd,
                    account_uplifted_cost_usd, account_profit_usd,
                    account_reported_cost_usd, account_billable_cost_usd
                )
                VALUES ($1, 'account', '42', 'legacy-pool',
                        1, 1, 1, $2, $3, $4, $5, $6, $4)
                "#,
            )
            .bind(base + chrono::Duration::minutes(offset_minutes))
            .bind(raw)
            .bind(shaped)
            .bind(uplifted)
            .bind(profit)
            .bind(reported)
            .execute(store.pool())
            .await
            .unwrap();
        }

        let specs = [dashboard_test_window(
            "fixed",
            base,
            base + chrono::Duration::hours(1),
        )];
        let windows = usage_store.dashboard_windows(&specs, 0).await.unwrap();
        assert_eq!(windows[0].summary.total_requests, 2);
        assert!((windows[0].summary.total_estimated_cost_usd - 3.0).abs() < 1e-12);
        assert_eq!(
            windows[0].summary.total_original_cost_usd, 4.0,
            "fallback must be evaluated after old sub-hour buckets are regrouped"
        );

        let billing = usage_store
            .dashboard_account_billing_by_pool(&specs)
            .await
            .unwrap();
        let pool = &billing["fixed"][0];
        assert_eq!(pool.requests, 2);
        assert_eq!(pool.raw_cost_usd, 1.5);
        assert_eq!(pool.shaped_cost_usd, 4.0);
        assert_eq!(pool.uplifted_cost_usd, 6.0);
        assert_eq!(pool.profit_usd, 5.0);

        store.drop_test_schema().await.unwrap();
    }

    #[tokio::test]
    async fn postgres_duration_write_and_dashboard_histogram_saturate_without_signed_wrap() {
        let Some(config) = test_config() else {
            eprintln!("跳过 PgSQL 集成测试：未设置 CLAUDE_POOL_TEST_POSTGRES_URL");
            return;
        };
        let store = Arc::new(PostgresStore::connect_test(&config).await.unwrap());
        clean(&store).await;
        let usage_store = PostgresUsageStore::new(store.clone());
        let base = fixed_utc("2026-07-15T10:00:00Z");
        let mut record = usage_record("duration-u64-max", 0);
        record.created_at = (base + chrono::Duration::minutes(1)).to_rfc3339();
        record.duration_ms = u64::MAX;
        record.response_latency_ms = Some(u64::MAX);
        usage_store.record(record).await.unwrap();

        let stored_duration: i64 =
            sqlx::query_scalar("SELECT duration_ms FROM usage_records WHERE id = $1")
                .bind("duration-u64-max")
                .fetch_one(store.pool())
                .await
                .unwrap();
        assert_eq!(stored_duration, i64::MAX);

        let specs = [dashboard_test_window(
            "fixed",
            base,
            base + chrono::Duration::hours(1),
        )];
        let windows = usage_store.dashboard_windows(&specs, 0).await.unwrap();
        assert_eq!(windows[0].summary.total_requests, 1);
        assert_eq!(windows[0].summary.p95_duration_ms, i32::MAX as u64);
        assert!(windows[0].summary.average_duration_ms > i64::MAX as f64 * 0.99);

        store.drop_test_schema().await.unwrap();
    }

    fn external_usage_snapshot(
        input_tokens: i32,
        output_tokens: i32,
        cache_read_input_tokens: i32,
        cache_creation_input_tokens: i32,
    ) -> AccountUsageSnapshot {
        AccountUsageSnapshot {
            total_input_tokens: input_tokens
                .saturating_add(cache_read_input_tokens)
                .saturating_add(cache_creation_input_tokens),
            input_tokens,
            billable_input_tokens: input_tokens.saturating_add(cache_creation_input_tokens),
            output_tokens,
            cache_read_input_tokens,
            cache_creation_input_tokens,
            cache_creation_5m_input_tokens: cache_creation_input_tokens,
            cache_creation_1h_input_tokens: 0,
        }
    }

    fn external_usage_record(
        id: &str,
        raw_cost_usd: f64,
        shaped_cost_usd: f64,
        uplifted_cost_usd: f64,
    ) -> UsageRecord {
        let raw_usage = external_usage_snapshot(10_000, 100, 0, 2_000);
        let shaped_usage = if shaped_cost_usd < raw_cost_usd {
            external_usage_snapshot(200, 100, 9_800, 2_000)
        } else {
            external_usage_snapshot(12_000, 100, 0, 0)
        };
        let reported_usage = if uplifted_cost_usd >= shaped_cost_usd {
            external_usage_snapshot(250, 100, 12_250, 2_000)
        } else {
            shaped_usage
        };
        let profit_usd = uplifted_cost_usd - raw_cost_usd;
        UsageRecord {
            route_id: None,
            config_generation: None,
            platform: crate::common::contracts::platform::Platform::Claude,
            account_cost_usd: 0.0,
            id: id.to_string(),
            created_at: Utc::now().to_rfc3339(),
            endpoint: "/claude/cc/v1/messages".to_string(),
            stream: id.ends_with('0'),
            model: "claude-sonnet-4-5".to_string(),
            requested_max_tokens: None,
            downstream_stop_reason: None,
            upstream_model: Some("claude-sonnet-4-5".to_string()),
            external_outbound_model: Some("claude-sonnet-4-5".to_string()),
            upstream_response_model: None,
            model_resolution_source: Some("exact".to_string()),
            model_resolution_note: None,
            conversation_id: Some(format!("external-session-{}", id)),
            request_api_key_id: Some("request-key-external".to_string()),
            credential_id: None,
            credential_label: None,
            status: UsageRecordStatus::Success,
            usage_source: UsageSource::UpstreamMetadata,
            raw_usage: Some(raw_usage),
            raw_upstream_usage: None,
            total_input_tokens: reported_usage.total_input_tokens,
            compat_input_tokens: reported_usage.input_tokens,
            billable_input_tokens: reported_usage.billable_input_tokens,
            output_tokens: reported_usage.output_tokens,
            cache_read_input_tokens: reported_usage.cache_read_input_tokens,
            cache_creation_input_tokens: reported_usage.cache_creation_input_tokens,
            cache_creation_5m_input_tokens: reported_usage.cache_creation_5m_input_tokens,
            cache_creation_1h_input_tokens: reported_usage.cache_creation_1h_input_tokens,
            estimated_cost_usd: uplifted_cost_usd,
            original_cost_usd: raw_cost_usd,

            pricing_available: true,
            pricing_model: Some("claude-sonnet-4-5".to_string()),
            duration_ms: 50,
            first_token_latency_ms: None,
            response_latency_ms: Some(50),
            latency_trace: None,
            simulated: false,

            route_kind: Some(UsageRouteKind::Account),
            route_subtype: Some(UsageRouteSubtype::Account),

            account_id: Some(42),
            account_name: Some("backup-a".to_string()),
            external_attempts: Vec::new(),
            usage_projection_applied: Some(true),
            account_billing: Some(AccountBilling {
                raw_cost_present: true,
                reported_cost_present: true,
                raw_cost_usage_present: true,
                request_input_tokens: None,
                upstream_response_model: None,
                raw_upstream_usage: None,
                raw_cost_usage: raw_usage,
                raw_usage,
                shaped_usage,
                reported_usage,
                usage_projection_applied: true,
                raw_cost_usd,
                shaped_cost_usd,
                uplifted_cost_usd,
                profit_usd,
                reported_cost_usd: uplifted_cost_usd,
                billable_cost_usd: uplifted_cost_usd,
                cost_floor_delta_usd: (raw_cost_usd - uplifted_cost_usd).max(0.0),
                cost_floor_applied: uplifted_cost_usd < raw_cost_usd,
                pricing_available: true,
                pricing_model: Some("claude-sonnet-4-5".to_string()),
                raw_usage_source: Default::default(),
                usage_projection_mode: "current_path_policy".to_string(),
                stream_response_mode: None,
                usage_estimated: false,
                usage_estimate_reason: None,
                usage_candidate_path: None,
                body_usage_projection_applied: true,
            }),

            error_type: None,
            error_message: None,
            error_detail: None,
            error_status_code: None,
            error_source: None,
            error_id: None,
            error_metadata: None,
            raw_upstream_error: None,
            public_error_status_code: None,
            public_error_type: None,
            public_error_message: None,
            payload_breakdown: None,
            payload_guard_report: None,
        }
    }

    #[tokio::test]
    async fn postgres_account_list_and_get_preserve_body_modes() {
        let Some(config) = test_config() else {
            eprintln!("跳过 PgSQL 集成测试：未设置 CLAUDE_POOL_TEST_POSTGRES_URL");
            return;
        };

        let store = PostgresStore::connect_test(&config).await.unwrap();
        clean(&store).await;

        let created = store
            .create_account(CreateAccountRequest {
                platform: crate::common::contracts::platform::Platform::Claude,
                tags: Vec::new(),
                proxy_url: None,
                cost_multiplier: 1.0,
                overrides: Default::default(),
                name: "raw-pool".to_string(),
                base_url: "https://example.com".to_string(),
                api_key: "sk-test".to_string(),
                auth_type: AccountAuthType::Bearer,
                header_profile: AccountHeaderProfile::Generic,
                append_beta_query: false,
                header_overrides: HashMap::new(),
                wire_profile: AccountWireProfile::Default,
                tls_profile: AccountTlsProfile::Default,
                enabled: true,
                priority: 1,
                max_concurrent_requests: 2,
                raw_usage_source: Default::default(),
                usage_projection_mode: UsageProjectionMode::PassThrough,
                stream_response_mode: Some(StreamResponseMode::EventPassthrough),
                auto_disable_policy: AutoDisablePolicy::Inherit,
                pre_output_stream_retry_mode: StreamRetryMode::Enabled,
                model_mapping_mode: ModelMappingMode::PassthroughMapping,
                model_mapping_require_match: false,
                model_mapping_rules: vec![ModelMappingRule {
                    enabled: true,
                    source: "client-model".to_string(),
                    target: "mapped-model".to_string(),
                    kind: Default::default(),
                    note: None,
                }],
                model_filter_mode: Default::default(),
                supported_models: Vec::new(),
                route_mode: RouteRuleMode::AllowList,
                route_rules: vec!["/Claude/CC".to_string(), "/claude/ha".to_string()],
                notes: None,
            })
            .await
            .unwrap();

        assert_eq!(
            created.stream_response_mode,
            Some(StreamResponseMode::EventPassthrough)
        );
        assert_eq!(
            created.pre_output_stream_retry_mode,
            StreamRetryMode::Enabled
        );
        assert_eq!(created.route_mode, RouteRuleMode::AllowList);
        assert_eq!(
            created.route_rules,
            vec!["/claude/cc".to_string(), "/claude/ha".to_string()]
        );

        let listed = store.list_accounts(false).await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(
            listed[0].stream_response_mode,
            Some(StreamResponseMode::EventPassthrough)
        );
        assert_eq!(
            listed[0].pre_output_stream_retry_mode,
            StreamRetryMode::Enabled
        );

        let loaded = store
            .get_account(created.id, false)
            .await
            .unwrap()
            .expect("pool should exist");
        assert_eq!(
            loaded.stream_response_mode,
            Some(StreamResponseMode::EventPassthrough)
        );
        assert_eq!(
            loaded.pre_output_stream_retry_mode,
            StreamRetryMode::Enabled
        );
        assert_eq!(loaded.route_mode, RouteRuleMode::AllowList);
        assert_eq!(
            loaded.route_rules,
            vec!["/claude/cc".to_string(), "/claude/ha".to_string()]
        );

        let updated = store
            .update_account(
                created.id,
                UpdateAccountRequest {
                    stream_response_mode: Some(Some(StreamResponseMode::EventPassthrough)),

                    pre_output_stream_retry_mode: Some(StreamRetryMode::Disabled),
                    route_mode: Some(RouteRuleMode::DenyList),
                    route_rules: Some(vec!["/Claude/".to_string()]),
                    ..UpdateAccountRequest::default()
                },
            )
            .await
            .unwrap()
            .expect("pool should update");
        assert_eq!(
            updated.stream_response_mode,
            Some(StreamResponseMode::EventPassthrough)
        );
        assert_eq!(
            updated.pre_output_stream_retry_mode,
            StreamRetryMode::Disabled
        );
        assert_eq!(updated.route_mode, RouteRuleMode::DenyList);
        assert_eq!(updated.route_rules, vec!["/claude".to_string()]);

        let inherited = store
            .update_account(
                created.id,
                UpdateAccountRequest {
                    stream_response_mode: Some(None),
                    ..UpdateAccountRequest::default()
                },
            )
            .await
            .unwrap()
            .expect("pool should clear stream override");
        assert_eq!(inherited.stream_response_mode, None);
        assert_eq!(
            inherited.pre_output_stream_retry_mode,
            StreamRetryMode::Disabled
        );
        assert_eq!(inherited.route_mode, RouteRuleMode::DenyList);
        assert_eq!(inherited.route_rules, vec!["/claude".to_string()]);

        store.drop_test_schema().await.unwrap();
    }

    #[tokio::test]
    async fn postgres_rolls_up_account_billing_for_large_samples_and_removes_after_cleanup() {
        let Some(config) = test_config() else {
            eprintln!("跳过 PgSQL 集成测试：未设置 CLAUDE_POOL_TEST_POSTGRES_URL");
            return;
        };

        let store = PostgresStore::connect_test(&config).await.unwrap();
        clean(&store).await;
        let usage_store = PostgresUsageStore::new(Arc::new(store.clone()));

        let records = (0..1000)
            .map(|index| {
                let (raw_cost, shaped_cost, uplifted_cost) = if index % 2 == 0 {
                    (0.010, 0.006, 0.008)
                } else {
                    (0.005, 0.007, 0.009)
                };
                external_usage_record(
                    &format!("external-usage-{index:04}"),
                    raw_cost,
                    shaped_cost,
                    uplifted_cost,
                )
            })
            .collect::<Vec<_>>();
        usage_store.record_batch(records).await.unwrap();

        let summary = usage_store.summary(1_000).await.unwrap();
        assert_eq!(summary.account_billing.requests, 1000);
        assert_eq!(summary.account_billing.priced_requests, 1000);
        assert_eq!(summary.account_billing.unpriced_requests, 0);
        assert_eq!(summary.account_billing.cost_floor_applied_requests, 500);
        assert!((summary.account_billing.raw_cost_usd - 7.5).abs() < 0.000001);
        assert!((summary.account_billing.shaped_cost_usd - 6.5).abs() < 0.000001);
        assert!((summary.account_billing.uplifted_cost_usd - 8.5).abs() < 0.000001);
        assert!((summary.account_billing.profit_usd - 1.0).abs() < 0.000001);
        assert!((summary.account_billing.reported_cost_usd - 8.5).abs() < 0.000001);
        assert!((summary.account_billing.billable_cost_usd - 8.5).abs() < 0.000001);
        assert!((summary.account_billing.cost_floor_delta_usd - 1.0).abs() < 0.000001);
        assert!((summary.total_estimated_cost_usd - 8.5).abs() < 0.000001);

        let dashboard = usage_store
            .dashboard(Some("Asia/Shanghai"), 1_000)
            .await
            .unwrap();
        let today = dashboard
            .windows
            .iter()
            .find(|window| window.key == "today")
            .unwrap();
        assert_eq!(today.summary.account_billing.requests, 1000);
        assert_eq!(
            today.summary.account_billing.cost_floor_applied_requests,
            500
        );
        assert!((today.summary.account_billing.billable_cost_usd - 8.5).abs() < 0.000001);
        assert!((today.summary.account_billing.profit_usd - 1.0).abs() < 0.000001);

        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        let cleanup_cutoff = Utc::now();
        let mut cleaned = 0;
        loop {
            let result = usage_store
                .soft_delete_cleanup_batch(cleanup_cutoff, 250)
                .await
                .unwrap();
            cleaned += result.processed_rows;
            if result.has_remaining == Some(false) || result.processed_rows == 0 {
                break;
            }
        }
        assert_eq!(cleaned, 1000);
        let cleared_page = usage_store
            .query(UsageRecordQuery {
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(cleared_page.total, 0);
        let cleared_summary = usage_store.summary(1_000).await.unwrap();
        assert_eq!(cleared_summary.account_billing.requests, 0);
        assert_eq!(cleared_summary.account_billing.priced_requests, 0);
        assert!(cleared_summary.account_billing.billable_cost_usd.abs() < 0.000001);
        assert!(cleared_summary.account_billing.profit_usd.abs() < 0.000001);
        assert!(cleared_summary.total_estimated_cost_usd.abs() < 0.000001);

        store.drop_test_schema().await.unwrap();
    }
    #[tokio::test]
    async fn postgres_raw_usage_source_default_update_copy_reload_and_schema_guard() {
        let Some(config) = test_config() else {
            return;
        };
        let store = PostgresStore::connect_test(&config).await.unwrap();
        let request: CreateAccountRequest = serde_json::from_value(serde_json::json!({
            "name":"raw-source", "baseUrl":"https://example.com", "apiKey":"test-only"
        }))
        .unwrap();
        let original = store.create_account_unmasked(request).await.unwrap();
        assert_eq!(original.raw_usage_source, RawUsageSource::LegacyMax);
        let enabled = store
            .update_account_unmasked(
                original.id,
                serde_json::from_value(serde_json::json!({"rawUsageSource":"upstream_last"}))
                    .unwrap(),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(enabled.raw_usage_source, RawUsageSource::UpstreamLast);
        let unchanged = store
            .update_account_unmasked(original.id, UpdateAccountRequest::default())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(unchanged.raw_usage_source, RawUsageSource::UpstreamLast);
        assert!(
            store
                .list_account_eligibility()
                .await
                .unwrap()
                .iter()
                .any(|p| p.id == original.id)
        );
        assert_eq!(
            store
                .get_account(original.id, false)
                .await
                .unwrap()
                .unwrap()
                .raw_usage_source,
            RawUsageSource::UpstreamLast
        );
        let hybrid = store
            .update_account_unmasked(
                original.id,
                serde_json::from_value(
                    serde_json::json!({"rawUsageSource":"upstream_last_max_cost"}),
                )
                .unwrap(),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(hybrid.raw_usage_source, RawUsageSource::UpstreamLastMaxCost);
        sqlx::query("ALTER TABLE accounts DROP COLUMN raw_usage_source")
            .execute(&store.pool)
            .await
            .unwrap();
        assert!(
            store
                .verify_required_schema_compatibility(false)
                .await
                .unwrap_err()
                .to_string()
                .contains("raw_usage_source")
        );
        store.drop_test_schema().await.unwrap();
    }
    #[tokio::test]
    async fn postgres_raw_usage_source_migrates_existing_two_value_constraint() {
        let Some(config) = test_config() else {
            return;
        };
        let store = PostgresStore::connect_test(&config).await.unwrap();
        sqlx::raw_sql("ALTER TABLE accounts DROP CONSTRAINT accounts_raw_usage_source_check; ALTER TABLE accounts ADD CONSTRAINT accounts_raw_usage_source_check CHECK(raw_usage_source IN ('legacy_max','upstream_last'))").execute(&store.pool).await.unwrap();
        assert!(
            store
                .verify_required_schema_compatibility(false)
                .await
                .unwrap_err()
                .to_string()
                .contains("raw_usage_source_check")
        );
        store.migrate_with_options(false).await.unwrap();
        let request:CreateAccountRequest=serde_json::from_value(serde_json::json!({"name":"hybrid-migrated","baseUrl":"https://example.com","apiKey":"test-only","rawUsageSource":"upstream_last_max_cost"})).unwrap();
        assert_eq!(
            store
                .create_account(request)
                .await
                .unwrap()
                .raw_usage_source,
            RawUsageSource::UpstreamLastMaxCost
        );
        store.drop_test_schema().await.unwrap();
    }
    #[tokio::test]
    async fn model_filter_postgres_default_update_reload_and_upgrade() {
        use crate::models::support::ModelFilterMode;
        let Some(config) = test_config() else {
            return;
        };
        let store = PostgresStore::connect_test(&config).await.unwrap();
        let request: CreateAccountRequest = serde_json::from_value(serde_json::json!({"name":"model-filter", "baseUrl":"https://example.test", "apiKey":"test-only"})).unwrap();
        let original = store.create_account_unmasked(request).await.unwrap();
        assert_eq!(original.model_filter_mode, ModelFilterMode::Allowlist);
        let changed = store
            .update_account_unmasked(
                original.id,
                serde_json::from_value(
                    serde_json::json!({"modelFilterMode":"denylist","supportedModels":["fable-5"]}),
                )
                .unwrap(),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(changed.model_filter_mode, ModelFilterMode::Denylist);
        let unchanged = store
            .update_account_unmasked(original.id, UpdateAccountRequest::default())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(unchanged.model_filter_mode, ModelFilterMode::Denylist);
        assert_eq!(unchanged.supported_models, ["fable-5"]);
        assert_eq!(
            store
                .get_account(original.id, false)
                .await
                .unwrap()
                .unwrap()
                .model_filter_mode,
            ModelFilterMode::Denylist
        );
        assert!(
            store
                .list_account_eligibility()
                .await
                .unwrap()
                .iter()
                .any(|pool| pool.id == original.id
                    && pool.model_filter_mode == ModelFilterMode::Denylist)
        );
        sqlx::query("ALTER TABLE accounts DROP COLUMN model_filter_mode")
            .execute(&store.pool)
            .await
            .unwrap();
        assert!(
            store
                .verify_required_schema_compatibility(false)
                .await
                .unwrap_err()
                .to_string()
                .contains("model_filter_mode")
        );
        store.migrate_with_options(false).await.unwrap();
        assert_eq!(
            store
                .get_account(original.id, false)
                .await
                .unwrap()
                .unwrap()
                .model_filter_mode,
            ModelFilterMode::Denylist
        );
        store.drop_test_schema().await.unwrap();
    }

    #[tokio::test]
    async fn g5_postgres_records_platform_count_page_and_raw_object_roundtrip() {
        use crate::platform::Platform;
        let Some(config) = test_config() else {
            eprintln!("跳过 PgSQL 集成测试：未设置 CLAUDE_POOL_TEST_POSTGRES_URL");
            return;
        };
        let store = Arc::new(PostgresStore::connect_test(&config).await.unwrap());
        clean(&store).await;
        let usage_store = PostgresUsageStore::new(store.clone());
        let now = Utc::now();
        let raw = serde_json::json!({"promptTokenCount":20,"thoughtsTokenCount":7,"details":[{"modality":"TEXT"}]});
        for (index, platform) in [
            Platform::Claude,
            Platform::Gemini,
            Platform::Claude,
            Platform::Gemini,
        ]
        .into_iter()
        .enumerate()
        {
            let mut item = usage_record(&format!("g5-{index}"), 0);
            item.platform = platform;
            item.created_at = (now + ChronoDuration::seconds(index as i64)).to_rfc3339();
            item.model = "same-model".into();
            item.request_api_key_id = Some("same-key".into());
            item.endpoint = "/claude/v1/v1beta/models/same-model:generateContent".into();
            item.raw_upstream_usage = (platform == Platform::Gemini).then(|| raw.clone());
            usage_store.record(item).await.unwrap();
        }
        let query = |platform| UsageRecordQuery {
            platform,
            limit: 1,
            model: Some("same-model".into()),
            request_api_key_id: Some("same-key".into()),
            route: Some("/claude/v1".into()),
            ..Default::default()
        };
        assert_eq!(usage_store.query(query(None)).await.unwrap().total, 4);
        for (platform, ids) in [
            (Platform::Claude, ["g5-2", "g5-0"]),
            (Platform::Gemini, ["g5-3", "g5-1"]),
        ] {
            let result = usage_store.query(query(Some(platform))).await.unwrap();
            assert_eq!(result.total, 2);
            assert_eq!(result.records.len(), 1);
            assert_eq!(result.records[0].id, ids[0]);
            for page in 1..=2 {
                let result = usage_store
                    .query_page(query(Some(platform)), page, 1)
                    .await
                    .unwrap();
                assert_eq!(result.records[0].id, ids[page - 1]);
                assert_eq!(result.has_next, page == 1);
                assert_eq!(result.records[0].platform, platform);
                assert_eq!(
                    result.records[0].raw_upstream_usage,
                    (platform == Platform::Gemini).then(|| raw.clone())
                );
            }
        }
        store.drop_test_schema().await.unwrap();
    }
}

#[cfg(test)]
mod audit_structured_tests;

#[cfg(test)]
mod usage_cleanup_platform_tests;

#[cfg(test)]
mod usage_platform_tests;

#[cfg(test)]
mod usage_platform_boundary_g5_tests;
