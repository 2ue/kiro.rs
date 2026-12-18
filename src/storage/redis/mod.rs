//! Redis 存储（原 `storage/redis_cache.rs`，按 docs/platform-refactor/03-模块设计.md 第 10 节拆分）。

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
#[cfg(test)]
use std::sync::atomic::AtomicU64;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::time::Duration as StdDuration;

use chrono::{DateTime, Duration as ChronoDuration, Timelike, Utc};
use redis::aio::{ConnectionManager, PubSub};
use redis::{AsyncCommands, ToRedisArgs};
use sha2::{Digest, Sha256};
use tokio::sync::Semaphore;

use crate::common::contracts::platform::Platform;
use crate::config::{Config, RedisConfig};
use crate::usage::{
    REALTIME_USAGE_WINDOW_SECS, UsageAccountBillingByPool, UsageAccountBillingSummary,
    UsageAggregate, UsageBreakdownItem, UsageDashboardResponse, UsageDashboardSeries,
    UsageDashboardSummary, UsageDashboardTop, UsageDashboardWindow, UsageDashboardWindowSpec,
    UsageRealtimeStats, UsageRecord, UsageRecordQuery, UsageRecordStatus, UsageRecordsPageResult,
    UsageRouteKind, UsageSeriesPoint, UsageSource, UsageSummary, UsageTopAggregate,
    usage_dashboard_daily_windows, usage_dashboard_hourly_windows, usage_dashboard_timezone,
    usage_dashboard_windows,
};

mod coordination;
mod quality;
mod usage;

#[allow(unused_imports)]
pub use coordination::*;
#[allow(unused_imports)]
pub use usage::*;

const REDIS_PATTERN_DELETE_SCAN_COUNT: usize = 128;
const REDIS_PATTERN_DELETE_COMMAND_KEY_LIMIT: usize = 64;
const REDIS_PATTERN_DELETE_MAX_PASSES: usize = 8;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RedisPatternDeleteStats {
    pub deleted_keys: usize,
    pub scan_calls: usize,
    pub delete_commands: usize,
    pub max_command_keys: usize,
    pub scan_passes: usize,
    pub used_del_fallback: bool,
    pub cancelled: bool,
    pub pass_limit_reached: bool,
}

impl RedisPatternDeleteStats {
    fn merge(&mut self, other: Self) {
        self.deleted_keys = self.deleted_keys.saturating_add(other.deleted_keys);
        self.scan_calls = self.scan_calls.saturating_add(other.scan_calls);
        self.delete_commands = self.delete_commands.saturating_add(other.delete_commands);
        self.max_command_keys = self.max_command_keys.max(other.max_command_keys);
        self.scan_passes = self.scan_passes.saturating_add(other.scan_passes);
        self.used_del_fallback |= other.used_del_fallback;
        self.cancelled |= other.cancelled;
        self.pass_limit_reached |= other.pass_limit_reached;
    }
}

#[derive(Clone)]
pub struct RedisStore {
    client: redis::Client,
    manager: ConnectionManager,
    scheduler_capacity_manager: ConnectionManager,
    quality_sample_manager: ConnectionManager,
    role: RedisStoreRole,
    usage_summary_write_gate: Arc<Semaphore>,
    key_prefix: String,
    usage_cleanup_watermark_micros: Arc<AtomicI64>,
    platform_cleanup_watermarks:
        Arc<parking_lot::Mutex<HashMap<crate::common::contracts::platform::Platform, i64>>>,
    #[cfg(test)]
    account_hot_path_round_trips: Arc<AtomicU64>,
    #[cfg(test)]
    usage_summary_write_round_trips: Arc<AtomicU64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RedisStoreRole {
    Business,
    Observability,
}

impl RedisStore {
    #[cfg(test)]
    pub(crate) async fn ttl_secs_for_test(&self, key: impl AsRef<str>) -> anyhow::Result<i64> {
        let mut manager = self.manager.clone();
        Ok(redis::cmd("TTL")
            .arg(self.key(key))
            .query_async(&mut manager)
            .await?)
    }

    pub async fn del(&self, key: impl AsRef<str>) -> anyhow::Result<()> {
        let mut manager = self.manager.clone();
        let _: () = manager.del(self.key(key)).await?;
        Ok(())
    }

    pub async fn connect(config: &Config) -> anyhow::Result<Self> {
        Self::connect_config(&config.redis).await
    }

    /// Connect a Redis store from an explicit fault-domain configuration.
    ///
    /// Business call sites continue to use [`Self::connect`]. The explicit variant lets startup
    /// construct an optional observability store without cloning or rewriting the business
    /// configuration.
    pub async fn connect_config(config: &RedisConfig) -> anyhow::Result<Self> {
        Self::connect_config_with_role(config, RedisStoreRole::Business).await
    }

    pub async fn connect_observability(config: &RedisConfig) -> anyhow::Result<Self> {
        Self::connect_config_with_role(config, RedisStoreRole::Observability).await
    }

