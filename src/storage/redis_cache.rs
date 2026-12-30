use std::collections::{HashMap, HashSet};
use std::sync::Arc;
#[cfg(test)]
use std::sync::atomic::AtomicU64;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::time::Duration as StdDuration;

use chrono::{DateTime, Duration as ChronoDuration, Timelike, Utc};
use redis::aio::{ConnectionManager, PubSub};
use redis::{AsyncCommands, ToRedisArgs};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::Semaphore;

use crate::anthropic::usage::{
    REALTIME_USAGE_WINDOW_SECS, UsageAggregate, UsageBreakdownItem, UsageDashboardResponse,
    UsageDashboardSeries, UsageDashboardSummary, UsageDashboardTop, UsageDashboardWindow,
    UsageDashboardWindowSpec, UsageExternalPoolBillingByPool, UsageExternalPoolBillingSummary,
    UsageRealtimeStats, UsageRecord, UsageRecordQuery, UsageRecordStatus, UsageRecordsPageResult,
    UsageRouteKind, UsageSeriesPoint, UsageSource, UsageSummary, UsageTopAggregate,
    usage_dashboard_daily_windows, usage_dashboard_hourly_windows, usage_dashboard_timezone,
    usage_dashboard_windows,
};
use crate::model::config::{
    Config, MAX_TOKEN_REFRESH_BURST, MAX_TOKEN_REFRESH_MAX_RPM, MIN_TOKEN_REFRESH_BURST,
    MIN_TOKEN_REFRESH_MAX_RPM, RedisConfig,
};

const REDIS_PATTERN_DELETE_SCAN_COUNT: usize = 128;
const REDIS_PATTERN_DELETE_COMMAND_KEY_LIMIT: usize = 64;
const REDIS_PATTERN_DELETE_MAX_PASSES: usize = 8;
const EXTERNAL_POOL_PENDING_LEASE_TOMBSTONE_TTL_MILLIS: i64 = 5 * 60 * 1_000;
const EXTERNAL_POOL_COORDINATOR_EPOCH_KEY: &str = "external_pool:coordinator:coordination_epoch";
const EXTERNAL_POOL_COORDINATOR_RECOVERY_KEY: &str = "external_pool:coordinator:recovery_until";
const EXTERNAL_POOL_DATA_GENERATION_KEY: &str = "external_pool:data:generation";
/// Lua 侧在遇到非预期 Redis 类型时回填的哨兵值。
const INVALID_REDIS_TYPE_SENTINEL: &str = "__kiro_rs_invalid_redis_type__";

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

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SchedulerSessionBinding {
    pub credential_id: u64,
    pub last_used_at: DateTime<Utc>,
    pub soft_failure_count: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SchedulerCooldownState {
    pub until_ms: i64,
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

impl SchedulerCooldownState {
    fn from_redis_snapshot(raw: &str, clock_offset_ms: i64, local_now: i64) -> Option<Self> {
        let mut state: Self = serde_json::from_str(raw).ok()?;
        state.until_ms = state.until_ms.saturating_add(clock_offset_ms);
        (state.until_ms > local_now).then_some(state)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct SchedulerHealthState {
    pub transient_failure_streak: u32,
    pub recent_error_rate: f64,
    pub latency_ewma_ms: Option<f64>,
    pub last_error_kind: Option<String>,
    pub last_error_reason: Option<String>,
    pub last_error_at_ms: Option<i64>,
    pub probation_until_ms: Option<i64>,
    pub selection_count: u64,
    pub recent_selection_count_10s: u32,
    pub recent_selection_count_60s: u32,
    pub recent_selection_count_5m: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchedulerInFlightLease {
    pub id: u64,
    pub acquired_at_ms: i64,
    pub last_seen_at_ms: i64,
    pub kind: String,
    pub weight_units: u32,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct SchedulerCredentialState {
    pub cooldown: Option<SchedulerCooldownState>,
    pub health: SchedulerHealthState,
    pub model_states: Vec<SchedulerModelState>,
    pub rate_limit_available_at_ms: Option<i64>,
    pub in_flight_leases: Vec<SchedulerInFlightLease>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct SchedulerModelState {
    pub model: String,
    pub cooldown: Option<SchedulerCooldownState>,
    pub health: SchedulerHealthState,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SchedulerGlobalCapacityState {
    pub in_flight_requests: u32,
    pub queued_requests: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SchedulerSelectionReservation {
    Recorded {
        health: SchedulerHealthState,
        rate_limit_available_at_ms: Option<i64>,
    },
    RateLimited {
        retry_after_ms: u64,
        rate_limit_available_at_ms: i64,
    },
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SchedulerSelectionReservationWire {
    status: String,
    #[serde(default)]
    health: Option<SchedulerHealthState>,
    #[serde(default)]
    retry_after_ms: Option<u64>,
    #[serde(default)]
    rate_limit_available_at_ms: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RedisRefreshFailureStage {
    Validation,
    RequestSend,
    ResponseHeaders,
    ResponseBody,
    ResponseStatus,
    ResponseDecode,
    ResponseValidate,
    Coordination,
    Persistence,
    Internal,
}

impl RedisRefreshFailureStage {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Validation => "validation",
            Self::RequestSend => "request_send",
            Self::ResponseHeaders => "response_headers",
            Self::ResponseBody => "response_body",
            Self::ResponseStatus => "response_status",
            Self::ResponseDecode => "response_decode",
            Self::ResponseValidate => "response_validate",
            Self::Coordination => "coordination",
            Self::Persistence => "persistence",
            Self::Internal => "internal",
        }
    }

    fn parse(value: &str) -> anyhow::Result<Self> {
        match value {
            "validation" => Ok(Self::Validation),
            "request_send" => Ok(Self::RequestSend),
            "response_headers" => Ok(Self::ResponseHeaders),
            "response_body" => Ok(Self::ResponseBody),
            "response_status" => Ok(Self::ResponseStatus),
            "response_decode" => Ok(Self::ResponseDecode),
            "response_validate" => Ok(Self::ResponseValidate),
            "coordination" => Ok(Self::Coordination),
            "persistence" => Ok(Self::Persistence),
            "internal" => Ok(Self::Internal),
            _ => anyhow::bail!("Redis returned an unknown token refresh failure stage"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RedisRefreshFailureKind {
    InvalidGrant,
    CredentialAuth,
    RateLimited,
    UpstreamUnavailable,
    Network,
    Timeout,
    Protocol,
    Oversize,
    MalformedResponse,
    MissingToken,
    InvalidConfiguration,
    Coordination,
    Persistence,
    Internal,
}

impl RedisRefreshFailureKind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::InvalidGrant => "invalid_grant",
            Self::CredentialAuth => "credential_auth",
            Self::RateLimited => "rate_limited",
            Self::UpstreamUnavailable => "upstream_unavailable",
            Self::Network => "network",
            Self::Timeout => "timeout",
            Self::Protocol => "protocol",
            Self::Oversize => "oversize",
            Self::MalformedResponse => "malformed_response",
            Self::MissingToken => "missing_token",
            Self::InvalidConfiguration => "invalid_configuration",
            Self::Coordination => "coordination",
            Self::Persistence => "persistence",
            Self::Internal => "internal",
        }
    }

    fn parse(value: &str) -> anyhow::Result<Self> {
        match value {
            "invalid_grant" => Ok(Self::InvalidGrant),
            "credential_auth" => Ok(Self::CredentialAuth),
            "rate_limited" => Ok(Self::RateLimited),
            "upstream_unavailable" => Ok(Self::UpstreamUnavailable),
            "network" => Ok(Self::Network),
            "timeout" => Ok(Self::Timeout),
            "protocol" => Ok(Self::Protocol),
            "oversize" => Ok(Self::Oversize),
            "malformed_response" => Ok(Self::MalformedResponse),
            "missing_token" => Ok(Self::MissingToken),
            "invalid_configuration" => Ok(Self::InvalidConfiguration),
            "coordination" => Ok(Self::Coordination),
            "persistence" => Ok(Self::Persistence),
            "internal" => Ok(Self::Internal),
            _ => anyhow::bail!("Redis returned an unknown token refresh failure kind"),
        }
    }
}

/// Secret-free closed representation of one refresh failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RedisRefreshFailure {
    pub(crate) stage: RedisRefreshFailureStage,
    pub(crate) kind: RedisRefreshFailureKind,
    pub(crate) status: Option<u16>,
    pub(crate) retry_after: Option<StdDuration>,
    pub(crate) send_committed: bool,
    pub(crate) health_action_required: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RedisRefreshFailureOutcome {
    pub(crate) generation: u64,
    pub(crate) failure: RedisRefreshFailure,
    pub(crate) retry_at_epoch_ms: i64,
    pub(crate) consecutive_failures: u8,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RedisRefreshLease {
    pub(crate) credential_id: u64,
    pub(crate) generation: u64,
    pub(crate) owner: String,
    pub(crate) identity: [u8; 32],
    pub(crate) prior_failure_streak: u8,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RedisRefreshHealthClaim {
    pub(crate) generation: u64,
    pub(crate) token: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RedisRefreshBegin {
    Leader(RedisRefreshLease),
    Wait {
        generation: Option<u64>,
        poll_after: StdDuration,
    },
    Replay {
        outcome: RedisRefreshFailureOutcome,
        health_claim: Option<RedisRefreshHealthClaim>,
    },
    Succeeded {
        generation: u64,
        storage_revision: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RedisRefreshFailureCommit {
    pub(crate) outcome: RedisRefreshFailureOutcome,
    pub(crate) health_claim: Option<RedisRefreshHealthClaim>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TokenRefreshBucketDecision {
    pub(crate) admitted: bool,
    pub(crate) retry_after: Option<StdDuration>,
    pub(crate) remaining_milli_tokens: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExternalPoolCapacityState {
    pub pool_in_flight_requests: u32,
    pub global_in_flight_requests: u32,
}

/// 外部池质量采样的调参项。
///
/// 这三个值都来自运行时配置而非单次请求，打包传递可以让采样入口的签名
/// 只保留「这次请求发生了什么」，避免调用点把一串裸标量排错顺序。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ExternalPoolQualitySampleTuning {
    /// 失败率/延迟 EWMA 的平滑系数。
    pub alpha: f64,
    /// 质量状态在 Redis 中的存活时长。
    pub ttl: StdDuration,
    /// 劣化判定窗口；`ZERO` 表示不维护独立窗口。
    pub degrade_window: StdDuration,
}

/// 外部池被动质量采样状态。
///
/// 全部字段都来自真实用户请求，不做任何主动探测。该状态只在 Redis 中保存
/// 短窗口数据，实例重启或 Redis 清空后重新累积；调度器读取失败时必须退化为
/// 中性值，不得阻塞主请求。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ExternalPoolQualityState {
    /// 失败率 EWMA，范围 `0.0..=1.0`。
    pub recent_error_rate: f64,
    /// 首字延迟 EWMA（毫秒）。仅流式请求有值。
    pub ttft_ewma_ms: Option<f64>,
    /// 总耗时 EWMA（毫秒）。
    pub latency_ewma_ms: Option<f64>,
    /// 累计样本数，用于 `quality_min_samples` 门槛判断。
    pub sample_count: u64,
    /// 临时避让到期时间（epoch 毫秒）。
    pub probation_until_ms: Option<i64>,
    /// 连续进入避让的次数，用于指数退避。
    pub probation_level: u32,
    /// 避让到期时间戳（epoch 毫秒），用于恢复爬坡线性衰减。
    pub probation_cleared_at_ms: Option<i64>,
    /// 当前劣化判定窗口内的样本数。
    ///
    /// 该窗口与质量样本 TTL 分离：TTL 决定调度评分数据保留多久，
    /// 窗口只用于判断“失败是否持续发生”，避免很久以前的失败在新一轮
    /// 请求到来时立即触发再次避让。
    pub degrade_window_sample_count: u64,
    /// 当前劣化判定窗口内的失败数。
    pub degrade_window_failure_count: u64,
    /// 当前劣化判定窗口起点（epoch 毫秒）。
    pub degrade_window_started_at_ms: Option<i64>,
}

impl ExternalPoolQualityState {
    /// 样本是否足够参与质量评分。
    pub fn has_enough_samples(&self, min_samples: u64) -> bool {
        self.sample_count >= min_samples.max(1)
    }

    /// 当前是否处于临时避让。
    pub fn is_in_probation(&self, now_ms: i64) -> bool {
        self.probation_until_ms
            .is_some_and(|until_ms| until_ms > now_ms)
    }

    /// 恢复爬坡进度：`0.0` 表示刚恢复，`1.0` 表示完全恢复。
    ///
    /// 避让到期后不立刻全量回流，避免高优先级池恢复后瞬间被打满。
    pub fn recovery_progress(&self, now_ms: i64, ramp_ms: i64) -> f64 {
        if ramp_ms <= 0 || self.is_in_probation(now_ms) {
            return 1.0;
        }
        match self.probation_cleared_at_ms {
            Some(cleared_at_ms) => {
                let elapsed = now_ms.saturating_sub(cleared_at_ms);
                if elapsed >= ramp_ms {
                    1.0
                } else {
                    (elapsed as f64 / ramp_ms as f64).clamp(0.0, 1.0)
                }
            }
            None => 1.0,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ExternalPoolCoordinatorSnapshot {
    pub capacity: ExternalPoolCapacityState,
    pub cooldown_values: Vec<Option<String>>,
    pub cooldown_ttls: Vec<Option<StdDuration>>,
    pub transient_failure_streak: u32,
    pub transient_failure_ttl: Option<StdDuration>,
    /// 被动质量采样状态；Redis 中无记录或解析失败时为 `None`（中性值）。
    pub quality: Option<ExternalPoolQualityState>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalPoolCoordinatorSnapshotRequest {
    pub pool_id: u64,
    pub cooldown_keys: Vec<String>,
    pub transient_failure_key: String,
    /// 质量状态键；为空表示本次不读取质量数据（例如测试或诊断调用）。
    pub quality_key: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExternalPoolLeaseAcquireResult {
    Acquired {
        lease_id: String,
        pool_in_flight_requests: u32,
        global_in_flight_requests: u32,
    },
    Released,
    PoolCooldown {
        remaining: Option<StdDuration>,
    },
    ModelCooldown {
        remaining: Option<StdDuration>,
    },
    PoolCapacityFull {
        in_flight_requests: u32,
    },
    GlobalCapacityFull {
        in_flight_requests: u32,
    },
    CoordinatorEpochMismatch {
        coordination_epoch: String,
    },
    CoordinatorRecovering {
        coordination_epoch: String,
        remaining: StdDuration,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalPoolLeaseReleaseRequest {
    pub pool_id: u64,
    pub lease_id: String,
    pub pending: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ExternalPoolLeaseReleaseResult {
    pub completed: bool,
    pub removed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExternalPoolCoordinatorGuardState {
    Ready {
        coordination_epoch: String,
    },
    EpochMismatch {
        coordination_epoch: String,
    },
    Recovering {
        coordination_epoch: String,
        remaining: StdDuration,
    },
}

#[derive(Debug, Clone)]
pub struct ExternalPoolCoordinatorGuardError {
    pub state: ExternalPoolCoordinatorGuardState,
}

impl std::fmt::Display for ExternalPoolCoordinatorGuardError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.state {
            ExternalPoolCoordinatorGuardState::Ready { .. } => {
                formatter.write_str("external pool coordinator guard is ready")
            }
            ExternalPoolCoordinatorGuardState::EpochMismatch { .. } => {
                formatter.write_str("external pool coordinator Redis epoch requires reconciliation")
            }
            ExternalPoolCoordinatorGuardState::Recovering { remaining, .. } => write!(
                formatter,
                "external pool coordinator is recovering for {}ms",
                remaining.as_millis().max(1)
            ),
        }
    }
}

impl std::error::Error for ExternalPoolCoordinatorGuardError {}

#[derive(Debug, Clone)]
struct RedisExternalPoolIndexItem {
    id: String,
    label: String,
}

#[derive(Debug, Default)]
struct DashboardBucketCache {
    buckets: HashMap<String, HashMap<String, String>>,
}

impl DashboardBucketCache {
    fn sum_bucket(
        &self,
        dimension: &str,
        key: &str,
        spec: &UsageDashboardWindowSpec,
    ) -> HashMap<String, String> {
        let epochs = usage_dashboard_hour_epochs(spec.from, spec.to);
        sum_usage_hash_refs(epochs.iter().filter_map(|epoch| {
            self.buckets
                .get(&usage_dashboard_bucket_key(dimension, key, *epoch))
        }))
    }

    fn high_cache_requests(
        &self,
        spec: &UsageDashboardWindowSpec,
        high_cache_threshold: i32,
    ) -> usize {
        usage_dashboard_hour_epochs(spec.from, spec.to)
            .iter()
            .filter_map(|epoch| {
                self.buckets
                    .get(&usage_dashboard_cache_read_bucket_key(*epoch))
            })
            .flat_map(|bucket| bucket.iter())
            .filter_map(|(tokens, requests)| {
                let tokens = tokens.parse::<i32>().ok()?;
                let requests = requests.parse::<usize>().ok()?;
                (tokens >= high_cache_threshold).then_some(requests)
            })
            .sum()
    }
}

#[derive(Clone)]
pub struct RedisStore {
    client: redis::Client,
    manager: ConnectionManager,
    scheduler_manager: ConnectionManager,
    scheduler_capacity_manager: ConnectionManager,
    quality_sample_manager: ConnectionManager,
    role: RedisStoreRole,
    usage_summary_write_gate: Arc<Semaphore>,
    key_prefix: String,
    usage_cleanup_watermark_micros: Arc<AtomicI64>,
    #[cfg(test)]
    external_pool_hot_path_round_trips: Arc<AtomicU64>,
    #[cfg(test)]
    usage_summary_write_round_trips: Arc<AtomicU64>,
    #[cfg(test)]
    scheduler_state_round_trips: Arc<AtomicU64>,
    #[cfg(test)]
    scheduler_state_delay_millis: Arc<AtomicU64>,
    #[cfg(test)]
    scheduler_queue_admit_delay_millis: Arc<AtomicU64>,
    #[cfg(test)]
    scheduler_queue_renew_delay_millis: Arc<AtomicU64>,
    #[cfg(test)]
    scheduler_test_credential_full_outcomes: Arc<AtomicU64>,
    #[cfg(test)]
    scheduler_test_rate_limited_outcomes: Arc<AtomicU64>,
    #[cfg(test)]
    scheduler_test_fence_reply_delay_millis: Arc<AtomicU64>,
    #[cfg(test)]
    scheduler_test_cooldown_fence_outcomes: Arc<AtomicU64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RedisStoreRole {
    Business,
    Observability,
}

const USAGE_SUMMARY_TOTALS_KEY: &str = "usage:summary:totals";
const USAGE_SUMMARY_CACHE_READ_KEY: &str = "usage:summary:cache_read";
const USAGE_SUMMARY_CACHE_READ_INDEX_KEY: &str = "usage:summary:cache_read:index";
const USAGE_SUMMARY_TOP_CREDENTIALS_KEY: &str = "usage:summary:top:credentials";
const USAGE_SUMMARY_TOP_CONVERSATIONS_KEY: &str = "usage:summary:top:conversations";
const USAGE_REALTIME_BUCKET_TTL_SECS: usize = REALTIME_USAGE_WINDOW_SECS as usize * 3;
const USAGE_SUMMARY_SEEN_TTL_SECS: usize = 60 * 60;
const USAGE_DASHBOARD_BUCKET_TTL_SECS: usize = 35 * 24 * 60 * 60;
const USAGE_DASHBOARD_TOP_MODELS_KEY: &str = "usage:dashboard:top:models";
const USAGE_DASHBOARD_TOP_CREDENTIALS_KEY: &str = "usage:dashboard:top:credentials";
const USAGE_DASHBOARD_TOP_ENDPOINTS_KEY: &str = "usage:dashboard:top:endpoints";
const USAGE_DASHBOARD_TOP_ERRORS_KEY: &str = "usage:dashboard:top:errors";
const USAGE_DASHBOARD_TOP_EXTERNAL_POOLS_KEY: &str = "usage:dashboard:top:external_pools";
const USAGE_DASHBOARD_EXTERNAL_POOL_LIMIT: isize = 19;
const USAGE_RECORDS_INDEX_KEY: &str = "usage:records:index";
const USAGE_RECORDS_TTL_SECS: usize = 35 * 24 * 60 * 60;
const USAGE_RECORDS_MAX_CACHED: usize = 100_000;
const DEFAULT_USAGE_SUMMARY_WRITE_PERMITS: usize = 1;
const SCHEDULER_STATE_BATCH_SIZE: usize = 16;
/// 本地凭据 in-flight lease 的 release 墓碑存活时间。墓碑只用于拦截本实例已放弃、但在 Redis 上
/// 迟到成功的 acquire；lease_id 来自本实例的命名空间计数器，墓碑不需要跨版本共享。
const SCHEDULER_RELEASED_LEASE_TOMBSTONE_TTL_SECS: i64 = 120;
/// 每次写会话绑定时，从 `scheduler:sessions_by_credential:{id}` 中随机抽样检查的成员数。
///
/// 反向索引集合每次写入都会刷新整体 TTL，成员却不会随各自的 session key 过期而移除；只要凭据持续有
/// 流量，集合就会无限增长。每次写入最多新增 1 个成员，同时抽样 N 个成员并移除 session key 已不存在的
/// 死成员：稳态下死成员比例约为 1/N，集合大小约为存活会话数 × N/(N-1)。保持 SET 类型不变，
/// 新旧版本实例可以同时读写。
const SESSION_INDEX_PRUNE_SAMPLE: usize = 4;
/// 在已 SADD 本次成员之后执行的有界惰性清理。session key 由前缀与成员拼接，不在 KEYS 中：
/// 本项目只支持单机 Redis（见 external pool 协调相关注释），这三个脚本原本就用 ARGV 拼接
/// 反向索引 key，这里沿用同一约定。
/// 约定：ARGV[1] = 本次 session hash，`session_key_prefix`/`index_key`/`sample` 由调用脚本定义。
const SESSION_INDEX_PRUNE_LUA: &str = r#"
            for _, member in ipairs(redis.call('SRANDMEMBER', index_key, sample)) do
                if member ~= ARGV[1] and redis.call('EXISTS', session_key_prefix .. member) == 0 then
                    redis.call('SREM', index_key, member)
                end
            end
"#;
// 旧实例把应用时钟写入瞬态冷却的 until_ms，但 PX 一直是相对时长。
// 在同一 Lua 脚本中读取值和剩余 TTL，既兼容旧写入，也避免读到另一轮续期。
macro_rules! scheduler_cooldown_script {
    ($body:literal) => {
        concat!(
            r#"
    local clock = redis.call('TIME')
    local redis_now = tonumber(clock[1]) * 1000 + math.floor(tonumber(clock[2]) / 1000)
    local function read_cooldown(key)
        local raw = redis.call('GET', key)
        if not raw then return false, nil end
        local ok, state = pcall(cjson.decode, raw)
        local deadline = ok and type(state) == 'table' and state.until_ms
        if type(deadline) ~= 'number' or deadline ~= deadline or deadline < 0
            or deadline > 9007199254740991 or deadline ~= math.floor(deadline)
        then return raw, nil end
        -- Legacy transient failures always have a string reason. Bare deadlines
        -- keep their explicit expiry semantics, even when the key still has TTL.
        if type(state.reason) == 'string' and deadline > 0 then
            local ttl = redis.call('PTTL', key)
            if ttl >= 0 then
                state.until_ms = redis_now + math.max(1, ttl)
                if state.until_ms ~= deadline then raw = cjson.encode(state) end
            end
        end
        return raw, state
    end
"#,
            $body
        )
    };
}

const SCHEDULER_STATE_BATCH_SCRIPT: &str = scheduler_cooldown_script!(
    r#"
    -- 选择窗口分数由各实例本地时钟写入（record_scheduler_selection），这里仍用调用方本地时间计数；
    -- 跨实例时钟漂移对选择计数的影响是已知残留，in-flight lease 已统一改用 Redis TIME。
    local query_now = tonumber(ARGV[1])
    local values = {}
    local credentials = math.floor(#KEYS / 9)
    for index = 0, credentials - 1 do
        local base = index * 9
        local cooldown = read_cooldown(KEYS[base + 1])
        table.insert(values, cooldown)
        table.insert(values, redis.call('GET', KEYS[base + 2]))
        table.insert(values, redis.call('GET', KEYS[base + 3]))
        table.insert(values, redis.call('ZRANGE', KEYS[base + 4], 0, -1, 'WITHSCORES'))
        table.insert(values, redis.call('ZRANGE', KEYS[base + 5], 0, -1, 'WITHSCORES'))
        table.insert(values, redis.call('HGETALL', KEYS[base + 6]))
        table.insert(values, redis.call('HGETALL', KEYS[base + 7]))
        table.insert(values, redis.call('ZCOUNT', KEYS[base + 8], query_now - 10000, '+inf'))
        table.insert(values, redis.call('ZCOUNT', KEYS[base + 8], query_now - 60000, '+inf'))
        table.insert(values, redis.call('ZCOUNT', KEYS[base + 8], query_now - 300000, '+inf'))
        table.insert(values, redis.call('HGETALL', KEYS[base + 9]))
    end
    table.insert(values, redis_now)
    return values
"#
);
const SCHEDULER_MODEL_STATE_BATCH_SCRIPT: &str = scheduler_cooldown_script!(
    r#"
    local values = {}
    for index = 1, #KEYS, 2 do
        local cooldown = read_cooldown(KEYS[index])
        table.insert(values, cooldown)
        table.insert(values, redis.call('GET', KEYS[index + 1]))
    end
    return values
"#
);
const USAGE_CLEANUP_WATERMARK_KEY: &str = "usage:cleanup:soft_delete_cutoff_micros";
const USAGE_DERIVED_CACHE_INVALIDATED_KEY: &str = "usage:cleanup:derived_cache_invalidated";
const USAGE_RECORDS_TRIM_BATCH: usize = 512;
const USAGE_RECORDS_QUERY_SCAN_LIMIT: usize = 5_000;
const USAGE_CACHE_READ_INLINE_BUCKET_LIMIT: usize = 4_096;
const USAGE_CACHE_READ_INLINE_WARN_BUCKET_LIMIT: usize = 1_024;
const DISPATCH_QUEUE_PRUNE_AND_COUNT_SCRIPT: &str = r#"
    local now = redis.call('TIME')
    local now_ms = tonumber(now[1]) * 1000 + math.floor(tonumber(now[2]) / 1000)
    redis.call('ZREMRANGEBYSCORE', KEYS[1], '-inf', now_ms)
    return redis.call('ZCARD', KEYS[1])
"#;
const DISPATCH_QUEUE_ADMIT_SCRIPT: &str = r#"
    local max_queued = tonumber(ARGV[1])
    local ttl_ms = tonumber(ARGV[2]) * 1000
    local lease_id = ARGV[3]
    local now = redis.call('TIME')
    local now_ms = tonumber(now[1]) * 1000 + math.floor(tonumber(now[2]) / 1000)

    redis.call('ZREMRANGEBYSCORE', KEYS[1], '-inf', now_ms)
    if redis.call('ZSCORE', KEYS[1], lease_id) then
        return 1
    end

    local count = redis.call('ZCARD', KEYS[1])
    if max_queued > 0 and count >= max_queued then
        return 0
    end

    local expires_at_ms = now_ms + ttl_ms
    redis.call('ZADD', KEYS[1], expires_at_ms, lease_id)
    local latest = redis.call('ZREVRANGE', KEYS[1], 0, 0, 'WITHSCORES')
    if latest[2] then
        redis.call('PEXPIREAT', KEYS[1], math.ceil(tonumber(latest[2])))
    end
    return 1
"#;
const DISPATCH_QUEUE_RELEASE_SCRIPT: &str = r#"
    local removed = redis.call('ZREM', KEYS[1], ARGV[1])
    if redis.call('ZCARD', KEYS[1]) == 0 then
        redis.call('DEL', KEYS[1])
    end
    return removed
"#;
const DISPATCH_QUEUE_RENEW_SCRIPT: &str = r#"
    local ttl_ms = tonumber(ARGV[1]) * 1000
    local lease_id = ARGV[2]
    local now = redis.call('TIME')
    local now_ms = tonumber(now[1]) * 1000 + math.floor(tonumber(now[2]) / 1000)

    redis.call('ZREMRANGEBYSCORE', KEYS[1], '-inf', now_ms)
    if not redis.call('ZSCORE', KEYS[1], lease_id) then
        return 0
    end

    local expires_at_ms = now_ms + ttl_ms
    redis.call('ZADD', KEYS[1], 'XX', expires_at_ms, lease_id)
    local latest = redis.call('ZREVRANGE', KEYS[1], 0, 0, 'WITHSCORES')
    if latest[2] then
        redis.call('PEXPIREAT', KEYS[1], math.ceil(tonumber(latest[2])))
    end
    return 1
"#;
const TOKEN_REFRESH_LOCK_TTL_MS: u64 = 120_000;
const TOKEN_REFRESH_SUCCESS_TTL_MS: u64 = 15_000;
const TOKEN_REFRESH_FAILURE_RETENTION_MS: u64 = 60_000;
const TOKEN_REFRESH_OUTCOME_MAX_TTL_MS: u64 = 120_000;
const TOKEN_REFRESH_HEALTH_CLAIM_TTL_MS: u64 = 5_000;
const TOKEN_REFRESH_POLL_AFTER_MS: u64 = 500;
const TOKEN_REFRESH_NEGATIVE_BACKOFF_BASE_MS: u64 = 500;
const TOKEN_REFRESH_NEGATIVE_BACKOFF_MAX_MS: u64 = 30_000;
const TOKEN_REFRESH_NEGATIVE_RETRY_AFTER_MAX_MS: u64 = 60_000;
const TOKEN_REFRESH_NEGATIVE_STREAK_RESET_MS: u64 = 60_000;
const TOKEN_REFRESH_NEGATIVE_MAX_STREAK: u8 = 16;
const TOKEN_REFRESH_NEGATIVE_MIN_REPLAY_MS: u64 = TOKEN_REFRESH_POLL_AFTER_MS + 250;
const TOKEN_REFRESH_BUCKET_TOKEN_UNITS: u64 = 60_000;

const TOKEN_REFRESH_BEGIN_SCRIPT: &str = r#"
    local redis_time = redis.call('TIME')
    local now_ms = tonumber(redis_time[1]) * 1000 + math.floor(tonumber(redis_time[2]) / 1000)
    local owner = ARGV[1]
    local identity = ARGV[2]
    local lock_ttl_ms = tonumber(ARGV[3])
    local caller_can_claim_health = ARGV[4] == '1'
    local health_claim_token = ARGV[5]
    local health_claim_ttl_ms = tonumber(ARGV[6])
    local poll_after_ms = tonumber(ARGV[7])
    local streak_reset_ms = tonumber(ARGV[8])
    local observed_generation = tonumber(ARGV[9] or '0') or 0

    local state = redis.call('HGET', KEYS[2], 'state') or ''
    local stored_identity = redis.call('HGET', KEYS[2], 'identity') or ''
    local generation = tonumber(redis.call('HGET', KEYS[2], 'generation') or '0')

    if state == 'failed' and stored_identity == identity then
        local retry_at_ms = tonumber(redis.call('HGET', KEYS[2], 'retry_at_ms') or '0')
        if retry_at_ms > now_ms or (observed_generation > 0 and observed_generation == generation) then
            local claimed_token = ''
            local claim_until_ms = tonumber(redis.call('HGET', KEYS[2], 'health_claim_until_ms') or '0')
            local health_state = redis.call('HGET', KEYS[2], 'health_state') or 'none'
            if caller_can_claim_health and health_state ~= 'none' and health_state ~= 'applied'
                and (health_state == 'pending' or claim_until_ms <= now_ms) then
                claim_until_ms = now_ms + health_claim_ttl_ms
                redis.call('HSET', KEYS[2],
                    'health_state', 'claimed',
                    'health_claim_token', health_claim_token,
                    'health_claim_until_ms', tostring(claim_until_ms))
                claimed_token = health_claim_token
            end
            return {
                'replay', tostring(generation), '',
                redis.call('HGET', KEYS[2], 'stage') or '',
                redis.call('HGET', KEYS[2], 'kind') or '',
                redis.call('HGET', KEYS[2], 'status') or '',
                redis.call('HGET', KEYS[2], 'retry_after_ms') or '',
                redis.call('HGET', KEYS[2], 'send_committed') or '0',
                tostring(retry_at_ms),
                redis.call('HGET', KEYS[2], 'consecutive') or '1',
                claimed_token, tostring(claim_until_ms),
                redis.call('HGET', KEYS[2], 'health_action_required') or '0', ''
            }
        end
    elseif state == 'succeeded' and stored_identity == identity and ARGV[10] ~= '1' then
        return {
            'succeeded', tostring(generation), '', '', '', '', '', '', '', '', '', '',
            redis.call('HGET', KEYS[2], 'storage_revision') or '0', ''
        }
    elseif state == 'failed' and stored_identity ~= identity then
        local failure_fence = redis.call('HGET', KEYS[2], 'lock_fence') or ''
        if failure_fence ~= '' and redis.call('GET', KEYS[1]) == failure_fence then
            redis.call('DEL', KEYS[1])
        end
    end

    local acquired = redis.call('SET', KEYS[1], owner, 'NX', 'PX', lock_ttl_ms)
    if acquired then
        local prior_failure_streak = 0
        if state == 'failed' and stored_identity == identity then
            local previous_retry_at_ms = tonumber(redis.call('HGET', KEYS[2], 'retry_at_ms') or '0')
            if now_ms >= previous_retry_at_ms and now_ms - previous_retry_at_ms <= streak_reset_ms then
                prior_failure_streak = tonumber(redis.call('HGET', KEYS[2], 'consecutive') or '0')
            end
        end
        generation = generation + 1
        redis.call('DEL', KEYS[2])
        redis.call('HSET', KEYS[2],
            'schema', '1',
            'state', 'running',
            'generation', tostring(generation),
            'owner', owner,
            'identity', identity,
            'prior_consecutive', tostring(prior_failure_streak),
            'updated_at_ms', tostring(now_ms))
        redis.call('PEXPIRE', KEYS[2], lock_ttl_ms)
        return {
            'leader', tostring(generation), owner, '', '', '', '', '', '',
            tostring(prior_failure_streak), '', '', '', ''
        }
    end

    local lock_ttl_remaining_ms = tonumber(redis.call('PTTL', KEYS[1]) or '-1')
    if lock_ttl_remaining_ms > 0 then
        poll_after_ms = math.max(1, math.min(poll_after_ms, lock_ttl_remaining_ms))
    end
    return {'wait', tostring(generation), '', '', '', '', '', '', '', '', '', '', '', tostring(poll_after_ms)}
"#;

const TOKEN_REFRESH_COMPLETE_FAILURE_SCRIPT: &str = r#"
    local redis_time = redis.call('TIME')
    local now_ms = tonumber(redis_time[1]) * 1000 + math.floor(tonumber(redis_time[2]) / 1000)
    local owner = ARGV[1]
    local generation = ARGV[2]
    local identity = ARGV[3]
    if redis.call('GET', KEYS[1]) ~= owner
        or redis.call('HGET', KEYS[2], 'state') ~= 'running'
        or redis.call('HGET', KEYS[2], 'generation') ~= generation
        or redis.call('HGET', KEYS[2], 'owner') ~= owner
        or redis.call('HGET', KEYS[2], 'identity') ~= identity then
        return {'stale'}
    end

    local delay_ms = tonumber(ARGV[12])
    local retry_at_ms = now_ms + delay_ms
    local outcome_ttl_ms = tonumber(ARGV[13])
    local health_state = 'none'
    local claimed_token = ''
    local claim_until_ms = 0
    if ARGV[9] == '1' then
        health_state = 'pending'
        if ARGV[10] == '1' then
            health_state = 'claimed'
            claimed_token = ARGV[11]
            claim_until_ms = now_ms + tonumber(ARGV[14])
        end
    end
    local failure_fence = 'failure:' .. generation .. ':' .. ARGV[15]
    redis.call('SET', KEYS[1], failure_fence, 'PX', math.max(1, delay_ms))
    redis.call('HSET', KEYS[2],
        'schema', '1',
        'state', 'failed',
        'generation', generation,
        'owner', '',
        'identity', identity,
        'stage', ARGV[4],
        'kind', ARGV[5],
        'status', ARGV[6],
        'retry_after_ms', ARGV[7],
        'send_committed', ARGV[8],
        'retry_at_ms', tostring(retry_at_ms),
        'consecutive', ARGV[16],
        'health_action_required', ARGV[9],
        'health_state', health_state,
        'health_claim_token', claimed_token,
        'health_claim_until_ms', tostring(claim_until_ms),
        'lock_fence', failure_fence,
        'updated_at_ms', tostring(now_ms))
    redis.call('PEXPIRE', KEYS[2], outcome_ttl_ms)
    return {
        'committed', generation, '', ARGV[4], ARGV[5], ARGV[6], ARGV[7], ARGV[8],
        tostring(retry_at_ms), ARGV[16], claimed_token, tostring(claim_until_ms), ARGV[9], ''
    }
"#;

const TOKEN_REFRESH_COMPLETE_SUCCESS_SCRIPT: &str = r#"
    local redis_time = redis.call('TIME')
    local now_ms = tonumber(redis_time[1]) * 1000 + math.floor(tonumber(redis_time[2]) / 1000)
    if redis.call('GET', KEYS[1]) ~= ARGV[1]
        or redis.call('HGET', KEYS[2], 'state') ~= 'running'
        or redis.call('HGET', KEYS[2], 'generation') ~= ARGV[2]
        or redis.call('HGET', KEYS[2], 'owner') ~= ARGV[1]
        or redis.call('HGET', KEYS[2], 'identity') ~= ARGV[3] then
        return 0
    end
    redis.call('DEL', KEYS[2])
    redis.call('HSET', KEYS[2],
        'schema', '1',
        'state', 'succeeded',
        'generation', ARGV[2],
        'identity', ARGV[3],
        'storage_revision', ARGV[4],
        'updated_at_ms', tostring(now_ms))
    redis.call('PEXPIRE', KEYS[2], ARGV[5])
    redis.call('DEL', KEYS[1])
    return 1
"#;

const TOKEN_REFRESH_CANCEL_SCRIPT: &str = r#"
    if redis.call('GET', KEYS[1]) ~= ARGV[1]
        or redis.call('HGET', KEYS[2], 'state') ~= 'running'
        or redis.call('HGET', KEYS[2], 'generation') ~= ARGV[2]
        or redis.call('HGET', KEYS[2], 'owner') ~= ARGV[1]
        or redis.call('HGET', KEYS[2], 'identity') ~= ARGV[3] then
        return 0
    end
    redis.call('DEL', KEYS[1])
    redis.call('DEL', KEYS[2])
    return 1
"#;

const TOKEN_REFRESH_ACK_HEALTH_SCRIPT: &str = r#"
    if redis.call('HGET', KEYS[1], 'state') ~= 'failed'
        or redis.call('HGET', KEYS[1], 'generation') ~= ARGV[1]
        or redis.call('HGET', KEYS[1], 'health_state') ~= 'claimed'
        or redis.call('HGET', KEYS[1], 'health_claim_token') ~= ARGV[2] then
        return 0
    end
    redis.call('HSET', KEYS[1],
        'health_state', 'applied',
        'health_claim_token', '',
        'health_claim_until_ms', '0')
    return 1
"#;

const TOKEN_REFRESH_BUCKET_SCRIPT: &str = r#"
    local redis_time = redis.call('TIME')
    local now_ms = tonumber(redis_time[1]) * 1000 + math.floor(tonumber(redis_time[2]) / 1000)
    local rpm = tonumber(ARGV[1])
    local burst = tonumber(ARGV[2])
    local token_units = tonumber(ARGV[3])
    local capacity = burst * token_units
    local previous_units = tonumber(redis.call('HGET', KEYS[1], 'units') or tostring(capacity))
    local previous_ms = tonumber(redis.call('HGET', KEYS[1], 'last_ms') or tostring(now_ms))
    local stored_version = redis.call('HGET', KEYS[1], 'version') or ''
    local current_version = ARGV[4]
    local elapsed_ms = 0
    if stored_version == current_version then
        elapsed_ms = math.max(0, math.min(86400000, now_ms - previous_ms))
    else
        previous_ms = now_ms
        previous_units = math.min(previous_units, capacity)
    end
    local available = math.min(capacity, previous_units + elapsed_ms * rpm)
    local admitted = 0
    local retry_after_ms = 0
    if available >= token_units then
        admitted = 1
        available = available - token_units
    else
        retry_after_ms = math.ceil((token_units - available) / rpm)
    end
    available = math.max(0, math.floor(available))
    redis.call('HSET', KEYS[1], 'units', tostring(available), 'last_ms', tostring(now_ms), 'version', current_version)
    redis.call('PEXPIRE', KEYS[1], ARGV[5])
    return {admitted, retry_after_ms, available}
"#;
const ADVANCE_USAGE_CLEANUP_WATERMARK_SCRIPT: &str = r#"
    local current = tonumber(redis.call('GET', KEYS[1]) or '0')
    local candidate = tonumber(ARGV[1]) or 0
    if candidate > current then
        redis.call('SET', KEYS[1], candidate)
        current = candidate
    end
    return current
"#;
const READ_USAGE_TOTALS_IF_VALID_SCRIPT: &str = r#"
    if redis.call('EXISTS', KEYS[1]) == 1 then
        return {}
    end
    return redis.call('HGETALL', KEYS[2])
"#;
#[cfg(test)]
const GUARDED_USAGE_PIPELINE_SCRIPT: &str = r#"
    local record_micros = tonumber(ARGV[1]) or 0
    local local_cutoff = tonumber(ARGV[2]) or 0
    local persisted_cutoff = tonumber(redis.call('GET', KEYS[1]) or '0')
    local effective_cutoff = persisted_cutoff
    if local_cutoff > effective_cutoff then
        redis.call('SET', KEYS[1], local_cutoff)
        effective_cutoff = local_cutoff
    end
    if record_micros < effective_cutoff then
        return {0, effective_cutoff}
    end
    if redis.call('EXISTS', KEYS[2]) == 1 then
        return {0, effective_cutoff}
    end

    local command_count = tonumber(ARGV[3]) or 0
    local cursor = 4
    for _ = 1, command_count do
        local argc = tonumber(ARGV[cursor]) or 0
        cursor = cursor + 1
        local command = ARGV[cursor]
        cursor = cursor + 1
        local args = {}
        for arg_index = 2, argc do
            args[#args + 1] = ARGV[cursor]
            cursor = cursor + 1
        end
        if command == '__USAGE_DURATION_MAX__' then
            local current = tonumber(redis.call('HGET', args[1], 'duration_ms_max') or '0')
            local candidate = tonumber(args[2]) or 0
            if candidate > current then
                redis.call('HSET', args[1], 'duration_ms_max', candidate)
            end
            redis.call('EXPIRE', args[1], args[3])
        else
            redis.call(command, unpack(args))
        end
    end
    return {1, effective_cutoff}
"#;
const GUARDED_IDEMPOTENT_USAGE_PIPELINE_SCRIPT: &str = r#"
    local function command_failed(result)
        return type(result) == 'table' and result['err'] ~= nil
    end
    local function call_succeeded(command, args)
        return not command_failed(redis.pcall(command, unpack(args)))
    end
    local function invalidate_and_fail(effective_cutoff)
        redis.call('SET', KEYS[2], '1')
        return {-1, effective_cutoff}
    end

    local record_micros = tonumber(ARGV[1]) or 0
    local local_cutoff = tonumber(ARGV[2]) or 0
    local seen_ttl = tonumber(ARGV[3]) or 1
    local cache_read_bucket = ARGV[4]
    local cache_read_bucket_limit = tonumber(ARGV[5]) or 0
    local snapshot_ttl = tonumber(ARGV[6]) or 1
    local snapshot_member = ARGV[7]
    local snapshot_score = tonumber(ARGV[8]) or 0
    local snapshot_cutoff_ms = tonumber(ARGV[9]) or 0
    local snapshot_max_cached = tonumber(ARGV[10]) or 1
    local snapshot_trim_batch = tonumber(ARGV[11]) or 1
    local snapshot_item_key_prefix = ARGV[12]
    local snapshot_encoded = ARGV[13]

    local persisted_cutoff_result = redis.pcall('GET', KEYS[1])
    if command_failed(persisted_cutoff_result) then
        return invalidate_and_fail(local_cutoff)
    end
    local persisted_cutoff = tonumber(persisted_cutoff_result or '0') or 0
    local effective_cutoff = persisted_cutoff
    if local_cutoff > effective_cutoff then
        if not call_succeeded('SET', {KEYS[1], local_cutoff}) then
            return invalidate_and_fail(effective_cutoff)
        end
        effective_cutoff = local_cutoff
    end
    if record_micros < effective_cutoff then
        return {0, effective_cutoff}
    end
    if redis.call('EXISTS', KEYS[2]) == 1 then
        return {0, effective_cutoff}
    end
    if redis.call('EXISTS', KEYS[3]) == 1 then
        return {2, effective_cutoff}
    end

    if cache_read_bucket_limit > 0 then
        for key_index = 4, 5 do
            local key_type_result = redis.call('TYPE', KEYS[key_index])
            local key_type = key_type_result
            if type(key_type_result) == 'table' then
                key_type = key_type_result['ok']
            end
            if key_type ~= 'none' and key_type ~= 'hash' then
                return invalidate_and_fail(effective_cutoff)
            end
            if redis.call('HEXISTS', KEYS[key_index], cache_read_bucket) == 0
                and redis.call('HLEN', KEYS[key_index]) >= cache_read_bucket_limit then
                redis.call('SET', KEYS[2], '1')
                return {0, effective_cutoff}
            end
        end
    end

    if not call_succeeded('SETEX', {KEYS[6], snapshot_ttl, snapshot_encoded})
        or not call_succeeded('ZADD', {KEYS[7], snapshot_score, snapshot_member})
        or not call_succeeded('EXPIRE', {KEYS[7], snapshot_ttl}) then
        return invalidate_and_fail(effective_cutoff)
    end

    local expired = redis.pcall(
        'ZRANGEBYSCORE', KEYS[7], '-inf', snapshot_cutoff_ms,
        'LIMIT', 0, snapshot_trim_batch
    )
    if command_failed(expired) then
        return invalidate_and_fail(effective_cutoff)
    end
    for _, old_member in ipairs(expired) do
        if not call_succeeded('DEL', {snapshot_item_key_prefix .. old_member})
            or not call_succeeded('ZREM', {KEYS[7], old_member}) then
            return invalidate_and_fail(effective_cutoff)
        end
    end

    local cached_count = redis.pcall('ZCARD', KEYS[7])
    if command_failed(cached_count) then
        return invalidate_and_fail(effective_cutoff)
    end
    local overflow = (tonumber(cached_count) or 0) - snapshot_max_cached
    if overflow > 0 then
        local overflow_limit = math.min(overflow, snapshot_trim_batch)
        local old_members = redis.pcall('ZRANGE', KEYS[7], 0, overflow_limit - 1)
        if command_failed(old_members) then
            return invalidate_and_fail(effective_cutoff)
        end
        for _, old_member in ipairs(old_members) do
            if not call_succeeded('DEL', {snapshot_item_key_prefix .. old_member})
                or not call_succeeded('ZREM', {KEYS[7], old_member}) then
                return invalidate_and_fail(effective_cutoff)
            end
        end
    end

    local command_count = tonumber(ARGV[14]) or 0
    local cursor = 15
    for _ = 1, command_count do
        local argc = tonumber(ARGV[cursor]) or 0
        cursor = cursor + 1
        local command = ARGV[cursor]
        cursor = cursor + 1
        local args = {}
        for arg_index = 2, argc do
            args[#args + 1] = ARGV[cursor]
            cursor = cursor + 1
        end
        if command == '__USAGE_DURATION_MAX__' then
            local current_result = redis.pcall('HGET', args[1], 'duration_ms_max')
            if command_failed(current_result) then
                return invalidate_and_fail(effective_cutoff)
            end
            local current = tonumber(current_result or '0') or 0
            local candidate = tonumber(args[2]) or 0
            if candidate > current
                and not call_succeeded('HSET', {args[1], 'duration_ms_max', candidate}) then
                return invalidate_and_fail(effective_cutoff)
            end
            if not call_succeeded('EXPIRE', {args[1], args[3]}) then
                return invalidate_and_fail(effective_cutoff)
            end
        elseif not call_succeeded(command, args) then
            return invalidate_and_fail(effective_cutoff)
        end
    end
    if not call_succeeded('SET', {KEYS[3], '1', 'EX', seen_ttl}) then
        return invalidate_and_fail(effective_cutoff)
    end
    return {1, effective_cutoff}
"#;

#[derive(Default)]
struct GuardedUsagePipeline {
    commands: Vec<Vec<Vec<u8>>>,
}

impl GuardedUsagePipeline {
    fn atomic(&mut self) -> &mut Self {
        self
    }

    fn cmd(&mut self, command: &str) -> &mut Self {
        self.commands.push(vec![command.as_bytes().to_vec()]);
        self
    }

    fn arg<T: ToRedisArgs>(&mut self, value: T) -> &mut Self {
        let args = value.to_redis_args();
        self.commands
            .last_mut()
            .expect("a guarded usage command must precede its arguments")
            .extend(args);
        self
    }

    #[cfg(test)]
    async fn query_guarded(
        &self,
        manager: &mut ConnectionManager,
        watermark_key: &str,
        invalidated_key: &str,
        record_micros: i64,
        local_cutoff_micros: i64,
    ) -> redis::RedisResult<(bool, i64)> {
        let mut command = redis::cmd("EVAL");
        command
            .arg(GUARDED_USAGE_PIPELINE_SCRIPT)
            .arg(2)
            .arg(watermark_key)
            .arg(invalidated_key)
            .arg(record_micros)
            .arg(local_cutoff_micros)
            .arg(self.commands.len());
        for guarded_command in &self.commands {
            command.arg(guarded_command.len());
            for arg in guarded_command {
                command.arg(arg);
            }
        }
        let (accepted, effective_cutoff): (i64, i64) = command.query_async(manager).await?;
        Ok((accepted != 0, effective_cutoff))
    }

    async fn query_guarded_idempotent(
        &self,
        manager: &mut ConnectionManager,
        watermark_key: &str,
        invalidated_key: &str,
        seen_key: &str,
        cache_read_key: &str,
        dashboard_cache_read_key: &str,
        record_micros: i64,
        local_cutoff_micros: i64,
        seen_ttl_secs: usize,
        cache_read_bucket: &str,
        cache_read_bucket_limit: usize,
        snapshot_key: &str,
        snapshot_index_key: &str,
        snapshot_ttl_secs: usize,
        snapshot_member: &str,
        snapshot_score: i64,
        snapshot_cutoff_ms: i64,
        snapshot_max_cached: usize,
        snapshot_trim_batch: usize,
        snapshot_item_key_prefix: &str,
        snapshot_encoded: &str,
    ) -> redis::RedisResult<(bool, i64)> {
        let mut command = redis::cmd("EVAL");
        command
            .arg(GUARDED_IDEMPOTENT_USAGE_PIPELINE_SCRIPT)
            .arg(7)
            .arg(watermark_key)
            .arg(invalidated_key)
            .arg(seen_key)
            .arg(cache_read_key)
            .arg(dashboard_cache_read_key)
            .arg(snapshot_key)
            .arg(snapshot_index_key)
            .arg(record_micros)
            .arg(local_cutoff_micros)
            .arg(seen_ttl_secs.max(1))
            .arg(cache_read_bucket)
            .arg(cache_read_bucket_limit.max(1))
            .arg(snapshot_ttl_secs.max(1))
            .arg(snapshot_member)
            .arg(snapshot_score)
            .arg(snapshot_cutoff_ms)
            .arg(snapshot_max_cached.max(1))
            .arg(snapshot_trim_batch.max(1))
            .arg(snapshot_item_key_prefix)
            .arg(snapshot_encoded)
            .arg(self.commands.len());
        for guarded_command in &self.commands {
            command.arg(guarded_command.len());
            for arg in guarded_command {
                command.arg(arg);
            }
        }
        let (accepted, effective_cutoff): (i64, i64) = command.query_async(manager).await?;
        if accepted < 0 {
            return Err(redis::RedisError::from((
                redis::ErrorKind::TypeError,
                "Redis usage summary pipeline invalidated after a command/type error",
            )));
        }
        Ok((accepted != 0, effective_cutoff))
    }
}

fn refresh_identity_hex(identity: &[u8; 32]) -> String {
    use std::fmt::Write as _;

    let mut encoded = String::with_capacity(64);
    for byte in identity {
        write!(&mut encoded, "{byte:02x}").expect("writing to String cannot fail");
    }
    encoded
}

fn parse_refresh_u64(value: &str, field: &'static str) -> anyhow::Result<u64> {
    value
        .parse::<u64>()
        .map_err(|_| anyhow::anyhow!("Redis returned an invalid token refresh {field}"))
}

fn parse_refresh_i64(value: &str, field: &'static str) -> anyhow::Result<i64> {
    value
        .parse::<i64>()
        .map_err(|_| anyhow::anyhow!("Redis returned an invalid token refresh {field}"))
}

fn parse_refresh_bool(value: &str, field: &'static str) -> anyhow::Result<bool> {
    match value {
        "0" => Ok(false),
        "1" => Ok(true),
        _ => anyhow::bail!("Redis returned an invalid token refresh {field}"),
    }
}

fn decode_refresh_failure_outcome(
    values: &[String],
    expected_tag: &str,
    expected_generation: Option<u64>,
    expected_claim_token: &str,
) -> anyhow::Result<RedisRefreshFailureCommit> {
    if values.len() != 14 || values.first().map(String::as_str) != Some(expected_tag) {
        anyhow::bail!("Redis returned an invalid token refresh failure outcome");
    }
    let generation = parse_refresh_u64(&values[1], "generation")?;
    if generation == 0 || expected_generation.is_some_and(|expected| expected != generation) {
        anyhow::bail!("Redis returned a stale token refresh failure generation");
    }
    let status = if values[5].is_empty() {
        None
    } else {
        Some(
            values[5]
                .parse::<u16>()
                .map_err(|_| anyhow::anyhow!("Redis returned an invalid token refresh status"))?,
        )
    };
    let retry_after_ms = if values[6].is_empty() {
        None
    } else {
        let value = parse_refresh_u64(&values[6], "retry-after")?;
        if value > TOKEN_REFRESH_NEGATIVE_RETRY_AFTER_MAX_MS {
            anyhow::bail!("Redis returned an out-of-range token refresh retry-after");
        }
        Some(value)
    };
    let retry_at_epoch_ms = parse_refresh_i64(&values[8], "retry deadline")?;
    if retry_at_epoch_ms <= 0 {
        anyhow::bail!("Redis returned an invalid token refresh retry deadline");
    }
    let consecutive_failures = parse_refresh_u64(&values[9], "failure streak")?;
    if !(1..=u64::from(TOKEN_REFRESH_NEGATIVE_MAX_STREAK)).contains(&consecutive_failures) {
        anyhow::bail!("Redis returned an out-of-range token refresh failure streak");
    }
    let health_action_required = parse_refresh_bool(&values[12], "health action marker")?;
    let health_claim = if values[10].is_empty() {
        None
    } else {
        if values[10] != expected_claim_token {
            anyhow::bail!("Redis returned an unexpected token refresh health claim");
        }
        let claim_until_ms = parse_refresh_i64(&values[11], "health claim deadline")?;
        if claim_until_ms <= 0 {
            anyhow::bail!("Redis returned an invalid token refresh health claim deadline");
        }
        Some(RedisRefreshHealthClaim {
            generation,
            token: values[10].clone(),
        })
    };
    if health_claim.is_some() && !health_action_required {
        anyhow::bail!("Redis returned a token refresh health claim without an action");
    }
    Ok(RedisRefreshFailureCommit {
        outcome: RedisRefreshFailureOutcome {
            generation,
            failure: RedisRefreshFailure {
                stage: RedisRefreshFailureStage::parse(&values[3])?,
                kind: RedisRefreshFailureKind::parse(&values[4])?,
                status,
                retry_after: retry_after_ms.map(StdDuration::from_millis),
                send_committed: parse_refresh_bool(&values[7], "send marker")?,
                health_action_required,
            },
            retry_at_epoch_ms,
            consecutive_failures: consecutive_failures as u8,
        },
        health_claim,
    })
}

fn decode_refresh_begin(
    values: &[String],
    credential_id: u64,
    identity: [u8; 32],
    expected_owner: &str,
    expected_claim_token: &str,
) -> anyhow::Result<RedisRefreshBegin> {
    if values.len() != 14 {
        anyhow::bail!("Redis returned an invalid token refresh coordination result");
    }
    match values[0].as_str() {
        "leader" => {
            let generation = parse_refresh_u64(&values[1], "generation")?;
            let prior_failure_streak = parse_refresh_u64(&values[9], "prior failure streak")?;
            if generation == 0
                || values[2] != expected_owner
                || prior_failure_streak > u64::from(TOKEN_REFRESH_NEGATIVE_MAX_STREAK)
            {
                anyhow::bail!("Redis returned an invalid token refresh leader lease");
            }
            Ok(RedisRefreshBegin::Leader(RedisRefreshLease {
                credential_id,
                generation,
                owner: values[2].clone(),
                identity,
                prior_failure_streak: prior_failure_streak as u8,
            }))
        }
        "wait" => {
            let generation = parse_refresh_u64(&values[1], "generation")?;
            let poll_after_ms = parse_refresh_u64(&values[13], "poll interval")?;
            if !(1..=TOKEN_REFRESH_POLL_AFTER_MS).contains(&poll_after_ms) {
                anyhow::bail!("Redis returned an out-of-range token refresh poll interval");
            }
            Ok(RedisRefreshBegin::Wait {
                generation: (generation > 0).then_some(generation),
                poll_after: StdDuration::from_millis(poll_after_ms),
            })
        }
        "replay" => {
            let committed =
                decode_refresh_failure_outcome(values, "replay", None, expected_claim_token)?;
            Ok(RedisRefreshBegin::Replay {
                outcome: committed.outcome,
                health_claim: committed.health_claim,
            })
        }
        "succeeded" => {
            let generation = parse_refresh_u64(&values[1], "generation")?;
            let storage_revision = parse_refresh_u64(&values[12], "storage revision")?;
            if generation == 0 || storage_revision == 0 {
                anyhow::bail!("Redis returned an invalid token refresh success fence");
            }
            Ok(RedisRefreshBegin::Succeeded {
                generation,
                storage_revision,
            })
        }
        _ => anyhow::bail!("Redis returned an unknown token refresh coordination result"),
    }
}

fn refresh_failure_delay(
    lease: &RedisRefreshLease,
    retry_after: Option<StdDuration>,
) -> (u8, StdDuration) {
    let consecutive_failures = lease
        .prior_failure_streak
        .saturating_add(1)
        .min(TOKEN_REFRESH_NEGATIVE_MAX_STREAK);
    let shift = u32::from(consecutive_failures.saturating_sub(1)).min(20);
    let exponential_ms = TOKEN_REFRESH_NEGATIVE_BACKOFF_BASE_MS
        .saturating_mul(1_u64 << shift)
        .min(TOKEN_REFRESH_NEGATIVE_BACKOFF_MAX_MS);
    let seed = u64::from_le_bytes(lease.identity[..8].try_into().expect("SHA-256 prefix"));
    let jitter_percent = 80 + seed % 21;
    let jittered_ms = exponential_ms.saturating_mul(jitter_percent) / 100;
    let retry_after_ms = retry_after
        .map(|duration| duration.as_millis().min(u128::from(u64::MAX)) as u64)
        .unwrap_or_default()
        .min(TOKEN_REFRESH_NEGATIVE_RETRY_AFTER_MAX_MS);
    (
        consecutive_failures,
        StdDuration::from_millis(
            jittered_ms
                .max(retry_after_ms)
                .max(TOKEN_REFRESH_NEGATIVE_MIN_REPLAY_MS),
        ),
    )
}

fn token_refresh_bucket_ttl_ms(max_rpm: u32, burst: u32) -> u64 {
    u64::from(burst)
        .saturating_mul(TOKEN_REFRESH_BUCKET_TOKEN_UNITS)
        .saturating_add(u64::from(max_rpm) - 1)
        / u64::from(max_rpm)
        + 60_000
}

fn decode_token_refresh_bucket_decision(
    values: &[i64],
    burst: u32,
) -> anyhow::Result<TokenRefreshBucketDecision> {
    if values.len() != 3 || !matches!(values[0], 0 | 1) {
        anyhow::bail!("Redis returned an invalid token refresh bucket decision");
    }
    let retry_after_ms = u64::try_from(values[1])
        .map_err(|_| anyhow::anyhow!("Redis returned an invalid token refresh bucket retry"))?;
    let remaining_units = u64::try_from(values[2])
        .map_err(|_| anyhow::anyhow!("Redis returned invalid token refresh bucket capacity"))?;
    let capacity = u64::from(burst).saturating_mul(TOKEN_REFRESH_BUCKET_TOKEN_UNITS);
    if retry_after_ms > TOKEN_REFRESH_BUCKET_TOKEN_UNITS || remaining_units > capacity {
        anyhow::bail!("Redis returned an out-of-range token refresh bucket decision");
    }
    let admitted = values[0] == 1;
    if admitted && retry_after_ms != 0 {
        anyhow::bail!("Redis returned a retry delay for an admitted token refresh");
    }
    if !admitted && retry_after_ms == 0 {
        anyhow::bail!("Redis returned no retry delay for a rejected token refresh");
    }
    Ok(TokenRefreshBucketDecision {
        admitted,
        retry_after: (!admitted).then(|| StdDuration::from_millis(retry_after_ms)),
        remaining_milli_tokens: remaining_units / (TOKEN_REFRESH_BUCKET_TOKEN_UNITS / 1_000),
    })
}

impl RedisStore {
    #[cfg(test)]
    pub fn key_prefix_for_test(&self) -> String {
        self.key_prefix.clone()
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
        let (scheduler_manager, scheduler_capacity_manager, quality_sample_manager) = match role {
            RedisStoreRole::Business => (
                client.get_connection_manager().await?,
                client.get_connection_manager().await?,
                client.get_connection_manager().await?,
            ),
            RedisStoreRole::Observability => (manager.clone(), manager.clone(), manager.clone()),
        };
        #[cfg(test)]
        let usage_summary_write_permits = std::env::var("KIRO_RS_TEST_USAGE_SUMMARY_WRITE_PERMITS")
            .ok()
            .and_then(|value| value.parse::<usize>().ok())
            .map(|value| value.clamp(1, 4))
            .unwrap_or(DEFAULT_USAGE_SUMMARY_WRITE_PERMITS);
        #[cfg(not(test))]
        let usage_summary_write_permits = DEFAULT_USAGE_SUMMARY_WRITE_PERMITS;
        Ok(Self {
            client,
            manager,
            scheduler_manager,
            scheduler_capacity_manager,
            quality_sample_manager,
            role,
            usage_summary_write_gate: Arc::new(Semaphore::new(usage_summary_write_permits)),
            key_prefix: config.key_prefix.trim_end_matches(':').to_string(),
            usage_cleanup_watermark_micros: Arc::new(AtomicI64::new(0)),
            #[cfg(test)]
            external_pool_hot_path_round_trips: Arc::new(AtomicU64::new(0)),
            #[cfg(test)]
            usage_summary_write_round_trips: Arc::new(AtomicU64::new(0)),
            #[cfg(test)]
            scheduler_state_round_trips: Arc::new(AtomicU64::new(0)),
            #[cfg(test)]
            scheduler_state_delay_millis: Arc::new(AtomicU64::new(0)),
            #[cfg(test)]
            scheduler_queue_admit_delay_millis: Arc::new(AtomicU64::new(0)),
            #[cfg(test)]
            scheduler_queue_renew_delay_millis: Arc::new(AtomicU64::new(0)),
            #[cfg(test)]
            scheduler_test_credential_full_outcomes: Arc::new(AtomicU64::new(0)),
            #[cfg(test)]
            scheduler_test_rate_limited_outcomes: Arc::new(AtomicU64::new(0)),
            #[cfg(test)]
            scheduler_test_fence_reply_delay_millis: Arc::new(AtomicU64::new(0)),
            #[cfg(test)]
            scheduler_test_cooldown_fence_outcomes: Arc::new(AtomicU64::new(0)),
        })
    }

    pub(crate) fn is_observability(&self) -> bool {
        self.role == RedisStoreRole::Observability
    }

    fn ensure_observability_usage_store(&self, operation: &'static str) -> anyhow::Result<()> {
        if cfg!(not(test)) && !self.is_observability() {
            anyhow::bail!(
                "{operation} must use observability Redis; business scheduler Redis cannot be used for usage materialization"
            );
        }
        Ok(())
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

    fn scheduler_manager(&self) -> ConnectionManager {
        self.scheduler_manager.clone()
    }

    fn scheduler_capacity_manager(&self) -> ConnectionManager {
        self.scheduler_capacity_manager.clone()
    }

    fn quality_sample_manager(&self) -> ConnectionManager {
        self.quality_sample_manager.clone()
    }

    async fn dashboard_bucket_cache(
        &self,
        window_specs: &[UsageDashboardWindowSpec],
        hourly_specs: &[UsageDashboardWindowSpec],
        daily_specs: &[UsageDashboardWindowSpec],
        external_pool_index: &[RedisExternalPoolIndexItem],
    ) -> anyhow::Result<DashboardBucketCache> {
        let mut suffixes = Vec::new();
        let mut seen = HashSet::new();
        for spec in window_specs {
            collect_dashboard_window_bucket_keys(
                &mut suffixes,
                &mut seen,
                spec,
                external_pool_index,
            );
        }
        for spec in hourly_specs.iter().chain(daily_specs.iter()) {
            collect_dashboard_global_bucket_keys(&mut suffixes, &mut seen, spec);
        }
        if suffixes.is_empty() {
            return Ok(DashboardBucketCache::default());
        }
        self.ensure_dashboard_cache_read_buckets_inline_safe(&suffixes)
            .await?;

        let mut pipe = redis::pipe();
        for suffix in &suffixes {
            pipe.cmd("HGETALL").arg(self.key(suffix));
        }
        let mut manager = self.manager.clone();
        let buckets: Vec<HashMap<String, String>> = pipe.query_async(&mut manager).await?;
        let buckets = suffixes
            .into_iter()
            .zip(buckets)
            .filter(|(_, bucket)| !bucket.is_empty())
            .collect();
        Ok(DashboardBucketCache { buckets })
    }

    async fn dashboard_bucket_cache_for_suffixes(
        &self,
        suffixes: Vec<String>,
    ) -> anyhow::Result<DashboardBucketCache> {
        if suffixes.is_empty() {
            return Ok(DashboardBucketCache::default());
        }
        self.ensure_dashboard_cache_read_buckets_inline_safe(&suffixes)
            .await?;

        let mut pipe = redis::pipe();
        for suffix in &suffixes {
            pipe.cmd("HGETALL").arg(self.key(suffix));
        }
        let mut manager = self.manager.clone();
        let buckets: Vec<HashMap<String, String>> = pipe.query_async(&mut manager).await?;
        let buckets = suffixes
            .into_iter()
            .zip(buckets)
            .filter(|(_, bucket)| !bucket.is_empty())
            .collect();
        Ok(DashboardBucketCache { buckets })
    }

    async fn ensure_dashboard_cache_read_buckets_inline_safe(
        &self,
        suffixes: &[String],
    ) -> anyhow::Result<()> {
        let cache_read_suffixes = suffixes
            .iter()
            .filter(|suffix| usage_dashboard_cache_read_bucket_suffix(suffix))
            .collect::<Vec<_>>();
        if cache_read_suffixes.is_empty() {
            return Ok(());
        }

        let mut pipe = redis::pipe();
        for suffix in &cache_read_suffixes {
            pipe.cmd("HLEN").arg(self.key(*suffix));
        }
        let mut manager = self.manager.clone();
        let bucket_counts: Vec<usize> = pipe.query_async(&mut manager).await?;
        let mut max_bucket_count = 0usize;
        let mut oversized_suffixes = 0usize;
        for count in bucket_counts {
            max_bucket_count = max_bucket_count.max(count);
            if count > USAGE_CACHE_READ_INLINE_BUCKET_LIMIT {
                oversized_suffixes += 1;
            }
        }
        if oversized_suffixes > 0 {
            tracing::warn!(
                cache_read_bucket_count = cache_read_suffixes.len(),
                oversized_cache_read_buckets = oversized_suffixes,
                max_cache_read_fields = max_bucket_count,
                inline_bucket_limit = USAGE_CACHE_READ_INLINE_BUCKET_LIMIT,
                "Redis usage dashboard cache-read bucket read skipped due to high cardinality"
            );
            anyhow::bail!(
                "Redis usage dashboard cache-read bucket cardinality exceeds inline limit"
            );
        }
        if max_bucket_count >= USAGE_CACHE_READ_INLINE_WARN_BUCKET_LIMIT {
            tracing::debug!(
                cache_read_bucket_count = cache_read_suffixes.len(),
                max_cache_read_fields = max_bucket_count,
                inline_bucket_limit = USAGE_CACHE_READ_INLINE_BUCKET_LIMIT,
                "Redis usage dashboard cache-read bucket read is nearing inline limit"
            );
        }
        Ok(())
    }

    async fn dashboard_series_cache(
        &self,
        specs: &[UsageDashboardWindowSpec],
    ) -> anyhow::Result<DashboardBucketCache> {
        let mut suffixes = Vec::new();
        let mut seen = HashSet::new();
        for spec in specs {
            collect_dashboard_global_bucket_keys(&mut suffixes, &mut seen, spec);
        }
        self.dashboard_bucket_cache_for_suffixes(suffixes).await
    }

    fn dashboard_breakdown_from_cache(
        &self,
        spec: &UsageDashboardWindowSpec,
        dimension: &str,
        keys: &[&str],
        label: fn(&str) -> String,
        total_requests: usize,
        cache: &DashboardBucketCache,
    ) -> Vec<UsageBreakdownItem> {
        let mut items = Vec::with_capacity(keys.len());
        for key in keys {
            let totals = cache.sum_bucket(dimension, key, spec);
            let requests = usage_usize(&totals, "total_requests");
            if requests == 0 {
                continue;
            }
            items.push(UsageBreakdownItem {
                key: (*key).to_string(),
                label: label(key),
                requests,
                ratio: usage_ratio(requests, total_requests),
            });
        }
        items.sort_by_key(|item| std::cmp::Reverse(item.requests));
        items
    }

    fn dashboard_external_pool_billing_by_pool_from_cache(
        &self,
        spec: &UsageDashboardWindowSpec,
        external_pool_index: &[RedisExternalPoolIndexItem],
        cache: &DashboardBucketCache,
    ) -> Vec<UsageExternalPoolBillingByPool> {
        if external_pool_index.is_empty() {
            return Vec::new();
        }

        let mut items = Vec::with_capacity(external_pool_index.len());
        for pool in external_pool_index {
            let totals = cache.sum_bucket("external_pool", &pool.id, spec);
            let requests = usage_usize(&totals, "external_pool_requests");
            if requests == 0 {
                continue;
            }
            items.push(UsageExternalPoolBillingByPool {
                pool_id: pool.id.parse::<u64>().unwrap_or(0),
                pool_name: pool.label.clone(),
                requests,
                priced_requests: usage_usize(&totals, "external_pool_priced_requests"),
                unpriced_requests: usage_usize(&totals, "external_pool_unpriced_requests"),
                cost_floor_applied_requests: usage_usize(
                    &totals,
                    "external_pool_cost_floor_applied_requests",
                ),
                raw_cost_usd: usage_f64(&totals, "external_pool_raw_cost_usd"),
                shaped_cost_usd: usage_f64(&totals, "external_pool_shaped_cost_usd"),
                uplifted_cost_usd: usage_f64(&totals, "external_pool_uplifted_cost_usd"),
                profit_usd: usage_f64(&totals, "external_pool_profit_usd"),
                reported_cost_usd: usage_f64(&totals, "external_pool_reported_cost_usd"),
                billable_cost_usd: usage_f64(&totals, "external_pool_billable_cost_usd"),
                cost_floor_delta_usd: usage_f64(&totals, "external_pool_cost_floor_delta_usd"),
            });
        }
        items.sort_by(|left, right| {
            right
                .uplifted_cost_usd
                .partial_cmp(&left.uplifted_cost_usd)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| right.requests.cmp(&left.requests))
                .then_with(|| left.pool_id.cmp(&right.pool_id))
        });
        items
    }

    fn dashboard_series_from_cache(
        &self,
        specs: &[UsageDashboardWindowSpec],
        cache: &DashboardBucketCache,
    ) -> Vec<UsageSeriesPoint> {
        let mut points = Vec::with_capacity(specs.len());
        for spec in specs {
            let totals = cache.sum_bucket("global", "all", spec);
            points.push(UsageSeriesPoint {
                key: spec.key.clone(),
                label: spec.label.clone(),
                from: spec.from.to_rfc3339(),
                to: spec.to.to_rfc3339(),
                requests: usage_usize(&totals, "total_requests"),
                success_requests: usage_usize(&totals, "success_requests"),
                error_requests: usage_usize(&totals, "error_requests"),
                total_input_tokens: usage_i64(&totals, "total_input_tokens"),
                billable_input_tokens: usage_i64(&totals, "billable_input_tokens"),
                total_output_tokens: usage_i64(&totals, "total_output_tokens"),
                total_estimated_cost_usd: usage_f64(&totals, "total_estimated_cost_usd"),
                total_original_cost_usd: usage_f64(&totals, "total_original_cost_usd"),
                total_kiro_metering_usage: usage_f64(&totals, "total_kiro_metering_usage"),
            });
        }
        points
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

    pub fn note_usage_cleanup_watermark(&self, cutoff: DateTime<Utc>) -> i64 {
        let cutoff_micros = cutoff.timestamp_micros().max(0);
        self.usage_cleanup_watermark_micros
            .fetch_max(cutoff_micros, Ordering::AcqRel)
            .max(cutoff_micros)
    }

    pub async fn advance_usage_cleanup_watermark(
        &self,
        cutoff: DateTime<Utc>,
    ) -> anyhow::Result<i64> {
        self.ensure_observability_usage_store("advance usage cleanup watermark")?;
        let local_cutoff = self.note_usage_cleanup_watermark(cutoff);
        let mut manager = self.manager.clone();
        let effective_cutoff: i64 = redis::cmd("EVAL")
            .arg(ADVANCE_USAGE_CLEANUP_WATERMARK_SCRIPT)
            .arg(1)
            .arg(self.key(USAGE_CLEANUP_WATERMARK_KEY))
            .arg(local_cutoff)
            .query_async(&mut manager)
            .await?;
        self.usage_cleanup_watermark_micros
            .fetch_max(effective_cutoff, Ordering::AcqRel);
        Ok(effective_cutoff)
    }

    pub async fn invalidate_usage_derived_cache(&self) -> anyhow::Result<()> {
        self.ensure_observability_usage_store("invalidate usage derived cache")?;
        let mut manager = self.manager.clone();
        let _: () = manager
            .set(self.key(USAGE_DERIVED_CACHE_INVALIDATED_KEY), "1")
            .await?;
        Ok(())
    }

    async fn usage_derived_cache_is_invalidated(&self) -> anyhow::Result<bool> {
        let mut manager = self.manager.clone();
        manager
            .exists(self.key(USAGE_DERIVED_CACHE_INVALIDATED_KEY))
            .await
            .map_err(Into::into)
    }

    async fn usage_totals_if_valid(&self) -> anyhow::Result<Option<HashMap<String, String>>> {
        let mut manager = self.manager.clone();
        let totals: HashMap<String, String> = redis::cmd("EVAL")
            .arg(READ_USAGE_TOTALS_IF_VALID_SCRIPT)
            .arg(2)
            .arg(self.key(USAGE_DERIVED_CACHE_INVALIDATED_KEY))
            .arg(self.key(USAGE_SUMMARY_TOTALS_KEY))
            .query_async(&mut manager)
            .await?;
        if totals.is_empty() {
            Ok(None)
        } else {
            Ok(Some(totals))
        }
    }

    pub fn runtime_config_changed_channel(&self) -> String {
        self.key("events:runtime_config_changed")
    }

    pub fn credentials_changed_channel(&self) -> String {
        self.key("events:credentials_changed")
    }

    pub fn dispatch_wakeup_channel(&self) -> String {
        self.key("events:dispatch_wakeup")
    }

    pub fn external_pool_data_changed_channel(&self) -> String {
        self.key("events:external_pool_data_changed")
    }

    pub async fn subscribe_runtime_events(&self) -> anyhow::Result<PubSub> {
        let mut pubsub = self.client.get_async_pubsub().await?;
        pubsub
            .subscribe(self.runtime_config_changed_channel())
            .await?;
        pubsub.subscribe(self.credentials_changed_channel()).await?;
        pubsub.subscribe(self.dispatch_wakeup_channel()).await?;
        pubsub
            .subscribe(self.external_pool_data_changed_channel())
            .await?;
        Ok(pubsub)
    }

    async fn publish_event(&self, channel: String, payload: impl AsRef<str>) -> anyhow::Result<()> {
        let mut manager = self.manager.clone();
        let _: i64 = manager.publish(channel, payload.as_ref()).await?;
        Ok(())
    }

    pub async fn publish_runtime_config_changed(
        &self,
        payload: impl AsRef<str>,
    ) -> anyhow::Result<()> {
        self.publish_event(self.runtime_config_changed_channel(), payload)
            .await
    }

    pub async fn publish_credentials_changed(
        &self,
        payload: impl AsRef<str>,
    ) -> anyhow::Result<()> {
        self.publish_event(self.credentials_changed_channel(), payload)
            .await
    }

    pub async fn publish_dispatch_wakeup(&self, payload: impl AsRef<str>) -> anyhow::Result<()> {
        self.publish_event(self.dispatch_wakeup_channel(), payload)
            .await
    }

    pub async fn publish_external_pool_data_changed(
        &self,
        reason: &str,
        pool_id: Option<u64>,
    ) -> anyhow::Result<u64> {
        self.publish_external_pool_data_changed_with_origin(reason, pool_id, None)
            .await
    }

    pub async fn publish_external_pool_data_changed_with_origin(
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
            .arg(self.key(EXTERNAL_POOL_DATA_GENERATION_KEY))
            .arg(self.external_pool_data_changed_channel())
            .arg(reason)
            .arg(pool_id.map(|id| id.to_string()).unwrap_or_default())
            .arg(origin.unwrap_or_default())
            .query_async(&mut manager)
            .await?;
        Ok(generation)
    }

    pub async fn get_json<T: serde::de::DeserializeOwned>(
        &self,
        key: impl AsRef<str>,
    ) -> anyhow::Result<Option<T>> {
        let mut manager = self.manager.clone();
        let value: Option<String> = manager.get(self.key(key)).await?;
        let Some(value) = value else {
            return Ok(None);
        };
        Ok(Some(serde_json::from_str(&value)?))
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

    pub async fn del(&self, key: impl AsRef<str>) -> anyhow::Result<()> {
        let mut manager = self.manager.clone();
        let _: () = manager.del(self.key(key)).await?;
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

    #[cfg(test)]
    pub(crate) async fn ttl_secs_for_test(&self, key: impl AsRef<str>) -> anyhow::Result<i64> {
        let mut manager = self.manager.clone();
        Ok(redis::cmd("TTL")
            .arg(self.key(key))
            .query_async(&mut manager)
            .await?)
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

    /// Adds to float fields of a hash and marks it with `marker`, atomically; sets the expiry on
    /// first write.
    pub async fn hash_incr_by_float(
        &self,
        key: impl AsRef<str>,
        marker: &str,
        fields: &[(&str, f64)],
        ttl_secs: Option<u64>,
    ) -> anyhow::Result<()> {
        let script = r#"
            for i = 1, #ARGV - 1, 2 do
                redis.call('HINCRBYFLOAT', KEYS[1], ARGV[i], ARGV[i + 1])
            end
            redis.call('HSETNX', KEYS[1], KEYS[2], 1)
            local ttl = tonumber(KEYS[3])
            if ttl > 0 and redis.call('TTL', KEYS[1]) < 0 then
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

    /// Counts an auto-disable failure and elects at most one worker for the
    /// pool revision that crossed the configured threshold.
    pub async fn claim_external_pool_auto_disable_transition(
        &self,
        pool_id: u64,
        pool_revision: u64,
        reason: &str,
        threshold: u64,
        window_secs: usize,
        claim_ttl_secs: usize,
    ) -> anyhow::Result<(u64, bool)> {
        let counter_key = format!("external_pool:{}:auto_disable_failures:{}", pool_id, reason);
        let claim_key = format!(
            "external_pool:{}:auto_disable_transition:{}:{}",
            pool_id, pool_revision, reason
        );
        let script = r#"
            local count = redis.call('INCR', KEYS[1])
            local ttl = redis.call('TTL', KEYS[1])
            if count == 1 or ttl < 0 then
                redis.call('EXPIRE', KEYS[1], ARGV[1])
            end
            if count < tonumber(ARGV[2]) then
                return {count, 0}
            end
            local claimed = redis.call('SET', KEYS[2], ARGV[3], 'NX', 'EX', ARGV[4])
            if claimed then
                return {count, 1}
            end
            return {count, 0}
        "#;
        let mut manager = self.manager.clone();
        let result: Vec<i64> = redis::cmd("EVAL")
            .arg(script)
            .arg(2)
            .arg(self.key(counter_key))
            .arg(self.key(claim_key))
            .arg(window_secs.max(1))
            .arg(threshold.max(1))
            .arg(uuid::Uuid::new_v4().to_string())
            .arg(claim_ttl_secs.max(1))
            .query_async(&mut manager)
            .await?;
        let count = result
            .first()
            .copied()
            .ok_or_else(|| anyhow::anyhow!("Redis 未返回外部池自动禁用失败计数"))?
            .max(0) as u64;
        let claimed = result
            .get(1)
            .copied()
            .ok_or_else(|| anyhow::anyhow!("Redis 未返回外部池自动禁用 transition claim"))?
            != 0;
        Ok((count, claimed))
    }

    pub async fn set_nx_ex(
        &self,
        key: impl AsRef<str>,
        value: impl AsRef<str>,
        ttl_secs: usize,
    ) -> anyhow::Result<bool> {
        let mut manager = self.manager.clone();
        let result: Option<String> = redis::cmd("SET")
            .arg(self.key(key))
            .arg(value.as_ref())
            .arg("NX")
            .arg("EX")
            .arg(ttl_secs.max(1))
            .query_async(&mut manager)
            .await?;
        Ok(result.as_deref() == Some("OK"))
    }

    pub async fn release_lock(
        &self,
        key: impl AsRef<str>,
        value: impl AsRef<str>,
    ) -> anyhow::Result<bool> {
        let script = r#"
            if redis.call('GET', KEYS[1]) == ARGV[1] then
                return redis.call('DEL', KEYS[1])
            end
            return 0
        "#;
        let mut manager = self.manager.clone();
        let removed: i64 = redis::cmd("EVAL")
            .arg(script)
            .arg(1)
            .arg(self.key(key))
            .arg(value.as_ref())
            .query_async(&mut manager)
            .await?;
        Ok(removed > 0)
    }

    pub async fn record_usage_summary(&self, record: &UsageRecord) -> anyhow::Result<bool> {
        self.ensure_observability_usage_store("record usage summary")?;
        self.record_usage_summary_with_cache_read_limit(
            record,
            USAGE_CACHE_READ_INLINE_BUCKET_LIMIT,
        )
        .await
    }

    async fn record_usage_summary_with_cache_read_limit(
        &self,
        record: &UsageRecord,
        cache_read_bucket_limit: usize,
    ) -> anyhow::Result<bool> {
        let created_at = DateTime::parse_from_rfc3339(&record.created_at)
            .map(|created_at| created_at.with_timezone(&Utc))
            .unwrap_or_else(|_| Utc::now());
        let permit = self
            .usage_summary_write_gate
            .acquire()
            .await
            .map_err(|_| anyhow::anyhow!("Redis usage summary 写入 gate 已关闭"))?;
        let snapshot_member = usage_dimension_hash(&record.id);
        let seen_key = self.key(format!("usage:summary:seen:{snapshot_member}"));
        let snapshot_key = self.key(usage_record_key(&snapshot_member));
        let snapshot_index_key = self.key(USAGE_RECORDS_INDEX_KEY);
        let snapshot_item_key_prefix = self.key("usage:records:item:");
        let snapshot_encoded = serde_json::to_string(record)?;
        let snapshot_cutoff_ms = Utc::now()
            .timestamp_millis()
            .saturating_sub((USAGE_RECORDS_TTL_SECS as i64).saturating_mul(1000));
        let mut manager = self.manager.clone();
        let realtime_key = usage_realtime_bucket_key(created_at.timestamp());
        let totals_key = self.key(USAGE_SUMMARY_TOTALS_KEY);
        let cache_read_key = self.key(USAGE_SUMMARY_CACHE_READ_KEY);
        let cache_read_index_key = self.key(USAGE_SUMMARY_CACHE_READ_INDEX_KEY);
        let cache_read_bucket = record.cache_read_input_tokens.max(0).to_string();
        let dashboard_cache_read_key = self.key(usage_dashboard_cache_read_bucket_key(
            usage_dashboard_hour_start(created_at.clone()).timestamp(),
        ));
        let realtime_key = self.key(realtime_key);

        let mut pipe = GuardedUsagePipeline::default();
        pipe.atomic()
            .cmd("HINCRBY")
            .arg(&totals_key)
            .arg("total_requests")
            .arg(1i64)
            .cmd("HINCRBY")
            .arg(&totals_key)
            .arg(if record.status == UsageRecordStatus::Success {
                "success_requests"
            } else {
                "error_requests"
            })
            .arg(1i64)
            .cmd("HINCRBY")
            .arg(&totals_key)
            .arg(if record.stream {
                "stream_requests"
            } else {
                "non_stream_requests"
            })
            .arg(1i64)
            .cmd("HINCRBY")
            .arg(&totals_key)
            .arg("total_input_tokens")
            .arg(record.total_input_tokens as i64)
            .cmd("HINCRBY")
            .arg(&totals_key)
            .arg("total_output_tokens")
            .arg(record.output_tokens as i64)
            .cmd("HINCRBY")
            .arg(&totals_key)
            .arg("total_cache_read_input_tokens")
            .arg(record.cache_read_input_tokens as i64)
            .cmd("HINCRBY")
            .arg(&totals_key)
            .arg("total_cache_creation_input_tokens")
            .arg(record.cache_creation_input_tokens as i64)
            .cmd("HINCRBYFLOAT")
            .arg(&totals_key)
            .arg("total_estimated_cost_usd")
            .arg(record.estimated_cost_usd)
            .cmd("HINCRBYFLOAT")
            .arg(&totals_key)
            .arg("total_original_cost_usd")
            .arg(record.original_cost_usd)
            .cmd("HINCRBYFLOAT")
            .arg(&totals_key)
            .arg("total_kiro_metering_usage")
            .arg(record.kiro_metering_usage)
            .cmd("HINCRBY")
            .arg(&totals_key)
            .arg(if record.pricing_available {
                "priced_requests"
            } else {
                "unpriced_requests"
            })
            .arg(1i64)
            .cmd("HINCRBY")
            .arg(&totals_key)
            .arg("simulated_requests")
            .arg(if record.simulated { 1i64 } else { 0i64 })
            .cmd("HINCRBY")
            .arg(&totals_key)
            .arg("upstream_metadata_requests")
            .arg(if record.usage_source == UsageSource::UpstreamMetadata {
                1i64
            } else {
                0i64
            })
            .cmd("HINCRBY")
            .arg(&totals_key)
            .arg("local_prompt_cache_requests")
            .arg(if record.usage_source == UsageSource::LocalPromptCache {
                1i64
            } else {
                0i64
            })
            .cmd("HINCRBY")
            .arg(&totals_key)
            .arg("local_prompt_cache_input_tokens")
            .arg(if record.usage_source == UsageSource::LocalPromptCache {
                record.total_input_tokens as i64
            } else {
                0i64
            })
            .cmd("HINCRBY")
            .arg(&totals_key)
            .arg("local_prompt_cache_read_input_tokens")
            .arg(if record.usage_source == UsageSource::LocalPromptCache {
                record.cache_read_input_tokens as i64
            } else {
                0i64
            })
            .cmd("HINCRBY")
            .arg(&totals_key)
            .arg("local_prompt_cache_creation_input_tokens")
            .arg(if record.usage_source == UsageSource::LocalPromptCache {
                record.cache_creation_input_tokens as i64
            } else {
                0i64
            })
            .cmd("HINCRBY")
            .arg(&cache_read_key)
            .arg(&cache_read_bucket)
            .arg(1i64)
            .cmd("ZADD")
            .arg(&cache_read_index_key)
            .arg(record.cache_read_input_tokens)
            .arg(&cache_read_bucket)
            .cmd("HINCRBY")
            .arg(&realtime_key)
            .arg("requests")
            .arg(1i64)
            .cmd("HINCRBY")
            .arg(&realtime_key)
            .arg(if record.status == UsageRecordStatus::Success {
                "success_requests"
            } else {
                "error_requests"
            })
            .arg(1i64)
            .cmd("HINCRBY")
            .arg(&realtime_key)
            .arg("input_tokens")
            .arg(record.total_input_tokens as i64)
            .cmd("HINCRBY")
            .arg(&realtime_key)
            .arg("output_tokens")
            .arg(record.output_tokens as i64)
            .cmd("HINCRBY")
            .arg(&realtime_key)
            .arg("billable_input_tokens")
            .arg(record.billable_input_tokens as i64)
            .cmd("EXPIRE")
            .arg(&realtime_key)
            .arg(USAGE_REALTIME_BUCKET_TTL_SECS);

        append_external_pool_usage_summary(&mut pipe, &totals_key, record);
        append_usage_top_aggregate(
            &mut pipe,
            &self.key(USAGE_SUMMARY_TOP_CREDENTIALS_KEY),
            record.credential_id.map(|id| id.to_string()),
            record.credential_label.clone(),
            record,
            |key| self.key(usage_top_metrics_key("credential", key)),
        );
        append_usage_top_aggregate(
            &mut pipe,
            &self.key(USAGE_SUMMARY_TOP_CONVERSATIONS_KEY),
            record.conversation_id.clone(),
            None,
            record,
            |key| self.key(usage_top_metrics_key("conversation", key)),
        );
        append_usage_dashboard_rollups(&mut pipe, self, record, created_at);
        append_usage_dashboard_top_aggregate(
            &mut pipe,
            &self.key(USAGE_DASHBOARD_TOP_MODELS_KEY),
            "model",
            Some(non_empty_or_unknown(&record.model)),
            None,
            record,
            |key| self.key(usage_dashboard_top_metrics_key("model", key)),
        );
        append_usage_dashboard_top_aggregate(
            &mut pipe,
            &self.key(USAGE_DASHBOARD_TOP_CREDENTIALS_KEY),
            "credential",
            record.credential_id.map(|id| id.to_string()),
            record.credential_label.clone(),
            record,
            |key| self.key(usage_dashboard_top_metrics_key("credential", key)),
        );
        append_usage_dashboard_top_aggregate(
            &mut pipe,
            &self.key(USAGE_DASHBOARD_TOP_ENDPOINTS_KEY),
            "endpoint",
            Some(non_empty_or_unknown(&record.endpoint)),
            None,
            record,
            |key| self.key(usage_dashboard_top_metrics_key("endpoint", key)),
        );
        append_usage_dashboard_top_aggregate(
            &mut pipe,
            &self.key(USAGE_DASHBOARD_TOP_EXTERNAL_POOLS_KEY),
            "external_pool",
            record.external_pool_id.map(|id| id.to_string()),
            record.external_pool_name.clone(),
            record,
            |key| self.key(usage_dashboard_top_metrics_key("external_pool", key)),
        );
        if record.status != UsageRecordStatus::Success {
            append_usage_dashboard_top_aggregate(
                &mut pipe,
                &self.key(USAGE_DASHBOARD_TOP_ERRORS_KEY),
                "error",
                Some(
                    record
                        .error_type
                        .as_deref()
                        .map(str::trim)
                        .filter(|value| !value.is_empty())
                        .unwrap_or(usage_status_value(record.status))
                        .to_string(),
                ),
                record
                    .error_message
                    .as_deref()
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_string),
                record,
                |key| self.key(usage_dashboard_top_metrics_key("error", key)),
            );
        }

        let local_cutoff = self.usage_cleanup_watermark_micros.load(Ordering::Acquire);
        #[cfg(test)]
        self.usage_summary_write_round_trips
            .fetch_add(1, Ordering::Relaxed);
        let guarded_result = pipe
            .query_guarded_idempotent(
                &mut manager,
                &self.key(USAGE_CLEANUP_WATERMARK_KEY),
                &self.key(USAGE_DERIVED_CACHE_INVALIDATED_KEY),
                &seen_key,
                &cache_read_key,
                &dashboard_cache_read_key,
                created_at.timestamp_micros().max(0),
                local_cutoff,
                USAGE_SUMMARY_SEEN_TTL_SECS,
                &cache_read_bucket,
                cache_read_bucket_limit,
                &snapshot_key,
                &snapshot_index_key,
                USAGE_RECORDS_TTL_SECS,
                &snapshot_member,
                created_at.timestamp_millis(),
                snapshot_cutoff_ms,
                USAGE_RECORDS_MAX_CACHED,
                USAGE_RECORDS_TRIM_BATCH,
                &snapshot_item_key_prefix,
                &snapshot_encoded,
            )
            .await;
        drop(permit);
        let (accepted, effective_cutoff) = guarded_result?;
        self.usage_cleanup_watermark_micros
            .fetch_max(effective_cutoff, Ordering::AcqRel);
        Ok(accepted)
    }

    #[cfg(test)]
    async fn record_usage_record_snapshot(
        &self,
        record: &UsageRecord,
        created_at: DateTime<Utc>,
    ) -> anyhow::Result<bool> {
        self.record_usage_record_snapshot_with_limits(
            record,
            created_at,
            USAGE_RECORDS_MAX_CACHED,
            USAGE_RECORDS_TRIM_BATCH,
        )
        .await
    }

    #[cfg(test)]
    async fn record_usage_record_snapshot_with_limits(
        &self,
        record: &UsageRecord,
        created_at: DateTime<Utc>,
        max_cached: usize,
        trim_batch: usize,
    ) -> anyhow::Result<bool> {
        let member = usage_dimension_hash(&record.id);
        let record_key = self.key(usage_record_key(&member));
        let index_key = self.key(USAGE_RECORDS_INDEX_KEY);
        let item_key_prefix = self.key("usage:records:item:");
        let encoded = serde_json::to_string(record)?;
        let cutoff_ms = Utc::now()
            .timestamp_millis()
            .saturating_sub((USAGE_RECORDS_TTL_SECS as i64).saturating_mul(1000));
        let mut manager = self.manager.clone();
        let script = r#"
            local ttl = tonumber(ARGV[1])
            local member = ARGV[2]
            local score = tonumber(ARGV[3])
            local cutoff_ms = tonumber(ARGV[4])
            local max_cached = tonumber(ARGV[5])
            local trim_batch = tonumber(ARGV[6])
            local item_key_prefix = ARGV[7]
            local encoded = ARGV[8]
            local local_cutoff = tonumber(ARGV[9]) or 0
            local record_micros = tonumber(ARGV[10]) or 0
            local persisted_cutoff = tonumber(redis.call('GET', KEYS[3]) or '0')
            local effective_cutoff = persisted_cutoff
            if local_cutoff > effective_cutoff then
                redis.call('SET', KEYS[3], local_cutoff)
                effective_cutoff = local_cutoff
            end
            if record_micros < effective_cutoff then
                return {0, effective_cutoff}
            end
            if redis.call('EXISTS', KEYS[4]) == 1 then
                return {0, effective_cutoff}
            end

            redis.call('SETEX', KEYS[1], ttl, encoded)
            redis.call('ZADD', KEYS[2], score, member)
            redis.call('EXPIRE', KEYS[2], ttl)

            local expired = redis.call('ZRANGEBYSCORE', KEYS[2], '-inf', cutoff_ms, 'LIMIT', 0, trim_batch)
            if #expired > 0 then
                for i, old_member in ipairs(expired) do
                    redis.call('DEL', item_key_prefix .. old_member)
                end
                redis.call('ZREM', KEYS[2], unpack(expired))
            end

            local overflow = redis.call('ZCARD', KEYS[2]) - max_cached
            if overflow > 0 then
                local limit = overflow
                if limit > trim_batch then
                    limit = trim_batch
                end
                local old_members = redis.call('ZRANGE', KEYS[2], 0, limit - 1)
                if #old_members > 0 then
                    for i, old_member in ipairs(old_members) do
                        redis.call('DEL', item_key_prefix .. old_member)
                    end
                    redis.call('ZREM', KEYS[2], unpack(old_members))
                end
            end

            return {1, effective_cutoff}
        "#;
        let local_cutoff = self.usage_cleanup_watermark_micros.load(Ordering::Acquire);
        let (accepted, effective_cutoff): (i64, i64) = redis::cmd("EVAL")
            .arg(script)
            .arg(4)
            .arg(&record_key)
            .arg(&index_key)
            .arg(self.key(USAGE_CLEANUP_WATERMARK_KEY))
            .arg(self.key(USAGE_DERIVED_CACHE_INVALIDATED_KEY))
            .arg(USAGE_RECORDS_TTL_SECS)
            .arg(&member)
            .arg(created_at.timestamp_millis())
            .arg(cutoff_ms)
            .arg(max_cached.max(1))
            .arg(trim_batch.max(1))
            .arg(item_key_prefix)
            .arg(encoded)
            .arg(local_cutoff)
            .arg(created_at.timestamp_micros().max(0))
            .query_async(&mut manager)
            .await?;
        self.usage_cleanup_watermark_micros
            .fetch_max(effective_cutoff, Ordering::AcqRel);
        Ok(accepted != 0)
    }

    pub async fn usage_records_page(
        &self,
        query: UsageRecordQuery,
        page: usize,
        limit: usize,
    ) -> anyhow::Result<Option<UsageRecordsPageResult>> {
        self.ensure_observability_usage_store("read usage record snapshots")?;
        if self.usage_derived_cache_is_invalidated().await? {
            return Ok(None);
        }
        let page = page.max(1);
        let limit = if limit == 0 { 20 } else { limit.min(1000) };
        if let Some(request_id) = query
            .request_id
            .as_deref()
            .map(str::trim)
            .filter(|request_id| !request_id.is_empty())
        {
            if page > 1 {
                return Ok(Some(UsageRecordsPageResult {
                    page,
                    limit,
                    has_next: false,
                    records: Vec::new(),
                }));
            }
            let mut manager = self.manager.clone();
            let value: Option<String> = manager.get(self.key(usage_record_key(request_id))).await?;
            let mut records = Vec::new();
            if let Some(value) = value {
                if let Ok(record) = serde_json::from_str::<UsageRecord>(&value) {
                    if usage_record_matches_query(&record, &query) {
                        records.push(record);
                    }
                }
            }
            return Ok(Some(UsageRecordsPageResult {
                page,
                limit,
                has_next: false,
                records,
            }));
        }
        let target_start = page.saturating_sub(1).saturating_mul(limit);
        let target_len = limit.saturating_add(1);
        let target_matches = target_start.saturating_add(target_len);

        let mut manager = self.manager.clone();
        let index_key = self.key(USAGE_RECORDS_INDEX_KEY);
        let total_indexed: usize = manager.zcard(&index_key).await?;
        if total_indexed == 0 {
            return Ok(None);
        }
        if target_start >= total_indexed {
            return Ok(None);
        }

        let mut offset = 0usize;
        let mut scanned = 0usize;
        let mut matched = Vec::with_capacity(target_matches.min(256));
        while offset < total_indexed
            && matched.len() < target_matches
            && scanned < USAGE_RECORDS_QUERY_SCAN_LIMIT
        {
            let batch_size = (target_matches.saturating_sub(matched.len()))
                .max(limit)
                .min(250);
            let stop = offset
                .saturating_add(batch_size)
                .saturating_sub(1)
                .min(total_indexed.saturating_sub(1));
            let members: Vec<String> = manager
                .zrevrange(&index_key, offset as isize, stop as isize)
                .await?;
            if members.is_empty() {
                break;
            }
            scanned = scanned.saturating_add(members.len());

            let mut pipe = redis::pipe();
            for member in &members {
                pipe.cmd("GET").arg(self.key(usage_record_key(member)));
            }
            let values: Vec<Option<String>> = pipe.query_async(&mut manager).await?;
            for value in values.into_iter().flatten() {
                let Ok(record) = serde_json::from_str::<UsageRecord>(&value) else {
                    continue;
                };
                if usage_record_matches_query(&record, &query) {
                    matched.push(record);
                    if matched.len() >= target_matches {
                        break;
                    }
                }
            }

            offset = stop.saturating_add(1);
        }

        if matched.len() < target_matches
            && offset < total_indexed
            && scanned >= USAGE_RECORDS_QUERY_SCAN_LIMIT
        {
            return Ok(None);
        }

        let mut records = matched
            .into_iter()
            .skip(target_start)
            .take(target_len)
            .collect::<Vec<_>>();
        let has_next = records.len() > limit;
        if has_next {
            records.truncate(limit);
        }

        Ok(Some(UsageRecordsPageResult {
            page,
            limit,
            has_next,
            records,
        }))
    }

    pub async fn usage_summary(
        &self,
        high_cache_threshold: i32,
    ) -> anyhow::Result<Option<UsageSummary>> {
        self.ensure_observability_usage_store("read usage summary")?;
        let Some(totals) = self.usage_totals_if_valid().await? else {
            return Ok(None);
        };

        let Some(high_cache_requests) = self.high_cache_requests(high_cache_threshold).await?
        else {
            tracing::warn!(
                high_cache_threshold,
                "Redis usage summary cache-read bucket cardinality exceeds inline limit; falling back to PgSQL rollup"
            );
            return Ok(None);
        };

        let realtime = self.usage_realtime_stats().await?;
        let top_credentials = self
            .usage_top_aggregates(USAGE_SUMMARY_TOP_CREDENTIALS_KEY, "credential")
            .await?;
        let top_conversations = self
            .usage_top_aggregates(USAGE_SUMMARY_TOP_CONVERSATIONS_KEY, "conversation")
            .await?;

        Ok(Some(UsageSummary {
            total_requests: usage_usize(&totals, "total_requests"),
            success_requests: usage_usize(&totals, "success_requests"),
            error_requests: usage_usize(&totals, "error_requests"),
            high_cache_requests,
            total_input_tokens: usage_i64(&totals, "total_input_tokens"),
            total_output_tokens: usage_i64(&totals, "total_output_tokens"),
            total_cache_read_input_tokens: usage_i64(&totals, "total_cache_read_input_tokens"),
            total_cache_creation_input_tokens: usage_i64(
                &totals,
                "total_cache_creation_input_tokens",
            ),
            total_estimated_cost_usd: usage_f64(&totals, "total_estimated_cost_usd"),
            total_original_cost_usd: usage_f64(&totals, "total_original_cost_usd"),
            total_kiro_metering_usage: usage_f64(&totals, "total_kiro_metering_usage"),
            priced_requests: usage_usize(&totals, "priced_requests"),
            unpriced_requests: usage_usize(&totals, "unpriced_requests"),
            local_prompt_cache_requests: usage_usize(&totals, "local_prompt_cache_requests"),
            local_prompt_cache_input_tokens: usage_i64(&totals, "local_prompt_cache_input_tokens"),
            local_prompt_cache_read_input_tokens: usage_i64(
                &totals,
                "local_prompt_cache_read_input_tokens",
            ),
            local_prompt_cache_creation_input_tokens: usage_i64(
                &totals,
                "local_prompt_cache_creation_input_tokens",
            ),
            simulated_requests: usage_usize(&totals, "simulated_requests"),
            upstream_metadata_requests: usage_usize(&totals, "upstream_metadata_requests"),
            external_pool_billing: UsageExternalPoolBillingSummary {
                requests: usage_usize(&totals, "external_pool_requests"),
                priced_requests: usage_usize(&totals, "external_pool_priced_requests"),
                unpriced_requests: usage_usize(&totals, "external_pool_unpriced_requests"),
                cost_floor_applied_requests: usage_usize(
                    &totals,
                    "external_pool_cost_floor_applied_requests",
                ),
                raw_cost_usd: usage_f64(&totals, "external_pool_raw_cost_usd"),
                shaped_cost_usd: usage_f64(&totals, "external_pool_shaped_cost_usd"),
                uplifted_cost_usd: usage_f64(&totals, "external_pool_uplifted_cost_usd"),
                profit_usd: usage_f64(&totals, "external_pool_profit_usd"),
                reported_cost_usd: usage_f64(&totals, "external_pool_reported_cost_usd"),
                billable_cost_usd: usage_f64(&totals, "external_pool_billable_cost_usd"),
                cost_floor_delta_usd: usage_f64(&totals, "external_pool_cost_floor_delta_usd"),
            },
            realtime,
            top_credentials,
            top_conversations,
        }))
    }

    async fn high_cache_requests(
        &self,
        high_cache_threshold: i32,
    ) -> anyhow::Result<Option<usize>> {
        let mut manager = self.manager.clone();
        let cache_read_key = self.key(USAGE_SUMMARY_CACHE_READ_KEY);
        let cache_read_bucket_count: usize = manager.hlen(&cache_read_key).await?;
        if cache_read_bucket_count == 0 {
            return Ok(Some(0));
        }
        if cache_read_bucket_count > USAGE_CACHE_READ_INLINE_BUCKET_LIMIT {
            tracing::warn!(
                high_cache_threshold,
                cache_read_buckets = cache_read_bucket_count,
                inline_bucket_limit = USAGE_CACHE_READ_INLINE_BUCKET_LIMIT,
                "Redis usage high-cache summary read skipped due to high cardinality"
            );
            return Ok(None);
        }

        let started_at = std::time::Instant::now();
        let cache_read_totals: HashMap<String, String> = manager.hgetall(&cache_read_key).await?;
        let high_cache_requests = cache_read_totals
            .iter()
            .filter_map(|(tokens, requests)| {
                let tokens = tokens.parse::<i32>().ok()?;
                let requests = requests.parse::<usize>().ok()?;
                (tokens >= high_cache_threshold).then_some(requests)
            })
            .sum();

        let elapsed_ms = started_at.elapsed().as_millis();
        if elapsed_ms >= 10 || cache_read_bucket_count >= USAGE_CACHE_READ_INLINE_WARN_BUCKET_LIMIT
        {
            tracing::debug!(
                high_cache_threshold,
                cache_read_buckets = cache_read_bucket_count,
                inline_bucket_limit = USAGE_CACHE_READ_INLINE_BUCKET_LIMIT,
                elapsed_ms = elapsed_ms.min(u128::from(u64::MAX)) as u64,
                "Redis usage high-cache summary read"
            );
        }
        Ok(Some(high_cache_requests))
    }

    pub async fn usage_dashboard(
        &self,
        timezone: Option<&str>,
        high_cache_threshold: i32,
    ) -> anyhow::Result<Option<UsageDashboardResponse>> {
        self.ensure_observability_usage_store("read usage dashboard")?;
        let started_at = std::time::Instant::now();
        let Some(totals) = self.usage_totals_if_valid().await? else {
            return Ok(None);
        };
        let lifetime_requests = usage_usize(&totals, "total_requests");

        let now = Utc::now();
        let (timezone, offset) = usage_dashboard_timezone(timezone);
        let window_specs = usage_dashboard_windows(now, offset);
        let hourly_specs = usage_dashboard_hourly_windows(now, offset);
        let daily_specs = usage_dashboard_daily_windows(now, offset);
        let external_pool_index = self.dashboard_external_pool_index().await?;
        let bucket_cache = self
            .dashboard_bucket_cache(
                &window_specs,
                &hourly_specs,
                &daily_specs,
                &external_pool_index,
            )
            .await?;
        let mut windows = Vec::with_capacity(window_specs.len());
        for spec in &window_specs {
            windows.push(self.dashboard_window_from_cache(
                spec,
                high_cache_threshold,
                &external_pool_index,
                &bucket_cache,
            ));
        }

        let has_window_data = windows
            .iter()
            .any(|window| window.summary.total_requests > 0);
        if lifetime_requests > 0 && !has_window_data {
            return Ok(None);
        }

        let (models, models_total) = self
            .dashboard_top_aggregates(USAGE_DASHBOARD_TOP_MODELS_KEY, "model")
            .await?;
        let (credentials, credentials_total) = self
            .dashboard_top_aggregates(USAGE_DASHBOARD_TOP_CREDENTIALS_KEY, "credential")
            .await?;
        let (endpoints, endpoints_total) = self
            .dashboard_top_aggregates(USAGE_DASHBOARD_TOP_ENDPOINTS_KEY, "endpoint")
            .await?;
        let (errors, errors_total) = self
            .dashboard_top_aggregates(USAGE_DASHBOARD_TOP_ERRORS_KEY, "error")
            .await?;
        let mut top = UsageDashboardTop::empty("lifetime");
        top.models = models;
        top.credentials = credentials;
        top.endpoints = endpoints;
        top.errors = errors;
        top.models_total = models_total;
        top.credentials_total = credentials_total;
        top.endpoints_total = endpoints_total;
        top.errors_total = errors_total;
        top.models_truncated = models_total > top.models.len();
        top.credentials_truncated = credentials_total > top.credentials.len();
        top.endpoints_truncated = endpoints_total > top.endpoints.len();
        top.errors_truncated = errors_total > top.errors.len();

        let elapsed_ms = started_at.elapsed().as_millis();
        if elapsed_ms >= 250 {
            tracing::warn!(
                elapsed_ms = elapsed_ms.min(u128::from(u64::MAX)) as u64,
                external_pool_count = external_pool_index.len(),
                "Redis usage dashboard read was slow"
            );
        } else {
            tracing::debug!(
                elapsed_ms = elapsed_ms.min(u128::from(u64::MAX)) as u64,
                external_pool_count = external_pool_index.len(),
                "Redis usage dashboard read"
            );
        }

        Ok(Some(UsageDashboardResponse {
            generated_at: now.to_rfc3339(),
            timezone,
            windows,
            series: UsageDashboardSeries {
                hourly_24h: self.dashboard_series_from_cache(&hourly_specs, &bucket_cache),
                daily_7d: self.dashboard_series_from_cache(&daily_specs, &bucket_cache),
            },
            top,
        }))
    }

    pub async fn usage_dashboard_windows_only(
        &self,
        timezone: Option<&str>,
        high_cache_threshold: i32,
    ) -> anyhow::Result<Option<(String, String, Vec<UsageDashboardWindow>)>> {
        self.ensure_observability_usage_store("read usage dashboard windows")?;
        let Some(totals) = self.usage_totals_if_valid().await? else {
            return Ok(None);
        };
        let lifetime_requests = usage_usize(&totals, "total_requests");

        let now = Utc::now();
        let (timezone, offset) = usage_dashboard_timezone(timezone);
        let window_specs = usage_dashboard_windows(now, offset);
        let external_pool_index = self.dashboard_external_pool_index().await?;
        let bucket_cache = self
            .dashboard_bucket_cache(&window_specs, &[], &[], &external_pool_index)
            .await?;
        let mut windows = Vec::with_capacity(window_specs.len());
        for spec in &window_specs {
            windows.push(self.dashboard_window_from_cache(
                spec,
                high_cache_threshold,
                &external_pool_index,
                &bucket_cache,
            ));
        }

        let has_window_data = windows
            .iter()
            .any(|window| window.summary.total_requests > 0);
        if lifetime_requests > 0 && !has_window_data {
            return Ok(None);
        }

        Ok(Some((now.to_rfc3339(), timezone, windows)))
    }

    pub async fn usage_dashboard_series_only(
        &self,
        timezone: Option<&str>,
    ) -> anyhow::Result<Option<(String, String, UsageDashboardSeries)>> {
        self.ensure_observability_usage_store("read usage dashboard series")?;
        let Some(_totals) = self.usage_totals_if_valid().await? else {
            return Ok(None);
        };

        let now = Utc::now();
        let (timezone, offset) = usage_dashboard_timezone(timezone);
        let hourly_specs = usage_dashboard_hourly_windows(now, offset);
        let daily_specs = usage_dashboard_daily_windows(now, offset);
        let hourly_cache = self.dashboard_series_cache(&hourly_specs).await?;
        let daily_cache = self.dashboard_series_cache(&daily_specs).await?;
        Ok(Some((
            now.to_rfc3339(),
            timezone,
            UsageDashboardSeries {
                hourly_24h: self.dashboard_series_from_cache(&hourly_specs, &hourly_cache),
                daily_7d: self.dashboard_series_from_cache(&daily_specs, &daily_cache),
            },
        )))
    }

    pub async fn usage_dashboard_top_only(
        &self,
    ) -> anyhow::Result<Option<(String, UsageDashboardTop)>> {
        self.ensure_observability_usage_store("read usage dashboard top")?;
        let Some(_totals) = self.usage_totals_if_valid().await? else {
            return Ok(None);
        };

        let now = Utc::now();
        Ok(Some((now.to_rfc3339(), {
            let mut top = UsageDashboardTop::empty("lifetime");
            let (models, models_total) = self
                .dashboard_top_aggregates(USAGE_DASHBOARD_TOP_MODELS_KEY, "model")
                .await?;
            let (credentials, credentials_total) = self
                .dashboard_top_aggregates(USAGE_DASHBOARD_TOP_CREDENTIALS_KEY, "credential")
                .await?;
            let (endpoints, endpoints_total) = self
                .dashboard_top_aggregates(USAGE_DASHBOARD_TOP_ENDPOINTS_KEY, "endpoint")
                .await?;
            let (errors, errors_total) = self
                .dashboard_top_aggregates(USAGE_DASHBOARD_TOP_ERRORS_KEY, "error")
                .await?;
            top.models = models;
            top.credentials = credentials;
            top.endpoints = endpoints;
            top.errors = errors;
            top.models_total = models_total;
            top.credentials_total = credentials_total;
            top.endpoints_total = endpoints_total;
            top.errors_total = errors_total;
            top.models_truncated = models_total > top.models.len();
            top.credentials_truncated = credentials_total > top.credentials.len();
            top.endpoints_truncated = endpoints_total > top.endpoints.len();
            top.errors_truncated = errors_total > top.errors.len();
            top
        })))
    }

    pub async fn clear_usage_summary_aggregates_bounded(
        &self,
        cancel: Option<&AtomicBool>,
    ) -> anyhow::Result<RedisPatternDeleteStats> {
        self.ensure_observability_usage_store("clear usage summary aggregates")?;
        let mut stats = self
            .delete_pattern_bounded("usage:summary:*", cancel)
            .await?;
        stats.merge(
            self.delete_pattern_bounded("usage:dashboard:*", cancel)
                .await?,
        );
        Ok(stats)
    }

    #[cfg(test)]
    pub async fn clear_usage_summary(&self) -> anyhow::Result<usize> {
        let mut stats = self.clear_usage_summary_aggregates_bounded(None).await?;
        stats.merge(self.clear_usage_record_snapshots_bounded(None).await?);
        if stats.pass_limit_reached {
            anyhow::bail!(
                "Redis usage summary cleanup did not converge after {} passes",
                REDIS_PATTERN_DELETE_MAX_PASSES
            );
        }
        Ok(stats.deleted_keys)
    }

    pub async fn clear_usage_record_snapshots_bounded(
        &self,
        cancel: Option<&AtomicBool>,
    ) -> anyhow::Result<RedisPatternDeleteStats> {
        self.ensure_observability_usage_store("clear usage record snapshots")?;
        let (initial_index_deleted, initial_fallback) =
            self.unlink_count(USAGE_RECORDS_INDEX_KEY).await?;
        let mut stats = self
            .delete_pattern_bounded("usage:records:item:*", cancel)
            .await?;
        let (final_index_deleted, final_fallback) =
            self.unlink_count(USAGE_RECORDS_INDEX_KEY).await?;
        stats.deleted_keys = stats
            .deleted_keys
            .saturating_add(initial_index_deleted)
            .saturating_add(final_index_deleted);
        stats.delete_commands = stats
            .delete_commands
            .saturating_add(usize::from(initial_index_deleted > 0))
            .saturating_add(usize::from(final_index_deleted > 0));
        stats.max_command_keys = stats.max_command_keys.max(usize::from(
            initial_index_deleted > 0 || final_index_deleted > 0,
        ));
        stats.used_del_fallback |= initial_fallback || final_fallback;
        Ok(stats)
    }

    async fn usage_realtime_stats(&self) -> anyhow::Result<UsageRealtimeStats> {
        let now = Utc::now().timestamp();
        let mut pipe = redis::pipe();
        for offset in 0..REALTIME_USAGE_WINDOW_SECS as i64 {
            pipe.cmd("HGETALL")
                .arg(self.key(usage_realtime_bucket_key(now - offset)));
        }
        let mut manager = self.manager.clone();
        let buckets: Vec<HashMap<String, String>> = pipe.query_async(&mut manager).await?;
        let mut requests = 0usize;
        let mut success_requests = 0usize;
        let mut error_requests = 0usize;
        let mut input_tokens = 0i64;
        let mut output_tokens = 0i64;
        let mut billable_input_tokens = 0i64;
        for bucket in buckets {
            requests += usage_usize(&bucket, "requests");
            success_requests += usage_usize(&bucket, "success_requests");
            error_requests += usage_usize(&bucket, "error_requests");
            input_tokens += usage_i64(&bucket, "input_tokens");
            output_tokens += usage_i64(&bucket, "output_tokens");
            billable_input_tokens += usage_i64(&bucket, "billable_input_tokens");
        }
        Ok(UsageRealtimeStats::from_totals_with_status(
            REALTIME_USAGE_WINDOW_SECS,
            requests,
            success_requests,
            error_requests,
            input_tokens,
            output_tokens,
            billable_input_tokens,
        ))
    }

    async fn usage_top_aggregates(
        &self,
        index_key: &str,
        dimension: &str,
    ) -> anyhow::Result<Vec<UsageAggregate>> {
        let mut manager = self.manager.clone();
        let keys: Vec<String> = manager.zrevrange(self.key(index_key), 0, 9).await?;
        if keys.is_empty() {
            return Ok(Vec::new());
        }

        let mut pipe = redis::pipe();
        for key in &keys {
            pipe.cmd("HGETALL")
                .arg(self.key(usage_top_metrics_key(dimension, key)));
        }
        let metrics_list: Vec<HashMap<String, String>> = pipe.query_async(&mut manager).await?;
        let mut items = Vec::with_capacity(keys.len());
        for (key, metrics) in keys.into_iter().zip(metrics_list) {
            if metrics.is_empty() {
                continue;
            }
            items.push(UsageAggregate {
                key: metrics.get("key").cloned().unwrap_or(key),
                label: metrics
                    .get("label")
                    .filter(|value| !value.is_empty())
                    .cloned(),
                requests: usage_usize(&metrics, "requests"),
                cache_read_input_tokens: usage_i64(&metrics, "cache_read_input_tokens"),
                cache_creation_input_tokens: usage_i64(&metrics, "cache_creation_input_tokens"),
                estimated_cost_usd: usage_f64(&metrics, "estimated_cost_usd"),
                original_cost_usd: usage_f64(&metrics, "original_cost_usd"),
            });
        }
        Ok(items)
    }

    fn dashboard_window_from_cache(
        &self,
        spec: &UsageDashboardWindowSpec,
        high_cache_threshold: i32,
        external_pool_index: &[RedisExternalPoolIndexItem],
        cache: &DashboardBucketCache,
    ) -> UsageDashboardWindow {
        let totals = cache.sum_bucket("global", "all", spec);
        let high_cache_requests = cache.high_cache_requests(spec, high_cache_threshold);
        let total_requests = usage_usize(&totals, "total_requests");
        let mut summary = dashboard_summary_from_values(&totals, high_cache_requests);
        summary.status_breakdown = self.dashboard_breakdown_from_cache(
            spec,
            "status",
            &USAGE_STATUS_VALUES,
            usage_status_label,
            total_requests,
            cache,
        );
        summary.usage_source_breakdown = self.dashboard_breakdown_from_cache(
            spec,
            "usage_source",
            &USAGE_SOURCE_VALUES,
            usage_source_label,
            total_requests,
            cache,
        );
        summary.external_pool_billing_by_pool = self
            .dashboard_external_pool_billing_by_pool_from_cache(spec, external_pool_index, cache);

        UsageDashboardWindow {
            key: spec.key.clone(),
            label: spec.label.clone(),
            from: spec.from.to_rfc3339(),
            to: spec.to.to_rfc3339(),
            summary,
        }
    }

    async fn dashboard_external_pool_index(
        &self,
    ) -> anyhow::Result<Vec<RedisExternalPoolIndexItem>> {
        let mut manager = self.manager.clone();
        let pool_ids: Vec<String> = manager
            .zrevrange(
                self.key(USAGE_DASHBOARD_TOP_EXTERNAL_POOLS_KEY),
                0,
                USAGE_DASHBOARD_EXTERNAL_POOL_LIMIT,
            )
            .await?;
        if pool_ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut pipe = redis::pipe();
        for pool_id in pool_ids {
            pipe.cmd("HGETALL")
                .arg(self.key(usage_dashboard_top_metrics_key("external_pool", &pool_id)));
        }
        let metrics_list: Vec<HashMap<String, String>> = pipe.query_async(&mut manager).await?;
        Ok(metrics_list
            .into_iter()
            .map(|metrics| {
                let id = metrics.get("key").cloned().unwrap_or_default();
                let label = metrics
                    .get("label")
                    .filter(|value| !value.trim().is_empty())
                    .cloned()
                    .unwrap_or_else(|| format!("#{}", id));
                RedisExternalPoolIndexItem { id, label }
            })
            .filter(|item| !item.id.trim().is_empty())
            .collect())
    }

    async fn dashboard_top_aggregates(
        &self,
        index_key: &str,
        dimension: &str,
    ) -> anyhow::Result<(Vec<UsageTopAggregate>, usize)> {
        let mut manager = self.manager.clone();
        let total: usize = manager.zcard(self.key(index_key)).await?;
        let keys: Vec<String> = manager.zrevrange(self.key(index_key), 0, 9).await?;
        if keys.is_empty() {
            return Ok((Vec::new(), total));
        }

        let mut pipe = redis::pipe();
        for key in &keys {
            pipe.cmd("HGETALL")
                .arg(self.key(usage_dashboard_top_metrics_key(dimension, key)));
        }
        let metrics_list: Vec<HashMap<String, String>> = pipe.query_async(&mut manager).await?;
        let mut items = Vec::with_capacity(keys.len());
        for (key, metrics) in keys.into_iter().zip(metrics_list) {
            if metrics.is_empty() {
                continue;
            }
            items.push(UsageTopAggregate {
                key: metrics.get("key").cloned().unwrap_or(key),
                label: metrics
                    .get("label")
                    .filter(|value| !value.is_empty())
                    .cloned(),
                requests: usage_usize(&metrics, "requests"),
                error_requests: usage_usize(&metrics, "error_requests"),
                total_input_tokens: usage_i64(&metrics, "total_input_tokens"),
                billable_input_tokens: usage_i64(&metrics, "billable_input_tokens"),
                total_output_tokens: usage_i64(&metrics, "total_output_tokens"),
                total_cache_read_input_tokens: usage_i64(&metrics, "total_cache_read_input_tokens"),
                total_cache_creation_input_tokens: usage_i64(
                    &metrics,
                    "total_cache_creation_input_tokens",
                ),
                total_estimated_cost_usd: usage_f64(&metrics, "total_estimated_cost_usd"),
                total_original_cost_usd: usage_f64(&metrics, "total_original_cost_usd"),
                total_kiro_metering_usage: usage_f64(&metrics, "total_kiro_metering_usage"),
            });
        }
        items.sort_by_key(|item| {
            (
                std::cmp::Reverse((item.total_estimated_cost_usd * 1_000_000.0).round() as i64),
                std::cmp::Reverse(item.requests),
                std::cmp::Reverse(item.total_input_tokens),
            )
        });
        items.truncate(10);
        Ok((items, total))
    }

    #[allow(dead_code)]
    pub async fn get_session_binding(
        &self,
        session_id: &str,
    ) -> anyhow::Result<Option<SchedulerSessionBinding>> {
        self.get_json(session_binding_key(session_id)).await
    }

    pub async fn set_session_binding(
        &self,
        session_id: &str,
        binding: &SchedulerSessionBinding,
        ttl_secs: usize,
    ) -> anyhow::Result<SchedulerSessionBinding> {
        let encoded = serde_json::to_string(binding)?;
        let session_hash = session_hash(session_id);
        let script = format!(
            r#"
            local old = redis.call('GET', KEYS[1])
            local next = cjson.decode(ARGV[3])
            if old then
                local ok, parsed = pcall(cjson.decode, old)
                if ok and parsed['credential_id'] then
                    local old_id = tostring(parsed['credential_id'])
                    if old_id ~= ARGV[2] then
                        redis.call('SREM', ARGV[5] .. old_id, ARGV[1])
                    else
                        next['soft_failure_count'] = tonumber(parsed['soft_failure_count'] or '0')
                    end
                end
            end
            local next_encoded = cjson.encode(next)
            redis.call('SET', KEYS[1], next_encoded, 'EX', ARGV[4])
            redis.call('SADD', ARGV[5] .. ARGV[2], ARGV[1])
            redis.call('EXPIRE', ARGV[5] .. ARGV[2], ARGV[4])
            local index_key = ARGV[5] .. ARGV[2]
            local session_key_prefix = ARGV[6]
            local sample = tonumber(ARGV[7])
            {SESSION_INDEX_PRUNE_LUA}
            return next_encoded
        "#
        );
        let mut manager = self.scheduler_manager();
        let actual: String = redis::cmd("EVAL")
            .arg(&script)
            .arg(1)
            .arg(self.key(session_binding_key(session_id)))
            .arg(&session_hash)
            .arg(binding.credential_id.to_string())
            .arg(encoded)
            .arg(ttl_secs.max(1))
            .arg(self.key("scheduler:sessions_by_credential:"))
            .arg(self.key("scheduler:session:"))
            .arg(SESSION_INDEX_PRUNE_SAMPLE)
            .query_async(&mut manager)
            .await?;
        Ok(serde_json::from_str(&actual)?)
    }

    pub async fn delete_session_binding_if_bound_to(
        &self,
        session_id: &str,
        credential_id: u64,
    ) -> anyhow::Result<bool> {
        let session_hash = session_hash(session_id);
        let script = r#"
            local old = redis.call('GET', KEYS[1])
            if not old then
                return 0
            end
            local ok, parsed = pcall(cjson.decode, old)
            if not ok or not parsed['credential_id'] then
                return 0
            end
            if tostring(parsed['credential_id']) ~= ARGV[2] then
                return 0
            end
            redis.call('DEL', KEYS[1])
            redis.call('SREM', ARGV[3] .. ARGV[2], ARGV[1])
            return 1
        "#;
        let mut manager = self.scheduler_manager();
        let deleted: i64 = redis::cmd("EVAL")
            .arg(script)
            .arg(1)
            .arg(self.key(session_binding_key(session_id)))
            .arg(&session_hash)
            .arg(credential_id.to_string())
            .arg(self.key("scheduler:sessions_by_credential:"))
            .query_async(&mut manager)
            .await?;
        Ok(deleted == 1)
    }

    pub async fn delete_sessions_for_credential(
        &self,
        credential_id: u64,
    ) -> anyhow::Result<usize> {
        let set_key = self.key(sessions_by_credential_key(credential_id));
        let mut manager = self.scheduler_manager();
        let session_hashes: Vec<String> = manager.smembers(&set_key).await?;
        let mut deleted = 0usize;
        let script = r#"
            local raw = redis.call('GET', KEYS[1])
            if not raw then
                redis.call('SREM', KEYS[2], ARGV[1])
                return 0
            end
            local ok, parsed = pcall(cjson.decode, raw)
            if not ok or tostring(parsed['credential_id']) ~= ARGV[2] then
                redis.call('SREM', KEYS[2], ARGV[1])
                return 0
            end
            redis.call('DEL', KEYS[1])
            redis.call('SREM', KEYS[2], ARGV[1])
            return 1
        "#;
        for session_hash in &session_hashes {
            let removed: i64 = redis::cmd("EVAL")
                .arg(script)
                .arg(2)
                .arg(self.key(format!("scheduler:session:{}", session_hash)))
                .arg(&set_key)
                .arg(session_hash)
                .arg(credential_id.to_string())
                .query_async(&mut manager)
                .await?;
            if removed > 0 {
                deleted += 1;
            }
        }
        Ok(deleted)
    }

    pub async fn record_session_soft_failure_with_state(
        &self,
        session_id: &str,
        credential_id: u64,
        ttl_secs: usize,
    ) -> anyhow::Result<Option<SchedulerSessionBinding>> {
        let session_hash = session_hash(session_id);
        let script = format!(
            r#"
            local raw = redis.call('GET', KEYS[1])
            if not raw then
                return nil
            end
            local ok, parsed = pcall(cjson.decode, raw)
            if not ok or not parsed['credential_id'] then
                return nil
            end
            if tostring(parsed['credential_id']) ~= ARGV[2] then
                return nil
            end
            parsed['soft_failure_count'] = tonumber(parsed['soft_failure_count'] or '0') + 1
            parsed['last_used_at'] = ARGV[3]
            local encoded = cjson.encode(parsed)
            redis.call('SET', KEYS[1], encoded, 'EX', ARGV[4])
            redis.call('SADD', ARGV[5] .. ARGV[2], ARGV[1])
            redis.call('EXPIRE', ARGV[5] .. ARGV[2], ARGV[4])
            local index_key = ARGV[5] .. ARGV[2]
            local session_key_prefix = ARGV[6]
            local sample = tonumber(ARGV[7])
            {SESSION_INDEX_PRUNE_LUA}
            return encoded
        "#
        );
        let mut manager = self.scheduler_manager();
        let encoded: Option<String> = redis::cmd("EVAL")
            .arg(&script)
            .arg(1)
            .arg(self.key(session_binding_key(session_id)))
            .arg(&session_hash)
            .arg(credential_id.to_string())
            .arg(Utc::now().to_rfc3339())
            .arg(ttl_secs.max(1))
            .arg(self.key("scheduler:sessions_by_credential:"))
            .arg(self.key("scheduler:session:"))
            .arg(SESSION_INDEX_PRUNE_SAMPLE)
            .query_async(&mut manager)
            .await?;
        encoded
            .map(|encoded| serde_json::from_str(&encoded).map_err(anyhow::Error::from))
            .transpose()
    }

    #[cfg(test)]
    pub async fn record_session_soft_failure(
        &self,
        session_id: &str,
        credential_id: u64,
        threshold: u32,
        ttl_secs: usize,
    ) -> anyhow::Result<bool> {
        Ok(self
            .record_session_soft_failure_with_state(session_id, credential_id, ttl_secs)
            .await?
            .is_some_and(|binding| binding.soft_failure_count >= threshold))
    }

    pub async fn clear_session_soft_failure_with_state(
        &self,
        session_id: &str,
        credential_id: u64,
        ttl_secs: usize,
    ) -> anyhow::Result<Option<SchedulerSessionBinding>> {
        let session_hash = session_hash(session_id);
        let script = format!(
            r#"
            local raw = redis.call('GET', KEYS[1])
            if not raw then
                return nil
            end
            local ok, parsed = pcall(cjson.decode, raw)
            if not ok or not parsed['credential_id'] then
                return nil
            end
            if tostring(parsed['credential_id']) ~= ARGV[2] then
                return nil
            end
            parsed['soft_failure_count'] = 0
            parsed['last_used_at'] = ARGV[3]
            local encoded = cjson.encode(parsed)
            redis.call('SET', KEYS[1], encoded, 'EX', ARGV[4])
            redis.call('SADD', ARGV[5] .. ARGV[2], ARGV[1])
            redis.call('EXPIRE', ARGV[5] .. ARGV[2], ARGV[4])
            local index_key = ARGV[5] .. ARGV[2]
            local session_key_prefix = ARGV[6]
            local sample = tonumber(ARGV[7])
            {SESSION_INDEX_PRUNE_LUA}
            return encoded
        "#
        );
        let mut manager = self.scheduler_manager();
        let encoded: Option<String> = redis::cmd("EVAL")
            .arg(&script)
            .arg(1)
            .arg(self.key(session_binding_key(session_id)))
            .arg(&session_hash)
            .arg(credential_id.to_string())
            .arg(Utc::now().to_rfc3339())
            .arg(ttl_secs.max(1))
            .arg(self.key("scheduler:sessions_by_credential:"))
            .arg(self.key("scheduler:session:"))
            .arg(SESSION_INDEX_PRUNE_SAMPLE)
            .query_async(&mut manager)
            .await?;
        encoded
            .map(|encoded| serde_json::from_str(&encoded).map_err(anyhow::Error::from))
            .transpose()
    }

    #[cfg(test)]
    pub async fn clear_session_soft_failure(
        &self,
        session_id: &str,
        credential_id: u64,
        ttl_secs: usize,
    ) -> anyhow::Result<()> {
        self.clear_session_soft_failure_with_state(session_id, credential_id, ttl_secs)
            .await?;
        Ok(())
    }

    #[allow(dead_code)]
    pub async fn set_scheduler_cooldown(
        &self,
        credential_id: u64,
        duration: StdDuration,
        reason: Option<String>,
    ) -> anyhow::Result<SchedulerCooldownState> {
        let ttl_ms = i64::try_from(duration.max(StdDuration::from_secs(1)).as_millis())?;
        // Dispatch checks the absolute fence against Redis TIME in the lease script.
        let script = scheduler_cooldown_script!(
            r#"
            local new_until = redis_now + tonumber(ARGV[1])
            local existing, state = read_cooldown(KEYS[1])
            if state and state.until_ms >= new_until then
                return existing
            end
            local encoded = cjson.encode({until_ms = new_until, reason = cjson.decode(ARGV[2])})
            redis.call('SET', KEYS[1], encoded, 'PX', ARGV[1])
            return encoded
        "#
        );
        let mut manager = self.scheduler_manager();
        let stored: String = redis::cmd("EVAL")
            .arg(script)
            .arg(1)
            .arg(self.key(scheduler_cooldown_key(credential_id)))
            .arg(ttl_ms)
            .arg(serde_json::to_string(&reason)?)
            .query_async(&mut manager)
            .await?;
        Ok(serde_json::from_str(&stored)?)
    }

    #[allow(dead_code)]
    pub async fn get_scheduler_cooldown(
        &self,
        credential_id: u64,
    ) -> anyhow::Result<Option<SchedulerCooldownState>> {
        let mut manager = self.scheduler_manager();
        let script = scheduler_cooldown_script!(
            r#"
            local raw = read_cooldown(KEYS[1])
            return {raw, redis_now}
        "#
        );
        let (stored, redis_now): (Option<String>, i64) = redis::cmd("EVAL")
            .arg(script)
            .arg(1)
            .arg(self.key(scheduler_cooldown_key(credential_id)))
            .query_async(&mut manager)
            .await?;
        let state: Option<SchedulerCooldownState> =
            stored.as_deref().map(serde_json::from_str).transpose()?;
        // Redis expires the key. A separate DEL could erase a concurrent renewal.
        Ok(state.filter(|value| value.until_ms > redis_now))
    }

    pub async fn clear_scheduler_cooldown(&self, credential_id: u64) -> anyhow::Result<()> {
        let mut manager = self.scheduler_manager();
        let index_key = scheduler_model_index_key(credential_id);
        let models: HashMap<String, String> = manager
            .hgetall(self.key(&index_key))
            .await
            .unwrap_or_default();
        let mut pipe = redis::pipe();
        pipe.cmd("DEL")
            .arg(self.key(scheduler_cooldown_key(credential_id)));
        for hash in models.keys() {
            pipe.cmd("DEL")
                .arg(self.key(scheduler_model_cooldown_key(credential_id, hash)));
        }
        let _: () = pipe.query_async(&mut manager).await?;
        Ok(())
    }

    pub async fn record_scheduler_transient_failure(
        &self,
        credential_id: u64,
        model: Option<&str>,
        kind: &str,
        reason: &str,
        retry_after: Option<StdDuration>,
        base_cooldown: StdDuration,
        max_cooldown: StdDuration,
        backoff_multiplier: f64,
        jitter_factor: f64,
        probation: StdDuration,
        ewma_alpha: f64,
        coalesce_window: StdDuration,
    ) -> anyhow::Result<(SchedulerCooldownState, SchedulerHealthState)> {
        let now = now_ms();
        let retry_after_ms = retry_after
            .map(|duration| duration.as_millis().max(1) as i64)
            .unwrap_or(-1);
        let model = model.map(str::trim).filter(|value| !value.is_empty());
        let model_hash = model.map(scheduler_model_hash);
        let cooldown_key = match model_hash.as_deref() {
            Some(hash) => scheduler_model_cooldown_key(credential_id, hash),
            None => scheduler_cooldown_key(credential_id),
        };
        let health_key = match model_hash.as_deref() {
            Some(hash) => scheduler_model_health_key(credential_id, hash),
            None => scheduler_health_key(credential_id),
        };
        let script = scheduler_cooldown_script!(
            r#"
            local now = tonumber(ARGV[1])
            -- Health timestamps use the caller's clock. The dispatch fence uses Redis TIME.
            local kind = ARGV[2]
            local reason = ARGV[3]
            local retry_after_ms = tonumber(ARGV[4])
            local base_ms = tonumber(ARGV[5])
            local max_ms = tonumber(ARGV[6])
            local multiplier = tonumber(ARGV[7])
            local jitter = tonumber(ARGV[8])
            local probation_ms = tonumber(ARGV[9])
            local alpha = tonumber(ARGV[10])
            local health_ttl = tonumber(ARGV[11])
            local model = ARGV[12]
            local model_hash = ARGV[13]
            local coalesce_window_ms = tonumber(ARGV[14])

            local health = {}
            local health_raw = redis.call('GET', KEYS[2])
            if health_raw then
                local ok, parsed = pcall(cjson.decode, health_raw)
                if ok and parsed then health = parsed end
            end
            local _, cooldown = read_cooldown(KEYS[1])
            local existing_until = cooldown and cooldown.until_ms or 0
            local last_error_at = tonumber(health['last_error_at_ms'] or '-1')
            local duplicate_wave = retry_after_ms < 0
                and existing_until > redis_now
                and health['last_error_kind'] == kind
                and last_error_at >= 0
                and now >= last_error_at
                and (now - last_error_at) <= coalesce_window_ms
            local streak = tonumber(health['transient_failure_streak'] or '0')
            if duplicate_wave then
                streak = math.max(streak, 1)
            else
                streak = streak + 1
            end
            local previous_error_rate = tonumber(health['recent_error_rate'] or '0')
            health['transient_failure_streak'] = streak
            health['recent_error_rate'] = previous_error_rate + alpha * (1 - previous_error_rate)
            health['last_error_kind'] = kind
            health['last_error_reason'] = reason
            health['last_error_at_ms'] = now

            local requested
            if retry_after_ms >= 0 then
                requested = retry_after_ms
            else
                requested = base_ms * (multiplier ^ math.max(streak - 1, 0)) * jitter
            end
            local duration_ms = math.max(1000, math.min(max_ms, math.floor(requested + 0.5)))
            local candidate_until = redis_now + duration_ms

            if duplicate_wave and cooldown then
                -- Keep the current cooldown deadline for concurrent failures in the same burst.
            else
                local candidate_cooldown = {until_ms = candidate_until, reason = reason}
                if model ~= '' then candidate_cooldown['model'] = model end
                if cooldown and existing_until >= candidate_until then
                    -- Keep the longer existing cooldown.
                else
                    cooldown = candidate_cooldown
                end
            end

            local current_probation = tonumber(health['probation_until_ms'] or '0')
            local remaining_ms = math.max(1, tonumber(cooldown['until_ms']) - redis_now)
            health['probation_until_ms'] = math.max(current_probation, now + remaining_ms + probation_ms)
            local health_encoded = cjson.encode(health)
            local cooldown_encoded = cjson.encode(cooldown)
            redis.call('SET', KEYS[2], health_encoded, 'EX', health_ttl)
            redis.call('SET', KEYS[1], cooldown_encoded, 'PX', remaining_ms)
            if model ~= '' then
                redis.call('HSET', KEYS[3], model_hash, model)
                redis.call('EXPIRE', KEYS[3], health_ttl)
            end
            return {cooldown_encoded, health_encoded}
        "#
        );
        let health_ttl_secs = 30 * 24 * 60 * 60;
        let mut manager = self.scheduler_manager();
        let result: Vec<String> = redis::cmd("EVAL")
            .arg(script)
            .arg(3)
            .arg(self.key(cooldown_key))
            .arg(self.key(health_key))
            .arg(self.key(scheduler_model_index_key(credential_id)))
            .arg(now)
            .arg(kind)
            .arg(reason)
            .arg(retry_after_ms)
            .arg(base_cooldown.as_millis().max(1) as i64)
            .arg(max_cooldown.as_millis().max(1) as i64)
            .arg(backoff_multiplier.max(1.0))
            .arg(jitter_factor.max(0.01))
            .arg(probation.as_millis() as i64)
            .arg(ewma_alpha.clamp(0.01, 1.0))
            .arg(health_ttl_secs)
            .arg(model.unwrap_or(""))
            .arg(model_hash.as_deref().unwrap_or(""))
            .arg(coalesce_window.as_millis().clamp(1, i64::MAX as u128) as i64)
            .query_async(&mut manager)
            .await?;
        let cooldown = serde_json::from_str(
            result
                .first()
                .ok_or_else(|| anyhow::anyhow!("Redis 未返回调度冷却结果"))?,
        )?;
        let health = serde_json::from_str(
            result
                .get(1)
                .ok_or_else(|| anyhow::anyhow!("Redis 未返回调度健康结果"))?,
        )?;
        Ok((cooldown, health))
    }

    pub async fn record_scheduler_success(
        &self,
        credential_id: u64,
        model: Option<&str>,
        latency: Option<StdDuration>,
        ewma_alpha: f64,
    ) -> anyhow::Result<SchedulerHealthState> {
        let model = model.map(str::trim).filter(|value| !value.is_empty());
        let model_hash = model.map(scheduler_model_hash);
        let health_key = match model_hash.as_deref() {
            Some(hash) => scheduler_model_health_key(credential_id, hash),
            None => scheduler_health_key(credential_id),
        };
        let script = r#"
            local alpha = tonumber(ARGV[1])
            local latency_ms = tonumber(ARGV[2])
            local ttl = tonumber(ARGV[3])
            local model = ARGV[4]
            local model_hash = ARGV[5]
            local health = {}
            local raw = redis.call('GET', KEYS[1])
            if raw then
                local ok, parsed = pcall(cjson.decode, raw)
                if ok and parsed then health = parsed end
            end
            local previous_error_rate = tonumber(health['recent_error_rate'] or '0')
            health['recent_error_rate'] = previous_error_rate * (1 - alpha)
            health['transient_failure_streak'] = math.max(0, tonumber(health['transient_failure_streak'] or '0') - 1)
            if latency_ms >= 0 then
                local previous_latency = tonumber(health['latency_ewma_ms'])
                if previous_latency then
                    health['latency_ewma_ms'] = previous_latency + alpha * (latency_ms - previous_latency)
                else
                    health['latency_ewma_ms'] = latency_ms
                end
            end
            local encoded = cjson.encode(health)
            redis.call('SET', KEYS[1], encoded, 'EX', ttl)
            if model ~= '' then
                redis.call('HSET', KEYS[2], model_hash, model)
                redis.call('EXPIRE', KEYS[2], ttl)
            end
            return encoded
        "#;
        let latency_ms = latency
            .map(|duration| duration.as_millis() as i64)
            .unwrap_or(-1);
        let mut manager = self.scheduler_manager();
        let encoded: String = redis::cmd("EVAL")
            .arg(script)
            .arg(2)
            .arg(self.key(health_key))
            .arg(self.key(scheduler_model_index_key(credential_id)))
            .arg(ewma_alpha.clamp(0.01, 1.0))
            .arg(latency_ms)
            .arg(30 * 24 * 60 * 60)
            .arg(model.unwrap_or(""))
            .arg(model_hash.as_deref().unwrap_or(""))
            .query_async(&mut manager)
            .await?;
        Ok(serde_json::from_str(&encoded)?)
    }

    pub async fn record_scheduler_selection(
        &self,
        credential_id: u64,
        rpm: u32,
        weight_units: u32,
    ) -> anyhow::Result<SchedulerHealthState> {
        let now = now_ms();
        let weight_units = weight_units.clamp(1, 64);
        let script = r#"
            local ttl = tonumber(ARGV[1])
            local now = tonumber(ARGV[2])
            local window_10s = tonumber(ARGV[3])
            local window_60s = tonumber(ARGV[4])
            local window_5m = tonumber(ARGV[5])
            local rpm = tonumber(ARGV[6])
            local weight_units = tonumber(ARGV[7])
            local health = {}
            local raw = redis.call('GET', KEYS[1])
            if raw then
                local ok, parsed = pcall(cjson.decode, raw)
                if ok and parsed then health = parsed end
            end
            redis.call('ZREMRANGEBYSCORE', KEYS[2], '-inf', now - window_5m)
            for i = 1, weight_units do
                local sequence = redis.call('INCR', KEYS[3])
                local member = tostring(now) .. '-' .. tostring(sequence)
                redis.call('ZADD', KEYS[2], now, member)
            end
            redis.call('EXPIRE', KEYS[2], ttl)
            health['selection_count'] = tonumber(health['selection_count'] or '0') + 1
            health['recent_selection_count_10s'] = redis.call('ZCOUNT', KEYS[2], now - window_10s, '+inf')
            health['recent_selection_count_60s'] = redis.call('ZCOUNT', KEYS[2], now - window_60s, '+inf')
            health['recent_selection_count_5m'] = redis.call('ZCOUNT', KEYS[2], now - window_5m, '+inf')
            if rpm > 0 and tonumber(health['recent_selection_count_60s']) >= rpm then
                local oldest = redis.call('ZRANGEBYSCORE', KEYS[2], now - window_60s, '+inf', 'WITHSCORES', 'LIMIT', 0, 1)
                local next_at = now + window_60s
                if oldest and oldest[2] then
                    next_at = tonumber(oldest[2]) + window_60s
                end
                if next_at > now then
                    redis.call('SET', KEYS[4], tostring(next_at), 'PX', math.max(1, next_at - now))
                else
                    redis.call('DEL', KEYS[4])
                end
            else
                redis.call('DEL', KEYS[4])
            end
            redis.call('SET', KEYS[1], cjson.encode(health), 'EX', ttl)
            return cjson.encode(health)
        "#;
        let mut manager = self.scheduler_manager();
        let encoded: String = redis::cmd("EVAL")
            .arg(script)
            .arg(4)
            .arg(self.key(scheduler_health_key(credential_id)))
            .arg(self.key(scheduler_selection_window_key(credential_id)))
            .arg(self.key("scheduler:selection:sequence"))
            .arg(self.key(scheduler_rate_limit_key(credential_id)))
            .arg(30 * 24 * 60 * 60)
            .arg(now)
            .arg(10_000)
            .arg(60_000)
            .arg(5 * 60_000)
            .arg(rpm)
            .arg(weight_units)
            .query_async(&mut manager)
            .await?;
        Ok(serde_json::from_str(&encoded)?)
    }

    pub async fn try_record_scheduler_selection(
        &self,
        credential_id: u64,
        rpm: u32,
        weight_units: u32,
    ) -> anyhow::Result<SchedulerSelectionReservation> {
        let now = now_ms();
        let weight_units = weight_units.clamp(1, 64);
        let script = r#"
            local ttl = tonumber(ARGV[1])
            local now = tonumber(ARGV[2])
            local window_10s = tonumber(ARGV[3])
            local window_60s = tonumber(ARGV[4])
            local window_5m = tonumber(ARGV[5])
            local rpm = tonumber(ARGV[6])
            local weight_units = tonumber(ARGV[7])
            local health = {}
            local raw = redis.call('GET', KEYS[1])
            if raw then
                local ok, parsed = pcall(cjson.decode, raw)
                if ok and parsed then health = parsed end
            end
            redis.call('ZREMRANGEBYSCORE', KEYS[2], '-inf', now - window_5m)
            local existing = tonumber(redis.call('GET', KEYS[4]) or '0')
            if existing > now then
                return cjson.encode({
                    status = 'rate_limited',
                    retryAfterMs = existing - now,
                    rateLimitAvailableAtMs = existing,
                })
            end
            local recent_60s = tonumber(redis.call('ZCOUNT', KEYS[2], now - window_60s, '+inf'))
            if rpm > 0 and recent_60s >= rpm then
                local oldest = redis.call('ZRANGEBYSCORE', KEYS[2], now - window_60s, '+inf', 'WITHSCORES', 'LIMIT', 0, 1)
                local next_at = now + window_60s
                if oldest and oldest[2] then
                    next_at = tonumber(oldest[2]) + window_60s
                end
                if next_at > now then
                    redis.call('SET', KEYS[4], tostring(next_at), 'PX', math.max(1, next_at - now))
                    return cjson.encode({
                        status = 'rate_limited',
                        retryAfterMs = next_at - now,
                        rateLimitAvailableAtMs = next_at,
                    })
                end
            end
            for i = 1, weight_units do
                local sequence = redis.call('INCR', KEYS[3])
                local member = tostring(now) .. '-' .. tostring(sequence)
                redis.call('ZADD', KEYS[2], now, member)
            end
            redis.call('EXPIRE', KEYS[2], ttl)
            health['selection_count'] = tonumber(health['selection_count'] or '0') + 1
            health['recent_selection_count_10s'] = redis.call('ZCOUNT', KEYS[2], now - window_10s, '+inf')
            health['recent_selection_count_60s'] = redis.call('ZCOUNT', KEYS[2], now - window_60s, '+inf')
            health['recent_selection_count_5m'] = redis.call('ZCOUNT', KEYS[2], now - window_5m, '+inf')
            local rate_limit_available_at_ms = nil
            if rpm > 0 and tonumber(health['recent_selection_count_60s']) >= rpm then
                local oldest = redis.call('ZRANGEBYSCORE', KEYS[2], now - window_60s, '+inf', 'WITHSCORES', 'LIMIT', 0, 1)
                local next_at = now + window_60s
                if oldest and oldest[2] then
                    next_at = tonumber(oldest[2]) + window_60s
                end
                if next_at > now then
                    redis.call('SET', KEYS[4], tostring(next_at), 'PX', math.max(1, next_at - now))
                    rate_limit_available_at_ms = next_at
                else
                    redis.call('DEL', KEYS[4])
                end
            else
                redis.call('DEL', KEYS[4])
            end
            redis.call('SET', KEYS[1], cjson.encode(health), 'EX', ttl)
            return cjson.encode({
                status = 'recorded',
                health = health,
                rateLimitAvailableAtMs = rate_limit_available_at_ms,
            })
        "#;
        let mut manager = self.scheduler_manager();
        let encoded: String = redis::cmd("EVAL")
            .arg(script)
            .arg(4)
            .arg(self.key(scheduler_health_key(credential_id)))
            .arg(self.key(scheduler_selection_window_key(credential_id)))
            .arg(self.key("scheduler:selection:sequence"))
            .arg(self.key(scheduler_rate_limit_key(credential_id)))
            .arg(30 * 24 * 60 * 60)
            .arg(now)
            .arg(10_000)
            .arg(60_000)
            .arg(5 * 60_000)
            .arg(rpm)
            .arg(weight_units)
            .query_async(&mut manager)
            .await?;
        let wire: SchedulerSelectionReservationWire = serde_json::from_str(&encoded)?;
        match wire.status.as_str() {
            "recorded" => Ok(SchedulerSelectionReservation::Recorded {
                health: wire.health.unwrap_or_default(),
                rate_limit_available_at_ms: wire.rate_limit_available_at_ms,
            }),
            "rate_limited" => {
                #[cfg(test)]
                self.scheduler_test_rate_limited_outcomes
                    .fetch_add(1, Ordering::AcqRel);
                Ok(SchedulerSelectionReservation::RateLimited {
                    retry_after_ms: wire.retry_after_ms.unwrap_or(1).max(1),
                    rate_limit_available_at_ms: wire
                        .rate_limit_available_at_ms
                        .unwrap_or(now + 1)
                        .max(now + 1),
                })
            }
            other => anyhow::bail!("unexpected scheduler selection reservation status: {other}"),
        }
    }

    pub async fn clear_scheduler_health(&self, credential_id: u64) -> anyhow::Result<()> {
        let mut manager = self.scheduler_manager();
        let index_key = scheduler_model_index_key(credential_id);
        let models: HashMap<String, String> = manager
            .hgetall(self.key(&index_key))
            .await
            .unwrap_or_default();
        let mut pipe = redis::pipe();
        pipe.atomic()
            .cmd("DEL")
            .arg(self.key(scheduler_health_key(credential_id)))
            .cmd("DEL")
            .arg(self.key(scheduler_selection_window_key(credential_id)))
            .cmd("DEL")
            .arg(self.key(&index_key));
        for hash in models.keys() {
            pipe.cmd("DEL")
                .arg(self.key(scheduler_model_health_key(credential_id, hash)))
                .cmd("DEL")
                .arg(self.key(scheduler_model_cooldown_key(credential_id, hash)));
        }
        let _: () = pipe.query_async(&mut manager).await?;
        Ok(())
    }

    #[cfg(test)]
    pub async fn bump_rate_limit_available_at(
        &self,
        credential_id: u64,
        interval: StdDuration,
    ) -> anyhow::Result<i64> {
        let interval_ms = interval.as_millis().max(1) as i64;
        let now = now_ms();
        let script = r#"
            local current = tonumber(redis.call('GET', KEYS[1]) or '0')
            local now = tonumber(ARGV[1])
            local interval = tonumber(ARGV[2])
            local next_at = math.max(current, now) + interval
            local ttl = math.max(1, math.ceil((next_at - now) / 1000))
            redis.call('SET', KEYS[1], tostring(next_at), 'EX', ttl)
            return next_at
        "#;
        let mut manager = self.scheduler_capacity_manager();
        let next_at: i64 = redis::cmd("EVAL")
            .arg(script)
            .arg(1)
            .arg(self.key(scheduler_rate_limit_key(credential_id)))
            .arg(now)
            .arg(interval_ms)
            .query_async(&mut manager)
            .await?;
        Ok(next_at)
    }

    #[allow(dead_code)]
    pub async fn get_rate_limit_available_at(
        &self,
        credential_id: u64,
    ) -> anyhow::Result<Option<i64>> {
        let key = scheduler_rate_limit_key(credential_id);
        let mut manager = self.scheduler_manager();
        let value: Option<String> = manager.get(self.key(&key)).await?;
        let Some(value) = value else {
            return Ok(None);
        };
        let until_ms = value.parse::<i64>()?;
        if until_ms <= now_ms() {
            let _: () = manager.del(self.key(&key)).await?;
            return Ok(None);
        }
        Ok(Some(until_ms))
    }

    pub async fn clear_rate_limit(&self, credential_id: u64) -> anyhow::Result<()> {
        self.del(scheduler_rate_limit_key(credential_id)).await
    }

    #[allow(dead_code)]
    pub async fn next_in_flight_lease_id(&self) -> anyhow::Result<u64> {
        let mut manager = self.scheduler_capacity_manager();
        let id: u64 = manager
            .incr(self.key("scheduler:inflight:lease_sequence"), 1u64)
            .await?;
        Ok(id)
    }

    #[allow(dead_code)]
    pub async fn acquire_in_flight_lease(
        &self,
        credential_id: u64,
        lease_id: u64,
        max_concurrent_requests: u32,
        max_age: Option<StdDuration>,
        kind: &str,
    ) -> anyhow::Result<Option<usize>> {
        self.acquire_dispatch_lease(
            credential_id,
            lease_id,
            max_concurrent_requests,
            0,
            1,
            max_age,
            kind,
        )
        .await
    }

    pub async fn acquire_dispatch_lease(
        &self,
        credential_id: u64,
        lease_id: u64,
        max_concurrent_requests: u32,
        global_max_concurrent_requests: u32,
        request_weight_units: u32,
        max_age: Option<StdDuration>,
        kind: &str,
    ) -> anyhow::Result<Option<usize>> {
        self.acquire_dispatch_lease_owned(
            credential_id,
            lease_id,
            max_concurrent_requests,
            global_max_concurrent_requests,
            request_weight_units,
            max_age,
            kind,
            None,
        )
        .await
    }

    /// Like [`Self::acquire_dispatch_lease`], and records `owner_instance_id` as the owner in
    /// the same script so a killed instance's leases can be found and released.
    #[allow(clippy::too_many_arguments)]
    pub async fn acquire_dispatch_lease_owned(
        &self,
        credential_id: u64,
        lease_id: u64,
        max_concurrent_requests: u32,
        global_max_concurrent_requests: u32,
        request_weight_units: u32,
        max_age: Option<StdDuration>,
        kind: &str,
        owner_instance_id: Option<&str>,
    ) -> anyhow::Result<Option<usize>> {
        Ok(
            match self
                .acquire_dispatch_lease_owned_outcome(
                    credential_id,
                    lease_id,
                    max_concurrent_requests,
                    global_max_concurrent_requests,
                    request_weight_units,
                    max_age,
                    kind,
                    owner_instance_id,
                )
                .await?
            {
                DispatchLeaseOutcome::Acquired(count) => Some(count),
                DispatchLeaseOutcome::CredentialFull
                | DispatchLeaseOutcome::Refused
                | DispatchLeaseOutcome::CoolingDown { .. } => None,
            },
        )
    }

    /// Like [`Self::acquire_dispatch_lease_owned`], telling a refusal because the credential is
    /// at its own limit apart from the other refusals (global limit, dispatch block, a lease that
    /// was already released). Only the first says anything about the credential's capacity.
    #[allow(clippy::too_many_arguments)]
    pub async fn acquire_dispatch_lease_owned_outcome(
        &self,
        credential_id: u64,
        lease_id: u64,
        max_concurrent_requests: u32,
        global_max_concurrent_requests: u32,
        request_weight_units: u32,
        max_age: Option<StdDuration>,
        kind: &str,
        owner_instance_id: Option<&str>,
    ) -> anyhow::Result<DispatchLeaseOutcome> {
        self.acquire_dispatch_lease_owned_outcome_with_cooldown_fence(
            credential_id,
            lease_id,
            max_concurrent_requests,
            global_max_concurrent_requests,
            request_weight_units,
            max_age,
            kind,
            owner_instance_id,
            None,
        )
        .await
    }

    /// Optional cooldown fence is used only after the new bounded cooldown wait.
    /// None preserves every existing caller's lease-admission semantics.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn acquire_dispatch_lease_owned_outcome_with_cooldown_fence(
        &self,
        credential_id: u64,
        lease_id: u64,
        max_concurrent_requests: u32,
        global_max_concurrent_requests: u32,
        request_weight_units: u32,
        max_age: Option<StdDuration>,
        kind: &str,
        owner_instance_id: Option<&str>,
        cooldown_model: Option<Option<&str>>,
    ) -> anyhow::Result<DispatchLeaseOutcome> {
        let fence_started_at = std::time::Instant::now();
        let request_weight_units = request_weight_units.clamp(1, 64);
        let max_age_ms = max_age.map(|age| age.as_millis() as i64).unwrap_or(0);
        let ttl_secs = max_age
            .map(|age| age.as_secs().saturating_mul(2).max(60) as i64)
            .unwrap_or(0);
        let script = scheduler_cooldown_script!(
            r#"
            local now = redis_now
            local max_age_ms = tonumber(ARGV[1])
            local max_count = tonumber(ARGV[2])
            local global_max_count = tonumber(ARGV[3])
            local lease_id = ARGV[4]
            local kind = ARGV[5]
            local ttl_secs = tonumber(ARGV[6])
            local request_weight = tonumber(ARGV[7])

            -- Read all protection keys before any cleanup/count/lease side effect.
            -- Malformed/missing-until data is unknown, never proof of expiry.
            if ARGV[9] == '1' then
                local function remaining(key)
                    local raw, state = read_cooldown(key)
                    if not raw then return 0 end
                    if not state then return 1000 end
                    -- Preserve huge/unknown protection in Redis; poll it briefly rather
                    -- than returning an unbounded duration across integer/Instant types.
                    local remaining_ms = state.until_ms - now
                    if remaining_ms > 3600000 then return 1000 end
                    if remaining_ms > 0 then return math.max(1, remaining_ms) end
                    return 0
                end
                local global_remaining = remaining(KEYS[15])
                local model_remaining = 0
                if ARGV[10] == '1' then model_remaining = remaining(KEYS[16]) end
                if global_remaining > 0 or model_remaining > 0 then
                    return {0, global_remaining, 2, model_remaining}
                end
            end

            if redis.call('EXISTS', KEYS[12]) == 1 then
                return {0, -2}
            end

            if redis.call('EXISTS', KEYS[13]) == 1
                or redis.call('SISMEMBER', KEYS[11], lease_id) == 1
            then
                return {0, -1}
            end

            if max_age_ms > 0 then
                local expired = redis.call('ZRANGEBYSCORE', KEYS[1], '-inf', now - max_age_ms)
                for _, member in ipairs(expired) do
                    local weight = tonumber(redis.call('HGET', KEYS[4], member) or '1')
                    redis.call('ZREM', KEYS[1], member)
                    local acquired_removed = redis.call('ZREM', KEYS[2], member)
                    redis.call('HDEL', KEYS[3], member)
                    redis.call('HDEL', KEYS[4], member)
                    if acquired_removed > 0 then
                        local next_count = redis.call('DECRBY', KEYS[5], weight)
                        if tonumber(next_count) < 0 then
                            redis.call('SET', KEYS[5], 0)
                        end
                    end
                end
                local global_expired = redis.call('ZRANGEBYSCORE', KEYS[6], '-inf', now - max_age_ms)
                for _, member in ipairs(global_expired) do
                    local weight = tonumber(redis.call('HGET', KEYS[9], member) or '1')
                    redis.call('ZREM', KEYS[6], member)
                    local acquired_removed = redis.call('ZREM', KEYS[7], member)
                    redis.call('HDEL', KEYS[8], member)
                    redis.call('HDEL', KEYS[9], member)
                    if acquired_removed > 0 then
                        local next_count = redis.call('DECRBY', KEYS[10], weight)
                        if tonumber(next_count) < 0 then
                            redis.call('SET', KEYS[10], 0)
                        end
                    end
                end
            end

            local count = tonumber(redis.call('GET', KEYS[5]))
            if not count then
                count = redis.call('ZCARD', KEYS[2])
                redis.call('SET', KEYS[5], count)
            end
            if count < 0 then count = 0 end
            local effective_weight = request_weight
            if max_count > 0 and effective_weight > max_count then
                effective_weight = max_count
            end

            local global_count = tonumber(redis.call('GET', KEYS[10]))
            if not global_count then
                global_count = redis.call('ZCARD', KEYS[7])
                redis.call('SET', KEYS[10], global_count)
            end
            if global_count < 0 then global_count = 0 end
            if global_max_count > 0 and effective_weight > global_max_count then
                effective_weight = global_max_count
            end

            if max_count > 0 and (count + effective_weight) > max_count then
                return {0, count, 1}
            end

            if global_max_count > 0 and (global_count + effective_weight) > global_max_count then
                return {0, global_count}
            end

            if redis.call('EXISTS', KEYS[12]) == 1 then
                return {0, -2}
            end

            if redis.call('EXISTS', KEYS[13]) == 1
                or redis.call('SISMEMBER', KEYS[11], lease_id) == 1
            then
                return {0, -1}
            end

            redis.call('ZADD', KEYS[1], now, lease_id)
            redis.call('ZADD', KEYS[2], now, lease_id)
            redis.call('HSET', KEYS[3], lease_id, kind)
            redis.call('HSET', KEYS[4], lease_id, effective_weight)
            redis.call('INCRBY', KEYS[5], effective_weight)
            redis.call('ZADD', KEYS[6], now, lease_id)
            redis.call('ZADD', KEYS[7], now, lease_id)
            redis.call('HSET', KEYS[8], lease_id, kind)
            redis.call('HSET', KEYS[9], lease_id, effective_weight)
            redis.call('INCRBY', KEYS[10], effective_weight)
            if ARGV[8] ~= '' then
                redis.call('ZADD', KEYS[14], tonumber(ARGV[8]), lease_id)
            end
            if ttl_secs > 0 then
                redis.call('EXPIRE', KEYS[1], ttl_secs)
                redis.call('EXPIRE', KEYS[2], ttl_secs)
                redis.call('EXPIRE', KEYS[3], ttl_secs)
                redis.call('EXPIRE', KEYS[4], ttl_secs)
                redis.call('EXPIRE', KEYS[5], ttl_secs)
                redis.call('EXPIRE', KEYS[6], ttl_secs)
                redis.call('EXPIRE', KEYS[7], ttl_secs)
                redis.call('EXPIRE', KEYS[8], ttl_secs)
                redis.call('EXPIRE', KEYS[9], ttl_secs)
                redis.call('EXPIRE', KEYS[10], ttl_secs)
            end
            return {1, count + effective_weight}
        "#
        );
        let keys = in_flight_keys(credential_id);
        let global_keys = global_in_flight_keys();
        let lease_id_arg = lease_id.to_string();
        let mut manager = self.scheduler_capacity_manager();
        let owner_key = self.key(scheduler_lease_owner_key(
            owner_instance_id.unwrap_or("none"),
        ));
        let mut result: Vec<i64> = redis::cmd("EVAL")
            .arg(script)
            .arg(16)
            .arg(self.key(&keys.last_seen))
            .arg(self.key(&keys.acquired))
            .arg(self.key(&keys.kind))
            .arg(self.key(&keys.weight))
            .arg(self.key(&keys.count))
            .arg(self.key(&global_keys.last_seen))
            .arg(self.key(&global_keys.acquired))
            .arg(self.key(&global_keys.kind))
            .arg(self.key(&global_keys.weight))
            .arg(self.key(&global_keys.count))
            .arg(self.key(&keys.released))
            .arg(self.key(scheduler_dispatch_block_key(credential_id)))
            .arg(self.key(in_flight_released_tombstone_key(
                credential_id,
                &lease_id_arg,
            )))
            .arg(&owner_key)
            .arg(self.key(scheduler_cooldown_key(credential_id)))
            .arg(self.key(scheduler_model_cooldown_key(
                credential_id,
                &scheduler_model_hash(cooldown_model.flatten().unwrap_or("")),
            )))
            .arg(max_age_ms)
            .arg(max_concurrent_requests)
            .arg(global_max_concurrent_requests)
            .arg(&lease_id_arg)
            .arg(kind)
            .arg(ttl_secs)
            .arg(request_weight_units)
            .arg(if owner_instance_id.is_some() {
                credential_id.to_string()
            } else {
                String::new()
            })
            .arg(if cooldown_model.is_some() { "1" } else { "0" })
            .arg(if cooldown_model.flatten().is_some() {
                "1"
            } else {
                "0"
            })
            .query_async(&mut manager)
            .await?;
        #[cfg(test)]
        if result.get(2).copied() == Some(2) {
            self.scheduler_test_cooldown_fence_outcomes
                .fetch_add(1, Ordering::AcqRel);
            tokio::time::sleep(StdDuration::from_millis(
                self.scheduler_test_fence_reply_delay_millis
                    .load(Ordering::Acquire),
            ))
            .await;
        }
        if result.get(2).copied() == Some(2) {
            let elapsed_ms =
                i64::try_from(fence_started_at.elapsed().as_millis().saturating_add(1))
                    .unwrap_or(i64::MAX);
            for index in [1, 3] {
                if let Some(remaining_ms) = result.get_mut(index) {
                    *remaining_ms = remaining_ms.saturating_add(elapsed_ms);
                }
            }
        }
        Ok(match result.first().copied().unwrap_or(0) {
            1 => {
                DispatchLeaseOutcome::Acquired(result.get(1).copied().unwrap_or(1).max(0) as usize)
            }
            _ if result.get(2).copied() == Some(2) => DispatchLeaseOutcome::CoolingDown {
                global_remaining_ms: result.get(1).copied().unwrap_or(1000).clamp(0, 3_600_000)
                    as u64,
                model_remaining_ms: result.get(3).copied().unwrap_or(0).clamp(0, 3_600_000) as u64,
            },
            _ if result.get(2).copied() == Some(1) => {
                #[cfg(test)]
                self.scheduler_test_credential_full_outcomes
                    .fetch_add(1, Ordering::AcqRel);
                DispatchLeaseOutcome::CredentialFull
            }
            _ => DispatchLeaseOutcome::Refused,
        })
    }

    /// External pool coordination uses atomic multi-key Lua scripts and is
    /// intentionally supported only on standalone Redis. Redis Cluster would
    /// require a shared hash tag and a cluster-aware client, neither of which
    /// is part of the current storage contract.
    pub async fn external_pool_redis_run_id(&self) -> anyhow::Result<String> {
        let mut manager = self.scheduler_capacity_manager();
        #[cfg(test)]
        self.external_pool_hot_path_round_trips
            .fetch_add(1, Ordering::Relaxed);
        let (server_info, cluster_info): (String, String) = redis::pipe()
            .cmd("INFO")
            .arg("server")
            .cmd("INFO")
            .arg("cluster")
            .query_async(&mut manager)
            .await?;
        let cluster_enabled = cluster_info.lines().any(|line| {
            line.trim_end_matches('\r')
                .split_once(':')
                .is_some_and(|(key, value)| key == "cluster_enabled" && value.trim() == "1")
        });
        if cluster_enabled {
            anyhow::bail!(
                "external pool coordination supports standalone Redis only; Redis Cluster is not supported"
            );
        }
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

    pub async fn external_pool_coordinator_guard_state_for_epoch(
        &self,
        expected_epoch: &str,
    ) -> anyhow::Result<ExternalPoolCoordinatorGuardState> {
        let script = r#"
            local stored = redis.pcall('GET', KEYS[1])
            if type(stored) == 'table' and stored.err then
                return {2, '', 0}
            end
            if not stored or stored ~= ARGV[1] then
                return {2, stored or '', 0}
            end
            local recovery_ttl = redis.call('PTTL', KEYS[2])
            if recovery_ttl > 0 then
                return {3, stored, recovery_ttl}
            end
            if recovery_ttl == -1 then
                return {2, stored, 0}
            end
            return {1, stored, 0}
        "#;
        let mut manager = self.scheduler_capacity_manager();
        #[cfg(test)]
        self.external_pool_hot_path_round_trips
            .fetch_add(1, Ordering::Relaxed);
        let values: Vec<redis::Value> = redis::cmd("EVAL")
            .arg(script)
            .arg(2)
            .arg(self.key(EXTERNAL_POOL_COORDINATOR_EPOCH_KEY))
            .arg(self.key(EXTERNAL_POOL_COORDINATOR_RECOVERY_KEY))
            .arg(expected_epoch)
            .query_async(&mut manager)
            .await?;
        decode_external_pool_coordinator_guard_state(&values)
    }

    pub async fn install_external_pool_coordinator_guard(
        &self,
        coordination_epoch: &str,
        recovery_grace: StdDuration,
    ) -> anyhow::Result<ExternalPoolCoordinatorGuardState> {
        let recovery_grace_ms = recovery_grace.as_millis().min(i64::MAX as u128) as i64;
        let script = r#"
            local redis_time = redis.call('TIME')
            local now = tonumber(redis_time[1]) * 1000 + math.floor(tonumber(redis_time[2]) / 1000)
            local recovery_grace_ms = tonumber(ARGV[2]) or 0
            redis.call('SET', KEYS[1], ARGV[1])
            if recovery_grace_ms > 0 then
                local recovery_until = now + recovery_grace_ms
                redis.call('SET', KEYS[2], recovery_until)
                redis.call('PEXPIREAT', KEYS[2], recovery_until)
                return {3, ARGV[1], recovery_grace_ms}
            end
            redis.call('DEL', KEYS[2])
            return {1, ARGV[1], 0}
        "#;
        let mut manager = self.scheduler_capacity_manager();
        #[cfg(test)]
        self.external_pool_hot_path_round_trips
            .fetch_add(1, Ordering::Relaxed);
        let values: Vec<redis::Value> = redis::cmd("EVAL")
            .arg(script)
            .arg(2)
            .arg(self.key(EXTERNAL_POOL_COORDINATOR_EPOCH_KEY))
            .arg(self.key(EXTERNAL_POOL_COORDINATOR_RECOVERY_KEY))
            .arg(coordination_epoch)
            .arg(recovery_grace_ms)
            .query_async(&mut manager)
            .await?;
        decode_external_pool_coordinator_guard_state(&values)
    }

    pub async fn acquire_external_pool_lease(
        &self,
        pool_id: u64,
        lease_id: &str,
        coordination_epoch: &str,
        max_concurrent_requests: u32,
        global_max_concurrent_requests: u32,
        max_age: Option<StdDuration>,
        cooldown_keys: &[String],
    ) -> anyhow::Result<ExternalPoolLeaseAcquireResult> {
        if cooldown_keys.is_empty() {
            anyhow::bail!("external pool lease acquire requires the pool cooldown key");
        }
        let max_age_ms = max_age.map(|age| age.as_millis() as i64).unwrap_or(0);
        let ttl_secs = max_age
            .map(|age| age.as_secs().saturating_mul(2).max(60) as i64)
            .unwrap_or(0);
        let script = r#"
            local redis_time = redis.call('TIME')
            local now = tonumber(redis_time[1]) * 1000 + math.floor(tonumber(redis_time[2]) / 1000)
            local max_age_ms = tonumber(ARGV[1])
            local max_count = tonumber(ARGV[2])
            local global_max_count = tonumber(ARGV[3])
            local ttl_secs = tonumber(ARGV[4])
            local lease_id = ARGV[5]
            local expected_epoch = ARGV[6]

            local stored_epoch = redis.pcall('GET', KEYS[1])
            if type(stored_epoch) == 'table' and stored_epoch.err then
                return {6, 0, 0, 0, ''}
            end
            if not stored_epoch or stored_epoch ~= expected_epoch then
                return {6, 0, 0, 0, stored_epoch or ''}
            end
            local recovery_ttl = redis.call('PTTL', KEYS[2])
            if recovery_ttl > 0 then
                return {7, recovery_ttl, 0, 0, stored_epoch}
            end
            if recovery_ttl == -1 then
                return {6, 0, 0, 0, stored_epoch}
            end

            if max_age_ms > 0 then
                local expired = redis.call('ZRANGEBYSCORE', KEYS[3], '-inf', now - max_age_ms)
                for _, member in ipairs(expired) do
                    redis.call('ZREM', KEYS[3], member)
                    redis.call('ZREM', KEYS[4], member)
                end
                local global_expired = redis.call('ZRANGEBYSCORE', KEYS[5], '-inf', now - max_age_ms)
                for _, member in ipairs(global_expired) do
                    redis.call('ZREM', KEYS[5], member)
                    redis.call('ZREM', KEYS[6], member)
                end
            end

            local count = redis.call('ZCARD', KEYS[3])
            local global_count = redis.call('ZCARD', KEYS[5])
            redis.call('ZREMRANGEBYSCORE', KEYS[7], '-inf', now)

            if redis.call('ZSCORE', KEYS[7], lease_id) then
                return {5, 0, count, global_count}
            end

            for index = 8, #KEYS do
                if redis.call('EXISTS', KEYS[index]) == 1 then
                    return {2, redis.call('PTTL', KEYS[index]), count, global_count, index - 7}
                end
            end

            if max_count > 0 and count >= max_count then
                return {3, 0, count, global_count}
            end

            if global_max_count > 0 and global_count >= global_max_count then
                return {4, 0, count, global_count}
            end

            redis.call('ZADD', KEYS[3], now, lease_id)
            redis.call('ZADD', KEYS[4], now, lease_id)
            redis.call('ZADD', KEYS[5], now, lease_id)
            redis.call('ZADD', KEYS[6], now, lease_id)
            if ttl_secs > 0 then
                redis.call('EXPIRE', KEYS[3], ttl_secs)
                redis.call('EXPIRE', KEYS[4], ttl_secs)
                redis.call('EXPIRE', KEYS[5], ttl_secs)
                redis.call('EXPIRE', KEYS[6], ttl_secs)
            end
            return {1, 0, count + 1, global_count + 1}
        "#;
        let keys = external_pool_in_flight_keys(pool_id);
        let global_keys = external_pool_global_in_flight_keys();
        let mut manager = self.scheduler_capacity_manager();
        #[cfg(test)]
        self.external_pool_hot_path_round_trips
            .fetch_add(1, Ordering::Relaxed);
        let mut command = redis::cmd("EVAL");
        command
            .arg(script)
            .arg(7usize.saturating_add(cooldown_keys.len()))
            .arg(self.key(EXTERNAL_POOL_COORDINATOR_EPOCH_KEY))
            .arg(self.key(EXTERNAL_POOL_COORDINATOR_RECOVERY_KEY))
            .arg(self.key(&keys.last_seen))
            .arg(self.key(&keys.acquired))
            .arg(self.key(&global_keys.last_seen))
            .arg(self.key(&global_keys.acquired))
            .arg(self.key(&keys.released));
        for key in cooldown_keys {
            command.arg(self.key(key));
        }
        let result: Vec<redis::Value> = command
            .arg(max_age_ms)
            .arg(max_concurrent_requests)
            .arg(global_max_concurrent_requests)
            .arg(ttl_secs)
            .arg(lease_id)
            .arg(coordination_epoch)
            .query_async(&mut manager)
            .await?;
        let status = redis_value_i64(&result, 0)?.unwrap_or_default();
        let pool_in_flight_requests = redis_value_i64(&result, 2)?
            .unwrap_or_default()
            .clamp(0, u32::MAX as i64) as u32;
        let global_in_flight_requests = redis_value_i64(&result, 3)?
            .unwrap_or_default()
            .clamp(0, u32::MAX as i64) as u32;
        match status {
            1 => Ok(ExternalPoolLeaseAcquireResult::Acquired {
                lease_id: lease_id.to_string(),
                pool_in_flight_requests,
                global_in_flight_requests,
            }),
            2 => {
                let remaining_ms = redis_value_i64(&result, 1)?.unwrap_or(-1);
                let remaining = (remaining_ms >= 0)
                    .then(|| StdDuration::from_millis(remaining_ms.max(1) as u64));
                if redis_value_i64(&result, 4)?.unwrap_or(1) == 1 {
                    Ok(ExternalPoolLeaseAcquireResult::PoolCooldown { remaining })
                } else {
                    Ok(ExternalPoolLeaseAcquireResult::ModelCooldown { remaining })
                }
            }
            3 => Ok(ExternalPoolLeaseAcquireResult::PoolCapacityFull {
                in_flight_requests: pool_in_flight_requests,
            }),
            4 => Ok(ExternalPoolLeaseAcquireResult::GlobalCapacityFull {
                in_flight_requests: global_in_flight_requests,
            }),
            5 => Ok(ExternalPoolLeaseAcquireResult::Released),
            6 => Ok(ExternalPoolLeaseAcquireResult::CoordinatorEpochMismatch {
                coordination_epoch: redis_value_string(&result, 4)?.unwrap_or_default(),
            }),
            7 => Ok(ExternalPoolLeaseAcquireResult::CoordinatorRecovering {
                coordination_epoch: redis_value_string(&result, 4)?.unwrap_or_default(),
                remaining: StdDuration::from_millis(
                    redis_value_i64(&result, 1)?.unwrap_or(1).max(1) as u64,
                ),
            }),
            _ => anyhow::bail!("Redis returned an invalid external pool lease acquire status"),
        }
    }

    #[cfg(test)]
    pub async fn release_in_flight_lease(
        &self,
        credential_id: u64,
        lease_id: u64,
    ) -> anyhow::Result<bool> {
        self.release_in_flight_lease_inner(credential_id, lease_id, false, None, None)
            .await
    }

    #[cfg(test)]
    pub async fn release_in_flight_lease_with_tombstone(
        &self,
        credential_id: u64,
        lease_id: u64,
    ) -> anyhow::Result<bool> {
        self.release_in_flight_lease_inner(credential_id, lease_id, true, None, None)
            .await
    }

    /// `owner_instance_id` is the instance that registered the lease; its ownership entry is
    /// removed in the same script.
    pub async fn release_in_flight_lease_and_publish_wakeup(
        &self,
        credential_id: u64,
        lease_id: u64,
        tombstone: bool,
        wakeup_payload: &str,
        owner_instance_id: Option<&str>,
    ) -> anyhow::Result<bool> {
        self.release_in_flight_lease_inner(
            credential_id,
            lease_id,
            tombstone,
            Some(wakeup_payload),
            owner_instance_id,
        )
        .await
    }

    async fn release_in_flight_lease_inner(
        &self,
        credential_id: u64,
        lease_id: u64,
        tombstone: bool,
        wakeup_payload: Option<&str>,
        owner_instance_id: Option<&str>,
    ) -> anyhow::Result<bool> {
        let keys = in_flight_keys(credential_id);
        let global_keys = global_in_flight_keys();
        let lease_id = lease_id.to_string();
        let mut manager = self.scheduler_capacity_manager();
        let script = r#"
            local lease_id = ARGV[1]
            local tombstone = tonumber(ARGV[2])
            local ttl_secs = tonumber(ARGV[3])

            if tombstone == 1 then
                redis.call('SET', KEYS[11], '1', 'EX', ttl_secs)
            end

            local local_weight = tonumber(redis.call('HGET', KEYS[4], lease_id) or '1')
            local global_weight = tonumber(redis.call('HGET', KEYS[9], lease_id) or '1')
            local removed = redis.call('ZREM', KEYS[1], lease_id)
            local local_acquired_removed = redis.call('ZREM', KEYS[2], lease_id)
            removed = removed + local_acquired_removed
            removed = removed + redis.call('HDEL', KEYS[3], lease_id)
            removed = removed + redis.call('HDEL', KEYS[4], lease_id)
            if local_acquired_removed > 0 then
                local next_count = redis.call('DECRBY', KEYS[5], local_weight)
                if tonumber(next_count) < 0 then
                    redis.call('SET', KEYS[5], 0)
                end
            end
            removed = removed + redis.call('ZREM', KEYS[6], lease_id)
            local global_acquired_removed = redis.call('ZREM', KEYS[7], lease_id)
            removed = removed + global_acquired_removed
            removed = removed + redis.call('HDEL', KEYS[8], lease_id)
            removed = removed + redis.call('HDEL', KEYS[9], lease_id)
            if global_acquired_removed > 0 then
                local next_global_count = redis.call('DECRBY', KEYS[10], global_weight)
                if tonumber(next_global_count) < 0 then
                    redis.call('SET', KEYS[10], 0)
                end
            end
            redis.call('ZREM', KEYS[13], lease_id)
            if removed > 0 and ARGV[4] ~= '' then
                redis.call('PUBLISH', KEYS[12], ARGV[4])
            end
            return removed
        "#;
        let owner_key = self.key(scheduler_lease_owner_key(
            owner_instance_id.unwrap_or("none"),
        ));
        let removed: i64 = redis::cmd("EVAL")
            .arg(script)
            .arg(13)
            .arg(self.key(&keys.last_seen))
            .arg(self.key(&keys.acquired))
            .arg(self.key(&keys.kind))
            .arg(self.key(&keys.weight))
            .arg(self.key(&keys.count))
            .arg(self.key(&global_keys.last_seen))
            .arg(self.key(&global_keys.acquired))
            .arg(self.key(&global_keys.kind))
            .arg(self.key(&global_keys.weight))
            .arg(self.key(&global_keys.count))
            .arg(self.key(in_flight_released_tombstone_key(credential_id, &lease_id)))
            .arg(self.dispatch_wakeup_channel())
            .arg(&owner_key)
            .arg(&lease_id)
            .arg(if tombstone { 1 } else { 0 })
            .arg(SCHEDULER_RELEASED_LEASE_TOMBSTONE_TTL_SECS)
            .arg(wakeup_payload.unwrap_or_default())
            .query_async(&mut manager)
            .await?;
        Ok(removed > 0)
    }

    #[cfg(test)]
    pub async fn release_external_pool_confirmed_lease(
        &self,
        pool_id: u64,
        lease_id: &str,
    ) -> anyhow::Result<bool> {
        let result = self
            .release_external_pool_leases_batch(&[ExternalPoolLeaseReleaseRequest {
                pool_id,
                lease_id: lease_id.to_string(),
                pending: false,
            }])
            .await?;
        Ok(result.first().is_some_and(|result| result.removed))
    }

    #[cfg(test)]
    pub async fn release_external_pool_pending_lease(
        &self,
        pool_id: u64,
        lease_id: &str,
    ) -> anyhow::Result<bool> {
        let result = self
            .release_external_pool_leases_batch(&[ExternalPoolLeaseReleaseRequest {
                pool_id,
                lease_id: lease_id.to_string(),
                pending: true,
            }])
            .await?;
        Ok(result.first().is_some_and(|result| result.removed))
    }

    pub async fn release_external_pool_leases_batch(
        &self,
        requests: &[ExternalPoolLeaseReleaseRequest],
    ) -> anyhow::Result<Vec<ExternalPoolLeaseReleaseResult>> {
        if requests.is_empty() {
            return Ok(Vec::new());
        }
        let script = r#"
            local request_count = tonumber(ARGV[1])
            local tombstone_ttl_ms = tonumber(ARGV[2])
            local redis_time = redis.call('TIME')
            local now = tonumber(redis_time[1]) * 1000 + math.floor(tonumber(redis_time[2]) / 1000)
            local tombstone_expires_at = now + tombstone_ttl_ms
            local result = {}

            local function command_failed(value)
                return type(value) == 'table' and value.err
            end

            for request_index = 1, request_count do
                local key_index = (request_index - 1) * 5
                local arg_index = 3 + (request_index - 1) * 2
                local pending = tonumber(ARGV[arg_index]) == 1
                local lease_id = ARGV[arg_index + 1]
                local completed = 1
                local removed = 0

                if pending then
                    local pruned = redis.pcall('ZREMRANGEBYSCORE', KEYS[key_index + 5], '-inf', now)
                    if command_failed(pruned) then
                        completed = 0
                    end
                    if completed == 1 then
                        local added = redis.pcall('ZADD', KEYS[key_index + 5], tombstone_expires_at, lease_id)
                        if command_failed(added) then
                            completed = 0
                        end
                    end
                    if completed == 1 then
                        local latest = redis.pcall('ZREVRANGE', KEYS[key_index + 5], 0, 0, 'WITHSCORES')
                        if command_failed(latest) then
                            completed = 0
                        elseif latest[2] then
                            local expiry = redis.pcall('PEXPIREAT', KEYS[key_index + 5], math.ceil(tonumber(latest[2])))
                            if command_failed(expiry) then
                                completed = 0
                            end
                        end
                    end
                end

                if completed == 1 then
                    for offset = 1, 4 do
                        local command_result = redis.pcall('ZREM', KEYS[key_index + offset], lease_id)
                        if command_failed(command_result) then
                            completed = 0
                        else
                            removed = removed + tonumber(command_result)
                        end
                    end
                end

                table.insert(result, completed)
                table.insert(result, removed)
            end

            return result
        "#;
        let global_keys = external_pool_global_in_flight_keys();
        let mut command = redis::cmd("EVAL");
        command.arg(script).arg(requests.len().saturating_mul(5));
        for request in requests {
            let keys = external_pool_in_flight_keys(request.pool_id);
            command
                .arg(self.key(&keys.last_seen))
                .arg(self.key(&keys.acquired))
                .arg(self.key(&global_keys.last_seen))
                .arg(self.key(&global_keys.acquired))
                .arg(self.key(&keys.released));
        }
        command
            .arg(requests.len())
            .arg(EXTERNAL_POOL_PENDING_LEASE_TOMBSTONE_TTL_MILLIS);
        for request in requests {
            command
                .arg(if request.pending { 1 } else { 0 })
                .arg(&request.lease_id);
        }
        let mut manager = self.scheduler_capacity_manager();
        let values: Vec<i64> = command.query_async(&mut manager).await?;
        if values.len() != requests.len().saturating_mul(2) {
            anyhow::bail!("Redis returned an incomplete external pool lease release batch");
        }
        Ok(values
            .chunks_exact(2)
            .map(|values| ExternalPoolLeaseReleaseResult {
                completed: values[0] == 1,
                removed: values[1] > 0,
            })
            .collect())
    }

    pub async fn touch_external_pool_lease(
        &self,
        pool_id: u64,
        lease_id: &str,
        ttl_secs: usize,
        coordination_epoch: &str,
    ) -> anyhow::Result<bool> {
        let keys = external_pool_in_flight_keys(pool_id);
        let global_keys = external_pool_global_in_flight_keys();
        let script = r#"
            local lease_id = ARGV[1]
            local expected_epoch = ARGV[3]
            local stored_epoch = redis.pcall('GET', KEYS[1])
            if type(stored_epoch) == 'table' and stored_epoch.err then
                return 0
            end
            if not stored_epoch or stored_epoch ~= expected_epoch then
                return 0
            end
            local recovery_ttl = redis.call('PTTL', KEYS[2])
            if recovery_ttl > 0 or recovery_ttl == -1 then
                return 0
            end
            local redis_time = redis.call('TIME')
            local now = tonumber(redis_time[1]) * 1000 + math.floor(tonumber(redis_time[2]) / 1000)
            local ttl_secs = tonumber(ARGV[2])

            if not redis.call('ZSCORE', KEYS[4], lease_id) then
                return 0
            end
            if not redis.call('ZSCORE', KEYS[6], lease_id) then
                return 0
            end

            redis.call('ZADD', KEYS[3], now, lease_id)
            redis.call('ZADD', KEYS[5], now, lease_id)
            if ttl_secs > 0 then
                redis.call('EXPIRE', KEYS[3], ttl_secs)
                redis.call('EXPIRE', KEYS[4], ttl_secs)
                redis.call('EXPIRE', KEYS[5], ttl_secs)
                redis.call('EXPIRE', KEYS[6], ttl_secs)
            end
            return 1
        "#;
        let mut manager = self.scheduler_capacity_manager();
        let touched: i64 = redis::cmd("EVAL")
            .arg(script)
            .arg(6)
            .arg(self.key(EXTERNAL_POOL_COORDINATOR_EPOCH_KEY))
            .arg(self.key(EXTERNAL_POOL_COORDINATOR_RECOVERY_KEY))
            .arg(self.key(&keys.last_seen))
            .arg(self.key(&keys.acquired))
            .arg(self.key(&global_keys.last_seen))
            .arg(self.key(&global_keys.acquired))
            .arg(lease_id)
            .arg(ttl_secs.max(1))
            .arg(coordination_epoch)
            .query_async(&mut manager)
            .await?;
        Ok(touched == 1)
    }

    #[cfg(test)]
    pub async fn external_pool_coordinator_snapshot(
        &self,
        pool_id: u64,
        max_age: Option<StdDuration>,
        cooldown_keys: &[String],
        coordination_epoch: &str,
    ) -> anyhow::Result<ExternalPoolCoordinatorSnapshot> {
        let mut snapshots = self
            .external_pool_coordinator_snapshots(
                &[ExternalPoolCoordinatorSnapshotRequest {
                    pool_id,
                    cooldown_keys: cooldown_keys.to_vec(),
                    transient_failure_key: format!("external_pool:{pool_id}:transient_failures"),
                    // 单池路径只用于测试与诊断；调度热路径统一走批量接口，
                    // 质量数据在那里读取。
                    quality_key: None,
                }],
                max_age,
                coordination_epoch,
            )
            .await?;
        snapshots
            .pop()
            .ok_or_else(|| anyhow::anyhow!("Redis returned no external pool coordinator snapshot"))
    }

    pub async fn external_pool_coordinator_snapshots(
        &self,
        requests: &[ExternalPoolCoordinatorSnapshotRequest],
        max_age: Option<StdDuration>,
        coordination_epoch: &str,
    ) -> anyhow::Result<Vec<ExternalPoolCoordinatorSnapshot>> {
        if requests.is_empty() {
            return Ok(Vec::new());
        }
        let max_age_ms = max_age.map(|age| age.as_millis() as i64).unwrap_or(0);
        let script = r#"
            local redis_time = redis.call('TIME')
            local now = tonumber(redis_time[1]) * 1000 + math.floor(tonumber(redis_time[2]) / 1000)
            local max_age_ms = tonumber(ARGV[1])
            local pool_count = tonumber(ARGV[2])
            local expected_epoch = ARGV[3 + pool_count]

            local stored_epoch = redis.pcall('GET', KEYS[1])
            if type(stored_epoch) == 'table' and stored_epoch.err then
                return {2, '', 0}
            end
            if not stored_epoch or stored_epoch ~= expected_epoch then
                return {2, stored_epoch or '', 0}
            end
            local recovery_ttl = redis.call('PTTL', KEYS[2])
            if recovery_ttl > 0 then
                return {3, stored_epoch, recovery_ttl}
            end
            if recovery_ttl == -1 then
                return {2, stored_epoch, 0}
            end
            if max_age_ms > 0 then
                local expired = redis.call('ZRANGEBYSCORE', KEYS[3], '-inf', now - max_age_ms)
                for _, member in ipairs(expired) do
                    redis.call('ZREM', KEYS[3], member)
                    redis.call('ZREM', KEYS[4], member)
                end
            end

            local global_count = redis.call('ZCARD', KEYS[3])
            local result = {1, stored_epoch, 0}
            local key_index = 5
            for pool_index = 1, pool_count do
                local cooldown_count = tonumber(ARGV[2 + pool_index])
                if max_age_ms > 0 then
                    local expired = redis.call('ZRANGEBYSCORE', KEYS[key_index], '-inf', now - max_age_ms)
                    for _, member in ipairs(expired) do
                        redis.call('ZREM', KEYS[key_index], member)
                        redis.call('ZREM', KEYS[key_index + 1], member)
                    end
                end
                table.insert(result, redis.call('ZCARD', KEYS[key_index]))
                table.insert(result, global_count)
                key_index = key_index + 2
                for _ = 1, cooldown_count do
                    local cooldown_value = redis.pcall('GET', KEYS[key_index])
                    if type(cooldown_value) == 'table' and cooldown_value.err then
                        table.insert(result, '__kiro_rs_invalid_redis_type__')
                    else
                        table.insert(result, cooldown_value or '')
                    end
                    table.insert(result, redis.call('PTTL', KEYS[key_index]))
                    key_index = key_index + 1
                end
                local transient_value = redis.pcall('GET', KEYS[key_index])
                if type(transient_value) == 'table' and transient_value.err then
                    table.insert(result, '__kiro_rs_invalid_redis_type__')
                else
                    table.insert(result, transient_value or '')
                end
                table.insert(result, redis.call('PTTL', KEYS[key_index]))
                key_index = key_index + 1
                -- 质量状态与并发/冷却在同一次往返中读取。
                -- 外部池选择运行态快照 TTL 只有 100ms，是真正的热路径，
                -- 不允许为质量数据新增第二次 Redis 往返。
                local quality_requested = tonumber(ARGV[3 + pool_count + pool_index])
                if quality_requested == 1 then
                    local quality_value = redis.pcall('GET', KEYS[key_index])
                    if type(quality_value) == 'table' and quality_value.err then
                        table.insert(result, '__kiro_rs_invalid_redis_type__')
                    else
                        table.insert(result, quality_value or '')
                    end
                    key_index = key_index + 1
                else
                    table.insert(result, '')
                end
            end
            return result
        "#;
        let global_keys = external_pool_global_in_flight_keys();
        let mut manager = self.scheduler_capacity_manager();
        let redis_key_count = requests.iter().fold(4usize, |count, request| {
            count.saturating_add(
                3usize
                    .saturating_add(request.cooldown_keys.len())
                    .saturating_add(usize::from(request.quality_key.is_some())),
            )
        });
        let mut command = redis::cmd("EVAL");
        command
            .arg(script)
            .arg(redis_key_count)
            .arg(self.key(EXTERNAL_POOL_COORDINATOR_EPOCH_KEY))
            .arg(self.key(EXTERNAL_POOL_COORDINATOR_RECOVERY_KEY))
            .arg(self.key(&global_keys.last_seen))
            .arg(self.key(&global_keys.acquired));
        for request in requests {
            let keys = external_pool_in_flight_keys(request.pool_id);
            command
                .arg(self.key(&keys.last_seen))
                .arg(self.key(&keys.acquired));
            for key in &request.cooldown_keys {
                command.arg(self.key(key));
            }
            command.arg(self.key(&request.transient_failure_key));
            if let Some(quality_key) = &request.quality_key {
                command.arg(self.key(quality_key));
            }
        }
        command.arg(max_age_ms).arg(requests.len());
        for request in requests {
            command.arg(request.cooldown_keys.len());
        }
        command.arg(coordination_epoch);
        for request in requests {
            command.arg(i64::from(request.quality_key.is_some()));
        }
        #[cfg(test)]
        self.external_pool_hot_path_round_trips
            .fetch_add(1, Ordering::Relaxed);
        let result: Vec<redis::Value> = command.query_async(&mut manager).await?;
        let guard_state = decode_external_pool_coordinator_guard_state(&result)?;
        match guard_state {
            ExternalPoolCoordinatorGuardState::Ready { .. } => {}
            state => {
                return Err(anyhow::Error::new(ExternalPoolCoordinatorGuardError {
                    state,
                }));
            }
        }
        // 每个池固定返回：pool_in_flight、global_in_flight、每个 cooldown 的
        // (value, ttl)、transient (value, ttl)，再加一个质量槽位。质量槽位
        // 无论是否请求都会占位（未请求时为空串），保证游标算术恒定。
        let expected_values = requests.iter().fold(3usize, |count, request| {
            count.saturating_add(
                5usize.saturating_add(request.cooldown_keys.len().saturating_mul(2)),
            )
        });
        if result.len() != expected_values {
            anyhow::bail!("Redis returned an incomplete external pool coordinator snapshot batch");
        }

        let mut cursor = 3usize;
        let mut snapshots = Vec::with_capacity(requests.len());
        for request in requests {
            let pool_in_flight_requests =
                redis::from_redis_value::<i64>(&result[cursor])?.max(0) as u32;
            cursor += 1;
            let global_in_flight_requests =
                redis::from_redis_value::<i64>(&result[cursor])?.max(0) as u32;
            cursor += 1;
            let mut cooldown_values = Vec::with_capacity(request.cooldown_keys.len());
            let mut cooldown_ttls = Vec::with_capacity(request.cooldown_keys.len());
            for _ in &request.cooldown_keys {
                let value = redis::from_redis_value::<String>(&result[cursor])?;
                cursor += 1;
                let ttl_ms = redis::from_redis_value::<i64>(&result[cursor])?;
                cursor += 1;
                cooldown_values.push((!value.is_empty()).then_some(value));
                cooldown_ttls
                    .push((ttl_ms >= 0).then(|| StdDuration::from_millis(ttl_ms.max(1) as u64)));
            }
            let transient_value = redis::from_redis_value::<String>(&result[cursor])?;
            cursor += 1;
            let transient_ttl_ms = redis::from_redis_value::<i64>(&result[cursor])?;
            cursor += 1;
            let transient_failure_streak = transient_value
                .parse::<u64>()
                .ok()
                .filter(|_| transient_ttl_ms >= 0)
                .unwrap_or_default()
                .min(u64::from(u32::MAX)) as u32;
            let transient_failure_ttl = (transient_ttl_ms >= 0)
                .then(|| StdDuration::from_millis(transient_ttl_ms.max(1) as u64));
            let quality_value = redis::from_redis_value::<String>(&result[cursor])?;
            cursor += 1;
            // 质量数据损坏或缺失时静默退化为 None（中性值），
            // 绝不能因为质量数据解析失败而让整个调度快照报错。
            let quality = (!quality_value.is_empty()
                && quality_value != INVALID_REDIS_TYPE_SENTINEL)
                .then(|| decode_external_pool_quality_state(&quality_value))
                .flatten();
            snapshots.push(ExternalPoolCoordinatorSnapshot {
                capacity: ExternalPoolCapacityState {
                    pool_in_flight_requests,
                    global_in_flight_requests,
                },
                cooldown_values,
                cooldown_ttls,
                transient_failure_streak,
                transient_failure_ttl,
                quality,
            });
        }
        Ok(snapshots)
    }

    /// 记录一次外部池请求的被动质量样本。
    ///
    /// `success` 为真时衰减失败率并更新延迟 EWMA；为假时抬升失败率。
    /// 读-改-写在 Lua 中完成，保证多实例并发下的原子性。
    ///
    /// 调用方必须保证只传入"上游质量相关"的样本：下游请求自身非法
    /// （请求体错误、schema 错误、超长）和客户端主动断开都不应计入。
    #[cfg(test)]
    pub async fn record_external_pool_quality_sample(
        &self,
        pool_id: u64,
        success: bool,
        ttft_ms: Option<u64>,
        latency_ms: Option<u64>,
        alpha: f64,
        ttl: StdDuration,
    ) -> anyhow::Result<ExternalPoolQualityState> {
        self.record_external_pool_quality_sample_with_window(
            pool_id,
            success,
            ttft_ms,
            latency_ms,
            ExternalPoolQualitySampleTuning {
                alpha,
                ttl,
                degrade_window: StdDuration::ZERO,
            },
        )
        .await
    }

    /// 记录质量样本，并维护独立的劣化判定窗口。
    ///
    /// 保留不带窗口参数的 `record_external_pool_quality_sample` 作为兼容入口，
    /// 让现有诊断/测试调用仍保持原有语义；调度主路径传入配置的窗口时长。
    pub async fn record_external_pool_quality_sample_with_window(
        &self,
        pool_id: u64,
        success: bool,
        ttft_ms: Option<u64>,
        latency_ms: Option<u64>,
        tuning: ExternalPoolQualitySampleTuning,
    ) -> anyhow::Result<ExternalPoolQualityState> {
        let ExternalPoolQualitySampleTuning {
            alpha,
            ttl,
            degrade_window,
        } = tuning;
        let script = r#"
            local raw = redis.pcall('GET', KEYS[1])
            if type(raw) == 'table' and raw.err then
                raw = nil
            end
            local state = {}
            if raw then
                local ok, decoded = pcall(cjson.decode, raw)
                if ok and type(decoded) == 'table' then
                    state = decoded
                end
            end
            local success = tonumber(ARGV[1])
            local ttft_ms = tonumber(ARGV[2])
            local latency_ms = tonumber(ARGV[3])
            local alpha = tonumber(ARGV[4])
            local ttl_ms = tonumber(ARGV[5])
            local degrade_window_ms = tonumber(ARGV[6]) or 0
            -- 采样发生在避让期内时，不得用较短的样本 TTL 抹掉
            -- `mark_external_pool_probation` 写入的避让/恢复状态。
            local existing_ttl_ms = redis.call('PTTL', KEYS[1])
            local redis_time = redis.call('TIME')
            local now_ms = tonumber(redis_time[1]) * 1000
                + math.floor(tonumber(redis_time[2]) / 1000)

            local error_rate = tonumber(state['recent_error_rate']) or 0.0
            local sample = 0.0
            if success == 0 then
                sample = 1.0
            end
            error_rate = error_rate + alpha * (sample - error_rate)
            if error_rate < 0 then error_rate = 0 end
            if error_rate > 1 then error_rate = 1 end
            state['recent_error_rate'] = error_rate

            -- 延迟只在成功样本上累计。失败请求的耗时通常是超时或立即拒绝，
            -- 把它混进延迟曲线会同时污染"快"和"慢"两个方向的判断。
            if success == 1 then
                if ttft_ms >= 0 then
                    local prev = tonumber(state['ttft_ewma_ms'])
                    if prev then
                        state['ttft_ewma_ms'] = prev + alpha * (ttft_ms - prev)
                    else
                        state['ttft_ewma_ms'] = ttft_ms
                    end
                end
                if latency_ms >= 0 then
                    local prev = tonumber(state['latency_ewma_ms'])
                    if prev then
                        state['latency_ewma_ms'] = prev + alpha * (latency_ms - prev)
                    else
                        state['latency_ewma_ms'] = latency_ms
                    end
                end
            end

            state['sample_count'] = (tonumber(state['sample_count']) or 0) + 1
            local window_sample_count = tonumber(state['degrade_window_sample_count']) or 0
            local window_failure_count = tonumber(state['degrade_window_failure_count']) or 0
            local window_started_at_ms = tonumber(state['degrade_window_started_at_ms'])
            -- 使用固定窗口而不是永久累加：持续有流量时也必须淘汰旧失败
            -- 证据，否则一次早期故障会在数小时后仍触发避让。
            if degrade_window_ms > 0 and window_started_at_ms
                and now_ms >= window_started_at_ms + degrade_window_ms then
                window_sample_count = 0
                window_failure_count = 0
                window_started_at_ms = now_ms
            elseif degrade_window_ms > 0 and not window_started_at_ms then
                window_started_at_ms = now_ms
            end
            window_sample_count = window_sample_count + 1
            if success == 0 then
                window_failure_count = window_failure_count + 1
            end
            state['degrade_window_sample_count'] = window_sample_count
            state['degrade_window_failure_count'] = window_failure_count
            state['degrade_window_started_at_ms'] = window_started_at_ms
            local write_ttl_ms = ttl_ms
            if existing_ttl_ms > write_ttl_ms then
                write_ttl_ms = existing_ttl_ms
            end
            redis.call('SET', KEYS[1], cjson.encode(state), 'PX', write_ttl_ms)
            return cjson.encode(state)
        "#;
        // Quality sampling is deliberately isolated from the scheduler capacity
        // connection. A burst of detached EWMA writes must not queue behind
        // lease/snapshot commands on the dispatch hot path.
        let mut manager = self.quality_sample_manager();
        let encoded: String = redis::cmd("EVAL")
            .arg(script)
            .arg(1)
            .arg(self.key(external_pool_quality_key(pool_id)))
            .arg(i64::from(success))
            .arg(ttft_ms.map(|value| value as i64).unwrap_or(-1))
            .arg(latency_ms.map(|value| value as i64).unwrap_or(-1))
            .arg(alpha.clamp(0.01, 1.0))
            .arg(ttl.as_millis().max(1) as i64)
            .arg(degrade_window.as_millis() as i64)
            .query_async(&mut manager)
            .await?;
        Ok(decode_external_pool_quality_state(&encoded).unwrap_or_default())
    }

    /// 写入外部池临时避让状态（降级），并记录避让层级用于指数退避。
    #[cfg(test)]
    pub async fn mark_external_pool_probation(
        &self,
        pool_id: u64,
        probation_until_ms: i64,
        probation_level: u32,
        ttl: StdDuration,
    ) -> anyhow::Result<()> {
        self.mark_external_pool_probation_with_reset(
            pool_id,
            probation_until_ms,
            probation_level,
            ttl,
            false,
        )
        .await
    }

    /// 写入外部池临时避让状态，并在已完成恢复爬坡时显式重置退避层级。
    pub async fn mark_external_pool_probation_with_reset(
        &self,
        pool_id: u64,
        probation_until_ms: i64,
        probation_level: u32,
        ttl: StdDuration,
        reset_level: bool,
    ) -> anyhow::Result<()> {
        let script = r#"
            local raw = redis.pcall('GET', KEYS[1])
            if type(raw) == 'table' and raw.err then
                raw = nil
            end
            local state = {}
            if raw then
                local ok, decoded = pcall(cjson.decode, raw)
                if ok and type(decoded) == 'table' then
                    state = decoded
                end
            end
            local until_ms = tonumber(ARGV[1])
            local level = tonumber(ARGV[2])
            local reset_level = tonumber(ARGV[4]) or 0
            local existing = tonumber(state['probation_until_ms']) or 0
            local existing_level = tonumber(state['probation_level']) or 0
            if until_ms > existing then
                state['probation_until_ms'] = until_ms
                state['probation_cleared_at_ms'] = until_ms
                if reset_level == 1 then
                    state['probation_level'] = level
                    existing_level = level
                end
            end
            if level > existing_level then
                state['probation_level'] = level
            end
            redis.call('SET', KEYS[1], cjson.encode(state), 'PX', tonumber(ARGV[3]))
            return 1
        "#;
        let mut manager = self.quality_sample_manager();
        let _: i64 = redis::cmd("EVAL")
            .arg(script)
            .arg(1)
            .arg(self.key(external_pool_quality_key(pool_id)))
            .arg(probation_until_ms)
            .arg(i64::from(probation_level))
            .arg(ttl.as_millis().max(1) as i64)
            .arg(i64::from(reset_level))
            .query_async(&mut manager)
            .await?;
        Ok(())
    }

    /// 清除外部池质量状态（管理端"清除冷却"时一并清理）。
    #[cfg(test)]
    pub async fn clear_external_pool_quality(&self, pool_id: u64) -> anyhow::Result<()> {
        let mut manager = self.quality_sample_manager();
        let _: i64 = redis::cmd("DEL")
            .arg(self.key(external_pool_quality_key(pool_id)))
            .query_async(&mut manager)
            .await?;
        Ok(())
    }

    #[cfg(test)]
    pub fn reset_external_pool_hot_path_round_trips(&self) {
        self.external_pool_hot_path_round_trips
            .store(0, Ordering::Relaxed);
    }

    #[cfg(test)]
    pub fn external_pool_hot_path_round_trips(&self) -> u64 {
        self.external_pool_hot_path_round_trips
            .load(Ordering::Relaxed)
    }

    #[cfg(test)]
    pub fn reset_usage_summary_write_round_trips(&self) {
        self.usage_summary_write_round_trips
            .store(0, Ordering::Relaxed);
    }

    #[cfg(test)]
    pub fn usage_summary_write_round_trips(&self) -> u64 {
        self.usage_summary_write_round_trips.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    pub async fn set_raw_string_for_test(
        &self,
        key: impl AsRef<str>,
        value: impl AsRef<str>,
    ) -> anyhow::Result<()> {
        let mut manager = self.manager.clone();
        let _: () = manager.set(self.key(key), value.as_ref()).await?;
        Ok(())
    }

    #[cfg(test)]
    pub fn reset_scheduler_state_round_trips(&self) {
        self.scheduler_state_round_trips.store(0, Ordering::Relaxed);
    }

    #[cfg(test)]
    pub fn scheduler_state_round_trips(&self) -> u64 {
        self.scheduler_state_round_trips.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    pub fn set_scheduler_state_delay_millis(&self, delay_millis: u64) {
        self.scheduler_state_delay_millis
            .store(delay_millis, Ordering::Release);
    }

    #[cfg(test)]
    pub fn set_scheduler_queue_test_delays(&self, admit_ms: u64, renew_ms: u64) {
        self.scheduler_queue_admit_delay_millis
            .store(admit_ms, Ordering::Release);
        self.scheduler_queue_renew_delay_millis
            .store(renew_ms, Ordering::Release);
    }

    #[cfg(test)]
    pub fn scheduler_test_credential_full_outcomes(&self) -> u64 {
        self.scheduler_test_credential_full_outcomes
            .load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub fn scheduler_test_rate_limited_outcomes(&self) -> u64 {
        self.scheduler_test_rate_limited_outcomes
            .load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub fn set_scheduler_test_fence_reply_delay(&self, ms: u64) {
        self.scheduler_test_fence_reply_delay_millis
            .store(ms, Ordering::Release);
    }

    #[cfg(test)]
    pub fn scheduler_test_cooldown_fence_outcomes(&self) -> u64 {
        self.scheduler_test_cooldown_fence_outcomes
            .load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub fn scheduler_queue_test_forces_renewal(&self) -> bool {
        self.scheduler_queue_renew_delay_millis
            .load(Ordering::Acquire)
            > 0
    }

    #[cfg(test)]
    pub async fn set_scheduler_release_wrongtype_for_test(
        &self,
        credential_id: u64,
        poisoned: bool,
    ) -> anyhow::Result<()> {
        let key = self.key(&in_flight_keys(credential_id).weight);
        let mut manager = self.scheduler_capacity_manager();
        if poisoned {
            redis::cmd("SET")
                .arg(key)
                .arg("wrongtype")
                .query_async::<()>(&mut manager)
                .await?;
        } else {
            redis::cmd("DEL")
                .arg(key)
                .query_async::<()>(&mut manager)
                .await?;
        }
        Ok(())
    }

    #[cfg(test)]
    pub async fn set_external_release_wrongtype_for_test(
        &self,
        pool_id: u64,
        poisoned: bool,
    ) -> anyhow::Result<()> {
        let key = self.key(&external_pool_in_flight_keys(pool_id).last_seen);
        let mut manager = self.scheduler_capacity_manager();
        if poisoned {
            redis::cmd("SET")
                .arg(key)
                .arg("wrongtype")
                .query_async::<()>(&mut manager)
                .await?;
        } else {
            redis::cmd("DEL")
                .arg(key)
                .query_async::<()>(&mut manager)
                .await?;
        }
        Ok(())
    }

    /// Registers this instance and refreshes its heartbeat. Leases owned by an instance whose
    /// heartbeat has expired are reclaimed by [`Self::reclaim_dead_instance_leases`].
    pub async fn heartbeat_scheduler_instance(
        &self,
        instance_id: &str,
        ttl: StdDuration,
    ) -> anyhow::Result<()> {
        let mut manager = self.scheduler_capacity_manager();
        let ttl_ms = ttl.as_millis().max(1000) as u64;
        let _: () = redis::pipe()
            .cmd("SET")
            .arg(self.key(scheduler_instance_alive_key(instance_id)))
            .arg(1)
            .arg("PX")
            .arg(ttl_ms)
            .ignore()
            .cmd("SADD")
            .arg(self.key(SCHEDULER_LEASE_INSTANCES_KEY))
            .arg(instance_id)
            .ignore()
            .query_async(&mut manager)
            .await?;
        Ok(())
    }

    /// Marks the leases of `instance_id` listed in `active_lease_ids` as active now, and forgets
    /// owner entries whose lease is gone. The caller lists the leases that still show activity,
    /// so a stuck request stops being refreshed and expires after the lease max age like on a
    /// dead instance; a dead instance's leases are reclaimed by its expired heartbeat instead.
    /// Returns the number of leases touched.
    pub async fn touch_instance_in_flight_leases(
        &self,
        instance_id: &str,
        active_lease_ids: &[u64],
    ) -> anyhow::Result<usize> {
        let script = r#"
            local redis_time = redis.call('TIME')
            local now = tonumber(redis_time[1]) * 1000 + math.floor(tonumber(redis_time[2]) / 1000)
            local owned = redis.call('ZRANGE', KEYS[1], 0, -1, 'WITHSCORES')
            local prefix = ARGV[1]
            local active = {}
            for index = 2, #ARGV do
                active[ARGV[index]] = true
            end
            local touched = 0
            for index = 1, #owned, 2 do
                local lease_id = owned[index]
                local credential_id = owned[index + 1]
                local acquired = prefix .. 'scheduler:inflight:' .. credential_id .. ':acquired'
                if not redis.call('ZSCORE', acquired, lease_id) then
                    redis.call('ZREM', KEYS[1], lease_id)
                elseif active[lease_id] then
                    redis.call('ZADD', prefix .. 'scheduler:inflight:' .. credential_id .. ':last_seen', now, lease_id)
                    redis.call('ZADD', KEYS[2], now, lease_id)
                    touched = touched + 1
                end
            end
            return touched
        "#;
        let mut manager = self.scheduler_capacity_manager();
        let mut command = redis::cmd("EVAL");
        command
            .arg(script)
            .arg(2)
            .arg(self.key(scheduler_lease_owner_key(instance_id)))
            .arg(self.key(&global_in_flight_keys().last_seen))
            .arg(self.key(""));
        for lease_id in active_lease_ids {
            command.arg(lease_id.to_string());
        }
        let touched: i64 = command.query_async(&mut manager).await?;
        Ok(touched.max(0) as usize)
    }

    /// Releases every lease registered by `instance_id` and forgets the instance. Used for
    /// instances whose heartbeat expired (killed, crashed) and for this instance on shutdown.
    /// Returns the number of leases released.
    pub async fn release_instance_in_flight_leases(
        &self,
        instance_id: &str,
    ) -> anyhow::Result<usize> {
        let owner_key = self.key(scheduler_lease_owner_key(instance_id));
        let mut manager = self.scheduler_capacity_manager();
        let owned: Vec<(String, f64)> = redis::cmd("ZRANGE")
            .arg(&owner_key)
            .arg(0)
            .arg(-1)
            .arg("WITHSCORES")
            .query_async(&mut manager)
            .await?;
        let mut released = 0usize;
        for (lease_id, credential_id) in owned {
            let Ok(lease_id) = lease_id.parse::<u64>() else {
                continue;
            };
            let credential_id = credential_id as u64;
            let wakeup = serde_json::json!({
                "kind": "dispatch_wakeup",
                "credentialId": credential_id,
                "leaseId": lease_id,
                "sourceInstanceId": format!("reclaim:{instance_id}"),
                "changedAt": Utc::now().to_rfc3339(),
            })
            .to_string();
            if self
                .release_in_flight_lease_and_publish_wakeup(
                    credential_id,
                    lease_id,
                    false,
                    &wakeup,
                    Some(instance_id),
                )
                .await?
            {
                released += 1;
            }
        }
        let _: () = redis::pipe()
            .cmd("DEL")
            .arg(&owner_key)
            .ignore()
            .cmd("SREM")
            .arg(self.key(SCHEDULER_LEASE_INSTANCES_KEY))
            .arg(instance_id)
            .ignore()
            .query_async(&mut manager)
            .await?;
        Ok(released)
    }

    /// Releases the leases of every registered instance whose heartbeat key is gone, except
    /// `self_instance_id`. Returns (dead instances, leases released).
    /// Returns (dead instances, leases released, other instances still alive).
    pub async fn reclaim_dead_instance_leases(
        &self,
        self_instance_id: &str,
    ) -> anyhow::Result<(usize, usize, usize)> {
        let mut manager = self.scheduler_capacity_manager();
        let instances: Vec<String> = redis::cmd("SMEMBERS")
            .arg(self.key(SCHEDULER_LEASE_INSTANCES_KEY))
            .query_async(&mut manager)
            .await?;
        let mut dead = 0usize;
        let mut released = 0usize;
        let mut alive_others = 0usize;
        for instance_id in instances {
            if instance_id == self_instance_id {
                continue;
            }
            let alive: bool = redis::cmd("EXISTS")
                .arg(self.key(scheduler_instance_alive_key(&instance_id)))
                .query_async(&mut manager)
                .await?;
            if alive {
                alive_others += 1;
                continue;
            }
            dead += 1;
            released += self.release_instance_in_flight_leases(&instance_id).await?;
        }
        Ok((dead, released, alive_others))
    }

    pub async fn touch_in_flight_lease(
        &self,
        credential_id: u64,
        lease_id: u64,
    ) -> anyhow::Result<()> {
        let keys = in_flight_keys(credential_id);
        let global_keys = global_in_flight_keys();
        let mut manager = self.scheduler_capacity_manager();
        let lease_id = lease_id.to_string();
        let script = r#"
            local redis_time = redis.call('TIME')
            local now = tonumber(redis_time[1]) * 1000 + math.floor(tonumber(redis_time[2]) / 1000)
            local lease_id = ARGV[1]

            if not redis.call('ZSCORE', KEYS[2], lease_id)
                or not redis.call('ZSCORE', KEYS[4], lease_id)
            then
                redis.call('ZREM', KEYS[1], lease_id)
                redis.call('ZREM', KEYS[3], lease_id)
                return 0
            end

            redis.call('ZADD', KEYS[1], now, lease_id)
            redis.call('ZADD', KEYS[3], now, lease_id)
            return 1
        "#;
        let _: i64 = redis::cmd("EVAL")
            .arg(script)
            .arg(4)
            .arg(self.key(&keys.last_seen))
            .arg(self.key(&keys.acquired))
            .arg(self.key(&global_keys.last_seen))
            .arg(self.key(&global_keys.acquired))
            .arg(&lease_id)
            .query_async(&mut manager)
            .await?;
        Ok(())
    }

    pub async fn set_in_flight_lease_kind(
        &self,
        credential_id: u64,
        lease_id: u64,
        kind: &str,
    ) -> anyhow::Result<()> {
        let keys = in_flight_keys(credential_id);
        let global_keys = global_in_flight_keys();
        let lease_id = lease_id.to_string();
        let mut manager = self.scheduler_capacity_manager();
        let script = r#"
            local redis_time = redis.call('TIME')
            local now = tonumber(redis_time[1]) * 1000 + math.floor(tonumber(redis_time[2]) / 1000)
            local lease_id = ARGV[1]
            local kind = ARGV[2]

            if not redis.call('ZSCORE', KEYS[2], lease_id)
                or not redis.call('ZSCORE', KEYS[5], lease_id)
            then
                redis.call('ZREM', KEYS[1], lease_id)
                redis.call('HDEL', KEYS[3], lease_id)
                redis.call('ZREM', KEYS[4], lease_id)
                redis.call('HDEL', KEYS[6], lease_id)
                return 0
            end

            redis.call('ZADD', KEYS[1], now, lease_id)
            redis.call('HSET', KEYS[3], lease_id, kind)
            redis.call('ZADD', KEYS[4], now, lease_id)
            redis.call('HSET', KEYS[6], lease_id, kind)
            return 1
        "#;
        let _: i64 = redis::cmd("EVAL")
            .arg(script)
            .arg(6)
            .arg(self.key(&keys.last_seen))
            .arg(self.key(&keys.acquired))
            .arg(self.key(&keys.kind))
            .arg(self.key(&global_keys.last_seen))
            .arg(self.key(&global_keys.acquired))
            .arg(self.key(&global_keys.kind))
            .arg(&lease_id)
            .arg(kind)
            .query_async(&mut manager)
            .await?;
        Ok(())
    }

    /// Removes leases whose last heartbeat is older than `max_age`. Credentials are swept
    /// [`SCHEDULER_STATE_BATCH_SIZE`] per call: one call per credential meant a hundred round trips
    /// on the scheduler capacity connection every few seconds with a hundred accounts, queueing
    /// in front of the requests' own lease calls whenever Redis slowed down.
    pub async fn cleanup_expired_in_flight_leases(
        &self,
        credential_ids: &[u64],
        max_age: StdDuration,
    ) -> anyhow::Result<usize> {
        let max_age_ms = max_age.as_millis() as i64;
        // KEYS[1..5]: global last_seen, acquired, kind, weight, count.
        // KEYS[6 + 5k .. 10 + 5k]: the same five keys of the k-th credential in the batch.
        let script = r#"
            local redis_time = redis.call('TIME')
            local now = tonumber(redis_time[1]) * 1000 + math.floor(tonumber(redis_time[2]) / 1000)
            local max_age_ms = tonumber(ARGV[1])
            local removed_total = 0
            local credential_count = (#KEYS - 5) / 5
            for k = 0, credential_count - 1 do
                local base = 6 + k * 5
                local expired = redis.call('ZRANGEBYSCORE', KEYS[base], '-inf', now - max_age_ms)
                for _, member in ipairs(expired) do
                    local local_weight = tonumber(redis.call('HGET', KEYS[base + 3], member) or '1')
                    local global_weight = tonumber(redis.call('HGET', KEYS[4], member) or '1')
                    redis.call('ZREM', KEYS[base], member)
                    local local_acquired_removed = redis.call('ZREM', KEYS[base + 1], member)
                    redis.call('HDEL', KEYS[base + 2], member)
                    redis.call('HDEL', KEYS[base + 3], member)
                    if local_acquired_removed > 0 then
                        local next_count = redis.call('DECRBY', KEYS[base + 4], local_weight)
                        if tonumber(next_count) < 0 then
                            redis.call('SET', KEYS[base + 4], 0)
                        end
                    end
                    redis.call('ZREM', KEYS[1], member)
                    local global_acquired_removed = redis.call('ZREM', KEYS[2], member)
                    redis.call('HDEL', KEYS[3], member)
                    redis.call('HDEL', KEYS[4], member)
                    if global_acquired_removed > 0 then
                        local next_global_count = redis.call('DECRBY', KEYS[5], global_weight)
                        if tonumber(next_global_count) < 0 then
                            redis.call('SET', KEYS[5], 0)
                        end
                    end
                end
                removed_total = removed_total + #expired
            end
            return removed_total
        "#;
        let mut manager = self.scheduler_capacity_manager();
        let mut cleaned = 0usize;
        let global_keys = global_in_flight_keys();
        for batch in credential_ids.chunks(SCHEDULER_STATE_BATCH_SIZE) {
            let mut command = redis::cmd("EVAL");
            command
                .arg(script)
                .arg(5 + batch.len() * 5)
                .arg(self.key(&global_keys.last_seen))
                .arg(self.key(&global_keys.acquired))
                .arg(self.key(&global_keys.kind))
                .arg(self.key(&global_keys.weight))
                .arg(self.key(&global_keys.count));
            for credential_id in batch {
                let keys = in_flight_keys(*credential_id);
                command
                    .arg(self.key(&keys.last_seen))
                    .arg(self.key(&keys.acquired))
                    .arg(self.key(&keys.kind))
                    .arg(self.key(&keys.weight))
                    .arg(self.key(&keys.count));
            }
            let removed: i64 = command.arg(max_age_ms).query_async(&mut manager).await?;
            cleaned += removed.max(0) as usize;
        }
        Ok(cleaned)
    }

    pub async fn clear_in_flight_leases(
        &self,
        credential_id: u64,
        min_idle: Option<StdDuration>,
    ) -> anyhow::Result<usize> {
        let keys = in_flight_keys(credential_id);
        let global_keys = global_in_flight_keys();
        let mut manager = self.scheduler_capacity_manager();
        if let Some(min_idle) = min_idle {
            let min_idle_ms = min_idle.as_millis() as i64;
            let script = r#"
                local redis_time = redis.call('TIME')
                local now = tonumber(redis_time[1]) * 1000 + math.floor(tonumber(redis_time[2]) / 1000)
                local expired = redis.call('ZRANGEBYSCORE', KEYS[1], '-inf', now - tonumber(ARGV[1]))
                for _, member in ipairs(expired) do
                    local local_weight = tonumber(redis.call('HGET', KEYS[4], member) or '1')
                    local global_weight = tonumber(redis.call('HGET', KEYS[9], member) or '1')
                    redis.call('ZREM', KEYS[1], member)
                    local local_acquired_removed = redis.call('ZREM', KEYS[2], member)
                    redis.call('HDEL', KEYS[3], member)
                    redis.call('HDEL', KEYS[4], member)
                    if local_acquired_removed > 0 then
                        local next_count = redis.call('DECRBY', KEYS[5], local_weight)
                        if tonumber(next_count) < 0 then
                            redis.call('SET', KEYS[5], 0)
                        end
                    end
                    redis.call('ZREM', KEYS[6], member)
                    local global_acquired_removed = redis.call('ZREM', KEYS[7], member)
                    redis.call('HDEL', KEYS[8], member)
                    redis.call('HDEL', KEYS[9], member)
                    if global_acquired_removed > 0 then
                        local next_global_count = redis.call('DECRBY', KEYS[10], global_weight)
                        if tonumber(next_global_count) < 0 then
                            redis.call('SET', KEYS[10], 0)
                        end
                    end
                end
                return #expired
            "#;
            let removed: i64 = redis::cmd("EVAL")
                .arg(script)
                .arg(10)
                .arg(self.key(&keys.last_seen))
                .arg(self.key(&keys.acquired))
                .arg(self.key(&keys.kind))
                .arg(self.key(&keys.weight))
                .arg(self.key(&keys.count))
                .arg(self.key(&global_keys.last_seen))
                .arg(self.key(&global_keys.acquired))
                .arg(self.key(&global_keys.kind))
                .arg(self.key(&global_keys.weight))
                .arg(self.key(&global_keys.count))
                .arg(min_idle_ms)
                .query_async(&mut manager)
                .await?;
            return Ok(removed.max(0) as usize);
        }

        let count: i64 = manager.zcard(self.key(&keys.last_seen)).await.unwrap_or(0);
        let script = r#"
            local leases = redis.call('ZRANGE', KEYS[1], 0, -1)
            for _, member in ipairs(leases) do
                local global_weight = tonumber(redis.call('HGET', KEYS[9], member) or '1')
                redis.call('ZREM', KEYS[6], member)
                local global_acquired_removed = redis.call('ZREM', KEYS[7], member)
                redis.call('HDEL', KEYS[8], member)
                redis.call('HDEL', KEYS[9], member)
                if global_acquired_removed > 0 then
                    local next_global_count = redis.call('DECRBY', KEYS[10], global_weight)
                    if tonumber(next_global_count) < 0 then
                        redis.call('SET', KEYS[10], 0)
                    end
                end
            end
            redis.call('DEL', KEYS[1], KEYS[2], KEYS[3], KEYS[4], KEYS[5])
            return #leases
        "#;
        let _: i64 = redis::cmd("EVAL")
            .arg(script)
            .arg(10)
            .arg(self.key(&keys.last_seen))
            .arg(self.key(&keys.acquired))
            .arg(self.key(&keys.kind))
            .arg(self.key(&keys.weight))
            .arg(self.key(&keys.count))
            .arg(self.key(&global_keys.last_seen))
            .arg(self.key(&global_keys.acquired))
            .arg(self.key(&global_keys.kind))
            .arg(self.key(&global_keys.weight))
            .arg(self.key(&global_keys.count))
            .query_async(&mut manager)
            .await?;
        Ok(count.max(0) as usize)
    }

    pub async fn scheduler_state_for_credentials(
        &self,
        credential_ids: &[u64],
    ) -> anyhow::Result<HashMap<u64, SchedulerCredentialState>> {
        let mut states = HashMap::with_capacity(credential_ids.len());
        if credential_ids.is_empty() {
            return Ok(states);
        }

        let query_now = now_ms();
        let mut manager = self.scheduler_manager();
        let mut values = Vec::with_capacity(credential_ids.len() * 11);
        let mut clock_offsets_ms = Vec::with_capacity(credential_ids.len());
        for batch in credential_ids.chunks(SCHEDULER_STATE_BATCH_SIZE) {
            let mut command = redis::cmd("EVAL");
            command
                .arg(SCHEDULER_STATE_BATCH_SCRIPT)
                .arg(batch.len() * 9);
            for credential_id in batch {
                let keys = in_flight_keys(*credential_id);
                command
                    .arg(self.key(scheduler_cooldown_key(*credential_id)))
                    .arg(self.key(scheduler_health_key(*credential_id)))
                    .arg(self.key(scheduler_rate_limit_key(*credential_id)))
                    .arg(self.key(&keys.last_seen))
                    .arg(self.key(&keys.acquired))
                    .arg(self.key(&keys.kind))
                    .arg(self.key(&keys.weight))
                    .arg(self.key(scheduler_selection_window_key(*credential_id)))
                    .arg(self.key(scheduler_model_index_key(*credential_id)));
            }
            command.arg(query_now);
            #[cfg(test)]
            {
                self.scheduler_state_round_trips
                    .fetch_add(1, Ordering::Relaxed);
                let delay_millis = self.scheduler_state_delay_millis.load(Ordering::Acquire);
                if delay_millis > 0 {
                    tokio::time::sleep(StdDuration::from_millis(delay_millis)).await;
                }
            }
            let mut batch_values: Vec<redis::Value> = command.query_async(&mut manager).await?;
            if batch_values.len() != batch.len() * 11 + 1 {
                anyhow::bail!(
                    "Redis 调度状态批量读取返回数量异常：期望 {}，实际 {}",
                    batch.len() * 11 + 1,
                    batch_values.len()
                );
            }
            let redis_now_ms: i64 =
                redis::from_redis_value(&batch_values.pop().expect("length checked above"))?;
            // Lua 已将冷却截止时间统一到租约使用的 Redis 时钟，快照消费者使用本地时钟。
            let batch_clock_offset_ms = now_ms() - redis_now_ms;
            clock_offsets_ms.extend(std::iter::repeat_n(batch_clock_offset_ms, batch.len()));
            values.extend(batch_values);
            tokio::task::yield_now().await;
        }
        let now = now_ms();
        let mut indexed_models = Vec::new();
        for (index, credential_id) in credential_ids.iter().enumerate() {
            let clock_offset_ms = clock_offsets_ms[index];
            let base = index * 11;
            let cooldown_raw: Option<String> = redis::from_redis_value(&values[base])?;
            let health_raw: Option<String> = redis::from_redis_value(&values[base + 1])?;
            let rate_raw: Option<String> = redis::from_redis_value(&values[base + 2])?;
            let last_seen: Vec<(String, f64)> = redis::from_redis_value(&values[base + 3])?;
            let acquired: Vec<(String, f64)> = redis::from_redis_value(&values[base + 4])?;
            let kinds: HashMap<String, String> = redis::from_redis_value(&values[base + 5])?;
            let weights: HashMap<String, String> = redis::from_redis_value(&values[base + 6])?;
            let recent_10s: i64 = redis::from_redis_value(&values[base + 7])?;
            let recent_60s: i64 = redis::from_redis_value(&values[base + 8])?;
            let recent_5m: i64 = redis::from_redis_value(&values[base + 9])?;
            let model_index: HashMap<String, String> = redis::from_redis_value(&values[base + 10])?;
            for (hash, model) in model_index {
                if !hash.is_empty() && !model.trim().is_empty() {
                    indexed_models.push((*credential_id, hash, model, clock_offset_ms));
                }
            }

            // 这些键都带 TTL。根据旧快照执行 DEL 会误删另一实例刚续期的保护。
            let cooldown = cooldown_raw.as_deref().and_then(|raw| {
                SchedulerCooldownState::from_redis_snapshot(raw, clock_offset_ms, now)
            });
            let rate_limit_available_at_ms = rate_raw
                .as_deref()
                .and_then(|raw| raw.parse::<i64>().ok())
                .filter(|until_ms| *until_ms > now);
            let mut health = health_raw
                .as_deref()
                .and_then(|raw| serde_json::from_str::<SchedulerHealthState>(raw).ok())
                .unwrap_or_default();
            health.recent_selection_count_10s = recent_10s.max(0).min(u32::MAX as i64) as u32;
            health.recent_selection_count_60s = recent_60s.max(0).min(u32::MAX as i64) as u32;
            health.recent_selection_count_5m = recent_5m.max(0).min(u32::MAX as i64) as u32;
            let acquired_map: HashMap<String, i64> = acquired
                .into_iter()
                .map(|(member, score)| (member, score as i64 + clock_offset_ms))
                .collect();
            let in_flight_leases = last_seen
                .into_iter()
                .filter_map(|(member, last_seen_score)| {
                    let id = member.parse::<u64>().ok()?;
                    let acquired_at_ms = acquired_map.get(&member).copied()?;
                    Some(SchedulerInFlightLease {
                        id,
                        acquired_at_ms,
                        last_seen_at_ms: last_seen_score as i64 + clock_offset_ms,
                        kind: kinds
                            .get(&member)
                            .cloned()
                            .unwrap_or_else(|| "api".to_string()),
                        weight_units: weights
                            .get(&member)
                            .and_then(|value| value.parse::<u32>().ok())
                            .unwrap_or(1)
                            .clamp(1, 64),
                    })
                })
                .collect();
            states.insert(
                *credential_id,
                SchedulerCredentialState {
                    cooldown,
                    health,
                    model_states: Vec::new(),
                    rate_limit_available_at_ms,
                    in_flight_leases,
                },
            );
        }
        if !indexed_models.is_empty() {
            let mut model_pipe = redis::pipe();
            for batch in indexed_models.chunks(SCHEDULER_STATE_BATCH_SIZE) {
                model_pipe
                    .cmd("EVAL")
                    .arg(SCHEDULER_MODEL_STATE_BATCH_SCRIPT)
                    .arg(batch.len() * 2);
                for (credential_id, hash, _, _) in batch {
                    model_pipe
                        .arg(self.key(scheduler_model_cooldown_key(*credential_id, hash)))
                        .arg(self.key(scheduler_model_health_key(*credential_id, hash)));
                }
            }
            let model_batches: Vec<Vec<redis::Value>> =
                model_pipe.query_async(&mut manager).await?;
            let mut model_values = model_batches.into_iter().flatten();
            let now = now_ms();
            for (credential_id, _, model, clock_offset_ms) in indexed_models {
                let (Some(cooldown_raw), Some(health_raw)) =
                    (model_values.next(), model_values.next())
                else {
                    anyhow::bail!("Redis 模型调度状态批量读取返回数量异常");
                };
                let cooldown_raw: Option<String> = redis::from_redis_value(&cooldown_raw)?;
                let health_raw: Option<String> = redis::from_redis_value(&health_raw)?;
                let mut cooldown = cooldown_raw.as_deref().and_then(|raw| {
                    SchedulerCooldownState::from_redis_snapshot(raw, clock_offset_ms, now)
                });
                if let Some(state) = &mut cooldown {
                    state.model.get_or_insert_with(|| model.clone());
                }
                let health = health_raw
                    .as_deref()
                    .and_then(|raw| serde_json::from_str::<SchedulerHealthState>(raw).ok())
                    .unwrap_or_default();
                if let Some(state) = states.get_mut(&credential_id) {
                    state.model_states.push(SchedulerModelState {
                        model,
                        cooldown,
                        health,
                    });
                }
            }
        }
        Ok(states)
    }

    #[allow(dead_code)]
    pub async fn global_capacity_state(&self) -> anyhow::Result<SchedulerGlobalCapacityState> {
        let keys = global_in_flight_keys();
        let mut manager = self.scheduler_capacity_manager();
        let (weighted_in_flight, zcard_in_flight, queued): (Option<i64>, i64, i64) = redis::pipe()
            .cmd("GET")
            .arg(self.key(&keys.count))
            .cmd("ZCARD")
            .arg(self.key(&keys.acquired))
            .cmd("EVAL")
            .arg(DISPATCH_QUEUE_PRUNE_AND_COUNT_SCRIPT)
            .arg(1)
            .arg(self.key(scheduler_global_queue_key()))
            .query_async(&mut manager)
            .await?;
        let in_flight = weighted_in_flight.unwrap_or(zcard_in_flight);
        Ok(SchedulerGlobalCapacityState {
            in_flight_requests: in_flight.max(0) as u32,
            queued_requests: queued.max(0) as u32,
        })
    }

    pub async fn try_enter_dispatch_queue(
        &self,
        lease_id: &str,
        max_queued: u32,
        ttl_secs: u64,
    ) -> anyhow::Result<bool> {
        #[cfg(test)]
        tokio::time::sleep(StdDuration::from_millis(
            self.scheduler_queue_admit_delay_millis
                .load(Ordering::Acquire),
        ))
        .await;
        let mut manager = self.scheduler_capacity_manager();
        let admitted: i64 = redis::cmd("EVAL")
            .arg(DISPATCH_QUEUE_ADMIT_SCRIPT)
            .arg(1)
            .arg(self.key(scheduler_global_queue_key()))
            .arg(max_queued)
            .arg(ttl_secs.max(60))
            .arg(lease_id)
            .query_async(&mut manager)
            .await?;
        Ok(admitted == 1)
    }

    pub async fn leave_dispatch_queue(&self, lease_id: &str) -> anyhow::Result<bool> {
        let mut manager = self.scheduler_capacity_manager();
        let removed: i64 = redis::cmd("EVAL")
            .arg(DISPATCH_QUEUE_RELEASE_SCRIPT)
            .arg(1)
            .arg(self.key(scheduler_global_queue_key()))
            .arg(lease_id)
            .query_async(&mut manager)
            .await?;
        Ok(removed > 0)
    }

    pub async fn renew_dispatch_queue(
        &self,
        lease_id: &str,
        ttl_secs: u64,
    ) -> anyhow::Result<bool> {
        #[cfg(test)]
        tokio::time::sleep(StdDuration::from_millis(
            self.scheduler_queue_renew_delay_millis
                .load(Ordering::Acquire),
        ))
        .await;
        let mut manager = self.scheduler_capacity_manager();
        let renewed: i64 = redis::cmd("EVAL")
            .arg(DISPATCH_QUEUE_RENEW_SCRIPT)
            .arg(1)
            .arg(self.key(scheduler_global_queue_key()))
            .arg(ttl_secs.max(60))
            .arg(lease_id)
            .query_async(&mut manager)
            .await?;
        Ok(renewed == 1)
    }

    #[cfg(test)]
    pub async fn dispatch_queue_lease_deadlines_ms(&self) -> anyhow::Result<Vec<(String, f64)>> {
        let mut manager = self.scheduler_capacity_manager();
        redis::cmd("ZRANGE")
            .arg(self.key(scheduler_global_queue_key()))
            .arg(0)
            .arg(-1)
            .arg("WITHSCORES")
            .query_async(&mut manager)
            .await
            .map_err(Into::into)
    }

    #[cfg(test)]
    pub async fn server_time_ms(&self) -> anyhow::Result<u64> {
        let mut manager = self.scheduler_capacity_manager();
        let (seconds, micros): (u64, u64) = redis::cmd("TIME").query_async(&mut manager).await?;
        Ok(seconds.saturating_mul(1_000).saturating_add(micros / 1_000))
    }

    pub async fn try_enter_external_pool_dispatch_queue(
        &self,
        lease_id: &str,
        max_queued: u32,
        ttl_secs: u64,
    ) -> anyhow::Result<bool> {
        let mut manager = self.scheduler_capacity_manager();
        let admitted: i64 = redis::cmd("EVAL")
            .arg(DISPATCH_QUEUE_ADMIT_SCRIPT)
            .arg(1)
            .arg(self.key(external_pool_global_queue_key()))
            .arg(max_queued)
            .arg(ttl_secs.max(60))
            .arg(lease_id)
            .query_async(&mut manager)
            .await?;
        Ok(admitted == 1)
    }

    pub async fn renew_external_pool_dispatch_queue(
        &self,
        lease_id: &str,
        ttl_secs: u64,
    ) -> anyhow::Result<bool> {
        let mut manager = self.scheduler_capacity_manager();
        let renewed: i64 = redis::cmd("EVAL")
            .arg(DISPATCH_QUEUE_RENEW_SCRIPT)
            .arg(1)
            .arg(self.key(external_pool_global_queue_key()))
            .arg(ttl_secs.max(60))
            .arg(lease_id)
            .query_async(&mut manager)
            .await?;
        Ok(renewed == 1)
    }

    pub async fn leave_external_pool_dispatch_queue(&self, lease_id: &str) -> anyhow::Result<bool> {
        let mut manager = self.scheduler_capacity_manager();
        let removed: i64 = redis::cmd("EVAL")
            .arg(DISPATCH_QUEUE_RELEASE_SCRIPT)
            .arg(1)
            .arg(self.key(external_pool_global_queue_key()))
            .arg(lease_id)
            .query_async(&mut manager)
            .await?;
        Ok(removed > 0)
    }

    #[cfg(test)]
    pub async fn external_pool_dispatch_queue_size(&self) -> anyhow::Result<u32> {
        let mut manager = self.scheduler_capacity_manager();
        let count: i64 = redis::cmd("EVAL")
            .arg(DISPATCH_QUEUE_PRUNE_AND_COUNT_SCRIPT)
            .arg(1)
            .arg(self.key(external_pool_global_queue_key()))
            .query_async(&mut manager)
            .await?;
        Ok(count.max(0) as u32)
    }

    #[cfg(test)]
    pub async fn acquire_refresh_lock(
        &self,
        credential_id: u64,
        ttl_secs: usize,
    ) -> anyhow::Result<Option<String>> {
        let token = uuid::Uuid::new_v4().to_string();
        let acquired = self
            .set_nx_ex(scheduler_refresh_lock_key(credential_id), &token, ttl_secs)
            .await?;
        Ok(acquired.then_some(token))
    }

    #[cfg(test)]
    pub async fn release_refresh_lock(
        &self,
        credential_id: u64,
        token: &str,
    ) -> anyhow::Result<bool> {
        self.release_lock(scheduler_refresh_lock_key(credential_id), token)
            .await
    }

    #[cfg(test)]
    pub(crate) async fn begin_token_refresh(
        &self,
        credential_id: u64,
        identity: [u8; 32],
        caller_can_claim_health: bool,
    ) -> anyhow::Result<RedisRefreshBegin> {
        self.begin_token_refresh_after_observed_generation(
            credential_id,
            identity,
            caller_can_claim_health,
            None,
        )
        .await
    }

    #[cfg(test)]
    pub(crate) async fn begin_token_refresh_after_observed_generation(
        &self,
        credential_id: u64,
        identity: [u8; 32],
        caller_can_claim_health: bool,
        observed_generation: Option<u64>,
    ) -> anyhow::Result<RedisRefreshBegin> {
        self.begin_token_refresh_after_observed_generation_with_force(
            credential_id,
            identity,
            caller_can_claim_health,
            observed_generation,
            false,
        )
        .await
    }

    pub(crate) async fn begin_token_refresh_after_observed_generation_with_force(
        &self,
        credential_id: u64,
        identity: [u8; 32],
        caller_can_claim_health: bool,
        observed_generation: Option<u64>,
        force: bool,
    ) -> anyhow::Result<RedisRefreshBegin> {
        let owner = uuid::Uuid::new_v4().to_string();
        let health_claim_token = uuid::Uuid::new_v4().to_string();
        let mut manager = self.scheduler_capacity_manager();
        let values: Vec<String> = redis::cmd("EVAL")
            .arg(TOKEN_REFRESH_BEGIN_SCRIPT)
            .arg(2)
            .arg(self.key(scheduler_refresh_lock_key(credential_id)))
            .arg(self.key(scheduler_refresh_outcome_key(credential_id)))
            .arg(&owner)
            .arg(refresh_identity_hex(&identity))
            .arg(TOKEN_REFRESH_LOCK_TTL_MS)
            .arg(if caller_can_claim_health { 1 } else { 0 })
            .arg(&health_claim_token)
            .arg(TOKEN_REFRESH_HEALTH_CLAIM_TTL_MS)
            .arg(TOKEN_REFRESH_POLL_AFTER_MS)
            .arg(TOKEN_REFRESH_NEGATIVE_STREAK_RESET_MS)
            .arg(observed_generation.unwrap_or_default())
            .arg(if force { 1 } else { 0 })
            .query_async(&mut manager)
            .await?;
        decode_refresh_begin(
            &values,
            credential_id,
            identity,
            &owner,
            &health_claim_token,
        )
    }

    pub(crate) async fn complete_token_refresh_failure(
        &self,
        lease: &RedisRefreshLease,
        failure: &RedisRefreshFailure,
        leader_can_claim_health: bool,
    ) -> anyhow::Result<Option<RedisRefreshFailureCommit>> {
        let (consecutive_failures, delay) = refresh_failure_delay(lease, failure.retry_after);
        let delay_ms = delay.as_millis().min(u128::from(u64::MAX)) as u64;
        let outcome_ttl_ms = delay_ms
            .saturating_add(TOKEN_REFRESH_FAILURE_RETENTION_MS)
            .min(TOKEN_REFRESH_OUTCOME_MAX_TTL_MS)
            .max(1);
        let health_claim_token = uuid::Uuid::new_v4().to_string();
        let failure_fence_token = uuid::Uuid::new_v4().to_string();
        let retry_after_ms = failure
            .retry_after
            .map(|duration| {
                duration
                    .as_millis()
                    .min(u128::from(TOKEN_REFRESH_NEGATIVE_RETRY_AFTER_MAX_MS))
                    as u64
            })
            .map(|value| value.to_string())
            .unwrap_or_default();
        let status = failure
            .status
            .map(|value| value.to_string())
            .unwrap_or_default();
        let mut manager = self.scheduler_capacity_manager();
        let values: Vec<String> = redis::cmd("EVAL")
            .arg(TOKEN_REFRESH_COMPLETE_FAILURE_SCRIPT)
            .arg(2)
            .arg(self.key(scheduler_refresh_lock_key(lease.credential_id)))
            .arg(self.key(scheduler_refresh_outcome_key(lease.credential_id)))
            .arg(&lease.owner)
            .arg(lease.generation)
            .arg(refresh_identity_hex(&lease.identity))
            .arg(failure.stage.as_str())
            .arg(failure.kind.as_str())
            .arg(status)
            .arg(retry_after_ms)
            .arg(if failure.send_committed { 1 } else { 0 })
            .arg(if failure.health_action_required { 1 } else { 0 })
            .arg(if leader_can_claim_health { 1 } else { 0 })
            .arg(&health_claim_token)
            .arg(delay_ms)
            .arg(outcome_ttl_ms)
            .arg(TOKEN_REFRESH_HEALTH_CLAIM_TTL_MS)
            .arg(failure_fence_token)
            .arg(consecutive_failures)
            .query_async(&mut manager)
            .await?;
        if values.len() == 1 && values[0] == "stale" {
            return Ok(None);
        }
        decode_refresh_failure_outcome(
            &values,
            "committed",
            Some(lease.generation),
            &health_claim_token,
        )
        .map(Some)
    }

    pub(crate) async fn complete_token_refresh_success(
        &self,
        lease: &RedisRefreshLease,
        storage_revision: u64,
    ) -> anyhow::Result<bool> {
        if storage_revision == 0 {
            anyhow::bail!("token refresh success requires a positive PostgreSQL storage revision");
        }
        let mut manager = self.scheduler_capacity_manager();
        let committed: i64 = redis::cmd("EVAL")
            .arg(TOKEN_REFRESH_COMPLETE_SUCCESS_SCRIPT)
            .arg(2)
            .arg(self.key(scheduler_refresh_lock_key(lease.credential_id)))
            .arg(self.key(scheduler_refresh_outcome_key(lease.credential_id)))
            .arg(&lease.owner)
            .arg(lease.generation)
            .arg(refresh_identity_hex(&lease.identity))
            .arg(storage_revision)
            .arg(TOKEN_REFRESH_SUCCESS_TTL_MS)
            .query_async(&mut manager)
            .await?;
        Ok(committed == 1)
    }

    pub(crate) async fn cancel_token_refresh(
        &self,
        lease: &RedisRefreshLease,
    ) -> anyhow::Result<bool> {
        let mut manager = self.scheduler_capacity_manager();
        let cancelled: i64 = redis::cmd("EVAL")
            .arg(TOKEN_REFRESH_CANCEL_SCRIPT)
            .arg(2)
            .arg(self.key(scheduler_refresh_lock_key(lease.credential_id)))
            .arg(self.key(scheduler_refresh_outcome_key(lease.credential_id)))
            .arg(&lease.owner)
            .arg(lease.generation)
            .arg(refresh_identity_hex(&lease.identity))
            .query_async(&mut manager)
            .await?;
        Ok(cancelled == 1)
    }

    pub(crate) async fn ack_token_refresh_health_claim(
        &self,
        credential_id: u64,
        claim: &RedisRefreshHealthClaim,
    ) -> anyhow::Result<bool> {
        let mut manager = self.scheduler_capacity_manager();
        let acknowledged: i64 = redis::cmd("EVAL")
            .arg(TOKEN_REFRESH_ACK_HEALTH_SCRIPT)
            .arg(1)
            .arg(self.key(scheduler_refresh_outcome_key(credential_id)))
            .arg(claim.generation)
            .arg(&claim.token)
            .query_async(&mut manager)
            .await?;
        Ok(acknowledged == 1)
    }

    pub(crate) async fn reserve_token_refresh_send(
        &self,
        max_rpm: u32,
        burst: u32,
        limits_fingerprint: u64,
    ) -> anyhow::Result<TokenRefreshBucketDecision> {
        if !(MIN_TOKEN_REFRESH_MAX_RPM..=MAX_TOKEN_REFRESH_MAX_RPM).contains(&max_rpm) {
            anyhow::bail!("token refresh RPM limit must be between 1 and 6000");
        }
        if !(MIN_TOKEN_REFRESH_BURST..=MAX_TOKEN_REFRESH_BURST).contains(&burst) {
            anyhow::bail!("token refresh burst limit must be between 1 and 256");
        }
        let bucket_ttl_ms = token_refresh_bucket_ttl_ms(max_rpm, burst);
        let mut manager = self.scheduler_capacity_manager();
        let values: Vec<i64> = redis::cmd("EVAL")
            .arg(TOKEN_REFRESH_BUCKET_SCRIPT)
            .arg(1)
            .arg(self.key(token_refresh_bucket_key()))
            .arg(max_rpm)
            .arg(burst)
            .arg(TOKEN_REFRESH_BUCKET_TOKEN_UNITS)
            .arg(limits_fingerprint)
            .arg(bucket_ttl_ms)
            .query_async(&mut manager)
            .await?;
        decode_token_refresh_bucket_decision(&values, burst)
    }

    /// Prevent stale instances from creating a new lease after a credential is disabled or while
    /// it is being deleted. The block is separate from lease state, so existing requests can
    /// finish and release their own leases normally.
    pub async fn set_scheduler_dispatch_block(
        &self,
        credential_id: u64,
        ttl_secs: usize,
    ) -> anyhow::Result<()> {
        let mut manager = self.scheduler_capacity_manager();
        let _: () = manager
            .set_ex(
                self.key(scheduler_dispatch_block_key(credential_id)),
                "1",
                ttl_secs.max(1) as u64,
            )
            .await?;
        Ok(())
    }

    pub async fn clear_scheduler_dispatch_block(&self, credential_id: u64) -> anyhow::Result<()> {
        self.del(scheduler_dispatch_block_key(credential_id)).await
    }
}

fn now_ms() -> i64 {
    Utc::now().timestamp_millis()
}

fn usage_realtime_bucket_key(epoch_sec: i64) -> String {
    format!("usage:summary:rt:{}", epoch_sec)
}

fn usage_top_metrics_key(dimension: &str, key: &str) -> String {
    format!(
        "usage:summary:top:{}:{}",
        dimension,
        usage_dimension_hash(key)
    )
}

fn usage_dashboard_bucket_key(dimension: &str, key: &str, hour_epoch: i64) -> String {
    format!(
        "usage:dashboard:hour:{}:{}:{}",
        dimension,
        usage_dimension_hash(key),
        hour_epoch
    )
}

fn usage_dashboard_cache_read_bucket_key(hour_epoch: i64) -> String {
    format!("usage:dashboard:hour:cache_read:{}", hour_epoch)
}

fn usage_dashboard_cache_read_bucket_suffix(suffix: &str) -> bool {
    suffix.starts_with("usage:dashboard:hour:cache_read:")
}

fn usage_dashboard_top_metrics_key(dimension: &str, key: &str) -> String {
    format!(
        "usage:dashboard:top:{}:{}",
        dimension,
        usage_dimension_hash(key)
    )
}

fn usage_record_key(member: &str) -> String {
    format!("usage:records:item:{}", member)
}

fn usage_dimension_hash(value: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(value.as_bytes());
    format!("{:x}", hasher.finalize())
}

fn usage_dashboard_hour_start(created_at: DateTime<Utc>) -> DateTime<Utc> {
    created_at
        .with_minute(0)
        .and_then(|value| value.with_second(0))
        .and_then(|value| value.with_nanosecond(0))
        .unwrap_or(created_at)
}

fn usage_dashboard_hour_epochs(from: DateTime<Utc>, to: DateTime<Utc>) -> Vec<i64> {
    if to <= from {
        return Vec::new();
    }
    let start = usage_dashboard_hour_start(from);
    let inclusive_to = to - ChronoDuration::seconds(1);
    let end = usage_dashboard_hour_start(inclusive_to.max(from));
    let mut epochs = Vec::new();
    let mut cursor = start;
    while cursor <= end {
        epochs.push(cursor.timestamp());
        cursor += ChronoDuration::hours(1);
    }
    epochs
}

fn append_usage_dashboard_rollups(
    pipe: &mut GuardedUsagePipeline,
    store: &RedisStore,
    record: &UsageRecord,
    created_at: DateTime<Utc>,
) {
    let hour_epoch = usage_dashboard_hour_start(created_at).timestamp();
    append_usage_dashboard_bucket_aggregate(
        pipe,
        &store.key(usage_dashboard_bucket_key("global", "all", hour_epoch)),
        record,
    );
    append_usage_dashboard_bucket_aggregate(
        pipe,
        &store.key(usage_dashboard_bucket_key(
            "status",
            usage_status_value(record.status),
            hour_epoch,
        )),
        record,
    );
    append_usage_dashboard_bucket_aggregate(
        pipe,
        &store.key(usage_dashboard_bucket_key(
            "usage_source",
            usage_source_value(record.usage_source),
            hour_epoch,
        )),
        record,
    );
    if let Some(external_pool_id) = record.external_pool_id {
        append_usage_dashboard_bucket_aggregate(
            pipe,
            &store.key(usage_dashboard_bucket_key(
                "external_pool",
                &external_pool_id.to_string(),
                hour_epoch,
            )),
            record,
        );
    }

    let cache_read_key = store.key(usage_dashboard_cache_read_bucket_key(hour_epoch));
    pipe.cmd("HINCRBY")
        .arg(&cache_read_key)
        .arg(record.cache_read_input_tokens.max(0).to_string())
        .arg(1i64)
        .cmd("EXPIRE")
        .arg(&cache_read_key)
        .arg(USAGE_DASHBOARD_BUCKET_TTL_SECS);
}

fn append_usage_dashboard_bucket_aggregate(
    pipe: &mut GuardedUsagePipeline,
    key: &str,
    record: &UsageRecord,
) {
    let success = record.status == UsageRecordStatus::Success;
    pipe.cmd("HINCRBY")
        .arg(key)
        .arg("total_requests")
        .arg(1i64)
        .cmd("HINCRBY")
        .arg(key)
        .arg(if success {
            "success_requests"
        } else {
            "error_requests"
        })
        .arg(1i64)
        .cmd("HINCRBY")
        .arg(key)
        .arg(if record.stream {
            "stream_requests"
        } else {
            "non_stream_requests"
        })
        .arg(1i64)
        .cmd("HINCRBY")
        .arg(key)
        .arg("total_input_tokens")
        .arg(record.total_input_tokens as i64)
        .cmd("HINCRBY")
        .arg(key)
        .arg("billable_input_tokens")
        .arg(record.billable_input_tokens as i64)
        .cmd("HINCRBY")
        .arg(key)
        .arg("total_output_tokens")
        .arg(record.output_tokens as i64)
        .cmd("HINCRBY")
        .arg(key)
        .arg("total_cache_read_input_tokens")
        .arg(record.cache_read_input_tokens as i64)
        .cmd("HINCRBY")
        .arg(key)
        .arg("total_cache_creation_input_tokens")
        .arg(record.cache_creation_input_tokens as i64)
        .cmd("HINCRBYFLOAT")
        .arg(key)
        .arg("total_estimated_cost_usd")
        .arg(record.estimated_cost_usd)
        .cmd("HINCRBYFLOAT")
        .arg(key)
        .arg("total_original_cost_usd")
        .arg(record.original_cost_usd)
        .cmd("HINCRBYFLOAT")
        .arg(key)
        .arg("total_kiro_metering_usage")
        .arg(record.kiro_metering_usage)
        .cmd("HINCRBY")
        .arg(key)
        .arg(if record.pricing_available {
            "priced_requests"
        } else {
            "unpriced_requests"
        })
        .arg(1i64)
        .cmd("HINCRBY")
        .arg(key)
        .arg("sticky_bound_requests")
        .arg(if record.sticky_bound { 1i64 } else { 0i64 })
        .cmd("HINCRBY")
        .arg(key)
        .arg("fallback_from_sticky_requests")
        .arg(if record.fallback_from_sticky {
            1i64
        } else {
            0i64
        })
        .cmd("HINCRBY")
        .arg(key)
        .arg("simulated_requests")
        .arg(if record.simulated { 1i64 } else { 0i64 })
        .cmd("HINCRBY")
        .arg(key)
        .arg("upstream_metadata_requests")
        .arg(if record.usage_source == UsageSource::UpstreamMetadata {
            1i64
        } else {
            0i64
        })
        .cmd("HINCRBY")
        .arg(key)
        .arg("duration_ms_sum")
        .arg(record.duration_ms.min(i64::MAX as u64) as i64)
        .cmd("HINCRBY")
        .arg(key)
        .arg("duration_ms_count")
        .arg(1i64);

    append_external_pool_usage_summary(pipe, key, record);

    pipe.cmd("__USAGE_DURATION_MAX__")
        .arg(key)
        .arg(record.duration_ms.min(i64::MAX as u64) as i64)
        .arg(USAGE_DASHBOARD_BUCKET_TTL_SECS);
}

fn append_external_pool_usage_summary(
    pipe: &mut GuardedUsagePipeline,
    totals_key: &str,
    record: &UsageRecord,
) {
    if record.route_kind != Some(UsageRouteKind::ExternalPool) {
        return;
    }

    pipe.cmd("HINCRBY")
        .arg(totals_key)
        .arg("external_pool_requests")
        .arg(1i64);
    if let Some(billing) = &record.external_pool_billing {
        pipe.cmd("HINCRBY")
            .arg(totals_key)
            .arg(if billing.pricing_available {
                "external_pool_priced_requests"
            } else {
                "external_pool_unpriced_requests"
            })
            .arg(1i64)
            .cmd("HINCRBY")
            .arg(totals_key)
            .arg("external_pool_cost_floor_applied_requests")
            .arg(if billing.cost_floor_applied {
                1i64
            } else {
                0i64
            })
            .cmd("HINCRBYFLOAT")
            .arg(totals_key)
            .arg("external_pool_raw_cost_usd")
            .arg(billing.raw_cost_usd)
            .cmd("HINCRBYFLOAT")
            .arg(totals_key)
            .arg("external_pool_shaped_cost_usd")
            .arg(billing.effective_shaped_cost_usd())
            .cmd("HINCRBYFLOAT")
            .arg(totals_key)
            .arg("external_pool_uplifted_cost_usd")
            .arg(billing.effective_uplifted_cost_usd())
            .cmd("HINCRBYFLOAT")
            .arg(totals_key)
            .arg("external_pool_profit_usd")
            .arg(billing.effective_profit_usd())
            .cmd("HINCRBYFLOAT")
            .arg(totals_key)
            .arg("external_pool_reported_cost_usd")
            .arg(billing.reported_cost_usd)
            .cmd("HINCRBYFLOAT")
            .arg(totals_key)
            .arg("external_pool_billable_cost_usd")
            .arg(billing.billable_cost_usd)
            .cmd("HINCRBYFLOAT")
            .arg(totals_key)
            .arg("external_pool_cost_floor_delta_usd")
            .arg(billing.cost_floor_delta_usd);
    } else {
        pipe.cmd("HINCRBY")
            .arg(totals_key)
            .arg("external_pool_unpriced_requests")
            .arg(1i64);
    }
}

fn append_usage_dashboard_top_aggregate(
    pipe: &mut GuardedUsagePipeline,
    index_key: &str,
    _dimension: &str,
    key: Option<String>,
    label: Option<String>,
    record: &UsageRecord,
    metrics_key: impl FnOnce(&str) -> String,
) {
    let Some(key) = key
        .map(|key| key.trim().to_string())
        .filter(|key| !key.is_empty())
    else {
        return;
    };
    let metrics_key = metrics_key(&key);
    pipe.cmd("ZINCRBY")
        .arg(index_key)
        .arg(record.estimated_cost_usd)
        .arg(&key)
        .cmd("HSET")
        .arg(&metrics_key)
        .arg("key")
        .arg(&key)
        .cmd("HINCRBY")
        .arg(&metrics_key)
        .arg("requests")
        .arg(1i64)
        .cmd("HINCRBY")
        .arg(&metrics_key)
        .arg("error_requests")
        .arg(if record.status == UsageRecordStatus::Success {
            0i64
        } else {
            1i64
        })
        .cmd("HINCRBY")
        .arg(&metrics_key)
        .arg("total_input_tokens")
        .arg(record.total_input_tokens as i64)
        .cmd("HINCRBY")
        .arg(&metrics_key)
        .arg("billable_input_tokens")
        .arg(record.billable_input_tokens as i64)
        .cmd("HINCRBY")
        .arg(&metrics_key)
        .arg("total_output_tokens")
        .arg(record.output_tokens as i64)
        .cmd("HINCRBY")
        .arg(&metrics_key)
        .arg("total_cache_read_input_tokens")
        .arg(record.cache_read_input_tokens as i64)
        .cmd("HINCRBY")
        .arg(&metrics_key)
        .arg("total_cache_creation_input_tokens")
        .arg(record.cache_creation_input_tokens as i64)
        .cmd("HINCRBYFLOAT")
        .arg(&metrics_key)
        .arg("total_estimated_cost_usd")
        .arg(record.estimated_cost_usd)
        .cmd("HINCRBYFLOAT")
        .arg(&metrics_key)
        .arg("total_original_cost_usd")
        .arg(record.original_cost_usd)
        .cmd("HINCRBYFLOAT")
        .arg(&metrics_key)
        .arg("total_kiro_metering_usage")
        .arg(record.kiro_metering_usage);
    if let Some(label) = label.filter(|label| !label.trim().is_empty()) {
        pipe.cmd("HSET").arg(&metrics_key).arg("label").arg(label);
    }
}

fn append_usage_top_aggregate(
    pipe: &mut GuardedUsagePipeline,
    index_key: &str,
    key: Option<String>,
    label: Option<String>,
    record: &UsageRecord,
    metrics_key: impl FnOnce(&str) -> String,
) {
    let Some(key) = key
        .map(|key| key.trim().to_string())
        .filter(|key| !key.is_empty())
    else {
        return;
    };
    let metrics_key = metrics_key(&key);
    pipe.cmd("ZINCRBY")
        .arg(index_key)
        .arg(record.estimated_cost_usd)
        .arg(&key)
        .cmd("HSET")
        .arg(&metrics_key)
        .arg("key")
        .arg(&key)
        .cmd("HINCRBY")
        .arg(&metrics_key)
        .arg("requests")
        .arg(1i64)
        .cmd("HINCRBY")
        .arg(&metrics_key)
        .arg("cache_read_input_tokens")
        .arg(record.cache_read_input_tokens as i64)
        .cmd("HINCRBY")
        .arg(&metrics_key)
        .arg("cache_creation_input_tokens")
        .arg(record.cache_creation_input_tokens as i64)
        .cmd("HINCRBYFLOAT")
        .arg(&metrics_key)
        .arg("estimated_cost_usd")
        .arg(record.estimated_cost_usd)
        .cmd("HINCRBYFLOAT")
        .arg(&metrics_key)
        .arg("original_cost_usd")
        .arg(record.original_cost_usd);
    if let Some(label) = label.filter(|label| !label.trim().is_empty()) {
        pipe.cmd("HSET").arg(&metrics_key).arg("label").arg(label);
    }
}

fn dashboard_summary_from_values(
    values: &HashMap<String, String>,
    high_cache_requests: usize,
) -> UsageDashboardSummary {
    let total_requests = usage_usize(values, "total_requests");
    let error_requests = usage_usize(values, "error_requests");
    let total_input_tokens = usage_i64(values, "total_input_tokens");
    let total_cache_read_input_tokens = usage_i64(values, "total_cache_read_input_tokens");
    let duration_count = usage_i64(values, "duration_ms_count");
    let average_duration_ms = if duration_count > 0 {
        usage_i64(values, "duration_ms_sum") as f64 / duration_count as f64
    } else {
        0.0
    };

    UsageDashboardSummary {
        total_requests,
        success_requests: usage_usize(values, "success_requests"),
        error_requests,
        error_rate: usage_ratio(error_requests, total_requests),
        stream_requests: usage_usize(values, "stream_requests"),
        non_stream_requests: usage_usize(values, "non_stream_requests"),
        high_cache_requests,
        total_input_tokens,
        billable_input_tokens: usage_i64(values, "billable_input_tokens"),
        total_output_tokens: usage_i64(values, "total_output_tokens"),
        total_cache_read_input_tokens,
        total_cache_creation_input_tokens: usage_i64(values, "total_cache_creation_input_tokens"),
        cache_read_ratio: token_ratio(total_cache_read_input_tokens, total_input_tokens),
        total_estimated_cost_usd: usage_f64(values, "total_estimated_cost_usd"),
        total_original_cost_usd: usage_f64(values, "total_original_cost_usd"),
        total_kiro_metering_usage: usage_f64(values, "total_kiro_metering_usage"),
        priced_requests: usage_usize(values, "priced_requests"),
        unpriced_requests: usage_usize(values, "unpriced_requests"),
        average_duration_ms,
        p95_duration_ms: usage_i64(values, "duration_ms_max") as u64,
        sticky_bound_requests: usage_usize(values, "sticky_bound_requests"),
        fallback_from_sticky_requests: usage_usize(values, "fallback_from_sticky_requests"),
        simulated_requests: usage_usize(values, "simulated_requests"),
        upstream_metadata_requests: usage_usize(values, "upstream_metadata_requests"),
        external_pool_billing: UsageExternalPoolBillingSummary {
            requests: usage_usize(values, "external_pool_requests"),
            priced_requests: usage_usize(values, "external_pool_priced_requests"),
            unpriced_requests: usage_usize(values, "external_pool_unpriced_requests"),
            cost_floor_applied_requests: usage_usize(
                values,
                "external_pool_cost_floor_applied_requests",
            ),
            raw_cost_usd: usage_f64(values, "external_pool_raw_cost_usd"),
            shaped_cost_usd: usage_f64(values, "external_pool_shaped_cost_usd"),
            uplifted_cost_usd: usage_f64(values, "external_pool_uplifted_cost_usd"),
            profit_usd: usage_f64(values, "external_pool_profit_usd"),
            reported_cost_usd: usage_f64(values, "external_pool_reported_cost_usd"),
            billable_cost_usd: usage_f64(values, "external_pool_billable_cost_usd"),
            cost_floor_delta_usd: usage_f64(values, "external_pool_cost_floor_delta_usd"),
        },
        external_pool_billing_by_pool: Vec::new(),
        status_breakdown: Vec::new(),
        usage_source_breakdown: Vec::new(),
    }
}

fn sum_usage_hash_refs<'a>(
    buckets: impl Iterator<Item = &'a HashMap<String, String>>,
) -> HashMap<String, String> {
    let mut totals: HashMap<String, String> = HashMap::new();
    for bucket in buckets {
        for (key, value) in bucket {
            if key == "duration_ms_max" {
                let current = usage_i64(&totals, key);
                let candidate = value.parse::<i64>().unwrap_or(0).max(0);
                totals.insert(key.clone(), current.max(candidate).to_string());
            } else if usage_hash_field_is_float(key) {
                let next = usage_f64(&totals, key) + value.parse::<f64>().unwrap_or(0.0);
                totals.insert(key.clone(), next.to_string());
            } else {
                let next = usage_i64(&totals, key) + value.parse::<i64>().unwrap_or(0);
                totals.insert(key.clone(), next.max(0).to_string());
            }
        }
    }
    totals
}

fn collect_dashboard_window_bucket_keys(
    suffixes: &mut Vec<String>,
    seen: &mut HashSet<String>,
    spec: &UsageDashboardWindowSpec,
    external_pool_index: &[RedisExternalPoolIndexItem],
) {
    for epoch in usage_dashboard_hour_epochs(spec.from, spec.to) {
        push_dashboard_bucket_suffix(
            suffixes,
            seen,
            usage_dashboard_bucket_key("global", "all", epoch),
        );
        push_dashboard_bucket_suffix(suffixes, seen, usage_dashboard_cache_read_bucket_key(epoch));
        for status in USAGE_STATUS_VALUES {
            push_dashboard_bucket_suffix(
                suffixes,
                seen,
                usage_dashboard_bucket_key("status", status, epoch),
            );
        }
        for source in USAGE_SOURCE_VALUES {
            push_dashboard_bucket_suffix(
                suffixes,
                seen,
                usage_dashboard_bucket_key("usage_source", source, epoch),
            );
        }
        for pool in external_pool_index {
            push_dashboard_bucket_suffix(
                suffixes,
                seen,
                usage_dashboard_bucket_key("external_pool", &pool.id, epoch),
            );
        }
    }
}

fn collect_dashboard_global_bucket_keys(
    suffixes: &mut Vec<String>,
    seen: &mut HashSet<String>,
    spec: &UsageDashboardWindowSpec,
) {
    for epoch in usage_dashboard_hour_epochs(spec.from, spec.to) {
        push_dashboard_bucket_suffix(
            suffixes,
            seen,
            usage_dashboard_bucket_key("global", "all", epoch),
        );
    }
}

fn push_dashboard_bucket_suffix(
    suffixes: &mut Vec<String>,
    seen: &mut HashSet<String>,
    suffix: String,
) {
    if seen.insert(suffix.clone()) {
        suffixes.push(suffix);
    }
}

fn usage_hash_field_is_float(key: &str) -> bool {
    key.ends_with("_usd") || key == "kiro_metering_usage" || key == "total_kiro_metering_usage"
}

fn usage_ratio(part: usize, total: usize) -> f64 {
    if total == 0 {
        0.0
    } else {
        part as f64 / total as f64
    }
}

fn token_ratio(part: i64, total: i64) -> f64 {
    if total <= 0 {
        0.0
    } else {
        part.max(0) as f64 / total as f64
    }
}

fn non_empty_or_unknown(value: &str) -> String {
    let value = value.trim();
    if value.is_empty() {
        "unknown".to_string()
    } else {
        value.to_string()
    }
}

const USAGE_STATUS_VALUES: [&str; 5] = [
    "success",
    "error",
    "stream_error",
    "upstream_timeout",
    "client_dropped",
];

const USAGE_SOURCE_VALUES: [&str; 5] = [
    "upstream_metadata",
    "local_prompt_cache",
    "context_estimate",
    "request_estimate",
    "none",
];

fn usage_status_value(status: UsageRecordStatus) -> &'static str {
    match status {
        UsageRecordStatus::Success => "success",
        UsageRecordStatus::Error => "error",
        UsageRecordStatus::StreamError => "stream_error",
        UsageRecordStatus::UpstreamTimeout => "upstream_timeout",
        UsageRecordStatus::ClientDropped => "client_dropped",
    }
}

fn usage_source_value(source: UsageSource) -> &'static str {
    match source {
        UsageSource::UpstreamMetadata => "upstream_metadata",
        UsageSource::LocalPromptCache => "local_prompt_cache",
        UsageSource::ContextEstimate => "context_estimate",
        UsageSource::RequestEstimate => "request_estimate",
        UsageSource::None => "none",
    }
}

fn usage_status_label(value: &str) -> String {
    match value {
        "success" => "成功",
        "error" => "错误",
        "stream_error" => "流错误",
        "upstream_timeout" => "上游超时",
        "client_dropped" => "客户端断开",
        _ => value,
    }
    .to_string()
}

fn usage_source_label(value: &str) -> String {
    match value {
        "upstream_metadata" => "上游 metadata",
        "local_prompt_cache" => "本地 prompt cache",
        "context_estimate" => "上下文估算",
        "request_estimate" => "请求估算",
        "none" => "无缓存",
        _ => value,
    }
    .to_string()
}

fn usage_record_matches_query(record: &UsageRecord, query: &UsageRecordQuery) -> bool {
    if let Some(request_id) = query.request_id.as_deref() {
        if record.id != request_id {
            return false;
        }
    }
    if let Some(q) = query.q.as_deref() {
        if !usage_record_matches_search(record, q) {
            return false;
        }
    }
    if let Some(endpoint) = query.endpoint.as_deref() {
        let endpoint = endpoint.trim().to_ascii_lowercase();
        if !endpoint.is_empty() && !record.endpoint.to_ascii_lowercase().contains(&endpoint) {
            return false;
        }
    }
    if let Some(conversation_id) = query.conversation_id.as_deref() {
        if record.conversation_id.as_deref() != Some(conversation_id) {
            return false;
        }
    }
    if let Some(request_api_key_id) = query.request_api_key_id.as_deref() {
        if record.request_api_key_id.as_deref() != Some(request_api_key_id) {
            return false;
        }
    }
    if let Some(credential_id) = query.credential_id {
        if record.credential_id != Some(credential_id) {
            return false;
        }
    }
    if let Some(external_pool_id) = query.external_pool_id {
        if record.external_pool_id != Some(external_pool_id) {
            return false;
        }
    }
    if let Some(route_kind) = query.route_kind {
        if record.route_kind != Some(route_kind) {
            return false;
        }
    }
    if let Some(model) = query.model.as_deref() {
        if ![
            Some(record.model.as_str()),
            record.upstream_model.as_deref(),
            record.external_outbound_model.as_deref(),
        ]
        .into_iter()
        .flatten()
        .any(|value| crate::model::model_identity::exact_model_identity_matches(value, model))
        {
            return false;
        }
    }
    if let Some(status) = query.status {
        if record.status != status {
            return false;
        }
    }
    if let Some(source) = query.source {
        if record.usage_source != source {
            return false;
        }
    }
    if let Some(stream) = query.stream {
        if record.stream != stream {
            return false;
        }
    }
    if let Some(min_cache_read) = query.min_cache_read {
        if record.cache_read_input_tokens < min_cache_read {
            return false;
        }
    }
    if let Some(min_first_token_latency_ms) = query.min_first_token_latency_ms {
        if record
            .first_token_latency_ms
            .map_or(true, |value| value < min_first_token_latency_ms)
        {
            return false;
        }
    }
    if let Some(since) = query.since {
        let Some(created_at) = parse_usage_record_time(&record.created_at) else {
            return false;
        };
        if created_at < since {
            return false;
        }
    }
    if let Some(until) = query.until {
        let Some(created_at) = parse_usage_record_time(&record.created_at) else {
            return false;
        };
        if created_at > until {
            return false;
        }
    }
    true
}

fn usage_record_matches_search(record: &UsageRecord, q: &str) -> bool {
    let q = q.trim().to_ascii_lowercase();
    if q.is_empty() {
        return true;
    }

    let status = usage_status_value(record.status);
    let source = usage_source_value(record.usage_source);
    let credential_id = record.credential_id.map(|id| id.to_string());
    let external_pool_id = record.external_pool_id.map(|id| id.to_string());
    let estimated_cost = record.estimated_cost_usd.to_string();
    let kiro_metering_usage = record.kiro_metering_usage.to_string();

    [
        Some(record.id.as_str()),
        Some(record.created_at.as_str()),
        Some(record.endpoint.as_str()),
        Some(record.model.as_str()),
        record.upstream_model.as_deref(),
        record.external_outbound_model.as_deref(),
        record.model_resolution_source.as_deref(),
        record.model_resolution_note.as_deref(),
        record.conversation_id.as_deref(),
        record.request_api_key_id.as_deref(),
        external_pool_id.as_deref(),
        record.external_pool_name.as_deref(),
        record.credential_label.as_deref(),
        Some(status),
        Some(source),
        record.error_type.as_deref(),
        record.error_message.as_deref(),
        record.error_detail.as_deref(),
        record.pricing_model.as_deref(),
        Some(estimated_cost.as_str()),
        Some(kiro_metering_usage.as_str()),
        credential_id.as_deref(),
    ]
    .into_iter()
    .flatten()
    .any(|value| value.to_ascii_lowercase().contains(&q))
}

fn parse_usage_record_time(value: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|dt| dt.with_timezone(&Utc))
}

fn usage_i64(values: &HashMap<String, String>, key: &str) -> i64 {
    values
        .get(key)
        .and_then(|value| value.parse::<i64>().ok())
        .unwrap_or(0)
        .max(0)
}

fn usage_usize(values: &HashMap<String, String>, key: &str) -> usize {
    usage_i64(values, key) as usize
}

fn usage_f64(values: &HashMap<String, String>, key: &str) -> f64 {
    values
        .get(key)
        .and_then(|value| value.parse::<f64>().ok())
        .unwrap_or(0.0)
}

fn session_hash(session_id: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(session_id.as_bytes());
    format!("{:x}", hasher.finalize())
}

fn session_binding_key(session_id: &str) -> String {
    format!("scheduler:session:{}", session_hash(session_id))
}

fn sessions_by_credential_key(credential_id: u64) -> String {
    format!("scheduler:sessions_by_credential:{}", credential_id)
}

fn scheduler_cooldown_key(credential_id: u64) -> String {
    format!("scheduler:cooldown:{}", credential_id)
}

fn scheduler_health_key(credential_id: u64) -> String {
    format!("scheduler:health:{}", credential_id)
}

fn scheduler_model_hash(model: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(crate::model::model_identity::canonical_model_id(model).as_bytes());
    format!("{:x}", hasher.finalize())
}

fn scheduler_model_index_key(credential_id: u64) -> String {
    format!("scheduler:models:{}", credential_id)
}

fn scheduler_model_cooldown_key(credential_id: u64, model_hash: &str) -> String {
    format!("scheduler:cooldown:{}:model:{}", credential_id, model_hash)
}

fn scheduler_model_health_key(credential_id: u64, model_hash: &str) -> String {
    format!("scheduler:health:{}:model:{}", credential_id, model_hash)
}

fn scheduler_selection_window_key(credential_id: u64) -> String {
    format!("scheduler:selection:{}", credential_id)
}

fn scheduler_rate_limit_key(credential_id: u64) -> String {
    format!("scheduler:rate_limit:{}", credential_id)
}

fn scheduler_global_queue_key() -> &'static str {
    "scheduler:global:queue_leases:v1"
}

fn external_pool_global_queue_key() -> &'static str {
    "external_pool:global:queue_leases:v1"
}

fn scheduler_refresh_lock_key(credential_id: u64) -> String {
    format!("scheduler:refresh_lock:{}", credential_id)
}

fn scheduler_refresh_outcome_key(credential_id: u64) -> String {
    format!("scheduler:refresh_outcome:v1:{}", credential_id)
}

fn scheduler_dispatch_block_key(credential_id: u64) -> String {
    format!("scheduler:dispatch_block:{}", credential_id)
}

fn token_refresh_bucket_key() -> &'static str {
    "auxiliary:token_refresh:bucket:v1"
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

fn decode_external_pool_coordinator_guard_state(
    values: &[redis::Value],
) -> anyhow::Result<ExternalPoolCoordinatorGuardState> {
    let status = redis_value_i64(values, 0)?.ok_or_else(|| {
        anyhow::anyhow!("Redis returned no external pool coordinator guard status")
    })?;
    let coordination_epoch = redis_value_string(values, 1)?.unwrap_or_default();
    if coordination_epoch.is_empty() && status != 2 {
        anyhow::bail!("Redis returned no external pool coordinator epoch");
    }
    match status {
        1 => Ok(ExternalPoolCoordinatorGuardState::Ready { coordination_epoch }),
        2 => Ok(ExternalPoolCoordinatorGuardState::EpochMismatch { coordination_epoch }),
        3 => Ok(ExternalPoolCoordinatorGuardState::Recovering {
            coordination_epoch,
            remaining: StdDuration::from_millis(
                redis_value_i64(values, 2)?.unwrap_or(1).max(1) as u64
            ),
        }),
        _ => anyhow::bail!("Redis returned an invalid external pool coordinator guard status"),
    }
}

struct InFlightKeys {
    last_seen: String,
    acquired: String,
    kind: String,
    weight: String,
    count: String,
    released: String,
}

/// 单个本地 lease 的 release 墓碑 key（带 TTL）。旧版本写入的是整体刷新 TTL 的
/// `scheduler:inflight:{id}:released` SET，成员永不单独过期；该 SET 现在只读兼容，
/// 升级后最多 120 秒自然过期，之后的版本可以删除对它的读取。
fn in_flight_released_tombstone_key(credential_id: u64, lease_id: &str) -> String {
    format!("scheduler:inflight:{credential_id}:released:{lease_id}")
}

fn in_flight_keys(credential_id: u64) -> InFlightKeys {
    InFlightKeys {
        last_seen: format!("scheduler:inflight:{}:last_seen", credential_id),
        acquired: format!("scheduler:inflight:{}:acquired", credential_id),
        kind: format!("scheduler:inflight:{}:kind", credential_id),
        weight: format!("scheduler:inflight:{}:weight", credential_id),
        count: format!("scheduler:inflight:{}:weighted_count", credential_id),
        released: format!("scheduler:inflight:{}:released", credential_id),
    }
}

/// Instances that own in-flight leases.
const SCHEDULER_LEASE_INSTANCES_KEY: &str = "scheduler:lease_instances:v1";

fn scheduler_instance_alive_key(instance_id: &str) -> String {
    format!("scheduler:instance_alive:{instance_id}")
}

/// ZSET of lease ids owned by an instance, scored by credential id.
/// Result of a dispatch lease attempt; see [`RedisStore::acquire_dispatch_lease_owned_outcome`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DispatchLeaseOutcome {
    /// Acquired; the credential's weighted in-flight count after acquiring.
    Acquired(usize),
    /// New cooldown-wait admission was rejected before any lease/count mutation.
    CoolingDown {
        global_remaining_ms: u64,
        model_remaining_ms: u64,
    },
    /// The credential is at its own concurrency limit.
    CredentialFull,
    /// Refused for another reason: global limit, dispatch block, or a released lease.
    Refused,
}

fn scheduler_lease_owner_key(instance_id: &str) -> String {
    format!("scheduler:lease_owner:{instance_id}")
}

fn global_in_flight_keys() -> InFlightKeys {
    InFlightKeys {
        last_seen: "scheduler:global:inflight:last_seen".to_string(),
        acquired: "scheduler:global:inflight:acquired".to_string(),
        kind: "scheduler:global:inflight:kind".to_string(),
        weight: "scheduler:global:inflight:weight".to_string(),
        count: "scheduler:global:inflight:weighted_count".to_string(),
        released: "scheduler:global:inflight:released".to_string(),
    }
}

fn external_pool_in_flight_keys(pool_id: u64) -> InFlightKeys {
    InFlightKeys {
        last_seen: format!("external_pool:inflight:{}:last_seen", pool_id),
        acquired: format!("external_pool:inflight:{}:acquired", pool_id),
        kind: format!("external_pool:inflight:{}:kind", pool_id),
        weight: format!("external_pool:inflight:{}:weight", pool_id),
        count: format!("external_pool:inflight:{}:weighted_count", pool_id),
        released: format!("external_pool:inflight:{}:released", pool_id),
    }
}

fn external_pool_global_in_flight_keys() -> InFlightKeys {
    InFlightKeys {
        last_seen: "external_pool:global:inflight:last_seen".to_string(),
        acquired: "external_pool:global:inflight:acquired".to_string(),
        kind: "external_pool:global:inflight:kind".to_string(),
        weight: "external_pool:global:inflight:weight".to_string(),
        count: "external_pool:global:inflight:weighted_count".to_string(),
        released: "external_pool:global:inflight:released".to_string(),
    }
}

/// 外部池被动质量采样状态的 Redis 键。
pub fn external_pool_quality_key(pool_id: u64) -> String {
    format!("external_pool:{pool_id}:quality")
}

/// 解析 Redis 中的质量状态 JSON。
///
/// 任何解析失败都返回 `None`，由调用方退化为中性值——质量数据是调度优化项，
/// 不是可用性依赖项，绝不能因为它的损坏而影响主请求。
fn decode_external_pool_quality_state(raw: &str) -> Option<ExternalPoolQualityState> {
    let value: serde_json::Value = serde_json::from_str(raw).ok()?;
    let object = value.as_object()?;
    let read_f64 = |key: &str| object.get(key).and_then(serde_json::Value::as_f64);
    let positive_f64 = |key: &str| read_f64(key).filter(|value| value.is_finite() && *value >= 0.0);
    Some(ExternalPoolQualityState {
        recent_error_rate: read_f64("recent_error_rate")
            .filter(|value| value.is_finite())
            .unwrap_or(0.0)
            .clamp(0.0, 1.0),
        ttft_ewma_ms: positive_f64("ttft_ewma_ms"),
        latency_ewma_ms: positive_f64("latency_ewma_ms"),
        sample_count: read_f64("sample_count")
            .filter(|value| value.is_finite() && *value >= 0.0)
            .unwrap_or(0.0) as u64,
        probation_until_ms: read_f64("probation_until_ms")
            .filter(|value| value.is_finite() && *value > 0.0)
            .map(|value| value as i64),
        probation_level: read_f64("probation_level")
            .filter(|value| value.is_finite() && *value >= 0.0)
            .unwrap_or(0.0) as u32,
        probation_cleared_at_ms: read_f64("probation_cleared_at_ms")
            .filter(|value| value.is_finite() && *value > 0.0)
            .map(|value| value as i64),
        degrade_window_sample_count: read_f64("degrade_window_sample_count")
            .filter(|value| value.is_finite() && *value >= 0.0)
            .unwrap_or(0.0) as u64,
        degrade_window_failure_count: read_f64("degrade_window_failure_count")
            .filter(|value| value.is_finite() && *value >= 0.0)
            .unwrap_or(0.0) as u64,
        degrade_window_started_at_ms: read_f64("degrade_window_started_at_ms")
            .filter(|value| value.is_finite() && *value > 0.0)
            .map(|value| value as i64),
    })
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
    use std::future::Future;
    use std::panic::AssertUnwindSafe;

    use futures::{FutureExt, StreamExt, future::join_all};
    use redis::AsyncCommands;
    use serde::{Deserialize, Serialize};

    use super::*;
    use crate::anthropic::usage::{
        ExternalPoolBilling, ExternalPoolUsageSnapshot, UsageRouteSubtype,
    };
    use crate::model::config::Config;

    #[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
    struct CachedValue {
        value: String,
    }

    const TEST_EXTERNAL_POOL_COORDINATOR_EPOCH: &str = "test-external-pool-epoch";

    #[test]
    fn guarded_usage_script_commits_snapshot_aggregate_and_seen_in_order_for_five_rounds() {
        for round in 1..=5 {
            let script = GUARDED_IDEMPOTENT_USAGE_PIPELINE_SCRIPT;
            let cap = script
                .find("if cache_read_bucket_limit > 0")
                .expect("cache-read cardinality guard");
            let snapshot = script
                .find("if not call_succeeded('SETEX'")
                .expect("snapshot commit");
            let aggregate = script
                .find("local command_count = tonumber(ARGV[14])")
                .expect("aggregate command loop");
            let seen = script
                .find("if not call_succeeded('SET', {KEYS[3], '1', 'EX', seen_ttl})")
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
                script.matches("{KEYS[3], '1', 'EX', seen_ttl}").count(),
                1,
                "round {round}: no early or duplicate seen write"
            );
        }
    }

    #[test]
    fn token_refresh_bucket_ttl_covers_a_full_refill_window_for_five_rounds() {
        for _ in 0..5 {
            assert_eq!(token_refresh_bucket_ttl_ms(60, 8), 68_000);
            assert_eq!(token_refresh_bucket_ttl_ms(1, 256), 15_420_000);
            assert!(token_refresh_bucket_ttl_ms(1, 256) > 120_000);
        }
    }

    #[test]
    fn token_refresh_coordination_closed_decode_is_stable_for_five_rounds() {
        for round in 1..=5 {
            let identity = [round as u8; 32];
            let owner = format!("owner-{round}");
            let claim = format!("claim-{round}");
            let leader = vec![
                "leader".to_string(),
                round.to_string(),
                owner.clone(),
                "".to_string(),
                "".to_string(),
                "".to_string(),
                "".to_string(),
                "".to_string(),
                "".to_string(),
                (round - 1).to_string(),
                "".to_string(),
                "".to_string(),
                "".to_string(),
                "".to_string(),
            ];
            assert!(matches!(
                decode_refresh_begin(&leader, 42, identity, &owner, &claim).unwrap(),
                RedisRefreshBegin::Leader(RedisRefreshLease {
                    credential_id: 42,
                    generation,
                    prior_failure_streak,
                    ..
                }) if generation == round && prior_failure_streak == (round - 1) as u8
            ));

            let replay = vec![
                "replay".to_string(),
                round.to_string(),
                "".to_string(),
                "response_status".to_string(),
                "rate_limited".to_string(),
                "429".to_string(),
                "1000".to_string(),
                "1".to_string(),
                "1900000000000".to_string(),
                round.to_string(),
                claim.clone(),
                "1900000005000".to_string(),
                "1".to_string(),
                "".to_string(),
            ];
            assert!(matches!(
                decode_refresh_begin(&replay, 42, identity, &owner, &claim).unwrap(),
                RedisRefreshBegin::Replay {
                    outcome: RedisRefreshFailureOutcome {
                        failure: RedisRefreshFailure {
                            kind: RedisRefreshFailureKind::RateLimited,
                            status: Some(429),
                            health_action_required: true,
                            ..
                        },
                        ..
                    },
                    health_claim: Some(_),
                }
            ));
        }
    }

    #[test]
    fn token_refresh_coordination_rejects_malformed_wire_for_five_rounds() {
        for round in 1..=5 {
            let identity = [round as u8; 32];
            let malformed = vec![
                "replay".to_string(),
                round.to_string(),
                "".to_string(),
                "private_stage".to_string(),
                "rate_limited".to_string(),
                "429".to_string(),
                "60001".to_string(),
                "1".to_string(),
                "1900000000000".to_string(),
                "1".to_string(),
                "".to_string(),
                "0".to_string(),
                "1".to_string(),
                "".to_string(),
            ];
            let error = decode_refresh_begin(&malformed, 42, identity, "owner", "claim")
                .expect_err("unknown closed enum values must fail closed");
            let public = error.to_string();
            assert!(!public.contains("private_stage"));
            assert!(!public.contains("rate_limited"));
        }
    }

    #[test]
    fn token_refresh_failure_backoff_is_bounded_and_deterministic_for_five_rounds() {
        for round in 1..=5 {
            let lease = RedisRefreshLease {
                credential_id: 7,
                generation: round,
                owner: format!("owner-{round}"),
                identity: [round as u8; 32],
                prior_failure_streak: (round - 1) as u8,
            };
            let (streak, first) = refresh_failure_delay(&lease, None);
            let (_, repeated) = refresh_failure_delay(&lease, None);
            assert_eq!(streak, round as u8);
            assert_eq!(first, repeated);
            assert!(
                first > StdDuration::from_millis(TOKEN_REFRESH_POLL_AFTER_MS),
                "round {round}: failure replay window must outlive waiter polling"
            );
            assert!(first <= StdDuration::from_secs(30));

            let (_, retry_after) = refresh_failure_delay(&lease, Some(StdDuration::from_secs(600)));
            assert_eq!(retry_after, StdDuration::from_secs(60));
            let (_, tiny_retry_after) =
                refresh_failure_delay(&lease, Some(StdDuration::from_millis(1)));
            assert!(
                tiny_retry_after > StdDuration::from_millis(TOKEN_REFRESH_POLL_AFTER_MS),
                "round {round}: tiny Retry-After must still protect Redis waiters"
            );
        }
    }

    #[test]
    fn token_refresh_bucket_decode_is_closed_and_bounded_for_five_rounds() {
        for round in 1_u32..=5 {
            let admitted =
                decode_token_refresh_bucket_decision(&[1, 0, i64::from(round * 60)], 8).unwrap();
            assert!(admitted.admitted);
            assert_eq!(admitted.retry_after, None);
            assert_eq!(admitted.remaining_milli_tokens, u64::from(round));

            let rejected = decode_token_refresh_bucket_decision(&[0, 1_000, 0], 8).unwrap();
            assert!(!rejected.admitted);
            assert_eq!(rejected.retry_after, Some(StdDuration::from_secs(1)));
            assert!(decode_token_refresh_bucket_decision(&[2, 0, 0], 8).is_err());
            assert!(decode_token_refresh_bucket_decision(&[1, 1, 0], 8).is_err());
            assert!(decode_token_refresh_bucket_decision(&[0, 0, 0], 8).is_err());
        }
    }

    #[test]
    fn token_refresh_redis_contract_stays_secret_free_and_bounded_for_five_rounds() {
        for round in 1..=5 {
            let identity = [round as u8; 32];
            let encoded = refresh_identity_hex(&identity);
            assert_eq!(encoded.len(), 64);
            assert!(encoded.bytes().all(|byte| byte.is_ascii_hexdigit()));
            for script in [
                TOKEN_REFRESH_BEGIN_SCRIPT,
                TOKEN_REFRESH_COMPLETE_FAILURE_SCRIPT,
                TOKEN_REFRESH_COMPLETE_SUCCESS_SCRIPT,
                TOKEN_REFRESH_ACK_HEALTH_SCRIPT,
                TOKEN_REFRESH_BUCKET_SCRIPT,
            ] {
                assert!(!script.contains("refresh_token"));
                assert!(!script.contains("client_secret"));
                assert!(!script.contains("response_body"));
                assert!(!script.contains("endpoint"));
            }
        }
    }

    async fn initialize_test_external_pool_coordinator(store: &RedisStore) {
        assert!(matches!(
            store
                .install_external_pool_coordinator_guard(
                    TEST_EXTERNAL_POOL_COORDINATOR_EPOCH,
                    StdDuration::ZERO,
                )
                .await
                .unwrap(),
            ExternalPoolCoordinatorGuardState::Ready { .. }
        ));
    }

    #[tokio::test]
    async fn redis_dead_instance_leases_are_reclaimed_by_heartbeat_not_by_idle_age() {
        let Some(config) = test_config() else {
            eprintln!("跳过 Redis 集成测试：未设置 KIRO_RS_TEST_REDIS_URL");
            return;
        };
        let store = RedisStore::connect(&config).await.unwrap();
        let max_age = Some(StdDuration::from_secs(900));
        let acquire = |credential_id: u64, lease_id: u64, owner: &'static str| {
            let store = &store;
            async move {
                store
                    .acquire_dispatch_lease_owned(
                        credential_id,
                        lease_id,
                        3,
                        0,
                        1,
                        max_age,
                        "api",
                        Some(owner),
                    )
                    .await
                    .unwrap()
                    .expect("slot available")
            }
        };
        store
            .heartbeat_scheduler_instance("alive", StdDuration::from_secs(30))
            .await
            .unwrap();
        store
            .heartbeat_scheduler_instance("killed", StdDuration::from_millis(1000))
            .await
            .unwrap();
        acquire(7, 1, "alive").await;
        acquire(7, 2, "killed").await;
        acquire(8, 3, "killed").await;
        assert_eq!(
            store
                .touch_instance_in_flight_leases("killed", &[2, 3])
                .await
                .unwrap(),
            2
        );

        // The killed instance's heartbeat expires; its leases go, the live instance's stay.
        tokio::time::sleep(StdDuration::from_millis(1200)).await;
        let (dead, released, alive_others) =
            store.reclaim_dead_instance_leases("alive").await.unwrap();
        assert_eq!((dead, released, alive_others), (1, 2, 0));
        let states = store
            .scheduler_state_for_credentials(&[7, 8])
            .await
            .unwrap();
        assert_eq!(states[&7].in_flight_leases.len(), 1);
        assert_eq!(states[&7].in_flight_leases[0].id, 1);
        assert!(
            states
                .get(&8)
                .is_none_or(|state| state.in_flight_leases.is_empty())
        );
        assert_eq!(
            store.reclaim_dead_instance_leases("alive").await.unwrap(),
            (0, 0, 0)
        );

        // A normal release also drops the ownership entry, so it is not released twice.
        assert!(
            store
                .release_in_flight_lease_and_publish_wakeup(7, 1, false, "", Some("alive"))
                .await
                .unwrap()
        );
        acquire(9, 4, "alive").await;
        // Shutdown releases whatever the instance still owns.
        assert_eq!(
            store
                .release_instance_in_flight_leases("alive")
                .await
                .unwrap(),
            1
        );
        let states = store
            .scheduler_state_for_credentials(&[7, 9])
            .await
            .unwrap();
        assert!(
            states
                .values()
                .all(|state| state.in_flight_leases.is_empty())
        );
    }

    #[test]
    fn model_identity_redis_query_matcher_retains_exact_historical_aliases() {
        let mut record = usage_record(
            "model-identity",
            UsageRecordStatus::Success,
            UsageSource::UpstreamMetadata,
            0,
            0.0,
            1,
        );
        record.model = "claude-opus-4.5".to_string();
        for model in ["claude-opus-4-5", "claude-opus-4.5"] {
            assert!(usage_record_matches_query(
                &record,
                &UsageRecordQuery {
                    model: Some(model.to_string()),
                    ..Default::default()
                }
            ));
        }
        assert!(!usage_record_matches_query(
            &record,
            &UsageRecordQuery {
                model: Some("claude-opus-4-6".to_string()),
                ..Default::default()
            }
        ));
    }

    fn test_config() -> Option<Config> {
        let url = crate::storage::integration_test_url("KIRO_RS_TEST_REDIS_URL")?;
        let mut config = Config::default();
        config.redis.url = Some(url);
        config.redis.key_prefix = format!("kiro_rs:test:{}", uuid::Uuid::new_v4());
        Some(config)
    }

    fn usage_record(
        id: &str,
        status: UsageRecordStatus,
        source: UsageSource,
        cache_read_input_tokens: i32,
        estimated_cost_usd: f64,
        duration_ms: u64,
    ) -> UsageRecord {
        UsageRecord {
            id: id.to_string(),
            created_at: Utc::now().to_rfc3339(),
            endpoint: "/v1/messages".to_string(),
            stream: status == UsageRecordStatus::Success,
            model: "claude-sonnet-4-5".to_string(),
            requested_max_tokens: None,
            downstream_stop_reason: None,
            upstream_model: None,
            external_outbound_model: None,
            upstream_response_model: None,
            model_resolution_source: None,
            model_resolution_note: None,
            conversation_id: Some("redis-dashboard-session".to_string()),
            request_api_key_id: Some("request-key-redis".to_string()),
            credential_id: Some(if status == UsageRecordStatus::Success {
                7
            } else {
                8
            }),
            credential_label: Some(if status == UsageRecordStatus::Success {
                "success@example.com".to_string()
            } else {
                "error@example.com".to_string()
            }),
            status,
            usage_source: source,
            raw_usage: None,
            total_input_tokens: 100,
            compat_input_tokens: 90,
            billable_input_tokens: 95,
            output_tokens: 20,
            cache_read_input_tokens,
            cache_creation_input_tokens: 5,
            cache_creation_5m_input_tokens: 5,
            cache_creation_1h_input_tokens: 0,
            estimated_cost_usd,
            original_cost_usd: estimated_cost_usd,
            kiro_metering_usage: 0.0,
            pricing_available: status == UsageRecordStatus::Success,
            pricing_model: Some("claude-sonnet-4-5".to_string()),
            duration_ms,
            first_token_latency_ms: Some(duration_ms / 2),
            response_latency_ms: Some(duration_ms),
            latency_trace: None,
            simulated: source.is_simulated(),
            sticky_bound: status == UsageRecordStatus::Success,
            fallback_from_sticky: status != UsageRecordStatus::Success,
            credential_attempts: Vec::new(),
            route_kind: None,
            route_subtype: None,
            fallback_reason: None,
            direct_policy_reason: None,
            local_attempted: None,
            local_preflight: None,
            external_pool_id: None,
            external_pool_name: None,
            external_attempts: Vec::new(),
            usage_projection_applied: None,
            external_pool_billing: None,
            error_type: (status != UsageRecordStatus::Success).then(|| "rate_limit".to_string()),
            error_message: (status != UsageRecordStatus::Success).then(|| "429".to_string()),
            error_detail: None,
            error_status_code: (status != UsageRecordStatus::Success).then_some(429),
            error_source: (status != UsageRecordStatus::Success)
                .then(|| "local_account".to_string()),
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

    fn assert_f64_close(actual: f64, expected: f64) {
        assert!(
            (actual - expected).abs() < 0.000_000_001,
            "expected {expected}, got {actual}"
        );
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

    async fn run_isolated_redis_fixture<F, Fut>(body: F)
    where
        F: FnOnce(Arc<RedisStore>) -> Fut,
        Fut: Future<Output = ()>,
    {
        let Some(config) = test_config() else {
            eprintln!("跳过 Redis 集成测试：未设置 KIRO_RS_TEST_REDIS_URL");
            return;
        };

        let store = Arc::new(RedisStore::connect(&config).await.unwrap());
        let outcome = AssertUnwindSafe(body(store.clone())).catch_unwind().await;
        let cleanup = store.delete_pattern_bounded("*", None).await.unwrap();
        assert!(
            !cleanup.cancelled,
            "isolated Redis fixture cleanup was cancelled"
        );
        assert!(
            !cleanup.pass_limit_reached,
            "isolated Redis fixture cleanup did not converge"
        );
        assert_eq!(
            redis_matching_key_count(&store, "*").await,
            0,
            "isolated Redis fixture must remove its unique namespace"
        );
        if let Err(payload) = outcome {
            std::panic::resume_unwind(payload);
        }
    }

    async fn clear_usage_derived_cache_invalidation_for_test(store: &RedisStore) {
        let mut manager = store.manager.clone();
        let _: usize = manager
            .del(store.key(USAGE_DERIVED_CACHE_INVALIDATED_KEY))
            .await
            .unwrap();
    }

    fn refresh_test_failure() -> RedisRefreshFailure {
        RedisRefreshFailure {
            stage: RedisRefreshFailureStage::ResponseStatus,
            kind: RedisRefreshFailureKind::RateLimited,
            status: Some(429),
            retry_after: Some(StdDuration::from_secs(1)),
            send_committed: true,
            health_action_required: true,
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

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn token_refresh_redis_concurrent_begin_elects_one_leader_for_five_rounds() {
        run_isolated_redis_fixture(|store| async move {
            const CALLERS: usize = 16;
            for round in 1_u64..=5 {
                let credential_id = 10_000 + round;
                let identity = [round as u8; 32];
                let barrier = Arc::new(tokio::sync::Barrier::new(CALLERS));
                let calls = (0..CALLERS)
                    .map(|_| {
                        let store = store.clone();
                        let barrier = barrier.clone();
                        tokio::spawn(async move {
                            barrier.wait().await;
                            store
                                .begin_token_refresh(credential_id, identity, false)
                                .await
                        })
                    })
                    .collect::<Vec<_>>();

                let mut leader = None;
                let mut waiters = 0;
                for result in join_all(calls).await {
                    match result
                        .expect("token refresh begin task must not panic")
                        .expect("token refresh begin must succeed")
                    {
                        RedisRefreshBegin::Leader(lease) => {
                            assert!(leader.replace(lease).is_none(), "round {round}");
                        }
                        RedisRefreshBegin::Wait {
                            generation,
                            poll_after,
                        } => {
                            assert_eq!(generation, Some(1), "round {round}");
                            assert!(
                                (StdDuration::from_millis(1)
                                    ..=StdDuration::from_millis(TOKEN_REFRESH_POLL_AFTER_MS))
                                    .contains(&poll_after),
                                "round {round}: {poll_after:?}"
                            );
                            waiters += 1;
                        }
                        other => panic!("round {round}: unexpected begin result {other:?}"),
                    }
                }

                let leader = leader.expect("one caller must own the refresh lease");
                assert_eq!(waiters, CALLERS - 1, "round {round}");
                assert!(store.cancel_token_refresh(&leader).await.unwrap());
            }
        })
        .await;
    }

    #[tokio::test]
    async fn token_refresh_redis_failure_replay_health_claim_and_identity_are_fenced_for_five_rounds()
     {
        run_isolated_redis_fixture(|store| async move {
            for round in 1_u64..=5 {
                let credential_id = 20_000 + round;
                let identity = [round as u8; 32];
                let leader = match store
                    .begin_token_refresh(credential_id, identity, false)
                    .await
                    .unwrap()
                {
                    RedisRefreshBegin::Leader(lease) => lease,
                    other => panic!("round {round}: expected leader, got {other:?}"),
                };
                let committed = store
                    .complete_token_refresh_failure(&leader, &refresh_test_failure(), false)
                    .await
                    .unwrap()
                    .expect("current leader must commit its failure");
                assert_eq!(committed.outcome.generation, leader.generation);
                assert!(committed.health_claim.is_none());

                let (replayed_generation, claim) = match store
                    .begin_token_refresh(credential_id, identity, true)
                    .await
                    .unwrap()
                {
                    RedisRefreshBegin::Replay {
                        outcome,
                        health_claim,
                    } => {
                        assert_eq!(outcome.failure, refresh_test_failure(), "round {round}");
                        (outcome.generation, health_claim.expect("first replayer claims health"))
                    }
                    other => panic!("round {round}: expected failure replay, got {other:?}"),
                };
                assert_eq!(replayed_generation, leader.generation);
                assert!(
                    store
                        .ack_token_refresh_health_claim(credential_id, &claim)
                        .await
                        .unwrap(),
                    "round {round}: first consume must apply"
                );
                assert!(
                    !store
                        .ack_token_refresh_health_claim(credential_id, &claim)
                        .await
                        .unwrap(),
                    "round {round}: a health claim is consumed at most once"
                );
                match store
                    .begin_token_refresh(credential_id, identity, true)
                    .await
                    .unwrap()
                {
                    RedisRefreshBegin::Replay {
                        outcome,
                        health_claim,
                    } => {
                        assert_eq!(outcome.generation, leader.generation);
                        assert!(health_claim.is_none(), "round {round}");
                    }
                    other => panic!("round {round}: expected replay after ack, got {other:?}"),
                }

                let replacement_identity = [round as u8 + 32; 32];
                let replacement = match store
                    .begin_token_refresh(credential_id, replacement_identity, true)
                    .await
                    .unwrap()
                {
                    RedisRefreshBegin::Leader(lease) => lease,
                    other => panic!(
                        "round {round}: a different identity must not replay the old failure: {other:?}"
                    ),
                };
                assert!(replacement.generation > leader.generation, "round {round}");
                assert!(store.cancel_token_refresh(&replacement).await.unwrap());
            }
        })
        .await;
    }

    #[tokio::test]
    async fn token_refresh_observed_waiter_replays_same_failed_generation_after_retry_window_for_five_rounds()
     {
        run_isolated_redis_fixture(|store| async move {
            for round in 1_u64..=5 {
                let credential_id = 25_000 + round;
                let identity = [round as u8 + 48; 32];
                let leader = match store
                    .begin_token_refresh(credential_id, identity, false)
                    .await
                    .unwrap()
                {
                    RedisRefreshBegin::Leader(lease) => lease,
                    other => panic!("round {round}: expected leader, got {other:?}"),
                };
                let failure = RedisRefreshFailure {
                    stage: RedisRefreshFailureStage::ResponseStatus,
                    kind: RedisRefreshFailureKind::UpstreamUnavailable,
                    status: Some(500),
                    retry_after: None,
                    send_committed: true,
                    health_action_required: false,
                };
                let committed = store
                    .complete_token_refresh_failure(&leader, &failure, false)
                    .await
                    .unwrap()
                    .expect("current leader must commit its failure");
                assert_eq!(committed.outcome.generation, leader.generation);

                let mut manager = store.scheduler_capacity_manager();
                let updated: i64 = redis::cmd("HSET")
                    .arg(store.key(scheduler_refresh_outcome_key(credential_id)))
                    .arg("retry_at_ms")
                    .arg("1")
                    .query_async(&mut manager)
                    .await
                    .unwrap();
                assert!(updated <= 1, "round {round}: Redis HSET reply changed");
                let deleted: i64 = redis::cmd("DEL")
                    .arg(store.key(scheduler_refresh_lock_key(credential_id)))
                    .query_async(&mut manager)
                    .await
                    .unwrap();
                assert_eq!(deleted, 1, "round {round}: failure fence must exist");

                match store
                    .begin_token_refresh_after_observed_generation(
                        credential_id,
                        identity,
                        false,
                        Some(leader.generation),
                    )
                    .await
                    .unwrap()
                {
                    RedisRefreshBegin::Replay { outcome, .. } => {
                        assert_eq!(outcome.generation, leader.generation, "round {round}");
                        assert_eq!(outcome.failure.kind, failure.kind, "round {round}");
                    }
                    other => panic!(
                        "round {round}: a waiter that observed generation {} must replay that wave, got {other:?}",
                        leader.generation
                    ),
                }

                let replacement = match store
                    .begin_token_refresh(credential_id, identity, false)
                    .await
                    .unwrap()
                {
                    RedisRefreshBegin::Leader(lease) => lease,
                    other => panic!(
                        "round {round}: a fresh caller without observed generation may retry, got {other:?}"
                    ),
                };
                assert!(replacement.generation > leader.generation, "round {round}");
                assert!(store.cancel_token_refresh(&replacement).await.unwrap());
            }
        })
        .await;
    }

    #[tokio::test]
    async fn token_refresh_redis_stale_leader_cannot_overwrite_success_for_five_rounds() {
        run_isolated_redis_fixture(|store| async move {
            for round in 1_u64..=5 {
                let credential_id = 30_000 + round;
                let identity = [round as u8 + 64; 32];
                let stale = match store
                    .begin_token_refresh(credential_id, identity, false)
                    .await
                    .unwrap()
                {
                    RedisRefreshBegin::Leader(lease) => lease,
                    other => panic!("round {round}: expected first leader, got {other:?}"),
                };

                let mut manager = store.scheduler_capacity_manager();
                let removed: i64 = redis::cmd("DEL")
                    .arg(store.key(scheduler_refresh_lock_key(credential_id)))
                    .query_async(&mut manager)
                    .await
                    .unwrap();
                assert_eq!(removed, 1, "round {round}: simulate lease expiry");

                let current = match store
                    .begin_token_refresh(credential_id, identity, false)
                    .await
                    .unwrap()
                {
                    RedisRefreshBegin::Leader(lease) => lease,
                    other => panic!("round {round}: expected replacement leader, got {other:?}"),
                };
                assert!(current.generation > stale.generation, "round {round}");
                assert!(
                    !store
                        .complete_token_refresh_success(&stale, 900 + round)
                        .await
                        .unwrap(),
                    "round {round}: stale success must be rejected"
                );
                assert!(
                    store
                        .complete_token_refresh_failure(&stale, &refresh_test_failure(), true)
                        .await
                        .unwrap()
                        .is_none(),
                    "round {round}: stale failure must be rejected"
                );

                let storage_revision = 1_000 + round;
                assert!(
                    store
                        .complete_token_refresh_success(&current, storage_revision)
                        .await
                        .unwrap(),
                    "round {round}: current leader must commit success"
                );
                assert!(
                    !store
                        .complete_token_refresh_success(&stale, 2_000 + round)
                        .await
                        .unwrap(),
                    "round {round}: stale success cannot overwrite committed success"
                );
                assert!(
                    store
                        .complete_token_refresh_failure(&stale, &refresh_test_failure(), true)
                        .await
                        .unwrap()
                        .is_none(),
                    "round {round}: stale failure cannot overwrite committed success"
                );
                assert!(matches!(
                    store
                        .begin_token_refresh(credential_id, identity, true)
                        .await
                        .unwrap(),
                    RedisRefreshBegin::Succeeded {
                        generation,
                        storage_revision: revision,
                    } if generation == current.generation && revision == storage_revision
                ));
            }
        })
        .await;
    }

    #[tokio::test]
    async fn token_refresh_redis_cancel_before_send_allows_immediate_new_leader_for_five_rounds() {
        run_isolated_redis_fixture(|store| async move {
            for round in 1_u64..=5 {
                let credential_id = 40_000 + round;
                let identity = [round as u8 + 96; 32];
                let cancelled = match store
                    .begin_token_refresh(credential_id, identity, false)
                    .await
                    .unwrap()
                {
                    RedisRefreshBegin::Leader(lease) => lease,
                    other => panic!("round {round}: expected cancellable leader, got {other:?}"),
                };
                assert!(store.cancel_token_refresh(&cancelled).await.unwrap());

                let replacement = match store
                    .begin_token_refresh(credential_id, identity, false)
                    .await
                    .unwrap()
                {
                    RedisRefreshBegin::Leader(lease) => lease,
                    other => panic!(
                        "round {round}: pre-send cancellation must immediately release leadership: {other:?}"
                    ),
                };
                assert_ne!(replacement.owner, cancelled.owner, "round {round}");
                assert!(!store.cancel_token_refresh(&cancelled).await.unwrap());
                assert!(store.cancel_token_refresh(&replacement).await.unwrap());
            }
        })
        .await;
    }

    #[tokio::test]
    async fn token_refresh_redis_bucket_ttl_refill_and_version_switch_hold_for_five_rounds() {
        run_isolated_redis_fixture(|store| async move {
            for round in 1_u64..=5 {
                store.del(token_refresh_bucket_key()).await.unwrap();
                let slow_version = 50_000 + round;
                let first = store
                    .reserve_token_refresh_send(1, 2, slow_version)
                    .await
                    .unwrap();
                let second = store
                    .reserve_token_refresh_send(1, 2, slow_version)
                    .await
                    .unwrap();
                let exhausted = store
                    .reserve_token_refresh_send(1, 2, slow_version)
                    .await
                    .unwrap();
                assert!(first.admitted, "round {round}");
                assert!(second.admitted, "round {round}");
                assert!(!exhausted.admitted, "round {round}");
                assert!(
                    exhausted.retry_after.is_some_and(|delay| {
                        (StdDuration::from_secs(55)..=StdDuration::from_secs(60)).contains(&delay)
                    }),
                    "round {round}: {:?}",
                    exhausted.retry_after
                );

                let mut manager = store.scheduler_capacity_manager();
                let slow_ttl: i64 = redis::cmd("PTTL")
                    .arg(store.key(token_refresh_bucket_key()))
                    .query_async(&mut manager)
                    .await
                    .unwrap();
                let expected_slow_ttl = token_refresh_bucket_ttl_ms(1, 2) as i64;
                assert!(
                    (expected_slow_ttl - 10_000..=expected_slow_ttl).contains(&slow_ttl),
                    "round {round}: slow bucket TTL {slow_ttl} outside expected bound"
                );

                let fast_version_a = 60_000 + round;
                let switched = store
                    .reserve_token_refresh_send(6_000, 1, fast_version_a)
                    .await
                    .unwrap();
                assert!(
                    !switched.admitted,
                    "round {round}: a version switch must not retroactively refill"
                );
                tokio::time::sleep(StdDuration::from_millis(20)).await;
                assert!(
                    store
                        .reserve_token_refresh_send(6_000, 1, fast_version_a)
                        .await
                        .unwrap()
                        .admitted,
                    "round {round}: same-version elapsed time must refill"
                );

                tokio::time::sleep(StdDuration::from_millis(20)).await;
                let fast_version_b = 70_000 + round;
                assert!(
                    !store
                        .reserve_token_refresh_send(6_000, 1, fast_version_b)
                        .await
                        .unwrap()
                        .admitted,
                    "round {round}: the new version must discard elapsed-time refill"
                );
                tokio::time::sleep(StdDuration::from_millis(20)).await;
                assert!(
                    store
                        .reserve_token_refresh_send(6_000, 1, fast_version_b)
                        .await
                        .unwrap()
                        .admitted,
                    "round {round}: the new version must refill after its own timestamp"
                );

                let fast_ttl: i64 = redis::cmd("PTTL")
                    .arg(store.key(token_refresh_bucket_key()))
                    .query_async(&mut manager)
                    .await
                    .unwrap();
                let expected_fast_ttl = token_refresh_bucket_ttl_ms(6_000, 1) as i64;
                assert!(
                    (expected_fast_ttl - 5_000..=expected_fast_ttl).contains(&fast_ttl),
                    "round {round}: fast bucket TTL {fast_ttl} outside expected bound"
                );
                store.del(token_refresh_bucket_key()).await.unwrap();
            }
        })
        .await;
    }

    #[tokio::test]
    async fn redis_pattern_delete_is_bounded_and_cancellable() {
        let Some(config) = test_config() else {
            eprintln!("跳过 Redis 集成测试：未设置 KIRO_RS_TEST_REDIS_URL");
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

    #[tokio::test]
    async fn redis_json_round_trip_and_delete() {
        let Some(config) = test_config() else {
            eprintln!("跳过 Redis 集成测试：未设置 KIRO_RS_TEST_REDIS_URL");
            return;
        };

        let store = RedisStore::connect(&config).await.unwrap();
        let value = CachedValue {
            value: "ok".to_string(),
        };

        store.set_json("sample", &value, 60).await.unwrap();
        assert_eq!(
            store.get_json::<CachedValue>("sample").await.unwrap(),
            Some(value)
        );

        store.del("sample").await.unwrap();
        assert_eq!(store.get_json::<CachedValue>("sample").await.unwrap(), None);
    }

    #[tokio::test]
    async fn redis_usage_summary_and_dashboard_are_materialized() {
        let Some(config) = test_config() else {
            eprintln!("跳过 Redis 集成测试：未设置 KIRO_RS_TEST_REDIS_URL");
            return;
        };

        let store = RedisStore::connect(&config).await.unwrap();
        store.clear_usage_summary().await.unwrap();

        let mut success = usage_record(
            "redis-usage-success",
            UsageRecordStatus::Success,
            UsageSource::UpstreamMetadata,
            1_000,
            0.10,
            20,
        );
        success.kiro_metering_usage = 1.25;
        let mut external = usage_record(
            "redis-usage-external",
            UsageRecordStatus::Success,
            UsageSource::UpstreamMetadata,
            0,
            0.42,
            30,
        );
        external.kiro_metering_usage = 2.50;
        external.route_kind = Some(UsageRouteKind::ExternalPool);
        external.route_subtype = Some(UsageRouteSubtype::ExternalFallbackAfterLocalAttempts);
        external.credential_id = None;
        external.credential_label = None;
        external.external_pool_id = Some(42);
        external.external_pool_name = Some("backup-a".to_string());
        external.external_pool_billing = Some(ExternalPoolBilling {
            request_input_tokens: None,
            upstream_response_model: None,
            raw_cost_usage: ExternalPoolUsageSnapshot::default(),
            raw_usage: ExternalPoolUsageSnapshot::default(),
            shaped_usage: ExternalPoolUsageSnapshot::default(),
            reported_usage: ExternalPoolUsageSnapshot::default(),
            usage_projection_applied: true,
            raw_cost_usd: 0.10,
            shaped_cost_usd: 0.20,
            uplifted_cost_usd: 0.42,
            profit_usd: 0.32,
            reported_cost_usd: 0.42,
            billable_cost_usd: 0.42,
            cost_floor_delta_usd: 0.0,
            cost_floor_applied: false,
            pricing_available: true,
            pricing_model: Some("claude-sonnet-4-5".to_string()),
            raw_usage_source: Default::default(),
            usage_projection_mode: "current_path_policy".to_string(),
            stream_response_mode: None,
            usage_estimated: false,
            usage_estimate_reason: None,
            usage_candidate_path: None,
            body_usage_projection_applied: true,
        });
        let mut error = usage_record(
            "redis-usage-error",
            UsageRecordStatus::Error,
            UsageSource::LocalPromptCache,
            100,
            0.20,
            50,
        );
        error.kiro_metering_usage = 3.75;
        error.request_api_key_id = Some("request-key-error".to_string());

        store.record_usage_summary(&success).await.unwrap();
        store.record_usage_summary(&external).await.unwrap();
        store.record_usage_summary(&error).await.unwrap();
        store.record_usage_summary(&error).await.unwrap();

        let summary = store.usage_summary(500).await.unwrap().unwrap();
        assert_eq!(summary.total_requests, 3);
        assert_eq!(summary.success_requests, 2);
        assert_eq!(summary.error_requests, 1);
        assert_eq!(summary.high_cache_requests, 1);
        assert_eq!(summary.total_input_tokens, 300);
        assert_f64_close(summary.total_kiro_metering_usage, 7.50);
        assert_eq!(summary.realtime.requests, 3);
        assert_eq!(summary.realtime.success_requests, 2);
        assert_eq!(summary.realtime.error_requests, 1);
        assert_eq!(summary.realtime.rpm, 3.0);
        assert_eq!(summary.realtime.success_rpm, 2.0);
        assert_eq!(summary.realtime.error_rpm, 1.0);
        assert_eq!(summary.top_credentials.len(), 2);

        let dashboard = store
            .usage_dashboard(Some("UTC"), 500)
            .await
            .unwrap()
            .unwrap();
        let (_, _, windows_only) = store
            .usage_dashboard_windows_only(Some("UTC"), 500)
            .await
            .unwrap()
            .unwrap();
        let last24h = dashboard
            .windows
            .iter()
            .find(|window| window.key == "last24h")
            .unwrap();
        let last24h_windows_only = windows_only
            .iter()
            .find(|window| window.key == "last24h")
            .unwrap();
        assert_eq!(last24h.summary.total_requests, 3);
        assert_eq!(last24h_windows_only.summary.total_requests, 3);
        assert_eq!(
            last24h_windows_only
                .summary
                .external_pool_billing_by_pool
                .len(),
            1
        );
        assert_eq!(last24h.summary.success_requests, 2);
        assert_eq!(last24h.summary.error_requests, 1);
        assert_eq!(last24h.summary.high_cache_requests, 1);
        assert_f64_close(last24h.summary.total_kiro_metering_usage, 7.50);
        assert_eq!(last24h.summary.p95_duration_ms, 50);
        assert_eq!(last24h.summary.external_pool_billing.requests, 1);
        assert_f64_close(last24h.summary.external_pool_billing.raw_cost_usd, 0.10);
        assert_f64_close(
            last24h.summary.external_pool_billing.uplifted_cost_usd,
            0.42,
        );
        assert_f64_close(last24h.summary.external_pool_billing.profit_usd, 0.32);
        assert_eq!(last24h.summary.external_pool_billing_by_pool.len(), 1);
        let pool_billing = &last24h.summary.external_pool_billing_by_pool[0];
        assert_eq!(pool_billing.pool_id, 42);
        assert_eq!(pool_billing.pool_name, "backup-a");
        assert_eq!(pool_billing.requests, 1);
        assert_f64_close(pool_billing.raw_cost_usd, 0.10);
        assert_f64_close(pool_billing.uplifted_cost_usd, 0.42);
        assert_f64_close(pool_billing.profit_usd, 0.32);
        assert_eq!(last24h.summary.status_breakdown.len(), 2);
        assert!(
            last24h
                .summary
                .usage_source_breakdown
                .iter()
                .any(|item| item.key == "local_prompt_cache")
        );
        assert_eq!(dashboard.top.models[0].requests, 3);
        assert_f64_close(dashboard.top.models[0].total_kiro_metering_usage, 7.50);
        assert_eq!(dashboard.top.errors[0].key, "rate_limit");
        assert!(
            dashboard
                .series
                .hourly_24h
                .iter()
                .any(|point| point.requests == 3
                    && (point.total_kiro_metering_usage - 7.50).abs() < 1e-12)
        );

        let records = store
            .usage_records_page(UsageRecordQuery::default(), 1, 10)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(records.records.len(), 3);
        assert!(!records.has_next);

        let filtered = store
            .usage_records_page(
                UsageRecordQuery {
                    status: Some(UsageRecordStatus::Error),
                    ..Default::default()
                },
                1,
                10,
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(filtered.records.len(), 1);
        assert_eq!(filtered.records[0].id, "redis-usage-error");

        let request_key_filtered = store
            .usage_records_page(
                UsageRecordQuery {
                    request_api_key_id: Some("request-key-error".to_string()),
                    ..Default::default()
                },
                1,
                10,
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(request_key_filtered.records.len(), 1);
        assert_eq!(request_key_filtered.records[0].id, "redis-usage-error");

        store.clear_usage_summary().await.unwrap();
        assert!(store.usage_summary(500).await.unwrap().is_none());
        assert!(
            store
                .usage_dashboard(Some("UTC"), 500)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            store
                .usage_records_page(UsageRecordQuery::default(), 1, 10)
                .await
                .unwrap()
                .is_none()
        );
    }

    async fn assert_redis_usage_cleanup_authorities_empty(store: &RedisStore, context: &str) {
        assert!(
            store.usage_summary(500).await.unwrap().is_none(),
            "{context}: summary"
        );
        assert!(
            store
                .usage_dashboard(Some("UTC"), 500)
                .await
                .unwrap()
                .is_none(),
            "{context}: dashboard"
        );
        assert!(
            store
                .usage_records_page(UsageRecordQuery::default(), 1, 10)
                .await
                .unwrap()
                .is_none(),
            "{context}: detail snapshots"
        );
    }

    #[tokio::test]
    async fn redis_cleanup_watermark_rejects_old_and_accepts_new_for_three_rounds() {
        let Some(config) = test_config() else {
            eprintln!("跳过 Redis 集成测试：未设置 KIRO_RS_TEST_REDIS_URL");
            return;
        };
        let store = RedisStore::connect(&config).await.unwrap();
        store.clear_usage_summary().await.unwrap();

        for round in 0..3 {
            let mut old = usage_record(
                &format!("redis-cleanup-old-round-{round}"),
                UsageRecordStatus::Success,
                UsageSource::UpstreamMetadata,
                600,
                0.1,
                20,
            );
            old.created_at = Utc::now().to_rfc3339();
            store.reset_usage_summary_write_round_trips();
            assert!(store.record_usage_summary(&old).await.unwrap());
            assert_eq!(
                store.usage_summary_write_round_trips(),
                1,
                "round {round}: snapshot, aggregate and seen marker share one Lua RTT"
            );

            tokio::time::sleep(StdDuration::from_millis(2)).await;
            let cutoff = Utc::now();
            store.advance_usage_cleanup_watermark(cutoff).await.unwrap();
            store.clear_usage_summary().await.unwrap();

            store.reset_usage_summary_write_round_trips();
            assert!(!store.record_usage_summary(&old).await.unwrap());
            assert_eq!(
                store.usage_summary_write_round_trips(),
                1,
                "round {round}: an old replay is rejected by the combined Lua RTT"
            );
            assert_redis_usage_cleanup_authorities_empty(
                &store,
                &format!("old replay round {round}"),
            )
            .await;

            let mut new = usage_record(
                &format!("redis-cleanup-new-round-{round}"),
                UsageRecordStatus::Success,
                UsageSource::UpstreamMetadata,
                600,
                0.1,
                20,
            );
            new.created_at = Utc::now().to_rfc3339();
            store.reset_usage_summary_write_round_trips();
            assert!(store.record_usage_summary(&new).await.unwrap());
            assert_eq!(store.usage_summary_write_round_trips(), 1, "round {round}");
            assert_eq!(
                store
                    .usage_summary(500)
                    .await
                    .unwrap()
                    .unwrap()
                    .total_requests,
                1,
                "round {round}: newer usage remains visible"
            );
            store.clear_usage_summary().await.unwrap();
        }
    }

    #[tokio::test]
    async fn redis_cleanup_watermark_is_shared_across_two_instances_for_three_rounds() {
        let Some(config) = test_config() else {
            eprintln!("跳过 Redis 集成测试：未设置 KIRO_RS_TEST_REDIS_URL");
            return;
        };
        let store_a = RedisStore::connect(&config).await.unwrap();
        let store_b = RedisStore::connect(&config).await.unwrap();
        store_a.clear_usage_summary().await.unwrap();

        for round in 0..3 {
            let mut old = usage_record(
                &format!("redis-two-instance-old-round-{round}"),
                UsageRecordStatus::Success,
                UsageSource::UpstreamMetadata,
                100,
                0.1,
                20,
            );
            old.created_at = Utc::now().to_rfc3339();
            tokio::time::sleep(StdDuration::from_millis(2)).await;
            let cutoff = Utc::now();
            store_a
                .advance_usage_cleanup_watermark(cutoff)
                .await
                .unwrap();
            store_a.clear_usage_summary().await.unwrap();

            store_b.reset_usage_summary_write_round_trips();
            assert!(
                !store_b.record_usage_summary(&old).await.unwrap(),
                "round {round}: instance B must honor instance A's watermark"
            );
            assert_eq!(
                store_b.usage_summary_write_round_trips(),
                1,
                "round {round}"
            );
            assert_redis_usage_cleanup_authorities_empty(
                &store_b,
                &format!("two instance round {round}"),
            )
            .await;
        }
    }

    #[tokio::test]
    async fn redis_guarded_summary_commit_closes_midflight_cleanup_race_for_three_rounds() {
        let Some(config) = test_config() else {
            eprintln!("跳过 Redis 集成测试：未设置 KIRO_RS_TEST_REDIS_URL");
            return;
        };
        let store = RedisStore::connect(&config).await.unwrap();
        store.clear_usage_summary().await.unwrap();

        for round in 0..3 {
            let mut old = usage_record(
                &format!("redis-midflight-old-round-{round}"),
                UsageRecordStatus::Success,
                UsageSource::UpstreamMetadata,
                100,
                0.1,
                20,
            );
            old.created_at = Utc::now().to_rfc3339();
            let created_at = DateTime::parse_from_rfc3339(&old.created_at)
                .unwrap()
                .with_timezone(&Utc);
            assert!(
                store
                    .record_usage_record_snapshot(&old, created_at)
                    .await
                    .unwrap(),
                "round {round}: snapshot starts before cleanup"
            );

            tokio::time::sleep(StdDuration::from_millis(2)).await;
            let cutoff = Utc::now();
            store.advance_usage_cleanup_watermark(cutoff).await.unwrap();
            store.clear_usage_summary().await.unwrap();

            let totals_key = store.key(USAGE_SUMMARY_TOTALS_KEY);
            let mut guarded = GuardedUsagePipeline::default();
            guarded
                .cmd("HINCRBY")
                .arg(&totals_key)
                .arg("total_requests")
                .arg(1i64);
            let mut manager = store.manager.clone();
            let (accepted, _) = guarded
                .query_guarded(
                    &mut manager,
                    &store.key(USAGE_CLEANUP_WATERMARK_KEY),
                    &store.key(USAGE_DERIVED_CACHE_INVALIDATED_KEY),
                    created_at.timestamp_micros(),
                    0,
                )
                .await
                .unwrap();
            assert!(
                !accepted,
                "round {round}: a pre-cleanup snapshot cannot commit summary after cleanup"
            );
            assert_redis_usage_cleanup_authorities_empty(
                &store,
                &format!("midflight round {round}"),
            )
            .await;
        }
    }

    #[tokio::test]
    async fn redis_usage_summary_cache_read_cardinality_is_hard_capped_for_five_rounds() {
        run_isolated_redis_fixture(|store| async move {
            const TEST_BUCKET_LIMIT: usize = 8;

            for round in 1..=5 {
                store.clear_usage_summary().await.unwrap();
                clear_usage_derived_cache_invalidation_for_test(&store).await;
                for bucket in 0..TEST_BUCKET_LIMIT {
                let record = usage_record(
                    &format!("redis-cache-cardinality-{round}-{bucket}"),
                    UsageRecordStatus::Success,
                    UsageSource::UpstreamMetadata,
                    bucket as i32,
                    0.01,
                    20,
                );
                assert!(
                    store
                        .record_usage_summary_with_cache_read_limit(&record, TEST_BUCKET_LIMIT)
                        .await
                        .unwrap(),
                    "round {round}, bucket {bucket}"
                );
                }

            let overflow = usage_record(
                &format!("redis-cache-cardinality-{round}-overflow"),
                UsageRecordStatus::Success,
                UsageSource::UpstreamMetadata,
                TEST_BUCKET_LIMIT as i32,
                0.01,
                20,
            );
            assert!(
                !store
                    .record_usage_summary_with_cache_read_limit(&overflow, TEST_BUCKET_LIMIT)
                    .await
                    .unwrap(),
                "round {round}: a new exact-token bucket beyond the cap must invalidate the cache"
            );

            let created_at = DateTime::parse_from_rfc3339(&overflow.created_at)
                .unwrap()
                .with_timezone(&Utc);
            let dashboard_key = store.key(usage_dashboard_cache_read_bucket_key(
                usage_dashboard_hour_start(created_at).timestamp(),
            ));
            let mut manager = store.manager.clone();
            let global_fields: usize = manager
                .hlen(store.key(USAGE_SUMMARY_CACHE_READ_KEY))
                .await
                .unwrap();
            let dashboard_fields: usize = manager.hlen(dashboard_key).await.unwrap();
            assert_eq!(global_fields, TEST_BUCKET_LIMIT, "round {round}");
            assert_eq!(dashboard_fields, TEST_BUCKET_LIMIT, "round {round}");
            assert!(
                manager
                    .exists::<_, bool>(store.key(USAGE_DERIVED_CACHE_INVALIDATED_KEY))
                    .await
                    .unwrap(),
                "round {round}"
            );
            assert!(
                store.usage_summary(500).await.unwrap().is_none(),
                "round {round}"
            );
            }
        })
        .await;
    }

    #[tokio::test]
    async fn redis_usage_summary_partial_command_error_never_sets_seen_for_five_rounds() {
        run_isolated_redis_fixture(|store| async move {
            for round in 1..=5 {
                store.clear_usage_summary().await.unwrap();
                clear_usage_derived_cache_invalidation_for_test(&store).await;
                let record = usage_record(
                    &format!("redis-partial-summary-{round}"),
                    UsageRecordStatus::Success,
                    UsageSource::UpstreamMetadata,
                    600,
                    0.01,
                    20,
                );
                let created_at = DateTime::parse_from_rfc3339(&record.created_at)
                    .unwrap()
                    .with_timezone(&Utc);
                let realtime_key = store.key(usage_realtime_bucket_key(created_at.timestamp()));
                let seen_key = store.key(format!(
                    "usage:summary:seen:{}",
                    usage_dimension_hash(&record.id)
                ));
                let totals_key = store.key(USAGE_SUMMARY_TOTALS_KEY);
                let mut manager = store.manager.clone();
                let _: () = redis::cmd("SET")
                    .arg(&realtime_key)
                    .arg("wrong-type")
                    .query_async(&mut manager)
                    .await
                    .unwrap();

                assert!(
                    store.record_usage_summary(&record).await.is_err(),
                    "round {round}: a late WRONGTYPE must fail the derived summary commit"
                );
                assert!(
                    manager
                        .exists::<_, bool>(store.key(USAGE_DERIVED_CACHE_INVALIDATED_KEY))
                        .await
                        .unwrap(),
                    "round {round}"
                );
                assert!(
                    !manager.exists::<_, bool>(&seen_key).await.unwrap(),
                    "round {round}: a partial pipeline must remain retryable"
                );
                assert_eq!(
                    manager
                        .hget::<_, _, Option<i64>>(&totals_key, "total_requests")
                        .await
                        .unwrap(),
                    Some(1),
                    "round {round}: the fixture must fail after at least one derived write"
                );
                assert!(
                    store.usage_summary(500).await.unwrap().is_none(),
                    "round {round}"
                );

                store.clear_usage_summary().await.unwrap();
                clear_usage_derived_cache_invalidation_for_test(&store).await;
                assert!(
                    store.record_usage_summary(&record).await.unwrap(),
                    "round {round}"
                );
                assert_eq!(
                    store
                        .usage_summary(500)
                        .await
                        .unwrap()
                        .unwrap()
                        .total_requests,
                    1,
                    "round {round}: retry after invalidated-cache cleanup counts exactly once"
                );
            }
        })
        .await;
    }

    fn latency_percentile_micros(values: &mut [u64], percentile: f64) -> u64 {
        values.sort_unstable();
        let index = ((values.len().saturating_sub(1)) as f64 * percentile).ceil() as usize;
        values[index.min(values.len().saturating_sub(1))]
    }

    fn process_rss_kib() -> Option<u64> {
        let output = std::process::Command::new("ps")
            .args(["-o", "rss=", "-p", &std::process::id().to_string()])
            .output()
            .ok()?;
        String::from_utf8(output.stdout).ok()?.trim().parse().ok()
    }

    fn open_fd_count() -> Option<usize> {
        std::fs::read_dir("/dev/fd")
            .ok()
            .map(|entries| entries.count())
    }

    async fn dispatch_queue_latency_sample(
        store: &RedisStore,
        round: usize,
        sample_count: usize,
    ) -> Vec<u64> {
        let mut latencies = Vec::with_capacity(sample_count);
        for index in 0..sample_count {
            let lease_id = format!("usage-redis-latency-round-{round}-lease-{index}");
            let started = std::time::Instant::now();
            assert!(
                store
                    .try_enter_dispatch_queue(&lease_id, 10_000, 60)
                    .await
                    .unwrap()
            );
            assert!(store.leave_dispatch_queue(&lease_id).await.unwrap());
            latencies.push(started.elapsed().as_micros() as u64);
        }
        latencies
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    #[ignore = "timing-sensitive: flakes on loaded CI runners; run by the non-blocking 'Timing-sensitive tests' CI job"]
    async fn redis_usage_writer_burst_keeps_scheduler_latency_bounded_for_three_rounds() {
        run_isolated_redis_fixture(|store| async move {
            store.clear_usage_summary().await.unwrap();
            let usage_summary_write_permits = store.usage_summary_write_gate.available_permits();
            let rss_start = process_rss_kib();
            let fd_start = open_fd_count();
            let mut rss_peak = rss_start;
            let mut fd_peak = fd_start;

            for round in 0..3 {
            let mut baseline = dispatch_queue_latency_sample(&store, round, 100).await;
            let baseline_p50 = latency_percentile_micros(&mut baseline, 0.50);
            let baseline_p95 = latency_percentile_micros(&mut baseline, 0.95);
            let baseline_p99 = latency_percentile_micros(&mut baseline, 0.99);

            let start_barrier = Arc::new(tokio::sync::Barrier::new(5));
            let usage_store = store.clone();
            let usage_start_barrier = start_barrier.clone();
            let usage_burst = tokio::spawn(async move {
                let mut workers = Vec::new();
                for worker in 0..4 {
                    let worker_store = usage_store.clone();
                    let worker_start_barrier = usage_start_barrier.clone();
                    workers.push(tokio::spawn(async move {
                        worker_start_barrier.wait().await;
                        let worker_started = std::time::Instant::now();
                        let mut latencies = Vec::with_capacity(25);
                        for index in 0..25 {
                            let record = usage_record(
                                &format!(
                                    "usage-scheduler-latency-round-{round}-worker-{worker}-{index}"
                                ),
                                UsageRecordStatus::Success,
                                UsageSource::UpstreamMetadata,
                                600 + index,
                                0.01,
                                20,
                            );
                            let started = std::time::Instant::now();
                            assert!(worker_store.record_usage_summary(&record).await.unwrap());
                            latencies.push(started.elapsed().as_micros() as u64);
                        }
                        (latencies, worker_started, std::time::Instant::now())
                    }));
                }
                let mut writer_latencies = Vec::with_capacity(100);
                let mut writer_started = None;
                let mut writer_finished = None;
                for worker in workers {
                    let (mut latencies, started, finished) = worker.await.unwrap();
                    writer_latencies.append(&mut latencies);
                    writer_started = Some(
                        writer_started
                            .map(|current: std::time::Instant| current.min(started))
                            .unwrap_or(started),
                    );
                    writer_finished = Some(
                        writer_finished
                            .map(|current: std::time::Instant| current.max(finished))
                            .unwrap_or(finished),
                    );
                }
                let writer_elapsed = writer_finished.unwrap() - writer_started.unwrap();
                (writer_latencies, writer_elapsed)
            });
            let scheduler_store = store.clone();
            let scheduler_start_barrier = start_barrier.clone();
            let scheduler = tokio::spawn(async move {
                scheduler_start_barrier.wait().await;
                dispatch_queue_latency_sample(&scheduler_store, round + 100, 100).await
            });
            let (mut writer_latencies, writer_elapsed) = usage_burst.await.unwrap();
            let mut loaded = scheduler.await.unwrap();
            let writer_p50 = latency_percentile_micros(&mut writer_latencies, 0.50);
            let writer_p95 = latency_percentile_micros(&mut writer_latencies, 0.95);
            let writer_p99 = latency_percentile_micros(&mut writer_latencies, 0.99);
            let writer_throughput_per_sec =
                writer_latencies.len() as f64 / writer_elapsed.as_secs_f64().max(f64::EPSILON);
            let loaded_p50 = latency_percentile_micros(&mut loaded, 0.50);
            let loaded_p95 = latency_percentile_micros(&mut loaded, 0.95);
            let loaded_p99 = latency_percentile_micros(&mut loaded, 0.99);
            let mut recovery = dispatch_queue_latency_sample(&store, round + 200, 100).await;
            let recovery_p50 = latency_percentile_micros(&mut recovery, 0.50);
            let recovery_p95 = latency_percentile_micros(&mut recovery, 0.95);
            let recovery_p99 = latency_percentile_micros(&mut recovery, 0.99);
            let rss_now = process_rss_kib();
            let fd_now = open_fd_count();
            rss_peak = match (rss_peak, rss_now) {
                (Some(previous), Some(current)) => Some(previous.max(current)),
                (previous, None) => previous,
                (None, current) => current,
            };
            fd_peak = match (fd_peak, fd_now) {
                (Some(previous), Some(current)) => Some(previous.max(current)),
                (previous, None) => previous,
                (None, current) => current,
            };
            eprintln!(
                "Redis usage/scheduler round {round}: permits={usage_summary_write_permits} writer_count={} writer_wall_us={} writer_throughput_per_sec={writer_throughput_per_sec:.2} writer_p50_us={writer_p50} writer_p95_us={writer_p95} writer_p99_us={writer_p99} baseline_p50_us={baseline_p50} baseline_p95_us={baseline_p95} baseline_p99_us={baseline_p99} loaded_p50_us={loaded_p50} loaded_p95_us={loaded_p95} loaded_p99_us={loaded_p99} recovery_p50_us={recovery_p50} recovery_p95_us={recovery_p95} recovery_p99_us={recovery_p99} rss_kib={rss_now:?} fd={fd_now:?}",
                writer_latencies.len(),
                writer_elapsed.as_micros(),
            );
            assert!(
                loaded_p99 < 250_000,
                "round {round}: scheduler p99 exceeded the 250ms capacity hot-path budget under usage burst: {loaded_p99}us"
            );
            assert!(
                recovery_p99 < 250_000,
                "round {round}: scheduler p99 did not recover below the 250ms capacity hot-path budget: {recovery_p99}us"
            );
                store.clear_usage_summary().await.unwrap();
            }

            let rss_end = process_rss_kib();
            let fd_end = open_fd_count();
            if let (Some(start), Some(end)) = (rss_start, rss_end) {
                assert!(
                    end <= start.saturating_add(32 * 1024),
                    "usage/scheduler burst RSS did not recover within 32 MiB: start={start}, peak={rss_peak:?}, end={end}"
                );
            }
            if let (Some(start), Some(end)) = (fd_start, fd_end) {
                assert!(
                    end <= start.saturating_add(8),
                    "usage/scheduler burst leaked file descriptors: start={start}, peak={fd_peak:?}, end={end}"
                );
            }
            eprintln!(
                "Redis usage/scheduler resources: permits={usage_summary_write_permits} rss_start_kib={rss_start:?} rss_peak_kib={rss_peak:?} rss_end_kib={rss_end:?} fd_start={fd_start:?} fd_peak={fd_peak:?} fd_end={fd_end:?}"
            );
        })
        .await;
    }

    #[tokio::test]
    async fn redis_usage_record_snapshot_trims_orphan_items_with_index() {
        let Some(config) = test_config() else {
            eprintln!("跳过 Redis 集成测试：未设置 KIRO_RS_TEST_REDIS_URL");
            return;
        };

        let store = RedisStore::connect(&config).await.unwrap();
        store.clear_usage_summary().await.unwrap();
        let base = Utc::now();

        for index in 0..5 {
            let record = usage_record(
                &format!("redis-usage-trim-{index}"),
                UsageRecordStatus::Success,
                UsageSource::UpstreamMetadata,
                index * 10,
                0.01,
                10,
            );
            store
                .record_usage_record_snapshot_with_limits(
                    &record,
                    base + ChronoDuration::milliseconds(index as i64),
                    3,
                    8,
                )
                .await
                .unwrap();
        }

        let index_key = store.key(USAGE_RECORDS_INDEX_KEY);
        let mut manager = store.manager.clone();
        let indexed: usize = manager.zcard(&index_key).await.unwrap();
        assert_eq!(indexed, 3);

        for index in 0..2 {
            let member = usage_dimension_hash(&format!("redis-usage-trim-{index}"));
            let exists: bool = manager
                .exists(store.key(usage_record_key(&member)))
                .await
                .unwrap();
            assert!(!exists, "trimmed record item key should be deleted");
        }
        for index in 2..5 {
            let member = usage_dimension_hash(&format!("redis-usage-trim-{index}"));
            let exists: bool = manager
                .exists(store.key(usage_record_key(&member)))
                .await
                .unwrap();
            assert!(exists, "cached record item key should remain");
        }

        let page = store
            .usage_records_page(UsageRecordQuery::default(), 1, 10)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            page.records
                .iter()
                .map(|record| record.id.as_str())
                .collect::<Vec<_>>(),
            vec![
                "redis-usage-trim-4",
                "redis-usage-trim-3",
                "redis-usage-trim-2"
            ]
        );

        store.clear_usage_summary().await.unwrap();
    }

    #[tokio::test]
    async fn redis_usage_summary_reads_existing_hash_data_without_index_rebuild() {
        let Some(config) = test_config() else {
            eprintln!("跳过 Redis 集成测试：未设置 KIRO_RS_TEST_REDIS_URL");
            return;
        };

        let store = RedisStore::connect(&config).await.unwrap();
        store.clear_usage_summary().await.unwrap();

        let totals_key = store.key(USAGE_SUMMARY_TOTALS_KEY);
        let cache_read_key = store.key(USAGE_SUMMARY_CACHE_READ_KEY);
        let cache_read_index_key = store.key(USAGE_SUMMARY_CACHE_READ_INDEX_KEY);
        let mut manager = store.manager.clone();
        let _: () = redis::pipe()
            .atomic()
            .cmd("HSET")
            .arg(&totals_key)
            .arg("total_requests")
            .arg(6i64)
            .cmd("HSET")
            .arg(&cache_read_key)
            .arg("0")
            .arg(1i64)
            .arg("500")
            .arg(2i64)
            .arg("1000")
            .arg(3i64)
            .cmd("DEL")
            .arg(&cache_read_index_key)
            .query_async(&mut manager)
            .await
            .unwrap();

        let summary = store.usage_summary(500).await.unwrap().unwrap();
        assert_eq!(summary.total_requests, 6);
        assert_eq!(summary.high_cache_requests, 5);

        let mut manager = store.manager.clone();
        let indexed: usize = manager.zcard(&cache_read_index_key).await.unwrap();
        assert_eq!(indexed, 0);
        let summary = store.usage_summary(1000).await.unwrap().unwrap();
        assert_eq!(summary.high_cache_requests, 3);

        store.clear_usage_summary().await.unwrap();
    }

    #[tokio::test]
    async fn redis_usage_summary_and_dashboard_skip_high_cardinality_cache_read_buckets() {
        let Some(config) = test_config() else {
            eprintln!("跳过 Redis 集成测试：未设置 KIRO_RS_TEST_REDIS_URL");
            return;
        };

        let store = RedisStore::connect(&config).await.unwrap();
        store.clear_usage_summary().await.unwrap();

        let totals_key = store.key(USAGE_SUMMARY_TOTALS_KEY);
        let cache_read_key = store.key(USAGE_SUMMARY_CACHE_READ_KEY);
        let hour = usage_dashboard_hour_start(Utc::now()).timestamp();
        let dashboard_cache_read_key = store.key(usage_dashboard_cache_read_bucket_key(hour));
        let mut pipe = redis::pipe();
        pipe.atomic()
            .cmd("HSET")
            .arg(&totals_key)
            .arg("total_requests")
            .arg((USAGE_CACHE_READ_INLINE_BUCKET_LIMIT + 1) as i64);
        for index in 0..=USAGE_CACHE_READ_INLINE_BUCKET_LIMIT {
            pipe.cmd("HSET")
                .arg(&cache_read_key)
                .arg(index.to_string())
                .arg(1i64)
                .cmd("HSET")
                .arg(&dashboard_cache_read_key)
                .arg(index.to_string())
                .arg(1i64);
        }
        let mut manager = store.manager.clone();
        let _: () = pipe.query_async(&mut manager).await.unwrap();

        assert!(store.usage_summary(500).await.unwrap().is_none());
        assert!(store.usage_dashboard(Some("UTC"), 500).await.is_err());

        store.clear_usage_summary().await.unwrap();
    }

    #[tokio::test]
    async fn redis_usage_dashboard_stale_summary_without_window_buckets_returns_none() {
        let Some(config) = test_config() else {
            eprintln!("跳过 Redis 集成测试：未设置 KIRO_RS_TEST_REDIS_URL");
            return;
        };

        let store = RedisStore::connect(&config).await.unwrap();
        store.clear_usage_summary().await.unwrap();

        let mut manager = store.manager.clone();
        let inserted: i64 = redis::cmd("HSET")
            .arg(store.key(USAGE_SUMMARY_TOTALS_KEY))
            .arg("total_requests")
            .arg(12i64)
            .query_async(&mut manager)
            .await
            .unwrap();
        assert_eq!(inserted, 1);

        assert!(
            store
                .usage_dashboard(Some("UTC"), 500)
                .await
                .unwrap()
                .is_none()
        );
        store.clear_usage_summary().await.unwrap();
    }

    #[tokio::test]
    async fn redis_scheduler_session_binding_round_trip_and_soft_failure() {
        let Some(config) = test_config() else {
            eprintln!("跳过 Redis 集成测试：未设置 KIRO_RS_TEST_REDIS_URL");
            return;
        };

        let store = RedisStore::connect(&config).await.unwrap();
        let binding = SchedulerSessionBinding {
            credential_id: 7,
            last_used_at: Utc::now(),
            soft_failure_count: 0,
        };
        store
            .set_session_binding("session-a", &binding, 60)
            .await
            .unwrap();
        let loaded = store
            .get_session_binding("session-a")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(loaded.credential_id, 7);
        assert_eq!(loaded.soft_failure_count, 0);

        let rebound = SchedulerSessionBinding {
            credential_id: 8,
            last_used_at: Utc::now(),
            soft_failure_count: 0,
        };
        store
            .set_session_binding("session-a", &rebound, 60)
            .await
            .unwrap();
        assert_eq!(store.delete_sessions_for_credential(7).await.unwrap(), 0);
        let loaded = store
            .get_session_binding("session-a")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(loaded.credential_id, 8);
        assert_eq!(loaded.soft_failure_count, 0);

        assert!(
            !store
                .record_session_soft_failure("session-a", 8, 2, 60)
                .await
                .unwrap()
        );
        assert!(
            store
                .record_session_soft_failure("session-a", 8, 2, 60)
                .await
                .unwrap()
        );
        let same_credential = SchedulerSessionBinding {
            credential_id: 8,
            last_used_at: Utc::now(),
            soft_failure_count: 0,
        };
        let preserved = store
            .set_session_binding("session-a", &same_credential, 60)
            .await
            .unwrap();
        assert_eq!(
            preserved.soft_failure_count, 2,
            "rebinding to the same credential must not overwrite the atomic failure count"
        );
        store
            .clear_session_soft_failure("session-a", 8, 60)
            .await
            .unwrap();
        let loaded = store
            .get_session_binding("session-a")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(loaded.soft_failure_count, 0);

        assert_eq!(store.delete_sessions_for_credential(8).await.unwrap(), 1);
        assert!(
            store
                .get_session_binding("session-a")
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn redis_runtime_event_pubsub_round_trip() {
        let Some(config) = test_config() else {
            eprintln!("跳过 Redis 集成测试：未设置 KIRO_RS_TEST_REDIS_URL");
            return;
        };

        let store = RedisStore::connect(&config).await.unwrap();
        let mut pubsub = store.subscribe_runtime_events().await.unwrap();
        let expected_channel = store.runtime_config_changed_channel();
        let mut stream = pubsub.on_message();

        store
            .publish_runtime_config_changed(r#"{"kind":"runtime_config_changed"}"#)
            .await
            .unwrap();

        let message = tokio::time::timeout(StdDuration::from_secs(2), stream.next())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(message.get_channel_name(), expected_channel);
        assert_eq!(
            message.get_payload::<String>().unwrap(),
            r#"{"kind":"runtime_config_changed"}"#
        );
    }

    // ---- 外部池被动质量采样：纯逻辑单元测试（不依赖 Redis） ----

    #[test]
    fn external_pool_quality_decode_rejects_corrupt_payloads_as_neutral() {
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
                decode_external_pool_quality_state(raw).is_none(),
                "损坏载荷必须解析为 None: {raw:?}"
            );
        }
    }

    #[test]
    fn external_pool_quality_decode_clamps_and_drops_invalid_fields() {
        // 越界失败率被夹紧，负数/非有限延迟被丢弃为 None 而不是变成 0——
        // 0 毫秒延迟会被评分器当成"极快"，是危险的误判方向。
        let state = decode_external_pool_quality_state(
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

        let negative = decode_external_pool_quality_state(r#"{"recent_error_rate": -2.0}"#)
            .expect("合法 JSON 对象应能解析");
        assert_eq!(negative.recent_error_rate, 0.0);

        // 缺失字段一律走中性默认值，不应报错。
        let empty = decode_external_pool_quality_state("{}").expect("空对象应能解析");
        assert_eq!(empty, ExternalPoolQualityState::default());
    }

    #[test]
    fn external_pool_quality_sample_threshold_guards_cold_start() {
        // 样本不足时不得参与质量评分，否则一两次抖动就能把账号打下去。
        let state = ExternalPoolQualityState {
            sample_count: 4,
            ..Default::default()
        };
        assert!(!state.has_enough_samples(5));
        assert!(state.has_enough_samples(4));

        // min_samples 配成 0 时按 1 处理：零样本永远不参与评分。
        let cold = ExternalPoolQualityState::default();
        assert!(!cold.has_enough_samples(0));
        assert!(
            ExternalPoolQualityState {
                sample_count: 1,
                ..Default::default()
            }
            .has_enough_samples(0)
        );
    }

    #[test]
    fn external_pool_quality_probation_window_is_exclusive_at_expiry() {
        let state = ExternalPoolQualityState {
            probation_until_ms: Some(1_000),
            ..Default::default()
        };
        assert!(state.is_in_probation(999));
        assert!(!state.is_in_probation(1_000), "到期瞬间即视为已恢复");
        assert!(!state.is_in_probation(1_001));
        assert!(!ExternalPoolQualityState::default().is_in_probation(1_000));
    }

    #[test]
    fn external_pool_quality_recovery_ramp_is_linear_and_saturating() {
        // 避让到期后线性回流，避免高优先级账号恢复瞬间被重新打满。
        let state = ExternalPoolQualityState {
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
            ExternalPoolQualityState::default().recovery_progress(1_000, 100),
            1.0
        );
    }

    #[test]
    fn external_pool_quality_key_is_namespaced_per_pool() {
        assert_eq!(external_pool_quality_key(7), "external_pool:7:quality");
        assert_ne!(external_pool_quality_key(7), external_pool_quality_key(8));
    }

    // ---- 外部池被动质量采样：Redis Lua 往返测试 ----

    #[tokio::test]
    async fn redis_external_pool_quality_sample_ewma_round_trip() {
        let Some(config) = test_config() else {
            eprintln!("跳过 Redis 集成测试：未设置 KIRO_RS_TEST_REDIS_URL");
            return;
        };
        let store = RedisStore::connect(&config).await.unwrap();
        let ttl = StdDuration::from_secs(60);
        let alpha = 0.5;

        // 首个成功样本：失败率从 0 继续衰减仍是 0，延迟直接取样本值作为 EWMA 种子。
        let first = store
            .record_external_pool_quality_sample(101, true, Some(200), Some(1_000), alpha, ttl)
            .await
            .unwrap();
        assert_eq!(first.recent_error_rate, 0.0);
        assert_eq!(first.ttft_ewma_ms, Some(200.0));
        assert_eq!(first.latency_ewma_ms, Some(1_000.0));
        assert_eq!(first.sample_count, 1);

        // 第二个成功样本：EWMA 向新值移动 alpha 比例。
        let second = store
            .record_external_pool_quality_sample(101, true, Some(400), Some(2_000), alpha, ttl)
            .await
            .unwrap();
        assert!((second.ttft_ewma_ms.unwrap() - 300.0).abs() < 1e-6);
        assert!((second.latency_ewma_ms.unwrap() - 1_500.0).abs() < 1e-6);
        assert_eq!(second.sample_count, 2);

        // 失败样本：抬升失败率，但**不得**污染延迟曲线——
        // 失败请求的耗时多为超时或立即拒绝，混入会同时污染快慢两个方向。
        let failed = store
            .record_external_pool_quality_sample(101, false, None, None, alpha, ttl)
            .await
            .unwrap();
        assert!((failed.recent_error_rate - 0.5).abs() < 1e-6);
        assert_eq!(
            failed.ttft_ewma_ms, second.ttft_ewma_ms,
            "失败样本不得改变首字 EWMA"
        );
        assert_eq!(
            failed.latency_ewma_ms, second.latency_ewma_ms,
            "失败样本不得改变耗时 EWMA"
        );
        assert_eq!(failed.sample_count, 3);

        // 成功样本使失败率双向衰减，账号得以自行恢复。
        let recovered = store
            .record_external_pool_quality_sample(101, true, Some(400), Some(2_000), alpha, ttl)
            .await
            .unwrap();
        assert!((recovered.recent_error_rate - 0.25).abs() < 1e-6);

        store.clear_external_pool_quality(101).await.unwrap();
        let cleared = store
            .record_external_pool_quality_sample(101, true, None, None, alpha, ttl)
            .await
            .unwrap();
        assert_eq!(cleared.sample_count, 1, "清除后状态必须重新累积");
        assert_eq!(
            cleared.ttft_ewma_ms, None,
            "无首字的样本不得凭空生成首字曲线"
        );
        store.clear_external_pool_quality(101).await.unwrap();
    }

    #[tokio::test]
    async fn redis_external_pool_quality_degradation_window_resets_old_failures() {
        let Some(config) = test_config() else {
            eprintln!("跳过 Redis 集成测试：未设置 KIRO_RS_TEST_REDIS_URL");
            return;
        };
        let store = RedisStore::connect(&config).await.unwrap();
        let ttl = StdDuration::from_secs(60);
        let window = StdDuration::from_millis(50);
        store.clear_external_pool_quality(109).await.unwrap();

        let first = store
            .record_external_pool_quality_sample_with_window(
                109,
                false,
                None,
                None,
                ExternalPoolQualitySampleTuning {
                    alpha: 1.0,
                    ttl,
                    degrade_window: window,
                },
            )
            .await
            .unwrap();
        assert_eq!(first.degrade_window_sample_count, 1);
        assert_eq!(first.degrade_window_failure_count, 1);

        let second = store
            .record_external_pool_quality_sample_with_window(
                109,
                false,
                None,
                None,
                ExternalPoolQualitySampleTuning {
                    alpha: 1.0,
                    ttl,
                    degrade_window: window,
                },
            )
            .await
            .unwrap();
        assert_eq!(second.degrade_window_sample_count, 2);
        assert_eq!(second.degrade_window_failure_count, 2);

        tokio::time::sleep(StdDuration::from_millis(80)).await;
        let after_gap = store
            .record_external_pool_quality_sample_with_window(
                109,
                true,
                None,
                None,
                ExternalPoolQualitySampleTuning {
                    alpha: 1.0,
                    ttl,
                    degrade_window: window,
                },
            )
            .await
            .unwrap();
        assert_eq!(after_gap.degrade_window_sample_count, 1);
        assert_eq!(after_gap.degrade_window_failure_count, 0);
        store.clear_external_pool_quality(109).await.unwrap();
    }

    #[tokio::test]
    async fn redis_external_pool_quality_sample_recovers_from_corrupt_state() {
        let Some(config) = test_config() else {
            eprintln!("跳过 Redis 集成测试：未设置 KIRO_RS_TEST_REDIS_URL");
            return;
        };
        let store = RedisStore::connect(&config).await.unwrap();
        let mut manager = store.manager.clone();

        // 键被写成非法 JSON（或被其他进程写坏）时，采样必须重建状态而不是报错。
        let _: () = manager
            .set(store.key(external_pool_quality_key(102)), "garbage")
            .await
            .unwrap();
        let state = store
            .record_external_pool_quality_sample(
                102,
                false,
                None,
                None,
                0.5,
                StdDuration::from_secs(60),
            )
            .await
            .unwrap();
        assert_eq!(state.sample_count, 1);
        assert!((state.recent_error_rate - 0.5).abs() < 1e-6);

        // 键被写成错误的 Redis 类型（WRONGTYPE）时同样不得让主请求失败。
        let quality_key = store.key(external_pool_quality_key(103));
        let _: () = manager.del(&quality_key).await.unwrap();
        let _: i64 = manager.lpush(&quality_key, "wrong-type").await.unwrap();
        let wrong_type = store
            .record_external_pool_quality_sample(
                103,
                true,
                Some(100),
                Some(500),
                0.5,
                StdDuration::from_secs(60),
            )
            .await
            .unwrap();
        assert_eq!(wrong_type.sample_count, 1);

        store.clear_external_pool_quality(102).await.unwrap();
        store.clear_external_pool_quality(103).await.unwrap();
    }

    #[tokio::test]
    async fn redis_external_pool_probation_takes_max_and_never_shortens() {
        let Some(config) = test_config() else {
            eprintln!("跳过 Redis 集成测试：未设置 KIRO_RS_TEST_REDIS_URL");
            return;
        };
        let store = RedisStore::connect(&config).await.unwrap();
        let ttl = StdDuration::from_secs(60);
        store.clear_external_pool_quality(104).await.unwrap();

        store
            .mark_external_pool_probation(104, 5_000, 1, ttl)
            .await
            .unwrap();
        let state = store
            .record_external_pool_quality_sample(104, true, None, None, 0.5, ttl)
            .await
            .unwrap();
        assert_eq!(state.probation_until_ms, Some(5_000));
        assert_eq!(state.probation_level, 1);

        // 更短的避让不得缩短已有避让窗口，否则并发实例会互相抵消惩罚。
        store
            .mark_external_pool_probation(104, 3_000, 1, ttl)
            .await
            .unwrap();
        let unchanged = store
            .record_external_pool_quality_sample(104, true, None, None, 0.5, ttl)
            .await
            .unwrap();
        assert_eq!(unchanged.probation_until_ms, Some(5_000));

        // 更长的避让与更高的层级（指数退避）才会生效。
        store
            .mark_external_pool_probation(104, 9_000, 2, ttl)
            .await
            .unwrap();
        let extended = store
            .record_external_pool_quality_sample(104, true, None, None, 0.5, ttl)
            .await
            .unwrap();
        assert_eq!(extended.probation_until_ms, Some(9_000));
        assert_eq!(extended.probation_level, 2);
        assert_eq!(
            extended.probation_cleared_at_ms,
            Some(9_000),
            "恢复爬坡起点应对齐避让到期时刻"
        );

        // 采样写入不得抹掉避让状态（两条 Lua 共用同一个键）。
        assert!(extended.sample_count >= 3);
        store.clear_external_pool_quality(104).await.unwrap();
    }

    #[tokio::test]
    async fn redis_external_pool_quality_sample_does_not_shorten_probation_ttl() {
        let Some(config) = test_config() else {
            eprintln!("跳过 Redis 集成测试：未设置 KIRO_RS_TEST_REDIS_URL");
            return;
        };
        let store = RedisStore::connect(&config).await.unwrap();
        let pool_id = 110;
        store.clear_external_pool_quality(pool_id).await.unwrap();

        let now_ms = chrono::Utc::now().timestamp_millis();
        store
            .mark_external_pool_probation(
                pool_id,
                now_ms.saturating_add(30_000),
                1,
                StdDuration::from_secs(30),
            )
            .await
            .unwrap();

        // 样本 TTL 明显短于避让 TTL；采样后避让状态仍必须保留。
        store
            .record_external_pool_quality_sample_with_window(
                pool_id,
                true,
                None,
                None,
                ExternalPoolQualitySampleTuning {
                    alpha: 0.5,
                    ttl: StdDuration::from_secs(1),
                    degrade_window: StdDuration::from_secs(30),
                },
            )
            .await
            .unwrap();

        let mut manager = store.manager.clone();
        let pttl_ms: i64 = manager
            .pttl(store.key(external_pool_quality_key(pool_id)))
            .await
            .unwrap();
        assert!(
            pttl_ms >= 20_000,
            "质量采样不得把 30 秒避让状态缩短为 1 秒，实际剩余 {pttl_ms}ms"
        );
        store.clear_external_pool_quality(pool_id).await.unwrap();
    }

    #[tokio::test]
    async fn redis_external_pool_quality_probation_level_can_reset_after_recovery() {
        let Some(config) = test_config() else {
            eprintln!("跳过 Redis 集成测试：未设置 KIRO_RS_TEST_REDIS_URL");
            return;
        };
        let store = RedisStore::connect(&config).await.unwrap();
        let pool_id = 111;
        store.clear_external_pool_quality(pool_id).await.unwrap();

        store
            .mark_external_pool_probation(pool_id, 5_000, 4, StdDuration::from_secs(60))
            .await
            .unwrap();
        store
            .mark_external_pool_probation_with_reset(
                pool_id,
                9_000,
                1,
                StdDuration::from_secs(60),
                true,
            )
            .await
            .unwrap();

        let state = store
            .record_external_pool_quality_sample(
                pool_id,
                true,
                None,
                None,
                0.5,
                StdDuration::from_secs(60),
            )
            .await
            .unwrap();
        assert_eq!(state.probation_level, 1);
        assert_eq!(state.probation_until_ms, Some(9_000));
        store.clear_external_pool_quality(pool_id).await.unwrap();
    }

    #[tokio::test]
    async fn redis_external_pool_quality_concurrent_samples_are_atomic() {
        let Some(config) = test_config() else {
            eprintln!("跳过 Redis 集成测试：未设置 KIRO_RS_TEST_REDIS_URL");
            return;
        };
        let store = RedisStore::connect(&config).await.unwrap();
        store.clear_external_pool_quality(105).await.unwrap();

        // 读-改-写必须在 Lua 内原子完成：并发采样下样本数不能丢。
        let total = 200;
        let tasks = (0..total).map(|index| {
            let store = store.clone();
            async move {
                store
                    .record_external_pool_quality_sample(
                        105,
                        index % 2 == 0,
                        Some(100),
                        Some(500),
                        0.2,
                        StdDuration::from_secs(60),
                    )
                    .await
                    .unwrap();
            }
        });
        join_all(tasks).await;

        let final_state = store
            .record_external_pool_quality_sample(
                105,
                true,
                Some(100),
                Some(500),
                0.2,
                StdDuration::from_secs(60),
            )
            .await
            .unwrap();
        assert_eq!(
            final_state.sample_count,
            total as u64 + 1,
            "并发采样丢失样本说明读-改-写不原子"
        );
        store.clear_external_pool_quality(105).await.unwrap();
    }

    #[tokio::test]
    async fn redis_external_pool_coordinator_snapshot_carries_quality_in_one_round_trip() {
        let Some(config) = test_config() else {
            eprintln!("跳过 Redis 集成测试：未设置 KIRO_RS_TEST_REDIS_URL");
            return;
        };
        let store = RedisStore::connect(&config).await.unwrap();
        initialize_test_external_pool_coordinator(&store).await;
        let ttl = StdDuration::from_secs(60);
        store.clear_external_pool_quality(106).await.unwrap();
        store.clear_external_pool_quality(107).await.unwrap();

        store
            .record_external_pool_quality_sample(106, false, None, None, 1.0, ttl)
            .await
            .unwrap();

        // 池 106 有质量数据、池 107 没有、池 108 显式不请求质量键——
        // 三种情况混在一批里，验证 Lua 的游标算术不会错位。
        let snapshot_request =
            |pool_id: u64, want_quality: bool| ExternalPoolCoordinatorSnapshotRequest {
                pool_id,
                cooldown_keys: vec![format!("external_pool:{pool_id}:cooldown")],
                transient_failure_key: format!("external_pool:{pool_id}:transient_failures"),
                quality_key: want_quality.then(|| external_pool_quality_key(pool_id)),
            };
        // 池 106 有质量数据、池 107 没有、池 108 显式不请求质量键——
        // 三种情况混在一批里，验证 Lua 的游标算术不会错位。
        let requests = vec![
            snapshot_request(106, true),
            snapshot_request(107, true),
            snapshot_request(108, false),
        ];

        store.reset_external_pool_hot_path_round_trips();
        let snapshots = store
            .external_pool_coordinator_snapshots(
                &requests,
                Some(StdDuration::from_secs(60)),
                TEST_EXTERNAL_POOL_COORDINATOR_EPOCH,
            )
            .await
            .unwrap();
        assert_eq!(snapshots.len(), 3, "快照必须按请求顺序一一对应返回");
        assert_eq!(
            store.external_pool_hot_path_round_trips(),
            1,
            "质量数据必须并入既有批量 Lua，不得新增热路径往返"
        );

        let quality = snapshots[0].quality.as_ref().expect("池 106 应带质量数据");
        assert!((quality.recent_error_rate - 1.0).abs() < 1e-6);
        assert_eq!(quality.sample_count, 1);

        assert!(
            snapshots[1].quality.is_none(),
            "无质量记录的池必须是 None（中性值）"
        );
        assert!(
            snapshots[2].quality.is_none(),
            "未请求质量键的池必须是 None"
        );

        store.clear_external_pool_quality(106).await.unwrap();
    }

    #[test]
    fn scheduler_cooldown_snapshot_handles_clock_skew_in_both_directions() {
        let raw = r#"{"until_ms":11000,"reason":"content_refusal"}"#;
        for offset in [-1500, 0, 1500] {
            let read = |now| SchedulerCooldownState::from_redis_snapshot(raw, offset, now);
            let now = 10_000 + offset;
            assert_eq!(read(now).unwrap().until_ms - now, 1000);
            assert!(read(now + 1000).is_none());
        }
    }

    #[tokio::test]
    async fn redis_legacy_global_and_model_cooldowns_follow_ttl_despite_writer_clock_skew() {
        let Some(config) = test_config() else {
            eprintln!("跳过 Redis 集成测试：未设置 KIRO_RS_TEST_REDIS_URL");
            return;
        };
        let store = RedisStore::connect(&config).await.unwrap();
        store.set_scheduler_test_fence_reply_delay(100);
        let model = "claude-opus-4.8";
        let duration = StdDuration::from_secs(1);
        for (id, skew_ms) in [(1, -120_000_i64), (2, 120_000)] {
            let fail = |scope: Option<&'static str>| {
                store.record_scheduler_transient_failure(
                    id,
                    scope,
                    "rate_limit",
                    "429",
                    None,
                    duration,
                    StdDuration::from_secs(60),
                    2.0,
                    1.0,
                    duration,
                    0.2,
                    StdDuration::from_secs(60),
                )
            };
            // Seed the health wave and model index, then reproduce the previous writer's
            // app-clock JSON deadlines with a real 30-second expiry on both Redis keys.
            fail(None).await.unwrap();
            fail(Some(model)).await.unwrap();
            let redis_now = store.server_time_ms().await.unwrap() as i64;
            let legacy_until = redis_now + skew_ms + 30_000;
            let global_key = scheduler_cooldown_key(id);
            let model_key = scheduler_model_cooldown_key(id, &scheduler_model_hash(model));
            let legacy = serde_json::json!({"until_ms":legacy_until,"reason":"legacy"});
            store.set_json(&global_key, &legacy, 30).await.unwrap();
            let mut legacy_model = legacy.clone();
            legacy_model["model"] = serde_json::json!(model);
            store.set_json(&model_key, &legacy_model, 30).await.unwrap();

            let snapshot = store.scheduler_state_for_credentials(&[id]).await.unwrap();
            let global = snapshot[&id].cooldown.as_ref().unwrap();
            let scoped = snapshot[&id].model_states[0].cooldown.as_ref().unwrap();
            for state in [global, scoped] {
                assert!((20_000..=31_000).contains(&(state.until_ms - now_ms())));
            }
            let loaded = store.get_scheduler_cooldown(id).await.unwrap().unwrap();
            let shorter = store
                .set_scheduler_cooldown(id, duration, Some("short".into()))
                .await
                .unwrap();
            for state in [loaded, shorter] {
                assert_eq!(state.reason.as_deref(), Some("legacy"));
                assert!((29_000..=40_000).contains(&(state.until_ms - redis_now)));
            }
            let started = std::time::Instant::now();
            let outcome = store
                .acquire_dispatch_lease_owned_outcome_with_cooldown_fence(
                    id,
                    10 + id,
                    1,
                    10,
                    1,
                    Some(duration),
                    "api",
                    None,
                    Some(Some(model)),
                )
                .await
                .unwrap();
            // The fence adds the round trip, rounded up to the next millisecond, to Redis PTTL.
            let elapsed_ms = started.elapsed().as_millis() as u64;
            let expected_ms = 20_000..=30_000 + elapsed_ms + 1;
            assert!(
                matches!(
                    outcome,
                    DispatchLeaseOutcome::CoolingDown {
                        global_remaining_ms,
                        model_remaining_ms,
                    } if expected_ms.contains(&global_remaining_ms)
                        && expected_ms.contains(&model_remaining_ms)
                ),
                "{outcome:?} skew_ms={skew_ms} elapsed_ms={elapsed_ms}"
            );
            assert_eq!(
                store
                    .get_json::<serde_json::Value>(&global_key)
                    .await
                    .unwrap(),
                Some(legacy)
            );
            assert_eq!(
                store
                    .get_json::<serde_json::Value>(&model_key)
                    .await
                    .unwrap(),
                Some(legacy_model)
            );

            for scope in [None, Some(model)] {
                let (kept, health) = fail(scope).await.unwrap();
                assert_eq!(health.transient_failure_streak, 1);
                assert_eq!(kept.reason.as_deref(), Some("legacy"));
                assert!((29_000..=40_000).contains(&(kept.until_ms - redis_now)));
            }
            store.clear_scheduler_cooldown(id).await.unwrap();
            store.clear_scheduler_health(id).await.unwrap();
        }
    }

    #[tokio::test]
    async fn redis_scheduler_cooldown_and_rate_limit_round_trip() {
        let Some(config) = test_config() else {
            eprintln!("跳过 Redis 集成测试：未设置 KIRO_RS_TEST_REDIS_URL");
            return;
        };

        let store = RedisStore::connect(&config).await.unwrap();
        store.clear_scheduler_cooldown(3).await.unwrap();
        let cooldown = store
            .set_scheduler_cooldown(3, StdDuration::from_secs(30), Some("429".to_string()))
            .await
            .unwrap();
        assert!(cooldown.until_ms > store.server_time_ms().await.unwrap() as i64);
        let loaded = store.get_scheduler_cooldown(3).await.unwrap().unwrap();
        assert_eq!(loaded.reason.as_deref(), Some("429"));
        let shorter = store
            .set_scheduler_cooldown(3, StdDuration::from_secs(1), Some("short".to_string()))
            .await
            .unwrap();
        assert_eq!(shorter, cooldown);
        store.clear_scheduler_cooldown(3).await.unwrap();
        assert!(store.get_scheduler_cooldown(3).await.unwrap().is_none());

        let first = store
            .bump_rate_limit_available_at(3, StdDuration::from_secs(5))
            .await
            .unwrap();
        let second = store
            .bump_rate_limit_available_at(3, StdDuration::from_secs(5))
            .await
            .unwrap();
        assert!(second > first);
        assert_eq!(
            store.get_rate_limit_available_at(3).await.unwrap(),
            Some(second)
        );
        store.clear_rate_limit(3).await.unwrap();
        assert!(
            store
                .get_rate_limit_available_at(3)
                .await
                .unwrap()
                .is_none()
        );

        let reservation_credential_id = 33;
        store
            .clear_scheduler_health(reservation_credential_id)
            .await
            .unwrap();
        store
            .clear_rate_limit(reservation_credential_id)
            .await
            .unwrap();
        let reserved_once = store
            .try_record_scheduler_selection(reservation_credential_id, 2, 1)
            .await
            .unwrap();
        assert!(
            matches!(
                &reserved_once,
                SchedulerSelectionReservation::Recorded {
                    rate_limit_available_at_ms: None,
                    ..
                }
            ),
            "first reservation should remain below a 2 RPM window: {reserved_once:?}"
        );
        let reserved_twice = store
            .try_record_scheduler_selection(reservation_credential_id, 2, 1)
            .await
            .unwrap();
        let SchedulerSelectionReservation::Recorded {
            rate_limit_available_at_ms: Some(second_deadline),
            ..
        } = reserved_twice
        else {
            panic!("second reservation should set the shared RPM deadline: {reserved_twice:?}");
        };
        let third = store
            .try_record_scheduler_selection(reservation_credential_id, 2, 1)
            .await
            .unwrap();
        let SchedulerSelectionReservation::RateLimited {
            retry_after_ms,
            rate_limit_available_at_ms,
        } = third
        else {
            panic!("third reservation should be rejected by the shared RPM deadline: {third:?}");
        };
        assert_eq!(rate_limit_available_at_ms, second_deadline);
        assert!(retry_after_ms > 1_000);
        store
            .clear_scheduler_health(reservation_credential_id)
            .await
            .unwrap();
        store
            .clear_rate_limit(reservation_credential_id)
            .await
            .unwrap();

        let (_, failure_health) = store
            .record_scheduler_transient_failure(
                3,
                None,
                "rate_limit",
                "429",
                None,
                StdDuration::from_secs(1),
                StdDuration::from_secs(30),
                2.0,
                1.0,
                StdDuration::from_secs(5),
                0.2,
                StdDuration::from_secs(1),
            )
            .await
            .unwrap();
        assert_eq!(failure_health.transient_failure_streak, 1);
        assert!(failure_health.recent_error_rate > 0.0);
        let success_health = store
            .record_scheduler_success(3, None, Some(StdDuration::from_millis(120)), 0.2)
            .await
            .unwrap();
        assert_eq!(success_health.transient_failure_streak, 0);
        assert_eq!(success_health.latency_ewma_ms, Some(120.0));

        store.clear_scheduler_health(4).await.unwrap();
        store.clear_scheduler_cooldown(4).await.unwrap();
        let redis_before = store.server_time_ms().await.unwrap() as i64;
        let local_before = now_ms();
        let (model_cooldown, model_failure_health) = store
            .record_scheduler_transient_failure(
                4,
                Some("claude-opus-4.8"),
                "rate_limit",
                "429 opus",
                Some(StdDuration::from_secs(10)),
                StdDuration::from_secs(1),
                StdDuration::from_secs(30),
                2.0,
                1.0,
                StdDuration::from_secs(5),
                0.2,
                StdDuration::from_secs(1),
            )
            .await
            .unwrap();
        let redis_after = store.server_time_ms().await.unwrap() as i64;
        assert!((redis_before..=redis_after).contains(&(model_cooldown.until_ms - 10_000)));
        assert_eq!(model_cooldown.model.as_deref(), Some("claude-opus-4.8"));
        assert!(
            (local_before..=now_ms())
                .contains(&(model_failure_health.probation_until_ms.unwrap() - 15_000))
        );
        assert_eq!(model_failure_health.transient_failure_streak, 1);
        let model_states = store.scheduler_state_for_credentials(&[4]).await.unwrap();
        let credential_state = model_states.get(&4).unwrap();
        assert!(credential_state.cooldown.is_none());
        let opus_state = credential_state
            .model_states
            .iter()
            .find(|state| state.model == "claude-opus-4.8")
            .unwrap();
        assert_eq!(
            opus_state
                .cooldown
                .as_ref()
                .and_then(|cooldown| cooldown.reason.as_deref()),
            Some("429 opus")
        );
        let model_success_health = store
            .record_scheduler_success(
                4,
                Some("claude-opus-4.8"),
                Some(StdDuration::from_millis(88)),
                0.2,
            )
            .await
            .unwrap();
        assert_eq!(model_success_health.transient_failure_streak, 0);
        assert!(store.get_scheduler_cooldown(4).await.unwrap().is_none());

        let selected_once = store.record_scheduler_selection(3, 60, 1).await.unwrap();
        assert_eq!(selected_once.selection_count, 1);
        assert_eq!(selected_once.recent_selection_count_10s, 1);
        assert_eq!(selected_once.recent_selection_count_60s, 1);
        assert_eq!(selected_once.recent_selection_count_5m, 1);
        let selected_twice = store.record_scheduler_selection(3, 60, 1).await.unwrap();
        assert_eq!(selected_twice.selection_count, 2);
        assert_eq!(
            store
                .scheduler_state_for_credentials(&[3])
                .await
                .unwrap()
                .get(&3)
                .unwrap()
                .health
                .recent_selection_count_60s,
            2
        );
        let selected_weighted = store.record_scheduler_selection(5, 60, 4).await.unwrap();
        assert_eq!(selected_weighted.selection_count, 1);
        assert_eq!(selected_weighted.recent_selection_count_10s, 4);
        assert_eq!(selected_weighted.recent_selection_count_60s, 4);
        assert_eq!(selected_weighted.recent_selection_count_5m, 4);
        store.clear_scheduler_health(3).await.unwrap();
        store.clear_scheduler_health(4).await.unwrap();
        store.clear_scheduler_health(5).await.unwrap();
    }

    #[tokio::test]
    async fn redis_scheduler_in_flight_acquire_release_and_cleanup() {
        let Some(config) = test_config() else {
            eprintln!("跳过 Redis 集成测试：未设置 KIRO_RS_TEST_REDIS_URL");
            return;
        };

        let store = RedisStore::connect(&config).await.unwrap();
        let lease_a = store.next_in_flight_lease_id().await.unwrap();
        assert!(
            store
                .acquire_in_flight_lease(9, lease_a, 1, Some(StdDuration::from_secs(60)), "api",)
                .await
                .unwrap()
                .is_some()
        );
        assert_eq!(
            store
                .global_capacity_state()
                .await
                .unwrap()
                .in_flight_requests,
            1
        );
        let lease_b = store.next_in_flight_lease_id().await.unwrap();
        assert!(
            store
                .acquire_in_flight_lease(9, lease_b, 1, Some(StdDuration::from_secs(60)), "api",)
                .await
                .unwrap()
                .is_none()
        );

        let state = store.scheduler_state_for_credentials(&[9]).await.unwrap();
        assert_eq!(state.get(&9).unwrap().in_flight_leases.len(), 1);
        assert!(store.release_in_flight_lease(9, lease_a).await.unwrap());
        assert_eq!(
            store
                .global_capacity_state()
                .await
                .unwrap()
                .in_flight_requests,
            0
        );
        let state = store.scheduler_state_for_credentials(&[9]).await.unwrap();
        assert_eq!(state.get(&9).unwrap().in_flight_leases.len(), 0);

        assert!(
            store
                .acquire_in_flight_lease(
                    9,
                    lease_b,
                    1,
                    Some(StdDuration::from_millis(1)),
                    "stream",
                )
                .await
                .unwrap()
                .is_some()
        );
        tokio::time::sleep(StdDuration::from_millis(5)).await;
        assert_eq!(
            store
                .cleanup_expired_in_flight_leases(&[9], StdDuration::from_millis(1))
                .await
                .unwrap(),
            1
        );
        let state = store.scheduler_state_for_credentials(&[9]).await.unwrap();
        assert_eq!(state.get(&9).unwrap().in_flight_leases.len(), 0);
    }

    /// The sweep covers many credentials per call; every expired lease is reclaimed, live ones and
    /// their counts stay, and the global count follows.
    #[tokio::test]
    async fn redis_expired_lease_cleanup_sweeps_many_credentials_in_batches() {
        let Some(config) = test_config() else {
            eprintln!("跳过 Redis 集成测试：未设置 KIRO_RS_TEST_REDIS_URL");
            return;
        };
        let store = RedisStore::connect(&config).await.unwrap();
        // More credentials than one batch, so the sweep spans several calls.
        let ids: Vec<u64> = (1_000..1_000 + SCHEDULER_STATE_BATCH_SIZE as u64 * 2 + 3).collect();
        for &id in &ids {
            let lease = store.next_in_flight_lease_id().await.unwrap();
            let max_age = if id % 2 == 0 {
                StdDuration::from_millis(1)
            } else {
                StdDuration::from_secs(60)
            };
            assert!(
                store
                    .acquire_in_flight_lease(id, lease, 1, Some(max_age), "stream")
                    .await
                    .unwrap()
                    .is_some()
            );
        }
        tokio::time::sleep(StdDuration::from_millis(20)).await;
        let expired = ids.iter().filter(|id| **id % 2 == 0).count();
        // Leases are stale relative to the sweep's own max age, not their acquire hint.
        let cleaned = store
            .cleanup_expired_in_flight_leases(&ids, StdDuration::from_millis(10))
            .await
            .unwrap();
        assert_eq!(
            cleaned,
            ids.len(),
            "every lease older than the max age is reclaimed"
        );
        let state = store.scheduler_state_for_credentials(&ids).await.unwrap();
        for id in &ids {
            assert!(
                state.get(id).unwrap().in_flight_leases.is_empty(),
                "credential {id}"
            );
        }
        assert_eq!(
            store
                .global_capacity_state()
                .await
                .unwrap()
                .in_flight_requests,
            0
        );
        assert!(expired > 0);

        // A live lease survives a sweep with a long max age.
        let live_id = ids[0];
        let lease = store.next_in_flight_lease_id().await.unwrap();
        assert!(
            store
                .acquire_in_flight_lease(live_id, lease, 1, Some(StdDuration::from_secs(60)), "api")
                .await
                .unwrap()
                .is_some()
        );
        assert_eq!(
            store
                .cleanup_expired_in_flight_leases(&ids, StdDuration::from_secs(60))
                .await
                .unwrap(),
            0
        );
        assert_eq!(
            store
                .global_capacity_state()
                .await
                .unwrap()
                .in_flight_requests,
            1
        );
        assert!(store.release_in_flight_lease(live_id, lease).await.unwrap());
    }

    #[tokio::test]
    async fn redis_dispatch_queue_leases_enforce_cross_manager_limit_and_idempotence() {
        let Some(config) = test_config() else {
            eprintln!("跳过 Redis 集成测试：未设置 KIRO_RS_TEST_REDIS_URL");
            return;
        };

        let store_a = RedisStore::connect(&config).await.unwrap();
        let store_b = RedisStore::connect(&config).await.unwrap();
        assert!(
            store_a
                .try_enter_dispatch_queue("manager-a:lease-1", 1, 60)
                .await
                .unwrap()
        );
        assert!(
            store_b
                .try_enter_dispatch_queue("manager-a:lease-1", 1, 60)
                .await
                .unwrap(),
            "retrying the same lease must remain admitted even at the queue limit"
        );
        assert!(
            !store_b
                .try_enter_dispatch_queue("manager-b:lease-1", 1, 60)
                .await
                .unwrap(),
            "a different manager must observe the shared queue limit"
        );
        assert!(
            !store_b.leave_dispatch_queue("missing-lease").await.unwrap(),
            "releasing an unknown lease must not decrement another waiter"
        );
        assert_eq!(
            store_a
                .global_capacity_state()
                .await
                .unwrap()
                .queued_requests,
            1
        );

        assert!(
            store_a
                .leave_dispatch_queue("manager-a:lease-1")
                .await
                .unwrap()
        );
        assert!(
            !store_a
                .leave_dispatch_queue("manager-a:lease-1")
                .await
                .unwrap(),
            "queue lease release must be idempotent"
        );
        assert!(
            store_b
                .try_enter_dispatch_queue("manager-b:lease-1", 1, 60)
                .await
                .unwrap()
        );
        assert!(
            store_b
                .leave_dispatch_queue("manager-b:lease-1")
                .await
                .unwrap()
        );
        assert_eq!(
            store_a
                .global_capacity_state()
                .await
                .unwrap()
                .queued_requests,
            0
        );
    }

    #[tokio::test]
    async fn redis_dispatch_queue_prunes_stale_leases_before_admission_and_counting() {
        let Some(config) = test_config() else {
            eprintln!("跳过 Redis 集成测试：未设置 KIRO_RS_TEST_REDIS_URL");
            return;
        };

        let store = RedisStore::connect(&config).await.unwrap();
        let queue_key = store.key(scheduler_global_queue_key());
        let mut manager = store.scheduler_capacity_manager();
        let _: i64 = redis::cmd("ZADD")
            .arg(&queue_key)
            .arg(1)
            .arg("expired-lease")
            .query_async(&mut manager)
            .await
            .unwrap();

        assert!(
            store
                .try_enter_dispatch_queue("live-lease", 1, 60)
                .await
                .unwrap(),
            "an expired lease must not consume the queue limit"
        );
        assert_eq!(
            store.global_capacity_state().await.unwrap().queued_requests,
            1
        );
        let expired_score: Option<f64> = redis::cmd("ZSCORE")
            .arg(&queue_key)
            .arg("expired-lease")
            .query_async(&mut manager)
            .await
            .unwrap();
        assert!(expired_score.is_none());
        assert!(store.leave_dispatch_queue("live-lease").await.unwrap());
    }

    #[tokio::test]
    async fn redis_dispatch_queue_commit_unknown_cleanup_only_removes_its_lease() {
        let Some(config) = test_config() else {
            eprintln!("跳过 Redis 集成测试：未设置 KIRO_RS_TEST_REDIS_URL");
            return;
        };

        let store = RedisStore::connect(&config).await.unwrap();
        let _unknown_result = store
            .try_enter_dispatch_queue("commit-unknown", 2, 60)
            .await
            .unwrap();
        assert!(
            store
                .try_enter_dispatch_queue("unrelated-waiter", 2, 60)
                .await
                .unwrap()
        );

        assert!(store.leave_dispatch_queue("commit-unknown").await.unwrap());
        assert!(!store.leave_dispatch_queue("commit-unknown").await.unwrap());
        assert_eq!(
            store.global_capacity_state().await.unwrap().queued_requests,
            1,
            "commit-unknown cleanup must not pollute the global count"
        );
        assert!(
            store
                .leave_dispatch_queue("unrelated-waiter")
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn redis_dispatch_queue_admission_and_renewal_only_update_their_own_lease() {
        let Some(config) = test_config() else {
            eprintln!("跳过 Redis 集成测试：未设置 KIRO_RS_TEST_REDIS_URL");
            return;
        };

        let store = RedisStore::connect(&config).await.unwrap();
        let queue_key = store.key(scheduler_global_queue_key());
        assert!(
            store
                .try_enter_dispatch_queue("earlier-lease", 2, 60)
                .await
                .unwrap()
        );
        let mut manager = store.scheduler_capacity_manager();
        let before: f64 = redis::cmd("ZSCORE")
            .arg(&queue_key)
            .arg("earlier-lease")
            .query_async(&mut manager)
            .await
            .unwrap();

        assert!(
            store
                .try_enter_dispatch_queue("later-lease", 2, 120)
                .await
                .unwrap()
        );
        let after: f64 = redis::cmd("ZSCORE")
            .arg(&queue_key)
            .arg("earlier-lease")
            .query_async(&mut manager)
            .await
            .unwrap();
        let later: f64 = redis::cmd("ZSCORE")
            .arg(&queue_key)
            .arg("later-lease")
            .query_async(&mut manager)
            .await
            .unwrap();

        assert_eq!(before, after);
        assert!(later > after);
        assert!(
            store
                .renew_dispatch_queue("earlier-lease", 180)
                .await
                .unwrap()
        );
        let renewed: f64 = redis::cmd("ZSCORE")
            .arg(&queue_key)
            .arg("earlier-lease")
            .query_async(&mut manager)
            .await
            .unwrap();
        let later_after_renewal: f64 = redis::cmd("ZSCORE")
            .arg(&queue_key)
            .arg("later-lease")
            .query_async(&mut manager)
            .await
            .unwrap();
        assert!(renewed > later);
        assert_eq!(later, later_after_renewal);
        assert!(
            !store
                .renew_dispatch_queue("missing-lease", 180)
                .await
                .unwrap(),
            "renewal must not recreate an expired or released queue lease"
        );
        assert!(store.leave_dispatch_queue("earlier-lease").await.unwrap());
        assert!(store.leave_dispatch_queue("later-lease").await.unwrap());
    }

    #[tokio::test]
    async fn redis_external_pool_snapshot_and_acquire_are_atomic_across_managers() {
        let Some(config) = test_config() else {
            eprintln!("跳过 Redis 集成测试：未设置 KIRO_RS_TEST_REDIS_URL");
            return;
        };

        let store_a = RedisStore::connect(&config).await.unwrap();
        let store_b = RedisStore::connect(&config).await.unwrap();
        initialize_test_external_pool_coordinator(&store_a).await;
        let pool_id = 77;
        let other_pool_id = 78;
        let pool_cooldown_key = format!("external_pool:{pool_id}:cooldown");
        let model_cooldown_key = format!("external_pool:{pool_id}:model_cooldown:test");
        let cooldown_keys = vec![pool_cooldown_key.clone(), model_cooldown_key.clone()];
        let other_cooldown_keys = vec![format!("external_pool:{other_pool_id}:cooldown")];
        store_a
            .set_json(
                &pool_cooldown_key,
                &CachedValue {
                    value: "pool".to_string(),
                },
                60,
            )
            .await
            .unwrap();
        store_a
            .set_json(
                &model_cooldown_key,
                &CachedValue {
                    value: "model".to_string(),
                },
                60,
            )
            .await
            .unwrap();

        let snapshot = store_b
            .external_pool_coordinator_snapshot(
                pool_id,
                Some(StdDuration::from_secs(60)),
                &cooldown_keys,
                TEST_EXTERNAL_POOL_COORDINATOR_EPOCH,
            )
            .await
            .unwrap();
        assert_eq!(snapshot.capacity, ExternalPoolCapacityState::default());
        assert_eq!(snapshot.cooldown_values.len(), 2);
        assert_eq!(
            serde_json::from_str::<CachedValue>(snapshot.cooldown_values[0].as_deref().unwrap())
                .unwrap()
                .value,
            "pool"
        );
        assert_eq!(
            serde_json::from_str::<CachedValue>(snapshot.cooldown_values[1].as_deref().unwrap())
                .unwrap()
                .value,
            "model"
        );

        let blocked = store_b
            .acquire_external_pool_lease(
                pool_id,
                "lease-cooldown-blocked",
                TEST_EXTERNAL_POOL_COORDINATOR_EPOCH,
                1,
                2,
                Some(StdDuration::from_secs(60)),
                &cooldown_keys,
            )
            .await
            .unwrap();
        assert!(matches!(
            blocked,
            ExternalPoolLeaseAcquireResult::PoolCooldown { remaining: Some(_) }
        ));
        store_a.del(&pool_cooldown_key).await.unwrap();
        store_a.del(&model_cooldown_key).await.unwrap();

        for round in 0..3 {
            let before_model_race = store_b
                .external_pool_coordinator_snapshot(
                    pool_id,
                    Some(StdDuration::from_secs(60)),
                    &cooldown_keys,
                    TEST_EXTERNAL_POOL_COORDINATOR_EPOCH,
                )
                .await
                .unwrap();
            assert_eq!(
                before_model_race.cooldown_values,
                vec![None, None],
                "round {round}: selection snapshot should precede the simulated cross-instance model cooldown write"
            );
            store_a
                .set_json(
                    &model_cooldown_key,
                    &CachedValue {
                        value: format!("model-race-{round}"),
                    },
                    60,
                )
                .await
                .unwrap();
            let model_blocked = store_b
                .acquire_external_pool_lease(
                    pool_id,
                    "lease-model-cooldown-blocked",
                    TEST_EXTERNAL_POOL_COORDINATOR_EPOCH,
                    1,
                    2,
                    Some(StdDuration::from_secs(60)),
                    &cooldown_keys,
                )
                .await
                .unwrap();
            assert!(matches!(
                model_blocked,
                ExternalPoolLeaseAcquireResult::ModelCooldown { remaining: Some(_) }
            ));
            assert_eq!(
                store_a
                    .external_pool_coordinator_snapshot(
                        pool_id,
                        Some(StdDuration::from_secs(60)),
                        &cooldown_keys,
                        TEST_EXTERNAL_POOL_COORDINATOR_EPOCH,
                    )
                    .await
                    .unwrap()
                    .capacity,
                ExternalPoolCapacityState::default(),
                "round {round}: model cooldown race rejection must not occupy a pool or global lease"
            );
            store_a.del(&model_cooldown_key).await.unwrap();
        }

        let first_lease_id = match store_a
            .acquire_external_pool_lease(
                pool_id,
                "lease-first",
                TEST_EXTERNAL_POOL_COORDINATOR_EPOCH,
                1,
                2,
                Some(StdDuration::from_secs(60)),
                &cooldown_keys,
            )
            .await
            .unwrap()
        {
            ExternalPoolLeaseAcquireResult::Acquired {
                lease_id,
                pool_in_flight_requests: 1,
                global_in_flight_requests: 1,
            } => lease_id,
            outcome => panic!("first lease should be acquired: {outcome:?}"),
        };
        assert!(matches!(
            store_b
                .acquire_external_pool_lease(
                    pool_id,
                    "lease-pool-capacity-blocked",
                    TEST_EXTERNAL_POOL_COORDINATOR_EPOCH,
                    1,
                    2,
                    Some(StdDuration::from_secs(60)),
                    &cooldown_keys,
                )
                .await
                .unwrap(),
            ExternalPoolLeaseAcquireResult::PoolCapacityFull {
                in_flight_requests: 1
            }
        ));
        assert!(matches!(
            store_b
                .acquire_external_pool_lease(
                    other_pool_id,
                    "lease-global-capacity-blocked",
                    TEST_EXTERNAL_POOL_COORDINATOR_EPOCH,
                    1,
                    1,
                    Some(StdDuration::from_secs(60)),
                    &other_cooldown_keys,
                )
                .await
                .unwrap(),
            ExternalPoolLeaseAcquireResult::GlobalCapacityFull {
                in_flight_requests: 1
            }
        ));
        assert!(
            store_b
                .release_external_pool_confirmed_lease(pool_id, &first_lease_id)
                .await
                .unwrap()
        );
        assert!(
            !store_a
                .release_external_pool_confirmed_lease(pool_id, &first_lease_id)
                .await
                .unwrap(),
            "lease release must remain idempotent across managers"
        );

        let second_lease_id = match store_b
            .acquire_external_pool_lease(
                pool_id,
                "lease-second",
                TEST_EXTERNAL_POOL_COORDINATOR_EPOCH,
                1,
                1,
                Some(StdDuration::from_secs(60)),
                &cooldown_keys,
            )
            .await
            .unwrap()
        {
            ExternalPoolLeaseAcquireResult::Acquired { lease_id, .. } => lease_id,
            outcome => panic!("capacity should recover after release: {outcome:?}"),
        };
        assert!(
            second_lease_id != first_lease_id,
            "request-scoped lease IDs must remain unique across managers"
        );
        assert!(
            store_a
                .release_external_pool_confirmed_lease(pool_id, &second_lease_id)
                .await
                .unwrap()
        );

        let keys = external_pool_in_flight_keys(pool_id);
        let global_keys = external_pool_global_in_flight_keys();
        let stale_at = now_ms().saturating_sub(10_000);
        let mut manager = store_a.scheduler_capacity_manager();
        let _: () = redis::pipe()
            .cmd("ZADD")
            .arg(store_a.key(&keys.last_seen))
            .arg(stale_at)
            .arg("stale-lease")
            .cmd("ZADD")
            .arg(store_a.key(&keys.acquired))
            .arg(stale_at)
            .arg("stale-lease")
            .cmd("ZADD")
            .arg(store_a.key(&global_keys.last_seen))
            .arg(stale_at)
            .arg("stale-lease")
            .cmd("ZADD")
            .arg(store_a.key(&global_keys.acquired))
            .arg(stale_at)
            .arg("stale-lease")
            .query_async(&mut manager)
            .await
            .unwrap();
        let recovered_lease_id = match store_a
            .acquire_external_pool_lease(
                pool_id,
                "lease-recovered",
                TEST_EXTERNAL_POOL_COORDINATOR_EPOCH,
                1,
                1,
                Some(StdDuration::from_millis(1)),
                &cooldown_keys,
            )
            .await
            .unwrap()
        {
            ExternalPoolLeaseAcquireResult::Acquired {
                lease_id,
                pool_in_flight_requests: 1,
                global_in_flight_requests: 1,
            } => lease_id,
            outcome => panic!("expired leases should be pruned atomically: {outcome:?}"),
        };
        assert!(
            store_b
                .release_external_pool_confirmed_lease(pool_id, &recovered_lease_id)
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn redis_external_pool_commit_unknown_cleanup_tombstone_blocks_late_acquire() {
        let Some(config) = test_config() else {
            eprintln!("跳过 Redis 集成测试：未设置 KIRO_RS_TEST_REDIS_URL");
            return;
        };

        let store_a = RedisStore::connect(&config).await.unwrap();
        let store_b = RedisStore::connect(&config).await.unwrap();
        initialize_test_external_pool_coordinator(&store_a).await;
        let pool_id = 79;
        let cooldown_keys = vec![format!("external_pool:{pool_id}:cooldown")];

        for round in 0..3 {
            let cancelled_lease_id = format!("commit-unknown-{round}");
            assert!(
                !store_a
                    .release_external_pool_pending_lease(pool_id, &cancelled_lease_id)
                    .await
                    .unwrap(),
                "round {round}: preemptive cleanup has no committed lease to remove"
            );
            assert!(matches!(
                store_b
                    .acquire_external_pool_lease(
                        pool_id,
                        &cancelled_lease_id,
                        TEST_EXTERNAL_POOL_COORDINATOR_EPOCH,
                        1,
                        1,
                        Some(StdDuration::from_secs(60)),
                        &cooldown_keys,
                    )
                    .await
                    .unwrap(),
                ExternalPoolLeaseAcquireResult::Released
            ));
            assert_eq!(
                store_b
                    .external_pool_coordinator_snapshot(
                        pool_id,
                        Some(StdDuration::from_secs(60)),
                        &cooldown_keys,
                        TEST_EXTERNAL_POOL_COORDINATOR_EPOCH,
                    )
                    .await
                    .unwrap()
                    .capacity,
                ExternalPoolCapacityState::default(),
                "round {round}: a late acquire must not consume pool or global capacity"
            );

            let recovered_lease_id = format!("recovered-after-commit-unknown-{round}");
            assert!(matches!(
                store_b
                    .acquire_external_pool_lease(
                        pool_id,
                        &recovered_lease_id,
                        TEST_EXTERNAL_POOL_COORDINATOR_EPOCH,
                        1,
                        1,
                        Some(StdDuration::from_secs(60)),
                        &cooldown_keys,
                    )
                    .await
                    .unwrap(),
                ExternalPoolLeaseAcquireResult::Acquired { .. }
            ));
            assert!(
                store_a
                    .release_external_pool_confirmed_lease(pool_id, &recovered_lease_id)
                    .await
                    .unwrap(),
                "round {round}: capacity must remain releasable after recovery"
            );
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn redis_external_pool_atomic_acquire_never_oversells_across_managers() {
        let Some(config) = test_config() else {
            eprintln!("跳过 Redis 集成测试：未设置 KIRO_RS_TEST_REDIS_URL");
            return;
        };

        let store_a = RedisStore::connect(&config).await.unwrap();
        let store_b = RedisStore::connect(&config).await.unwrap();
        initialize_test_external_pool_coordinator(&store_a).await;
        let pool_id = 80;
        let cooldown_keys = vec![format!("external_pool:{pool_id}:cooldown")];

        for round in 0..50 {
            let lease_a = format!("manager-a-{round}");
            let lease_b = format!("manager-b-{round}");
            let (result_a, result_b) = tokio::join!(
                store_a.acquire_external_pool_lease(
                    pool_id,
                    &lease_a,
                    TEST_EXTERNAL_POOL_COORDINATOR_EPOCH,
                    1,
                    1,
                    Some(StdDuration::from_secs(60)),
                    &cooldown_keys,
                ),
                store_b.acquire_external_pool_lease(
                    pool_id,
                    &lease_b,
                    TEST_EXTERNAL_POOL_COORDINATOR_EPOCH,
                    1,
                    1,
                    Some(StdDuration::from_secs(60)),
                    &cooldown_keys,
                ),
            );
            let result_a = result_a.unwrap();
            let result_b = result_b.unwrap();
            let acquired = [(&lease_a, &result_a), (&lease_b, &result_b)]
                .into_iter()
                .filter_map(|(lease_id, result)| {
                    matches!(result, ExternalPoolLeaseAcquireResult::Acquired { .. })
                        .then_some(lease_id)
                })
                .collect::<Vec<_>>();
            assert_eq!(
                acquired.len(),
                1,
                "round {round}: exactly one manager may hold capacity: {result_a:?}, {result_b:?}"
            );
            assert!(
                [&result_a, &result_b].into_iter().any(|result| matches!(
                    result,
                    ExternalPoolLeaseAcquireResult::PoolCapacityFull {
                        in_flight_requests: 1
                    }
                )),
                "round {round}: the losing manager must observe the shared pool limit"
            );
            assert!(
                store_a
                    .release_external_pool_confirmed_lease(pool_id, acquired[0])
                    .await
                    .unwrap(),
                "round {round}: winning lease must be releasable"
            );
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn redis_external_pool_two_managers_sixty_pools_never_oversell_across_10k_competitions() {
        let Some(config) = test_config() else {
            eprintln!("跳过 Redis 集成测试：未设置 KIRO_RS_TEST_REDIS_URL");
            return;
        };

        let stores = [
            Arc::new(RedisStore::connect(&config).await.unwrap()),
            Arc::new(RedisStore::connect(&config).await.unwrap()),
        ];
        initialize_test_external_pool_coordinator(&stores[0]).await;
        let pool_ids = (1_000u64..1_060u64).collect::<Vec<_>>();
        let per_pool_limit = 1u32;
        let global_limit = 30u32;
        let requests_per_batch = 120usize;
        let batches = 84usize;
        let mut total_competitions = 0usize;

        for batch in 0..batches {
            let results = futures::future::join_all((0..requests_per_batch).map(|slot| {
                let store_index = (batch + slot) % stores.len();
                let store = stores[store_index].clone();
                let pool_id = pool_ids[(batch + slot) % pool_ids.len()];
                let lease_id = format!("manager-{store_index}-batch-{batch}-slot-{slot}");
                async move {
                    let cooldown_keys = vec![format!("external_pool:{pool_id}:cooldown")];
                    let result = store
                        .acquire_external_pool_lease(
                            pool_id,
                            &lease_id,
                            TEST_EXTERNAL_POOL_COORDINATOR_EPOCH,
                            per_pool_limit,
                            global_limit,
                            Some(StdDuration::from_secs(60)),
                            &cooldown_keys,
                        )
                        .await;
                    (store_index, pool_id, lease_id, result)
                }
            }))
            .await;
            total_competitions = total_competitions.saturating_add(results.len());

            let mut acquired = Vec::new();
            let mut acquired_per_pool = std::collections::HashMap::<u64, usize>::new();
            for (store_index, pool_id, lease_id, result) in results {
                match result.unwrap() {
                    ExternalPoolLeaseAcquireResult::Acquired {
                        pool_in_flight_requests,
                        global_in_flight_requests,
                        ..
                    } => {
                        assert!(
                            pool_in_flight_requests <= per_pool_limit,
                            "batch {batch}: Redis reported per-pool oversell"
                        );
                        assert!(
                            global_in_flight_requests <= global_limit,
                            "batch {batch}: Redis reported global oversell"
                        );
                        *acquired_per_pool.entry(pool_id).or_default() += 1;
                        acquired.push((store_index, pool_id, lease_id));
                    }
                    ExternalPoolLeaseAcquireResult::PoolCapacityFull { .. }
                    | ExternalPoolLeaseAcquireResult::GlobalCapacityFull { .. } => {}
                    other => panic!("batch {batch}: unexpected acquire result: {other:?}"),
                }
            }
            assert!(
                acquired.len() <= global_limit as usize,
                "batch {batch}: global capacity was oversold"
            );
            assert!(
                acquired_per_pool.values().all(|count| *count <= 1),
                "batch {batch}: a pool capacity was oversold: {acquired_per_pool:?}"
            );

            let releases = futures::future::join_all(acquired.into_iter().map(
                |(store_index, pool_id, lease_id)| {
                    let store = stores[store_index].clone();
                    async move {
                        store
                            .release_external_pool_confirmed_lease(pool_id, &lease_id)
                            .await
                    }
                },
            ))
            .await;
            assert!(
                releases
                    .into_iter()
                    .all(|released| matches!(released, Ok(true))),
                "batch {batch}: every confirmed lease must be released exactly once"
            );
        }

        assert!(total_competitions >= 10_000);
        let requests = pool_ids
            .iter()
            .map(|pool_id| ExternalPoolCoordinatorSnapshotRequest {
                pool_id: *pool_id,
                cooldown_keys: vec![format!("external_pool:{pool_id}:cooldown")],
                transient_failure_key: format!("external_pool:{pool_id}:transient_failures"),
                quality_key: None,
            })
            .collect::<Vec<_>>();
        let snapshots = stores[0]
            .external_pool_coordinator_snapshots(
                &requests,
                Some(StdDuration::from_secs(60)),
                TEST_EXTERNAL_POOL_COORDINATOR_EPOCH,
            )
            .await
            .unwrap();
        assert_eq!(snapshots.len(), 60);
        assert!(
            snapshots
                .iter()
                .all(|snapshot| snapshot.capacity == ExternalPoolCapacityState::default()),
            "all confirmed leases must be cleared after 10k competitions"
        );

        let mut manager = stores[0].scheduler_capacity_manager();
        for pool_id in pool_ids {
            let keys = external_pool_in_flight_keys(pool_id);
            let tombstones: i64 = redis::cmd("ZCARD")
                .arg(stores[0].key(&keys.released))
                .query_async(&mut manager)
                .await
                .unwrap();
            assert_eq!(
                tombstones, 0,
                "confirmed release must not create pending tombstones for pool {pool_id}"
            );
        }
    }

    #[tokio::test]
    async fn redis_external_pool_confirmed_release_keeps_tombstones_empty_for_10k_rounds() {
        let Some(config) = test_config() else {
            eprintln!("跳过 Redis 集成测试：未设置 KIRO_RS_TEST_REDIS_URL");
            return;
        };

        let store = RedisStore::connect(&config).await.unwrap();
        initialize_test_external_pool_coordinator(&store).await;
        let pool_id = 81;
        let cooldown_keys = vec![format!("external_pool:{pool_id}:cooldown")];
        for round in 0..10_000 {
            let lease_id = format!("confirmed-{round}");
            assert!(matches!(
                store
                    .acquire_external_pool_lease(
                        pool_id,
                        &lease_id,
                        TEST_EXTERNAL_POOL_COORDINATOR_EPOCH,
                        1,
                        1,
                        Some(StdDuration::from_secs(60)),
                        &cooldown_keys,
                    )
                    .await
                    .unwrap(),
                ExternalPoolLeaseAcquireResult::Acquired { .. }
            ));
            assert!(
                store
                    .release_external_pool_confirmed_lease(pool_id, &lease_id)
                    .await
                    .unwrap()
            );
        }

        let keys = external_pool_in_flight_keys(pool_id);
        let mut manager = store.scheduler_capacity_manager();
        let tombstones: i64 = redis::cmd("ZCARD")
            .arg(store.key(&keys.released))
            .query_async(&mut manager)
            .await
            .unwrap();
        assert_eq!(tombstones, 0);
        let snapshot = store
            .external_pool_coordinator_snapshot(
                pool_id,
                Some(StdDuration::from_secs(60)),
                &cooldown_keys,
                TEST_EXTERNAL_POOL_COORDINATOR_EPOCH,
            )
            .await
            .unwrap();
        assert_eq!(snapshot.capacity, ExternalPoolCapacityState::default());
    }

    #[tokio::test]
    async fn redis_external_pool_pending_tombstone_expiry_never_shortens_newer_score() {
        let Some(config) = test_config() else {
            eprintln!("跳过 Redis 集成测试：未设置 KIRO_RS_TEST_REDIS_URL");
            return;
        };

        let store = RedisStore::connect(&config).await.unwrap();
        let pool_id = 82;
        let keys = external_pool_in_flight_keys(pool_id);
        let released_key = store.key(&keys.released);
        let mut manager = store.scheduler_capacity_manager();
        let redis_time: (i64, i64) = redis::cmd("TIME").query_async(&mut manager).await.unwrap();
        let now_ms = redis_time.0 * 1_000 + redis_time.1 / 1_000;
        let later_expiry = now_ms + 10 * 60 * 1_000;
        let _: () = redis::pipe()
            .cmd("ZADD")
            .arg(&released_key)
            .arg(later_expiry)
            .arg("newer-pending")
            .cmd("PEXPIREAT")
            .arg(&released_key)
            .arg(later_expiry)
            .query_async(&mut manager)
            .await
            .unwrap();

        assert!(
            !store
                .release_external_pool_pending_lease(pool_id, "older-pending")
                .await
                .unwrap()
        );
        let ttl_ms: i64 = redis::cmd("PTTL")
            .arg(&released_key)
            .query_async(&mut manager)
            .await
            .unwrap();
        assert!(
            ttl_ms > 9 * 60 * 1_000,
            "an older pending cleanup shortened the newer tombstone TTL: {ttl_ms}ms"
        );
        let tombstones: i64 = redis::cmd("ZCARD")
            .arg(&released_key)
            .query_async(&mut manager)
            .await
            .unwrap();
        assert_eq!(tombstones, 2);
    }

    #[tokio::test]
    async fn redis_external_pool_queue_leases_enforce_cross_manager_limit_and_idempotence() {
        let Some(config) = test_config() else {
            eprintln!("跳过 Redis 集成测试：未设置 KIRO_RS_TEST_REDIS_URL");
            return;
        };

        let store_a = RedisStore::connect(&config).await.unwrap();
        let store_b = RedisStore::connect(&config).await.unwrap();
        assert!(
            store_a
                .try_enter_external_pool_dispatch_queue("manager-a:waiter-1", 1, 60)
                .await
                .unwrap()
        );
        assert!(
            store_b
                .try_enter_external_pool_dispatch_queue("manager-a:waiter-1", 1, 60)
                .await
                .unwrap(),
            "retrying the same external waiter must remain admitted at the limit"
        );
        assert!(
            !store_b
                .try_enter_external_pool_dispatch_queue("manager-b:waiter-1", 1, 60)
                .await
                .unwrap(),
            "another manager must observe the shared external queue limit"
        );
        assert!(
            !store_b
                .leave_external_pool_dispatch_queue("missing-waiter")
                .await
                .unwrap(),
            "an unknown release must not remove another external waiter"
        );
        assert_eq!(
            store_a.external_pool_dispatch_queue_size().await.unwrap(),
            1
        );
        assert!(
            store_a
                .leave_external_pool_dispatch_queue("manager-a:waiter-1")
                .await
                .unwrap()
        );
        assert!(
            !store_a
                .leave_external_pool_dispatch_queue("manager-a:waiter-1")
                .await
                .unwrap(),
            "external queue release must be idempotent"
        );
        assert_eq!(
            store_a.external_pool_dispatch_queue_size().await.unwrap(),
            0
        );
    }

    #[tokio::test]
    async fn redis_external_pool_queue_prunes_stale_leases_before_admission() {
        let Some(config) = test_config() else {
            eprintln!("跳过 Redis 集成测试：未设置 KIRO_RS_TEST_REDIS_URL");
            return;
        };

        let store = RedisStore::connect(&config).await.unwrap();
        let queue_key = store.key(external_pool_global_queue_key());
        let mut manager = store.scheduler_capacity_manager();
        let _: i64 = redis::cmd("ZADD")
            .arg(&queue_key)
            .arg(1)
            .arg("expired-waiter")
            .query_async(&mut manager)
            .await
            .unwrap();

        assert!(
            store
                .try_enter_external_pool_dispatch_queue("live-waiter", 1, 60)
                .await
                .unwrap(),
            "an expired external waiter must not consume the queue limit"
        );
        assert_eq!(store.external_pool_dispatch_queue_size().await.unwrap(), 1);
        let expired_score: Option<f64> = redis::cmd("ZSCORE")
            .arg(&queue_key)
            .arg("expired-waiter")
            .query_async(&mut manager)
            .await
            .unwrap();
        assert!(expired_score.is_none());
        assert!(
            store
                .leave_external_pool_dispatch_queue("live-waiter")
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn redis_external_pool_queue_commit_unknown_cleanup_only_removes_its_waiter() {
        let Some(config) = test_config() else {
            eprintln!("跳过 Redis 集成测试：未设置 KIRO_RS_TEST_REDIS_URL");
            return;
        };

        let store = RedisStore::connect(&config).await.unwrap();
        let _unknown_result = store
            .try_enter_external_pool_dispatch_queue("commit-unknown", 2, 60)
            .await
            .unwrap();
        assert!(
            store
                .try_enter_external_pool_dispatch_queue("unrelated-waiter", 2, 60)
                .await
                .unwrap()
        );

        assert!(
            store
                .leave_external_pool_dispatch_queue("commit-unknown")
                .await
                .unwrap()
        );
        assert!(
            !store
                .leave_external_pool_dispatch_queue("commit-unknown")
                .await
                .unwrap()
        );
        assert_eq!(
            store.external_pool_dispatch_queue_size().await.unwrap(),
            1,
            "commit-unknown cleanup must preserve unrelated external waiters"
        );
        assert!(
            store
                .leave_external_pool_dispatch_queue("unrelated-waiter")
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn redis_external_pool_queue_admission_and_renewal_only_update_their_own_lease() {
        let Some(config) = test_config() else {
            eprintln!("跳过 Redis 集成测试：未设置 KIRO_RS_TEST_REDIS_URL");
            return;
        };

        let store = RedisStore::connect(&config).await.unwrap();
        let queue_key = store.key(external_pool_global_queue_key());
        assert!(
            store
                .try_enter_external_pool_dispatch_queue("earlier-waiter", 2, 60)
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
                .try_enter_external_pool_dispatch_queue("later-waiter", 2, 120)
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
                .renew_external_pool_dispatch_queue("earlier-waiter", 180)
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
                .renew_external_pool_dispatch_queue("missing-waiter", 180)
                .await
                .unwrap()
        );

        assert!(
            store
                .leave_external_pool_dispatch_queue("earlier-waiter")
                .await
                .unwrap()
        );
        assert!(
            store
                .leave_external_pool_dispatch_queue("later-waiter")
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn redis_scheduler_weighted_in_flight_acquire_release_and_cleanup() {
        let Some(config) = test_config() else {
            eprintln!("跳过 Redis 集成测试：未设置 KIRO_RS_TEST_REDIS_URL");
            return;
        };

        let store = RedisStore::connect(&config).await.unwrap();
        let credential_id = 90;
        let lease_a = store.next_in_flight_lease_id().await.unwrap();
        assert_eq!(
            store
                .acquire_dispatch_lease(
                    credential_id,
                    lease_a,
                    4,
                    4,
                    4,
                    Some(StdDuration::from_secs(60)),
                    "api",
                )
                .await
                .unwrap(),
            Some(4)
        );
        assert_eq!(
            store
                .global_capacity_state()
                .await
                .unwrap()
                .in_flight_requests,
            4
        );

        let lease_b = store.next_in_flight_lease_id().await.unwrap();
        assert!(
            store
                .acquire_dispatch_lease(
                    credential_id,
                    lease_b,
                    4,
                    4,
                    1,
                    Some(StdDuration::from_secs(60)),
                    "api",
                )
                .await
                .unwrap()
                .is_none()
        );

        assert!(
            store
                .release_in_flight_lease(credential_id, lease_a)
                .await
                .unwrap()
        );
        assert_eq!(
            store
                .global_capacity_state()
                .await
                .unwrap()
                .in_flight_requests,
            0
        );

        let lease_c = store.next_in_flight_lease_id().await.unwrap();
        assert!(
            store
                .acquire_dispatch_lease(
                    credential_id,
                    lease_c,
                    4,
                    4,
                    4,
                    Some(StdDuration::from_millis(1)),
                    "stream",
                )
                .await
                .unwrap()
                .is_some()
        );
        tokio::time::sleep(StdDuration::from_millis(5)).await;
        assert_eq!(
            store
                .cleanup_expired_in_flight_leases(&[credential_id], StdDuration::from_millis(1))
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            store
                .global_capacity_state()
                .await
                .unwrap()
                .in_flight_requests,
            0
        );
    }

    #[tokio::test]
    async fn redis_scheduler_clearing_one_weighted_credential_keeps_other_global_count() {
        let Some(config) = test_config() else {
            eprintln!("跳过 Redis 集成测试：未设置 KIRO_RS_TEST_REDIS_URL");
            return;
        };

        let store = RedisStore::connect(&config).await.unwrap();
        let first_id = 91;
        let second_id = 92;
        let first_lease = store.next_in_flight_lease_id().await.unwrap();
        let second_lease = store.next_in_flight_lease_id().await.unwrap();
        assert!(
            store
                .acquire_dispatch_lease(
                    first_id,
                    first_lease,
                    8,
                    16,
                    4,
                    Some(StdDuration::from_secs(60)),
                    "api",
                )
                .await
                .unwrap()
                .is_some()
        );
        assert!(
            store
                .acquire_dispatch_lease(
                    second_id,
                    second_lease,
                    8,
                    16,
                    2,
                    Some(StdDuration::from_secs(60)),
                    "api",
                )
                .await
                .unwrap()
                .is_some()
        );
        assert_eq!(
            store
                .global_capacity_state()
                .await
                .unwrap()
                .in_flight_requests,
            6
        );

        assert_eq!(
            store.clear_in_flight_leases(first_id, None).await.unwrap(),
            1
        );
        assert_eq!(
            store
                .global_capacity_state()
                .await
                .unwrap()
                .in_flight_requests,
            2
        );
        let states = store
            .scheduler_state_for_credentials(&[first_id, second_id])
            .await
            .unwrap();
        assert_eq!(states.get(&first_id).unwrap().in_flight_leases.len(), 0);
        assert_eq!(states.get(&second_id).unwrap().in_flight_leases.len(), 1);

        assert!(
            store
                .release_in_flight_lease(second_id, second_lease)
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn redis_scheduler_late_touch_after_release_does_not_reoccupy_capacity() {
        let Some(config) = test_config() else {
            eprintln!("跳过 Redis 集成测试：未设置 KIRO_RS_TEST_REDIS_URL");
            return;
        };

        let store = RedisStore::connect(&config).await.unwrap();
        let credential_id = 42;
        let lease_a = store.next_in_flight_lease_id().await.unwrap();
        assert!(
            store
                .acquire_in_flight_lease(
                    credential_id,
                    lease_a,
                    1,
                    Some(StdDuration::from_secs(60)),
                    "stream",
                )
                .await
                .unwrap()
                .is_some()
        );
        assert!(
            store
                .release_in_flight_lease(credential_id, lease_a)
                .await
                .unwrap()
        );

        store
            .touch_in_flight_lease(credential_id, lease_a)
            .await
            .unwrap();
        store
            .set_in_flight_lease_kind(credential_id, lease_a, "stream")
            .await
            .unwrap();
        assert_eq!(
            store
                .global_capacity_state()
                .await
                .unwrap()
                .in_flight_requests,
            0
        );
        let state = store
            .scheduler_state_for_credentials(&[credential_id])
            .await
            .unwrap();
        assert_eq!(state.get(&credential_id).unwrap().in_flight_leases.len(), 0);

        let lease_b = store.next_in_flight_lease_id().await.unwrap();
        assert!(
            store
                .acquire_in_flight_lease(
                    credential_id,
                    lease_b,
                    1,
                    Some(StdDuration::from_secs(60)),
                    "stream",
                )
                .await
                .unwrap()
                .is_some()
        );
    }

    async fn redis_now_ms_for_test(store: &RedisStore) -> i64 {
        let mut manager = store.scheduler_capacity_manager();
        let (secs, micros): (i64, i64) =
            redis::cmd("TIME").query_async(&mut manager).await.unwrap();
        secs * 1_000 + micros / 1_000
    }

    #[tokio::test]
    async fn redis_session_index_prunes_expired_session_members_on_write() {
        let Some(config) = test_config() else {
            eprintln!("跳过 Redis 集成测试：未设置 KIRO_RS_TEST_REDIS_URL");
            return;
        };
        let store = RedisStore::connect(&config).await.unwrap();
        let credential_id = 91;
        let binding = SchedulerSessionBinding {
            credential_id,
            last_used_at: Utc::now(),
            soft_failure_count: 0,
        };
        for idx in 0..500 {
            store
                .set_session_binding(&format!("expiring-{idx}"), &binding, 1)
                .await
                .unwrap();
        }
        // 生产中凭据持续有流量，集合整体 TTL 一直被刷新；这里用一次长 TTL 写入模拟这一点，
        // 否则集合会随最后一次短 TTL 写入整体过期，测不到成员泄漏。
        store
            .set_session_binding("live-0", &binding, 600)
            .await
            .unwrap();
        tokio::time::sleep(StdDuration::from_millis(2_100)).await;

        let live_sessions = 50;
        for round in 0..300 {
            store
                .set_session_binding(&format!("live-{}", round % live_sessions), &binding, 600)
                .await
                .unwrap();
        }

        let index_key = store.key(sessions_by_credential_key(credential_id));
        let mut manager = store.scheduler_manager();
        let members: i64 = redis::cmd("SCARD")
            .arg(&index_key)
            .query_async(&mut manager)
            .await
            .unwrap();
        assert!(
            members <= (live_sessions * 2 + 20) as i64,
            "dead session members must be pruned on write, got {members}"
        );
        assert!(members >= live_sessions as i64, "live members must be kept");
        assert_eq!(
            store
                .delete_sessions_for_credential(credential_id)
                .await
                .unwrap(),
            live_sessions
        );
    }

    #[tokio::test]
    async fn redis_scheduler_release_tombstones_are_per_lease_keys_with_ttl() {
        let Some(config) = test_config() else {
            eprintln!("跳过 Redis 集成测试：未设置 KIRO_RS_TEST_REDIS_URL");
            return;
        };
        let store = RedisStore::connect(&config).await.unwrap();
        let credential_id = 92;
        let mut last_lease_id = 0;
        for _ in 0..2_000 {
            last_lease_id = store.next_in_flight_lease_id().await.unwrap();
            store
                .release_in_flight_lease_with_tombstone(credential_id, last_lease_id)
                .await
                .unwrap();
        }

        let mut manager = store.scheduler_capacity_manager();
        let legacy_set: i64 = redis::cmd("EXISTS")
            .arg(store.key(&in_flight_keys(credential_id).released))
            .query_async(&mut manager)
            .await
            .unwrap();
        assert_eq!(
            legacy_set, 0,
            "release must not grow the legacy tombstone SET"
        );
        let ttl_ms: i64 = redis::cmd("PTTL")
            .arg(store.key(in_flight_released_tombstone_key(
                credential_id,
                &last_lease_id.to_string(),
            )))
            .query_async(&mut manager)
            .await
            .unwrap();
        assert!(
            ttl_ms > 0 && ttl_ms <= SCHEDULER_RELEASED_LEASE_TOMBSTONE_TTL_SECS * 1_000,
            "per-lease tombstone must carry its own TTL, got {ttl_ms}ms"
        );
    }

    #[tokio::test]
    async fn redis_scheduler_legacy_tombstone_set_still_blocks_late_acquire() {
        let Some(config) = test_config() else {
            eprintln!("跳过 Redis 集成测试：未设置 KIRO_RS_TEST_REDIS_URL");
            return;
        };
        let store = RedisStore::connect(&config).await.unwrap();
        let credential_id = 93;
        let lease_id = store.next_in_flight_lease_id().await.unwrap();
        let mut manager = store.scheduler_capacity_manager();
        let _: () = redis::cmd("SADD")
            .arg(store.key(&in_flight_keys(credential_id).released))
            .arg(lease_id.to_string())
            .query_async(&mut manager)
            .await
            .unwrap();
        assert!(
            store
                .acquire_in_flight_lease(
                    credential_id,
                    lease_id,
                    1,
                    Some(StdDuration::from_secs(60)),
                    "stream",
                )
                .await
                .unwrap()
                .is_none(),
            "tombstones written by an older instance must still block the late acquire"
        );
    }

    #[tokio::test]
    async fn redis_in_flight_lease_expiry_uses_redis_time_not_caller_clock() {
        let Some(config) = test_config() else {
            eprintln!("跳过 Redis 集成测试：未设置 KIRO_RS_TEST_REDIS_URL");
            return;
        };
        let store = RedisStore::connect(&config).await.unwrap();
        let credential_id = 94;
        let max_age = StdDuration::from_secs(60);
        let redis_now = redis_now_ms_for_test(&store).await;
        let stale = redis_now - (max_age.as_millis() as i64 + 5_000);
        let fresh = redis_now - (max_age.as_millis() as i64 - 5_000);
        let keys = in_flight_keys(credential_id);
        let global_keys = global_in_flight_keys();
        let mut manager = store.scheduler_capacity_manager();
        for (member, score) in [("stale-lease", stale), ("fresh-lease", fresh)] {
            let _: () = redis::pipe()
                .cmd("ZADD")
                .arg(store.key(&keys.last_seen))
                .arg(score)
                .arg(member)
                .cmd("ZADD")
                .arg(store.key(&keys.acquired))
                .arg(score)
                .arg(member)
                .cmd("ZADD")
                .arg(store.key(&global_keys.last_seen))
                .arg(score)
                .arg(member)
                .cmd("ZADD")
                .arg(store.key(&global_keys.acquired))
                .arg(score)
                .arg(member)
                .query_async(&mut manager)
                .await
                .unwrap();
        }

        assert_eq!(
            store
                .cleanup_expired_in_flight_leases(&[credential_id], max_age)
                .await
                .unwrap(),
            1
        );
        let remaining: Vec<String> = redis::cmd("ZRANGE")
            .arg(store.key(&keys.last_seen))
            .arg(0)
            .arg(-1)
            .query_async(&mut manager)
            .await
            .unwrap();
        assert_eq!(remaining, vec!["fresh-lease".to_string()]);
        let _ = store.clear_in_flight_leases(credential_id, None).await;
    }

    #[tokio::test]
    async fn redis_scheduler_state_reports_lease_idle_time_on_local_clock() {
        let Some(config) = test_config() else {
            eprintln!("跳过 Redis 集成测试：未设置 KIRO_RS_TEST_REDIS_URL");
            return;
        };
        let store = RedisStore::connect(&config).await.unwrap();
        let credential_id = 95;
        let idle_ms = 7_000;
        let score = redis_now_ms_for_test(&store).await - idle_ms;
        let keys = in_flight_keys(credential_id);
        let mut manager = store.scheduler_capacity_manager();
        let _: () = redis::pipe()
            .cmd("ZADD")
            .arg(store.key(&keys.last_seen))
            .arg(score)
            .arg("12345")
            .cmd("ZADD")
            .arg(store.key(&keys.acquired))
            .arg(score)
            .arg("12345")
            .query_async(&mut manager)
            .await
            .unwrap();

        let states = store
            .scheduler_state_for_credentials(&[credential_id])
            .await
            .unwrap();
        let lease = &states.get(&credential_id).unwrap().in_flight_leases[0];
        let observed_idle = now_ms() - lease.last_seen_at_ms;
        assert!(
            (observed_idle - idle_ms).abs() < 1_000,
            "lease idle time must match Redis-side idle time on the local clock, got {observed_idle}ms"
        );
        let _ = store.clear_in_flight_leases(credential_id, None).await;
    }

    #[tokio::test]
    async fn redis_scheduler_tombstone_blocks_late_acquire_after_release() {
        let Some(config) = test_config() else {
            eprintln!("跳过 Redis 集成测试：未设置 KIRO_RS_TEST_REDIS_URL");
            return;
        };

        let store = RedisStore::connect(&config).await.unwrap();
        let credential_id = 43;
        let lease_id = store.next_in_flight_lease_id().await.unwrap();

        assert!(
            !store
                .release_in_flight_lease_with_tombstone(credential_id, lease_id)
                .await
                .unwrap(),
            "release may run before a timed-out Redis acquire has actually written the lease"
        );
        assert!(
            store
                .acquire_in_flight_lease(
                    credential_id,
                    lease_id,
                    1,
                    Some(StdDuration::from_secs(60)),
                    "stream",
                )
                .await
                .unwrap()
                .is_none(),
            "a late acquire for a released lease must not reoccupy Redis capacity"
        );
        assert_eq!(
            store
                .global_capacity_state()
                .await
                .unwrap()
                .in_flight_requests,
            0
        );
        let state = store
            .scheduler_state_for_credentials(&[credential_id])
            .await
            .unwrap();
        assert_eq!(state.get(&credential_id).unwrap().in_flight_leases.len(), 0);

        let next_lease_id = store.next_in_flight_lease_id().await.unwrap();
        assert!(
            store
                .acquire_in_flight_lease(
                    credential_id,
                    next_lease_id,
                    1,
                    Some(StdDuration::from_secs(60)),
                    "stream",
                )
                .await
                .unwrap()
                .is_some(),
            "tombstone must only block the released lease id"
        );
        assert!(
            store
                .release_in_flight_lease(credential_id, next_lease_id)
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn redis_scheduler_refresh_lock_is_exclusive() {
        let Some(config) = test_config() else {
            eprintln!("跳过 Redis 集成测试：未设置 KIRO_RS_TEST_REDIS_URL");
            return;
        };

        let store = RedisStore::connect(&config).await.unwrap();
        let lock = store.acquire_refresh_lock(11, 30).await.unwrap().unwrap();
        assert!(store.acquire_refresh_lock(11, 30).await.unwrap().is_none());
        assert!(store.release_refresh_lock(11, &lock).await.unwrap());
        assert!(store.acquire_refresh_lock(11, 30).await.unwrap().is_some());
    }
}