    async fn connect_config_with_role(
        config: &RedisConfig,
        role: RedisStoreRole,
    ) -> anyhow::Result<Self> {
        let url = config
            .url
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("必须配置 redis.url"))?;
        let client = redis::Client::open(url)?;
        let manager = client.get_connection_manager().await?;
        let (scheduler_capacity_manager, quality_sample_manager) = match role {
            RedisStoreRole::Business => (
                client.get_connection_manager().await?,
                client.get_connection_manager().await?,
            ),
            RedisStoreRole::Observability => (manager.clone(), manager.clone()),
        };
        if role == RedisStoreRole::Business {
            // 热路径的首次调度也只需一次往返。Redis 重启后由 Script 自动重载。
            quality::SNAPSHOT
                .prepare_invoke()
                .load_async(&mut scheduler_capacity_manager.clone())
                .await?;
        }
        #[cfg(test)]
        let usage_summary_write_permits =
            std::env::var("CLAUDE_POOL_TEST_USAGE_SUMMARY_WRITE_PERMITS")
                .ok()
                .and_then(|value| value.parse::<usize>().ok())
                .map(|value| value.clamp(1, 4))
                .unwrap_or(DEFAULT_USAGE_SUMMARY_WRITE_PERMITS);
        #[cfg(not(test))]
        let usage_summary_write_permits = DEFAULT_USAGE_SUMMARY_WRITE_PERMITS;
        Ok(Self {
            client,
            manager,
            scheduler_capacity_manager,
            quality_sample_manager,
            role,
            usage_summary_write_gate: Arc::new(Semaphore::new(usage_summary_write_permits)),
            key_prefix: config.key_prefix.trim_end_matches(':').to_string(),
            usage_cleanup_watermark_micros: Arc::new(AtomicI64::new(0)),
            platform_cleanup_watermarks: Arc::new(parking_lot::Mutex::new(HashMap::new())),
            #[cfg(test)]
            account_hot_path_round_trips: Arc::new(AtomicU64::new(0)),
            #[cfg(test)]
            usage_summary_write_round_trips: Arc::new(AtomicU64::new(0)),
        })
    }

    pub(crate) fn is_observability(&self) -> bool {
        self.role == RedisStoreRole::Observability
    }

    /// Return the Redis server process identity used to prove fault-domain separation.
    ///
    /// Host/port validation cannot detect DNS aliases, tunnels, or load balancers that
    /// ultimately point at the same Redis process. Startup compares this opaque identity
    /// once before enabling the optional observability store.
    pub(crate) async fn server_run_id(&self) -> anyhow::Result<String> {
        let mut manager = self.manager.clone();
        let server_info: String = redis::cmd("INFO")
            .arg("server")
            .query_async(&mut manager)
            .await?;
        server_info
            .lines()
            .find_map(|line| {
                line.trim_end_matches('\r')
                    .split_once(':')
                    .filter(|(key, _)| *key == "run_id")
                    .map(|(_, value)| value.trim().to_string())
            })
            .filter(|run_id| !run_id.is_empty())
            .ok_or_else(|| anyhow::anyhow!("Redis INFO server did not include run_id"))
    }

    pub fn key(&self, suffix: impl AsRef<str>) -> String {
        format!(
            "{}:{}",
            self.key_prefix,
            suffix.as_ref().trim_start_matches(':')
        )
    }

    pub async fn ping(&self) -> anyhow::Result<()> {
        let mut manager = self.manager.clone();
        let _: String = redis::cmd("PING").query_async(&mut manager).await?;
        Ok(())
    }

    pub async fn get_json<T: serde::de::DeserializeOwned>(
        &self,
        key: impl AsRef<str>,
    ) -> anyhow::Result<Option<T>> {
        let mut manager = self.manager.clone();
        let raw: Option<String> = manager.get(self.key(key)).await?;
        Ok(raw.map(|value| serde_json::from_str(&value)).transpose()?)
    }

    pub fn runtime_config_changed_channel(&self) -> String {
        self.key("events:runtime_config_changed")
    }

    pub fn account_data_changed_channel(&self) -> String {
        self.key("events:account_data_changed")
    }

    pub async fn subscribe_runtime_events(&self) -> anyhow::Result<PubSub> {
        let mut pubsub = self.client.get_async_pubsub().await?;
        pubsub
            .subscribe(self.runtime_config_changed_channel())
            .await?;
        pubsub
            .subscribe(self.account_data_changed_channel())
            .await?;
        Ok(pubsub)
    }

    pub async fn publish_account_data_changed(
        &self,
        reason: &str,
        pool_id: Option<u64>,
    ) -> anyhow::Result<u64> {
        self.publish_account_data_changed_with_origin(reason, pool_id, None)
            .await
    }

    pub async fn publish_account_data_changed_with_origin(
        &self,
        reason: &str,
        pool_id: Option<u64>,
        origin: Option<&str>,
    ) -> anyhow::Result<u64> {
        const SCRIPT: &str = r#"
            local generation = redis.call('INCR', KEYS[1])
            local payload = cjson.encode({
                generation = generation,
                reason = ARGV[1],
                poolId = ARGV[2],
                origin = ARGV[3]
            })
            redis.call('PUBLISH', KEYS[2], payload)
            return generation
        "#;
        let mut manager = self.manager.clone();
        let generation: u64 = redis::cmd("EVAL")
            .arg(SCRIPT)
            .arg(2)
            .arg(self.key(ACCOUNT_DATA_GENERATION_KEY))
            .arg(self.account_data_changed_channel())
            .arg(reason)
            .arg(pool_id.map(|id| id.to_string()).unwrap_or_default())
            .arg(origin.unwrap_or_default())
            .query_async(&mut manager)
            .await?;
        Ok(generation)
    }

    pub async fn set_json<T: serde::Serialize>(
        &self,
        key: impl AsRef<str>,
        value: &T,
        ttl_secs: usize,
    ) -> anyhow::Result<()> {
        let encoded = serde_json::to_string(value)?;
        let mut manager = self.manager.clone();
        let _: () = manager
            .set_ex(self.key(key), encoded, ttl_secs as u64)
            .await?;
        Ok(())
    }

    pub async fn set(
        &self,
        key: impl AsRef<str>,
        value: impl ToRedisArgs,
        ttl_secs: usize,
    ) -> anyhow::Result<()> {
        let mut manager = self.manager.clone();
        redis::cmd("SETEX")
            .arg(self.key(key))
            .arg(ttl_secs.max(1))
            .arg(value)
            .query_async::<()>(&mut manager)
            .await?;
        Ok(())
    }

    pub async fn del_many(&self, keys: &[String]) -> anyhow::Result<usize> {
        if keys.is_empty() {
            return Ok(0);
        }
        let full_keys = keys.iter().map(|key| self.key(key)).collect::<Vec<_>>();
        let mut manager = self.manager.clone();
        let deleted: usize = redis::cmd("DEL")
            .arg(full_keys)
            .query_async(&mut manager)
            .await?;
        Ok(deleted)
    }

    pub async fn unlink_count(&self, key: impl AsRef<str>) -> anyhow::Result<(usize, bool)> {
        let mut manager = self.manager.clone();
        let key = self.key(key);
        unlink_keys_with_fallback(&mut manager, std::slice::from_ref(&key)).await
    }

    pub async fn del_pattern(&self, pattern: impl AsRef<str>) -> anyhow::Result<usize> {
        let stats = self.delete_pattern_bounded(pattern, None).await?;
        if stats.pass_limit_reached {
            anyhow::bail!(
                "Redis pattern delete did not converge after {} passes",
                REDIS_PATTERN_DELETE_MAX_PASSES
            );
        }
        Ok(stats.deleted_keys)
    }

    pub async fn delete_pattern_bounded(
        &self,
        pattern: impl AsRef<str>,
        cancel: Option<&AtomicBool>,
    ) -> anyhow::Result<RedisPatternDeleteStats> {
        let full_pattern = self.key(pattern);
        let mut manager = self.manager.clone();
        let mut stats = RedisPatternDeleteStats::default();
        let mut converged = false;
        for _ in 0..REDIS_PATTERN_DELETE_MAX_PASSES {
            if cancel.is_some_and(|flag| flag.load(Ordering::Acquire)) {
                stats.cancelled = true;
                break;
            }
            stats.scan_passes = stats.scan_passes.saturating_add(1);
            let mut cursor = 0u64;
            let mut deleted_this_pass = 0usize;
            loop {
                let (next_cursor, keys): (u64, Vec<String>) = redis::cmd("SCAN")
                    .arg(cursor)
                    .arg("MATCH")
                    .arg(&full_pattern)
                    .arg("COUNT")
                    .arg(REDIS_PATTERN_DELETE_SCAN_COUNT)
                    .query_async(&mut manager)
                    .await?;
                stats.scan_calls = stats.scan_calls.saturating_add(1);
                for chunk in keys.chunks(REDIS_PATTERN_DELETE_COMMAND_KEY_LIMIT) {
                    if cancel.is_some_and(|flag| flag.load(Ordering::Acquire)) {
                        stats.cancelled = true;
                        break;
                    }
                    let (removed, used_del_fallback) =
                        unlink_keys_with_fallback(&mut manager, chunk).await?;
                    deleted_this_pass = deleted_this_pass.saturating_add(removed);
                    stats.deleted_keys = stats.deleted_keys.saturating_add(removed);
                    stats.delete_commands = stats.delete_commands.saturating_add(1);
                    stats.max_command_keys = stats.max_command_keys.max(chunk.len());
                    stats.used_del_fallback |= used_del_fallback;
                    tokio::task::yield_now().await;
                }
                if stats.cancelled {
                    break;
                }
                cursor = next_cursor;
                if cursor == 0 {
                    break;
                }
                tokio::task::yield_now().await;
            }
            if stats.cancelled {
                break;
            }
            if deleted_this_pass == 0 {
                converged = true;
                break;
            }
            tokio::task::yield_now().await;
        }
        if !stats.cancelled && !converged {
            stats.pass_limit_reached = true;
        }
        Ok(stats)
    }

    /// Reads one float field of a hash; `None` when the hash or field is absent.
    pub async fn hash_get_f64(
        &self,
        key: impl AsRef<str>,
        field: &str,
    ) -> anyhow::Result<Option<f64>> {
        let mut manager = self.manager.clone();
        let value: Option<String> = redis::cmd("HGET")
            .arg(self.key(key))
            .arg(field)
            .query_async(&mut manager)
            .await?;
        Ok(value.and_then(|value| value.parse::<f64>().ok()))
    }

    pub(crate) async fn apply_key_usage(
        &self,
        update: crate::usage::ports::KeyUsageUpdate,
    ) -> anyhow::Result<()> {
        static SCRIPT: std::sync::LazyLock<redis::Script> =
            std::sync::LazyLock::new(|| redis::Script::new(include_str!("lua/key_usage.lua")));
        // Only limited keys use this short replay window. Lifetime totals have no TTL.
        const REPLAY_TTL_SECS: u64 = 3600;
        let mut command = SCRIPT.prepare_invoke();
        command
            .key(self.key(format!("request_key_usage:{}", update.request_id)))
            .arg(update.sequence)
            .arg(update.created_micros)
            .arg(REPLAY_TTL_SECS)
            .arg(self.key("request_key_limits:"));
        for value in [
            update.usage.cost_usd,
            update.usage.credits,
            update.usage.tokens,
        ] {
            command.arg(
                if value.is_finite() && value > 0.0 {
                    value
                } else {
                    0.0
                }
                .to_string(),
            );
        }
        for (window, ttl) in update.windows {
            command.key(self.key(window)).arg(ttl.unwrap_or(0));
        }
        let _: i64 = command.invoke_async(&mut self.manager.clone()).await?;
        Ok(())
    }

    /// Writes `fields` and `marker` into a hash only if the hash does not exist yet; an existing
    /// hash is left untouched. Returns whether it wrote.
    pub async fn hash_init_if_absent(
        &self,
        key: impl AsRef<str>,
        marker: &str,
        fields: &[(&str, f64)],
        ttl_secs: Option<u64>,
    ) -> anyhow::Result<bool> {
        let script = r#"
            if redis.call('EXISTS', KEYS[1]) == 1 then
                return 0
            end
            for i = 1, #ARGV - 1, 2 do
                redis.call('HSET', KEYS[1], ARGV[i], ARGV[i + 1])
            end
            redis.call('HSET', KEYS[1], KEYS[2], 1)
            local ttl = tonumber(KEYS[3])
            if ttl > 0 then
                redis.call('EXPIRE', KEYS[1], ttl)
            end
            return 1
        "#;
        let mut command = redis::cmd("EVAL");
        command
            .arg(script)
            .arg(3)
            .arg(self.key(key))
            .arg(marker)
            .arg(ttl_secs.unwrap_or(0));
        for (field, value) in fields {
            command.arg(*field).arg(value.to_string());
        }
        let mut manager = self.manager.clone();
        let written: i64 = command.query_async(&mut manager).await?;
        Ok(written == 1)
    }

    /// Replaces a hash with `fields` plus `marker` and sets its expiry.
    pub async fn hash_replace(
        &self,
        key: impl AsRef<str>,
        marker: &str,
        fields: &[(&str, f64)],
        ttl_secs: Option<u64>,
    ) -> anyhow::Result<()> {
        let script = r#"
            redis.call('DEL', KEYS[1])
            for i = 1, #ARGV - 1, 2 do
                redis.call('HSET', KEYS[1], ARGV[i], ARGV[i + 1])
            end
            redis.call('HSET', KEYS[1], KEYS[2], 1)
            local ttl = tonumber(KEYS[3])
            if ttl > 0 then
                redis.call('EXPIRE', KEYS[1], ttl)
            end
            return 1
        "#;
        let mut command = redis::cmd("EVAL");
        command
            .arg(script)
            .arg(3)
            .arg(self.key(key))
            .arg(marker)
            .arg(ttl_secs.unwrap_or(0));
        for (field, value) in fields {
            command.arg(*field).arg(value.to_string());
        }
        let mut manager = self.manager.clone();
        let _: i64 = command.query_async(&mut manager).await?;
        Ok(())
    }

    pub async fn incr_with_ttl(
        &self,
        key: impl AsRef<str>,
        ttl_secs: usize,
    ) -> anyhow::Result<u64> {
        let script = r#"
            local value = redis.call('INCR', KEYS[1])
            if value == 1 then
                redis.call('EXPIRE', KEYS[1], ARGV[1])
            end
            return value
        "#;
        let mut manager = self.manager.clone();
        let value: u64 = redis::cmd("EVAL")
            .arg(script)
            .arg(1)
            .arg(self.key(key))
            .arg(ttl_secs.max(1))
            .query_async(&mut manager)
            .await?;
        Ok(value)
    }
}

fn redis_value_i64(values: &[redis::Value], index: usize) -> anyhow::Result<Option<i64>> {
    values
        .get(index)
        .map(redis::from_redis_value::<i64>)
        .transpose()
        .map_err(Into::into)
}

fn redis_value_string(values: &[redis::Value], index: usize) -> anyhow::Result<Option<String>> {
    values
        .get(index)
        .map(redis::from_redis_value::<String>)
        .transpose()
        .map_err(Into::into)
}

async fn unlink_keys_with_fallback(
    manager: &mut ConnectionManager,
    keys: &[String],
) -> anyhow::Result<(usize, bool)> {
    if keys.is_empty() {
        return Ok((0, false));
    }

    let unlink_result: redis::RedisResult<i64> =
        redis::cmd("UNLINK").arg(keys).query_async(manager).await;
    match unlink_result {
        Ok(removed) => Ok((removed.max(0) as usize, false)),
        Err(error) if redis_unlink_is_unsupported(&error) => {
            let removed: i64 = redis::cmd("DEL").arg(keys).query_async(manager).await?;
            Ok((removed.max(0) as usize, true))
        }
        Err(error) => Err(error.into()),
    }
}

fn redis_unlink_is_unsupported(error: &redis::RedisError) -> bool {
    let message = error.to_string().to_ascii_lowercase();
    message.contains("unknown command") && message.contains("unlink")
}

#[cfg(test)]
mod tests {

    use redis::AsyncCommands;

    use super::quality::decode_account_quality_state;
    use super::*;
    use crate::config::Config;

    #[test]
    fn guarded_usage_script_commits_snapshot_aggregate_and_seen_in_order_for_five_rounds() {
        for round in 1..=5 {
            let script = GUARDED_IDEMPOTENT_USAGE_PIPELINE_SCRIPT;
            let cap = script
                .find("if cache_read_bucket_limit > 0")
                .expect("cache-read cardinality guard");
            let snapshot = script
                .find("if not call_succeeded('HSET', {KEYS[6], unpack(snapshot_fields)})")
                .expect("snapshot commit");
            let aggregate = script
                .find("local command_count = tonumber(ARGV[16])")
                .expect("aggregate command loop");
            let seen = script
                .find("if not call_succeeded('SET', {KEYS[3], ARGV[14], 'EX', seen_ttl})")
                .expect("seen commit marker");

            assert!(cap < snapshot, "round {round}: cap precedes all writes");
            assert!(
                snapshot < aggregate,
                "round {round}: snapshot precedes aggregate"
            );
            assert!(
                aggregate < seen,
                "round {round}: seen is the final commit marker"
            );
            assert!(
                script[..seen].contains("return invalidate_and_fail(effective_cutoff)"),
                "round {round}: pre-marker failures invalidate derived cache"
            );
            assert_eq!(
                script
                    .matches("{KEYS[3], ARGV[14], 'EX', seen_ttl}")
                    .count(),
                1,
                "round {round}: no early or duplicate seen write"
            );
        }
    }

    fn test_config() -> Option<Config> {
        let url = crate::storage::integration_test_url("CLAUDE_POOL_TEST_REDIS_URL")?;
        let mut config = Config::default();
        config.redis.url = Some(url);
        config.redis.key_prefix = format!("claude_pool:test:{}", uuid::Uuid::new_v4());
        Some(config)
    }

    async fn redis_matching_key_count(store: &RedisStore, pattern: &str) -> usize {
        let mut manager = store.manager.clone();
        let mut cursor = 0u64;
        let mut count = 0usize;
        loop {
            let (next_cursor, keys): (u64, Vec<String>) = redis::cmd("SCAN")
                .arg(cursor)
                .arg("MATCH")
                .arg(store.key(pattern))
                .arg("COUNT")
                .arg(64)
                .query_async(&mut manager)
                .await
                .unwrap();
            count = count.saturating_add(keys.len());
            cursor = next_cursor;
            if cursor == 0 {
                return count;
            }
        }
    }

    #[test]
    fn redis_unlink_fallback_only_accepts_explicit_unknown_command() {
        let unsupported = redis::RedisError::from((
            redis::ErrorKind::ResponseError,
            "ERR",
            "unknown command 'UNLINK'".to_string(),
        ));
        let transient = redis::RedisError::from((
            redis::ErrorKind::IoError,
            "connection reset while running UNLINK",
        ));

        assert!(redis_unlink_is_unsupported(&unsupported));
        assert!(!redis_unlink_is_unsupported(&transient));
    }

    #[tokio::test]
    async fn redis_pattern_delete_is_bounded_and_cancellable() {
        let Some(config) = test_config() else {
            eprintln!("跳过 Redis 集成测试：未设置 CLAUDE_POOL_TEST_REDIS_URL");
            return;
        };

        let store = RedisStore::connect(&config).await.unwrap();
        let mut manager = store.manager.clone();
        for round in 0..3usize {
            let key_count = 321 + round * 17;
            for index in 0..key_count {
                let _: () = manager
                    .set(
                        store.key(format!("bounded-delete:{round}:{index}")),
                        "value",
                    )
                    .await
                    .unwrap();
            }

            let stats = store
                .delete_pattern_bounded("bounded-delete:*", None)
                .await
                .unwrap();
            assert_eq!(stats.deleted_keys, key_count, "round {round}");
            assert!(stats.scan_calls >= 1);
            assert!(stats.scan_passes >= 2);
            assert!(stats.delete_commands >= 6);
            assert!(stats.max_command_keys <= REDIS_PATTERN_DELETE_COMMAND_KEY_LIMIT);
            assert!(!stats.cancelled);
            assert!(!stats.pass_limit_reached);
            assert_eq!(
                redis_matching_key_count(&store, "bounded-delete:*").await,
                0,
                "round {round} must leave no matching keys"
            );
        }

        let cancelled = AtomicBool::new(true);
        let _: () = manager
            .set(store.key(USAGE_RECORDS_INDEX_KEY), "index")
            .await
            .unwrap();
        let _: () = manager
            .set(store.key("usage:records:item:cancelled"), "value")
            .await
            .unwrap();
        let cancelled_stats = store
            .clear_usage_record_snapshots_bounded(Some(&cancelled))
            .await
            .unwrap();
        assert!(cancelled_stats.cancelled);
        assert_eq!(cancelled_stats.scan_calls, 0);
        let index_exists: bool = manager
            .exists(store.key(USAGE_RECORDS_INDEX_KEY))
            .await
            .unwrap();
        let item_exists: bool = manager
            .exists(store.key("usage:records:item:cancelled"))
            .await
            .unwrap();
        assert!(!index_exists);
        assert!(item_exists);
        store
            .delete_pattern_bounded("usage:records:item:cancelled", None)
            .await
            .unwrap();
    }

    // ---- 账号被动质量采样：纯逻辑单元测试（不依赖 Redis） ----

    #[test]
    fn account_quality_decode_rejects_corrupt_payloads_as_neutral() {
        // 质量数据是调度优化项而非可用性依赖项，任何损坏都必须退化为 None，
        // 由调用方按中性值处理，绝不能让它影响主请求。
        for raw in [
            "",
            "not json",
            "[1,2,3]",
            "\"a string\"",
            "123",
            "null",
            "{\"recent_error_rate\":",
        ] {
            assert!(
                decode_account_quality_state(raw).is_none(),
                "损坏载荷必须解析为 None: {raw:?}"
            );
        }
    }

    #[test]
    fn account_quality_decode_clamps_and_drops_invalid_fields() {
        // 越界失败率被夹紧，负数/非有限延迟被丢弃为 None 而不是变成 0——
        // 0 毫秒延迟会被评分器当成"极快"，是危险的误判方向。
        let state = decode_account_quality_state(
            r#"{
                "recent_error_rate": 7.5,
                "ttft_ewma_ms": -3.0,
                "latency_ewma_ms": 1800.5,
                "sample_count": 42,
                "probation_until_ms": 0,
                "probation_level": 2,
                "degrade_window_sample_count": 12,
                "degrade_window_failure_count": 7,
                "degrade_window_started_at_ms": 1000
            }"#,
        )
        .expect("合法 JSON 对象应能解析");

        assert_eq!(state.recent_error_rate, 1.0, "失败率必须夹紧到 1.0");
        assert_eq!(state.ttft_ewma_ms, None, "负首字必须丢弃而非置 0");
        assert_eq!(state.latency_ewma_ms, Some(1800.5));
        assert_eq!(state.sample_count, 42);
        assert_eq!(state.probation_until_ms, None, "0 不是有效避让时间戳");
        assert_eq!(state.probation_level, 2);
        assert_eq!(state.degrade_window_sample_count, 12);
        assert_eq!(state.degrade_window_failure_count, 7);
        assert_eq!(state.degrade_window_started_at_ms, Some(1000));

        let negative = decode_account_quality_state(r#"{"recent_error_rate": -2.0}"#)
            .expect("合法 JSON 对象应能解析");
        assert_eq!(negative.recent_error_rate, 0.0);

        // 缺失字段一律走中性默认值，不应报错。
        let empty = decode_account_quality_state("{}").expect("空对象应能解析");
        assert_eq!(empty, AccountQualityState::default());
    }

    #[test]
    fn account_quality_sample_threshold_guards_cold_start() {
        // 样本不足时不得参与质量评分，否则一两次抖动就能把账号打下去。
        let state = AccountQualityState {
            sample_count: 4,
            ..Default::default()
        };
        assert!(!state.has_enough_samples(5));
        assert!(state.has_enough_samples(4));

        // min_samples 配成 0 时按 1 处理：零样本永远不参与评分。
        let cold = AccountQualityState::default();
        assert!(!cold.has_enough_samples(0));
        assert!(
            AccountQualityState {
                sample_count: 1,
                ..Default::default()
            }
            .has_enough_samples(0)
        );
    }

    #[test]
    fn account_quality_probation_window_is_exclusive_at_expiry() {
        let state = AccountQualityState {
            probation_until_ms: Some(1_000),
            ..Default::default()
        };
        assert!(state.is_in_probation(999));
        assert!(!state.is_in_probation(1_000), "到期瞬间即视为已恢复");
        assert!(!state.is_in_probation(1_001));
        assert!(!AccountQualityState::default().is_in_probation(1_000));
    }

    #[test]
    fn account_quality_recovery_ramp_is_linear_and_saturating() {
        // 避让到期后线性回流，避免高优先级账号恢复瞬间被重新打满。
        let state = AccountQualityState {
            probation_until_ms: Some(1_000),
            probation_cleared_at_ms: Some(1_000),
            ..Default::default()
        };

        assert_eq!(state.recovery_progress(999, 100), 1.0, "避让期内不参与爬坡");
        assert_eq!(state.recovery_progress(1_000, 100), 0.0);
        assert!((state.recovery_progress(1_050, 100) - 0.5).abs() < 1e-9);
        assert_eq!(state.recovery_progress(1_100, 100), 1.0);
        assert_eq!(state.recovery_progress(9_999, 100), 1.0, "爬坡完成后不回退");

        // ramp 关闭（<=0）时直接全量恢复。
        assert_eq!(state.recovery_progress(1_000, 0), 1.0);
        assert_eq!(state.recovery_progress(1_000, -5), 1.0);

        // 从未避让过的账号不应被爬坡罚分。
        assert_eq!(
            AccountQualityState::default().recovery_progress(1_000, 100),
            1.0
        );
    }

    #[test]
    fn account_quality_key_is_namespaced_per_pool() {
        assert_eq!(account_quality_key(7), "account:7:quality");
        assert_ne!(account_quality_key(7), account_quality_key(8));
    }

    #[test]
    fn claude_account_capacity_keys_preserve_existing_redis_namespace() {
        assert_eq!(
            account_global_queue_key(Platform::Claude),
            "account:global:queue_leases:v1"
        );
        let pool = account_in_flight_keys(Platform::Claude, 7);
        assert_eq!(pool.last_seen, "account:inflight:7:last_seen");
        assert_eq!(pool.acquired, "account:inflight:7:acquired");
        assert_eq!(pool.released, "account:inflight:7:released");
        let global = account_global_in_flight_keys(Platform::Claude);
        assert_eq!(global.last_seen, "account:global:inflight:last_seen");
        assert_eq!(global.acquired, "account:global:inflight:acquired");
        assert_eq!(global.released, "account:global:inflight:released");
    }

    // ---- 账号被动质量采样：Redis Lua 往返测试 ----

    #[tokio::test]
    async fn redis_quality_state_migrates_to_fields_and_preserves_longer_ttl() {
        let Some(config) = test_config() else {
            eprintln!("跳过 Redis 集成测试：未设置 CLAUDE_POOL_TEST_REDIS_URL");
            return;
        };

        let store = RedisStore::connect(&config).await.unwrap();
        let pool_id = 7;
        let key = store.key(account_quality_key(pool_id));
        let mut manager = store.quality_sample_manager();
        let legacy = serde_json::json!({
            "recent_error_rate": 0.4,
            "ttft_ewma_ms": 100.0,
            "latency_ewma_ms": 400.0,
            "sample_count": 8,
            "probation_until_ms": 1_000_000,
            "probation_level": 3,
            "probation_cleared_at_ms": 1_000_000,
            "degrade_window_sample_count": 5,
            "degrade_window_failure_count": 2,
            "degrade_window_started_at_ms": 1000
        });
        let _: () = manager.set_ex(&key, legacy.to_string(), 600).await.unwrap();

        let sampled = store
            .record_account_quality_sample(
                pool_id,
                true,
                Some(200),
                Some(500),
                0.5,
                StdDuration::from_secs(30),
            )
            .await
            .unwrap();
        assert_eq!(sampled.recent_error_rate, 0.2);
        assert_eq!(sampled.ttft_ewma_ms, Some(150.0));
        assert_eq!(sampled.latency_ewma_ms, Some(450.0));
        assert_eq!(sampled.sample_count, 9);
        assert_eq!(sampled.probation_until_ms, Some(1_000_000));
        assert_eq!(sampled.probation_level, 3);
        assert_eq!(sampled.degrade_window_sample_count, 6);
        assert_eq!(sampled.degrade_window_failure_count, 2);

        let kind: String = redis::cmd("TYPE")
            .arg(&key)
            .query_async(&mut manager)
            .await
            .unwrap();
        assert_eq!(kind, "hash");
        let fields: HashMap<String, String> = redis::cmd("HGETALL")
            .arg(&key)
            .query_async(&mut manager)
            .await
            .unwrap();
        assert_eq!(fields.get("sample_count").map(String::as_str), Some("9"));
        assert_eq!(fields.get("probation_level").map(String::as_str), Some("3"));
        let ttl_ms: i64 = redis::cmd("PTTL")
            .arg(&key)
            .query_async(&mut manager)
            .await
            .unwrap();
        assert!(ttl_ms > 30_000, "legacy longer TTL must survive migration");

        store
            .mark_account_probation_with_reset(
                pool_id,
                2_000_000,
                4,
                StdDuration::from_secs(10),
                false,
            )
            .await
            .unwrap();
        let updated: HashMap<String, String> = redis::cmd("HGETALL")
            .arg(&key)
            .query_async(&mut manager)
            .await
            .unwrap();
        assert_eq!(
            updated.get("probation_until_ms").map(String::as_str),
            Some("2000000")
        );
        assert_eq!(updated.get("sample_count").map(String::as_str), Some("9"));
        let ttl_ms: i64 = redis::cmd("PTTL")
            .arg(&key)
            .query_async(&mut manager)
            .await
            .unwrap();
        assert!(
            ttl_ms > 30_000,
            "probation update must not shorten the longer state TTL"
        );
        let _: usize = store
            .del_many(&[account_quality_key(pool_id)])
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn redis_account_queue_admission_and_renewal_only_update_their_own_lease() {
        let Some(config) = test_config() else {
            eprintln!("跳过 Redis 集成测试：未设置 CLAUDE_POOL_TEST_REDIS_URL");
            return;
        };

        let store = RedisStore::connect(&config).await.unwrap();
        let queue_key = store.key(account_global_queue_key(Platform::Claude));
        assert!(
            store
                .try_enter_account_dispatch_queue(Platform::Claude, "earlier-waiter", 2, 60)
                .await
                .unwrap()
        );
        let mut manager = store.scheduler_capacity_manager();
        let earlier_before: f64 = redis::cmd("ZSCORE")
            .arg(&queue_key)
            .arg("earlier-waiter")
            .query_async(&mut manager)
            .await
            .unwrap();

        assert!(
            store
                .try_enter_account_dispatch_queue(Platform::Claude, "later-waiter", 2, 120)
                .await
                .unwrap()
        );
        let earlier_after_admission: f64 = redis::cmd("ZSCORE")
            .arg(&queue_key)
            .arg("earlier-waiter")
            .query_async(&mut manager)
            .await
            .unwrap();
        let later_before_renewal: f64 = redis::cmd("ZSCORE")
            .arg(&queue_key)
            .arg("later-waiter")
            .query_async(&mut manager)
            .await
            .unwrap();
        assert_eq!(earlier_before, earlier_after_admission);
        assert!(later_before_renewal > earlier_after_admission);

        assert!(
            store
                .renew_account_dispatch_queue(Platform::Claude, "earlier-waiter", 180)
                .await
                .unwrap(),
            "an unbounded waiter must be able to renew its own lease"
        );
        let earlier_after_renewal: f64 = redis::cmd("ZSCORE")
            .arg(&queue_key)
            .arg("earlier-waiter")
            .query_async(&mut manager)
            .await
            .unwrap();
        let later_after_renewal: f64 = redis::cmd("ZSCORE")
            .arg(&queue_key)
            .arg("later-waiter")
            .query_async(&mut manager)
            .await
            .unwrap();
        assert!(earlier_after_renewal > earlier_after_admission);
        assert_eq!(later_before_renewal, later_after_renewal);
        assert!(
            !store
                .renew_account_dispatch_queue(Platform::Claude, "missing-waiter", 180)
                .await
                .unwrap()
        );

        assert!(
            store
                .leave_account_dispatch_queue(Platform::Claude, "earlier-waiter")
                .await
                .unwrap()
        );
        assert!(
            store
                .leave_account_dispatch_queue(Platform::Claude, "later-waiter")
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn g5_redis_records_platform_filters_before_paging_and_reuses_snapshot_safely() {
        use crate::platform::Platform;
        use crate::usage::{UsageRecord, UsageRecordQuery};
        let Some(config) = test_config() else {
            eprintln!("跳过 Redis 集成测试：未设置 CLAUDE_POOL_TEST_REDIS_URL");
            return;
        };
        let store = RedisStore::connect(&config).await.unwrap();
        let now = Utc::now();
        for (index, platform) in [
            Platform::Claude,
            Platform::Gemini,
            Platform::Claude,
            Platform::Gemini,
        ]
        .into_iter()
        .enumerate()
        {
            let mut value = serde_json::json!({
                "platform":platform,"id":format!("g5-{index}"),"createdAt":(now + chrono::Duration::seconds(index as i64)).to_rfc3339(),
                "endpoint":"/claude/v1/v1beta/models/same-model:generateContent","stream":false,"model":"same-model","requestApiKeyId":"same-key",
                "status":"success","usageSource":"upstream_metadata","totalInputTokens":10,"compatInputTokens":10,"billableInputTokens":10,"outputTokens":2,"cacheReadInputTokens":0,
                "cacheCreationInputTokens":0,"cacheCreation5mInputTokens":0,"cacheCreation1hInputTokens":0,"durationMs":30,"simulated":false,"externalAttempts":[]
            });
            if index == 0 {
                value.as_object_mut().unwrap().remove("platform");
            }
            let record: UsageRecord = serde_json::from_value(value).unwrap();
            assert!(store.record_usage_summary(&record).await.unwrap());
            if index == 0 {
                let mut old = serde_json::to_value(&record).unwrap();
                old.as_object_mut().unwrap().remove("platform");
                let mut manager = store.manager.clone();
                let _: () = manager
                    .set(
                        store.key(usage_record_key(&usage_dimension_hash("g5-0"))),
                        old.to_string(),
                    )
                    .await
                    .unwrap();
            }
        }
        let query = |platform| UsageRecordQuery {
            platform,
            model: Some("same-model".into()),
            request_api_key_id: Some("same-key".into()),
            route: Some("/claude/v1".into()),
            ..Default::default()
        };
        for platform in [Platform::Gemini, Platform::Claude, Platform::Gemini] {
            let ids = if platform == Platform::Gemini {
                ["g5-3", "g5-1"]
            } else {
                ["g5-2", "g5-0"]
            };
            for page in 1..=2 {
                let result = store
                    .usage_records_page(query(Some(platform)), page, 1)
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(result.records[0].id, ids[page - 1]);
                assert_eq!(result.has_next, page == 1);
                assert_eq!(result.records[0].platform, platform);
            }
        }
        let all = store
            .usage_records_page(query(None), 1, 10)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(all.records.len(), 4);
        let result = store
            .usage_records_page(
                UsageRecordQuery {
                    request_id: Some("g5-0".into()),
                    platform: Some(Platform::Gemini),
                    ..Default::default()
                },
                1,
                1,
            )
            .await
            .unwrap()
            .unwrap();
        assert!(result.records.is_empty());
        let result = store
            .usage_records_page(
                UsageRecordQuery {
                    request_id: Some("g5-0".into()),
                    platform: Some(Platform::Claude),
                    ..Default::default()
                },
                1,
                1,
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(result.records[0].id, "g5-0");
        let result = store
            .usage_records_page(
                UsageRecordQuery {
                    route: Some("/claude".into()),
                    ..query(Some(Platform::Gemini))
                },
                1,
                10,
            )
            .await
            .unwrap()
            .unwrap();
        assert!(result.records.is_empty());
        let cleanup = store.delete_pattern_bounded("*", None).await.unwrap();
        assert!(!cleanup.cancelled);
        assert_eq!(redis_matching_key_count(&store, "*").await, 0);
    }
}

#[cfg(test)]
#[path = "capacity_platform_g2_tests.rs"]
mod capacity_platform_g2_tests;

#[cfg(test)]
mod usage_cleanup_platform_tests;
