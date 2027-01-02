//! Token 管理模块
//!
//! 负责 Token 过期检测和刷新，支持 Social 和 IdC 认证方式
//! 支持多凭据 (MultiTokenManager) 管理

use chrono::{DateTime, Utc};
use futures::FutureExt;
use parking_lot::{Mutex, RwLock};
use sha2::{Digest, Sha256};
use tokio::sync::{Mutex as TokioMutex, Notify, OwnedSemaphorePermit, Semaphore, oneshot};
use tokio::task::JoinHandle;

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::error::Error as StdError;
use std::fmt;
use std::future::Future;
use std::panic::AssertUnwindSafe;
#[cfg(test)]
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration as StdDuration, Instant};

use crate::anthropic::inference_attempt_budget::{
    AuxiliaryAttemptBudget, AuxiliaryAttemptBudgetExhausted, AuxiliaryAttemptKind,
};
use crate::common::capacity_signal::{CapacitySignal, CapacityWaiter};
use crate::http_client::ProxyConfig;
use crate::kiro::call_trace::{
    AccountRejectReason, RejectedAccountSample, SelectionFailureStage, SelectionFailureSummary,
};
use crate::kiro::machine_id;
use crate::kiro::model::available_models::{
    KiroModelCapabilityCohort, KiroModelCapabilityCohortKey,
};
use crate::kiro::model::credentials::{KiroCredentials, profile_arn_region};
use crate::kiro::model::usage_limits::UsageLimitsResponse;
use crate::model::config::{
    Config, MAX_TOKEN_REFRESH_BACKGROUND_INTERVAL_SECS, MAX_TOKEN_REFRESH_BACKGROUND_LEAD_SECS,
    MAX_TOKEN_REFRESH_BURST, MAX_TOKEN_REFRESH_MAX_RPM, MIN_TOKEN_REFRESH_BACKGROUND_INTERVAL_SECS,
    MIN_TOKEN_REFRESH_BACKGROUND_LEAD_SECS, MIN_TOKEN_REFRESH_BURST, MIN_TOKEN_REFRESH_MAX_RPM,
    SchedulingJitterConfig,
};
use crate::storage::account_events::{
    AccountEvent, AccountEventKind, AccountSource, quota_transition, record_account_event,
};
use crate::storage::postgres::{
    AccountQuotaFigures, CredentialAccountInfoRow, CredentialRefreshExpectedContext,
    CredentialRefreshFieldsCasOutcome, CredentialRefreshFieldsPatch,
    CredentialRuntimeDisabledReasonPatch, CredentialRuntimeFailureCounts,
    CredentialRuntimeStateMutationResult, CredentialRuntimeStatePatch, CredentialRuntimeStateRow,
    CredentialStatsDeltaRow, CredentialUpsertCasOutcome, CredentialWithRuntimePatchCasOutcome,
    PostgresStore,
};
use crate::storage::redis_cache::{
    DispatchLeaseOutcome, RedisRefreshBegin, RedisRefreshFailure, RedisRefreshFailureKind,
    RedisRefreshFailureOutcome, RedisRefreshFailureStage, RedisRefreshHealthClaim,
    RedisRefreshLease, RedisStore, SchedulerCredentialState, SchedulerGlobalCapacityState,
    SchedulerHealthState, SchedulerSelectionReservation, SchedulerSessionBinding,
};

use super::account_state::{
    CredentialEntry, CredentialModelCooldown, CredentialRiskControlReason, DisabledReason,
    InFlightLease, ProxyResourceAvailability, ProxyResourceRuntime, SessionBinding,
};
use super::admin_snapshot::{
    CredentialProfileSnapshot, ManagerAccountStateCounts, ManagerBaseSnapshot,
    ManagerRuntimeSnapshot, ManagerSnapshot, ManagerSummarySnapshot, base_snapshot_from_entry,
    profile_snapshot_from_entry, runtime_snapshot_from_entry,
};
use super::auxiliary::{
    AuxiliaryConcurrencyController, AuxiliaryConcurrencySaturated, AuxiliaryConcurrencySnapshot,
    AuxiliaryRuntime, RefreshClientCacheSnapshot, TokenRefreshAdmissionRejected,
    TokenRefreshAdmissionSnapshot,
};
use super::capacity::{
    credential_catalog_lists_model, credential_is_dispatch_candidate, credential_is_dispatchable,
    credential_is_temporarily_available, credential_is_usable_for_model,
    credential_proxy_availability, credential_proxy_is_dispatchable,
    effective_max_concurrent_requests, effective_weight_for_limit,
    eligible_credential_has_capacity, entry_has_concurrency_capacity,
    global_has_concurrency_capacity, normalize_capacity_weight_units, proxy_unavailable_error,
};
#[cfg(test)]
use super::concurrency::record_released_in_flight_lease_tombstone;
use super::concurrency::{
    DispatchQueueGuard, InFlightLeaseGuard, ReleasedInFlightLeaseTombstones,
    SchedulerRedisReleaseDispatcher, SessionConcurrency, SessionConcurrencySlot,
    filter_released_in_flight_leases_from_scheduler_states, session_in_flight_on,
};
use super::cooldown::{
    entry_any_cooldown_remaining, entry_cooldown_remaining, entry_global_cooldown_remaining,
    entry_refresh_block_remaining, model_state_key,
};
use super::degrade;
use super::dispatch_progress::DispatchProgress;
use super::fleet_breaker;
use super::queue::{
    DispatchWindow, concurrency_blocked_count, effective_concurrency_range_for_candidates,
    format_effective_concurrency_range, min_dispatch_wait, rate_limit_blocked_count,
};
use super::redis_runtime::{
    apply_scheduler_states as apply_redis_scheduler_states,
    apply_scheduler_states_for_ids as apply_redis_scheduler_states_for_ids,
    apply_scheduler_states_for_ids_with_global_rpm as apply_redis_scheduler_states_for_ids_with_global_rpm,
    apply_scheduler_states_with_global_rpm as apply_redis_scheduler_states_with_global_rpm,
    clear_scheduler_state_for_credential_local, clear_scheduler_state_for_credential_redis,
    publish_credentials_changed as publish_redis_credentials_changed,
    publish_kiro_version_state_changed as publish_redis_kiro_version_state_changed,
    publish_runtime_config_changed as publish_redis_runtime_config_changed,
    token_refreshed_event_payload,
};
use super::refresh::{
    RefreshFailure, RefreshFailureKind, RefreshFailureStage, RefreshSendAdmission,
    get_usage_limits, is_token_expired, is_token_expiring_within_secs, refresh_token_with_client,
    refresh_token_with_region_rotation, set_overage_status, validate_refresh_token,
};
use super::route_state::{LocalPoolRouteState, LocalPoolRouteStateKind};
use super::rpm::{
    effective_rpm, entry_rate_limit_remaining, entry_rate_limit_window_remaining,
    rate_limit_interval_for_rpm,
};
use super::scheduler_error::{LocalSchedulerError, LocalSchedulerErrorKind};
use super::selection::{
    ACTIVE_SESSION_WINDOW_SECS, LoadBalancingMode, StickyTier, select_candidate,
};
use super::sticky::{
    MAX_SESSION_SOFT_FAILURES, SESSION_BINDING_TTL_SECS,
    bind_session_to_credential as bind_sticky_session_to_credential,
    bound_credential_id as sticky_bound_credential_id,
    cache_redis_binding as cache_sticky_redis_binding,
    clear_session_soft_failure as clear_sticky_session_soft_failure,
    record_session_soft_failure as record_sticky_session_soft_failure,
    unbind_session_if_bound_to as unbind_sticky_session_if_bound_to,
    unbind_sessions_for_credential as unbind_sticky_sessions_for_credential,
};
use super::storage_task::{
    block_on_storage, spawn_best_effort_storage_task, spawn_critical_storage_task,
};
use super::strategy::{
    effective_warmup_weight, entry_effective_health_mut, record_local_selection,
    refresh_local_selection_windows_locked, warmup_weight_floor,
};
use super::types::{
    AcquireMode, CallContext, CredentialAuthUpdate, DispatchAdmission,
    EXTERNAL_CREDENTIAL_CONTEXT_ID, InFlightKind, TransientFailureKind,
};

#[cfg(test)]
use super::refresh::{
    is_invalid_grant_response, usage_limits_amz_user_agent, usage_limits_user_agent,
};
#[cfg(test)]
use super::strategy::scheduler_score_with_config;
#[cfg(test)]
use chrono::Duration;

#[path = "refusal_health.rs"]
mod refusal_health;
pub(crate) use refusal_health::ModelAccessReview;
pub use refusal_health::RefusalProtectionConfig;

macro_rules! local_scheduler_bail {
    ($kind:expr, $($arg:tt)*) => {
        return Err(LocalSchedulerError::new($kind, format!($($arg)*)).into())
    };
}

fn sha256_hex(input: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    let result = hasher.finalize();
    format!("{:x}", result)
}

fn parse_load_balancing_mode(config: &Config) -> anyhow::Result<LoadBalancingMode> {
    config
        .load_balancing_mode
        .parse::<LoadBalancingMode>()
        .map_err(anyhow::Error::msg)
}

fn validate_token_refresh_admission_config(config: &Config) -> anyhow::Result<()> {
    if !(MIN_TOKEN_REFRESH_MAX_RPM..=MAX_TOKEN_REFRESH_MAX_RPM)
        .contains(&config.token_refresh_max_rpm)
    {
        anyhow::bail!(
            "tokenRefreshMaxRpm must be between {} and {}",
            MIN_TOKEN_REFRESH_MAX_RPM,
            MAX_TOKEN_REFRESH_MAX_RPM
        );
    }
    if !(MIN_TOKEN_REFRESH_BURST..=MAX_TOKEN_REFRESH_BURST).contains(&config.token_refresh_burst) {
        anyhow::bail!(
            "tokenRefreshBurst must be between {} and {}",
            MIN_TOKEN_REFRESH_BURST,
            MAX_TOKEN_REFRESH_BURST
        );
    }
    if !(MIN_TOKEN_REFRESH_BACKGROUND_INTERVAL_SECS..=MAX_TOKEN_REFRESH_BACKGROUND_INTERVAL_SECS)
        .contains(&config.token_refresh_background_interval_secs)
    {
        anyhow::bail!(
            "tokenRefreshBackgroundIntervalSecs must be between {} and {}",
            MIN_TOKEN_REFRESH_BACKGROUND_INTERVAL_SECS,
            MAX_TOKEN_REFRESH_BACKGROUND_INTERVAL_SECS
        );
    }
    if !(MIN_TOKEN_REFRESH_BACKGROUND_LEAD_SECS..=MAX_TOKEN_REFRESH_BACKGROUND_LEAD_SECS)
        .contains(&config.token_refresh_background_lead_secs)
    {
        anyhow::bail!(
            "tokenRefreshBackgroundLeadSecs must be between {} and {}",
            MIN_TOKEN_REFRESH_BACKGROUND_LEAD_SECS,
            MAX_TOKEN_REFRESH_BACKGROUND_LEAD_SECS
        );
    }
    Ok(())
}

fn token_needs_refresh(credentials: &KiroCredentials, refresh_lead: Option<StdDuration>) -> bool {
    match refresh_lead {
        Some(lead) => is_token_expiring_within_secs(credentials, lead.as_secs()).unwrap_or(true),
        None => is_token_expired(credentials),
    }
}

/// 后台刷新错峰抖动的混合盐，与 RPM/并发抖动带、冷却池级打散的盐互相独立。
const TOKEN_REFRESH_JITTER_SALT: u64 = 0x517c_c1b7_2722_0a95;

/// 由凭据 id 确定性派生的刷新错峰偏移（秒），范围 `0..band_secs`。
///
/// 整数运算保证跨重启、跨实例一致：同一凭据永远得到同一偏移，
/// 整池的刷新时刻因此被摊开到提前量窗口内，而不是同一轮扫描里扎堆。
fn token_refresh_jitter_offset_secs(id: u64, band_secs: u64) -> u64 {
    (id.wrapping_mul(0x9e37_79b9_7f4a_7c15)
        .wrapping_add(TOKEN_REFRESH_JITTER_SALT)
        >> 33)
        % band_secs.max(1)
}

/// 后台主动刷新该凭据本轮使用的提前量。
///
/// 抖动关闭（`jitter_max_secs` 为 `None` 或 0）时返回原 lead；打开时把 lead 收缩
/// `0..band` 秒，`band` 钳制到 `lead - MIN_TOKEN_REFRESH_BACKGROUND_LEAD_SECS`，
/// 保证收缩后刷新仍发生在过期前至少 60 秒。
fn effective_background_refresh_lead(
    lead: StdDuration,
    id: u64,
    jitter_max_secs: Option<u64>,
) -> StdDuration {
    let Some(max_secs) = jitter_max_secs.filter(|max_secs| *max_secs > 0) else {
        return lead;
    };
    let lead_secs = lead.as_secs();
    let band = max_secs.min(lead_secs.saturating_sub(MIN_TOKEN_REFRESH_BACKGROUND_LEAD_SECS));
    if band == 0 {
        return lead;
    }
    let offset = token_refresh_jitter_offset_secs(id, band);
    StdDuration::from_secs(lead_secs - offset.min(lead_secs))
}

/// 生成 API Key 脱敏展示(前 4 + ... + 后 4,长度不足或非 ASCII 回退 ***)
fn mask_api_key(key: &str) -> String {
    if key.is_ascii() && key.len() > 16 {
        format!("{}...{}", &key[..4], &key[key.len() - 4..])
    } else {
        "***".to_string()
    }
}

fn trimmed_optional(value: String) -> Option<String> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn apply_optional_string(target: &mut Option<String>, value: Option<String>) {
    if let Some(value) = value {
        *target = trimmed_optional(value);
    }
}

fn api_region_conflicts_with_profile_arn(credential: &KiroCredentials) -> bool {
    let Some(profile_region) = credential
        .profile_arn
        .as_deref()
        .and_then(profile_arn_region)
    else {
        return false;
    };

    let Some(api_region) = credential
        .api_region
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        return false;
    };

    !api_region.eq_ignore_ascii_case(profile_region)
}

fn apply_credential_auth_update(credential: &mut KiroCredentials, update: CredentialAuthUpdate) {
    let mut clear_access_token = false;
    let explicit_access_token = update.access_token;
    let explicit_expires_at = update.expires_at;

    if let Some(api_key) = update.kiro_api_key {
        credential.kiro_api_key = trimmed_optional(api_key);
        credential.refresh_token = None;
        credential.provider = None;
        credential.client_id = None;
        credential.client_secret = None;
        credential.token_endpoint = None;
        credential.issuer_url = None;
        credential.scopes = None;
        credential.auth_method = Some("api_key".to_string());
        clear_access_token = true;
    }

    if let Some(refresh_token) = update.refresh_token {
        credential.refresh_token = trimmed_optional(refresh_token);
        credential.kiro_api_key = None;
        if credential
            .auth_method
            .as_deref()
            .is_none_or(|method| method.eq_ignore_ascii_case("api_key"))
        {
            credential.auth_method = Some("social".to_string());
        }
        clear_access_token = true;
    }

    if let Some(auth_method) = update.auth_method.and_then(trimmed_optional) {
        credential.auth_method = Some(auth_method);
        clear_access_token = true;
    }
    if update.provider.is_some() {
        apply_optional_string(&mut credential.provider, update.provider);
    }
    if update.client_id.is_some() {
        apply_optional_string(&mut credential.client_id, update.client_id);
        clear_access_token = true;
    }
    if update.client_secret.is_some() {
        apply_optional_string(&mut credential.client_secret, update.client_secret);
        clear_access_token = true;
    }
    if update.token_endpoint.is_some() {
        apply_optional_string(&mut credential.token_endpoint, update.token_endpoint);
        clear_access_token = true;
    }
    if update.issuer_url.is_some() {
        apply_optional_string(&mut credential.issuer_url, update.issuer_url);
    }
    if update.scopes.is_some() {
        apply_optional_string(&mut credential.scopes, update.scopes);
        clear_access_token = true;
    }
    if update.region.is_some() {
        apply_optional_string(&mut credential.region, update.region);
        clear_access_token = true;
    }
    if update.auth_region.is_some() {
        apply_optional_string(&mut credential.auth_region, update.auth_region);
        clear_access_token = true;
    }
    apply_optional_string(&mut credential.api_region, update.api_region);
    if update.machine_id.is_some() {
        apply_optional_string(&mut credential.machine_id, update.machine_id);
        credential.machine_id_source = credential
            .machine_id
            .as_ref()
            .map(|_| "stored_credential".to_string());
        credential.fingerprint_version =
            Some(machine_id::MACHINE_ID_DERIVATION_VERSION.to_string());
    }
    if update.kiro_version.is_some() {
        apply_optional_string(&mut credential.kiro_version, update.kiro_version);
    }
    if update.system_version.is_some() {
        apply_optional_string(&mut credential.system_version, update.system_version);
    }
    if update.node_version.is_some() {
        apply_optional_string(&mut credential.node_version, update.node_version);
    }
    apply_optional_string(&mut credential.email, update.email);
    apply_optional_string(&mut credential.endpoint, update.endpoint);

    if clear_access_token {
        credential.access_token = None;
        credential.expires_at = None;
        credential.profile_arn = None;
        credential.subscription_title = None;
    }
    if explicit_access_token.is_some() {
        apply_optional_string(&mut credential.access_token, explicit_access_token);
    }
    if explicit_expires_at.is_some() {
        apply_optional_string(&mut credential.expires_at, explicit_expires_at);
    }
    credential.normalize_api_key_defaults();
    credential.normalize_external_idp_defaults();
}

// ============================================================================
// 多凭据 Token 管理器
// ============================================================================

fn truncate_for_audit(value: &str, max_chars: usize) -> String {
    let mut truncated = value.chars().take(max_chars).collect::<String>();
    if value.chars().count() > max_chars {
        truncated.push_str("...");
    }
    truncated
}

fn rfc3339_is_after(candidate: &str, existing: &str) -> bool {
    match (
        chrono::DateTime::parse_from_rfc3339(candidate),
        chrono::DateTime::parse_from_rfc3339(existing),
    ) {
        (Ok(candidate), Ok(existing)) => candidate > existing,
        _ => candidate > existing,
    }
}

fn merge_json_object(base: &mut serde_json::Value, extra: serde_json::Value) {
    let (Some(base), serde_json::Value::Object(extra)) = (base.as_object_mut(), extra) else {
        return;
    };
    for (key, value) in extra {
        base.insert(key, value);
    }
}

/// Failure of [`MultiTokenManager::delete_credential_after_keeping`].
#[derive(Debug)]
pub enum KeepThenDeleteError<T> {
    /// Nothing was kept and nothing was deleted.
    NotKept(anyhow::Error),
    /// The copy was kept but the credential is still in the pool; `kept` must be undone.
    DeleteFailed { kept: T, error: anyhow::Error },
}

impl<T> KeepThenDeleteError<T> {
    pub fn into_error(self) -> anyhow::Error {
        match self {
            Self::NotKept(error) | Self::DeleteFailed { error, .. } => error,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StatsFlushShutdownReport {
    pub signal_sent: bool,
    pub flushed: bool,
    pub timed_out: bool,
    pub task_failed: bool,
    pub pending_stats_batches: usize,
    pub pending_stats_deltas: usize,
    pub pending_runtime_mutations: usize,
    pub overflow_runtime_mutations: u64,
}

pub struct StatsFlushWorkerHandle {
    shutdown: Option<oneshot::Sender<Instant>>,
    task: JoinHandle<bool>,
    manager: Arc<MultiTokenManager>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BackgroundTokenRefreshPassReport {
    pub scanned: usize,
    pub attempted: usize,
    pub refreshed: usize,
    pub skipped: usize,
    pub failed: usize,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BackgroundTokenRefreshShutdownReport {
    pub signal_sent: bool,
    pub completed: bool,
    pub timed_out: bool,
    pub task_failed: bool,
    pub last_pass: BackgroundTokenRefreshPassReport,
}

pub struct BackgroundTokenRefreshWorkerHandle {
    shutdown: Option<oneshot::Sender<()>>,
    task: JoinHandle<BackgroundTokenRefreshPassReport>,
}

impl BackgroundTokenRefreshWorkerHandle {
    pub async fn shutdown(mut self, timeout: StdDuration) -> BackgroundTokenRefreshShutdownReport {
        const ABORT_JOIN_TIMEOUT: StdDuration = StdDuration::from_secs(1);
        let signal_sent = self
            .shutdown
            .take()
            .is_some_and(|shutdown| shutdown.send(()).is_ok());
        let mut task = self.task;
        match tokio::time::timeout(timeout, &mut task).await {
            Ok(Ok(last_pass)) => BackgroundTokenRefreshShutdownReport {
                signal_sent,
                completed: true,
                last_pass,
                ..Default::default()
            },
            Ok(Err(err)) => {
                tracing::warn!("后台 Token 主动刷新任务异常退出: {}", err);
                BackgroundTokenRefreshShutdownReport {
                    signal_sent,
                    task_failed: true,
                    ..Default::default()
                }
            }
            Err(_) => {
                task.abort();
                let _ = tokio::time::timeout(ABORT_JOIN_TIMEOUT, &mut task).await;
                tracing::warn!("等待后台 Token 主动刷新任务退出超时，已停止后台任务");
                BackgroundTokenRefreshShutdownReport {
                    signal_sent,
                    timed_out: true,
                    ..Default::default()
                }
            }
        }
    }
}

impl StatsFlushWorkerHandle {
    pub async fn shutdown(mut self, timeout: StdDuration) -> StatsFlushShutdownReport {
        const COMPLETION_RESERVE: StdDuration = StdDuration::from_millis(100);
        const ABORT_JOIN_TIMEOUT: StdDuration = StdDuration::from_secs(1);

        let wait_deadline = Instant::now()
            .checked_add(timeout)
            .unwrap_or_else(Instant::now);
        let flush_deadline = wait_deadline
            .checked_sub(timeout.min(COMPLETION_RESERVE))
            .unwrap_or_else(Instant::now);
        let signal_sent = self
            .shutdown
            .take()
            .is_some_and(|shutdown| shutdown.send(flush_deadline).is_ok());
        let mut task = self.task;
        let mut report = match tokio::time::timeout_at(wait_deadline.into(), &mut task).await {
            Ok(Ok(flushed)) => StatsFlushShutdownReport {
                signal_sent,
                flushed,
                ..StatsFlushShutdownReport::default()
            },
            Ok(Err(err)) => {
                tracing::warn!("凭据统计刷盘任务异常退出: {}", err);
                StatsFlushShutdownReport {
                    signal_sent,
                    task_failed: true,
                    ..StatsFlushShutdownReport::default()
                }
            }
            Err(_) => {
                task.abort();
                if tokio::time::timeout(ABORT_JOIN_TIMEOUT, &mut task)
                    .await
                    .is_err()
                {
                    tracing::warn!("凭据统计任务 abort 后仍未退出，停止等待该任务");
                }
                tracing::warn!("等待凭据统计最终刷盘超时，已停止后台任务");
                StatsFlushShutdownReport {
                    signal_sent,
                    timed_out: true,
                    ..StatsFlushShutdownReport::default()
                }
            }
        };
        let pending = self.manager.pending_persistence_backlog();
        report.pending_stats_batches = pending.stats_batches;
        report.pending_stats_deltas = pending.stats_deltas;
        report.pending_runtime_mutations = pending.runtime_mutations;
        let (_, overflow) = self.manager.runtime_mutation_backlog();
        report.overflow_runtime_mutations = overflow;
        if !report.timed_out && !report.task_failed {
            report.flushed = self.manager.refresh_stats_dirty_from_pending();
        }
        report
    }
}

#[derive(Debug, Clone, Copy, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DispatchProgressStatus {
    pub progressing: bool,
    pub queued_requests: u32,
    pub dispatch_rate_per_sec: f64,
    pub secs_since_last_dispatch: Option<u64>,
    /// Lease and queue releases not yet applied in Redis. While it grows, Redis keeps counting
    /// finished requests as in flight and other selections see full credentials.
    pub pending_redis_releases: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RiskControlReportOutcome {
    pub has_available_credentials: bool,
    pub circuit_open: bool,
    pub retry_after_secs: Option<u64>,
}

impl RiskControlReportOutcome {
    pub(crate) fn can_retry_local(self) -> bool {
        self.has_available_credentials && !self.circuit_open
    }
}

/// Pool-wide risk circuit. Opens only when credentials that have succeeded before are being
/// risk-controlled across a meaningful share of the pool; a single bad batch of new imports
/// only disables those credentials.
#[derive(Debug, Default)]
struct LocalPoolRiskCircuit {
    /// Most recent risk-control time per distinct credential inside the window.
    failures: HashMap<u64, Instant>,
    open_until: Option<Instant>,
    reason: Option<CredentialRiskControlReason>,
    /// Half-open state after `open_until` passes: (probes left, end of the half-open period).
    /// A success closes the circuit, a risk-controlled probe re-opens it, and a half-open
    /// period that ends without either closes it, so it can never stay stuck.
    half_open: Option<(u32, Instant)>,
}

#[derive(Debug, Clone, Copy, Default)]
struct LocalPoolRiskCircuitSnapshot {
    open: bool,
    retry_after: Option<StdDuration>,
}

#[derive(Debug)]
struct ModelCapabilityCohortCache {
    generation: u64,
    cohorts: Arc<Vec<KiroModelCapabilityCohort>>,
    keys: Arc<Vec<KiroModelCapabilityCohortKey>>,
    #[cfg(test)]
    rebuilds: u64,
}

impl Default for ModelCapabilityCohortCache {
    fn default() -> Self {
        Self {
            generation: 0,
            cohorts: Arc::new(Vec::new()),
            keys: Arc::new(Vec::new()),
            #[cfg(test)]
            rebuilds: 0,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct RefreshAttemptIdentity([u8; 32]);

impl std::fmt::Debug for RefreshAttemptIdentity {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("RefreshAttemptIdentity(<redacted>)")
    }
}

impl RefreshAttemptIdentity {
    fn from_credentials(credentials: &KiroCredentials) -> Self {
        fn update_optional(hasher: &mut Sha256, value: Option<&str>) {
            match value {
                Some(value) => {
                    hasher.update([1]);
                    hasher.update((value.len() as u64).to_le_bytes());
                    hasher.update(value.as_bytes());
                }
                None => hasher.update([0]),
            }
        }

        let mut hasher = Sha256::new();
        for value in [
            credentials.access_token.as_deref(),
            credentials.auth_method.as_deref(),
            credentials.provider.as_deref(),
            credentials.refresh_token.as_deref(),
            credentials.client_id.as_deref(),
            credentials.client_secret.as_deref(),
            credentials.token_endpoint.as_deref(),
            credentials.auth_region.as_deref(),
            credentials.region.as_deref(),
            credentials.scopes.as_deref(),
            credentials.machine_id.as_deref(),
        ] {
            update_optional(&mut hasher, value);
        }
        Self(hasher.finalize().into())
    }

    fn from_refresh_request(
        credentials: &KiroCredentials,
        config: &Config,
        effective_proxy: Option<&ProxyConfig>,
    ) -> Self {
        let base = Self::from_credentials(credentials);
        // 与刷新请求头里实际发出的版本一致（自动同步打开后会变）。
        // 凭据级版本覆盖时同样跟实际 UA 走，保证不同客户端画像的凭据不共享连接池。
        let kiro_version = credentials.effective_kiro_version(config);
        let mut hasher = Sha256::new();
        hasher.update(base.0);
        hasher.update([match config.tls_backend {
            crate::model::config::TlsBackend::Rustls => 0,
            crate::model::config::TlsBackend::NativeTls => 1,
        }]);
        for value in [
            Some(credentials.effective_auth_region(config)),
            Some(kiro_version.as_str()),
            config.machine_id.as_deref(),
            Some(credentials.effective_system_version(config).as_str()),
            Some(credentials.effective_node_version(config).as_str()),
            effective_proxy.map(|proxy| proxy.url.as_str()),
            effective_proxy.and_then(|proxy| proxy.username.as_deref()),
            effective_proxy.and_then(|proxy| proxy.password.as_deref()),
        ] {
            match value {
                Some(value) => {
                    hasher.update([1]);
                    hasher.update((value.len() as u64).to_le_bytes());
                    hasher.update(value.as_bytes());
                }
                None => hasher.update([0]),
            }
        }
        Self(hasher.finalize().into())
    }

    fn from_automatic_recovery_request(
        credentials: &KiroCredentials,
        rejected_access_token: &str,
        config: &Config,
        effective_proxy: Option<&ProxyConfig>,
    ) -> Self {
        let mut identity_credentials = credentials.clone();
        // Metadata-only storage revisions must not split callers that observed the same rejected
        // bearer token. Auth/proxy fields remain part of the identity and still fence real changes.
        identity_credentials.storage_revision = 0;
        identity_credentials.access_token = Some(rejected_access_token.to_string());
        Self::from_refresh_request(&identity_credentials, config, effective_proxy)
    }

    fn stable_jitter_percent(&self) -> u32 {
        let seed = u64::from_le_bytes(self.0[..8].try_into().expect("SHA-256 prefix"));
        80 + (seed % 21) as u32
    }
}

#[derive(Clone, Debug)]
struct CachedRefreshFailure {
    identity: RefreshAttemptIdentity,
    failure: RefreshFailure,
    consecutive_failures: u8,
    retry_at: Instant,
    health_action_pending: bool,
}

#[derive(Debug)]
struct CredentialRefreshState {
    gate: TokioMutex<()>,
    negative_result: Mutex<Option<CachedRefreshFailure>>,
    reset_generation: AtomicU64,
}

impl Default for CredentialRefreshState {
    fn default() -> Self {
        Self {
            gate: TokioMutex::new(()),
            negative_result: Mutex::new(None),
            reset_generation: AtomicU64::new(0),
        }
    }
}

impl CredentialRefreshState {
    fn replay_failure(
        &self,
        identity: &RefreshAttemptIdentity,
        now: Instant,
        caller_owns_health_action: bool,
    ) -> Option<RefreshFailure> {
        let mut cached = self.negative_result.lock();
        let cached = cached
            .as_mut()
            .filter(|cached| cached.identity == *identity && now < cached.retry_at)?;
        let mut failure = cached.failure.clone();
        if cached.health_action_pending && caller_owns_health_action {
            cached.health_action_pending = false;
        } else {
            failure = failure.into_shared_failure_wave();
        }
        Some(failure)
    }

    fn record_failure(
        &self,
        identity: RefreshAttemptIdentity,
        failure: &RefreshFailure,
        now: Instant,
        leader_owns_health_action: bool,
    ) -> Option<StdDuration> {
        if !refresh_failure_is_shareable(failure) {
            return None;
        }

        let mut cached = self.negative_result.lock();
        let consecutive_failures = cached
            .as_ref()
            .filter(|cached| {
                cached.identity == identity
                    && now
                        .checked_duration_since(cached.retry_at)
                        .is_none_or(|idle| idle <= TOKEN_REFRESH_NEGATIVE_STREAK_RESET_AFTER)
            })
            .map(|cached| cached.consecutive_failures.saturating_add(1))
            .unwrap_or(1)
            .min(TOKEN_REFRESH_NEGATIVE_BACKOFF_MAX_STREAK);
        let shift = u32::from(consecutive_failures.saturating_sub(1)).min(20);
        let exponential = TOKEN_REFRESH_NEGATIVE_BACKOFF_BASE
            .saturating_mul(1_u32 << shift)
            .min(TOKEN_REFRESH_NEGATIVE_BACKOFF_MAX);
        let jittered = exponential.saturating_mul(identity.stable_jitter_percent()) / 100;
        // The scheduler owns longer credential cooldowns. This short result cache only closes
        // the race before the leader records that cooldown, while still honoring ordinary
        // Retry-After values and bounding malicious headers.
        let retry_after = failure
            .retry_after
            .map(|duration| duration.min(TOKEN_REFRESH_NEGATIVE_RETRY_AFTER_MAX))
            .unwrap_or_default();
        let delay = jittered.max(retry_after).max(StdDuration::from_millis(1));
        *cached = Some(CachedRefreshFailure {
            identity,
            failure: failure.clone(),
            consecutive_failures,
            retry_at: now + delay,
            health_action_pending: refresh_failure_requires_health_action(failure)
                && !leader_owns_health_action,
        });
        Some(delay)
    }

    fn clear_failure(&self) {
        self.negative_result.lock().take();
    }

    fn generation(&self) -> u64 {
        self.reset_generation.load(Ordering::Acquire)
    }

    fn is_generation_current(&self, expected: u64) -> bool {
        self.generation() == expected
    }

    fn invalidate(&self) {
        self.reset_generation.fetch_add(1, Ordering::AcqRel);
        self.clear_failure();
    }
}

struct RefreshFailureWaveDropGuard {
    state: Arc<CredentialRefreshState>,
    identity: RefreshAttemptIdentity,
    reset_generation: u64,
    send_started: Arc<AtomicBool>,
    disarmed: bool,
}

impl RefreshFailureWaveDropGuard {
    fn new(
        state: Arc<CredentialRefreshState>,
        identity: RefreshAttemptIdentity,
        reset_generation: u64,
        send_started: Arc<AtomicBool>,
    ) -> Self {
        Self {
            state,
            identity,
            reset_generation,
            send_started,
            disarmed: false,
        }
    }

    fn disarm(&mut self) {
        self.disarmed = true;
    }
}

impl Drop for RefreshFailureWaveDropGuard {
    fn drop(&mut self) {
        if self.disarmed
            || !self.send_started.load(Ordering::Acquire)
            || !self.state.is_generation_current(self.reset_generation)
        {
            return;
        }
        let failure = RefreshFailure::new(
            RefreshFailureStage::Internal,
            RefreshFailureKind::Internal,
            None,
            None,
            true,
        );
        self.state
            .record_failure(self.identity, &failure, Instant::now(), false);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AutomaticTokenRecoveryOutcome {
    Refreshed,
    CredentialChanged,
}

fn refresh_failure_requires_health_action(failure: &RefreshFailure) -> bool {
    if !failure.send_committed {
        return false;
    }
    matches!(
        failure.kind,
        RefreshFailureKind::InvalidGrant
            | RefreshFailureKind::CredentialAuth
            | RefreshFailureKind::RateLimited
    )
}

fn refresh_failure_is_shareable(failure: &RefreshFailure) -> bool {
    if failure.shared_failure_wave || failure.kind == RefreshFailureKind::InvalidConfiguration {
        return false;
    }
    failure.send_committed
}

fn redis_refresh_failure_stage(stage: RefreshFailureStage) -> RedisRefreshFailureStage {
    match stage {
        RefreshFailureStage::Validation => RedisRefreshFailureStage::Validation,
        RefreshFailureStage::RequestSend => RedisRefreshFailureStage::RequestSend,
        RefreshFailureStage::ResponseHeaders => RedisRefreshFailureStage::ResponseHeaders,
        RefreshFailureStage::ResponseBody => RedisRefreshFailureStage::ResponseBody,
        RefreshFailureStage::ResponseStatus => RedisRefreshFailureStage::ResponseStatus,
        RefreshFailureStage::ResponseDecode => RedisRefreshFailureStage::ResponseDecode,
        RefreshFailureStage::ResponseValidate => RedisRefreshFailureStage::ResponseValidate,
        RefreshFailureStage::Coordination => RedisRefreshFailureStage::Coordination,
        RefreshFailureStage::Persistence => RedisRefreshFailureStage::Persistence,
        RefreshFailureStage::Internal => RedisRefreshFailureStage::Internal,
    }
}

fn redis_refresh_failure_kind(kind: RefreshFailureKind) -> RedisRefreshFailureKind {
    match kind {
        RefreshFailureKind::InvalidGrant => RedisRefreshFailureKind::InvalidGrant,
        RefreshFailureKind::CredentialAuth => RedisRefreshFailureKind::CredentialAuth,
        RefreshFailureKind::RateLimited => RedisRefreshFailureKind::RateLimited,
        RefreshFailureKind::UpstreamUnavailable => RedisRefreshFailureKind::UpstreamUnavailable,
        RefreshFailureKind::Network => RedisRefreshFailureKind::Network,
        RefreshFailureKind::Timeout => RedisRefreshFailureKind::Timeout,
        RefreshFailureKind::Protocol => RedisRefreshFailureKind::Protocol,
        RefreshFailureKind::Oversize => RedisRefreshFailureKind::Oversize,
        RefreshFailureKind::MalformedResponse => RedisRefreshFailureKind::MalformedResponse,
        RefreshFailureKind::MissingToken => RedisRefreshFailureKind::MissingToken,
        RefreshFailureKind::InvalidConfiguration => RedisRefreshFailureKind::InvalidConfiguration,
        RefreshFailureKind::Coordination => RedisRefreshFailureKind::Coordination,
        RefreshFailureKind::Persistence => RedisRefreshFailureKind::Persistence,
        RefreshFailureKind::Internal => RedisRefreshFailureKind::Internal,
    }
}

fn refresh_failure_stage_from_redis(stage: RedisRefreshFailureStage) -> RefreshFailureStage {
    match stage {
        RedisRefreshFailureStage::Validation => RefreshFailureStage::Validation,
        RedisRefreshFailureStage::RequestSend => RefreshFailureStage::RequestSend,
        RedisRefreshFailureStage::ResponseHeaders => RefreshFailureStage::ResponseHeaders,
        RedisRefreshFailureStage::ResponseBody => RefreshFailureStage::ResponseBody,
        RedisRefreshFailureStage::ResponseStatus => RefreshFailureStage::ResponseStatus,
        RedisRefreshFailureStage::ResponseDecode => RefreshFailureStage::ResponseDecode,
        RedisRefreshFailureStage::ResponseValidate => RefreshFailureStage::ResponseValidate,
        RedisRefreshFailureStage::Coordination => RefreshFailureStage::Coordination,
        RedisRefreshFailureStage::Persistence => RefreshFailureStage::Persistence,
        RedisRefreshFailureStage::Internal => RefreshFailureStage::Internal,
    }
}

fn refresh_failure_kind_from_redis(kind: RedisRefreshFailureKind) -> RefreshFailureKind {
    match kind {
        RedisRefreshFailureKind::InvalidGrant => RefreshFailureKind::InvalidGrant,
        RedisRefreshFailureKind::CredentialAuth => RefreshFailureKind::CredentialAuth,
        RedisRefreshFailureKind::RateLimited => RefreshFailureKind::RateLimited,
        RedisRefreshFailureKind::UpstreamUnavailable => RefreshFailureKind::UpstreamUnavailable,
        RedisRefreshFailureKind::Network => RefreshFailureKind::Network,
        RedisRefreshFailureKind::Timeout => RefreshFailureKind::Timeout,
        RedisRefreshFailureKind::Protocol => RefreshFailureKind::Protocol,
        RedisRefreshFailureKind::Oversize => RefreshFailureKind::Oversize,
        RedisRefreshFailureKind::MalformedResponse => RefreshFailureKind::MalformedResponse,
        RedisRefreshFailureKind::MissingToken => RefreshFailureKind::MissingToken,
        RedisRefreshFailureKind::InvalidConfiguration => RefreshFailureKind::InvalidConfiguration,
        RedisRefreshFailureKind::Coordination => RefreshFailureKind::Coordination,
        RedisRefreshFailureKind::Persistence => RefreshFailureKind::Persistence,
        RedisRefreshFailureKind::Internal => RefreshFailureKind::Internal,
    }
}

fn refresh_failure_to_redis(failure: &RefreshFailure) -> RedisRefreshFailure {
    RedisRefreshFailure {
        stage: redis_refresh_failure_stage(failure.stage),
        kind: redis_refresh_failure_kind(failure.kind),
        status: failure.status,
        retry_after: failure.retry_after,
        send_committed: failure.send_committed,
        health_action_required: refresh_failure_requires_health_action(failure),
    }
}

fn refresh_failure_from_redis(outcome: &RedisRefreshFailureOutcome) -> RefreshFailure {
    let failure = &outcome.failure;
    let mut result = RefreshFailure::new(
        refresh_failure_stage_from_redis(failure.stage),
        refresh_failure_kind_from_redis(failure.kind),
        failure.status,
        failure.retry_after,
        failure.send_committed,
    );
    let remaining_ms = outcome
        .retry_at_epoch_ms
        .saturating_sub(Utc::now().timestamp_millis());
    if remaining_ms > 0 {
        result.wave_until = Some(
            Instant::now()
                + StdDuration::from_millis(remaining_ms as u64)
                    .min(TOKEN_REFRESH_NEGATIVE_RETRY_AFTER_MAX),
        );
    }
    result
}

enum DistributedRefreshDecision {
    Leader(RedisRefreshLease),
    Replay(RefreshFailure),
    Succeeded {
        generation: u64,
        storage_revision: u64,
    },
}

#[derive(Debug)]
pub(crate) struct RuntimeConfigConflict;

impl fmt::Display for RuntimeConfigConflict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("运行配置已在其他实例更新，请刷新后重试")
    }
}

impl StdError for RuntimeConfigConflict {}

/// 多凭据 Token 管理器
///
/// 支持多个凭据的管理，实现固定优先级 + 故障转移策略
/// 故障统计基于 API 调用结果，而非 Token 刷新结果
pub struct MultiTokenManager {
    /// Runtime config snapshot. Readers clone the `Arc` (one atomic increment) instead of the
    /// whole `Config`; writers swap in a new snapshot. Hot paths must not deep-clone `Config`:
    /// it carries the cache policy and other maps (tens of KB in production) and, behind one
    /// lock, every request used to copy it several times.
    config: RwLock<Arc<Config>>,
    runtime_config_write: Mutex<()>,
    runtime_reload_observer: std::sync::OnceLock<RuntimeReloadObserver>,
    #[cfg(test)]
    selected_dispatch_barrier: Mutex<Option<Arc<TestSelectedDispatchBarrier>>>,
    /// Changes on every config swap, so per-request views derived from the config can be cached
    /// and rebuilt only when it changes. Drawn from a process-wide counter: two managers (tests,
    /// or a provider rebuilt at the same address) never share a generation, so a cache keyed by
    /// it cannot hand one manager's view to another.
    config_generation: AtomicU64,
    proxy: Option<ProxyConfig>,
    /// 凭据条目列表
    entries: Arc<Mutex<Vec<CredentialEntry>>>,
    /// Full PgSQL reloads read before locking `entries`. Fence their membership snapshots
    /// against local add/delete and other reloads, so an older snapshot cannot remove a new
    /// credential or resurrect one that has just been deleted. Changed only under `entries`.
    credential_membership_epoch: AtomicU64,
    /// 当前活动凭据 ID
    current_id: Mutex<u64>,
    /// Token 刷新状态按凭据隔离。每个槽位只有一个 gate 和一个短期 typed 失败结果，
    /// 因而状态量受 credential 数量硬限制，不会随请求或失败波增长。
    refresh_states: Mutex<HashMap<u64, Arc<CredentialRefreshState>>>,
    /// 单实例辅助上游并发边界与有界 refresh HTTP client cache。
    auxiliary_runtime: AuxiliaryRuntime,
    /// PgSQL 存储后端。生产运行必须配置；测试可使用 None 避免依赖外部数据库。
    postgres_store: Option<Arc<PostgresStore>>,
    /// Redis 运行态存储后端。生产用于跨实例调度状态；测试可使用 None 走本地内存。
    redis_store: Option<Arc<RedisStore>>,
    /// 代理/家宽资源快照。凭据直接代理优先，未设置时可通过 proxy_resource_id 绑定这里的资源。
    proxy_resources: Arc<Mutex<HashMap<u64, ProxyResourceRuntime>>>,
    /// 负载均衡模式（运行时可修改）
    load_balancing_mode: Mutex<LoadBalancingMode>,
    /// 最近一次统计持久化时间（用于 debounce）
    last_stats_save_at: Mutex<Option<Instant>>,
    /// 最近一次清理 PgSQL 运行态 mutation 幂等记录的时间。
    last_runtime_mutation_cleanup_at: Mutex<Option<Instant>>,
    /// 最近一次从 Redis 全量同步调度状态的时间，用于避免每个请求重复拉取所有凭据状态。
    last_scheduler_redis_sync_at: Arc<Mutex<Option<Instant>>>,
    /// 最近一次执行 Redis 超时 lease 清理的时间。清理是全局操作，不能放在请求热路径每轮执行。
    last_scheduler_redis_cleanup_at: Mutex<Option<Instant>>,
    /// Earliest moment a local in-flight lease can expire, as of the last scan; see
    /// `cleanup_expired_local_in_flight_leases_throttled`.
    last_local_in_flight_lease_scan_at: Mutex<Option<Instant>>,
    /// Redis 容量协调 breaker；Open/HalfOpen 都保持 fail-closed，恢复时严格单 probe。
    scheduler_redis_breaker: Arc<SchedulerRedisBreaker>,
    /// 后台 snapshot 独立降级；失败只能让本地快照变旧，不能冻结原子容量准入。
    scheduler_redis_snapshot_breaker: Arc<SchedulerRedisBreaker>,
    /// 会话粘性是可降级的辅助能力，不能因其 Redis 读写失败冻结凭据并发准入。
    scheduler_redis_affinity_breaker: Arc<SchedulerRedisBreaker>,
    /// lease/queue release 使用独立硬有界 reconciliation lane，不占请求热路径 semaphore。
    scheduler_redis_release_dispatcher: Option<Arc<SchedulerRedisReleaseDispatcher>>,
    #[cfg(test)]
    request_binding_snapshot_reads: AtomicU64,
    /// Redis 全量调度状态同步后台任务是否正在运行，避免高并发下重复扫全部账号状态。
    scheduler_redis_sync_in_flight: Arc<AtomicBool>,
    scheduler_redis_full_sync_requested: Arc<AtomicU64>,
    scheduler_redis_full_sync_applied: Arc<AtomicU64>,
    scheduler_redis_dirty_credential_ids: Arc<Mutex<HashSet<u64>>>,
    scheduler_instance_id: Arc<str>,
    /// Recent upstream faults of all credentials, see [`Self::note_upstream_fault`]. Locked
    /// only while `entries` is held, never the other way round.
    upstream_fault_log: Mutex<UpstreamFaultLog>,
    /// 统计数据是否有未落盘更新
    stats_dirty: AtomicBool,
    /// 未落盘的统计增量。请求热路径只合并内存 delta，后台任务定期写入 PgSQL。
    pending_stats_deltas: Mutex<HashMap<u64, CredentialStatsDeltaRow>>,
    /// 已冻结的统计批次；重试必须保留相同 operation ID 和完全相同的 payload。
    pending_stats_batches: Mutex<VecDeque<PendingCredentialStatsBatch>>,
    /// PgSQL 临时不可用时保留的权威运行态 mutation，按凭据 FIFO 重放。
    pending_runtime_mutations: Mutex<HashMap<u64, VecDeque<PendingCredentialRuntimeMutation>>>,
    /// 成功请求用于发现“其他实例写入的 PgSQL 运行态脏状态”的限频探测。
    ///
    /// 本地已知脏态和待重放 mutation 仍立即持久化；只有本进程内存干净、但可能存在
    /// 跨实例失败计数时，才按凭据短 TTL 触发一次 PgSQL reconcile，避免稳态成功请求
    /// 对 PgSQL 做一请求一事务的热路径放大。
    last_runtime_success_reconcile_probe_at: Mutex<HashMap<u64, Instant>>,
    #[cfg(test)]
    runtime_success_reconcile_probe_attempts: AtomicU64,
    overflow_runtime_mutations: AtomicU64,
    runtime_mutation_flush_cursor: AtomicU64,
    /// 会话粘性绑定：conversationId -> credential id
    session_bindings: Mutex<HashMap<String, SessionBinding>>,
    /// Active bound sessions per credential, recomputed at most every
    /// `BOUND_SESSION_COUNT_CACHE_TTL` and dropped whenever a binding changes.
    bound_session_counts: Mutex<Option<(Instant, BoundSessionCounts)>>,
    /// In-flight requests per (session, credential) on this instance.
    session_concurrency: SessionConcurrency,
    /// 凭据容量 credit 与广播 generation；多槽释放不会折叠成一个通知。
    capacity_signal: Arc<CapacitySignal>,
    /// Routes and models for which the last full scan found no free slot, see
    /// [`MultiTokenManager::dispatch_queue_full_retry_after_for_route`].
    no_free_slot_cache: Mutex<NoFreeSlotCache>,
    /// See [`DispatchWaitCache`].
    dispatch_wait_cache: Mutex<DispatchWaitCache>,
    /// The last heartbeat that could read the instance list found no other live instance on
    /// this Redis; see [`MultiTokenManager::redis_coordination_is_single_instance`].
    redis_single_instance: AtomicBool,
    /// Set once the process is stopping. Queued and new dispatches answer at once instead of
    /// waiting for a slot, so the HTTP drain is not held up by requests that sit in the queue
    /// until their wait limit.
    stopping: AtomicBool,
    /// 进程内本地账号池风控熔断。它不依赖 Redis，确保 Redis degraded 或外部池
    /// 配置异常时也能先停止继续探测剩余本地账号。
    local_pool_risk_circuit: Mutex<LocalPoolRiskCircuit>,
    /// 舰队级风控熔断（1h 滑窗防连坐，默认关闭）。独立于冷却体系与
    /// `local_pool_risk_circuit`：触发后暂停"自动禁用凭据"这一类动作并转人工，
    /// 不拦请求、不写冷却状态。
    fleet_risk_breaker: Mutex<fleet_breaker::FleetRiskBreaker>,
    /// 本进程近期已经释放的 Redis lease。Redis release 是异步写，后台同步可能先读到旧快照；
    /// 这里用短 TTL tombstone 避免旧 lease 被重新导入本地并发槽。
    released_in_flight_lease_tombstones: ReleasedInFlightLeaseTombstones,
    next_in_flight_lease_id: AtomicU64,
    queued_requests: Arc<AtomicU32>,
    dispatch_progress: DispatchProgress,
    started_at: Instant,
    /// Serializes candidate selection and slot reservation. An async mutex: during an overload
    /// hundreds of requests wait here, and a blocking mutex parked the tokio worker threads
    /// themselves, which starved the Redis connection drivers and the lease release worker and
    /// kept every account looking full.
    selection_reservation_gate: TokioMutex<()>,
    /// Last time this instance moved a sticky session up to a higher Fast tier.
    tier_sticky_migration_last: Mutex<Option<Instant>>,
    /// 异步自愈 single-flight：账号池全灭时大量并发请求会同时走到自愈分支，
    /// 只让一个请求写 PgSQL，其余请求等它完成后按最新状态重新选择。
    auto_heal_gate: TokioMutex<()>,
    /// 新增凭据的“复查重复 → 写库 → 登记到内存”三步在这里串行。token 刷新等网络调用在锁外，
    /// 多个导入可以并发；两个请求带同一 refreshToken / kiroApiKey 时，后拿到锁的一方在复查时
    /// 发现重复并返回“凭据已存在”。
    credential_insert_gate: TokioMutex<()>,
    #[cfg(test)]
    auto_heal_pgsql_attempts: AtomicU64,
    /// Secret-free capability cohorts are rebuilt only after a relevant credential/config/proxy
    /// mutation. Request reads clone one Arc and never scan the account pool.
    model_capability_cohort_generation: AtomicU64,
    /// Wakes the model-capability recovery worker when the cohorts change, so enabling or adding
    /// an account re-syncs the model catalog without waiting for the next poll.
    model_capability_cohort_changed: Notify,
    /// Last account-info refresh started after a model rejection, per credential. Bounds the
    /// refresh to one per account per [`MODEL_REJECTION_REFRESH_INTERVAL`].
    model_rejection_refreshes: Mutex<HashMap<u64, Instant>>,
    refusal_health: Mutex<refusal_health::RefusalHealthState>,
    model_access_observer: std::sync::OnceLock<refusal_health::ModelAccessObserver>,
    /// Called with `(credential id, new tier)` after a credential's stored subscription changes.
    subscription_tier_observer: std::sync::OnceLock<SubscriptionTierObserver>,
    model_capability_cohort_cache: Mutex<ModelCapabilityCohortCache>,
}

/// 每个凭据最大 API 调用失败次数
const MAX_FAILURES_PER_CREDENTIAL: u32 = 3;
/// 并发排队等待的周期性唤醒间隔，避免极端竞态下丢失通知后永久睡眠。
const CONCURRENCY_WAIT_WAKEUP_SECS: u64 = 30;
const DISPATCH_QUEUE_LEASE_SAFETY_MARGIN_SECS: u64 = 60;
const SCHEDULER_REDIS_SYNC_MIN_INTERVAL: StdDuration = StdDuration::from_secs(1);
const SCHEDULER_REDIS_CLEANUP_MIN_INTERVAL: StdDuration = StdDuration::from_secs(5);
/// Minimum spacing of the local expired-lease scan on the dispatch path.
const LOCAL_IN_FLIGHT_LEASE_SCAN_MIN_INTERVAL: StdDuration = StdDuration::from_secs(1);
const PERSISTED_RUNTIME_SUCCESS_RECONCILE_MIN_INTERVAL: StdDuration = StdDuration::from_secs(2);
/// Account-info snapshots are probe/display data. Only a recent, unambiguous exhausted API-key
/// snapshot may block dispatch; stale or malformed snapshots must never strand a credential.
const ACCOUNT_INFO_QUOTA_GUARD_TTL: StdDuration = StdDuration::from_secs(30 * 60);
/// Capacity/queue operations are correctness-critical, but a single Docker/Redis/runtime jitter
/// above the old 75ms budget must not turn a healthy local pool into a global 429 wave.
/// Affinity/sticky operations keep their stricter budget on a separate breaker.
const SCHEDULER_REDIS_HOT_OP_TIMEOUT: StdDuration = StdDuration::from_millis(250);
const SCHEDULER_REDIS_AFFINITY_OP_TIMEOUT: StdDuration = StdDuration::from_millis(75);
const SCHEDULER_REDIS_TIMEOUT_FAILURES_TO_OPEN: u32 = 3;
/// A scheduler Redis timeout while the tokio runtime ran tasks this late (see
/// `common::runtime_lag`) is blamed on this process, not on Redis, and does not open the breaker.
const SCHEDULER_REDIS_LOCAL_LAG_EXCUSES_TIMEOUT: StdDuration = StdDuration::from_millis(50);
/// After this many excused timeouts in a row with no success in between, timeouts count again.
const SCHEDULER_REDIS_MAX_CONSECUTIVE_EXCUSED_TIMEOUTS: u64 = 20;
const SCHEDULER_REDIS_SNAPSHOT_OP_TIMEOUT: StdDuration = StdDuration::from_millis(500);
const SCHEDULER_REDIS_MAX_IN_FLIGHT_OPERATIONS: usize = 256;
const SCHEDULER_REDIS_SNAPSHOT_MAX_IN_FLIGHT_OPERATIONS: usize = 1;
const SCHEDULER_REDIS_AFFINITY_MAX_IN_FLIGHT_OPERATIONS: usize = 128;
const SCHEDULER_REDIS_REMOTE_SYNC_DEBOUNCE: StdDuration = StdDuration::from_millis(25);
const SCHEDULER_REDIS_DEGRADED_BACKOFF_BASE: StdDuration = StdDuration::from_secs(2);
const SCHEDULER_REDIS_DEGRADED_BACKOFF_MAX: StdDuration = StdDuration::from_secs(30);
/// In local-preflight/external-fallback mode, a sticky-bound request should not immediately
/// migrate to another credential solely because the previous cross-instance Redis release has
/// not become visible yet. Keep this window short so a real holder still falls back quickly.
const STICKY_BOUND_RELEASE_PROPAGATION_GRACE: StdDuration = StdDuration::from_millis(250);
/// Existing sticky sessions move to a higher Fast tier one at a time per instance. Moving a
/// session drops its upstream prompt cache, so a burst of migrations would turn into a burst of
/// cold requests on the Fast account; pacing keeps the shift gradual while new sessions go to
/// the Fast tier immediately.
const TIER_STICKY_MIGRATION_INTERVAL: StdDuration = StdDuration::from_secs(1);
const BOUND_SESSION_COUNT_CACHE_TTL: StdDuration = StdDuration::from_millis(500);
fn next_config_generation() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// How long a "no credential has a free slot" answer may be reused without a capacity signal.
const NO_FREE_SLOT_CACHE_TTL: StdDuration = StdDuration::from_millis(200);

/// "No free slot" answers of the queue-full fast path, valid for one capacity epoch.
#[derive(Debug, Default)]
struct NoFreeSlotCache {
    epoch: u64,
    computed_at: Option<Instant>,
    /// A full queue for one route says nothing about candidates on another.
    targets: Vec<(Option<String>, Option<String>)>,
}

impl NoFreeSlotCache {
    fn is_current(&self, epoch: u64, now: Instant) -> bool {
        self.epoch == epoch
            && self
                .computed_at
                .is_some_and(|at| now.saturating_duration_since(at) < NO_FREE_SLOT_CACHE_TTL)
    }

    fn covers(&self, epoch: u64, now: Instant, model: Option<&str>, route: Option<&str>) -> bool {
        self.is_current(epoch, now)
            && self
                .targets
                .iter()
                .any(|(m, r)| m.as_deref() == model && r.as_deref() == route)
    }

    fn record(&mut self, epoch: u64, now: Instant, model: Option<&str>, route: Option<&str>) {
        if !self.is_current(epoch, now) {
            self.epoch = epoch;
            self.computed_at = Some(now);
            self.targets.clear();
        }
        if self.targets.len() < 64 && !self.covers(epoch, now, model, route) {
            self.targets
                .push((model.map(str::to_owned), route.map(str::to_owned)));
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DispatchWaitReason {
    CoolingDown,
    TemporarilyUnavailable,
    CapacityFull,
    RpmLimited,
}

/// Request-local retry hint from the atomic fence; never a new account TTL.
#[derive(Debug)]
struct CooldownFenceRejected(Instant);
impl std::fmt::Display for CooldownFenceRejected {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("新增冷却等待的原子准入发现远端保护仍有效")
    }
}
impl std::error::Error for CooldownFenceRejected {}

/// The last "nothing can be dispatched now" answer of a full scan, reused by other waiters until
/// capacity may have changed.
///
/// While requests queue, every release, state sync and RPM window end wakes them, and each one
/// used to rescan every account under the selection gate to find what the first one already
/// found. With hundreds of waiters and hundreds of accounts that scan work grew with their
/// product and could keep the gate busy faster than RPM slots freed up. One waiter per change
/// now scans; the rest see the same epoch and go back to waiting.
#[derive(Debug, Default)]
struct DispatchWaitCache {
    entry: Option<CachedDispatchWait>,
}

#[derive(Debug, Clone)]
struct CachedDispatchWait {
    epoch: u64,
    /// Ends at the next cooldown / RPM window end, and never later than
    /// [`NO_FREE_SLOT_CACHE_TTL`] after the scan: some capacity (a "Redis says full" hint
    /// running out) frees up without a signal.
    valid_until: Instant,
    model: Option<String>,
    weight_units: u32,
    reason: DispatchWaitReason,
    available: usize,
    total: usize,
    global_max_concurrent_requests: u32,
    effective_max_concurrent_requests: String,
    wait_until: Option<Instant>,
}

impl DispatchWaitCache {
    fn lookup(
        &self,
        epoch: u64,
        now: Instant,
        model: Option<&str>,
        weight_units: u32,
    ) -> Option<CachedDispatchWait> {
        self.entry
            .as_ref()
            .filter(|entry| {
                entry.epoch == epoch
                    && now < entry.valid_until
                    && entry.weight_units == weight_units
                    && entry.model.as_deref() == model
            })
            .cloned()
    }
}

/// Active bound sessions per credential id.
type BoundSessionCounts = Arc<HashMap<u64, u32>>;
const CREDENTIAL_STATS_FLUSH_MIN_INTERVAL: StdDuration = StdDuration::from_secs(5);

/// 同一个账号连续几次上游故障（中间没有成功）后按账号问题冷却。
pub(crate) const UPSTREAM_FAULT_STREAK_COOLDOWN: u32 = 3;
/// Cooldown cap while most of the pool is already cooling; see `report_transient_failure_kind`.
const POOL_WIDE_COOLDOWN_CAP: StdDuration = StdDuration::from_secs(5);
/// Credentials selected within this window count as "usable" when telling a pool-wide upstream
/// fault from one concentrated on a few accounts; see `note_upstream_fault`.
const UPSTREAM_FAULT_ACTIVE_WINDOW: StdDuration = StdDuration::from_secs(60);
/// Recent upstream faults kept to tell an account's own faults from a pool-wide wave.
const UPSTREAM_FAULT_LOG_CAPACITY: usize = 256;

/// Recent upstream faults (5xx, error events, read failures) of all credentials, in order.
#[derive(Debug, Default)]
struct UpstreamFaultLog {
    next_seq: u64,
    /// `(seq, credential id)`, oldest first.
    recent: VecDeque<(u64, u64)>,
}

impl UpstreamFaultLog {
    /// Records a fault of `credential_id` and returns its sequence number together with the
    /// number of other credentials that faulted after `since_seq`, or `None` when the log no
    /// longer reaches back that far (more faults happened in between than it keeps).
    fn record(&mut self, credential_id: u64, since_seq: u64) -> (u64, Option<usize>) {
        let reaches_back = self
            .recent
            .front()
            .is_none_or(|(oldest, _)| *oldest <= since_seq.saturating_add(1));
        let others_since = reaches_back.then(|| {
            self.recent
                .iter()
                .filter(|(seq, id)| *seq > since_seq && *id != credential_id)
                .map(|(_, id)| *id)
                .collect::<HashSet<_>>()
                .len()
        });
        self.next_seq += 1;
        let seq = self.next_seq;
        if self.recent.len() >= UPSTREAM_FAULT_LOG_CAPACITY {
            self.recent.pop_front();
        }
        self.recent.push_back((seq, credential_id));
        (seq, others_since)
    }
}

#[derive(Debug, Clone, Copy)]
struct AutoHealLimits {
    min_interval: StdDuration,
    max_consecutive_rounds: u32,
}
const SCHEDULER_INSTANCE_HEARTBEAT_INTERVAL: StdDuration = StdDuration::from_secs(5);
/// A killed instance's leases are reclaimed at most this long after its last heartbeat.
const SCHEDULER_INSTANCE_HEARTBEAT_TTL: StdDuration = StdDuration::from_secs(30);
const SCHEDULER_INSTANCE_HEARTBEAT_OP_TIMEOUT: StdDuration = StdDuration::from_secs(5);
/// Log lines for dispatches that went ahead without Redis coordination: one per interval.
static LOCAL_DISPATCH_WITHOUT_REDIS_LOG: std::sync::LazyLock<
    crate::common::log_throttle::LogThrottle,
> = std::sync::LazyLock::new(|| {
    crate::common::log_throttle::LogThrottle::new(StdDuration::from_secs(10))
});
const CREDENTIAL_RUNTIME_MUTATION_CLEANUP_INTERVAL: StdDuration = StdDuration::from_secs(60);
const CREDENTIAL_RUNTIME_MUTATION_RETENTION: StdDuration =
    StdDuration::from_secs(30 * 24 * 60 * 60);
const CREDENTIAL_RUNTIME_MUTATION_CLEANUP_LIMIT: usize = 10_000;
const CREDENTIAL_RUNTIME_MUTATION_CLEANUP_MAX_BATCHES: usize = 64;
const CREDENTIAL_RUNTIME_MUTATION_CLEANUP_BUDGET: StdDuration = StdDuration::from_secs(5);
const SOFT_PENDING_RUNTIME_MUTATIONS_PER_CREDENTIAL: usize = 4_096;
const SOFT_PENDING_RUNTIME_MUTATIONS_TOTAL: usize = 65_536;
const RUNTIME_MUTATION_FLUSH_LIMIT: usize = 256;
const RUNTIME_MUTATION_FLUSH_BUDGET: StdDuration = StdDuration::from_secs(10);
const CREDENTIAL_PGSQL_SYNC_TIMEOUT: StdDuration = StdDuration::from_secs(5);
/// 同步路由预检等待并发自愈完成的上限；超时后按当前状态继续（快速失败或转外部池）。
const AUTO_HEAL_CONCURRENT_WAIT_MAX: StdDuration = StdDuration::from_secs(30);
const AUTO_HEAL_CONCURRENT_WAIT_POLL: StdDuration = StdDuration::from_millis(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SyncAutoHealOutcome {
    Healed,
    NothingHealed,
    /// 另一个调用方正持有自愈 single-flight。
    InProgressElsewhere,
}
const CREDENTIAL_PGSQL_WORKFLOW_TIMEOUT: StdDuration = StdDuration::from_secs(15);
const REFRESH_REDIS_LOCK_OP_TIMEOUT: StdDuration = StdDuration::from_secs(10);
const TOKEN_REFRESH_WORKFLOW_TIMEOUT: StdDuration = StdDuration::from_secs(90);
const TOKEN_REFRESH_COORDINATION_WAIT_TIMEOUT: StdDuration = StdDuration::from_secs(15);
const TOKEN_REFRESH_RECONCILIATION_RESERVE: StdDuration = StdDuration::from_secs(15);
#[cfg(test)]
const TOKEN_REFRESH_REDIS_LOCK_TTL_SECS: usize = 120;
const TOKEN_REFRESH_NEGATIVE_BACKOFF_BASE: StdDuration = StdDuration::from_millis(500);
const TOKEN_REFRESH_NEGATIVE_BACKOFF_MAX: StdDuration = StdDuration::from_secs(30);
const TOKEN_REFRESH_NEGATIVE_RETRY_AFTER_MAX: StdDuration = StdDuration::from_secs(60);
const TOKEN_REFRESH_NEGATIVE_STREAK_RESET_AFTER: StdDuration = StdDuration::from_secs(60);
const TOKEN_REFRESH_NEGATIVE_BACKOFF_MAX_STREAK: u8 = 16;
const LOCAL_REDIS_LEASE_COUNTER_SPACE: u64 = 1_000_000_000;
const LOCAL_REDIS_LEASE_NAMESPACE_COUNT: u64 = 9_000_000_000;
const SCHEDULER_DISPATCH_BLOCK_TTL_SECS: usize = 24 * 60 * 60;
static LOCAL_REDIS_LEASE_NAMESPACE_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DispatchQueueLeasePolicy {
    ttl_secs: u64,
    renewal_required: bool,
}

fn dispatch_queue_lease_policy(max_wait: Option<StdDuration>) -> DispatchQueueLeasePolicy {
    let Some(max_wait) = max_wait else {
        return DispatchQueueLeasePolicy {
            ttl_secs: DISPATCH_QUEUE_LEASE_SAFETY_MARGIN_SECS,
            renewal_required: true,
        };
    };
    let rounded_wait_secs = max_wait
        .as_secs()
        .saturating_add(u64::from(max_wait.subsec_nanos() > 0));
    DispatchQueueLeasePolicy {
        ttl_secs: rounded_wait_secs
            .saturating_add(DISPATCH_QUEUE_LEASE_SAFETY_MARGIN_SECS)
            .max(DISPATCH_QUEUE_LEASE_SAFETY_MARGIN_SECS),
        renewal_required: false,
    }
}

enum SchedulerRedisHotOutcome<T> {
    Completed(T),
    Skipped,
    LocalSchedulerOverloaded,
    Failed { commit_unknown: bool },
}

struct SuccessReportOutcome {
    expected_generation: u64,
    last_used_at: String,
    runtime_state_changed: bool,
    alpha: f64,
}

#[derive(Debug, Clone, Copy)]
struct SchedulerRedisUnavailableError {
    retry_after_secs: u64,
    local_overloaded: bool,
}

impl fmt::Display for SchedulerRedisUnavailableError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.local_overloaded {
            f.write_str("本地账号调度容量暂不可用（本地 scheduler admission 已饱和）")
        } else {
            write!(
                f,
                "本地账号调度容量暂不可用（Redis 调度协调状态不可用，retry_after_secs={}）",
                self.retry_after_secs
            )
        }
    }
}

impl StdError for SchedulerRedisUnavailableError {}

#[derive(Debug, Clone, Copy)]
struct SchedulerRedisRateLimitWait {
    retry_after: StdDuration,
    available_at: Instant,
}

#[derive(Debug, Clone, Copy)]
enum SchedulerRedisSelectionAdmission {
    NotRequired,
    /// Single instance: the local window was checked and the selection recorded there (see
    /// `reserve_local_selection`).
    LocallyRecorded,
    Recorded {
        rate_limit_available_at: Option<Instant>,
    },
    RateLimited(SchedulerRedisRateLimitWait),
}

enum SchedulerRedisExecutionOutcome<T> {
    Completed(T),
    NotStarted(SchedulerRedisAdmissionError),
    Failed { commit_unknown: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SchedulerRedisAdmissionError {
    BreakerOpen,
    LocalSchedulerOverloaded,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SchedulerRedisBreakerPhase {
    Closed,
    Open { until: Instant },
    HalfOpen,
}

#[derive(Debug)]
struct SchedulerRedisBreakerState {
    failure_generation: u64,
    consecutive_failures: u32,
    phase: SchedulerRedisBreakerPhase,
}

impl Default for SchedulerRedisBreakerState {
    fn default() -> Self {
        Self {
            failure_generation: 0,
            consecutive_failures: 0,
            phase: SchedulerRedisBreakerPhase::Closed,
        }
    }
}

fn scheduler_redis_failure_commit_unknown(err: &anyhow::Error) -> bool {
    let redis_error = err
        .chain()
        .find_map(|cause| cause.downcast_ref::<redis::RedisError>());
    let Some(redis_error) = redis_error else {
        return true;
    };

    if redis_error.is_connection_refusal() {
        return false;
    }

    redis_error.is_timeout()
        || redis_error.is_connection_dropped()
        || redis_error.kind() == redis::ErrorKind::IoError
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SchedulerRedisBreakerKind {
    Capacity,
    Snapshot,
    Affinity,
}

impl SchedulerRedisBreakerKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Capacity => "capacity",
            Self::Snapshot => "snapshot",
            Self::Affinity => "affinity",
        }
    }
}

#[derive(Debug, Default)]
struct SchedulerRedisBreakerStats {
    admitted: AtomicU64,
    local_saturated: AtomicU64,
    fail_fast: AtomicU64,
    recovery_probes: AtomicU64,
    failures: AtomicU64,
    recoveries: AtomicU64,
    cancelled_probes: AtomicU64,
    stale_successes: AtomicU64,
    stale_failures: AtomicU64,
    suppressed: AtomicU64,
    /// Timeouts not counted towards opening because this process was lagging at the time.
    local_lag_timeouts: AtomicU64,
    /// Excused timeouts since the last success; see `SCHEDULER_REDIS_MAX_CONSECUTIVE_EXCUSED_TIMEOUTS`.
    consecutive_excused_timeouts: AtomicU64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct SchedulerRedisBreakerStatsSnapshot {
    admitted: u64,
    local_saturated: u64,
    fail_fast: u64,
    recovery_probes: u64,
    failures: u64,
    recoveries: u64,
    cancelled_probes: u64,
    stale_successes: u64,
    stale_failures: u64,
    suppressed: u64,
}

#[derive(Debug)]
struct SchedulerRedisBreaker {
    kind: SchedulerRedisBreakerKind,
    state: Mutex<SchedulerRedisBreakerState>,
    stats: SchedulerRedisBreakerStats,
    operation_semaphore: Arc<Semaphore>,
    jitter_seed: u64,
    /// How late this process runs tasks; see `SCHEDULER_REDIS_LOCAL_LAG_EXCUSES_TIMEOUT`.
    runtime_lag: Arc<crate::common::runtime_lag::RuntimeLag>,
}

impl SchedulerRedisBreaker {
    fn new(kind: SchedulerRedisBreakerKind, max_in_flight: usize, jitter_seed: u64) -> Arc<Self> {
        Self::with_runtime_lag(
            kind,
            max_in_flight,
            jitter_seed,
            crate::common::runtime_lag::global().clone(),
        )
    }

    fn with_runtime_lag(
        kind: SchedulerRedisBreakerKind,
        max_in_flight: usize,
        jitter_seed: u64,
        runtime_lag: Arc<crate::common::runtime_lag::RuntimeLag>,
    ) -> Arc<Self> {
        Arc::new(Self {
            kind,
            state: Mutex::new(SchedulerRedisBreakerState::default()),
            stats: SchedulerRedisBreakerStats::default(),
            operation_semaphore: Arc::new(Semaphore::new(max_in_flight.max(1))),
            jitter_seed,
            runtime_lag,
        })
    }

    fn base_backoff_for_failure(consecutive_failures: u32) -> StdDuration {
        let shift = consecutive_failures.saturating_sub(1).min(4);
        SCHEDULER_REDIS_DEGRADED_BACKOFF_BASE
            .saturating_mul(1u32 << shift)
            .min(SCHEDULER_REDIS_DEGRADED_BACKOFF_MAX)
    }

    fn backoff_for_failure(
        &self,
        consecutive_failures: u32,
        failure_generation: u64,
    ) -> StdDuration {
        stable_scheduler_backoff_jitter(
            Self::base_backoff_for_failure(consecutive_failures),
            self.jitter_seed
                ^ failure_generation.wrapping_mul(0x9e37_79b9_7f4a_7c15)
                ^ u64::from(consecutive_failures).rotate_left(17),
        )
    }

    async fn begin_until(
        self: &Arc<Self>,
        deadline: tokio::time::Instant,
        operation_timeout: StdDuration,
    ) -> Result<SchedulerRedisOperationAdmission, SchedulerRedisAdmissionError> {
        let (failure_generation, recovery_probe) = {
            let now = Instant::now();
            let mut state = self.state.lock();
            match state.phase {
                SchedulerRedisBreakerPhase::Closed => (state.failure_generation, false),
                SchedulerRedisBreakerPhase::Open { until } if until > now => {
                    self.stats.fail_fast.fetch_add(1, Ordering::Relaxed);
                    self.stats.suppressed.fetch_add(1, Ordering::Relaxed);
                    return Err(SchedulerRedisAdmissionError::BreakerOpen);
                }
                SchedulerRedisBreakerPhase::Open { .. } => {
                    state.phase = SchedulerRedisBreakerPhase::HalfOpen;
                    self.stats.recovery_probes.fetch_add(1, Ordering::Relaxed);
                    (state.failure_generation, true)
                }
                SchedulerRedisBreakerPhase::HalfOpen => {
                    self.stats.fail_fast.fetch_add(1, Ordering::Relaxed);
                    self.stats.suppressed.fetch_add(1, Ordering::Relaxed);
                    return Err(SchedulerRedisAdmissionError::BreakerOpen);
                }
            }
        };
        let mut admission = SchedulerRedisOperationAdmission {
            breaker: self.clone(),
            operation_permit: None,
            failure_generation,
            recovery_probe,
            operation_timeout,
            completed: false,
        };
        let permit = match tokio::time::timeout_at(
            deadline,
            self.operation_semaphore.clone().acquire_owned(),
        )
        .await
        {
            Ok(Ok(permit)) if tokio::time::Instant::now() < deadline => permit,
            Ok(Ok(_)) | Ok(Err(_)) | Err(_) => {
                let saturated = self.stats.local_saturated.fetch_add(1, Ordering::Relaxed) + 1;
                if saturated == 1 || saturated.is_power_of_two() {
                    tracing::warn!(
                        breaker = self.kind.as_str(),
                        saturated,
                        timeout_ms = operation_timeout.as_millis() as u64,
                        "本地 Redis scheduler operation semaphore 饱和，Redis breaker 保持原状态"
                    );
                }
                return Err(SchedulerRedisAdmissionError::LocalSchedulerOverloaded);
            }
        };
        let still_current = {
            let state = self.state.lock();
            state.failure_generation == failure_generation
                && if recovery_probe {
                    state.phase == SchedulerRedisBreakerPhase::HalfOpen
                } else {
                    state.phase == SchedulerRedisBreakerPhase::Closed
                }
        };
        if !still_current {
            admission.completed = true;
            self.stats.fail_fast.fetch_add(1, Ordering::Relaxed);
            self.stats.suppressed.fetch_add(1, Ordering::Relaxed);
            return Err(SchedulerRedisAdmissionError::BreakerOpen);
        }
        admission.operation_permit = Some(permit);
        self.stats.admitted.fetch_add(1, Ordering::Relaxed);
        Ok(admission)
    }

    fn complete_success(&self, failure_generation: u64, recovery_probe: bool) {
        self.stats
            .consecutive_excused_timeouts
            .store(0, Ordering::Release);
        let mut state = self.state.lock();
        if state.failure_generation != failure_generation {
            let stale = self.stats.stale_successes.fetch_add(1, Ordering::Relaxed) + 1;
            if stale == 1 || stale.is_power_of_two() {
                tracing::debug!(
                    breaker = self.kind.as_str(),
                    failure_generation,
                    current_generation = state.failure_generation,
                    stale_successes = stale,
                    "忽略旧 generation 的 Redis scheduler success"
                );
            }
            return;
        }
        match (recovery_probe, state.phase) {
            (true, SchedulerRedisBreakerPhase::HalfOpen) => {
                state.phase = SchedulerRedisBreakerPhase::Closed;
                state.consecutive_failures = 0;
                self.stats.recoveries.fetch_add(1, Ordering::Relaxed);
                let suppressed = self.stats.suppressed.swap(0, Ordering::Relaxed);
                tracing::info!(
                    breaker = self.kind.as_str(),
                    failure_generation,
                    suppressed_requests = suppressed,
                    "Redis scheduler breaker 恢复，关闭 HalfOpen"
                );
            }
            (false, SchedulerRedisBreakerPhase::Closed) => {
                state.consecutive_failures = 0;
            }
            _ => {
                self.stats.stale_successes.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    fn complete_failure(
        &self,
        failure_generation: u64,
        recovery_probe: bool,
        operation: &'static str,
        operation_timeout: StdDuration,
        err: &anyhow::Error,
    ) {
        self.stats.failures.fetch_add(1, Ordering::Relaxed);
        let timeout_failure = err
            .chain()
            .any(|cause| cause.to_string().contains("超过共享总期限"));
        // The deadline counts from when the caller started, so it also expires when this process
        // ran the task late (saturated workers), with Redis answering in microseconds. Opening
        // the breaker then turns our own slowness into "Redis is unavailable" for everyone and
        // stops dispatching to idle accounts. Only count timeouts while the runtime is on time.
        //
        // Safety valve: a hung Redis can itself make this process lag (callers pile up), so the
        // excuse only holds while Redis keeps answering in between. Once
        // `SCHEDULER_REDIS_MAX_CONSECUTIVE_EXCUSED_TIMEOUTS` timeouts in a row were excused with
        // no success, timeouts count again and a real outage still opens the breaker.
        let runtime_lag = self.runtime_lag.recent_max();
        if timeout_failure
            && !recovery_probe
            && runtime_lag >= SCHEDULER_REDIS_LOCAL_LAG_EXCUSES_TIMEOUT
            && self
                .stats
                .consecutive_excused_timeouts
                .fetch_add(1, Ordering::AcqRel)
                < SCHEDULER_REDIS_MAX_CONSECUTIVE_EXCUSED_TIMEOUTS
        {
            self.stats
                .local_lag_timeouts
                .fetch_add(1, Ordering::Relaxed);
            let excused = self.stats.local_lag_timeouts.load(Ordering::Relaxed);
            if excused == 1 || excused.is_power_of_two() {
                tracing::warn!(
                    operation,
                    breaker = self.kind.as_str(),
                    runtime_lag_ms = runtime_lag.as_millis() as u64,
                    timeout_ms = operation_timeout.as_millis() as u64,
                    excused,
                    "Redis scheduler operation 超时发生在本进程调度延迟期间，不计入 breaker"
                );
            }
            return;
        }
        let (next_generation, consecutive_failures, backoff) = {
            let mut state = self.state.lock();
            if state.failure_generation != failure_generation {
                self.stats.stale_failures.fetch_add(1, Ordering::Relaxed);
                return;
            }
            state.consecutive_failures = state.consecutive_failures.saturating_add(1).max(1);
            if self.kind == SchedulerRedisBreakerKind::Snapshot && !recovery_probe {
                tracing::warn!(
                    operation,
                    breaker = self.kind.as_str(),
                    failure_generation,
                    consecutive_failures = state.consecutive_failures,
                    timeout_ms = operation_timeout.as_millis() as u64,
                    "Redis scheduler snapshot operation 失败但不打开 breaker，沿用本地调度缓存: {}",
                    err
                );
                return;
            }
            if self.kind == SchedulerRedisBreakerKind::Capacity
                && timeout_failure
                && !recovery_probe
                && state.consecutive_failures < SCHEDULER_REDIS_TIMEOUT_FAILURES_TO_OPEN
            {
                tracing::warn!(
                    operation,
                    breaker = self.kind.as_str(),
                    failure_generation,
                    consecutive_failures = state.consecutive_failures,
                    timeout_ms = operation_timeout.as_millis() as u64,
                    open_after_failures = SCHEDULER_REDIS_TIMEOUT_FAILURES_TO_OPEN,
                    "Redis scheduler capacity operation 超时但未打开 breaker: {}",
                    err
                );
                return;
            }
            state.failure_generation = state.failure_generation.wrapping_add(1);
            // Capacity timeouts only open the breaker on the third in a row; counting the two
            // tolerated ones in the back-off made that first opening 8 s instead of 2 s, eight
            // seconds without dispatching to idle accounts over a Redis hiccup.
            let backoff_failures =
                if self.kind == SchedulerRedisBreakerKind::Capacity && timeout_failure {
                    state
                        .consecutive_failures
                        .saturating_sub(SCHEDULER_REDIS_TIMEOUT_FAILURES_TO_OPEN - 1)
                        .max(1)
                } else {
                    state.consecutive_failures
                };
            let backoff = self.backoff_for_failure(backoff_failures, state.failure_generation);
            state.phase = SchedulerRedisBreakerPhase::Open {
                until: Instant::now() + backoff,
            };
            (
                state.failure_generation,
                state.consecutive_failures,
                backoff,
            )
        };
        let suppressed = self.stats.suppressed.swap(0, Ordering::Relaxed);
        tracing::warn!(
            operation,
            breaker = self.kind.as_str(),
            failure_generation,
            next_generation,
            recovery_probe,
            consecutive_failures,
            timeout_ms = operation_timeout.as_millis() as u64,
            backoff_ms = backoff.as_millis() as u64,
            suppressed_requests = suppressed,
            "Redis scheduler operation 失败，打开 breaker: {}",
            err
        );
    }

    fn cancel_probe(&self, failure_generation: u64) {
        let mut state = self.state.lock();
        if state.failure_generation != failure_generation
            || state.phase != SchedulerRedisBreakerPhase::HalfOpen
        {
            return;
        }
        let backoff =
            self.backoff_for_failure(state.consecutive_failures.max(1), state.failure_generation);
        state.phase = SchedulerRedisBreakerPhase::Open {
            until: Instant::now() + backoff,
        };
        self.stats.cancelled_probes.fetch_add(1, Ordering::Relaxed);
    }

    fn recovery_probe_due(&self) -> bool {
        matches!(
            self.state.lock().phase,
            SchedulerRedisBreakerPhase::Open { until } if until <= Instant::now()
        )
    }

    #[cfg(test)]
    fn is_degraded(&self) -> bool {
        self.state.lock().phase != SchedulerRedisBreakerPhase::Closed
    }

    fn retry_after(&self) -> Option<StdDuration> {
        let now = Instant::now();
        match self.state.lock().phase {
            SchedulerRedisBreakerPhase::Closed => None,
            SchedulerRedisBreakerPhase::Open { until } => Some(
                until
                    .checked_duration_since(now)
                    .unwrap_or_else(|| StdDuration::from_millis(1)),
            ),
            SchedulerRedisBreakerPhase::HalfOpen => Some(StdDuration::from_millis(1)),
        }
    }

    fn stats_snapshot(&self) -> SchedulerRedisBreakerStatsSnapshot {
        SchedulerRedisBreakerStatsSnapshot {
            admitted: self.stats.admitted.load(Ordering::Relaxed),
            local_saturated: self.stats.local_saturated.load(Ordering::Relaxed),
            fail_fast: self.stats.fail_fast.load(Ordering::Relaxed),
            recovery_probes: self.stats.recovery_probes.load(Ordering::Relaxed),
            failures: self.stats.failures.load(Ordering::Relaxed),
            recoveries: self.stats.recoveries.load(Ordering::Relaxed),
            cancelled_probes: self.stats.cancelled_probes.load(Ordering::Relaxed),
            stale_successes: self.stats.stale_successes.load(Ordering::Relaxed),
            stale_failures: self.stats.stale_failures.load(Ordering::Relaxed),
            suppressed: self.stats.suppressed.load(Ordering::Relaxed),
        }
    }
}

struct SchedulerRedisOperationAdmission {
    breaker: Arc<SchedulerRedisBreaker>,
    operation_permit: Option<OwnedSemaphorePermit>,
    failure_generation: u64,
    recovery_probe: bool,
    operation_timeout: StdDuration,
    completed: bool,
}

impl SchedulerRedisOperationAdmission {
    #[cfg(test)]
    fn recovery_probe(&self) -> bool {
        self.recovery_probe
    }

    fn success(mut self) {
        self.completed = true;
        self.breaker
            .complete_success(self.failure_generation, self.recovery_probe);
    }

    fn failure(mut self, operation: &'static str, err: &anyhow::Error) {
        self.completed = true;
        self.breaker.complete_failure(
            self.failure_generation,
            self.recovery_probe,
            operation,
            self.operation_timeout,
            err,
        );
    }
}

impl Drop for SchedulerRedisOperationAdmission {
    fn drop(&mut self) {
        if !self.completed && self.recovery_probe {
            self.breaker.cancel_probe(self.failure_generation);
        }
    }
}

fn stable_scheduler_backoff_jitter(base: StdDuration, seed: u64) -> StdDuration {
    let base_millis = base.as_millis().max(1);
    let spread = (base_millis / 10).max(1);
    let mixed = seed
        .wrapping_add(0x9e37_79b9_7f4a_7c15)
        .wrapping_mul(0xbf58_476d_1ce4_e5b9)
        ^ seed.rotate_left(27);
    let reduction = mixed as u128 % spread.saturating_add(1);
    StdDuration::from_millis(base_millis.saturating_sub(reduction).min(u64::MAX as u128) as u64)
}

enum PreparedInFlightSlot {
    Local(InFlightLeaseGuard),
    Redis {
        guard: InFlightLeaseGuard,
        effective_max_concurrent_requests: u32,
        global_max_concurrent_requests: u32,
        request_weight_units: u32,
        max_age: Option<StdDuration>,
    },
}

#[derive(Clone, Debug)]
enum PendingCredentialRuntimeMutation {
    Success {
        operation_id: uuid::Uuid,
        expected_generation: u64,
        success_count: u32,
    },
    ApiFailure {
        operation_id: uuid::Uuid,
        expected_generation: u64,
        last_used_at: String,
    },
    RefreshFailure {
        operation_id: uuid::Uuid,
        expected_generation: u64,
        last_used_at: String,
    },
    Disable {
        operation_id: uuid::Uuid,
        expected_generation: u64,
        reason: String,
        failure_count: Option<u32>,
        refresh_failure_count: Option<u32>,
        last_used_at: String,
    },
    Patch {
        operation_id: uuid::Uuid,
        patch: CredentialRuntimeStatePatch,
        /// The patch leaves every dispatch-relevant field equal to the account's local state
        /// when it was queued (e.g. "enable" on an account that is already enabled). It still
        /// has to reach PgSQL, but it must not pull the account out of scheduling meanwhile.
        dispatch_neutral: bool,
    },
}

struct PersistedCredentialRuntimeMutation {
    state: CredentialRuntimeStateRow,
    credential_disabled: Option<bool>,
    applied: bool,
}

#[derive(Clone, Copy)]
struct TokenRefreshBudgets {
    workflow: StdDuration,
    coordination: StdDuration,
    reconciliation: StdDuration,
}

impl Default for TokenRefreshBudgets {
    fn default() -> Self {
        Self {
            workflow: TOKEN_REFRESH_WORKFLOW_TIMEOUT,
            coordination: TOKEN_REFRESH_COORDINATION_WAIT_TIMEOUT,
            reconciliation: TOKEN_REFRESH_RECONCILIATION_RESERVE,
        }
    }
}

#[derive(Clone, Copy)]
struct TokenRefreshDeadlines {
    work: tokio::time::Instant,
    total: tokio::time::Instant,
    coordination: tokio::time::Instant,
}

impl TokenRefreshBudgets {
    fn deadlines(self) -> anyhow::Result<TokenRefreshDeadlines> {
        if self.reconciliation > self.workflow {
            return Err(RefreshFailure::new(
                RefreshFailureStage::Internal,
                RefreshFailureKind::InvalidConfiguration,
                None,
                None,
                false,
            )
            .into());
        }
        let now = tokio::time::Instant::now();
        let work_budget = self.workflow.saturating_sub(self.reconciliation);
        Ok(TokenRefreshDeadlines {
            work: now + work_budget,
            total: now + self.workflow,
            coordination: now + self.coordination.min(work_budget),
        })
    }
}

async fn run_refresh_step_until<T>(
    operation: &'static str,
    deadline: tokio::time::Instant,
    future: impl Future<Output = anyhow::Result<T>>,
) -> anyhow::Result<T> {
    // Keep the permit-owning refresh future in the request task. Dropping a request must drop the
    // HTTP future and its auxiliary concurrency permit synchronously; aborting an unjoined child
    // task only schedules that cleanup and can transiently strand the shared permit. Potentially
    // blocking client construction is already isolated by AuxiliaryRuntime::refresh_client.
    match tokio::time::timeout_at(deadline, AssertUnwindSafe(future).catch_unwind()).await {
        Ok(Ok(result)) => result,
        Ok(Err(_)) => {
            tracing::warn!(operation, "token refresh task terminated unexpectedly");
            Err(RefreshFailure::new(
                RefreshFailureStage::Internal,
                RefreshFailureKind::Internal,
                None,
                None,
                true,
            )
            .into())
        }
        Err(_) => {
            tracing::warn!(operation, "token refresh step exceeded its deadline");
            Err(RefreshFailure::new(
                RefreshFailureStage::Internal,
                RefreshFailureKind::Timeout,
                None,
                None,
                true,
            )
            .into())
        }
    }
}

async fn refresh_token_until(
    credentials: &KiroCredentials,
    config: &Config,
    client: Arc<reqwest::Client>,
    admission: Option<RefreshSendAdmission>,
    deadline: tokio::time::Instant,
    operation: &'static str,
) -> anyhow::Result<KiroCredentials> {
    let credentials = credentials.clone();
    let config = config.clone();
    run_refresh_step_until(operation, deadline, async move {
        refresh_token_with_client(&credentials, &config, client, admission).await
    })
    .await
}

struct RedisRefreshLeaseDropGuard {
    redis: Arc<RedisStore>,
    postgres: Option<Arc<PostgresStore>>,
    lease: Option<RedisRefreshLease>,
    send_started: Arc<AtomicBool>,
    persisted_storage_revision: Arc<AtomicU64>,
    rejected_access_token: Option<String>,
}

impl RedisRefreshLeaseDropGuard {
    fn new(
        redis: Arc<RedisStore>,
        postgres: Option<Arc<PostgresStore>>,
        lease: RedisRefreshLease,
        send_started: Arc<AtomicBool>,
        persisted_storage_revision: Arc<AtomicU64>,
        rejected_access_token: Option<String>,
    ) -> Self {
        Self {
            redis,
            postgres,
            lease: Some(lease),
            send_started,
            persisted_storage_revision,
            rejected_access_token,
        }
    }

    fn disarm(&mut self) {
        self.lease.take();
    }
}

impl Drop for RedisRefreshLeaseDropGuard {
    fn drop(&mut self) {
        let Some(lease) = self.lease.take() else {
            return;
        };
        let redis = self.redis.clone();
        let postgres = self.postgres.clone();
        let send_committed = self.send_started.load(Ordering::Acquire);
        let mut persisted_storage_revision =
            self.persisted_storage_revision.load(Ordering::Acquire);
        let rejected_access_token = self.rejected_access_token.take();
        let credential_id = lease.credential_id;
        let refresh_generation = lease.generation;
        let accepted =
            spawn_critical_storage_task("提交取消中的 Redis Token 刷新 outcome", async move {
                if !send_committed {
                    let _ = tokio::time::timeout(
                        REFRESH_REDIS_LOCK_OP_TIMEOUT,
                        redis.cancel_token_refresh(&lease),
                    )
                    .await
                    .map_err(|_| anyhow::anyhow!("取消未发送的 Redis Token 刷新 leader 超时"))??;
                    return Ok(());
                }
                if persisted_storage_revision == 0 && send_committed {
                    if let Some(postgres) = postgres {
                        if let Ok(Ok(Some(authoritative))) = tokio::time::timeout(
                            CREDENTIAL_PGSQL_SYNC_TIMEOUT,
                            postgres.load_credential(credential_id),
                        )
                        .await
                        {
                            let token_changed = rejected_access_token.as_deref().map_or_else(
                                || authoritative.access_token.is_some(),
                                |rejected| authoritative.access_token.as_deref() != Some(rejected),
                            );
                            if token_changed {
                                persisted_storage_revision = authoritative.storage_revision;
                            }
                        }
                    }
                }
                if persisted_storage_revision > 0 {
                    let _ = tokio::time::timeout(
                        REFRESH_REDIS_LOCK_OP_TIMEOUT,
                        redis.complete_token_refresh_success(&lease, persisted_storage_revision),
                    )
                    .await
                    .map_err(|_| anyhow::anyhow!("取消清理 Redis Token 刷新 success 超时"))??;
                    return Ok(());
                }
                let failure = RedisRefreshFailure {
                    stage: RedisRefreshFailureStage::Internal,
                    kind: RedisRefreshFailureKind::Internal,
                    status: None,
                    retry_after: None,
                    send_committed,
                    health_action_required: false,
                };
                let _ = tokio::time::timeout(
                    REFRESH_REDIS_LOCK_OP_TIMEOUT,
                    redis.complete_token_refresh_failure(&lease, &failure, false),
                )
                .await
                .map_err(|_| anyhow::anyhow!("取消清理 Redis Token 刷新 outcome 超时"))??;
                Ok(())
            });
        if !accepted {
            tracing::error!(
                credential_id,
                refresh_generation,
                send_committed,
                "Critical cleanup lane rejected a cancelled Redis token refresh outcome"
            );
        }
    }
}

#[derive(Clone)]
struct PendingCredentialStatsBatch {
    operation_id: uuid::Uuid,
    deltas: HashMap<u64, CredentialStatsDeltaRow>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct PendingPersistenceBacklog {
    stats_batches: usize,
    stats_deltas: usize,
    runtime_mutations: usize,
}

impl PendingPersistenceBacklog {
    fn is_empty(self) -> bool {
        self.stats_batches == 0 && self.stats_deltas == 0 && self.runtime_mutations == 0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StatsBatchFlushOutcome {
    NoWork,
    Persisted,
    Failed,
}

impl PendingCredentialRuntimeMutation {
    fn operation_id(&self) -> uuid::Uuid {
        match self {
            Self::Success { operation_id, .. }
            | Self::ApiFailure { operation_id, .. }
            | Self::Disable { operation_id, .. }
            | Self::Patch { operation_id, .. } => *operation_id,
            Self::RefreshFailure { operation_id, .. } => *operation_id,
        }
    }

    fn requires_dispatch_quarantine(&self) -> bool {
        match self {
            Self::Disable { .. } => true,
            Self::Patch {
                dispatch_neutral: true,
                ..
            } => false,
            Self::Patch { patch, .. } => {
                // A patch that only advances the generation (per-account concurrency or RPM
                // edits) changes no dispatch-relevant state, so it must not pull the account
                // out of scheduling while the replay queue drains. Quarantining it made an
                // account look disabled for seconds after a concurrency edit whenever its
                // recent results were still being persisted.
                let generation_only = patch.failure_count.is_none()
                    && patch.refresh_failure_count.is_none()
                    && patch.warmup_remaining.is_none()
                    && patch.last_used_at.is_none()
                    && patch.credential_disabled.is_none()
                    && matches!(
                        patch.disabled_reason,
                        CredentialRuntimeDisabledReasonPatch::Preserve
                    );
                patch.credential_disabled.is_some()
                    || !matches!(
                        patch.disabled_reason,
                        CredentialRuntimeDisabledReasonPatch::Preserve
                    )
                    || (patch.advance_generation && !generation_only)
            }
            Self::Success { .. } | Self::ApiFailure { .. } => false,
            Self::RefreshFailure { .. } => false,
        }
    }

    fn coalesce_into_previous(&self, previous: &mut Self) -> bool {
        match (previous, self) {
            (
                Self::Success {
                    expected_generation: previous_generation,
                    success_count: previous_success_count,
                    ..
                },
                Self::Success {
                    expected_generation,
                    success_count,
                    ..
                },
            ) if previous_generation == expected_generation => {
                *previous_success_count =
                    previous_success_count.saturating_add((*success_count).max(1));
                true
            }
            _ => false,
        }
    }
}

async fn credential_pgsql_sync_with_timeout<T: Send>(
    operation: &'static str,
    timeout: StdDuration,
    future: impl Future<Output = anyhow::Result<T>> + Send,
) -> anyhow::Result<T> {
    tokio::time::timeout(timeout, future)
        .await
        .map_err(|_| anyhow::anyhow!("{}超过 {}ms", operation, timeout.as_millis()))?
}

async fn credential_pgsql_sync_until<T: Send>(
    operation: &'static str,
    deadline: tokio::time::Instant,
    future: impl Future<Output = anyhow::Result<T>> + Send,
) -> anyhow::Result<T> {
    let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
    if remaining.is_zero() {
        anyhow::bail!("{}超过工作流总期限", operation);
    }
    credential_pgsql_sync_with_timeout(
        operation,
        remaining.min(CREDENTIAL_PGSQL_SYNC_TIMEOUT),
        future,
    )
    .await
}

async fn acquire_refresh_lock_until<'a>(
    lock: &'a TokioMutex<()>,
    deadline: tokio::time::Instant,
    credential_id: u64,
) -> anyhow::Result<tokio::sync::MutexGuard<'a, ()>> {
    tokio::time::timeout_at(deadline, lock.lock())
        .await
        .map_err(|_| {
            tracing::warn!(credential_id, "local token refresh lock wait timed out");
            anyhow::Error::new(RefreshFailure::new(
                RefreshFailureStage::Coordination,
                RefreshFailureKind::Timeout,
                None,
                None,
                false,
            ))
        })
}

#[cfg(test)]
fn refresh_step_timeout(deadline: tokio::time::Instant, cap: StdDuration) -> Option<StdDuration> {
    let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
    (!remaining.is_zero()).then_some(remaining.min(cap))
}

#[derive(Debug, Default, PartialEq, Eq)]
struct RuntimeMutationCleanupReport {
    removed: u64,
    batches: usize,
    saturated: bool,
}

/// Account event kind for a scheduler audit row: enabling is a recovery, disabling is split into
/// quota, risk control and other automatic disables.
fn scheduler_account_event_kind(action: &str, reason: DisabledReason) -> AccountEventKind {
    if action == "auto_enable_credential" {
        return AccountEventKind::AutoEnabled;
    }
    match reason {
        DisabledReason::QuotaExceeded => AccountEventKind::QuotaExhausted,
        DisabledReason::TemporarilySuspended
        | DisabledReason::AccountSuspended
        | DisabledReason::AccountLocked
        | DisabledReason::SelectedModelRefusal
        | DisabledReason::ModelAccessRestricted => AccountEventKind::RiskControlled,
        DisabledReason::Manual => AccountEventKind::ManualDisabled,
        DisabledReason::TooManyFailures
        | DisabledReason::TooManyRefreshFailures
        | DisabledReason::InvalidRefreshToken
        | DisabledReason::InvalidConfig
        | DisabledReason::NoClaudeModels => AccountEventKind::AutoDisabled,
    }
}

async fn cleanup_runtime_mutation_history_batches(
    store: Arc<PostgresStore>,
    retention: StdDuration,
    batch_limit: usize,
    max_batches: usize,
    budget: StdDuration,
) -> anyhow::Result<RuntimeMutationCleanupReport> {
    cleanup_runtime_mutation_history_batches_with(batch_limit, max_batches, budget, move || {
        let store = store.clone();
        async move {
            store
                .cleanup_credential_runtime_mutations(retention, batch_limit)
                .await
        }
    })
    .await
}

async fn cleanup_runtime_mutation_history_batches_with<F, Fut>(
    batch_limit: usize,
    max_batches: usize,
    budget: StdDuration,
    mut cleanup_batch: F,
) -> anyhow::Result<RuntimeMutationCleanupReport>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = anyhow::Result<u64>> + Send,
{
    if batch_limit == 0 || max_batches == 0 || budget.is_zero() {
        return Ok(RuntimeMutationCleanupReport::default());
    }
    let deadline = tokio::time::Instant::now() + budget;
    let mut report = RuntimeMutationCleanupReport::default();
    while report.batches < max_batches {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            report.saturated = true;
            break;
        }
        let removed = credential_pgsql_sync_with_timeout(
            "清理 PgSQL 凭据 mutation 幂等记录",
            remaining.min(CREDENTIAL_PGSQL_SYNC_TIMEOUT),
            cleanup_batch(),
        )
        .await?;
        report.batches += 1;
        report.removed = report.removed.saturating_add(removed);
        if removed < batch_limit as u64 {
            return Ok(report);
        }
    }
    report.saturated = true;
    Ok(report)
}

/// Observer of subscription changes, see [`MultiTokenManager::set_subscription_tier_observer`].
pub(crate) type SubscriptionTierObserver = Box<dyn Fn(u64, &'static str) + Send + Sync>;
pub(crate) type RuntimeReloadObserver = Box<dyn Fn(&Config, &Config) + Send + Sync>;

/// Minimum time between two account-info refreshes of one credential after model rejections.
const MODEL_REJECTION_REFRESH_INTERVAL: StdDuration = StdDuration::from_secs(10 * 60);

fn block_on_credential_pgsql<T: Send>(
    operation: &'static str,
    future: impl Future<Output = anyhow::Result<T>> + Send,
) -> anyhow::Result<T> {
    block_on_storage(operation, async move {
        credential_pgsql_sync_with_timeout(operation, CREDENTIAL_PGSQL_SYNC_TIMEOUT, future).await
    })
}

fn initial_in_flight_lease_id(redis_enabled: bool) -> u64 {
    if !redis_enabled {
        return 1;
    }
    let seq = LOCAL_REDIS_LEASE_NAMESPACE_SEQ.fetch_add(1, Ordering::Relaxed);
    let now = Utc::now()
        .timestamp_nanos_opt()
        .map(|value| value as u64)
        .unwrap_or_else(|| Utc::now().timestamp_micros() as u64);
    let pid = std::process::id() as u64;
    let mixed = now ^ pid.rotate_left(17) ^ seq.rotate_left(33);
    let namespace = mixed % LOCAL_REDIS_LEASE_NAMESPACE_COUNT + 1;
    namespace.saturating_mul(LOCAL_REDIS_LEASE_COUNTER_SPACE)
}

struct CredentialRemovalGuard<'a> {
    manager: &'a MultiTokenManager,
    id: u64,
}

impl Drop for CredentialRemovalGuard<'_> {
    fn drop(&mut self) {
        let should_unblock = {
            let mut entries = self.manager.entries.lock();
            entries
                .iter_mut()
                .find(|entry| entry.id == self.id)
                .is_some_and(|entry| {
                    entry.removal_in_progress = false;
                    !entry.disabled
                })
        };
        if should_unblock {
            if let Err(error) = self
                .manager
                .clear_scheduler_dispatch_block_for_credential(self.id)
            {
                tracing::warn!(credential_id = self.id, %error, "failed to release temporary removal dispatch block");
            }
            self.manager.notify_dispatch_state_changed();
        }
    }
}

impl MultiTokenManager {
    pub(crate) fn screening_store(&self) -> Option<Arc<PostgresStore>> {
        self.postgres_store.clone()
    }

    /// 创建多凭据 Token 管理器
    ///
    /// # Arguments
    /// * `config` - 应用配置
    /// * `credentials` - 凭据列表
    /// * `proxy` - 可选的代理配置
    /// * `credentials_path` - 已废弃，保留参数用于测试和调用兼容；生产不写凭据文件
    /// * `is_multiple_format` - 已废弃，保留参数用于测试和调用兼容
    #[cfg(test)]
    pub fn new(
        config: Config,
        credentials: Vec<KiroCredentials>,
        proxy: Option<ProxyConfig>,
        credentials_path: Option<PathBuf>,
        is_multiple_format: bool,
    ) -> anyhow::Result<Self> {
        let _ = (credentials_path, is_multiple_format);
        Self::new_with_postgres_store(config, credentials, proxy, None, false, None)
    }

    #[cfg(test)]
    pub fn new_with_postgres_store(
        config: Config,
        credentials: Vec<KiroCredentials>,
        proxy: Option<ProxyConfig>,
        credentials_path: Option<PathBuf>,
        is_multiple_format: bool,
        postgres_store: Option<Arc<PostgresStore>>,
    ) -> anyhow::Result<Self> {
        Self::new_with_stores(
            config,
            credentials,
            proxy,
            credentials_path,
            is_multiple_format,
            postgres_store,
            None,
        )
    }

    #[cfg(test)]
    pub fn new_with_stores(
        config: Config,
        credentials: Vec<KiroCredentials>,
        proxy: Option<ProxyConfig>,
        credentials_path: Option<PathBuf>,
        is_multiple_format: bool,
        postgres_store: Option<Arc<PostgresStore>>,
        redis_store: Option<Arc<RedisStore>>,
    ) -> anyhow::Result<Self> {
        let _ = (credentials_path, is_multiple_format);
        Self::new_with_stores_and_runtime_state(
            config,
            credentials,
            proxy,
            postgres_store,
            redis_store,
            None,
        )
    }

    #[cfg(test)]
    pub(crate) fn new_with_stores_and_runtime_state(
        config: Config,
        credentials: Vec<KiroCredentials>,
        proxy: Option<ProxyConfig>,
        postgres_store: Option<Arc<PostgresStore>>,
        redis_store: Option<Arc<RedisStore>>,
        initial_runtime_states: Option<HashMap<u64, CredentialRuntimeStateRow>>,
    ) -> anyhow::Result<Self> {
        Self::new_with_stores_and_runtime_state_and_account_info(
            config,
            credentials,
            proxy,
            postgres_store,
            redis_store,
            initial_runtime_states,
            None,
        )
    }

    pub(crate) fn new_with_stores_and_runtime_state_and_account_info(
        config: Config,
        mut credentials: Vec<KiroCredentials>,
        proxy: Option<ProxyConfig>,
        postgres_store: Option<Arc<PostgresStore>>,
        redis_store: Option<Arc<RedisStore>>,
        initial_runtime_states: Option<HashMap<u64, CredentialRuntimeStateRow>>,
        initial_account_info: Option<HashMap<u64, CredentialAccountInfoRow>>,
    ) -> anyhow::Result<Self> {
        validate_token_refresh_admission_config(&config)?;
        if credentials.iter().any(|credential| credential.id.is_none()) {
            if let Some(store) = &postgres_store {
                let store = store.clone();
                credentials =
                    block_on_credential_pgsql("通过 PgSQL 为无 ID 凭据分配 ID", async move {
                        let mut resolved = Vec::with_capacity(credentials.len());
                        for credential in credentials {
                            if credential.id.is_some() {
                                resolved.push(credential);
                            } else {
                                resolved.push(store.insert_credential(&credential).await?);
                            }
                        }
                        Ok(resolved)
                    })?;
            }
        }

        // 计算当前最大 ID，为没有 ID 的凭据分配新 ID
        let max_existing_id = credentials.iter().filter_map(|c| c.id).max().unwrap_or(0);
        let mut next_id = max_existing_id + 1;
        let mut has_new_ids = false;
        let mut has_new_machine_ids = false;
        let config_ref = &config;

        let entries: Vec<CredentialEntry> = credentials
            .into_iter()
            .map(|mut cred| {
                cred.canonicalize_auth_method();
                cred.normalize_supported_models();
                cred.normalize_api_key_defaults();
                cred.normalize_external_idp_defaults();
                let id = cred.id.unwrap_or_else(|| {
                    let id = next_id;
                    next_id += 1;
                    cred.id = Some(id);
                    has_new_ids = true;
                    id
                });
                if machine_id::is_legacy_global_machine_id(&cred, config_ref) {
                    tracing::warn!(
                        credential_id = id,
                        "检测到旧版本全局 machineId，迁移为账号级 identity profile"
                    );
                    cred.machine_id = None;
                }
                if machine_id::ensure_identity_fields(&mut cred, config_ref) {
                    has_new_machine_ids = true;
                }
                CredentialEntry {
                    id,
                    credentials: cred.clone(),
                    failure_count: 0,
                    refresh_failure_count: 0,
                    runtime_revision: 0,
                    runtime_generation: 0,
                    runtime_persistence_degraded: false,
                    runtime_persistence_quarantined: false,
                    removal_in_progress: false,
                    disabled: cred.disabled, // 从配置文件读取 disabled 状态
                    disabled_reason: if cred.disabled {
                        Some(DisabledReason::Manual)
                    } else {
                        None
                    },
                    account_quota_block_until: None,
                    success_count: 0,
                    total_selection_count: 0,
                    last_used_at: None,
                    cooldown_until: None,
                    refresh_block: None,
                    cooldown_reason: None,
                    model_cooldowns: HashMap::new(),
                    rate_limit_available_at: None,
                    in_flight_requests: 0,
                    in_flight_leases: Vec::new(),
                    warmup_remaining: 0,
                    health: SchedulerHealthState::default(),
                    model_health: HashMap::new(),
                    selection_events: VecDeque::new(),
                    last_auto_heal_at: None,
                    auto_heal_consecutive_rounds: 0,
                    upstream_fault_streak: 0,
                    upstream_fault_seq: 0,
                    redis_full_until: None,
                    last_upstream_fault_concentrated: false,
                    degrade_scores: HashMap::new(),
                }
            })
            .collect();

        // 校验 API Key 凭据配置完整性：authMethod=api_key 时必须提供 kiroApiKey
        let mut entries = entries;
        let mut invalid_config_credential_ids = Vec::new();
        for entry in &mut entries {
            if entry.credentials.kiro_api_key.is_none()
                && entry
                    .credentials
                    .auth_method
                    .as_deref()
                    .map(|m| m.eq_ignore_ascii_case("api_key") || m.eq_ignore_ascii_case("apikey"))
                    .unwrap_or(false)
            {
                tracing::warn!(
                    "凭据 #{} 配置了 authMethod=api_key 但缺少 kiroApiKey 字段，已自动禁用",
                    entry.id
                );
                entry.disabled = true;
                entry.disabled_reason = Some(DisabledReason::InvalidConfig);
                invalid_config_credential_ids.push(entry.id);
            }
        }

        if let Some(account_info) = initial_account_info.as_ref() {
            for entry in &mut entries {
                Self::apply_account_info_quota_guard(entry, account_info.get(&entry.id));
            }
        }

        // 检测重复 ID
        let mut seen_ids = std::collections::HashSet::new();
        let mut duplicate_ids = Vec::new();
        for entry in &entries {
            if !seen_ids.insert(entry.id) {
                duplicate_ids.push(entry.id);
            }
        }
        if !duplicate_ids.is_empty() {
            anyhow::bail!("检测到重复的凭据 ID: {:?}", duplicate_ids);
        }

        // 一个账号记录只允许对应一个独立 machineId；同一账号池内也不能
        // 有两个账号复用同一个身份，否则上游会把它们视为同一设备。
        let mut seen_machine_ids = HashMap::new();
        for entry in &entries {
            let effective_machine_id =
                machine_id::generate_from_credentials(&entry.credentials, &config);
            if let Some(other_id) = seen_machine_ids.insert(effective_machine_id, entry.id) {
                anyhow::bail!(
                    "检测到重复的账号 machineId：账号 #{} 与账号 #{} 共享身份",
                    other_id,
                    entry.id
                );
            }
        }

        // 选择初始凭据：优先级最高（priority 最小）的可用凭据，无可用凭据时为 0
        let initial_id = entries
            .iter()
            .filter(|entry| Self::entry_is_scheduler_available(entry))
            .min_by_key(|e| e.credentials.priority)
            .map(|e| e.id)
            .unwrap_or(0);

        let load_balancing_mode = parse_load_balancing_mode(&config)?;
        let proxy_resources = if let Some(store) = &postgres_store {
            let store = store.clone();
            match block_on_credential_pgsql("从 PgSQL 加载代理资源", async move {
                store.load_proxy_resources().await
            }) {
                Ok(resources) => resources
                    .into_iter()
                    .map(ProxyResourceRuntime::from)
                    .map(|resource| (resource.id, resource))
                    .collect(),
                Err(err) => {
                    tracing::warn!("加载代理资源失败: {}", err);
                    HashMap::new()
                }
            }
        } else {
            HashMap::new()
        };
        let redis_enabled = redis_store.is_some();
        let initial_lease_id = initial_in_flight_lease_id(redis_enabled);
        let scheduler_instance_id: Arc<str> = Arc::from(uuid::Uuid::new_v4().to_string());
        let scheduler_redis_breaker = SchedulerRedisBreaker::new(
            SchedulerRedisBreakerKind::Capacity,
            SCHEDULER_REDIS_MAX_IN_FLIGHT_OPERATIONS,
            initial_lease_id ^ 0x4341_5041_4349_5459,
        );
        let scheduler_redis_snapshot_breaker = SchedulerRedisBreaker::new(
            SchedulerRedisBreakerKind::Snapshot,
            SCHEDULER_REDIS_SNAPSHOT_MAX_IN_FLIGHT_OPERATIONS,
            initial_lease_id ^ 0x534e_4150_5348_4f54,
        );
        let scheduler_redis_affinity_breaker = SchedulerRedisBreaker::new(
            SchedulerRedisBreakerKind::Affinity,
            SCHEDULER_REDIS_AFFINITY_MAX_IN_FLIGHT_OPERATIONS,
            initial_lease_id ^ 0x4146_4649_4e49_5459,
        );
        let scheduler_redis_release_dispatcher = redis_store.as_ref().map(|redis| {
            SchedulerRedisReleaseDispatcher::new(redis.clone(), scheduler_instance_id.clone())
        });
        let auxiliary_runtime =
            AuxiliaryRuntime::new(&config, proxy.as_ref(), postgres_store.is_some())?;
        auxiliary_runtime.set_token_refresh_redis_store(redis_store.clone());
        let manager = Self {
            config: RwLock::new(Arc::new(config)),
            runtime_config_write: Mutex::new(()),
            runtime_reload_observer: std::sync::OnceLock::new(),
            #[cfg(test)]
            selected_dispatch_barrier: Mutex::new(None),
            config_generation: AtomicU64::new(next_config_generation()),
            proxy,
            entries: Arc::new(Mutex::new(entries)),
            credential_membership_epoch: AtomicU64::new(0),
            current_id: Mutex::new(initial_id),
            refresh_states: Mutex::new(HashMap::new()),
            auxiliary_runtime,
            postgres_store,
            redis_store,
            proxy_resources: Arc::new(Mutex::new(proxy_resources)),
            load_balancing_mode: Mutex::new(load_balancing_mode),
            last_stats_save_at: Mutex::new(None),
            last_runtime_mutation_cleanup_at: Mutex::new(None),
            last_scheduler_redis_sync_at: Arc::new(Mutex::new(None)),
            last_scheduler_redis_cleanup_at: Mutex::new(None),
            last_local_in_flight_lease_scan_at: Mutex::new(None),
            scheduler_redis_breaker,
            scheduler_redis_snapshot_breaker,
            scheduler_redis_affinity_breaker,
            scheduler_redis_release_dispatcher,
            #[cfg(test)]
            request_binding_snapshot_reads: AtomicU64::new(0),
            scheduler_redis_sync_in_flight: Arc::new(AtomicBool::new(false)),
            scheduler_redis_full_sync_requested: Arc::new(AtomicU64::new(0)),
            scheduler_redis_full_sync_applied: Arc::new(AtomicU64::new(0)),
            scheduler_redis_dirty_credential_ids: Arc::new(Mutex::new(HashSet::new())),
            scheduler_instance_id,
            upstream_fault_log: Mutex::new(UpstreamFaultLog::default()),
            stats_dirty: AtomicBool::new(false),
            pending_stats_deltas: Mutex::new(HashMap::new()),
            pending_stats_batches: Mutex::new(VecDeque::new()),
            pending_runtime_mutations: Mutex::new(HashMap::new()),
            last_runtime_success_reconcile_probe_at: Mutex::new(HashMap::new()),
            #[cfg(test)]
            runtime_success_reconcile_probe_attempts: AtomicU64::new(0),
            overflow_runtime_mutations: AtomicU64::new(0),
            runtime_mutation_flush_cursor: AtomicU64::new(0),
            session_bindings: Mutex::new(HashMap::new()),
            bound_session_counts: Mutex::new(None),
            session_concurrency: SessionConcurrency::default(),
            capacity_signal: Arc::new(CapacitySignal::default()),
            no_free_slot_cache: Mutex::new(NoFreeSlotCache::default()),
            dispatch_wait_cache: Mutex::new(DispatchWaitCache::default()),
            redis_single_instance: AtomicBool::new(false),
            stopping: AtomicBool::new(false),
            local_pool_risk_circuit: Mutex::new(LocalPoolRiskCircuit::default()),
            fleet_risk_breaker: Mutex::new(fleet_breaker::FleetRiskBreaker::default()),
            released_in_flight_lease_tombstones: Arc::new(Mutex::new(Default::default())),
            next_in_flight_lease_id: AtomicU64::new(initial_lease_id),
            queued_requests: Arc::new(AtomicU32::new(0)),
            dispatch_progress: DispatchProgress::default(),
            started_at: Instant::now(),
            selection_reservation_gate: TokioMutex::new(()),
            tier_sticky_migration_last: Mutex::new(None),
            auto_heal_gate: TokioMutex::new(()),
            credential_insert_gate: TokioMutex::new(()),
            #[cfg(test)]
            auto_heal_pgsql_attempts: AtomicU64::new(0),
            model_capability_cohort_generation: AtomicU64::new(1),
            model_capability_cohort_changed: Notify::new(),
            model_rejection_refreshes: Mutex::new(HashMap::new()),
            refusal_health: Mutex::new(Default::default()),
            model_access_observer: std::sync::OnceLock::new(),
            subscription_tier_observer: std::sync::OnceLock::new(),
            model_capability_cohort_cache: Mutex::new(ModelCapabilityCohortCache::default()),
        };
        if let Some(dispatcher) = &manager.scheduler_redis_release_dispatcher {
            let entries = Arc::downgrade(&manager.entries);
            let capacity_signal = Arc::downgrade(&manager.capacity_signal);
            dispatcher.set_on_released(move || {
                // Redis now agrees these slots are free: drop every "Redis says full" hint
                // (cheap, they are short-lived) and let waiters look again.
                if let Some(entries) = entries.upgrade() {
                    for entry in entries.lock().iter_mut() {
                        entry.redis_full_until = None;
                    }
                }
                if let Some(signal) = capacity_signal.upgrade() {
                    signal.notify_state_changed();
                }
            });
        }

        // 如果有新分配的 ID 或新生成的 machineId，立即持久化到 PgSQL。
        if has_new_ids || has_new_machine_ids {
            if let Err(e) = manager.persist_credentials() {
                tracing::warn!("补全凭据 ID/machineId 后持久化失败: {}", e);
            } else {
                tracing::info!("已补全凭据 ID/machineId 并写入数据库");
            }
        }

        // 加载持久化的统计数据（success_count, last_used_at）
        manager.load_stats();
        if let Some(states) = initial_runtime_states {
            manager.apply_loaded_runtime_states(&states);
        } else {
            manager.load_runtime_state();
        }
        if let Some(account_info) = initial_account_info {
            manager.apply_loaded_account_info(&account_info);
        }
        manager.select_highest_priority();
        manager.refresh_scheduler_state_from_redis_force_best_effort();
        for id in invalid_config_credential_ids {
            manager.record_scheduler_credential_audit(
                "auto_disable_credential",
                id,
                DisabledReason::InvalidConfig,
                "startup_invalid_config",
                "凭据配置无效，启动时已自动禁用",
                serde_json::json!({
                    "configError": "api_key_auth_without_kiro_api_key",
                }),
            );
        }

        Ok(manager)
    }

    /// 获取当前运行时配置的独立副本（管理端编辑、持久化用）。热路径用
    /// [`Self::runtime_config_snapshot`]，不要深拷贝整份配置。
    pub fn runtime_config(&self) -> Config {
        Config::clone(&self.config.read())
    }

    /// 当前运行时配置的共享快照：只克隆 `Arc`。配置更新会换成新快照，已拿到的快照保持不变，
    /// 一个请求内看到的配置前后一致。
    pub fn runtime_config_snapshot(&self) -> Arc<Config> {
        self.config.read().clone()
    }

    /// The config snapshot together with its generation. The generation changes whenever a new
    /// snapshot is installed; both are read under the same lock so they always match.
    pub fn runtime_config_snapshot_with_generation(&self) -> (Arc<Config>, u64) {
        let config = self.config.read();
        (
            config.clone(),
            self.config_generation.load(Ordering::Acquire),
        )
    }

    fn install_runtime_config(&self, config: Config) {
        let mut current = self.config.write();
        *current = Arc::new(config);
        self.config_generation
            .store(next_config_generation(), Ordering::Release);
    }

    /// 空回是否让账号冷却（全局开关，默认关闭）。
    pub fn empty_turn_cooldown_enabled(&self) -> bool {
        self.config.read().credential_empty_turn_cooldown_enabled
    }

    /// RPM/并发抖动带：启用且 factor > 0 时返回带参数，否则 `None`。
    /// 调用方对 `None` 走原路径，行为与未加抖动完全一致。
    pub(crate) fn scheduling_jitter(&self) -> Option<SchedulingJitterConfig> {
        self.config.read().scheduling_jitter.band()
    }

    /// 记一次与账号无关的上游故障。同一个账号连续出现 [`UPSTREAM_FAULT_STREAK_COOLDOWN`] 次
    /// （中间没有一次成功）时返回 true：问题多半出在这个账号上，调用方按原规则冷却它，
    /// 否则优先级调度会让每个请求都先在它身上失败一次再换号。
    ///
    /// 故障只有集中在少数账号上才计入连续次数：从这个账号上次故障以来，其他可用账号里
    /// 出过上游故障的不到一半。上游整体出错时（全挂或成片 5xx）各账号都会连着失败，这说明
    /// 不了是哪个账号的问题，按账号冷却只会把整个池冷掉，故障重新从 1 计。
    pub fn note_upstream_fault(&self, id: u64) -> bool {
        let mut entries = self.entries.lock();
        // "Other usable" counts only credentials that took traffic recently. With priority
        // tiers, or at low traffic, most of the pool is never tried while the upstream is down;
        // counting them made a pool-wide outage look concentrated on the few tried accounts,
        // which were then cooled down one tier after another.
        // Without any recent selection on record (no traffic data yet) every enabled credential
        // counts, as before.
        let now = Instant::now();
        let recently_selected = |entry: &CredentialEntry| {
            entry.selection_events.back().is_some_and(|selected_at| {
                now.saturating_duration_since(*selected_at) <= UPSTREAM_FAULT_ACTIVE_WINDOW
            })
        };
        let others = || {
            entries
                .iter()
                .filter(|entry| entry.id != id && !entry.disabled)
        };
        let active_others = others().filter(|entry| recently_selected(entry)).count();
        let other_usable = if active_others > 0 {
            active_others
        } else {
            others().count()
        };
        let Some(entry) = entries.iter_mut().find(|entry| entry.id == id) else {
            return false;
        };
        let (seq, others_since) = self
            .upstream_fault_log
            .lock()
            .record(id, entry.upstream_fault_seq);
        entry.upstream_fault_seq = seq;
        let concentrated =
            other_usable == 0 || others_since.is_some_and(|others| others * 2 < other_usable);
        entry.upstream_fault_streak = if entry.upstream_fault_streak > 0 && concentrated {
            entry.upstream_fault_streak.saturating_add(1)
        } else {
            1
        };
        entry.last_upstream_fault_concentrated = concentrated;
        entry.upstream_fault_streak >= UPSTREAM_FAULT_STREAK_COOLDOWN
    }

    /// Whether the last upstream fault recorded for `id` by [`Self::note_upstream_fault`] was
    /// concentrated on few accounts (as opposed to hitting most active accounts at once).
    pub fn last_upstream_fault_was_concentrated(&self, id: u64) -> bool {
        self.entries
            .lock()
            .iter()
            .find(|entry| entry.id == id)
            .is_some_and(|entry| entry.last_upstream_fault_concentrated)
    }

    /// 上游故障（5xx、异常/错误事件、解码/读取/发送失败）是否冷却账号，默认否。
    pub fn upstream_failure_cooldown_enabled(&self) -> bool {
        self.config
            .read()
            .credential_upstream_failure_cooldown_enabled
    }

    /// 会话粘住账号是否生效（账号防封总开关 + 会话粘性开关同时为 true）。
    pub fn account_protection_sticky_enabled(&self) -> bool {
        let config = self.config.read();
        config.account_protection_enabled && config.account_protection_session_sticky_enabled
    }

    /// 记一次「值得怀疑账号、但不值得冷却」的失败（空轮次、流截断等）。
    ///
    /// 只是在本进程里给该账号当前模型加一点劣化分，不冷却、不写 Redis、不写 PgSQL：
    /// 调度热路径上不能因为记账多一次存储往返（59137 曾因调度侧 Redis 操作超过 250ms
    /// 触发熔断，把整个队列卡住）。
    pub fn record_degrade_failure(&self, id: u64, model: Option<&str>, weight: f64) {
        if weight.is_nan() || weight <= 0.0 {
            return;
        }
        let (enabled, threshold, half_life_ms) = {
            let config = self.config.read();
            (
                config.credential_degrade_enabled,
                config.credential_degrade_suspend_score,
                (config.credential_degrade_half_life_secs.max(1) as f64) * 1000.0,
            )
        };
        if !enabled {
            return;
        }
        let now_ms = Utc::now().timestamp_millis();
        let mut entries = self.entries.lock();
        let Some(entry) = entries.iter_mut().find(|entry| entry.id == id) else {
            return;
        };
        let before = degrade::effective_score(&entry.degrade_scores, model, now_ms, half_life_ms);
        degrade::add_failure(
            &mut entry.degrade_scores,
            model,
            weight,
            now_ms,
            half_life_ms,
            threshold,
        );
        let after = degrade::effective_score(&entry.degrade_scores, model, now_ms, half_life_ms);
        if threshold > 0.0 && before < threshold && after >= threshold {
            tracing::info!(
                credential_id = id,
                model = model.unwrap_or("(未指定)"),
                degrade_score = after,
                threshold,
                "账号劣化分达到阈值，调度中暂时摘除（成功或衰减后自动恢复）"
            );
        }
    }

    /// 测试用：读取某账号某模型当前的劣化分。
    #[cfg(test)]
    pub(crate) fn degrade_score_for_test(&self, id: u64, model: Option<&str>) -> f64 {
        let half_life_ms =
            (self.config.read().credential_degrade_half_life_secs.max(1) as f64) * 1000.0;
        let now_ms = Utc::now().timestamp_millis();
        self.entries
            .lock()
            .iter()
            .find(|entry| entry.id == id)
            .map_or(0.0, |entry| {
                degrade::effective_score(&entry.degrade_scores, model, now_ms, half_life_ms)
            })
    }

    /// 是否开放免登录的只读号池页面（默认关闭）。
    pub fn public_pool_view_enabled(&self) -> bool {
        self.config.read().public_pool_view_enabled
    }

    /// 只读号池页面对 Free 账号的展示方式。
    pub fn public_pool_free_accounts(&self) -> crate::model::config::PublicPoolFreeAccounts {
        self.config.read().public_pool_free_accounts
    }

    /// Whether any route serves Claude models through a forced model mapping.
    pub fn forced_model_mapping_enabled(&self) -> bool {
        self.config.read().forced_model_mapping.any_route_enabled()
    }

    fn runtime_capacity_change_should_reset_warmup(previous: &Config, current: &Config) -> bool {
        previous.credential_rpm != current.credential_rpm
            || previous.credential_max_concurrent_requests
                != current.credential_max_concurrent_requests
            || previous.dispatch_global_max_concurrent_requests
                != current.dispatch_global_max_concurrent_requests
            || previous.weighted_capacity != current.weighted_capacity
            || previous.load_balancing_mode != current.load_balancing_mode
            || previous.credential_warmup_requests != current.credential_warmup_requests
            || previous.credential_warmup_selection_percent
                != current.credential_warmup_selection_percent
            || previous.credential_warmup_max_selection_percent
                != current.credential_warmup_max_selection_percent
    }

    fn reset_active_warmup_after_runtime_capacity_change(
        &self,
        previous: &Config,
        current: &Config,
        reason: &'static str,
    ) -> usize {
        if current.credential_warmup_requests == 0
            || !Self::runtime_capacity_change_should_reset_warmup(previous, current)
        {
            return 0;
        }
        let warmup_remaining = current.credential_warmup_requests;
        let mut entries = self.entries.lock();
        let mut reset = 0usize;
        for entry in entries.iter_mut().filter(|entry| !entry.disabled) {
            if entry.warmup_remaining != warmup_remaining {
                entry.warmup_remaining = warmup_remaining;
                reset += 1;
            }
        }
        if reset > 0 {
            tracing::info!(
                reason,
                reset,
                warmup_remaining,
                "运行时调度容量配置变化，已重置本进程活跃凭据 warmup"
            );
        }
        reset
    }

    pub(crate) fn auxiliary_concurrency_controller(&self) -> Arc<AuxiliaryConcurrencyController> {
        self.auxiliary_runtime.controller()
    }

    pub(crate) async fn refresh_http_client(
        &self,
        tls_backend: crate::model::config::TlsBackend,
        proxy: Option<&ProxyConfig>,
    ) -> anyhow::Result<Arc<reqwest::Client>> {
        self.auxiliary_runtime
            .refresh_client(tls_backend, proxy)
            .await
    }

    pub(crate) fn auxiliary_concurrency_snapshot(&self) -> AuxiliaryConcurrencySnapshot {
        self.auxiliary_runtime.concurrency_snapshot()
    }

    pub(crate) fn refresh_client_cache_snapshot(&self) -> RefreshClientCacheSnapshot {
        self.auxiliary_runtime.refresh_client_cache_snapshot()
    }

    pub(crate) fn token_refresh_admission_snapshot(&self) -> TokenRefreshAdmissionSnapshot {
        self.auxiliary_runtime.token_refresh_admission_snapshot()
    }

    pub(crate) async fn drain_scheduler_redis_releases(&self, timeout: StdDuration) -> bool {
        for (breaker, stats) in [
            ("capacity", self.scheduler_redis_breaker.stats_snapshot()),
            (
                "snapshot",
                self.scheduler_redis_snapshot_breaker.stats_snapshot(),
            ),
            (
                "affinity",
                self.scheduler_redis_affinity_breaker.stats_snapshot(),
            ),
        ] {
            tracing::info!(
                breaker,
                admitted = stats.admitted,
                local_saturated = stats.local_saturated,
                fail_fast = stats.fail_fast,
                recovery_probes = stats.recovery_probes,
                failures = stats.failures,
                recoveries = stats.recoveries,
                cancelled_probes = stats.cancelled_probes,
                stale_successes = stats.stale_successes,
                stale_failures = stats.stale_failures,
                suppressed = stats.suppressed,
                "Redis scheduler breaker 累计指标"
            );
        }
        match &self.scheduler_redis_release_dispatcher {
            Some(dispatcher) => {
                let drained = dispatcher.drain(timeout).await;
                let snapshot = dispatcher.snapshot();
                tracing::info!(
                    drained,
                    pending = snapshot.pending,
                    capacity_available = snapshot.capacity_available,
                    enqueued = snapshot.enqueued,
                    completed = snapshot.completed,
                    retries = snapshot.retries,
                    worker_starts = snapshot.worker_starts,
                    spawn_failures = snapshot.spawn_failures,
                    saturated = snapshot.saturated,
                    "Redis scheduler release reconciliation 排空阶段已结束"
                );
                drained
            }
            None => true,
        }
    }

    pub fn current_id(&self) -> u64 {
        *self.current_id.lock()
    }

    /// 获取请求热路径使用的账号展示名。
    ///
    /// 这里只读取内存中的凭据基础字段，不触发 PgSQL/Redis 同步。调用方用于 usage
    /// 记录和日志展示，不能因为展示字段读取把 Admin 完整快照放进模型请求热路径。
    pub fn credential_display_label(&self, id: u64) -> Option<String> {
        let entries = self.entries.lock();
        entries
            .iter()
            .find(|entry| entry.id == id)
            .and_then(|entry| {
                entry
                    .credentials
                    .email
                    .as_deref()
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_string)
                    .or_else(|| entry.credentials.kiro_api_key.as_deref().map(mask_api_key))
                    .or_else(|| {
                        entry
                            .credentials
                            .endpoint
                            .as_ref()
                            .map(|endpoint| format!("#{} {}", id, endpoint))
                    })
            })
    }

    pub fn credential_display_labels(&self, ids: &[u64]) -> HashMap<u64, String> {
        if ids.is_empty() {
            return HashMap::new();
        }
        let requested = ids.iter().copied().collect::<HashSet<_>>();
        self.entries
            .lock()
            .iter()
            .filter(|entry| requested.contains(&entry.id))
            .filter_map(|entry| {
                let label = entry
                    .credentials
                    .email
                    .as_deref()
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_string)
                    .or_else(|| entry.credentials.kiro_api_key.as_deref().map(mask_api_key))
                    .or_else(|| {
                        entry
                            .credentials
                            .endpoint
                            .as_ref()
                            .map(|endpoint| format!("#{} {}", entry.id, endpoint))
                    });
                label.map(|label| (entry.id, label))
            })
            .collect()
    }

    /// 获取错误响应热路径使用的 Retry-After 提示。
    ///
    /// 该方法只基于本进程内存中的冷却状态计算，不同步 PgSQL 统计或 Redis 调度运行态。
    /// 调度决策本身仍由 acquire 路径负责；这里仅用于构造下游响应头。
    pub fn cooldown_retry_after_hint_secs(&self, fallback_secs: u64) -> u64 {
        self.cleanup_expired_in_flight_leases_local_first();
        let fallback_secs = fallback_secs.max(1);
        let now = Instant::now();
        let entries = self.entries.lock();
        entries
            .iter()
            .filter(|entry| !entry.disabled)
            .filter_map(|entry| {
                entry_any_cooldown_remaining(entry, now)
                    .map(|duration| duration.as_secs().saturating_add(1))
            })
            .min()
            .unwrap_or(fallback_secs)
            .max(1)
    }

    /// Account name for account-change rows: email, masked key or endpoint, without the `#id`
    /// prefix (the id is shown next to it). Falls back to `#id`.
    pub(crate) fn credential_label_for_audit(&self, id: u64) -> String {
        self.entries
            .lock()
            .iter()
            .find(|entry| entry.id == id)
            .map(Self::credential_account_name)
            .unwrap_or_else(|| format!("#{id}"))
    }

    fn credential_account_name(entry: &CredentialEntry) -> String {
        let label = Self::credential_audit_label(entry);
        let prefix = format!("#{} ", entry.id);
        label
            .strip_prefix(&prefix)
            .map(str::to_string)
            .unwrap_or(label)
    }

    fn credential_audit_label(entry: &CredentialEntry) -> String {
        let prefix = format!("#{}", entry.id);
        let label = entry
            .credentials
            .email
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
            .or_else(|| entry.credentials.kiro_api_key.as_deref().map(mask_api_key))
            .or_else(|| entry.credentials.endpoint.clone());

        match label {
            Some(label) if label.starts_with(&prefix) => label,
            Some(label) => format!("{} {}", prefix, label),
            None => prefix,
        }
    }

    fn record_scheduler_credential_audit(
        &self,
        action: &'static str,
        id: u64,
        reason: DisabledReason,
        trigger: &'static str,
        message: &'static str,
        extra_detail: serde_json::Value,
    ) {
        let Some(store) = self.postgres_store.clone() else {
            return;
        };

        let current_id = *self.current_id.lock();
        let (
            label,
            auth_method,
            endpoint,
            disabled,
            failure_count,
            refresh_failure_count,
            available,
        ) = {
            let entries = self.entries.lock();
            let available = entries.iter().filter(|entry| !entry.disabled).count();
            match entries.iter().find(|entry| entry.id == id) {
                Some(entry) => (
                    Self::credential_audit_label(entry),
                    entry.credentials.auth_method.clone(),
                    entry.credentials.endpoint.clone(),
                    entry.disabled,
                    entry.failure_count,
                    entry.refresh_failure_count,
                    available,
                ),
                None => (format!("#{}", id), None, None, false, 0, 0, available),
            }
        };

        let mut detail = serde_json::json!({
            "credentialId": id,
            "credentialLabel": label,
            "reason": reason.as_str(),
            "reasonLabel": reason.label(),
            "trigger": trigger,
            "message": message,
            "disabled": disabled,
            "failureCount": failure_count,
            "refreshFailureCount": refresh_failure_count,
            "maxFailures": MAX_FAILURES_PER_CREDENTIAL,
            "availableCredentials": available,
            "currentCredentialId": current_id,
            "source": "scheduler",
        });
        if let Some(auth_method) = auth_method {
            detail["authMethod"] = serde_json::Value::String(auth_method);
        }
        if let Some(endpoint) = endpoint {
            detail["endpoint"] = serde_json::Value::String(endpoint);
        }
        merge_json_object(&mut detail, extra_detail);
        // Tag it as an account change so the audit page's account view lists it.
        let event_kind = scheduler_account_event_kind(action, reason);
        let account_name = label
            .strip_prefix(&format!("#{id} "))
            .map(str::to_string)
            .unwrap_or_else(|| label.clone());
        merge_json_object(
            &mut detail,
            serde_json::json!({
                "accountEvent": event_kind.as_str(),
                "accountSource": AccountSource::Local.as_str(),
                "accountLabel": account_name,
            }),
        );

        let object_id = id.to_string();
        spawn_best_effort_storage_task("记录调度审计日志", async move {
            store
                .record_admin_audit_log(
                    "system-scheduler",
                    action,
                    "credential",
                    Some(&object_id),
                    true,
                    None,
                    detail,
                )
                .await
        });
    }

    /// 更新当前运行时配置并写入 PgSQL。
    pub fn update_runtime_config(&self, update: impl FnOnce(&mut Config)) -> anyhow::Result<()> {
        self.try_update_runtime_config(|config| {
            update(config);
            Ok(())
        })
    }

    /// 调用方在写锁外根据旧快照计算了更新，入锁后先确认它仍是当前版本。
    pub(crate) fn try_update_runtime_config_at_version(
        &self,
        expected: Option<i64>,
        update: impl FnOnce(&mut Config) -> anyhow::Result<()>,
    ) -> anyhow::Result<()> {
        self.try_update_runtime_config(|config| {
            if config.runtime_config_db_version != expected {
                return Err(RuntimeConfigConflict.into());
            }
            update(config)
        })
    }

    pub(crate) fn try_update_runtime_config(
        &self,
        update: impl FnOnce(&mut Config) -> anyhow::Result<()>,
    ) -> anyhow::Result<()> {
        let result = {
            let _write = self.runtime_config_write.lock();
            self.try_update_runtime_config_locked(update)
        };
        if let Err(error) = &result {
            self.reload_after_runtime_config_conflict(error);
        }
        result
    }

    fn reload_after_runtime_config_conflict(&self, error: &anyhow::Error) {
        if error.downcast_ref::<RuntimeConfigConflict>().is_none() {
            return;
        }
        if let Err(error) = self.reload_runtime_config_from_postgres() {
            tracing::warn!(%error, "运行配置版本冲突后重新加载最新配置失败");
        }
    }

    fn try_update_runtime_config_locked(
        &self,
        update: impl FnOnce(&mut Config) -> anyhow::Result<()>,
    ) -> anyhow::Result<()> {
        let previous_config = self.runtime_config();
        let mut updated = previous_config.clone();
        update(&mut updated)?;
        updated.set_config_path_for_runtime(None);
        updated
            .request_screening
            .validate()
            .map_err(anyhow::Error::msg)?;
        validate_token_refresh_admission_config(&updated)?;
        let mode = parse_load_balancing_mode(&updated)?;
        updated.screening_change_id = if updated.request_screening
            != previous_config.request_screening
            || updated.reasoning_extraction_guard != previous_config.reasoning_extraction_guard
        {
            Some(uuid::Uuid::new_v4().to_string())
        } else {
            previous_config.screening_change_id.clone()
        };

        let mut saved_version = None;
        if let Some(store) = &self.postgres_store {
            let expected_version = previous_config.runtime_config_db_version;
            let store = store.clone();
            let to_save = updated.clone();
            let result = block_on_credential_pgsql("持久化运行时配置到 PgSQL", async move {
                store
                    .save_runtime_config_if_version(&to_save, expected_version)
                    .await
            })?;
            let Some(version) = result else {
                return Err(anyhow::Error::new(RuntimeConfigConflict));
            };
            updated.runtime_config_db_version = Some(version);
            saved_version = Some(version);
        }

        self.install_runtime_config(updated);
        *self.load_balancing_mode.lock() = mode;
        let config = self.runtime_config_snapshot();
        self.reset_active_warmup_after_runtime_capacity_change(
            &previous_config,
            &config,
            "runtime_config_updated",
        );
        let auxiliary_limit = config.auxiliary_upstream_max_concurrent_requests;
        self.auxiliary_runtime.update_limit(auxiliary_limit);
        self.auxiliary_runtime
            .update_token_refresh_limits(config.token_refresh_max_rpm, config.token_refresh_burst);
        self.update_credential_rpm_from_config();
        self.invalidate_model_capability_cohorts();
        self.notify_dispatch_state_changed();
        self.publish_runtime_config_changed(saved_version, "runtime_config_updated");

        Ok(())
    }

    /// 重载完成后同步其他实例状态，回调不得重新写入配置。
    pub(crate) fn set_runtime_reload_observer(&self, observer: RuntimeReloadObserver) {
        let _ = self.runtime_reload_observer.set(observer);
    }

    /// Redis 通知、定时检查及并发写入冲突统一从 PgSQL 重载。
    pub fn reload_runtime_config_from_postgres(&self) -> anyhow::Result<bool> {
        let _write = self.runtime_config_write.lock();
        let Some(store) = &self.postgres_store else {
            return Ok(false);
        };
        let store = store.clone();
        let Some(mut config) =
            block_on_credential_pgsql("从 PgSQL 重新加载运行时配置", async move {
                store.load_runtime_config().await
            })?
        else {
            return Ok(false);
        };
        config.set_config_path_for_runtime(None);
        validate_token_refresh_admission_config(&config)?;
        let mode = parse_load_balancing_mode(&config)?;
        let previous_config = self.runtime_config();
        self.install_runtime_config(config.clone());
        self.reset_active_warmup_after_runtime_capacity_change(
            &previous_config,
            &config,
            "runtime_config_reloaded",
        );
        self.auxiliary_runtime
            .update_limit(config.auxiliary_upstream_max_concurrent_requests);
        self.auxiliary_runtime
            .update_token_refresh_limits(config.token_refresh_max_rpm, config.token_refresh_burst);
        *self.load_balancing_mode.lock() = mode;
        self.update_credential_rpm_from_config();
        self.invalidate_model_capability_cohorts();
        self.notify_dispatch_state_changed();
        if let Some(observer) = self.runtime_reload_observer.get() {
            observer(&previous_config, &config);
        }
        Ok(true)
    }

    /// 获取凭据总数
    pub fn total_count(&self) -> usize {
        self.entries.lock().len()
    }

    /// 获取可用凭据数量
    pub fn available_count(&self) -> usize {
        self.entries.lock().iter().filter(|e| !e.disabled).count()
    }

    #[cfg(test)]
    pub fn local_pool_route_state(&self, model: Option<&str>) -> LocalPoolRouteState {
        self.local_pool_route_state_fresh(model)
    }

    #[cfg(test)]
    pub fn local_pool_route_state_fresh(&self, model: Option<&str>) -> LocalPoolRouteState {
        self.local_pool_route_state_fresh_for_route(model, None)
    }

    /// Like [`Self::local_pool_route_state_fresh`], counting only credentials whose route rules
    /// allow `route`. When no credential allows it the filter is ignored: that case is handled
    /// by the request route policy (see [`Self::route_rejected_by_all_credentials`]).
    pub fn local_pool_route_state_fresh_for_route(
        &self,
        model: Option<&str>,
        route: Option<&str>,
    ) -> LocalPoolRouteState {
        self.local_pool_route_state_with_slots(model, route, None)
    }

    pub(crate) fn local_pool_route_state_with_slots(
        &self,
        model: Option<&str>,
        route: Option<&str>,
        slots: Option<&crate::kiro::slots::orchestrator::SlotCandidates>,
    ) -> LocalPoolRouteState {
        let mut state = self.compute_local_pool_route_state(model, route, true, slots);
        if state.kind.should_route_external() && self.auto_heal_for_route_state(state.kind) {
            state = self.compute_local_pool_route_state(model, route, true, slots);
        }
        state
    }

    /// Whether every local credential's route rules reject `route`. An empty pool is not
    /// route-blocked; it keeps the existing "no credentials" handling.
    pub fn route_rejected_by_all_credentials(&self, route: &str) -> bool {
        let entries = self.entries.lock();
        !entries.is_empty()
            && entries
                .iter()
                .all(|entry| !entry.credentials.allows_route(route))
    }

    /// Credential ids whose route rules reject `route`; a request on that route must not be
    /// dispatched to them.
    /// Recheck a selected credential immediately before a physical send. This
    /// deliberately ignores capacity/RPM: the request already owns its lease.
    #[cfg(test)]
    pub(crate) fn install_test_selected_dispatch_barrier(
        &self,
    ) -> Arc<TestSelectedDispatchBarrier> {
        let barrier = Arc::new(TestSelectedDispatchBarrier::default());
        *self.selected_dispatch_barrier.lock() = Some(barrier.clone());
        barrier
    }

    #[cfg(test)]
    pub(crate) async fn wait_test_selected_dispatch_barrier(&self) {
        let barrier = self.selected_dispatch_barrier.lock().take();
        if let Some(barrier) = barrier {
            barrier.entered.notify_one();
            barrier.resume.notified().await;
        }
    }

    pub(crate) fn validate_selected_dispatch(
        &self,
        id: u64,
        model: Option<&str>,
        route: Option<&str>,
    ) -> Result<(), LocalSchedulerError> {
        let config = self.runtime_config_snapshot();
        let entries = self.entries.lock();
        let Some(entry) = entries.iter().find(|entry| entry.id == id) else {
            return Err(LocalSchedulerError::new(
                LocalSchedulerErrorKind::AllDisabled,
                "selected credential was removed before dispatch",
            ));
        };
        if entry.disabled || entry.removal_in_progress || entry.account_quota_blocked() {
            return Err(LocalSchedulerError::new(
                LocalSchedulerErrorKind::AllDisabled,
                "selected credential is no longer eligible before dispatch",
            ));
        }
        if !credential_is_usable_for_model(entry, model, &config.subscription_model_lists) {
            return Err(LocalSchedulerError::new(
                LocalSchedulerErrorKind::NoModelCompatible,
                "selected credential model access changed before dispatch",
            ));
        }
        if route.is_some_and(|route| !entry.credentials.allows_route(route)) {
            return Err(LocalSchedulerError::new(
                LocalSchedulerErrorKind::RequestExcludedAll,
                "selected credential route permission changed before dispatch",
            ));
        }
        if !credential_proxy_is_dispatchable(&entry.credentials, &self.proxy_resources.lock()) {
            return Err(LocalSchedulerError::new(
                LocalSchedulerErrorKind::ProxyBlocked,
                "selected credential proxy changed before dispatch",
            ));
        }
        Ok(())
    }

    pub fn credential_ids_rejecting_route(&self, route: &str) -> Vec<u64> {
        self.entries
            .lock()
            .iter()
            .filter(|entry| !entry.credentials.allows_route(route))
            .map(|entry| entry.id)
            .collect()
    }

    /// Returns a local-memory routing snapshot without performing scheduler Redis reads/probes.
    ///
    /// This is intentionally weaker than `local_pool_route_state_fresh`: it is suitable for
    /// request-entry fail-fast guards that must avoid adding Redis work on an already degraded hot
    /// path. It still preserves the existing TooManyFailures auto-heal behavior so entry-level
    /// fast-fail does not strand a self-healable local pool. The authoritative scheduler state is
    /// still refreshed by normal dispatch/preflight paths before a local upstream call is made.
    #[cfg(test)]
    pub fn local_pool_route_state_cached(&self, model: Option<&str>) -> LocalPoolRouteState {
        self.local_pool_route_state_cached_for_route(model, None)
    }

    pub fn local_pool_route_state_cached_for_route(
        &self,
        model: Option<&str>,
        route: Option<&str>,
    ) -> LocalPoolRouteState {
        let mut state = self.compute_local_pool_route_state(model, route, false, None);
        if state.kind.should_route_external() && self.auto_heal_for_route_state(state.kind) {
            state = self.compute_local_pool_route_state(model, route, false, None);
        }
        state
    }

    #[cfg(test)]
    pub fn selection_failure_summary(
        &self,
        request_id: impl Into<String>,
        route: impl Into<String>,
        model: Option<&str>,
        error_message: &str,
    ) -> SelectionFailureSummary {
        self.selection_failure_summary_for_route(
            request_id,
            route,
            model,
            &anyhow::anyhow!("{}", error_message),
            None,
        )
    }

    pub fn selection_failure_summary_for_route(
        &self,
        request_id: impl Into<String>,
        route: impl Into<String>,
        model: Option<&str>,
        error: &anyhow::Error,
        endpoint: Option<&str>,
    ) -> SelectionFailureSummary {
        let state = self.compute_local_pool_route_state(model, endpoint, true, None);
        let refresh_failed_ids = error
            .downcast_ref::<LocalSchedulerError>()
            .map(|e| e.refresh_failed_ids.as_slice())
            .unwrap_or_default();
        let (stage, primary_reason) = if refresh_failed_ids.is_empty() {
            Self::selection_failure_stage_and_reason(&state, &error.to_string())
        } else {
            (
                SelectionFailureStage::UpstreamPreflight,
                AccountRejectReason::RefreshFailed,
            )
        };
        let config = self.runtime_config_snapshot();
        let sample_limit = if config.selection_failure_record_enabled {
            config.selection_failure_sample_limit
        } else {
            0
        };
        let (reason_counts, sampled_accounts, rejected_account_count, waitable_account_count) =
            self.selection_failure_account_breakdown(
                model,
                sample_limit,
                endpoint,
                refresh_failed_ids,
            );
        let retry_after_ms = state.retry_after_secs.map(|secs| secs.saturating_mul(1000));

        SelectionFailureSummary {
            request_id: request_id.into(),
            route: route.into(),
            model: model.unwrap_or("").to_string(),
            stage,
            primary_reason,
            rejected_account_count,
            waitable_account_count,
            retry_after_ms,
            reason_counts,
            sampled_accounts,
            dispatch_wait_ms: None,
            queue_depth: state.queued_requests,
            global_in_flight: state.global_in_flight_requests,
        }
    }

    fn selection_failure_stage_and_reason(
        state: &LocalPoolRouteState,
        error_message: &str,
    ) -> (SelectionFailureStage, AccountRejectReason) {
        if error_message.contains("Redis 调度协调状态不可用") {
            return (
                SelectionFailureStage::DispatchQueue,
                AccountRejectReason::Unknown,
            );
        }
        if error_message.contains("本地账号池风险保护") {
            return (
                SelectionFailureStage::UpstreamPreflight,
                AccountRejectReason::RiskCircuitOpen,
            );
        }
        if error_message.contains("等待队列已满") {
            return (
                SelectionFailureStage::DispatchQueue,
                AccountRejectReason::GlobalConcurrencyFull,
            );
        }
        if error_message.contains("凭据 RPM 限制") {
            return (
                SelectionFailureStage::RpmLimit,
                AccountRejectReason::RpmLimited,
            );
        }
        if error_message.contains("排队等待超时") {
            return (
                SelectionFailureStage::DispatchWait,
                if state.global_max_concurrent_requests > 0
                    && state.global_in_flight_requests >= state.global_max_concurrent_requests
                {
                    AccountRejectReason::GlobalConcurrencyFull
                } else {
                    AccountRejectReason::AccountConcurrencyFull
                },
            );
        }
        if error_message.contains("临时排除") {
            return (
                SelectionFailureStage::StickyBinding,
                AccountRejectReason::StickyTargetUnavailable,
            );
        }

        match state.kind {
            LocalPoolRouteStateKind::NoCredentials => (
                SelectionFailureStage::AccountEligibility,
                AccountRejectReason::NoAccounts,
            ),
            LocalPoolRouteStateKind::AllDisabled => (
                SelectionFailureStage::AccountEligibility,
                AccountRejectReason::Disabled,
            ),
            LocalPoolRouteStateKind::NoModelCompatible => (
                SelectionFailureStage::ModelEligibility,
                AccountRejectReason::ModelNotSupported,
            ),
            LocalPoolRouteStateKind::ProxyBlocked => (
                SelectionFailureStage::RouteValidation,
                AccountRejectReason::ProxyUnavailable,
            ),
            LocalPoolRouteStateKind::AllCoolingDown => {
                if state.rate_limit_blocked >= state.cooldown_blocked {
                    (
                        SelectionFailureStage::RpmLimit,
                        AccountRejectReason::RpmLimited,
                    )
                } else {
                    (
                        SelectionFailureStage::Cooldown,
                        AccountRejectReason::CooldownActive,
                    )
                }
            }
            LocalPoolRouteStateKind::CapacityFull => {
                if state.global_max_concurrent_requests > 0
                    && state.global_in_flight_requests >= state.global_max_concurrent_requests
                {
                    (
                        SelectionFailureStage::GlobalConcurrency,
                        AccountRejectReason::GlobalConcurrencyFull,
                    )
                } else {
                    (
                        SelectionFailureStage::AccountConcurrency,
                        AccountRejectReason::AccountConcurrencyFull,
                    )
                }
            }
            LocalPoolRouteStateKind::SchedulerRedisDegraded => (
                SelectionFailureStage::DispatchQueue,
                AccountRejectReason::Unknown,
            ),
            LocalPoolRouteStateKind::RiskCircuitOpen => (
                SelectionFailureStage::UpstreamPreflight,
                AccountRejectReason::RiskCircuitOpen,
            ),
            LocalPoolRouteStateKind::Ready => (
                SelectionFailureStage::AccountEligibility,
                AccountRejectReason::Unknown,
            ),
        }
    }

    fn selection_failure_account_breakdown(
        &self,
        model: Option<&str>,
        sample_limit: usize,
        endpoint: Option<&str>,
        refresh_failed_ids: &[u64],
    ) -> (
        BTreeMap<AccountRejectReason, usize>,
        Vec<RejectedAccountSample>,
        usize,
        usize,
    ) {
        let entries = self.entries.lock();
        let proxy_resources = self.proxy_resources.lock();
        let config = self.runtime_config_snapshot();
        let now = Instant::now();
        let global_in_flight = entries
            .iter()
            .map(|entry| entry.in_flight_requests)
            .sum::<u32>();
        let global_has_capacity = global_has_concurrency_capacity(
            global_in_flight,
            config.dispatch_global_max_concurrent_requests,
            1,
        );
        let global_rpm = config.credential_rpm.unwrap_or(0);
        let risk_circuit_open = self
            .local_pool_risk_circuit_snapshot_from_config(now, &config)
            .open;
        let mut reason_counts: BTreeMap<AccountRejectReason, usize> = BTreeMap::new();
        let mut sampled_accounts = Vec::new();
        // Disabled credentials sort first by id and used to fill the whole sample, hiding the
        // accounts that actually blocked the request. They only fill what is left.
        let mut sampled_disabled = Vec::new();
        let mut rejected_account_count = 0usize;
        let mut waitable_account_count = 0usize;

        for entry in entries.iter() {
            if endpoint.is_some_and(|route| !entry.credentials.allows_route(route)) {
                continue;
            }
            let (reason, cooldown_remaining) = if refresh_failed_ids.contains(&entry.id) {
                (
                    AccountRejectReason::RefreshFailed,
                    entry_cooldown_remaining(entry, model, now),
                )
            } else if entry.disabled {
                (AccountRejectReason::Disabled, None)
            } else if !entry
                .credentials
                .supports_model_with_tier_lists(&[model], &config.subscription_model_lists)
            {
                (AccountRejectReason::ModelNotSupported, None)
            } else if !credential_proxy_is_dispatchable(&entry.credentials, &proxy_resources) {
                (AccountRejectReason::ProxyUnavailable, None)
            } else if risk_circuit_open {
                (AccountRejectReason::RiskCircuitOpen, None)
            } else if let Some(remaining) = entry_refresh_block_remaining(entry, now) {
                (AccountRejectReason::RefreshFailed, Some(remaining))
            } else if let Some(remaining) = entry_cooldown_remaining(entry, model, now) {
                (AccountRejectReason::CooldownActive, Some(remaining))
            } else if entry_rate_limit_remaining(
                entry,
                global_rpm,
                now,
                config.scheduling_jitter.band(),
            )
            .is_some()
            {
                waitable_account_count = waitable_account_count.saturating_add(1);
                (AccountRejectReason::RpmLimited, None)
            } else if !global_has_capacity {
                waitable_account_count = waitable_account_count.saturating_add(1);
                (AccountRejectReason::GlobalConcurrencyFull, None)
            } else if !entry_has_concurrency_capacity(
                entry,
                config.credential_max_concurrent_requests,
                1,
                config.scheduling_jitter.band(),
            ) {
                waitable_account_count = waitable_account_count.saturating_add(1);
                (AccountRejectReason::AccountConcurrencyFull, None)
            } else {
                continue;
            };

            rejected_account_count = rejected_account_count.saturating_add(1);
            *reason_counts.entry(reason).or_insert(0) += 1;

            let bucket = if reason == AccountRejectReason::Disabled {
                &mut sampled_disabled
            } else {
                &mut sampled_accounts
            };
            if bucket.len() < sample_limit {
                bucket.push(RejectedAccountSample {
                    account_id: entry.id,
                    account_label: entry
                        .credentials
                        .email
                        .as_deref()
                        .map(str::trim)
                        .filter(|value| !value.is_empty())
                        .map(str::to_string)
                        .or_else(|| entry.credentials.kiro_api_key.as_deref().map(mask_api_key))
                        .or_else(|| {
                            entry
                                .credentials
                                .endpoint
                                .as_ref()
                                .map(|endpoint| format!("#{} {}", entry.id, endpoint))
                        }),
                    reason,
                    rpm_limit: Some(effective_rpm(
                        entry,
                        global_rpm,
                        config.scheduling_jitter.band(),
                    )),
                    in_flight: Some(entry.in_flight_requests),
                    max_concurrent: Some(effective_max_concurrent_requests(
                        entry,
                        config.credential_max_concurrent_requests,
                        config.scheduling_jitter.band(),
                    )),
                    cooldown_remaining_ms: cooldown_remaining
                        .map(|duration| duration.as_millis().min(u64::MAX as u128) as u64),
                });
            }
        }

        let room = sample_limit.saturating_sub(sampled_accounts.len());
        sampled_accounts.extend(sampled_disabled.into_iter().take(room));
        (
            reason_counts,
            sampled_accounts,
            rejected_account_count,
            waitable_account_count,
        )
    }

    fn local_pool_risk_circuit_snapshot_from_config(
        &self,
        now: Instant,
        config: &Config,
    ) -> LocalPoolRiskCircuitSnapshot {
        if !config.external_pools.local_pool_circuit_enabled {
            return LocalPoolRiskCircuitSnapshot::default();
        }
        let mut circuit = self.local_pool_risk_circuit.lock();
        Self::prune_local_pool_risk_circuit(&mut circuit, now, config);
        Self::local_pool_risk_circuit_snapshot_locked(&circuit, now)
    }

    fn local_pool_risk_circuit_snapshot(&self, now: Instant) -> LocalPoolRiskCircuitSnapshot {
        let config = self.runtime_config_snapshot();
        self.local_pool_risk_circuit_snapshot_from_config(now, &config)
    }

    fn prune_local_pool_risk_circuit(
        circuit: &mut LocalPoolRiskCircuit,
        now: Instant,
        config: &Config,
    ) {
        let window =
            StdDuration::from_secs(config.external_pools.local_pool_circuit_window_secs.max(1));
        circuit
            .failures
            .retain(|_, at| now.saturating_duration_since(*at) <= window);
        let open_for =
            StdDuration::from_secs(config.external_pools.local_pool_circuit_open_secs.max(1));
        if let Some(until) = circuit.open_until.filter(|until| *until <= now) {
            // Open period over: let a few probes through instead of closing outright.
            circuit.open_until = None;
            circuit.half_open = Some((
                config
                    .external_pools
                    .local_pool_circuit_half_open_probes
                    .max(1),
                until.checked_add(open_for).unwrap_or(until),
            ));
        }
        if circuit.half_open.is_some_and(|(_, until)| until <= now) {
            circuit.half_open = None;
            circuit.reason = None;
            tracing::info!("本地账号池风险保护半开期结束且未再被风控，已关闭");
        }
    }

    /// Open while the open period runs, and during half-open once every probe has been
    /// handed out.
    fn local_pool_risk_circuit_snapshot_locked(
        circuit: &LocalPoolRiskCircuit,
        now: Instant,
    ) -> LocalPoolRiskCircuitSnapshot {
        let blocked_until = circuit.open_until.filter(|until| *until > now).or_else(|| {
            circuit
                .half_open
                .filter(|(left, until)| *left == 0 && *until > now)
                .map(|(_, until)| until)
        });
        LocalPoolRiskCircuitSnapshot {
            open: blocked_until.is_some(),
            retry_after: blocked_until.map(|until| until.saturating_duration_since(now)),
        }
    }

    /// Admits one half-open probe, or returns how long to wait when the circuit is open or the
    /// half-open probes are used up.
    fn admit_local_pool_risk_circuit_request(&self, now: Instant) -> Option<StdDuration> {
        let config = self.runtime_config_snapshot();
        if !config.external_pools.local_pool_circuit_enabled {
            return None;
        }
        let mut circuit = self.local_pool_risk_circuit.lock();
        Self::prune_local_pool_risk_circuit(&mut circuit, now, &config);
        if let Some(retry_after) =
            Self::local_pool_risk_circuit_snapshot_locked(&circuit, now).retry_after
        {
            return Some(retry_after);
        }
        if let Some((left, _)) = circuit.half_open.as_mut() {
            *left = left.saturating_sub(1);
        }
        None
    }

    /// A successful local call closes a half-open circuit.
    fn record_local_pool_risk_circuit_success(&self) {
        let mut circuit = self.local_pool_risk_circuit.lock();
        if circuit.half_open.take().is_some() {
            circuit.reason = None;
            tracing::info!("本地账号池风险保护半开探测成功，已关闭");
        }
    }

    /// Counts one risk-controlled credential towards the pool circuit.
    ///
    /// `ever_succeeded` must be false for credentials that never served a successful request
    /// (fresh imports, warmup): their risk control says nothing about the rest of the pool.
    /// `dispatchable_now` is the number of credentials that can still take requests, used for
    /// the ratio threshold.
    fn record_local_pool_risk_circuit_failure(
        &self,
        credential_id: u64,
        reason: CredentialRiskControlReason,
        ever_succeeded: bool,
        dispatchable_now: usize,
    ) -> LocalPoolRiskCircuitSnapshot {
        let config = self.runtime_config_snapshot();
        // An operator policy quarantine is not an upstream account suspension
        // and must not amplify a conversation refusal into a pool-wide circuit.
        if matches!(
            reason,
            CredentialRiskControlReason::SelectedModelRefusal
                | CredentialRiskControlReason::ModelAccessRestricted
        ) {
            return self.local_pool_risk_circuit_snapshot(Instant::now());
        }
        if !config.external_pools.local_pool_circuit_enabled {
            return LocalPoolRiskCircuitSnapshot::default();
        }
        let now = Instant::now();
        let mut circuit = self.local_pool_risk_circuit.lock();
        Self::prune_local_pool_risk_circuit(&mut circuit, now, &config);
        if !ever_succeeded {
            tracing::warn!(
                credential_id,
                risk_reason = reason.event_reason(),
                "从未成功过的账号被风控，只禁用该账号，不计入本地账号池风险保护"
            );
            return Self::local_pool_risk_circuit_snapshot_locked(&circuit, now);
        }
        circuit.failures.insert(credential_id, now);

        let open_for =
            StdDuration::from_secs(config.external_pools.local_pool_circuit_open_secs.max(1));
        let required_distinct = config
            .external_pools
            .local_pool_circuit_require_distinct_credentials
            .max(config.external_pools.local_pool_circuit_open_after_failures)
            .max(1) as usize;
        let min_ratio_percent = config
            .external_pools
            .local_pool_circuit_min_ratio_percent
            .min(100) as usize;
        let distinct_credentials = circuit.failures.len();
        let pool = distinct_credentials + dispatchable_now;
        let ratio_reached =
            min_ratio_percent == 0 || distinct_credentials * 100 >= pool * min_ratio_percent;
        let half_open = circuit.half_open.is_some();
        let already_open = circuit.open_until.is_some_and(|until| until > now);

        if !already_open
            && (half_open || (distinct_credentials >= required_distinct && ratio_reached))
        {
            let open_until = now.checked_add(open_for).unwrap_or(now);
            circuit.open_until = Some(open_until);
            circuit.reason = Some(reason);
            circuit.half_open = None;
            // Start the next window from zero so the circuit cannot re-open on a single late
            // event right after the open period.
            circuit.failures.clear();
            tracing::error!(
                credential_id,
                risk_reason = reason.event_reason(),
                distinct_credentials,
                dispatchable_now,
                half_open_probe_failed = half_open,
                open_secs = open_for.as_secs(),
                "本地账号池风控熔断已打开，暂停继续探测剩余本地账号"
            );
        }
        Self::local_pool_risk_circuit_snapshot_locked(&circuit, now)
    }

    fn compute_local_pool_route_state(
        &self,
        model: Option<&str>,
        route: Option<&str>,
        refresh_scheduler_state: bool,
        slots: Option<&crate::kiro::slots::orchestrator::SlotCandidates>,
    ) -> LocalPoolRouteState {
        let config = self.runtime_config_snapshot();
        let now = Instant::now();
        let risk_circuit = self.local_pool_risk_circuit_snapshot_from_config(now, &config);
        let scheduler_refresh_result = if refresh_scheduler_state && !risk_circuit.open {
            self.refresh_scheduler_state_from_redis()
        } else {
            Ok(())
        };
        if let Err(err) = scheduler_refresh_result {
            tracing::warn!("本地池路由预检同步 Redis 调度状态失败: {}", err);
        }
        if refresh_scheduler_state {
            self.cleanup_expired_in_flight_leases_local_first();
        } else if let Some(max_age) = self.in_flight_lease_max_age() {
            self.cleanup_expired_local_in_flight_leases_throttled(max_age, Instant::now());
        }

        // 恢复探测是同步 Redis ping（最长 SCHEDULER_REDIS_HOT_OP_TIMEOUT），必须在拿 entries /
        // proxy_resources 锁之前执行，否则探测期间所有线程上的调度读写都会阻塞在这两把锁上。
        if refresh_scheduler_state && !risk_circuit.open {
            self.probe_scheduler_redis_capacity_recovery_if_due();
        }
        let entries = self.entries.lock();
        let proxy_resources = self.proxy_resources.lock();
        // Only credentials that accept this request route can serve it. The global in-flight
        // count below still covers every credential because the global limit is shared.
        let route = route.filter(|route| {
            entries
                .iter()
                .any(|entry| entry.credentials.allows_route(route))
        });
        let scoped: Vec<&CredentialEntry> = entries
            .iter()
            .filter(|entry| route.is_none_or(|route| entry.credentials.allows_route(route)))
            .filter(|entry| slots.is_none_or(|slots| !slots.blocked.contains(&entry.id)))
            .collect();
        let total = scoped.len();
        let available = scoped.iter().filter(|entry| !entry.disabled).count();
        let max_concurrent_requests = config.credential_max_concurrent_requests;
        let global_rpm = config.credential_rpm.unwrap_or(0);
        let global_in_flight_requests = entries
            .iter()
            .map(|entry| entry.in_flight_requests)
            .sum::<u32>();
        let global_has_capacity = global_has_concurrency_capacity(
            global_in_flight_requests,
            config.dispatch_global_max_concurrent_requests,
            1,
        );
        let scheduler_redis_retry_after_secs = self.scheduler_redis_degraded_retry_after_secs();
        let mut model_usable = 0usize;
        let mut usable = 0usize;
        let mut proxy_blocked = 0usize;
        let mut dispatchable = 0usize;
        let mut cooldown_blocked = 0usize;
        let mut rate_limit_blocked = 0usize;
        let mut concurrency_blocked = 0usize;
        let mut wait_for: Option<StdDuration> = None;
        let mut effective_concurrency_range: Option<(u32, u32)> = None;

        for entry in scoped.iter().copied() {
            if !credential_is_usable_for_model(entry, model, &config.subscription_model_lists) {
                continue;
            }
            model_usable += 1;

            if !credential_proxy_is_dispatchable(&entry.credentials, &proxy_resources) {
                proxy_blocked += 1;
                continue;
            }

            usable += 1;
            let effective_concurrency = effective_max_concurrent_requests(
                entry,
                max_concurrent_requests,
                config.scheduling_jitter.band(),
            );
            effective_concurrency_range = Some(match effective_concurrency_range {
                Some((min, max)) => (
                    min.min(effective_concurrency),
                    max.max(effective_concurrency),
                ),
                None => (effective_concurrency, effective_concurrency),
            });

            let cooldown_remaining = entry_cooldown_remaining(entry, model, now);
            let rate_limit_remaining =
                entry_rate_limit_remaining(entry, global_rpm, now, config.scheduling_jitter.band());

            if let Some(remaining) = cooldown_remaining {
                cooldown_blocked += 1;
                let blocking_wait = rate_limit_remaining
                    .map(|rate_limit| remaining.max(rate_limit))
                    .unwrap_or(remaining);
                wait_for =
                    Some(wait_for.map_or(blocking_wait, |current| current.min(blocking_wait)));
                continue;
            }
            if let Some(remaining) = rate_limit_remaining {
                rate_limit_blocked += 1;
                wait_for = Some(wait_for.map_or(remaining, |current| current.min(remaining)));
                continue;
            }

            if !global_has_capacity
                || slots.is_some_and(|s| s.busy.contains(&entry.id))
                || !entry_has_concurrency_capacity(
                    entry,
                    max_concurrent_requests,
                    1,
                    config.scheduling_jitter.band(),
                )
            {
                concurrency_blocked += 1;
                continue;
            }

            dispatchable += 1;
        }
        if risk_circuit.open {
            dispatchable = 0;
        }

        let dispatch_candidate_count = usable;
        let retry_after_secs = wait_for
            .map(|duration| duration.as_secs().saturating_add(1))
            .or_else(|| {
                risk_circuit
                    .retry_after
                    .map(|duration| duration.as_secs().saturating_add(1).max(1))
            })
            .or(scheduler_redis_retry_after_secs)
            .filter(|value| *value > 0);
        let effective_credential_max_concurrent_requests =
            format_effective_concurrency_range(effective_concurrency_range);

        let kind = if total == 0 {
            LocalPoolRouteStateKind::NoCredentials
        } else if available == 0 {
            LocalPoolRouteStateKind::AllDisabled
        } else if risk_circuit.open {
            LocalPoolRouteStateKind::RiskCircuitOpen
        } else if model.is_some() && model_usable == 0 {
            LocalPoolRouteStateKind::NoModelCompatible
        } else if model_usable > 0 && usable == 0 && proxy_blocked >= model_usable {
            LocalPoolRouteStateKind::ProxyBlocked
        } else if scheduler_redis_retry_after_secs.is_some() {
            LocalPoolRouteStateKind::SchedulerRedisDegraded
        } else if dispatchable > 0 {
            LocalPoolRouteStateKind::Ready
        } else if dispatch_candidate_count > 0
            && cooldown_blocked.saturating_add(rate_limit_blocked) >= dispatch_candidate_count
        {
            LocalPoolRouteStateKind::AllCoolingDown
        } else {
            LocalPoolRouteStateKind::CapacityFull
        };

        LocalPoolRouteState {
            kind,
            total,
            available,
            model_usable,
            usable,
            dispatchable,
            proxy_blocked,
            cooldown_blocked,
            rate_limit_blocked,
            concurrency_blocked,
            global_in_flight_requests,
            global_max_concurrent_requests: config.dispatch_global_max_concurrent_requests,
            global_credential_max_concurrent_requests: max_concurrent_requests,
            effective_credential_max_concurrent_requests,
            queued_requests: self.queued_requests.load(Ordering::Relaxed),
            max_queued_requests: config.dispatch_max_queued_requests,
            retry_after_secs,
        }
    }

    #[cfg(test)]
    fn auto_heal_too_many_failures_if_applicable(&self) -> bool {
        matches!(self.auto_heal_sync(), SyncAutoHealOutcome::Healed)
    }

    /// 路由预检/入口快速失败使用的自愈：返回 true 表示调用方应重新计算路由状态。
    ///
    /// 已有自愈在进行时不再重复写 PgSQL。只有本地池确实全部不可用（AllDisabled）时才等它
    /// 完成后按最新状态重算，否则并发请求会在自愈窗口内看到 AllDisabled 而被快速失败或转外部池
    /// （实测 40 并发时 39 个直接 503）。池子只是满了（CapacityFull、冷却、RPM）时不等：
    /// 那时有账号在工作，自愈与否不改变本次判断，而等待会在 tokio worker 上 `block_in_place`
    /// 最长 30 秒，过载时每个请求的预检都会这样等，把运行时拖垮。
    fn auto_heal_for_route_state(&self, kind: LocalPoolRouteStateKind) -> bool {
        match self.auto_heal_sync() {
            SyncAutoHealOutcome::Healed => true,
            SyncAutoHealOutcome::NothingHealed => false,
            SyncAutoHealOutcome::InProgressElsewhere
                if kind == LocalPoolRouteStateKind::AllDisabled =>
            {
                self.wait_for_concurrent_auto_heal()
            }
            SyncAutoHealOutcome::InProgressElsewhere => false,
        }
    }

    /// 等待其他调用方正在执行的自愈结束；返回是否等到了结束。
    ///
    /// 多线程运行时内用 `block_in_place` 等待，当前 worker 上的其他任务会迁移到别的线程继续；
    /// current_thread 运行时不能阻塞（持锁的异步自愈可能就在同一线程上），直接按当前状态返回。
    fn wait_for_concurrent_auto_heal(&self) -> bool {
        let wait = || {
            let deadline = Instant::now() + AUTO_HEAL_CONCURRENT_WAIT_MAX;
            loop {
                if self.auto_heal_gate.try_lock().is_ok() {
                    return true;
                }
                if Instant::now() >= deadline {
                    tracing::warn!(
                        max_wait_ms = AUTO_HEAL_CONCURRENT_WAIT_MAX.as_millis() as u64,
                        "等待并发中的连续失败自愈超时，按当前路由状态继续"
                    );
                    return false;
                }
                std::thread::sleep(AUTO_HEAL_CONCURRENT_WAIT_POLL);
            }
        };
        match tokio::runtime::Handle::try_current() {
            Ok(handle) if handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
                tokio::task::block_in_place(wait)
            }
            Ok(_) => false,
            Err(_) => wait(),
        }
    }

    fn auto_heal_sync(&self) -> SyncAutoHealOutcome {
        if !self.has_auto_heal_candidates() {
            return SyncAutoHealOutcome::NothingHealed;
        }
        // 同步路径（入口快速失败、路由预检）与 acquire 共用同一个 single-flight，同步调用只 try_lock。
        // 实测账号池全灭时 40 个并发请求在旧实现下各自串行执行一遍自愈。
        let Ok(_single_flight) = self.auto_heal_gate.try_lock() else {
            return SyncAutoHealOutcome::InProgressElsewhere;
        };
        let Some(candidate_ids) = self.auto_heal_candidate_ids() else {
            return SyncAutoHealOutcome::NothingHealed;
        };
        let mut healed_ids = Vec::new();
        for id in candidate_ids {
            let persisted_state = if let Some(store) = &self.postgres_store {
                #[cfg(test)]
                self.auto_heal_pgsql_attempts
                    .fetch_add(1, Ordering::Relaxed);
                let store = store.clone();
                match block_on_credential_pgsql("原子恢复 PgSQL 连续失败禁用凭据", async move {
                    store.heal_credential_api_failures(id).await
                }) {
                    Ok(Some(state)) => Some(state),
                    Ok(None) => continue,
                    Err(err) => {
                        tracing::warn!(credential_id = id, "{}", err);
                        continue;
                    }
                }
            } else {
                None
            };
            if self.apply_auto_heal_result(id, persisted_state.as_ref()) {
                healed_ids.push(id);
            }
        }
        if self.finish_auto_heal(healed_ids) {
            SyncAutoHealOutcome::Healed
        } else {
            SyncAutoHealOutcome::NothingHealed
        }
    }

    /// 请求调度路径使用的自愈：PgSQL 写入直接 await，不经过同步存储桥，
    /// 调用方必须在不持有任何调度锁的情况下调用。
    async fn auto_heal_too_many_failures_if_applicable_async(&self) -> bool {
        if !self.has_auto_heal_candidates() {
            return false;
        }
        let _single_flight = self.auto_heal_gate.lock().await;
        // 等锁期间其他请求可能已经完成自愈；候选在锁内重新收集，已恢复的凭据不会再写 PgSQL。
        // 返回 false 时调用方会重新选择，届时能看到前一个请求自愈出来的凭据。
        let Some(candidate_ids) = self.auto_heal_candidate_ids() else {
            return false;
        };
        let mut healed_ids = Vec::new();
        for id in candidate_ids {
            let persisted_state = if let Some(store) = &self.postgres_store {
                #[cfg(test)]
                self.auto_heal_pgsql_attempts
                    .fetch_add(1, Ordering::Relaxed);
                let store = store.clone();
                let operation = "原子恢复 PgSQL 连续失败禁用凭据";
                let started_at = Instant::now();
                let result = credential_pgsql_sync_with_timeout(
                    operation,
                    CREDENTIAL_PGSQL_SYNC_TIMEOUT,
                    async move { store.heal_credential_api_failures(id).await },
                )
                .await
                .map_err(|err| anyhow::anyhow!("{}失败: {}", operation, err));
                let elapsed = started_at.elapsed();
                if elapsed >= StdDuration::from_millis(100) {
                    // 与同步存储桥的慢操作告警保持一致，便于对照排查。
                    tracing::warn!(
                        operation,
                        credential_id = id,
                        elapsed_ms = elapsed.as_millis() as u64,
                        "异步存储操作耗时较长"
                    );
                }
                match result {
                    Ok(Some(state)) => Some(state),
                    Ok(None) => continue,
                    Err(err) => {
                        tracing::warn!(credential_id = id, "{}", err);
                        continue;
                    }
                }
            } else {
                None
            };
            if self.apply_auto_heal_result(id, persisted_state.as_ref()) {
                healed_ids.push(id);
            }
        }
        self.finish_auto_heal(healed_ids)
    }

    fn auto_heal_limits(&self) -> AutoHealLimits {
        let config = self.config.read();
        AutoHealLimits {
            min_interval: StdDuration::from_secs(config.credential_auto_heal_min_interval_secs),
            max_consecutive_rounds: config.credential_auto_heal_max_consecutive_rounds,
        }
    }

    /// 能否对这个账号自愈：必须是连续失败禁用，距上次自愈够久，且连续轮数没到上限。
    fn is_auto_heal_candidate(
        entry: &CredentialEntry,
        limits: AutoHealLimits,
        now: Instant,
    ) -> bool {
        entry.disabled
            && entry.disabled_reason == Some(DisabledReason::TooManyFailures)
            && !entry.runtime_persistence_degraded
            && (limits.max_consecutive_rounds == 0
                || entry.auto_heal_consecutive_rounds < limits.max_consecutive_rounds)
            && (limits.min_interval.is_zero()
                || entry
                    .last_auto_heal_at
                    .is_none_or(|last| now.saturating_duration_since(last) >= limits.min_interval))
    }

    fn has_auto_heal_candidates(&self) -> bool {
        let limits = self.auto_heal_limits();
        let now = Instant::now();
        self.entries
            .lock()
            .iter()
            .any(|entry| Self::is_auto_heal_candidate(entry, limits, now))
    }

    fn auto_heal_candidate_ids(&self) -> Option<Vec<u64>> {
        let limits = self.auto_heal_limits();
        let now = Instant::now();
        let entries = self.entries.lock();
        let candidates: Vec<u64> = entries
            .iter()
            .filter(|entry| Self::is_auto_heal_candidate(entry, limits, now))
            .map(|entry| entry.id)
            .collect();
        for entry in entries.iter().filter(|entry| {
            entry.disabled
                && entry.disabled_reason == Some(DisabledReason::TooManyFailures)
                && limits.max_consecutive_rounds > 0
                && entry.auto_heal_consecutive_rounds >= limits.max_consecutive_rounds
        }) {
            tracing::error!(
                credential_id = entry.id,
                rounds = entry.auto_heal_consecutive_rounds,
                "账号已连续自愈多轮仍然失败，不再自动恢复，请人工检查"
            );
        }
        if candidates.is_empty() {
            return None;
        }

        tracing::warn!(
            candidates = candidates.len(),
            "所有可调度凭据均不可用且存在连续失败自动禁用凭据，执行自愈：重置失败计数并重新启用"
        );
        Some(candidates)
    }

    /// 把自愈结果写回本地 entry，返回该凭据是否已恢复为可用。
    fn apply_auto_heal_result(
        &self,
        id: u64,
        persisted_state: Option<&CredentialRuntimeStateRow>,
    ) -> bool {
        let mut entries = self.entries.lock();
        let Some(entry) = entries.iter_mut().find(|entry| entry.id == id) else {
            return false;
        };
        if entry.disabled_reason != Some(DisabledReason::TooManyFailures) {
            return false;
        }
        if let Some(state) = persisted_state {
            if state.revision <= entry.runtime_revision {
                return false;
            }
            entry.credentials.disabled = false;
            Self::apply_runtime_state_if_newer(entry, state);
        } else {
            entry.failure_count = 0;
            entry.credentials.disabled = false;
            entry.disabled = false;
            entry.disabled_reason = None;
        }
        if !entry.disabled {
            entry.last_auto_heal_at = Some(Instant::now());
            entry.auto_heal_consecutive_rounds =
                entry.auto_heal_consecutive_rounds.saturating_add(1);
        }
        !entry.disabled
    }

    fn finish_auto_heal(&self, healed_ids: Vec<u64>) -> bool {
        if healed_ids.is_empty() {
            return false;
        }

        for &healed_id in &healed_ids {
            self.record_scheduler_credential_audit(
                "auto_enable_credential",
                healed_id,
                DisabledReason::TooManyFailures,
                "auto_heal_all_too_many_failures",
                "所有可调度凭据均因连续失败自动禁用，调度器已自动恢复该凭据",
                serde_json::json!({
                    "previousReason": DisabledReason::TooManyFailures.as_str(),
                }),
            );
        }
        // Disabling set a 24 h Redis dispatch block; every Redis lease attempt checks it first, so
        // without this the healed credential looks enabled and idle but can never be dispatched.
        self.clear_scheduler_dispatch_blocks_deferred(&healed_ids);
        self.invalidate_model_capability_cohorts();
        self.notify_dispatch_state_changed();
        self.publish_credentials_changed("auto_heal_too_many_failures");
        true
    }

    fn max_concurrent_requests(&self) -> u32 {
        self.config.read().credential_max_concurrent_requests
    }

    fn effective_max_concurrent_requests_for_id(
        &self,
        id: u64,
        global_max_concurrent_requests: u32,
    ) -> u32 {
        let jitter = self.scheduling_jitter();
        let entries = self.entries.lock();
        entries
            .iter()
            .find(|entry| entry.id == id)
            .map(|entry| {
                effective_max_concurrent_requests(entry, global_max_concurrent_requests, jitter)
            })
            .unwrap_or(global_max_concurrent_requests)
    }

    fn global_max_concurrent_requests(&self) -> u32 {
        self.config.read().dispatch_global_max_concurrent_requests
    }

    #[cfg(test)]
    pub fn dispatch_queue_full_retry_after(&self, model: Option<&str>) -> Option<u64> {
        self.dispatch_queue_full_retry_after_for_route(model, None)
    }

    /// Fast path for the request entry: `Some(retry_after_secs)` when the dispatch queue is
    /// full and no credential has a free slot for `model`, so the request would be turned away by
    /// the scheduler anyway. Reads only local counters (no Redis, no PgSQL) so it stays cheap
    /// when thousands of requests per minute are arriving during an overload. The model matters:
    /// checking without it treated every credential with a model catalog as having no free slot.
    pub fn dispatch_queue_full_retry_after_for_route(
        &self,
        model: Option<&str>,
        route: Option<&str>,
    ) -> Option<u64> {
        let max_queued = self.max_queued_requests();
        let queued = self.queued_requests.load(Ordering::Acquire);
        if max_queued == 0 || queued < max_queued {
            return None;
        }
        // While the queue stays full every arriving request asks this. Scanning every account
        // under the entries lock for each of them competes with the dispatches that would drain
        // the queue, so a "nothing is free" answer is reused until capacity may have changed
        // (a slot released, scheduler state changed) or it is a moment old (RPM windows and
        // cooldowns free capacity without a signal).
        let epoch = self.capacity_signal.capacity_epoch();
        let now = Instant::now();
        if self
            .no_free_slot_cache
            .lock()
            .covers(epoch, now, model, route)
        {
            return Some(
                self.dispatch_progress
                    .queue_full_retry_after_secs(queued, now),
            );
        }
        {
            let entries = self.entries.lock();
            let proxy_resources = self.proxy_resources.lock();
            let config = self.config.read();
            let now = Instant::now();
            let global_in_flight = entries
                .iter()
                .map(|entry| entry.in_flight_requests)
                .sum::<u32>();
            let global_has_capacity = global_has_concurrency_capacity(
                global_in_flight,
                config.dispatch_global_max_concurrent_requests,
                1,
            );
            let mut eligible = entries
                .iter()
                .filter(|entry| {
                    route.is_none_or(|route| entry.credentials.allows_route(route))
                        && credential_is_usable_for_model(
                            entry,
                            model,
                            &config.subscription_model_lists,
                        )
                        && credential_proxy_is_dispatchable(&entry.credentials, &proxy_resources)
                })
                .peekable();
            // No match needs the typed fallback decision, even when unrelated work filled the queue.
            eligible.peek()?;
            if global_has_capacity
                && eligible.any(|entry| {
                    eligible_credential_has_capacity(
                        entry,
                        model,
                        now,
                        config.credential_max_concurrent_requests,
                        config.credential_rpm.unwrap_or(0),
                        1,
                        config.scheduling_jitter.band(),
                    )
                })
            {
                return None;
            }
        }
        self.no_free_slot_cache
            .lock()
            .record(epoch, now, model, route);
        Some(
            self.dispatch_progress
                .queue_full_retry_after_secs(queued, Instant::now()),
        )
    }

    /// Whether queued requests are turning into dispatches. `false` when requests have been
    /// waiting in the dispatch queue and nothing was dispatched for `stall_after`, which is
    /// what a wedged scheduler looks like from the outside.
    pub fn dispatch_is_progressing(&self, stall_after: StdDuration) -> DispatchProgressStatus {
        let queued = self.queued_requests.load(Ordering::Acquire);
        let now = Instant::now();
        let since_last_dispatch = self
            .dispatch_progress
            .last_dispatch_at()
            .map(|at| now.saturating_duration_since(at));
        let since_start = now.saturating_duration_since(self.started_at);
        let stalled = queued > 0
            && since_last_dispatch.unwrap_or(since_start) >= stall_after
            && since_start >= stall_after;
        DispatchProgressStatus {
            progressing: !stalled,
            queued_requests: queued,
            dispatch_rate_per_sec: self.dispatch_progress.recent_rate_per_sec(now),
            secs_since_last_dispatch: since_last_dispatch.map(|elapsed| elapsed.as_secs()),
            pending_redis_releases: self
                .scheduler_redis_release_dispatcher
                .as_ref()
                .map(|dispatcher| dispatcher.snapshot().pending)
                .unwrap_or(0),
        }
    }

    /// The queue is full: tell the client to come back once the current queue has had time to
    /// drain at the recent dispatch rate, instead of retrying every second into a full queue.
    fn dispatch_queue_full_error(&self) -> anyhow::Error {
        let queued = self.queued_requests.load(Ordering::Acquire);
        let retry_after_secs = self
            .dispatch_progress
            .queue_full_retry_after_secs(queued, Instant::now());
        LocalSchedulerError::new(
            LocalSchedulerErrorKind::QueueFull,
            format!(
                "账号调度等待队列已满（max_queued_requests={}, global_max_concurrent_requests={}, queued={}, retry_after_secs={}）",
                self.max_queued_requests(),
                self.global_max_concurrent_requests(),
                queued,
                retry_after_secs
            ),
        )
        .into()
    }

    fn max_queued_requests(&self) -> u32 {
        self.config.read().dispatch_max_queued_requests
    }

    async fn execute_scheduler_redis_operation<T, F>(
        breaker: Arc<SchedulerRedisBreaker>,
        operation_timeout: StdDuration,
        operation: &'static str,
        on_started: F,
        future: impl Future<Output = anyhow::Result<T>>,
    ) -> SchedulerRedisExecutionOutcome<T>
    where
        F: FnOnce(),
    {
        let deadline = tokio::time::Instant::now() + operation_timeout;
        let admission = match breaker.begin_until(deadline, operation_timeout).await {
            Ok(admission) => admission,
            Err(err) => return SchedulerRedisExecutionOutcome::NotStarted(err),
        };
        on_started();
        match tokio::time::timeout_at(deadline, future).await {
            Ok(Ok(value)) => {
                admission.success();
                SchedulerRedisExecutionOutcome::Completed(value)
            }
            Ok(Err(err)) => {
                let commit_unknown = scheduler_redis_failure_commit_unknown(&err);
                admission.failure(operation, &err);
                SchedulerRedisExecutionOutcome::Failed { commit_unknown }
            }
            Err(_) => {
                let err = anyhow::anyhow!(
                    "{}超过共享总期限 {}ms",
                    operation,
                    operation_timeout.as_millis()
                );
                admission.failure(operation, &err);
                SchedulerRedisExecutionOutcome::Failed {
                    commit_unknown: true,
                }
            }
        }
    }

    fn scheduler_redis_retry_after_secs(&self) -> u64 {
        self.scheduler_redis_breaker
            .retry_after()
            .map(|remaining| remaining.as_secs().saturating_add(1))
            .unwrap_or(1)
            .max(1)
    }

    fn scheduler_redis_degraded_retry_after_secs(&self) -> Option<u64> {
        self.redis_store.as_ref()?;
        if self.redis_coordination_is_single_instance() {
            // Dispatch does not depend on Redis then, see `redis_coordination_is_single_instance`.
            return None;
        }
        self.scheduler_redis_breaker
            .retry_after()
            .map(|remaining| remaining.as_secs().saturating_add(1).max(1))
    }

    /// Whether this process is the only one dispatching through its Redis, going by the last
    /// heartbeat that could read the instance list. Then Redis only mirrors the counts this
    /// process keeps itself (concurrency per account and globally, the RPM windows), and a slow
    /// or failing Redis, or an open scheduler breaker, must not stop dispatching to accounts
    /// that have room: the local reservation is the limit. The answer is kept while Redis is
    /// unreachable, since no other instance can register then either; a new instance sees this
    /// one alive and never takes this path, and this one sees it on its next heartbeat.
    fn redis_coordination_is_single_instance(&self) -> bool {
        self.redis_store.is_some() && self.redis_single_instance.load(Ordering::Acquire)
    }

    fn note_local_dispatch_without_redis(&self, operation: &'static str) {
        if let Some(skipped) = LOCAL_DISPATCH_WITHOUT_REDIS_LOG.admit() {
            tracing::warn!(
                operation,
                skipped_since_last = skipped,
                "Redis 调度协调暂不可用，单实例按本地并发与 RPM 账本继续调度"
            );
        }
    }

    fn block_on_scheduler_redis_affinity<T: Send>(
        &self,
        operation: &'static str,
        future: impl Future<Output = anyhow::Result<T>> + Send,
    ) -> Option<T> {
        let breaker = self.scheduler_redis_affinity_breaker.clone();
        match block_on_storage(operation, async move {
            Ok(Self::execute_scheduler_redis_operation(
                breaker,
                SCHEDULER_REDIS_AFFINITY_OP_TIMEOUT,
                operation,
                || {},
                future,
            )
            .await)
        }) {
            Ok(SchedulerRedisExecutionOutcome::Completed(value)) => Some(value),
            Ok(
                SchedulerRedisExecutionOutcome::NotStarted(_)
                | SchedulerRedisExecutionOutcome::Failed { .. },
            )
            | Err(_) => None,
        }
    }

    async fn await_scheduler_redis_affinity<T>(
        &self,
        operation: &'static str,
        future: impl Future<Output = anyhow::Result<T>>,
    ) -> Option<T> {
        match Self::execute_scheduler_redis_operation(
            self.scheduler_redis_affinity_breaker.clone(),
            SCHEDULER_REDIS_AFFINITY_OP_TIMEOUT,
            operation,
            || {},
            future,
        )
        .await
        {
            SchedulerRedisExecutionOutcome::Completed(value) => Some(value),
            SchedulerRedisExecutionOutcome::NotStarted(_)
            | SchedulerRedisExecutionOutcome::Failed { .. } => None,
        }
    }

    fn block_on_scheduler_redis_hot_outcome<T: Send, F: FnOnce() + Send>(
        &self,
        operation: &'static str,
        on_started: F,
        future: impl Future<Output = anyhow::Result<T>> + Send,
    ) -> SchedulerRedisHotOutcome<T> {
        if self.redis_store.is_none() {
            return SchedulerRedisHotOutcome::Skipped;
        }
        let breaker = self.scheduler_redis_breaker.clone();
        let execution = block_on_storage(operation, async move {
            Ok(Self::execute_scheduler_redis_operation(
                breaker,
                SCHEDULER_REDIS_HOT_OP_TIMEOUT,
                operation,
                on_started,
                future,
            )
            .await)
        });
        match execution {
            Ok(SchedulerRedisExecutionOutcome::Completed(value)) => {
                SchedulerRedisHotOutcome::Completed(value)
            }
            Ok(SchedulerRedisExecutionOutcome::NotStarted(
                SchedulerRedisAdmissionError::BreakerOpen,
            )) => SchedulerRedisHotOutcome::Skipped,
            Ok(SchedulerRedisExecutionOutcome::NotStarted(
                SchedulerRedisAdmissionError::LocalSchedulerOverloaded,
            )) => SchedulerRedisHotOutcome::LocalSchedulerOverloaded,
            Ok(SchedulerRedisExecutionOutcome::Failed { commit_unknown }) => {
                SchedulerRedisHotOutcome::Failed { commit_unknown }
            }
            Err(_) => SchedulerRedisHotOutcome::Failed {
                commit_unknown: true,
            },
        }
    }

    fn probe_scheduler_redis_capacity_recovery_if_due(&self) {
        if !self.scheduler_redis_breaker.recovery_probe_due() {
            return;
        }
        let Some(redis) = &self.redis_store else {
            return;
        };
        let redis = redis.clone();
        match self.block_on_scheduler_redis_hot_outcome(
            "探测 Redis 调度协调恢复",
            || {},
            async move { redis.ping().await },
        ) {
            SchedulerRedisHotOutcome::Completed(()) => {
                tracing::debug!("Redis 调度容量 breaker 预检恢复探测成功");
            }
            SchedulerRedisHotOutcome::Skipped
            | SchedulerRedisHotOutcome::LocalSchedulerOverloaded => {}
            SchedulerRedisHotOutcome::Failed { .. } => {
                tracing::debug!("Redis 调度容量 breaker 预检恢复探测失败，继续 degraded");
            }
        }
    }

    async fn await_scheduler_redis_hot_outcome<T, F: FnOnce()>(
        &self,
        operation: &'static str,
        on_started: F,
        future: impl Future<Output = anyhow::Result<T>>,
    ) -> SchedulerRedisHotOutcome<T> {
        if self.redis_store.is_none() {
            return SchedulerRedisHotOutcome::Skipped;
        }
        match Self::execute_scheduler_redis_operation(
            self.scheduler_redis_breaker.clone(),
            SCHEDULER_REDIS_HOT_OP_TIMEOUT,
            operation,
            on_started,
            future,
        )
        .await
        {
            SchedulerRedisExecutionOutcome::Completed(value) => {
                SchedulerRedisHotOutcome::Completed(value)
            }
            SchedulerRedisExecutionOutcome::NotStarted(
                SchedulerRedisAdmissionError::BreakerOpen,
            ) => SchedulerRedisHotOutcome::Skipped,
            SchedulerRedisExecutionOutcome::NotStarted(
                SchedulerRedisAdmissionError::LocalSchedulerOverloaded,
            ) => SchedulerRedisHotOutcome::LocalSchedulerOverloaded,
            SchedulerRedisExecutionOutcome::Failed { commit_unknown } => {
                SchedulerRedisHotOutcome::Failed { commit_unknown }
            }
        }
    }

    fn block_on_scheduler_redis_state_sync<T: Send>(
        &self,
        operation: &'static str,
        future: impl Future<Output = anyhow::Result<T>> + Send,
    ) -> Option<T> {
        let breaker = self.scheduler_redis_snapshot_breaker.clone();
        let result = block_on_storage(operation, async move {
            match Self::execute_scheduler_redis_operation(
                breaker,
                SCHEDULER_REDIS_SNAPSHOT_OP_TIMEOUT,
                operation,
                || {},
                future,
            )
            .await
            {
                SchedulerRedisExecutionOutcome::Completed(value) => Ok(value),
                SchedulerRedisExecutionOutcome::NotStarted(reason) => Err(anyhow::anyhow!(
                    "Redis scheduler state-sync 未准入: {reason:?}"
                )),
                SchedulerRedisExecutionOutcome::Failed { .. } => {
                    Err(anyhow::anyhow!("Redis scheduler state-sync 执行失败"))
                }
            }
        });
        match result {
            Ok(value) => Some(value),
            Err(err) => {
                tracing::debug!(
                    operation,
                    timeout_ms = SCHEDULER_REDIS_SNAPSHOT_OP_TIMEOUT.as_millis() as u64,
                    "Redis 调度状态同步未在预算内完成，沿用本地调度缓存: {}",
                    err
                );
                None
            }
        }
    }

    // Only the refresh leader owns health mutations. Remembering the original absolute
    // deadline also lets a follower skip an expired token without extending the failure wave.
    fn remember_refresh_block(
        &self,
        id: u64,
        revision: u64,
        failure: &RefreshFailure,
        until: Option<Instant>,
    ) {
        if failure.kind != RefreshFailureKind::CredentialAuth || !failure.send_committed {
            return;
        }
        let Some(until) = until.filter(|until| *until > Instant::now()) else {
            return;
        };
        let mut entries = self.entries.lock();
        if let Some(entry) = entries.iter_mut().find(|entry| entry.id == id)
            && entry.credentials.storage_revision == revision
        {
            entry.refresh_block = Some((revision, until));
        }
    }

    fn refresh_state_for_credential(&self, id: u64) -> Arc<CredentialRefreshState> {
        let mut states = self.refresh_states.lock();
        states
            .entry(id)
            .or_insert_with(|| Arc::new(CredentialRefreshState::default()))
            .clone()
    }

    fn retain_refresh_states_for_ids(&self, ids: &HashSet<u64>) {
        self.refresh_states.lock().retain(|id, _| ids.contains(id));
    }

    fn remove_refresh_state_for_credential(&self, id: u64) {
        self.refresh_states.lock().remove(&id);
    }

    fn invalidate_refresh_state_for_credential(&self, id: u64) {
        self.refresh_state_for_credential(id).invalidate();
    }

    fn ensure_refresh_state_generation(
        state: &CredentialRefreshState,
        expected: u64,
        send_committed: bool,
    ) -> anyhow::Result<()> {
        if state.is_generation_current(expected) {
            return Ok(());
        }
        Err(RefreshFailure::new(
            RefreshFailureStage::Coordination,
            RefreshFailureKind::Coordination,
            None,
            None,
            send_committed,
        )
        .into())
    }

    async fn apply_refresh_health_action(
        &self,
        id: u64,
        failure: &RefreshFailure,
        claim: Option<&RedisRefreshHealthClaim>,
        deadline: tokio::time::Instant,
    ) -> anyhow::Result<()> {
        if let (Some(redis), Some(claim)) = (&self.redis_store, claim) {
            let consumed =
                tokio::time::timeout_at(deadline, redis.ack_token_refresh_health_claim(id, claim))
                    .await
                    .map_err(|_| {
                        anyhow::Error::new(RefreshFailure::new(
                            RefreshFailureStage::Coordination,
                            RefreshFailureKind::Timeout,
                            None,
                            None,
                            false,
                        ))
                    })?
                    .map_err(|_| {
                        anyhow::Error::new(RefreshFailure::new(
                            RefreshFailureStage::Coordination,
                            RefreshFailureKind::Coordination,
                            None,
                            None,
                            false,
                        ))
                    })?;
            if !consumed {
                tracing::debug!(
                    credential_id = id,
                    refresh_generation = claim.generation,
                    "Skipped a stale or already-consumed token refresh health claim"
                );
                return Ok(());
            }
        }

        // Redis claims are consumed before the idempotent mutation. This intentionally chooses
        // at-most-once behavior: a process crash in this small interval may lose one health action,
        // but a stale owner can never apply it to a newer credential generation.
        match failure.kind {
            RefreshFailureKind::InvalidGrant => {
                self.report_refresh_token_invalid_deferred(id);
            }
            RefreshFailureKind::CredentialAuth => {
                self.report_transient_failure_kind(
                    id,
                    None,
                    TransientFailureKind::Auth,
                    failure.retry_after,
                    "token_refresh_credential_auth",
                )?;
                let _ = self.report_refresh_failure(id);
            }
            RefreshFailureKind::RateLimited => {
                self.report_transient_failure_kind(
                    id,
                    None,
                    TransientFailureKind::RateLimit,
                    failure.retry_after,
                    "token_refresh_rate_limited",
                )?;
            }
            _ => return Ok(()),
        }
        Ok(())
    }

    async fn begin_distributed_refresh_until(
        &self,
        id: u64,
        identity: RefreshAttemptIdentity,
        caller_can_claim_health: bool,
        deadline: tokio::time::Instant,
    ) -> anyhow::Result<DistributedRefreshDecision> {
        self.begin_distributed_refresh_until_with_observed_generation(
            id,
            identity,
            caller_can_claim_health,
            None,
            false,
            deadline,
        )
        .await
    }

    async fn begin_distributed_refresh_once_until(
        &self,
        id: u64,
        identity: RefreshAttemptIdentity,
        caller_can_claim_health: bool,
        observed_generation: Option<u64>,
        force: bool,
        deadline: tokio::time::Instant,
    ) -> anyhow::Result<RedisRefreshBegin> {
        let redis = self.redis_store.as_ref().ok_or_else(|| {
            anyhow::Error::new(RefreshFailure::new(
                RefreshFailureStage::Coordination,
                RefreshFailureKind::Coordination,
                None,
                None,
                false,
            ))
        })?;
        if tokio::time::Instant::now() >= deadline {
            return Err(RefreshFailure::new(
                RefreshFailureStage::Coordination,
                RefreshFailureKind::Timeout,
                None,
                None,
                false,
            )
            .into());
        }
        let begin = tokio::time::timeout_at(
            deadline,
            redis.begin_token_refresh_after_observed_generation_with_force(
                id,
                identity.0,
                caller_can_claim_health,
                observed_generation,
                force,
            ),
        )
        .await
        .map_err(|_| {
            anyhow::Error::new(RefreshFailure::new(
                RefreshFailureStage::Coordination,
                RefreshFailureKind::Timeout,
                None,
                None,
                false,
            ))
        })?
        .map_err(|_| {
            anyhow::Error::new(RefreshFailure::new(
                RefreshFailureStage::Coordination,
                RefreshFailureKind::Coordination,
                None,
                None,
                false,
            ))
        })?;
        Ok(begin)
    }

    async fn begin_distributed_refresh_until_with_observed_generation(
        &self,
        id: u64,
        identity: RefreshAttemptIdentity,
        caller_can_claim_health: bool,
        initial_observed_generation: Option<u64>,
        force: bool,
        deadline: tokio::time::Instant,
    ) -> anyhow::Result<DistributedRefreshDecision> {
        let mut observed_generation = initial_observed_generation;
        let mut force = force;
        loop {
            if tokio::time::Instant::now() >= deadline {
                return Err(RefreshFailure::new(
                    RefreshFailureStage::Coordination,
                    RefreshFailureKind::Timeout,
                    None,
                    None,
                    false,
                )
                .into());
            }
            let begin = self
                .begin_distributed_refresh_once_until(
                    id,
                    identity,
                    caller_can_claim_health,
                    observed_generation,
                    force,
                    deadline,
                )
                .await?;
            match begin {
                RedisRefreshBegin::Leader(lease) => {
                    return Ok(DistributedRefreshDecision::Leader(lease));
                }
                RedisRefreshBegin::Wait {
                    generation,
                    poll_after,
                } => {
                    if !force {
                        if let Some(generation) = generation {
                            observed_generation = Some(
                                observed_generation
                                    .map_or(generation, |current: u64| current.max(generation)),
                            );
                        }
                    }
                    force = false;
                    let wake_at = (tokio::time::Instant::now() + poll_after).min(deadline);
                    tokio::time::sleep_until(wake_at).await;
                }
                RedisRefreshBegin::Replay {
                    outcome,
                    health_claim,
                } => {
                    let failure = refresh_failure_from_redis(&outcome);
                    if let Some(claim) = health_claim.as_ref() {
                        self.apply_refresh_health_action(id, &failure, Some(claim), deadline)
                            .await?;
                    }
                    return Ok(DistributedRefreshDecision::Replay(
                        failure.into_shared_failure_wave(),
                    ));
                }
                RedisRefreshBegin::Succeeded {
                    generation,
                    storage_revision,
                } => {
                    return Ok(DistributedRefreshDecision::Succeeded {
                        generation,
                        storage_revision,
                    });
                }
            }
        }
    }

    async fn complete_distributed_refresh_failure_until(
        &self,
        lease: &RedisRefreshLease,
        failure: &RefreshFailure,
        leader_can_claim_health: bool,
        deadline: tokio::time::Instant,
    ) -> anyhow::Result<RefreshFailure> {
        let redis = self.redis_store.as_ref().ok_or_else(|| {
            anyhow::Error::new(RefreshFailure::new(
                RefreshFailureStage::Coordination,
                RefreshFailureKind::Coordination,
                None,
                None,
                failure.send_committed,
            ))
        })?;
        let committed = tokio::time::timeout_at(
            deadline,
            redis.complete_token_refresh_failure(
                lease,
                &refresh_failure_to_redis(failure),
                leader_can_claim_health,
            ),
        )
        .await
        .map_err(|_| {
            anyhow::Error::new(RefreshFailure::new(
                RefreshFailureStage::Coordination,
                RefreshFailureKind::Timeout,
                None,
                None,
                failure.send_committed,
            ))
        })?
        .map_err(|_| {
            anyhow::Error::new(RefreshFailure::new(
                RefreshFailureStage::Coordination,
                RefreshFailureKind::Coordination,
                None,
                None,
                failure.send_committed,
            ))
        })?
        .ok_or_else(|| {
            anyhow::Error::new(RefreshFailure::new(
                RefreshFailureStage::Coordination,
                RefreshFailureKind::Coordination,
                None,
                None,
                failure.send_committed,
            ))
        })?;
        let committed_failure = refresh_failure_from_redis(&committed.outcome);
        if let Some(claim) = committed.health_claim.as_ref() {
            self.apply_refresh_health_action(
                lease.credential_id,
                &committed_failure,
                Some(claim),
                deadline,
            )
            .await?;
        }
        Ok(committed_failure.into_shared_failure_wave())
    }

    async fn cancel_distributed_refresh_until(
        &self,
        lease: &RedisRefreshLease,
        send_committed: bool,
        deadline: tokio::time::Instant,
    ) -> anyhow::Result<()> {
        let redis = self.redis_store.as_ref().ok_or_else(|| {
            anyhow::Error::new(RefreshFailure::new(
                RefreshFailureStage::Coordination,
                RefreshFailureKind::Coordination,
                None,
                None,
                send_committed,
            ))
        })?;
        let cancelled = tokio::time::timeout_at(deadline, redis.cancel_token_refresh(lease))
            .await
            .map_err(|_| {
                anyhow::Error::new(RefreshFailure::new(
                    RefreshFailureStage::Coordination,
                    RefreshFailureKind::Timeout,
                    None,
                    None,
                    send_committed,
                ))
            })?
            .map_err(|_| {
                anyhow::Error::new(RefreshFailure::new(
                    RefreshFailureStage::Coordination,
                    RefreshFailureKind::Coordination,
                    None,
                    None,
                    send_committed,
                ))
            })?;
        if !cancelled {
            return Err(RefreshFailure::new(
                RefreshFailureStage::Coordination,
                RefreshFailureKind::Coordination,
                None,
                None,
                send_committed,
            )
            .into());
        }
        Ok(())
    }

    async fn complete_or_cancel_distributed_refresh_failure_until(
        &self,
        lease: &RedisRefreshLease,
        failure: &RefreshFailure,
        leader_can_claim_health: bool,
        deadline: tokio::time::Instant,
    ) -> anyhow::Result<RefreshFailure> {
        if refresh_failure_is_shareable(failure) {
            return self
                .complete_distributed_refresh_failure_until(
                    lease,
                    failure,
                    leader_can_claim_health,
                    deadline,
                )
                .await;
        }

        self.cancel_distributed_refresh_until(lease, failure.send_committed, deadline)
            .await?;
        Ok(failure.clone())
    }

    async fn complete_distributed_refresh_success_until(
        &self,
        lease: &RedisRefreshLease,
        storage_revision: u64,
        deadline: tokio::time::Instant,
    ) -> anyhow::Result<()> {
        let redis = self.redis_store.as_ref().ok_or_else(|| {
            anyhow::Error::new(RefreshFailure::new(
                RefreshFailureStage::Coordination,
                RefreshFailureKind::Coordination,
                None,
                None,
                true,
            ))
        })?;
        let committed = tokio::time::timeout_at(
            deadline,
            redis.complete_token_refresh_success(lease, storage_revision),
        )
        .await
        .map_err(|_| {
            anyhow::Error::new(RefreshFailure::new(
                RefreshFailureStage::Coordination,
                RefreshFailureKind::Timeout,
                None,
                None,
                true,
            ))
        })?
        .map_err(|_| {
            anyhow::Error::new(RefreshFailure::new(
                RefreshFailureStage::Coordination,
                RefreshFailureKind::Coordination,
                None,
                None,
                true,
            ))
        })?;
        if !committed {
            return Err(RefreshFailure::new(
                RefreshFailureStage::Coordination,
                RefreshFailureKind::Coordination,
                None,
                None,
                true,
            )
            .into());
        }
        Ok(())
    }

    async fn complete_or_cancel_distributed_refresh_success_until(
        &self,
        lease: &RedisRefreshLease,
        storage_revision: u64,
        deadline: tokio::time::Instant,
    ) -> anyhow::Result<()> {
        if self.postgres_store.is_some() {
            return self
                .complete_distributed_refresh_success_until(lease, storage_revision, deadline)
                .await;
        }

        self.cancel_distributed_refresh_until(lease, true, deadline)
            .await?;
        tracing::debug!(
            credential_id = lease.credential_id,
            refresh_generation = lease.generation,
            "Redis Token 刷新成功仅更新本进程内存；无 PgSQL 权威存储时取消 lease，避免发布不可复用的跨实例 success outcome"
        );
        Ok(())
    }

    fn local_global_capacity_state(&self) -> SchedulerGlobalCapacityState {
        let in_flight_requests = self
            .entries
            .lock()
            .iter()
            .map(|entry| entry.in_flight_requests)
            .sum();
        SchedulerGlobalCapacityState {
            in_flight_requests,
            queued_requests: self.queued_requests.load(Ordering::Acquire),
        }
    }

    fn acquire_local_in_flight_slot_with_id(
        &self,
        id: u64,
        lease_id: u64,
        now: Instant,
        max_concurrent_requests: u32,
        global_max_concurrent_requests: u32,
        request_weight_units: u32,
    ) -> bool {
        let mut entries = self.entries.lock();
        let global_in_flight: u32 = entries.iter().map(|entry| entry.in_flight_requests).sum();
        if let Some(entry) = entries.iter_mut().find(|e| e.id == id) {
            // The credential may have been selected immediately before an Admin disable. Do not
            // create a new lease after the disable becomes visible locally; an already-created
            // lease is intentionally allowed to drain through its guard.
            if entry.disabled || entry.removal_in_progress {
                return false;
            }
            let mut lease_weight_units =
                effective_weight_for_limit(request_weight_units, max_concurrent_requests);
            lease_weight_units =
                effective_weight_for_limit(lease_weight_units, global_max_concurrent_requests);
            if global_max_concurrent_requests > 0
                && global_in_flight.saturating_add(lease_weight_units)
                    > global_max_concurrent_requests
            {
                return false;
            }
            if !entry_has_concurrency_capacity(
                entry,
                max_concurrent_requests,
                lease_weight_units,
                self.scheduling_jitter(),
            ) {
                return false;
            }
            entry.in_flight_requests = entry.in_flight_requests.saturating_add(lease_weight_units);
            entry.in_flight_leases.push(InFlightLease {
                id: lease_id,
                acquired_at: now,
                last_seen_at: now,
                kind: InFlightKind::Api,
                weight_units: lease_weight_units,
                locally_owned: true,
            });
            return true;
        }
        false
    }

    /// Reserve capacity owned by this process before awaiting Redis.
    ///
    /// Redis remains authoritative for cross-instance capacity. Remote leases in the local
    /// snapshot may be stale, so this provisional gate only counts locally owned leases. This
    /// still prevents same-process contenders from stampeding the same Redis candidate.
    fn acquire_provisional_local_in_flight_slot_with_id(
        &self,
        id: u64,
        lease_id: u64,
        now: Instant,
        max_concurrent_requests: u32,
        global_max_concurrent_requests: u32,
        request_weight_units: u32,
    ) -> bool {
        let mut entries = self.entries.lock();
        let locally_owned_global_in_flight = entries
            .iter()
            .flat_map(|entry| entry.in_flight_leases.iter())
            .filter(|lease| lease.locally_owned)
            .fold(0u32, |sum, lease| sum.saturating_add(lease.weight_units));
        let Some(entry) = entries.iter_mut().find(|entry| entry.id == id) else {
            return false;
        };
        // Re-check the flag after candidate selection and before reserving local capacity. This
        // closes the small race where disable happens while a request is waiting for the Redis
        // lease confirmation path.
        if entry.disabled || entry.removal_in_progress {
            return false;
        }
        let locally_owned_credential_in_flight = entry
            .in_flight_leases
            .iter()
            .filter(|lease| lease.locally_owned)
            .fold(0u32, |sum, lease| sum.saturating_add(lease.weight_units));
        let effective_max_concurrent_requests = effective_max_concurrent_requests(
            entry,
            max_concurrent_requests,
            self.scheduling_jitter(),
        );
        let mut lease_weight_units =
            effective_weight_for_limit(request_weight_units, effective_max_concurrent_requests);
        lease_weight_units =
            effective_weight_for_limit(lease_weight_units, global_max_concurrent_requests);
        if global_max_concurrent_requests > 0
            && locally_owned_global_in_flight.saturating_add(lease_weight_units)
                > global_max_concurrent_requests
        {
            return false;
        }
        if effective_max_concurrent_requests > 0
            && locally_owned_credential_in_flight.saturating_add(lease_weight_units)
                > effective_max_concurrent_requests
        {
            return false;
        }
        entry.in_flight_requests = entry.in_flight_requests.saturating_add(lease_weight_units);
        entry.in_flight_leases.push(InFlightLease {
            id: lease_id,
            acquired_at: now,
            last_seen_at: now,
            kind: InFlightKind::Api,
            weight_units: lease_weight_units,
            locally_owned: true,
        });
        true
    }

    fn try_enter_local_dispatch_queue(&self, max_queued: u32) -> bool {
        loop {
            let queued = self.queued_requests.load(Ordering::Acquire);
            if max_queued > 0 && queued >= max_queued {
                return false;
            }
            if self
                .queued_requests
                .compare_exchange(queued, queued + 1, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                return true;
            }
        }
    }

    fn in_flight_lease_max_age(&self) -> Option<StdDuration> {
        let secs = self.config.read().credential_in_flight_lease_max_secs;
        (secs > 0).then(|| StdDuration::from_secs(secs))
    }

    fn transient_failure_settings(
        &self,
        kind: TransientFailureKind,
    ) -> (StdDuration, StdDuration, f64, f64, StdDuration, f64) {
        let config = self.config.read();
        let base = match kind {
            TransientFailureKind::RateLimit => config.credential_rate_limit_cooldown_secs,
            TransientFailureKind::Server => config.credential_server_error_cooldown_secs,
            TransientFailureKind::Network => config.credential_network_error_cooldown_secs,
            TransientFailureKind::Stream => config.credential_stream_error_cooldown_secs,
            TransientFailureKind::Protocol => config.credential_protocol_error_cooldown_secs,
            TransientFailureKind::Auth => config.credential_auth_error_cooldown_secs,
        }
        .max(1);
        let max = config.credential_max_cooldown_secs.max(1);
        let multiplier = config.credential_cooldown_backoff_multiplier.max(1.0);
        let jitter_percent = config.credential_cooldown_jitter_percent.min(100) as f64 / 100.0;
        let offset = if jitter_percent == 0.0 {
            0.0
        } else {
            fastrand::f64() * jitter_percent * 2.0 - jitter_percent
        };
        (
            StdDuration::from_secs(base),
            StdDuration::from_secs(max),
            multiplier,
            1.0 + offset,
            StdDuration::from_secs(config.credential_probation_secs),
            config.scheduler_error_ewma_alpha.clamp(0.01, 1.0),
        )
    }

    fn local_cooldown_duration(
        retry_after: Option<StdDuration>,
        base: StdDuration,
        max: StdDuration,
        multiplier: f64,
        jitter: f64,
        streak: u32,
    ) -> StdDuration {
        let requested = retry_after.unwrap_or_else(|| {
            let millis = base.as_millis() as f64
                * multiplier.powi(streak.saturating_sub(1).min(20) as i32)
                * jitter;
            StdDuration::from_millis(millis.max(1.0).round() as u64)
        });
        requested.clamp(StdDuration::from_secs(1), max)
    }

    fn transient_failure_coalesce_window(base: StdDuration) -> StdDuration {
        base.clamp(StdDuration::from_secs(1), StdDuration::from_secs(5))
    }

    fn update_credential_rpm_from_config(&self) {
        let global_rpm = self.config.read().credential_rpm.unwrap_or(0);
        let jitter = self.scheduling_jitter();
        let ids: Vec<u64> = {
            let mut entries = self.entries.lock();
            entries
                .iter_mut()
                .filter_map(|entry| {
                    let rpm = effective_rpm(entry, global_rpm, jitter);
                    if rate_limit_interval_for_rpm(rpm).is_some() {
                        return None;
                    }
                    entry.rate_limit_available_at?;
                    let id = entry.id;
                    entry.rate_limit_available_at = None;
                    Some(id)
                })
                .collect()
        };
        if ids.is_empty() {
            return;
        }
        if let Some(redis) = &self.redis_store {
            let redis = redis.clone();
            spawn_best_effort_storage_task("清理 Redis 凭据限流状态", async move {
                for id in ids {
                    redis.clear_rate_limit(id).await?;
                }
                Ok(())
            });
        }
    }

    fn clear_rate_limit_for_credential(&self, id: u64) {
        {
            let mut entries = self.entries.lock();
            if let Some(entry) = entries.iter_mut().find(|entry| entry.id == id) {
                entry.rate_limit_available_at = None;
            }
        }
        let Some(redis) = &self.redis_store else {
            return;
        };
        let redis = redis.clone();
        spawn_best_effort_storage_task("清理 Redis 凭据限流状态", async move {
            redis.clear_rate_limit(id).await?;
            Ok(())
        });
    }

    fn apply_rate_limit_available_at_for_credential(&self, id: u64, available_at: Instant) {
        let mut entries = self.entries.lock();
        if let Some(entry) = entries.iter_mut().find(|entry| entry.id == id) {
            entry.rate_limit_available_at = Some(
                entry
                    .rate_limit_available_at
                    .map_or(available_at, |current| current.max(available_at)),
            );
        }
    }

    fn instant_from_epoch_ms(target_ms: i64, now_ms: i64, now: Instant) -> Option<Instant> {
        let delta_ms = target_ms.saturating_sub(now_ms);
        if delta_ms <= 0 {
            return None;
        }
        Some(now + StdDuration::from_millis(delta_ms as u64))
    }

    fn mark_rate_limited_at(&self, id: u64, now: Instant) -> anyhow::Result<()> {
        let global_rpm = self.config.read().credential_rpm.unwrap_or(0);
        let jitter = self.scheduling_jitter();
        {
            let mut entries = self.entries.lock();
            let Some(entry) = entries.iter_mut().find(|e| e.id == id) else {
                return Ok(());
            };
            let rpm = effective_rpm(entry, global_rpm, jitter);
            if rate_limit_interval_for_rpm(rpm).is_none() {
                entry.rate_limit_available_at = None;
                return Ok(());
            }
            entry.rate_limit_available_at =
                entry_rate_limit_window_remaining(entry, global_rpm, now, jitter)
                    .and_then(|remaining| now.checked_add(remaining));
        }
        Ok(())
    }

    /// Checks the local RPM window and records the selection in one step. `LocallyRecorded` when
    /// it fit; `RateLimited` when the window filled up since the account was picked.
    fn reserve_local_selection(
        &self,
        id: u64,
        request_weight_units: u32,
    ) -> SchedulerRedisSelectionAdmission {
        let request_weight_units = normalize_capacity_weight_units(request_weight_units);
        let global_rpm = self.config.read().credential_rpm.unwrap_or(0);
        let jitter = self.scheduling_jitter();
        let now = Instant::now();
        let mut entries = self.entries.lock();
        let Some(entry) = entries.iter_mut().find(|entry| entry.id == id) else {
            return SchedulerRedisSelectionAdmission::LocallyRecorded;
        };
        let rpm = effective_rpm(entry, global_rpm, jitter);
        if rpm > 0 {
            let first = entry.selection_events.partition_point(|selected_at| {
                now.saturating_duration_since(*selected_at) > StdDuration::from_secs(60)
            });
            let in_window = entry.selection_events.len() - first;
            let weight = effective_weight_for_limit(request_weight_units, rpm) as usize;
            if in_window + weight > rpm as usize {
                let available_at =
                    entry_rate_limit_window_remaining(entry, global_rpm, now, jitter)
                        .map_or(now + StdDuration::from_secs(1), |remaining| now + remaining);
                entry.rate_limit_available_at = Some(
                    entry
                        .rate_limit_available_at
                        .map_or(available_at, |current| current.max(available_at)),
                );
                return SchedulerRedisSelectionAdmission::RateLimited(
                    SchedulerRedisRateLimitWait {
                        retry_after: available_at.saturating_duration_since(now),
                        available_at,
                    },
                );
            }
        }
        record_local_selection(entry, now, request_weight_units);
        SchedulerRedisSelectionAdmission::LocallyRecorded
    }

    async fn reserve_scheduler_selection_for_request(
        &self,
        id: u64,
        request_weight_units: u32,
    ) -> anyhow::Result<SchedulerRedisSelectionAdmission> {
        let now = Instant::now();
        let now_ms = Utc::now().timestamp_millis();
        let rpm = {
            let global_rpm = self.config.read().credential_rpm.unwrap_or(0);
            let jitter = self.scheduling_jitter();
            let entries = self.entries.lock();
            entries
                .iter()
                .find(|entry| entry.id == id)
                .map(|entry| effective_rpm(entry, global_rpm, jitter))
                .unwrap_or(global_rpm)
        };
        if rpm == 0 || self.redis_store.is_none() {
            return Ok(SchedulerRedisSelectionAdmission::NotRequired);
        }
        // A single instance holds every call in its local window. Counting the call in Redis
        // as well made two ledgers disagree: Redis kept calls this process then refused, and
        // missed calls made while it was unreachable; its rate-limit mark, merged back on each
        // sync, then kept accounts with RPM left out of dispatch. The local window decides;
        // Redis only mirrors it (`record_scheduler_selection_stats`).
        if self.redis_coordination_is_single_instance() {
            return Ok(self.reserve_local_selection(id, request_weight_units));
        }

        let Some(redis) = &self.redis_store else {
            return Ok(SchedulerRedisSelectionAdmission::NotRequired);
        };
        let redis = redis.clone();
        let response = match self
            .await_scheduler_redis_hot_outcome("原子记录 Redis 调度选中次数", || {}, async move {
                redis
                    .try_record_scheduler_selection(id, rpm, request_weight_units)
                    .await
            })
            .await
        {
            SchedulerRedisHotOutcome::Completed(response) => response,
            SchedulerRedisHotOutcome::LocalSchedulerOverloaded => {
                return Err(SchedulerRedisUnavailableError {
                    retry_after_secs: 1,
                    local_overloaded: true,
                }
                .into());
            }
            SchedulerRedisHotOutcome::Skipped | SchedulerRedisHotOutcome::Failed { .. } => {
                // The instance count changed while this call was out; settle it locally.
                if self.redis_coordination_is_single_instance() {
                    return Ok(self.reserve_local_selection(id, request_weight_units));
                }
                return Err(SchedulerRedisUnavailableError {
                    retry_after_secs: self.scheduler_redis_retry_after_secs(),
                    local_overloaded: false,
                }
                .into());
            }
        };

        match response {
            SchedulerSelectionReservation::Recorded {
                rate_limit_available_at_ms,
                ..
            } => {
                if let Some(available_at_ms) = rate_limit_available_at_ms
                    .and_then(|until_ms| Self::instant_from_epoch_ms(until_ms, now_ms, now))
                {
                    self.apply_rate_limit_available_at_for_credential(id, available_at_ms);
                }
                Ok(SchedulerRedisSelectionAdmission::Recorded {
                    rate_limit_available_at: rate_limit_available_at_ms
                        .and_then(|until_ms| Self::instant_from_epoch_ms(until_ms, now_ms, now)),
                })
            }
            SchedulerSelectionReservation::RateLimited {
                retry_after_ms,
                rate_limit_available_at_ms,
            } => {
                let available_at =
                    Self::instant_from_epoch_ms(rate_limit_available_at_ms, now_ms, now)
                        .unwrap_or(now + StdDuration::from_millis(retry_after_ms.max(1)));
                self.apply_rate_limit_available_at_for_credential(id, available_at);
                Ok(SchedulerRedisSelectionAdmission::RateLimited(
                    SchedulerRedisRateLimitWait {
                        retry_after: StdDuration::from_millis(retry_after_ms.max(1)),
                        available_at,
                    },
                ))
            }
        }
    }

    fn prepare_in_flight_slot(
        &self,
        id: u64,
        request_weight_units: u32,
    ) -> Option<PreparedInFlightSlot> {
        let max_concurrent_requests = self.max_concurrent_requests();
        let effective_max_concurrent_requests =
            self.effective_max_concurrent_requests_for_id(id, max_concurrent_requests);
        let global_max_concurrent_requests = self.global_max_concurrent_requests();
        let now = Instant::now();
        let lease_id = self.next_in_flight_lease_id.fetch_add(1, Ordering::Relaxed);

        if self.redis_store.is_some() {
            let release_dispatcher = self.scheduler_redis_release_dispatcher.as_ref()?.clone();
            let release_reservation = release_dispatcher.try_reserve()?;
            if !self.acquire_provisional_local_in_flight_slot_with_id(
                id,
                lease_id,
                now,
                max_concurrent_requests,
                global_max_concurrent_requests,
                request_weight_units,
            ) {
                return None;
            }
            return Some(PreparedInFlightSlot::Redis {
                guard: InFlightLeaseGuard::new(
                    self.entries.clone(),
                    self.redis_store.clone(),
                    Some(release_dispatcher),
                    Some(release_reservation),
                    Some(self.released_in_flight_lease_tombstones.clone()),
                    self.capacity_signal.clone(),
                    id,
                    lease_id,
                    request_weight_units,
                ),
                effective_max_concurrent_requests,
                global_max_concurrent_requests,
                request_weight_units,
                max_age: self.in_flight_lease_max_age(),
            });
        }

        if self.acquire_local_in_flight_slot_with_id(
            id,
            lease_id,
            now,
            max_concurrent_requests,
            global_max_concurrent_requests,
            request_weight_units,
        ) {
            return Some(PreparedInFlightSlot::Local(InFlightLeaseGuard::new(
                self.entries.clone(),
                None,
                None,
                None,
                None,
                self.capacity_signal.clone(),
                id,
                lease_id,
                request_weight_units,
            )));
        }
        None
    }

    fn mark_credential_redis_full(&self, credential_id: u64) {
        let until = Instant::now() + super::capacity::REDIS_FULL_HINT_TTL;
        if let Some(entry) = self
            .entries
            .lock()
            .iter_mut()
            .find(|entry| entry.id == credential_id)
        {
            entry.redis_full_until = Some(until);
        }
    }

    #[cfg(test)]
    async fn confirm_prepared_in_flight_slot(
        &self,
        prepared: PreparedInFlightSlot,
    ) -> anyhow::Result<Option<InFlightLeaseGuard>> {
        self.confirm_prepared_in_flight_slot_with_cooldown_fence(prepared, None)
            .await
    }

    async fn confirm_prepared_in_flight_slot_with_cooldown_fence(
        &self,
        prepared: PreparedInFlightSlot,
        cooldown_model: Option<Option<&str>>,
    ) -> anyhow::Result<Option<InFlightLeaseGuard>> {
        let (
            mut guard,
            effective_max_concurrent_requests,
            global_max_concurrent_requests,
            request_weight_units,
            max_age,
        ) = match prepared {
            PreparedInFlightSlot::Local(guard) => return Ok(Some(guard)),
            PreparedInFlightSlot::Redis {
                guard,
                effective_max_concurrent_requests,
                global_max_concurrent_requests,
                request_weight_units,
                max_age,
            } => (
                guard,
                effective_max_concurrent_requests,
                global_max_concurrent_requests,
                request_weight_units,
                max_age,
            ),
        };
        let redis = self
            .redis_store
            .as_ref()
            .expect("prepared Redis lease requires a Redis store")
            .clone();
        let credential_id = guard.credential_id();
        let lease_id = guard.id();
        let owner_instance_id = self.scheduler_instance_id.clone();
        let fence_model = cooldown_model.map(|model| model.map(str::to_string));
        let fence_observed_at = Instant::now();
        let redis_acquire = self
            .await_scheduler_redis_hot_outcome(
                "占用 Redis 凭据并发槽",
                || guard.arm_redis_commit_unknown(),
                async move {
                    redis
                        .acquire_dispatch_lease_owned_outcome_with_cooldown_fence(
                            credential_id,
                            lease_id,
                            effective_max_concurrent_requests,
                            global_max_concurrent_requests,
                            request_weight_units,
                            max_age,
                            InFlightKind::Api.as_str(),
                            Some(&owner_instance_id),
                            fence_model.as_ref().map(|model| model.as_deref()),
                        )
                        .await
                },
            )
            .await;
        match redis_acquire {
            SchedulerRedisHotOutcome::Completed(DispatchLeaseOutcome::Acquired(_count)) => {
                guard.configure_redis_touch_interval(max_age);
                guard.confirm_redis_acquired();
                Ok(Some(guard))
            }
            SchedulerRedisHotOutcome::Completed(DispatchLeaseOutcome::CoolingDown {
                global_remaining_ms,
                model_remaining_ms,
            }) => {
                guard.confirm_redis_not_acquired();
                drop(guard);
                // A fence is request-local evidence, not an authority for changing
                // shared cooldown snapshots. Starting at the operation's lower
                // time bound may cause an early recheck; the atomic fence still
                // prevents dispatch while Redis protection is active.
                let recheck_at = fence_observed_at
                    + StdDuration::from_millis(
                        global_remaining_ms.max(model_remaining_ms).clamp(1, 1000),
                    );
                let recheck_at = recheck_at.max(Instant::now() + StdDuration::from_millis(5));
                Err(CooldownFenceRejected(recheck_at).into())
            }
            SchedulerRedisHotOutcome::Completed(DispatchLeaseOutcome::CredentialFull) => {
                guard.confirm_redis_not_acquired();
                drop(guard);
                // Redis counts this credential as full while the local view had room. Remember
                // it briefly so the next requests do not pick it again and pay a Redis round
                // trip each just to be told the same; see `REDIS_FULL_HINT_TTL`.
                self.mark_credential_redis_full(credential_id);
                Ok(None)
            }
            SchedulerRedisHotOutcome::Completed(DispatchLeaseOutcome::Refused) => {
                guard.confirm_redis_not_acquired();
                drop(guard);
                Ok(None)
            }
            SchedulerRedisHotOutcome::Failed { commit_unknown } => {
                if !commit_unknown {
                    guard.confirm_redis_not_acquired();
                }
                // The local slot is already reserved within the credential's limit. With no
                // other instance on this Redis that is the whole truth: dispatch on it. A
                // commit-unknown lease keeps its tombstone release, so if the Redis write did
                // land it is removed when the request ends.
                if cooldown_model.is_none() && self.redis_coordination_is_single_instance() {
                    self.note_local_dispatch_without_redis("占用 Redis 凭据并发槽");
                    return Ok(Some(guard));
                }
                let retry_after_secs = self.scheduler_redis_retry_after_secs();
                drop(guard);
                Err(SchedulerRedisUnavailableError {
                    retry_after_secs,
                    local_overloaded: false,
                }
                .into())
            }
            SchedulerRedisHotOutcome::Skipped => {
                guard.confirm_redis_not_acquired();
                if cooldown_model.is_none() && self.redis_coordination_is_single_instance() {
                    self.note_local_dispatch_without_redis("占用 Redis 凭据并发槽");
                    return Ok(Some(guard));
                }
                let retry_after_secs = self.scheduler_redis_retry_after_secs();
                drop(guard);
                Err(SchedulerRedisUnavailableError {
                    retry_after_secs,
                    local_overloaded: false,
                }
                .into())
            }
            SchedulerRedisHotOutcome::LocalSchedulerOverloaded => {
                guard.confirm_redis_not_acquired();
                drop(guard);
                Err(SchedulerRedisUnavailableError {
                    retry_after_secs: 1,
                    local_overloaded: true,
                }
                .into())
            }
        }
    }

    #[cfg(test)]
    async fn acquire_in_flight_slot(
        &self,
        id: u64,
        request_weight_units: u32,
    ) -> anyhow::Result<Option<InFlightLeaseGuard>> {
        self.cleanup_expired_in_flight_leases_local_first();
        let Some(prepared) = self.prepare_in_flight_slot(id, request_weight_units) else {
            return Ok(None);
        };
        self.confirm_prepared_in_flight_slot(prepared).await
    }

    #[cfg(test)]
    pub(crate) fn set_queued_requests_for_test(&self, queued: u32) {
        self.queued_requests.store(queued, Ordering::Release);
    }

    #[cfg(test)]
    pub(crate) fn acquire_in_flight_lease_for_test(&self, id: u64) -> Option<InFlightLeaseGuard> {
        self.cleanup_expired_in_flight_leases_local_first();
        let max_concurrent_requests = self.max_concurrent_requests();
        let global_max_concurrent_requests = self.global_max_concurrent_requests();
        let lease_id = self.next_in_flight_lease_id.fetch_add(1, Ordering::Relaxed);
        if self.acquire_local_in_flight_slot_with_id(
            id,
            lease_id,
            Instant::now(),
            max_concurrent_requests,
            global_max_concurrent_requests,
            1,
        ) {
            return Some(InFlightLeaseGuard::new(
                self.entries.clone(),
                None,
                None,
                None,
                None,
                self.capacity_signal.clone(),
                id,
                lease_id,
                1,
            ));
        }
        None
    }

    #[cfg(test)]
    pub(crate) fn age_in_flight_lease_for_test(
        &self,
        credential_id: u64,
        lease_id: u64,
        age: StdDuration,
    ) {
        *self.last_local_in_flight_lease_scan_at.lock() = None;
        let mut entries = self.entries.lock();
        if let Some(entry) = entries.iter_mut().find(|e| e.id == credential_id) {
            if let Some(lease) = entry
                .in_flight_leases
                .iter_mut()
                .find(|lease| lease.id == lease_id)
            {
                let now = Instant::now();
                lease.acquired_at = now - age;
                lease.last_seen_at = now - age;
            }
        }
    }

    #[cfg(test)]
    pub fn cleanup_expired_in_flight_leases(&self) -> usize {
        match self.cleanup_expired_in_flight_leases_result() {
            Ok(cleaned) => cleaned,
            Err(err) => {
                tracing::warn!("清理超时并发 lease 失败: {}", err);
                0
            }
        }
    }

    #[cfg(test)]
    fn cleanup_expired_in_flight_leases_result(&self) -> anyhow::Result<usize> {
        let Some(max_age) = self.in_flight_lease_max_age() else {
            return Ok(0);
        };
        if let Some(redis) = &self.redis_store {
            let ids: Vec<u64> = {
                let entries = self.entries.lock();
                entries.iter().map(|entry| entry.id).collect()
            };
            let redis = redis.clone();
            let cleaned = block_on_storage("清理 Redis 超时并发 lease", async move {
                redis.cleanup_expired_in_flight_leases(&ids, max_age).await
            })?;
            if cleaned > 0 {
                tracing::warn!(
                    removed = cleaned,
                    max_age_secs = max_age.as_secs(),
                    "清理超时未释放的 Redis 凭据并发占用 lease"
                );
                self.notify_dispatch_state_changed();
                self.refresh_scheduler_state_from_redis_force()?;
            }
            return Ok(cleaned);
        }
        Ok(self.cleanup_expired_local_in_flight_leases(max_age, Instant::now()))
    }

    /// Hot-path variant of [`Self::cleanup_expired_local_in_flight_leases`]: every dispatch
    /// attempt, route pre-check and queued request's wakeup comes through here. Walking every
    /// account's leases under the entries lock each time is contention paid once per waiter
    /// during an overload, and almost always finds nothing: leases expire on a scale of minutes.
    /// A scan records when the oldest lease it saw can first expire; until then nothing can be
    /// expired and the scan is skipped. Anything that may make a lease expire earlier (a lease
    /// aged by hand in tests, a changed max age) resets that.
    fn cleanup_expired_local_in_flight_leases_throttled(
        &self,
        max_age: StdDuration,
        now: Instant,
    ) -> usize {
        if self
            .last_local_in_flight_lease_scan_at
            .lock()
            .is_some_and(|next_expiry| now < next_expiry)
        {
            return 0;
        }
        self.cleanup_expired_local_in_flight_leases(max_age, now)
    }

    fn cleanup_expired_local_in_flight_leases(&self, max_age: StdDuration, now: Instant) -> usize {
        let mut cleaned = 0usize;
        let mut next_expiry: Option<Instant> = None;
        {
            let mut entries = self.entries.lock();
            for entry in entries.iter_mut() {
                let before = entry.in_flight_leases.len();
                let mut removed_weight = 0u32;
                entry.in_flight_leases.retain(|lease| {
                    let keep = now.saturating_duration_since(lease.last_seen_at) <= max_age;
                    if !keep {
                        removed_weight = removed_weight.saturating_add(lease.weight_units.max(1));
                    } else {
                        let expires_at = lease.last_seen_at + max_age;
                        next_expiry = Some(next_expiry.map_or(expires_at, |at| at.min(expires_at)));
                    }
                    keep
                });
                let removed = before.saturating_sub(entry.in_flight_leases.len());
                if removed > 0 {
                    cleaned += removed;
                    entry.in_flight_requests =
                        entry.in_flight_requests.saturating_sub(removed_weight);
                    tracing::warn!(
                        credential_id = entry.id,
                        removed,
                        removed_weight_units = removed_weight,
                        max_age_secs = max_age.as_secs(),
                        "清理超时未释放的凭据并发占用 lease"
                    );
                }
            }
        }

        // New local leases start fresh and cannot expire before the recorded moment, but leases
        // mirrored from Redis (other instances) may be older; never skip for longer than
        // `LOCAL_IN_FLIGHT_LEASE_SCAN_MIN_INTERVAL` so those are still cleaned promptly.
        let rescan_at = now + LOCAL_IN_FLIGHT_LEASE_SCAN_MIN_INTERVAL;
        *self.last_local_in_flight_lease_scan_at.lock() =
            Some(next_expiry.map_or(rescan_at, |expiry| expiry.min(rescan_at)));
        if cleaned > 0 {
            self.notify_dispatch_state_changed();
        }
        cleaned
    }

    fn spawn_redis_expired_in_flight_cleanup(&self, max_age: StdDuration) {
        let Some(redis) = &self.redis_store else {
            return;
        };
        let redis = redis.clone();
        let source_instance_id = self.scheduler_instance_id.clone();
        let ids: Vec<u64> = {
            let entries = self.entries.lock();
            entries.iter().map(|entry| entry.id).collect()
        };
        spawn_best_effort_storage_task("清理 Redis 超时并发 lease", async move {
            let removed = redis
                .cleanup_expired_in_flight_leases(&ids, max_age)
                .await?;
            if removed > 0 {
                let payload = serde_json::json!({
                    "kind": "dispatch_wakeup",
                    "removed": removed,
                    "sourceInstanceId": source_instance_id,
                    "changedAt": Utc::now().to_rfc3339(),
                })
                .to_string();
                redis.publish_dispatch_wakeup(payload).await?;
            }
            Ok(())
        });
    }

    fn cleanup_expired_in_flight_leases_throttled(&self) -> anyhow::Result<usize> {
        let now = Instant::now();
        {
            let mut last_cleanup_at = self.last_scheduler_redis_cleanup_at.lock();
            if last_cleanup_at.is_some_and(|last| {
                now.saturating_duration_since(last) < SCHEDULER_REDIS_CLEANUP_MIN_INTERVAL
            }) {
                return Ok(0);
            }
            *last_cleanup_at = Some(now);
        }

        let mut cleaned = 0usize;
        if let Some(max_age) = self.in_flight_lease_max_age() {
            cleaned = self.cleanup_expired_local_in_flight_leases(max_age, now);
            self.spawn_redis_expired_in_flight_cleanup(max_age);
        }
        Ok(cleaned)
    }

    fn cleanup_expired_in_flight_leases_local_first(&self) {
        let now = Instant::now();
        if let Some(max_age) = self.in_flight_lease_max_age() {
            let cleaned = self.cleanup_expired_local_in_flight_leases_throttled(max_age, now);
            if cleaned > 0 {
                self.spawn_redis_expired_in_flight_cleanup(max_age);
                return;
            }
        }
        if let Err(err) = self.cleanup_expired_in_flight_leases_throttled() {
            tracing::warn!("快照读取前清理超时并发 lease 失败: {}", err);
        }
    }

    pub fn clear_in_flight_leases(
        &self,
        credential_id: u64,
        min_idle: Option<StdDuration>,
    ) -> usize {
        if let Some(redis) = &self.redis_store {
            let redis = redis.clone();
            match block_on_storage("清理 Redis 凭据并发占用", async move {
                redis.clear_in_flight_leases(credential_id, min_idle).await
            }) {
                Ok(cleared) => {
                    self.refresh_scheduler_state_from_redis_force_best_effort();
                    if cleared > 0 {
                        self.notify_dispatch_state_changed();
                    }
                    return cleared;
                }
                Err(err) => tracing::warn!(credential_id, "清理 Redis 凭据并发占用失败: {}", err),
            }
            return 0;
        }
        let now = Instant::now();
        let mut cleared = 0usize;
        {
            let mut entries = self.entries.lock();
            if let Some(entry) = entries.iter_mut().find(|e| e.id == credential_id) {
                let before = entry.in_flight_leases.len();
                let mut removed_weight = 0u32;
                match min_idle {
                    Some(min_idle) => {
                        entry.in_flight_leases.retain(|lease| {
                            let keep = now.saturating_duration_since(lease.last_seen_at) < min_idle;
                            if !keep {
                                removed_weight =
                                    removed_weight.saturating_add(lease.weight_units.max(1));
                            }
                            keep
                        });
                    }
                    None => {
                        removed_weight = entry.in_flight_leases.iter().fold(0u32, |sum, lease| {
                            sum.saturating_add(lease.weight_units.max(1))
                        });
                        entry.in_flight_leases.clear();
                    }
                }
                cleared = before.saturating_sub(entry.in_flight_leases.len());
                if cleared > 0 {
                    entry.in_flight_requests =
                        entry.in_flight_requests.saturating_sub(removed_weight);
                }
            }
        }
        if cleared > 0 {
            self.notify_dispatch_state_changed();
        }
        cleared
    }

    async fn wait_for_dispatch_capacity(
        &self,
        wait_for: Option<StdDuration>,
        max_wait_remaining: Option<StdDuration>,
        capacity_waiter: &mut CapacityWaiter,
    ) {
        let fallback = if self.redis_store.is_some() {
            StdDuration::from_secs(1)
        } else {
            StdDuration::from_secs(CONCURRENCY_WAIT_WAKEUP_SECS)
        };
        let mut wakeup = wait_for.unwrap_or(fallback).min(fallback);
        if let Some(remaining) = max_wait_remaining {
            wakeup = wakeup.min(remaining);
        }
        if wakeup.is_zero() {
            return;
        }
        let _ = tokio::time::timeout(wakeup, capacity_waiter.wait_for_change()).await;
        let scheduler_refresh_result = if self.redis_store.is_some() {
            self.refresh_scheduler_state_from_redis()
        } else {
            Ok(())
        };
        if let Err(err) = scheduler_refresh_result {
            tracing::debug!("调度等待唤醒后同步 Redis 并发状态失败: {}", err);
        }
    }

    async fn sleep_for_scheduler_redis_recovery(
        &self,
        wait_for: StdDuration,
        max_wait_remaining: Option<StdDuration>,
    ) {
        let mut wakeup = wait_for;
        if let Some(remaining) = max_wait_remaining {
            wakeup = wakeup.min(remaining);
        }
        if wakeup.is_zero() || self.stopping.load(Ordering::Acquire) {
            return;
        }
        // Also wake on a scheduler state change: `begin_shutdown` signals one, and this wait
        // can last up to 30 s, longer than the shutdown drain.
        let mut waiter = self.capacity_signal.register();
        let stopped = async {
            loop {
                waiter.wait_for_change().await;
                if self.stopping.load(Ordering::Acquire) {
                    return;
                }
            }
        };
        let _ = tokio::time::timeout(wakeup, stopped).await;
        drop(waiter);
        let scheduler_refresh_result = if self.redis_store.is_some() {
            self.refresh_scheduler_state_from_redis()
        } else {
            Ok(())
        };
        if let Err(err) = scheduler_refresh_result {
            tracing::debug!("Redis 调度协调恢复等待后同步并发状态失败: {}", err);
        }
    }

    async fn renew_dispatch_queue_lease_if_needed(
        &self,
        queue_guard: &mut Option<DispatchQueueGuard>,
    ) -> anyhow::Result<()> {
        let Some(guard) = queue_guard.as_mut() else {
            return Ok(());
        };
        #[cfg(test)]
        if self
            .redis_store
            .as_ref()
            .is_some_and(|store| store.scheduler_queue_test_forces_renewal())
        {
            guard.make_queue_renewal_due_for_test();
        }
        if self.redis_store.is_none() || !guard.redis_renewal_is_due() {
            return Ok(());
        }
        match self
            .await_scheduler_redis_hot_outcome(
                "续期 Redis 调度排队 lease",
                || {},
                guard.renew_if_needed(),
            )
            .await
        {
            SchedulerRedisHotOutcome::Completed(()) => Ok(()),
            _ if self.redis_coordination_is_single_instance() => Ok(()),
            SchedulerRedisHotOutcome::LocalSchedulerOverloaded => local_scheduler_bail!(
                LocalSchedulerErrorKind::CapacityUnavailable,
                "本地账号调度容量暂不可用（本地 scheduler admission 已饱和）"
            ),
            SchedulerRedisHotOutcome::Skipped => local_scheduler_bail!(
                LocalSchedulerErrorKind::CapacityUnavailable,
                "本地账号调度容量暂不可用（Redis 调度协调状态不可用，retry_after_secs={}）",
                self.scheduler_redis_retry_after_secs()
            ),
            SchedulerRedisHotOutcome::Failed { .. } => local_scheduler_bail!(
                LocalSchedulerErrorKind::CapacityUnavailable,
                "本地账号调度容量暂不可用（Redis 调度协调状态不可用，retry_after_secs={}）",
                self.scheduler_redis_retry_after_secs()
            ),
        }
    }

    /// Queue limit for one dispatch: `0` (no limit) for a retry, see [`DispatchAdmission::Retry`].
    fn dispatch_queue_limit(&self, admission: DispatchAdmission) -> u32 {
        match admission {
            DispatchAdmission::New => self.max_queued_requests(),
            DispatchAdmission::Retry => 0,
        }
    }

    async fn try_enter_dispatch_queue(
        &self,
        max_wait: Option<StdDuration>,
        admission: DispatchAdmission,
    ) -> anyhow::Result<Option<DispatchQueueGuard>> {
        let max_queued = self.dispatch_queue_limit(admission);
        if !self.try_enter_local_dispatch_queue(max_queued) {
            return Ok(None);
        }
        let lease_policy = dispatch_queue_lease_policy(max_wait);
        if let Some(redis) = &self.redis_store {
            let redis = redis.clone();
            let lease_id = uuid::Uuid::new_v4().to_string();
            let acquire_lease_id = lease_id.clone();
            let Some(release_dispatcher) =
                self.scheduler_redis_release_dispatcher.as_ref().cloned()
            else {
                self.queued_requests.fetch_sub(1, Ordering::AcqRel);
                local_scheduler_bail!(
                    LocalSchedulerErrorKind::CapacityUnavailable,
                    "本地账号调度容量暂不可用（release reconciliation 未初始化）"
                );
            };
            let Some(release_reservation) = release_dispatcher.try_reserve() else {
                self.queued_requests.fetch_sub(1, Ordering::AcqRel);
                local_scheduler_bail!(
                    LocalSchedulerErrorKind::CapacityUnavailable,
                    "本地账号调度容量暂不可用（release reconciliation 已饱和）"
                );
            };
            let mut guard = DispatchQueueGuard::new(
                self.redis_store.clone(),
                Some(release_dispatcher),
                Some(release_reservation),
                self.queued_requests.clone(),
                Some(lease_id),
                lease_policy.ttl_secs,
                lease_policy.renewal_required,
            );
            match self
                .await_scheduler_redis_hot_outcome(
                    "占用 Redis 调度排队名额",
                    || guard.arm_redis_commit_unknown(),
                    async move {
                        redis
                            .try_enter_dispatch_queue(
                                &acquire_lease_id,
                                max_queued,
                                lease_policy.ttl_secs,
                            )
                            .await
                    },
                )
                .await
            {
                SchedulerRedisHotOutcome::Completed(true) => {
                    guard.confirm_redis_acquired();
                    return Ok(Some(guard));
                }
                SchedulerRedisHotOutcome::Completed(false) => {
                    guard.confirm_redis_not_acquired();
                    drop(guard);
                    return Ok(None);
                }
                SchedulerRedisHotOutcome::Failed { commit_unknown } => {
                    if !commit_unknown {
                        guard.confirm_redis_not_acquired();
                    }
                    // The queue is only a waiting room: on a single instance the local count
                    // already enforces the limit, so wait in it without the Redis lease (a
                    // commit-unknown one is still released when this guard drops).
                    if self.redis_coordination_is_single_instance() {
                        self.note_local_dispatch_without_redis("占用 Redis 调度排队名额");
                        return Ok(Some(guard));
                    }
                    drop(guard);
                    local_scheduler_bail!(
                        LocalSchedulerErrorKind::CapacityUnavailable,
                        "本地账号调度容量暂不可用（Redis 调度协调状态不可用，retry_after_secs={}）",
                        self.scheduler_redis_retry_after_secs()
                    );
                }
                SchedulerRedisHotOutcome::Skipped => {
                    guard.confirm_redis_not_acquired();
                    if self.redis_coordination_is_single_instance() {
                        self.note_local_dispatch_without_redis("占用 Redis 调度排队名额");
                        return Ok(Some(guard));
                    }
                    drop(guard);
                    local_scheduler_bail!(
                        LocalSchedulerErrorKind::CapacityUnavailable,
                        "本地账号调度容量暂不可用（Redis 调度协调状态不可用，retry_after_secs={}）",
                        self.scheduler_redis_retry_after_secs()
                    );
                }
                SchedulerRedisHotOutcome::LocalSchedulerOverloaded => {
                    guard.confirm_redis_not_acquired();
                    drop(guard);
                    local_scheduler_bail!(
                        LocalSchedulerErrorKind::CapacityUnavailable,
                        "本地账号调度容量暂不可用（本地 scheduler admission 已饱和）"
                    );
                }
            }
        }
        Ok(Some(DispatchQueueGuard::new(
            None,
            None,
            None,
            self.queued_requests.clone(),
            None,
            lease_policy.ttl_secs,
            lease_policy.renewal_required,
        )))
    }

    fn try_enter_local_only_dispatch_queue(
        &self,
        max_wait: Option<StdDuration>,
        admission: DispatchAdmission,
    ) -> Option<DispatchQueueGuard> {
        let max_queued = self.dispatch_queue_limit(admission);
        if !self.try_enter_local_dispatch_queue(max_queued) {
            return None;
        }
        let lease_policy = dispatch_queue_lease_policy(max_wait);
        Some(DispatchQueueGuard::new(
            None,
            None,
            None,
            self.queued_requests.clone(),
            None,
            lease_policy.ttl_secs,
            lease_policy.renewal_required,
        ))
    }

    fn global_capacity_state(&self) -> SchedulerGlobalCapacityState {
        self.local_global_capacity_state()
    }

    fn dispatch_max_wait(&self, acquire_mode: AcquireMode) -> Option<StdDuration> {
        if let Some(max_wait) = acquire_mode.max_wait_override() {
            return Some(max_wait);
        }
        let secs = self.config.read().credential_dispatch_max_wait_secs;
        (secs > 0).then(|| StdDuration::from_secs(secs))
    }

    fn dispatch_wait_exceeded(
        &self,
        max_wait: Option<StdDuration>,
        started_at: Instant,
        now: Instant,
    ) -> Option<(StdDuration, StdDuration)> {
        let max_wait = max_wait?;
        let waited = now.saturating_duration_since(started_at);
        (waited >= max_wait).then_some((waited, max_wait))
    }

    fn dispatch_wait_remaining(
        &self,
        max_wait: Option<StdDuration>,
        started_at: Instant,
        now: Instant,
    ) -> Option<StdDuration> {
        let max_wait = max_wait?;
        Some(max_wait.saturating_sub(now.saturating_duration_since(started_at)))
    }

    /// 判断排除当前凭据后，本次请求是否还有其他可用凭据可 fallback。
    pub fn has_alternate_usable_credential(
        &self,
        model: Option<&str>,
        excluded_ids: &HashSet<u64>,
        current_id: u64,
    ) -> bool {
        if let Err(err) = self.refresh_scheduler_state_from_redis() {
            tracing::warn!("判断备选凭据前同步 Redis 调度状态失败: {}", err);
            return false;
        }
        self.has_alternate_usable_credential_from_current_state(model, excluded_ids, current_id)
    }

    /// Whether a request whose attempt on `current_id` just failed upstream has another
    /// credential to retry on, from the local state only (no storage round trip on the failure
    /// path).
    ///
    /// A request that may wait for capacity can retry on a credential that is merely busy: its
    /// next dispatch queues for that slot like any other request (see
    /// [`DispatchAdmission::Retry`]). Requiring a free slot right now would turn every upstream
    /// error under load into a client error. Credentials cooling down, RPM-limited, disabled or
    /// behind an unavailable proxy are no target either way. A fail-fast request cannot queue,
    /// so it still needs a free slot.
    pub fn has_alternate_retry_target_cached(
        &self,
        model: Option<&str>,
        excluded_ids: &HashSet<u64>,
        current_id: u64,
        waits_for_capacity: bool,
    ) -> bool {
        if !waits_for_capacity {
            return self.has_alternate_usable_credential_from_current_state(
                model,
                excluded_ids,
                current_id,
            );
        }
        let mut entries = self.entries.lock();
        let now = Instant::now();
        let (global_rpm, tiers, jitter) = {
            let config = self.config.read();
            (
                config.credential_rpm.unwrap_or(0),
                config.subscription_model_lists.clone(),
                config.scheduling_jitter.band(),
            )
        };
        if self.redis_store.is_none() {
            refresh_local_selection_windows_locked(&mut entries, now);
        }
        let proxy_resources = self.proxy_resources.lock();
        entries.iter().any(|entry| {
            entry.id != current_id
                && !excluded_ids.contains(&entry.id)
                && credential_is_temporarily_available(
                    &proxy_resources,
                    entry,
                    model,
                    now,
                    global_rpm,
                    &tiers,
                    jitter,
                )
        })
    }

    /// 判断当前本机内存态中是否还有其他可调度凭据。
    ///
    /// 这个方法不触发 Redis/PgSQL 同步，用于上游瞬态失败后的当前请求 retry
    /// 决策，避免失败路径为了换账号再增加一次存储热路径等待。
    pub fn has_alternate_usable_credential_cached(
        &self,
        model: Option<&str>,
        excluded_ids: &HashSet<u64>,
        current_id: u64,
    ) -> bool {
        self.has_alternate_usable_credential_from_current_state(model, excluded_ids, current_id)
    }

    /// 汇总当前可用凭据（未禁用、未被额度快照拦截）明确列出的模型目录。
    ///
    /// 只要有一个可用凭据目录为空（未发现或发现失败），就无法断言"所有可用账号都不支持"，
    /// 返回 `None`；没有可用凭据时同样返回 `None`。
    /// Enabled accounts whose model lists (own list, else subscription tier list) allow `model`;
    /// an account with neither list is not restricted and counts too.
    pub fn enabled_credentials_serving_model(&self, model: &str) -> usize {
        let tier_lists = self.config.read().subscription_model_lists.clone();
        self.entries
            .lock()
            .iter()
            .filter(|entry| !entry.disabled)
            .filter(|entry| {
                entry
                    .credentials
                    .supports_model_with_tier_lists(&[Some(model)], &tier_lists)
            })
            .count()
    }

    pub fn usable_explicit_model_catalog(&self) -> Option<Vec<String>> {
        let entries = self.entries.lock();
        let mut catalog = Vec::new();
        // Called on every request; with hundreds of API-key accounts a `Vec::contains` dedupe
        // was accounts x models^2 string comparisons under the entries lock.
        let mut seen = HashSet::new();
        let mut any_usable = false;
        for entry in entries
            .iter()
            .filter(|entry| !entry.disabled && !entry.account_quota_blocked())
        {
            if entry.credentials.model_filter_mode
                == crate::model::model_support::ModelFilterMode::Denylist
                || entry.credentials.supported_models.is_empty()
            {
                return None;
            }
            any_usable = true;
            for model in &entry.credentials.supported_models {
                if seen.insert(model.as_str()) {
                    catalog.push(model.clone());
                }
            }
        }
        any_usable.then_some(catalog)
    }

    pub(crate) fn forced_target_overrides(&self) -> HashMap<u64, Option<String>> {
        self.entries
            .lock()
            .iter()
            .map(|entry| (entry.id, entry.credentials.forced_target_model.clone()))
            .collect()
    }

    pub(crate) fn select_forced_target(
        &self,
        targets: &HashMap<u64, crate::model::forced_model_mapping::ForcedCredentialTarget>,
        failed_models: &HashSet<String>,
        route: &str,
        session_id: Option<&str>,
        only_dispatchable: bool,
    ) -> Option<(String, HashSet<u64>)> {
        let config = self.runtime_config_snapshot();
        let sessions = self.active_bound_session_counts();
        let mode = *self.load_balancing_mode.lock();
        let bound_id = session_id.and_then(|id| self.bound_credential_id(id));
        let entries = self.entries.lock();
        let proxies = self.proxy_resources.lock();
        let now = Instant::now();
        let explicitly_supports = |entry: &CredentialEntry, model: &str| {
            let credential = &entry.credentials;
            let verified = credential
                .verified_model_catalog_expires_at_ms
                .is_some_and(|until| until > Utc::now().timestamp_millis())
                && credential
                    .verified_model_catalog
                    .as_ref()
                    .is_some_and(|catalog| {
                        !catalog.is_empty()
                            && crate::model::model_support::model_is_supported_by_list(
                                catalog,
                                &[Some(model)],
                            )
                    });
            verified
                || (credential.model_filter_mode
                    == crate::model::model_support::ModelFilterMode::Allowlist
                    && !credential.supported_models.is_empty()
                    && credential.supports_model(&[Some(model)]))
        };
        let eligible: Vec<_> = entries
            .iter()
            .filter(|entry| {
                let Some(target) = targets.get(&entry.id) else {
                    return false;
                };
                !failed_models.contains(&target.model)
                    && entry.credentials.allows_route(route)
                    && (!target.require_explicit_support
                        || explicitly_supports(entry, &target.model))
                    && credential_is_dispatch_candidate(
                        &proxies,
                        entry,
                        Some(&target.model),
                        &HashSet::new(),
                        &config.subscription_model_lists,
                    )
            })
            .collect();
        let eligible_ids: HashSet<_> = eligible.iter().map(|entry| entry.id).collect();
        let dispatchable: Vec<_> = eligible
            .iter()
            .copied()
            .filter(|entry| {
                let target = &targets[&entry.id];
                credential_is_dispatchable(
                    &proxies,
                    entry,
                    Some(&target.model),
                    now,
                    config.credential_max_concurrent_requests,
                    config.credential_rpm.unwrap_or(0),
                    1,
                    &config.subscription_model_lists,
                    config.scheduling_jitter.band(),
                )
            })
            .collect();
        let mut available = if dispatchable.is_empty() && !only_dispatchable {
            eligible
        } else {
            dispatchable
        };
        let rank = available
            .iter()
            .map(|entry| targets[&entry.id].rank)
            .min()?;
        available.retain(|entry| targets[&entry.id].rank == rank);
        let selected = super::selection::select_mapped_candidate(
            mode,
            available.clone(),
            |entry| Some(targets[&entry.id].model.as_str()),
            Utc::now().timestamp_millis(),
            &config,
            &sessions,
        )?;
        let selected = bound_id
            .and_then(|id| available.iter().copied().find(|entry| entry.id == id))
            .filter(|entry| {
                let model = Some(targets[&entry.id].model.as_str());
                let resume = (config.credential_degrade_suspend_score
                    * config.credential_degrade_resume_ratio.clamp(0.0, 1.0))
                .max(0.0);
                let degraded = config.credential_degrade_enabled
                    && resume > 0.0
                    && degrade::is_suspended(
                        &entry.degrade_scores,
                        model,
                        Utc::now().timestamp_millis(),
                        config.credential_degrade_half_life_secs.max(1) as f64 * 1000.0,
                        resume,
                    );
                entry.warmup_remaining == 0
                    && !degraded
                    && !super::selection::StickyTier::of(&selected.credentials).is_better_than(
                        super::selection::StickyTier::of(&entry.credentials),
                        mode.fills_priority_tiers_in_order(),
                    )
            })
            .unwrap_or(selected);
        let model = targets[&selected.id].model.clone();
        let ids = targets
            .iter()
            .filter(|(id, target)| {
                eligible_ids.contains(id) && target.model == model && target.rank == rank
            })
            .map(|(id, _)| *id)
            .collect();
        Some((model, ids))
    }

    /// 判断当前本机内存态中是否还有其他"模型目录明确列出该模型"的可调度凭据。
    ///
    /// 目录为空的凭据不算：它们只是"未知是否支持"，不能作为 invalid-model 换号的依据。
    pub fn has_alternate_catalog_listed_credential_cached(
        &self,
        model: Option<&str>,
        excluded_ids: &HashSet<u64>,
        current_id: u64,
    ) -> bool {
        let mut entries = self.entries.lock();
        let now = Instant::now();
        let config = self.runtime_config_snapshot();
        let max_concurrent_requests = config.credential_max_concurrent_requests;
        let global_rpm = config.credential_rpm.unwrap_or(0);
        if self.redis_store.is_none() {
            refresh_local_selection_windows_locked(&mut entries, now);
        }
        let proxy_resources = self.proxy_resources.lock();
        entries.iter().any(|entry| {
            entry.id != current_id
                && !excluded_ids.contains(&entry.id)
                && credential_catalog_lists_model(entry, model)
                && credential_is_dispatchable(
                    &proxy_resources,
                    entry,
                    model,
                    now,
                    max_concurrent_requests,
                    global_rpm,
                    1,
                    &config.subscription_model_lists,
                    config.scheduling_jitter.band(),
                )
        })
    }

    /// Returns whether the selected credential is currently blocked by a fresh account-balance
    /// snapshot. This is intentionally separate from `disabled`: the derived guard must not
    /// overwrite an Admin/runtime disable or its persisted generation.
    pub fn is_credential_account_quota_blocked(&self, id: u64) -> bool {
        self.entries
            .lock()
            .iter()
            .find(|entry| entry.id == id)
            .is_some_and(|entry| entry.account_quota_blocked())
    }

    fn has_alternate_usable_credential_from_current_state(
        &self,
        model: Option<&str>,
        excluded_ids: &HashSet<u64>,
        current_id: u64,
    ) -> bool {
        let mut entries = self.entries.lock();
        let now = Instant::now();
        let config = self.runtime_config_snapshot();
        let max_concurrent_requests = config.credential_max_concurrent_requests;
        let global_rpm = config.credential_rpm.unwrap_or(0);
        if self.redis_store.is_none() {
            refresh_local_selection_windows_locked(&mut entries, now);
        }
        let proxy_resources = self.proxy_resources.lock();
        entries.iter().any(|entry| {
            entry.id != current_id
                && !excluded_ids.contains(&entry.id)
                && credential_is_dispatchable(
                    &proxy_resources,
                    entry,
                    model,
                    now,
                    max_concurrent_requests,
                    global_rpm,
                    1,
                    &config.subscription_model_lists,
                    config.scheduling_jitter.band(),
                )
        })
    }

    /// After losing a slot race the request re-selects with the same rule as its first pick:
    /// any other credential that can take it right now is a valid alternative, including one
    /// in the next priority or Fast tier. Waiting is only right when nothing else is free.
    fn has_alternate_dispatchable_credential_for_slot_race(
        &self,
        model: Option<&str>,
        excluded_ids: &HashSet<u64>,
        current_id: u64,
        request_weight_units: u32,
    ) -> bool {
        let mut entries = self.entries.lock();
        let now = Instant::now();
        let (max_concurrent_requests, global_rpm, tiers, jitter) = {
            let config = self.config.read();
            (
                config.credential_max_concurrent_requests,
                config.credential_rpm.unwrap_or(0),
                config.subscription_model_lists.clone(),
                config.scheduling_jitter.band(),
            )
        };
        if self.redis_store.is_none() {
            refresh_local_selection_windows_locked(&mut entries, now);
        }
        let proxy_resources = self.proxy_resources.lock();
        entries.iter().any(|entry| {
            entry.id != current_id
                && !excluded_ids.contains(&entry.id)
                && credential_is_dispatchable(
                    &proxy_resources,
                    entry,
                    model,
                    now,
                    max_concurrent_requests,
                    global_rpm,
                    request_weight_units,
                    &tiers,
                    jitter,
                )
        })
    }

    /// Decides whether a sticky session bound to a less preferred tier should move up on this
    /// request.
    ///
    /// A credential is "better" than the bound one when its Fast value is higher, or, in
    /// priority mode, when it has the same Fast value and a lower priority value. Moving is only
    /// allowed when such a credential can take the request right now (all dispatch safety rules,
    /// including its concurrency limit), and at most one session per
    /// `TIER_STICKY_MIGRATION_INTERVAL` moves on this instance, so a freed tier is refilled
    /// gradually instead of all bound sessions jumping at once. Otherwise the session stays on
    /// its bound credential as before.
    fn should_migrate_sticky_to_better_tier(
        &self,
        bound: StickyTier,
        model: Option<&str>,
        excluded_ids: &HashSet<u64>,
        request_weight_units: u32,
    ) -> bool {
        let compare_priority = self
            .load_balancing_mode
            .lock()
            .fills_priority_tiers_in_order();
        let has_better_tier = {
            let entries = self.entries.lock();
            // A warming credential does not pull bound sessions up: they would not bind to it
            // (see `credential_accepts_session_binding`), so the move would only cost the session
            // its bound credential for one request. Sessions move once the credential is ready.
            let is_better = |entry: &CredentialEntry| {
                entry.warmup_remaining == 0
                    && StickyTier::of(&entry.credentials).is_better_than(bound, compare_priority)
            };
            if !entries.iter().any(&is_better) {
                return false;
            }
            let proxy_resources = self.proxy_resources.lock();
            let now = Instant::now();
            let config = self.config.read();
            let global_in_flight = entries
                .iter()
                .map(|entry| entry.in_flight_requests)
                .sum::<u32>();
            global_has_concurrency_capacity(
                global_in_flight,
                config.dispatch_global_max_concurrent_requests,
                request_weight_units,
            ) && entries.iter().any(|entry| {
                is_better(entry)
                    && !excluded_ids.contains(&entry.id)
                    && credential_is_dispatchable(
                        &proxy_resources,
                        entry,
                        model,
                        now,
                        config.credential_max_concurrent_requests,
                        config.credential_rpm.unwrap_or(0),
                        request_weight_units,
                        &config.subscription_model_lists,
                        config.scheduling_jitter.band(),
                    )
            })
        };
        if !has_better_tier {
            return false;
        }
        let now = Instant::now();
        let mut last = self.tier_sticky_migration_last.lock();
        if last.is_some_and(|at| now.saturating_duration_since(at) < TIER_STICKY_MIGRATION_INTERVAL)
        {
            return false;
        }
        *last = Some(now);
        true
    }

    fn exclude_credentials_requiring_refresh(&self, excluded_ids: &mut HashSet<u64>) -> usize {
        let entries = self.entries.lock();
        let before = excluded_ids.len();
        for entry in entries.iter() {
            if !entry.credentials.is_api_key_credential() && is_token_expired(&entry.credentials) {
                excluded_ids.insert(entry.id);
            }
        }
        excluded_ids.len().saturating_sub(before)
    }

    fn has_usable_credential_excluding_from_current_state(
        &self,
        model: Option<&str>,
        excluded_ids: &HashSet<u64>,
    ) -> bool {
        let tiers = self.config.read().subscription_model_lists.clone();
        let entries = self.entries.lock();
        let proxy_resources = self.proxy_resources.lock();
        entries.iter().any(|entry| {
            credential_is_dispatch_candidate(&proxy_resources, entry, model, excluded_ids, &tiers)
        })
    }

    fn normalize_health_neutral_refresh_error(
        &self,
        error: anyhow::Error,
        model: Option<&str>,
        refresh_failed_ids: Vec<u64>,
    ) -> anyhow::Error {
        let Some(failure) = error.downcast_ref::<RefreshFailure>() else {
            return error;
        };
        // Account health is handled by the refresh owner. This only describes the
        // request that exhausted its candidates, including health-neutral failures.
        let kind = if !refresh_failure_requires_health_action(failure) {
            LocalSchedulerErrorKind::TokenUnavailable
        } else {
            let entries = self.entries.lock();
            let tiers = self.config.read().subscription_model_lists.clone();
            let any_enabled = entries.iter().any(|entry| !entry.disabled);
            let any_model_compatible = entries
                .iter()
                .any(|entry| credential_is_usable_for_model(entry, model, &tiers));
            if !any_enabled {
                LocalSchedulerErrorKind::AllDisabled
            } else if !any_model_compatible {
                LocalSchedulerErrorKind::NoModelCompatible
            } else {
                LocalSchedulerErrorKind::AllCoolingDown
            }
        };
        let message = match kind {
            LocalSchedulerErrorKind::AllDisabled => {
                format!("所有账号均已禁用（Token 刷新失败已排除）: {error}")
            }
            LocalSchedulerErrorKind::NoModelCompatible => {
                format!("没有支持当前模型的可用账号（Token 刷新失败已排除）: {error}")
            }
            LocalSchedulerErrorKind::TokenUnavailable => error.to_string(),
            _ => format!("所有可用账号均处于上游临时冷却（Token 刷新失败已排除）: {error}"),
        };
        let mut scheduler = LocalSchedulerError::new(kind, message);
        scheduler.refresh_failed_ids = refresh_failed_ids;
        error.context(scheduler)
    }

    /// 根据负载均衡模式选择下一个凭据，并排除本次请求已临时失败的凭据。
    fn select_next_credential_excluding(
        &self,
        model: Option<&str>,
        excluded_ids: &HashSet<u64>,
        request_weight_units: u32,
        admission: DispatchAdmission,
    ) -> Option<(u64, KiroCredentials)> {
        if let Err(err) = self.refresh_scheduler_state_from_redis() {
            tracing::warn!("选择凭据前同步 Redis 调度状态失败: {}", err);
            return None;
        }
        let bound_sessions = self.active_bound_session_counts();
        let mut entries = self.entries.lock();
        let now = Instant::now();
        // 预热配额读近 5 分钟选中数。没有 Redis 时本地窗口只在账号被选中时裁剪：一个暂时
        // 超额、随后不再被选中的预热账号，计数会一直停在旧值，配额永远放不开。
        // 有预热账号时先统一裁剪一次（有 Redis 时由同步刷新）。
        if self.redis_store.is_none() && entries.iter().any(|entry| entry.warmup_remaining > 0) {
            refresh_local_selection_windows_locked(&mut entries, now);
        }
        let proxy_resources = self.proxy_resources.lock();
        let config = self.runtime_config_snapshot();
        let max_concurrent_requests = config.credential_max_concurrent_requests;
        let global_rpm = config.credential_rpm.unwrap_or(0);
        let global_in_flight = entries
            .iter()
            .map(|entry| entry.in_flight_requests)
            .sum::<u32>();
        let global_has_capacity = global_has_concurrency_capacity(
            global_in_flight,
            config.dispatch_global_max_concurrent_requests,
            request_weight_units,
        );

        if !global_has_capacity {
            return None;
        }
        let dispatchable = entries
            .iter()
            .filter(|entry| {
                !excluded_ids.contains(&entry.id)
                    && credential_is_dispatchable(
                        &proxy_resources,
                        entry,
                        model,
                        now,
                        max_concurrent_requests,
                        global_rpm,
                        request_weight_units,
                        &config.subscription_model_lists,
                        config.scheduling_jitter.band(),
                    )
            })
            .collect::<Vec<_>>();
        let select = match admission {
            DispatchAdmission::New => select_candidate,
            DispatchAdmission::Retry => super::selection::select_retry_candidate,
        };
        let mode = *self.load_balancing_mode.lock();
        let selection = select(
            mode,
            dispatchable,
            model,
            Utc::now().timestamp_millis(),
            &config,
            &bound_sessions,
        )?;
        Some((selection.id, selection.credentials.clone()))
    }

    /// 会话能否绑定到 `credential_id`。
    ///
    /// 绑定会把整段会话的后续请求都送到同一个账号，绕过按请求计算的预热配额，所以预热中的
    /// 账号对绑定也按同一比例限量：它的活跃绑定会话数要低于「就绪账号（未禁用、支持该模型、
    /// 不在预热）的平均活跃绑定会话数 × 预热权重」。超出时请求照常转发，只是不绑定，会话的
    /// 下一次请求重新选号。
    ///
    /// 权重与请求配额一样受 [`warmup_weight_floor`] 兜底：全局容量配置变更会把所有账号重新
    /// 打回预热，最先完成预热的少数账号不能因此独占新会话绑定。没有就绪账号时照常绑定。
    fn credential_accepts_session_binding(&self, credential_id: u64, model: Option<&str>) -> bool {
        let config = self.runtime_config_snapshot();
        let bound_sessions = self.active_bound_session_counts();
        let entries = self.entries.lock();
        let Some(entry) = entries.iter().find(|entry| entry.id == credential_id) else {
            return true;
        };
        if entry.warmup_remaining == 0 {
            return true;
        }
        let bound = |id: u64| bound_sessions.get(&id).copied().unwrap_or(0) as u64;
        let (ready_count, warming_count, ready_bound) = entries
            .iter()
            .filter(|entry| {
                credential_is_usable_for_model(entry, model, &config.subscription_model_lists)
            })
            .fold((0usize, 0usize, 0u64), |(ready, warming, total), entry| {
                if entry.warmup_remaining == 0 {
                    (ready + 1, warming, total + bound(entry.id))
                } else {
                    (ready, warming + 1, total)
                }
            });
        if ready_count == 0 {
            return true;
        }
        let weight = effective_warmup_weight(
            &config,
            entry.warmup_remaining,
            warmup_weight_floor(ready_count, warming_count.max(1)),
        );
        let average_ready_bound = ready_bound as f64 / ready_count as f64;
        (bound(credential_id) as f64) < weight * average_ready_bound
    }

    /// Sessions bound to each credential that sent a request in the last
    /// `ACTIVE_SESSION_WINDOW_SECS`. Counts come from this instance's binding cache, so with
    /// several instances each one evens out the sessions it serves.
    fn active_bound_session_counts(&self) -> BoundSessionCounts {
        let now = Instant::now();
        if let Some((computed_at, counts)) = self.bound_session_counts.lock().as_ref() {
            if now.saturating_duration_since(*computed_at) < BOUND_SESSION_COUNT_CACHE_TTL {
                return counts.clone();
            }
        }
        let cutoff = Utc::now() - chrono::Duration::seconds(ACTIVE_SESSION_WINDOW_SECS);
        let mut counts = HashMap::new();
        for binding in self.session_bindings.lock().values() {
            if binding.last_used_at >= cutoff {
                *counts.entry(binding.credential_id).or_insert(0u32) += 1;
            }
        }
        let counts = Arc::new(counts);
        *self.bound_session_counts.lock() = Some((now, counts.clone()));
        counts
    }

    fn invalidate_bound_session_counts(&self) {
        self.bound_session_counts.lock().take();
    }

    /// Whether `session_id` already has `credentialSessionMaxConcurrentRequests` requests in
    /// flight on `credential_id`. `0` means the credential's own limit applies, which the
    /// regular slot reservation already enforces.
    fn session_at_concurrency_limit(&self, session_id: &str, credential_id: u64) -> bool {
        let limit = self
            .config
            .read()
            .credential_session_max_concurrent_requests;
        limit > 0
            && session_in_flight_on(&self.session_concurrency, session_id, credential_id) >= limit
    }

    fn get_bound_credential(
        &self,
        bound_id: u64,
        model: Option<&str>,
        excluded_ids: &HashSet<u64>,
    ) -> Option<(u64, KiroCredentials)> {
        if excluded_ids.contains(&bound_id) {
            return None;
        }

        let (global_rpm, tiers, jitter) = {
            let config = self.config.read();
            (
                config.credential_rpm.unwrap_or(0),
                config.subscription_model_lists.clone(),
                config.scheduling_jitter.band(),
            )
        };
        let entries = self.entries.lock();
        let proxy_resources = self.proxy_resources.lock();
        let now = Instant::now();
        let (max_concurrent_requests, degrade_enabled, degrade_resume_score, degrade_half_life_ms) = {
            let config = self.config.read();
            (
                config.credential_max_concurrent_requests,
                config.credential_degrade_enabled,
                (config.credential_degrade_suspend_score
                    * config.credential_degrade_resume_ratio.clamp(0.0, 1.0))
                .max(0.0),
                (config.credential_degrade_half_life_secs.max(1) as f64) * 1000.0,
            )
        };
        let now_ms = Utc::now().timestamp_millis();
        let is_degraded = |entry: &CredentialEntry| {
            degrade_enabled
                && degrade_resume_score > 0.0
                && degrade::is_suspended(
                    &entry.degrade_scores,
                    model,
                    now_ms,
                    degrade_half_life_ms,
                    degrade_resume_score,
                )
        };
        // 绑定的账号已经劣化：只有当别处确实有健康且可调度的账号时才换出去。
        // 没有健康候选时继续用绑定的账号，避免为了质量把会话推进排队。
        let bound_is_degraded = entries
            .iter()
            .find(|entry| entry.id == bound_id)
            .is_some_and(&is_degraded);
        if bound_is_degraded {
            let has_healthy_alternative = entries.iter().any(|entry| {
                entry.id != bound_id
                    && !excluded_ids.contains(&entry.id)
                    && !is_degraded(entry)
                    && credential_is_dispatchable(
                        &proxy_resources,
                        entry,
                        model,
                        now,
                        max_concurrent_requests,
                        global_rpm,
                        1,
                        &tiers,
                        jitter,
                    )
            });
            if has_healthy_alternative {
                return None;
            }
        }
        entries
            .iter()
            .find(|e| {
                e.id == bound_id
                    && credential_is_temporarily_available(
                        &proxy_resources,
                        e,
                        model,
                        now,
                        global_rpm,
                        &tiers,
                        jitter,
                    )
            })
            .map(|e| (e.id, e.credentials.clone()))
    }

    fn bound_credential_is_capacity_blocked(
        &self,
        bound_id: u64,
        model: Option<&str>,
        excluded_ids: &HashSet<u64>,
        request_weight_units: u32,
    ) -> bool {
        if excluded_ids.contains(&bound_id) {
            return false;
        }

        let entries = self.entries.lock();
        let proxy_resources = self.proxy_resources.lock();
        let config = self.config.read();
        let Some(entry) = entries.iter().find(|entry| entry.id == bound_id) else {
            return false;
        };
        if !credential_is_usable_for_model(entry, model, &config.subscription_model_lists)
            || !credential_proxy_is_dispatchable(&entry.credentials, &proxy_resources)
        {
            return false;
        }
        let now = Instant::now();
        let global_rpm = config.credential_rpm.unwrap_or(0);
        if entry_cooldown_remaining(entry, model, now).is_some()
            || entry_rate_limit_remaining(entry, global_rpm, now, config.scheduling_jitter.band())
                .is_some()
        {
            return false;
        }

        let effective_max = effective_max_concurrent_requests(
            entry,
            config.credential_max_concurrent_requests,
            config.scheduling_jitter.band(),
        );
        let lease_weight_units = effective_weight_for_limit(
            effective_weight_for_limit(request_weight_units, effective_max),
            config.dispatch_global_max_concurrent_requests,
        );
        let global_in_flight = entries
            .iter()
            .map(|entry| entry.in_flight_requests)
            .sum::<u32>();
        !entry_has_concurrency_capacity(
            entry,
            config.credential_max_concurrent_requests,
            lease_weight_units,
            config.scheduling_jitter.band(),
        ) || !global_has_concurrency_capacity(
            global_in_flight,
            config.dispatch_global_max_concurrent_requests,
            lease_weight_units,
        )
    }

    async fn bound_credential_id_for_request(&self, session_id: &str) -> Option<u64> {
        #[cfg(test)]
        self.request_binding_snapshot_reads
            .fetch_add(1, Ordering::AcqRel);
        if let Some(redis) = &self.redis_store {
            let redis = redis.clone();
            let session_id_owned = session_id.to_string();
            if let Some(binding) = self
                .await_scheduler_redis_affinity("读取 Redis 会话绑定", async move {
                    redis.get_session_binding(&session_id_owned).await
                })
                .await
            {
                cache_sticky_redis_binding(&self.session_bindings, session_id, binding);
            }
        }
        sticky_bound_credential_id(&self.session_bindings, session_id)
    }

    #[allow(dead_code)]
    fn bound_credential_id(&self, session_id: &str) -> Option<u64> {
        if let Some(redis) = &self.redis_store {
            let redis = redis.clone();
            let session_id_owned = session_id.to_string();
            if let Some(binding) = self
                .block_on_scheduler_redis_affinity("读取 Redis 会话绑定", async move {
                    redis.get_session_binding(&session_id_owned).await
                })
            {
                cache_sticky_redis_binding(&self.session_bindings, session_id, binding);
            }
        }
        sticky_bound_credential_id(&self.session_bindings, session_id)
    }

    fn bound_credential_is_permanently_unavailable(&self, bound_id: u64) -> bool {
        self.entries
            .lock()
            .iter()
            .find(|entry| entry.id == bound_id)
            .is_none_or(|entry| entry.disabled)
    }

    #[cfg(test)]
    fn bind_session_to_credential(&self, session_id: &str, credential_id: u64) {
        if let Some(redis) = &self.redis_store {
            let redis = redis.clone();
            let session_id_owned = session_id.to_string();
            let binding = SchedulerSessionBinding {
                credential_id,
                last_used_at: Utc::now(),
                soft_failure_count: 0,
            };
            if let Some(actual) =
                self.block_on_scheduler_redis_affinity("原子写入 Redis 会话绑定", async move {
                    redis
                        .set_session_binding(
                            &session_id_owned,
                            &binding,
                            SESSION_BINDING_TTL_SECS as usize,
                        )
                        .await
                })
            {
                cache_sticky_redis_binding(&self.session_bindings, session_id, Some(actual));
                return;
            }
        }
        bind_sticky_session_to_credential(&self.session_bindings, session_id, credential_id);
    }

    async fn bind_session_to_credential_for_request(&self, session_id: &str, credential_id: u64) {
        self.bind_session_to_credential_for_request_inner(session_id, credential_id)
            .await;
        self.invalidate_bound_session_counts();
    }

    async fn bind_session_to_credential_for_request_inner(
        &self,
        session_id: &str,
        credential_id: u64,
    ) {
        if let Some(redis) = &self.redis_store {
            let redis = redis.clone();
            let session_id_owned = session_id.to_string();
            let binding = SchedulerSessionBinding {
                credential_id,
                last_used_at: Utc::now(),
                soft_failure_count: 0,
            };
            if let Some(actual) = self
                .await_scheduler_redis_affinity("原子写入 Redis 会话绑定", async move {
                    redis
                        .set_session_binding(
                            &session_id_owned,
                            &binding,
                            SESSION_BINDING_TTL_SECS as usize,
                        )
                        .await
                })
                .await
            {
                cache_sticky_redis_binding(&self.session_bindings, session_id, Some(actual));
                return;
            }
        }
        bind_sticky_session_to_credential(&self.session_bindings, session_id, credential_id);
    }

    /// 仅当指定会话当前绑定到该凭据时清理绑定。
    #[allow(dead_code)]
    pub fn unbind_session_if_bound_to(&self, session_id: &str, credential_id: u64) {
        if let Some(redis) = &self.redis_store {
            let redis = redis.clone();
            let session_id_owned = session_id.to_string();
            if let Some(deleted) =
                self.block_on_scheduler_redis_affinity("按凭据删除 Redis 会话绑定", async move {
                    redis
                        .delete_session_binding_if_bound_to(&session_id_owned, credential_id)
                        .await
                })
            {
                if deleted {
                    unbind_sticky_session_if_bound_to(
                        &self.session_bindings,
                        session_id,
                        credential_id,
                    );
                } else {
                    let _ = self.bound_credential_id(session_id);
                }
                return;
            }
        }
        unbind_sticky_session_if_bound_to(&self.session_bindings, session_id, credential_id);
    }

    /// 请求热路径使用的会话解绑：本地 sticky cache 先行，Redis affinity 异步 best-effort。
    ///
    /// 同步版 [`Self::unbind_session_if_bound_to`] 仍保留给管理/测试/需要读取 Redis
    /// 实际结果的路径；真实 API 请求不应因为 Redis affinity 抖动阻塞 terminal/retry path。
    pub fn unbind_session_if_bound_to_deferred(&self, session_id: &str, credential_id: u64) {
        unbind_sticky_session_if_bound_to(&self.session_bindings, session_id, credential_id);
        if let Some(redis) = &self.redis_store {
            let redis = redis.clone();
            let session_id_owned = session_id.to_string();
            spawn_best_effort_storage_task("异步按凭据删除 Redis 会话绑定", async move {
                redis
                    .delete_session_binding_if_bound_to(&session_id_owned, credential_id)
                    .await?;
                Ok(())
            });
        }
    }

    /// 清理某个凭据关联的所有会话绑定。
    pub fn unbind_sessions_for_credential(&self, credential_id: u64) {
        if let Some(redis) = &self.redis_store {
            let redis = redis.clone();
            let _ = self.block_on_scheduler_redis_affinity("删除 Redis 凭据会话绑定", async move {
                redis.delete_sessions_for_credential(credential_id).await?;
                Ok(())
            });
        }
        unbind_sticky_sessions_for_credential(&self.session_bindings, credential_id);
    }

    /// 请求热路径使用的凭据级会话解绑：本地 sticky cache 先行，Redis 异步清理。
    fn unbind_sessions_for_credential_deferred(&self, credential_id: u64) {
        unbind_sticky_sessions_for_credential(&self.session_bindings, credential_id);
        if let Some(redis) = &self.redis_store {
            let redis = redis.clone();
            spawn_best_effort_storage_task("异步删除 Redis 凭据会话绑定", async move {
                redis.delete_sessions_for_credential(credential_id).await?;
                Ok(())
            });
        }
    }

    /// 请求热路径禁用凭据后的调度清理：本地调度状态立即清理，Redis best-effort。
    fn clear_disabled_credential_request_state(&self, credential_id: u64) {
        self.set_scheduler_dispatch_block_for_credential_deferred(credential_id);
        self.unbind_sessions_for_credential_deferred(credential_id);
        self.clear_scheduler_state_for_credential(credential_id, false);
    }

    /// 记录绑定账号的一次软失败。返回 true 表示本次请求可以临时 fallback。
    #[allow(dead_code)]
    pub fn record_session_soft_failure(&self, session_id: &str, credential_id: u64) -> bool {
        if let Some(redis) = &self.redis_store {
            let redis = redis.clone();
            let session_id_owned = session_id.to_string();
            if let Some(binding) =
                self.block_on_scheduler_redis_affinity("原子记录 Redis 会话软失败", async move {
                    redis
                        .record_session_soft_failure_with_state(
                            &session_id_owned,
                            credential_id,
                            SESSION_BINDING_TTL_SECS as usize,
                        )
                        .await
                })
            {
                let should_fallback = binding
                    .as_ref()
                    .is_some_and(|binding| binding.soft_failure_count >= MAX_SESSION_SOFT_FAILURES);
                cache_sticky_redis_binding(&self.session_bindings, session_id, binding);
                return should_fallback;
            }
        }
        record_sticky_session_soft_failure(&self.session_bindings, session_id, credential_id)
    }

    pub fn record_session_soft_failure_deferred(
        &self,
        session_id: &str,
        credential_id: u64,
    ) -> bool {
        let should_fallback =
            record_sticky_session_soft_failure(&self.session_bindings, session_id, credential_id);
        if let Some(redis) = &self.redis_store {
            let redis = redis.clone();
            let session_id_owned = session_id.to_string();
            spawn_best_effort_storage_task("异步记录 Redis 会话软失败", async move {
                redis
                    .record_session_soft_failure_with_state(
                        &session_id_owned,
                        credential_id,
                        SESSION_BINDING_TTL_SECS as usize,
                    )
                    .await?;
                Ok(())
            });
        }
        should_fallback
    }

    /// 清理绑定账号的软失败计数。
    pub fn clear_session_soft_failure(&self, session_id: &str, credential_id: u64) {
        if let Some(redis) = &self.redis_store {
            let redis = redis.clone();
            let session_id_owned = session_id.to_string();
            if let Some(binding) =
                self.block_on_scheduler_redis_affinity("原子清理 Redis 会话软失败", async move {
                    redis
                        .clear_session_soft_failure_with_state(
                            &session_id_owned,
                            credential_id,
                            SESSION_BINDING_TTL_SECS as usize,
                        )
                        .await
                })
            {
                cache_sticky_redis_binding(&self.session_bindings, session_id, binding);
                return;
            }
        }
        clear_sticky_session_soft_failure(&self.session_bindings, session_id, credential_id);
    }

    pub fn clear_session_soft_failure_deferred(&self, session_id: &str, credential_id: u64) {
        clear_sticky_session_soft_failure(&self.session_bindings, session_id, credential_id);
        if let Some(redis) = &self.redis_store {
            let redis = redis.clone();
            let session_id_owned = session_id.to_string();
            spawn_best_effort_storage_task("异步清理 Redis 会话软失败", async move {
                redis
                    .clear_session_soft_failure_with_state(
                        &session_id_owned,
                        credential_id,
                        SESSION_BINDING_TTL_SECS as usize,
                    )
                    .await?;
                Ok(())
            });
        }
    }

    /// 获取 API 调用上下文
    ///
    /// 返回绑定了 id、credentials 和 token 的调用上下文
    /// 确保整个 API 调用过程中使用一致的凭据信息
    ///
    /// 如果 Token 过期或即将过期，会自动刷新
    /// 只有明确的 400 invalid_grant 会永久禁用凭据；credential auth 与 429 进入有限
    /// 冷却，传输、上游、解析及内部协调失败只在当前请求中排除，不改变凭据健康。
    ///
    /// # 参数
    /// - `model`: 可选的模型名称，用于过滤支持该模型的凭据（如 opus 模型需要付费订阅）
    #[cfg(test)]
    pub async fn acquire_context(&self, model: Option<&str>) -> anyhow::Result<CallContext> {
        self.acquire_context_for_session(model, None, &HashSet::new())
            .await
    }

    /// 获取指定凭据的 API 调用上下文，不参与负载均衡或会话绑定。
    ///
    /// 仅用于 Admin 手动模型调用测试；即使凭据已被禁用，也允许验证一次上游模型调用。
    pub async fn acquire_context_for_credential(&self, id: u64) -> anyhow::Result<CallContext> {
        let request_kiro_version = self.runtime_config().effective_kiro_version();
        self.acquire_context_for_credential_with_version(id, Some(&request_kiro_version))
            .await
    }

    pub async fn acquire_context_for_credential_with_version(
        &self,
        id: u64,
        request_kiro_version: Option<&str>,
    ) -> anyhow::Result<CallContext> {
        let credentials = {
            let entries = self.entries.lock();
            let entry = entries
                .iter()
                .find(|e| e.id == id)
                .ok_or_else(|| anyhow::anyhow!("凭据不存在: {}", id))?;
            entry.credentials.clone()
        };

        self.try_ensure_token_with_budgets_and_auxiliary_budget_and_lead(
            id,
            &credentials,
            false,
            TokenRefreshBudgets::default(),
            None,
            None,
            request_kiro_version,
        )
        .await
    }

    /// 获取 API 调用上下文，优先保持同一会话使用同一个凭据。
    ///
    /// `excluded_ids` 只作用于本次请求，用于 sticky-aware retry 的临时 fallback。
    #[cfg(test)]
    pub async fn acquire_context_for_session(
        &self,
        model: Option<&str>,
        session_id: Option<&str>,
        excluded_ids: &HashSet<u64>,
    ) -> anyhow::Result<CallContext> {
        self.acquire_context_for_session_with_mode(
            model,
            session_id,
            excluded_ids,
            AcquireMode::WaitForCapacity,
            1,
        )
        .await
    }

    /// 获取 API 调用上下文，可选择在本地容量不足时立即返回。
    ///
    /// `FailFastOnCapacity` 仅用于外部备用池预检：如果无法立即拿到本地凭据并发
    /// lease，不进入本地等待队列，让上层可以直接路由到外部池。默认调用仍应使用
    /// [`Self::acquire_context_for_session`]，保持原有等待/排队语义。
    #[cfg(test)]
    pub async fn acquire_context_for_session_with_mode(
        &self,
        model: Option<&str>,
        session_id: Option<&str>,
        excluded_ids: &HashSet<u64>,
        acquire_mode: AcquireMode,
        request_weight_units: u32,
    ) -> anyhow::Result<CallContext> {
        self.acquire_context_for_session_with_mode_and_auxiliary_budget(
            model,
            session_id,
            excluded_ids,
            acquire_mode,
            request_weight_units,
            None,
        )
        .await
    }

    #[cfg(test)]
    pub(crate) async fn acquire_context_for_session_with_mode_and_auxiliary_budget(
        &self,
        model: Option<&str>,
        session_id: Option<&str>,
        excluded_ids: &HashSet<u64>,
        acquire_mode: AcquireMode,
        request_weight_units: u32,
        auxiliary_attempt_budget: Option<Arc<AuxiliaryAttemptBudget>>,
    ) -> anyhow::Result<CallContext> {
        self.acquire_context_for_dispatch(
            model,
            session_id,
            excluded_ids,
            acquire_mode,
            DispatchAdmission::New,
            request_weight_units,
            auxiliary_attempt_budget,
        )
        .await
    }

    /// Selects a credential for one dispatch of a request; `admission` tells a first dispatch
    /// from a retry after a failed attempt (see [`DispatchAdmission`]).
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn acquire_context_for_dispatch(
        &self,
        model: Option<&str>,
        session_id: Option<&str>,
        excluded_ids: &HashSet<u64>,
        acquire_mode: AcquireMode,
        admission: DispatchAdmission,
        request_weight_units: u32,
        auxiliary_attempt_budget: Option<Arc<AuxiliaryAttemptBudget>>,
    ) -> anyhow::Result<CallContext> {
        self.acquire_context_for_dispatch_with_version(
            model,
            session_id,
            excluded_ids,
            acquire_mode,
            admission,
            request_weight_units,
            auxiliary_attempt_budget,
            None,
        )
        .await
    }

    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn acquire_context_for_dispatch_with_version(
        &self,
        model: Option<&str>,
        session_id: Option<&str>,
        excluded_ids: &HashSet<u64>,
        acquire_mode: AcquireMode,
        admission: DispatchAdmission,
        request_weight_units: u32,
        auxiliary_attempt_budget: Option<Arc<AuxiliaryAttemptBudget>>,
        request_kiro_version: Option<&str>,
    ) -> anyhow::Result<CallContext> {
        self.acquire_context_for_dispatch_with_version_and_cooldown_budget(
            model,
            session_id,
            excluded_ids,
            acquire_mode,
            admission,
            request_weight_units,
            auxiliary_attempt_budget,
            request_kiro_version,
            None,
            None,
        )
        .await
    }

    /// MCP's request deadline bounds only newly introduced cooldown waiting;
    /// existing non-cooldown capacity admission keeps the old wrapper semantics.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn acquire_context_for_dispatch_with_version_and_cooldown_budget(
        &self,
        model: Option<&str>,
        session_id: Option<&str>,
        excluded_ids: &HashSet<u64>,
        acquire_mode: AcquireMode,
        admission: DispatchAdmission,
        request_weight_units: u32,
        auxiliary_attempt_budget: Option<Arc<AuxiliaryAttemptBudget>>,
        request_kiro_version: Option<&str>,
        cooldown_dispatch_deadline: Option<Instant>,
        dispatch_route: Option<&str>,
    ) -> anyhow::Result<CallContext> {
        self.acquire_dispatch_with_slots(
            model,
            session_id,
            excluded_ids,
            acquire_mode,
            admission,
            request_weight_units,
            auxiliary_attempt_budget,
            request_kiro_version,
            cooldown_dispatch_deadline,
            dispatch_route,
            None,
        )
        .await
        .map(|(context, _)| context)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn acquire_dispatch_with_slots(
        &self,
        model: Option<&str>,
        session_id: Option<&str>,
        excluded_ids: &HashSet<u64>,
        acquire_mode: AcquireMode,
        admission: DispatchAdmission,
        request_weight_units: u32,
        auxiliary_attempt_budget: Option<Arc<AuxiliaryAttemptBudget>>,
        request_kiro_version: Option<&str>,
        cooldown_dispatch_deadline: Option<Instant>,
        dispatch_route: Option<&str>,
        slot_dispatch: Option<&crate::kiro::slots::bridge::SlotDispatch>,
    ) -> anyhow::Result<(
        CallContext,
        Option<crate::kiro::slots::orchestrator::SlotLease>,
    )> {
        let cooldown_wait_started_at = Instant::now();
        let request_weight_units = normalize_capacity_weight_units(request_weight_units);
        enum AcquireDecision {
            Selected(u64, KiroCredentials, bool, bool),
            /// 本轮没有可选凭据但存在可自愈的连续失败禁用凭据；释放门锁后执行自愈。
            AutoHeal,
            WaitForDispatch {
                reason: DispatchWaitReason,
                available: usize,
                total: usize,
                global_credential_max_concurrent_requests: u32,
                effective_credential_max_concurrent_requests: String,
                next_wake_at: Option<Instant>,
                cache_expires_at: Instant,
                wait_for: Option<StdDuration>,
                /// Earliest moment a cooldown or RPM window of a candidate ends.
                next_change: Option<StdDuration>,
                /// Answered from [`DispatchWaitCache`] instead of a scan.
                cached: bool,
            },
        }

        let total = self.total_count();
        let max_attempts = (total * MAX_FAILURES_PER_CREDENTIAL as usize).max(1);
        let mut attempt_count = 0;
        let mut dispatch_wait_started_at = Instant::now();
        // One request uses one stable queue deadline. Runtime config updates apply to later
        // requests instead of changing an already-admitted Redis lease lifetime mid-wait.
        let mut dispatch_max_wait = self.dispatch_max_wait(acquire_mode);
        let mut redis_degraded_max_wait = acquire_mode
            .redis_degraded_max_wait_override()
            .or(dispatch_max_wait);
        // Redis recovery grace does not bound a healthy first-dispatch cooldown.
        let cooldown_max_wait = [
            dispatch_max_wait,
            acquire_mode.cooldown_remaining(),
            cooldown_dispatch_deadline
                .map(|deadline| deadline.saturating_duration_since(cooldown_wait_started_at)),
        ]
        .into_iter()
        .flatten()
        .min();
        let mut queue_guard: Option<DispatchQueueGuard> = None;
        // Applies only after this request actually takes the new cooldown wait.
        // Runtime config changes and repeated notifications never reset this deadline.
        let mut waited_for_cooldown = false;
        let mut cooldown_candidate_fences: HashMap<u64, Instant> = HashMap::new();
        let cooldown_wait_timeout = |now| {
            self.dispatch_wait_exceeded(cooldown_max_wait, cooldown_wait_started_at, now)
                .map(|(waited, max_wait)| LocalSchedulerError::new(
                    LocalSchedulerErrorKind::QueueTimeout,
                    format!("账号调度排队等待超时（上游临时冷却，waited_secs={}, max_wait_secs={}, waited_ms={}, max_wait_ms={}, retry_after_secs=1）",
                        waited.as_secs(), max_wait.as_secs(), waited.as_millis(), max_wait.as_millis()),
                ))
        };

        let mut local_excluded_ids = excluded_ids.clone();
        let mut slot_race_excluded_count = 0usize;
        let mut sticky_bound_release_grace_waited = false;
        // Set once this request decides to move its sticky session up to a better tier:
        // (bound credential id, its tier).
        let mut tier_migration_from: Option<(u64, StickyTier)> = None;
        // 上一轮已经尝试过自愈：本轮按自愈后的状态正常判定，不再立即重复自愈。
        // 自愈只会把 TooManyFailures 禁用的凭据恢复为可用，所以"自愈轮"与"普通判定轮"交替出现，
        // 普通判定轮的终止条件（选中、排队超时、bail）与原逻辑一致，不会无限循环。
        let mut auto_heal_just_attempted = false;
        // A request takes at most one half-open probe, however many times it loops.
        let mut risk_circuit_admitted = false;
        let mut auxiliary_refresh_error: Option<anyhow::Error> = None;
        let mut health_neutral_refresh_error: Option<anyhow::Error> = None;
        let mut refresh_failed_ids = Vec::new();
        let request_bound_id = match session_id {
            Some(session_id) if self.account_protection_sticky_enabled() => {
                self.bound_credential_id_for_request(session_id).await
            }
            _ => None,
        };

        'acquire: loop {
            let circuit_retry_after = if risk_circuit_admitted {
                self.local_pool_risk_circuit_snapshot(Instant::now())
                    .retry_after
            } else {
                risk_circuit_admitted = true;
                self.admit_local_pool_risk_circuit_request(Instant::now())
            };
            if let Some(retry_after) = circuit_retry_after {
                local_scheduler_bail!(
                    LocalSchedulerErrorKind::RiskCircuitOpen,
                    "本地账号池风险保护已打开（retry_after_secs={}）",
                    retry_after.as_secs().saturating_add(1).max(1)
                );
            }
            if self.stopping.load(Ordering::Acquire) {
                local_scheduler_bail!(
                    LocalSchedulerErrorKind::CapacityUnavailable,
                    "本地账号调度容量暂不可用（实例正在停止，retry_after_secs=1）"
                );
            }
            let mut capacity_waiter = self.capacity_signal.register();

            self.refresh_scheduler_state_from_redis()?;
            self.cleanup_expired_in_flight_leases_local_first();
            // Preserve the actual failed candidates before the auxiliary budget excludes
            // any further tokens. The later pool snapshot cannot reconstruct this request.
            if health_neutral_refresh_error.is_some()
                && !self
                    .has_usable_credential_excluding_from_current_state(model, &local_excluded_ids)
            {
                let error = health_neutral_refresh_error
                    .take()
                    .expect("checked refresh error");
                return Err(self.normalize_health_neutral_refresh_error(
                    error,
                    model,
                    refresh_failed_ids,
                ));
            }
            if auxiliary_refresh_error.is_none()
                && auxiliary_attempt_budget
                    .as_ref()
                    .is_some_and(|budget| budget.available_attempts() == 0)
            {
                let budget = auxiliary_attempt_budget
                    .as_ref()
                    .expect("checked auxiliary attempt budget");
                let snapshot = budget.snapshot();
                auxiliary_refresh_error = Some(
                    AuxiliaryAttemptBudgetExhausted {
                        kind: AuxiliaryAttemptKind::TokenRefresh,
                        max_attempts: snapshot.max_attempts,
                        consumed: snapshot.consumed,
                    }
                    .into(),
                );
                let excluded = self.exclude_credentials_requiring_refresh(&mut local_excluded_ids);
                tracing::debug!(
                    excluded_refresh_credentials = excluded,
                    "request auxiliary budget is exhausted; scanning only credentials that do not require refresh"
                );
            }
            if auxiliary_refresh_error.is_some()
                && !self
                    .has_usable_credential_excluding_from_current_state(model, &local_excluded_ids)
            {
                return Err(auxiliary_refresh_error
                    .take()
                    .expect("checked auxiliary refresh error"));
            }
            if attempt_count >= max_attempts {
                local_scheduler_bail!(
                    LocalSchedulerErrorKind::TokenUnavailable,
                    "所有账号均无法获取有效 Token（可用: {}/{}）",
                    self.available_count(),
                    total
                );
            }
            if let Some(bound_id) = request_bound_id {
                if !sticky_bound_release_grace_waited
                    && matches!(acquire_mode, AcquireMode::FailFastOnCapacityWaitForRedis(_))
                    && self.bound_credential_is_capacity_blocked(
                        bound_id,
                        model,
                        &local_excluded_ids,
                        request_weight_units,
                    )
                {
                    sticky_bound_release_grace_waited = true;
                    let now = Instant::now();
                    if self
                        .dispatch_wait_exceeded(dispatch_max_wait, dispatch_wait_started_at, now)
                        .is_none()
                    {
                        let grace = self
                            .dispatch_wait_remaining(
                                dispatch_max_wait,
                                dispatch_wait_started_at,
                                now,
                            )
                            .map(|remaining| remaining.min(STICKY_BOUND_RELEASE_PROPAGATION_GRACE))
                            .unwrap_or(STICKY_BOUND_RELEASE_PROPAGATION_GRACE);
                        if !grace.is_zero() {
                            tracing::debug!(
                                credential_id = bound_id,
                                grace_ms = grace.as_millis() as u64,
                                "sticky 绑定账号当前仅受容量占用阻塞，短暂等待跨实例 Redis release 可见后重试原绑定"
                            );
                            self.sleep_for_scheduler_redis_recovery(
                                grace,
                                self.dispatch_wait_remaining(
                                    dispatch_max_wait,
                                    dispatch_wait_started_at,
                                    now,
                                ),
                            )
                            .await;
                            continue;
                        }
                    }
                }
            }

            let selection_reservation_guard = self.selection_reservation_gate.lock().await;
            if waited_for_cooldown && let Some(error) = cooldown_wait_timeout(Instant::now()) {
                return Err(error.into());
            }
            // Temporary atomic-fence rejections suppress only their own candidate.
            // Hard/request exclusions survive fence expiry, and recovered alternatives
            // remain immediately selectable even under noisy/stale observations.
            let now = Instant::now();
            cooldown_candidate_fences.retain(|_, not_before| *not_before > now);
            let cooldown_fence_wake_at = cooldown_candidate_fences.values().copied().min();
            let mut selection_excluded_ids = local_excluded_ids.clone();
            selection_excluded_ids.extend(cooldown_candidate_fences.keys().copied());
            // Re-sample after each wake. Only hard exclusions remove an
            // account from the queue. A full slot is a capacity constraint.
            let slots = slot_dispatch
                .map(|vm| vm.pool.candidates(vm.session_key.as_deref()))
                .unwrap_or_default();
            let mut busy = slots.busy;
            busy.retain(|id| !selection_excluded_ids.contains(id));
            selection_excluded_ids.extend(slots.blocked.iter().copied());
            selection_excluded_ids.extend(busy.iter().copied());
            let request_bound_id = slots.sticky.or(request_bound_id);
            let share_wait_cache = slot_dispatch.is_none()
                && local_excluded_ids.is_empty()
                && cooldown_candidate_fences.is_empty();
            let mut session_limited_bound: Option<u64> = None;
            // Read before the scan: a change while scanning makes the recorded answer stale.
            let wait_epoch = self.capacity_signal.capacity_epoch();
            let cached_wait = if share_wait_cache && !waited_for_cooldown {
                self.dispatch_wait_cache.lock().lookup(
                    wait_epoch,
                    Instant::now(),
                    model,
                    request_weight_units,
                )
            } else {
                None
            };
            let cached_observed_at = Instant::now();
            let decision = if let Some(cached) = cached_wait {
                AcquireDecision::WaitForDispatch {
                    reason: cached.reason,
                    available: cached.available,
                    total: cached.total,
                    global_credential_max_concurrent_requests: cached
                        .global_max_concurrent_requests,
                    effective_credential_max_concurrent_requests: cached
                        .effective_max_concurrent_requests,
                    next_wake_at: cached.wait_until,
                    cache_expires_at: cached.valid_until,
                    wait_for: cached
                        .wait_until
                        .map(|at| at.saturating_duration_since(cached_observed_at)),
                    next_change: None,
                    cached: true,
                }
            } else {
                let bound_hit = request_bound_id
                    .and_then(|bound_id| {
                        self.get_bound_credential(bound_id, model, &selection_excluded_ids)
                    })
                    .filter(|(bound_id, _)| {
                        // The session already has as many requests on its bound credential as
                        // allowed: borrow another credential for this one, keep the binding.
                        let at_session_limit = session_id.is_some_and(|session_id| {
                            self.session_at_concurrency_limit(session_id, *bound_id)
                        });
                        if at_session_limit {
                            session_limited_bound = Some(*bound_id);
                            tracing::debug!(
                                credential_id = *bound_id,
                                "同一会话在绑定账号上的并发已达上限，本次临时借用其他账号"
                            );
                        }
                        !at_session_limit
                    })
                    .filter(|(bound_id, bound_credentials)| {
                        if tier_migration_from.is_some() {
                            // Already decided to move this request; keep that decision on retry.
                            return false;
                        }
                        let bound_tier = StickyTier::of(bound_credentials);
                        let migrate = self.should_migrate_sticky_to_better_tier(
                            bound_tier,
                            model,
                            &selection_excluded_ids,
                            request_weight_units,
                        );
                        if migrate {
                            tier_migration_from = Some((*bound_id, bound_tier));
                            tracing::debug!(
                                credential_id = *bound_id,
                                fast = bound_tier.fast,
                                priority = bound_tier.priority,
                                "sticky 会话绑定在较低档位，本次迁移到更优档位账号"
                            );
                        }
                        !migrate
                    });

                if let Some(hit) = bound_hit {
                    AcquireDecision::Selected(hit.0, hit.1, true, false)
                } else {
                    let fallback_from_sticky = request_bound_id.is_some();
                    'selection: {
                        // 根据负载均衡策略选择；priority 模式也会在同优先级账号之间优先低并发。
                        // A session over its per-credential limit prefers any other credential;
                        // the limit only spreads load, so with nothing else free the bound
                        // credential is still used within its own concurrency limit.
                        let best = session_limited_bound
                            .and_then(|bound_id| {
                                let mut excluded = selection_excluded_ids.clone();
                                excluded.insert(bound_id);
                                self.select_next_credential_excluding(
                                    model,
                                    &excluded,
                                    request_weight_units,
                                    admission,
                                )
                            })
                            .or_else(|| {
                                self.select_next_credential_excluding(
                                    model,
                                    &selection_excluded_ids,
                                    request_weight_units,
                                    admission,
                                )
                            });

                        // 没有可用凭据：如果是"自动禁用导致全灭"，做一次类似重启的自愈。
                        // 自愈要写 PgSQL，不能在持有 selection_reservation_gate 时执行；这里只做本地
                        // 判断，真正的自愈在释放门锁后 await，完成后重新进入循环选择。
                        let defer_auto_heal = best.is_none()
                            && !auto_heal_just_attempted
                            && self.has_auto_heal_candidates();
                        auto_heal_just_attempted = false;

                        if defer_auto_heal {
                            AcquireDecision::AutoHeal
                        } else if let Some((new_id, new_creds)) = best {
                            // 更新 current_id
                            let mut current_id = self.current_id.lock();
                            *current_id = new_id;
                            AcquireDecision::Selected(
                                new_id,
                                new_creds,
                                false,
                                fallback_from_sticky,
                            )
                        } else {
                            #[cfg(test)]
                            if session_id == Some("isolated-clock-fence-scan-delay")
                                && !cooldown_candidate_fences.is_empty()
                            {
                                std::thread::sleep(StdDuration::from_millis(120));
                            }
                            let entries = self.entries.lock();
                            let proxy_resources = self.proxy_resources.lock();
                            let config = self.runtime_config_snapshot();
                            let now = Instant::now();
                            let max_concurrent_requests = config.credential_max_concurrent_requests;
                            let global_rpm = config.credential_rpm.unwrap_or(0);
                            let global_in_flight = entries
                                .iter()
                                .map(|entry| entry.in_flight_requests)
                                .sum::<u32>();
                            let global_has_capacity = global_has_concurrency_capacity(
                                global_in_flight,
                                config.dispatch_global_max_concurrent_requests,
                                request_weight_units,
                            );
                            // Route rules define the candidate pool. Only exclusions *within* this
                            // pool are temporary (previous attempts, forced targets, slot races).
                            let mut total = 0;
                            let mut available = 0;
                            let mut model_usable = 0;
                            let mut usable = 0;
                            let mut dispatchable = 0;
                            let mut excluded_usable = 0;
                            let mut hard_excluded_usable = 0;
                            let mut busy_usable = 0;
                            for entry in entries.iter() {
                                if dispatch_route
                                    .is_some_and(|route| !entry.credentials.allows_route(route))
                                {
                                    continue;
                                }
                                total += 1;
                                available += usize::from(!entry.disabled);
                                if !credential_is_usable_for_model(
                                    entry,
                                    model,
                                    &config.subscription_model_lists,
                                ) {
                                    continue;
                                }
                                model_usable += 1;
                                if !credential_proxy_is_dispatchable(
                                    &entry.credentials,
                                    &proxy_resources,
                                ) {
                                    continue;
                                }
                                usable += 1;
                                if busy.contains(&entry.id) {
                                    busy_usable += 1;
                                    continue;
                                }
                                if selection_excluded_ids.contains(&entry.id) {
                                    excluded_usable += 1;
                                    hard_excluded_usable += usize::from(
                                        local_excluded_ids.contains(&entry.id)
                                            || slots.blocked.contains(&entry.id),
                                    );
                                } else if global_has_capacity
                                    && eligible_credential_has_capacity(
                                        entry,
                                        model,
                                        now,
                                        max_concurrent_requests,
                                        global_rpm,
                                        request_weight_units,
                                        config.scheduling_jitter.band(),
                                    )
                                {
                                    dispatchable += 1;
                                }
                            }
                            let proxy_blocked = model_usable - usable;
                            let effective_concurrency_range = format_effective_concurrency_range(
                                effective_concurrency_range_for_candidates(
                                    &DispatchWindow {
                                        entries: &entries,
                                        proxy_resources: &proxy_resources,
                                        model,
                                        excluded_ids: &selection_excluded_ids,
                                        now,
                                    },
                                    max_concurrent_requests,
                                    &config.subscription_model_lists,
                                    config.scheduling_jitter.band(),
                                ),
                            );
                            if usable > 0 && excluded_usable >= usable {
                                if hard_excluded_usable < usable {
                                    break 'selection AcquireDecision::WaitForDispatch {
                                        reason: DispatchWaitReason::CoolingDown,
                                        available,
                                        total,
                                        global_credential_max_concurrent_requests:
                                            max_concurrent_requests,
                                        effective_credential_max_concurrent_requests:
                                            effective_concurrency_range,
                                        next_wake_at: cooldown_fence_wake_at,
                                        cache_expires_at: now + NO_FREE_SLOT_CACHE_TTL,
                                        wait_for: cooldown_fence_wake_at
                                            .map(|until| until.saturating_duration_since(now)),
                                        next_change: cooldown_fence_wake_at
                                            .map(|until| until.saturating_duration_since(now)),
                                        cached: false,
                                    };
                                }
                                if acquire_mode.is_fail_fast() && slot_race_excluded_count > 0 {
                                    local_scheduler_bail!(
                                        LocalSchedulerErrorKind::CapacityUnavailable,
                                        "本地账号调度容量暂不可用（本次请求因并发槽竞争临时排除了所有可用账号，可用: {}/{}, global_credential_max_concurrent_requests={}, effective_credential_max_concurrent_requests={}）",
                                        available,
                                        total,
                                        max_concurrent_requests,
                                        effective_concurrency_range
                                    );
                                }
                                local_scheduler_bail!(
                                    LocalSchedulerErrorKind::RequestExcludedAll,
                                    "本次请求临时排除了所有可用账号（可用: {}/{}, 临时排除: {}）",
                                    available,
                                    total,
                                    excluded_usable
                                );
                            }
                            if available > 0 && model_usable == 0 && model.is_some() {
                                local_scheduler_bail!(
                                    LocalSchedulerErrorKind::NoModelCompatible,
                                    "没有支持当前模型的可用账号（可用: {}/{}）",
                                    available,
                                    total
                                );
                            }
                            if model_usable > 0 && usable == 0 && proxy_blocked >= model_usable {
                                local_scheduler_bail!(
                                    LocalSchedulerErrorKind::ProxyBlocked,
                                    "所有可用账号均因代理资源不可用而不可调度（可用: {}/{}, 代理不可用: {}）",
                                    available,
                                    total,
                                    proxy_blocked
                                );
                            }
                            if usable > 0 && dispatchable > 0 {
                                tracing::debug!(
                                    available,
                                    total,
                                    usable,
                                    dispatchable,
                                    "调度候选在重检时恢复可用，重新选择凭据"
                                );
                                continue 'acquire;
                            }
                            if usable > 0 && dispatchable == 0 {
                                let dispatch_candidate_count = busy_usable
                                    + entries
                                        .iter()
                                        .filter(|e| {
                                            credential_is_dispatch_candidate(
                                                &proxy_resources,
                                                e,
                                                model,
                                                &selection_excluded_ids,
                                                &config.subscription_model_lists,
                                            )
                                        })
                                        .count();
                                let cooldown_blocked = entries
                                    .iter()
                                    .filter(|e| {
                                        credential_is_dispatch_candidate(
                                            &proxy_resources,
                                            e,
                                            model,
                                            &selection_excluded_ids,
                                            &config.subscription_model_lists,
                                        ) && entry_cooldown_remaining(e, model, now).is_some()
                                    })
                                    .count();
                                let dispatch_window = DispatchWindow {
                                    entries: &entries,
                                    proxy_resources: &proxy_resources,
                                    model,
                                    excluded_ids: &selection_excluded_ids,
                                    now,
                                };
                                let wait_for = min_dispatch_wait(
                                    &dispatch_window,
                                    global_rpm,
                                    &config.subscription_model_lists,
                                    config.scheduling_jitter.band(),
                                );
                                // Entry duration is computed with this same scan now;
                                // private fences already are absolute and never rebase.
                                let next_wake_at = wait_for
                                    .map(|wait| now + wait)
                                    .into_iter()
                                    .chain(cooldown_fence_wake_at)
                                    .min();
                                let wait_for =
                                    next_wake_at.map(|until| until.saturating_duration_since(now));
                                if dispatch_candidate_count > 0
                                    && cooldown_blocked >= dispatch_candidate_count
                                {
                                    // Preserve the protection TTL. Only the existing bounded
                                    // waiting modes may queue until a candidate naturally
                                    // recovers; fail-fast routing still returns below.
                                    AcquireDecision::WaitForDispatch {
                                        reason: DispatchWaitReason::CoolingDown,
                                        available,
                                        total,
                                        global_credential_max_concurrent_requests:
                                            max_concurrent_requests,
                                        effective_credential_max_concurrent_requests:
                                            effective_concurrency_range,
                                        next_wake_at,
                                        cache_expires_at: now + NO_FREE_SLOT_CACHE_TTL,
                                        wait_for,
                                        next_change: wait_for,
                                        cached: false,
                                    }
                                } else {
                                    let concurrency_blocked = busy_usable
                                        + concurrency_blocked_count(
                                            &dispatch_window,
                                            max_concurrent_requests,
                                            global_rpm,
                                            global_has_capacity,
                                            request_weight_units,
                                            &config.subscription_model_lists,
                                            config.scheduling_jitter.band(),
                                        );
                                    let rate_limit_blocked = rate_limit_blocked_count(
                                        &dispatch_window,
                                        global_rpm,
                                        &config.subscription_model_lists,
                                        config.scheduling_jitter.band(),
                                    );
                                    if concurrency_blocked > 0
                                        && concurrency_blocked >= dispatch_candidate_count
                                    {
                                        AcquireDecision::WaitForDispatch {
                                            reason: DispatchWaitReason::CapacityFull,
                                            available,
                                            total,
                                            global_credential_max_concurrent_requests:
                                                max_concurrent_requests,
                                            effective_credential_max_concurrent_requests:
                                                effective_concurrency_range,
                                            next_wake_at,
                                            cache_expires_at: now + NO_FREE_SLOT_CACHE_TTL,
                                            wait_for: cooldown_fence_wake_at
                                                .map(|until| until.saturating_duration_since(now)),
                                            next_change: wait_for,
                                            cached: false,
                                        }
                                    } else if rate_limit_blocked > 0
                                        && rate_limit_blocked >= dispatch_candidate_count
                                    {
                                        AcquireDecision::WaitForDispatch {
                                            reason: DispatchWaitReason::RpmLimited,
                                            available,
                                            total,
                                            global_credential_max_concurrent_requests:
                                                max_concurrent_requests,
                                            effective_credential_max_concurrent_requests:
                                                effective_concurrency_range,
                                            next_wake_at,
                                            cache_expires_at: now + NO_FREE_SLOT_CACHE_TTL,
                                            wait_for,
                                            next_change: wait_for,
                                            cached: false,
                                        }
                                    } else {
                                        AcquireDecision::WaitForDispatch {
                                            reason: DispatchWaitReason::TemporarilyUnavailable,
                                            available,
                                            total,
                                            global_credential_max_concurrent_requests:
                                                max_concurrent_requests,
                                            effective_credential_max_concurrent_requests:
                                                effective_concurrency_range,
                                            next_wake_at,
                                            cache_expires_at: now + NO_FREE_SLOT_CACHE_TTL,
                                            wait_for,
                                            next_change: wait_for,
                                            cached: false,
                                        }
                                    }
                                }
                            } else {
                                local_scheduler_bail!(
                                    LocalSchedulerErrorKind::AllDisabled,
                                    "所有账号均已禁用（{}/{}）",
                                    available,
                                    total
                                );
                            }
                        }
                    }
                }
            };
            if let AcquireDecision::WaitForDispatch {
                reason,
                available,
                total,
                global_credential_max_concurrent_requests,
                effective_credential_max_concurrent_requests,
                next_wake_at,
                cache_expires_at,
                wait_for,
                next_change,
                cached: false,
            } = &decision
                && share_wait_cache
            {
                #[cfg(test)]
                if session_id == Some("isolated-clock-cache-publication-delay")
                    || (session_id == Some("isolated-clock-cache-publication-delay-mixed")
                        && *reason == DispatchWaitReason::TemporarilyUnavailable)
                {
                    std::thread::sleep(StdDuration::from_millis(120));
                }
                let now = Instant::now();
                *self.dispatch_wait_cache.lock() = DispatchWaitCache {
                    entry: Some(CachedDispatchWait {
                        epoch: wait_epoch,
                        valid_until: if *reason == DispatchWaitReason::CoolingDown {
                            next_wake_at
                                .map_or(*cache_expires_at, |until| until.min(*cache_expires_at))
                        } else {
                            now + next_change.map_or(NO_FREE_SLOT_CACHE_TTL, |next| {
                                next.min(NO_FREE_SLOT_CACHE_TTL)
                            })
                        },
                        model: model.map(str::to_string),
                        weight_units: request_weight_units,
                        reason: *reason,
                        available: *available,
                        total: *total,
                        global_max_concurrent_requests: *global_credential_max_concurrent_requests,
                        effective_max_concurrent_requests:
                            effective_credential_max_concurrent_requests.clone(),
                        wait_until: if *reason == DispatchWaitReason::CoolingDown {
                            *next_wake_at
                        } else {
                            wait_for.map(|wait| now + wait)
                        },
                    }),
                };
            }
            // A scan under contention may itself cross the deadline. Do not prepare
            // a local or Redis in-flight reservation for an expired cooldown waiter.
            if waited_for_cooldown && let Some(error) = cooldown_wait_timeout(Instant::now()) {
                return Err(error.into());
            }
            let slot_lease = match (&decision, slot_dispatch) {
                (AcquireDecision::Selected(id, c, _, _), Some(vm)) if c.is_vm_enabled() => {
                    let Some(lease) = vm.pool.reserve(*id, vm.session_key.as_deref()) else {
                        continue;
                    };
                    Some(lease)
                }
                _ => None,
            };
            let prepared_slot = match &decision {
                AcquireDecision::Selected(id, _, _, _) => {
                    self.prepare_in_flight_slot(*id, request_weight_units)
                }
                AcquireDecision::WaitForDispatch { .. } | AcquireDecision::AutoHeal => None,
            };
            drop(selection_reservation_guard);

            let (id, credentials, sticky_bound, fallback_from_sticky) = match decision {
                AcquireDecision::Selected(id, credentials, sticky_bound, fallback_from_sticky) => {
                    (id, credentials, sticky_bound, fallback_from_sticky)
                }
                AcquireDecision::AutoHeal => {
                    let healed = self.auto_heal_too_many_failures_if_applicable_async().await;
                    tracing::debug!(healed, "调度门锁外完成连续失败自愈，重新选择凭据");
                    auto_heal_just_attempted = true;
                    continue;
                }
                AcquireDecision::WaitForDispatch {
                    reason,
                    available,
                    total,
                    global_credential_max_concurrent_requests,
                    effective_credential_max_concurrent_requests,
                    next_wake_at,
                    wait_for,
                    ..
                } => {
                    // Keep the scan's wake target absolute: admitting/renewing a
                    // Redis queue lease can consume all the original cooldown.
                    let cooldown_wake_at =
                        if waited_for_cooldown || reason == DispatchWaitReason::CoolingDown {
                            next_wake_at
                        } else {
                            None
                        };
                    // A wait result is shared across acquire modes. Never let a cached
                    // cooldown make fail-fast external overflow queue, or introduce a
                    // new unbounded cooldown wait when the configured limit is zero.
                    if reason == DispatchWaitReason::CoolingDown
                        && (acquire_mode.is_fail_fast()
                            || admission == DispatchAdmission::Retry
                            || cooldown_max_wait.is_none())
                    {
                        let retry_after_secs = wait_for
                            .map(|duration| duration.as_secs().saturating_add(1))
                            .unwrap_or(1)
                            .max(1);
                        local_scheduler_bail!(
                            LocalSchedulerErrorKind::AllCoolingDown,
                            "所有可用账号均处于上游临时冷却（可用: {}/{}, 临时可调度: 0, global_credential_max_concurrent_requests={}, effective_credential_max_concurrent_requests={}, retry_after_secs={}）",
                            available,
                            total,
                            global_credential_max_concurrent_requests,
                            effective_credential_max_concurrent_requests,
                            retry_after_secs
                        );
                    }
                    if acquire_mode.is_fail_fast() {
                        let retry_after_secs = wait_for
                            .map(|duration| duration.as_secs().saturating_add(1))
                            .unwrap_or(1)
                            .max(1);
                        if reason == DispatchWaitReason::RpmLimited {
                            local_scheduler_bail!(
                                LocalSchedulerErrorKind::CapacityUnavailable,
                                "本地账号调度容量暂不可用（凭据 RPM 限制，可用: {}/{}, 临时可调度: 0, retry_after_secs={}）",
                                available,
                                total,
                                retry_after_secs
                            );
                        } else {
                            local_scheduler_bail!(
                                LocalSchedulerErrorKind::CapacityUnavailable,
                                "本地账号调度容量暂不可用（可用: {}/{}, 临时可调度: 0, global_credential_max_concurrent_requests={}, effective_credential_max_concurrent_requests={}, retry_after_secs={}）",
                                available,
                                total,
                                global_credential_max_concurrent_requests,
                                effective_credential_max_concurrent_requests,
                                retry_after_secs
                            );
                        }
                    }
                    if reason == DispatchWaitReason::CoolingDown {
                        waited_for_cooldown = true;
                        dispatch_wait_started_at = cooldown_wait_started_at;
                        dispatch_max_wait = cooldown_max_wait;
                        redis_degraded_max_wait = redis_degraded_max_wait
                            .into_iter()
                            .chain(cooldown_max_wait)
                            .min();
                    }
                    if queue_guard.is_none() {
                        queue_guard = self
                            .try_enter_dispatch_queue(dispatch_max_wait, admission)
                            .await?;
                        if queue_guard.is_none() {
                            return Err(self.dispatch_queue_full_error());
                        }
                    }
                    let now = Instant::now();
                    let retry_after_secs = wait_for
                        .map(|duration| duration.as_secs().saturating_add(1))
                        .unwrap_or(0);
                    if let Some((waited, max_wait)) = self.dispatch_wait_exceeded(
                        dispatch_max_wait,
                        dispatch_wait_started_at,
                        now,
                    ) {
                        if reason == DispatchWaitReason::RpmLimited {
                            local_scheduler_bail!(
                                LocalSchedulerErrorKind::QueueTimeout,
                                "账号调度排队等待超时（凭据 RPM 限制，可用: {}/{}, 临时可调度: 0, waited_secs={}, max_wait_secs={}, retry_after_secs={}）",
                                available,
                                total,
                                waited.as_secs(),
                                max_wait.as_secs(),
                                retry_after_secs.max(1)
                            );
                        } else {
                            local_scheduler_bail!(
                                LocalSchedulerErrorKind::QueueTimeout,
                                "账号调度排队等待超时（可用: {}/{}, 临时可调度: 0, global_credential_max_concurrent_requests={}, effective_credential_max_concurrent_requests={}, waited_secs={}, max_wait_secs={}, retry_after_secs={}）",
                                available,
                                total,
                                global_credential_max_concurrent_requests,
                                effective_credential_max_concurrent_requests,
                                waited.as_secs(),
                                max_wait.as_secs(),
                                retry_after_secs.max(1)
                            );
                        }
                    }
                    tracing::debug!(
                        available,
                        total,
                        ?reason,
                        global_credential_max_concurrent_requests,
                        effective_credential_max_concurrent_requests,
                        retry_after_secs,
                        "所有可用凭据暂不可调度，进入排队等待"
                    );
                    self.renew_dispatch_queue_lease_if_needed(&mut queue_guard)
                        .await?;
                    let now = if waited_for_cooldown {
                        Instant::now()
                    } else {
                        now
                    };
                    let wait_for = if waited_for_cooldown {
                        cooldown_wake_at.map(|until| until.saturating_duration_since(now))
                    } else {
                        wait_for
                    };
                    self.wait_for_dispatch_capacity(
                        wait_for,
                        self.dispatch_wait_remaining(
                            dispatch_max_wait,
                            dispatch_wait_started_at,
                            now,
                        ),
                        &mut capacity_waiter,
                    )
                    .await;
                    continue;
                }
            };

            let in_flight_lease = match prepared_slot {
                Some(prepared) => match self
                    .confirm_prepared_in_flight_slot_with_cooldown_fence(
                        prepared,
                        waited_for_cooldown.then_some(model),
                    )
                    .await
                {
                    Ok(lease) => lease,
                    Err(err) => {
                        if waited_for_cooldown
                            && let Some(rejected) = err.downcast_ref::<CooldownFenceRejected>()
                        {
                            cooldown_candidate_fences.insert(id, rejected.0);
                            continue;
                        }
                        let scheduler_redis_wait = err
                            .downcast_ref::<SchedulerRedisUnavailableError>()
                            .map(|err| (err.retry_after_secs, err.local_overloaded));
                        let Some((retry_after_secs, local_overloaded)) = scheduler_redis_wait
                        else {
                            return Err(err);
                        };
                        if queue_guard
                            .as_ref()
                            .is_some_and(|guard| guard.has_redis_lease())
                        {
                            drop(queue_guard.take());
                            return Err(LocalSchedulerError::new(
                                LocalSchedulerErrorKind::CapacityUnavailable,
                                err.to_string(),
                            )
                            .into());
                        }
                        if acquire_mode.is_redis_degraded_fail_fast() {
                            return Err(LocalSchedulerError::new(
                                LocalSchedulerErrorKind::CapacityUnavailable,
                                err.to_string(),
                            )
                            .into());
                        }
                        if queue_guard.is_none() {
                            queue_guard = self.try_enter_local_only_dispatch_queue(
                                redis_degraded_max_wait,
                                admission,
                            );
                            if queue_guard.is_none() {
                                return Err(self.dispatch_queue_full_error());
                            }
                        }
                        let now = Instant::now();
                        if let Some((waited, max_wait)) = self.dispatch_wait_exceeded(
                            redis_degraded_max_wait,
                            dispatch_wait_started_at,
                            now,
                        ) {
                            local_scheduler_bail!(
                                LocalSchedulerErrorKind::QueueTimeout,
                                "账号调度排队等待超时（Redis 调度协调状态不可用，waited_secs={}, max_wait_secs={}, retry_after_secs={}）",
                                waited.as_secs(),
                                max_wait.as_secs(),
                                retry_after_secs.max(1)
                            );
                        }
                        let wait_for = if local_overloaded {
                            StdDuration::from_millis(100)
                        } else {
                            StdDuration::from_secs(retry_after_secs.clamp(1, 30))
                        };
                        tracing::debug!(
                            credential_id = id,
                            retry_after_secs,
                            local_overloaded,
                            "Redis 调度协调暂不可用，普通本地请求进入本进程有界等待而不是快速失败"
                        );
                        self.sleep_for_scheduler_redis_recovery(
                            wait_for,
                            self.dispatch_wait_remaining(
                                redis_degraded_max_wait,
                                dispatch_wait_started_at,
                                now,
                            ),
                        )
                        .await;
                        continue;
                    }
                },
                None => None,
            };
            let Some(in_flight_lease) = in_flight_lease else {
                if sticky_bound {
                    if !sticky_bound_release_grace_waited
                        && matches!(acquire_mode, AcquireMode::FailFastOnCapacityWaitForRedis(_))
                    {
                        sticky_bound_release_grace_waited = true;
                        let now = Instant::now();
                        if self
                            .dispatch_wait_exceeded(
                                dispatch_max_wait,
                                dispatch_wait_started_at,
                                now,
                            )
                            .is_none()
                        {
                            let grace = self
                                .dispatch_wait_remaining(
                                    dispatch_max_wait,
                                    dispatch_wait_started_at,
                                    now,
                                )
                                .map(|remaining| {
                                    remaining.min(STICKY_BOUND_RELEASE_PROPAGATION_GRACE)
                                })
                                .unwrap_or(STICKY_BOUND_RELEASE_PROPAGATION_GRACE);
                            if !grace.is_zero() {
                                tracing::debug!(
                                    credential_id = id,
                                    grace_ms = grace.as_millis() as u64,
                                    "sticky 绑定账号并发槽暂满，短暂等待跨实例 Redis release 可见后重试原绑定"
                                );
                                self.sleep_for_scheduler_redis_recovery(
                                    grace,
                                    self.dispatch_wait_remaining(
                                        dispatch_max_wait,
                                        dispatch_wait_started_at,
                                        now,
                                    ),
                                )
                                .await;
                                continue;
                            }
                        }
                    }
                    if self.has_alternate_usable_credential_from_current_state(
                        model,
                        &selection_excluded_ids,
                        id,
                    ) {
                        local_excluded_ids.insert(id);
                        attempt_count += 1;
                        slot_race_excluded_count += 1;
                        tracing::debug!(
                            credential_id = id,
                            excluded_count = local_excluded_ids.len(),
                            "sticky 绑定账号并发槽已满，本次请求保留原绑定并临时重选"
                        );
                        continue;
                    }
                }
                if acquire_mode.is_fail_fast() {
                    local_excluded_ids.insert(id);
                    attempt_count += 1;
                    slot_race_excluded_count += 1;
                    tracing::debug!(
                        credential_id = id,
                        excluded_count = local_excluded_ids.len(),
                        "fail-fast 预检选中账号后并发槽已满，本次请求临时排除并重选"
                    );
                    continue;
                }
                if self.has_alternate_dispatchable_credential_for_slot_race(
                    model,
                    &selection_excluded_ids,
                    id,
                    request_weight_units,
                ) {
                    local_excluded_ids.insert(id);
                    attempt_count += 1;
                    slot_race_excluded_count += 1;
                    tracing::debug!(
                        credential_id = id,
                        excluded_count = local_excluded_ids.len(),
                        "选中凭据后并发槽已被其他请求占用，本次请求临时排除并重选其他可用凭据"
                    );
                    continue;
                }
                if queue_guard.is_none() {
                    queue_guard = self
                        .try_enter_dispatch_queue(dispatch_max_wait, admission)
                        .await?;
                    if queue_guard.is_none() {
                        return Err(self.dispatch_queue_full_error());
                    }
                }
                let now = Instant::now();
                if let Some((waited, max_wait)) =
                    self.dispatch_wait_exceeded(dispatch_max_wait, dispatch_wait_started_at, now)
                {
                    let global_credential_max_concurrent_requests = self.max_concurrent_requests();
                    let effective_credential_max_concurrent_requests = {
                        let tiers = self.config.read().subscription_model_lists.clone();
                        let entries = self.entries.lock();
                        let proxy_resources = self.proxy_resources.lock();
                        format_effective_concurrency_range(
                            effective_concurrency_range_for_candidates(
                                &DispatchWindow {
                                    entries: &entries,
                                    proxy_resources: &proxy_resources,
                                    model,
                                    excluded_ids: &selection_excluded_ids,
                                    now: Instant::now(),
                                },
                                global_credential_max_concurrent_requests,
                                &tiers,
                                self.scheduling_jitter(),
                            ),
                        )
                    };
                    local_scheduler_bail!(
                        LocalSchedulerErrorKind::QueueTimeout,
                        "账号调度排队等待超时（可用: {}/{}, 临时可调度: 0, global_credential_max_concurrent_requests={}, effective_credential_max_concurrent_requests={}, waited_secs={}, max_wait_secs={}, retry_after_secs=1）",
                        self.available_count(),
                        total,
                        global_credential_max_concurrent_requests,
                        effective_credential_max_concurrent_requests,
                        waited.as_secs(),
                        max_wait.as_secs()
                    );
                }
                tracing::debug!(
                    credential_id = id,
                    "选中凭据后并发槽已被其他请求占用，进入排队等待"
                );
                self.renew_dispatch_queue_lease_if_needed(&mut queue_guard)
                    .await?;
                let now = if waited_for_cooldown {
                    Instant::now()
                } else {
                    now
                };
                self.wait_for_dispatch_capacity(
                    cooldown_fence_wake_at.map(|until| until.saturating_duration_since(now)),
                    self.dispatch_wait_remaining(dispatch_max_wait, dispatch_wait_started_at, now),
                    &mut capacity_waiter,
                )
                .await;
                continue;
            };
            // Redis permit confirmation can suspend after the pre-slot check.
            // Drop rolls back the permit and signals capacity before returning.
            if waited_for_cooldown && let Some(error) = cooldown_wait_timeout(Instant::now()) {
                drop(in_flight_lease);
                return Err(error.into());
            }
            capacity_waiter.finish_acquired();
            drop(queue_guard.take());
            self.dispatch_progress.record_dispatch(Instant::now());

            // 尝试获取/刷新 Token
            match self
                .try_ensure_token_with_auxiliary_budget(
                    id,
                    &credentials,
                    true,
                    auxiliary_attempt_budget.clone(),
                    request_kiro_version,
                )
                .await
            {
                Ok(ctx) => {
                    let selection_admission = match self
                        .reserve_scheduler_selection_for_request(ctx.id, request_weight_units)
                        .await
                    {
                        Ok(admission) => admission,
                        Err(err) => {
                            drop(in_flight_lease);
                            let Some(redis_error) =
                                err.downcast_ref::<SchedulerRedisUnavailableError>()
                            else {
                                return Err(err);
                            };
                            if queue_guard
                                .as_ref()
                                .is_some_and(|guard| guard.has_redis_lease())
                            {
                                drop(queue_guard.take());
                                return Err(LocalSchedulerError::new(
                                    LocalSchedulerErrorKind::CapacityUnavailable,
                                    err.to_string(),
                                )
                                .into());
                            }
                            if acquire_mode.is_redis_degraded_fail_fast() {
                                return Err(LocalSchedulerError::new(
                                    LocalSchedulerErrorKind::CapacityUnavailable,
                                    err.to_string(),
                                )
                                .into());
                            }
                            if queue_guard.is_none() {
                                queue_guard = self.try_enter_local_only_dispatch_queue(
                                    redis_degraded_max_wait,
                                    admission,
                                );
                                if queue_guard.is_none() {
                                    return Err(self.dispatch_queue_full_error());
                                }
                            }
                            let now = Instant::now();
                            if let Some((waited, max_wait)) = self.dispatch_wait_exceeded(
                                redis_degraded_max_wait,
                                dispatch_wait_started_at,
                                now,
                            ) {
                                local_scheduler_bail!(
                                    LocalSchedulerErrorKind::QueueTimeout,
                                    "账号调度排队等待超时（Redis 调度协调状态不可用，waited_secs={}, max_wait_secs={}, retry_after_secs={}）",
                                    waited.as_secs(),
                                    max_wait.as_secs(),
                                    redis_error.retry_after_secs.max(1)
                                );
                            }
                            let wait_for = if redis_error.local_overloaded {
                                StdDuration::from_millis(100)
                            } else {
                                StdDuration::from_secs(redis_error.retry_after_secs.clamp(1, 30))
                            };
                            tracing::debug!(
                                credential_id = id,
                                retry_after_secs = redis_error.retry_after_secs,
                                local_overloaded = redis_error.local_overloaded,
                                "Redis 调度协调暂不可用，普通本地请求进入本进程有界等待而不是快速失败"
                            );
                            self.sleep_for_scheduler_redis_recovery(
                                wait_for,
                                self.dispatch_wait_remaining(
                                    redis_degraded_max_wait,
                                    dispatch_wait_started_at,
                                    now,
                                ),
                            )
                            .await;
                            continue;
                        }
                    };
                    match selection_admission {
                        SchedulerRedisSelectionAdmission::NotRequired => {
                            self.record_scheduler_selection(ctx.id, request_weight_units, true);
                            if let Err(err) = self.mark_rate_limited_at(ctx.id, Instant::now()) {
                                drop(in_flight_lease);
                                return Err(err);
                            }
                        }
                        SchedulerRedisSelectionAdmission::LocallyRecorded => {
                            self.record_scheduler_selection_stats(ctx.id, request_weight_units);
                            if let Err(err) = self.mark_rate_limited_at(ctx.id, Instant::now()) {
                                drop(in_flight_lease);
                                return Err(err);
                            }
                        }
                        SchedulerRedisSelectionAdmission::Recorded {
                            rate_limit_available_at,
                        } => {
                            self.record_scheduler_selection(ctx.id, request_weight_units, false);
                            if rate_limit_available_at.is_none() {
                                if let Err(err) = self.mark_rate_limited_at(ctx.id, Instant::now())
                                {
                                    drop(in_flight_lease);
                                    return Err(err);
                                }
                            }
                        }
                        SchedulerRedisSelectionAdmission::RateLimited(wait) => {
                            drop(in_flight_lease);
                            // Losing the RPM race on this credential (another request or instance
                            // took its last call of the minute) is like losing a slot race: the
                            // credential is now marked rate limited, so re-select right away when
                            // another one can take the request instead of queueing behind it.
                            if self.has_alternate_dispatchable_credential_for_slot_race(
                                model,
                                &selection_excluded_ids,
                                id,
                                request_weight_units,
                            ) {
                                tracing::debug!(
                                    credential_id = id,
                                    "Redis 凭据 RPM 已被其他请求用完，立即改选其他可用凭据"
                                );
                                continue;
                            }
                            if acquire_mode.is_fail_fast() {
                                local_scheduler_bail!(
                                    LocalSchedulerErrorKind::CapacityUnavailable,
                                    "本地账号调度容量暂不可用（凭据 RPM 限制，retry_after_secs={}）",
                                    wait.retry_after.as_secs().saturating_add(1).max(1)
                                );
                            }
                            if queue_guard.is_none() {
                                queue_guard = self
                                    .try_enter_dispatch_queue(dispatch_max_wait, admission)
                                    .await?;
                                if queue_guard.is_none() {
                                    return Err(self.dispatch_queue_full_error());
                                }
                            }
                            let now = Instant::now();
                            if let Some((waited, max_wait)) = self.dispatch_wait_exceeded(
                                dispatch_max_wait,
                                dispatch_wait_started_at,
                                now,
                            ) {
                                local_scheduler_bail!(
                                    LocalSchedulerErrorKind::QueueTimeout,
                                    "账号调度排队等待超时（凭据 RPM 限制，waited_secs={}, max_wait_secs={}, retry_after_secs={}）",
                                    waited.as_secs(),
                                    max_wait.as_secs(),
                                    wait.retry_after.as_secs().saturating_add(1)
                                );
                            }
                            tracing::debug!(
                                credential_id = id,
                                retry_after_secs = wait.retry_after.as_secs().saturating_add(1),
                                rate_limit_available_in_ms =
                                    wait.available_at.saturating_duration_since(now).as_millis()
                                        as u64,
                                "Redis 凭据 RPM 暂不可用，进入本进程等待"
                            );
                            self.renew_dispatch_queue_lease_if_needed(&mut queue_guard)
                                .await?;
                            self.wait_for_dispatch_capacity(
                                Some(wait.retry_after),
                                self.dispatch_wait_remaining(
                                    dispatch_max_wait,
                                    dispatch_wait_started_at,
                                    now,
                                ),
                                &mut capacity_waiter,
                            )
                            .await;
                            continue;
                        }
                    }
                    if let Some(sid) = session_id {
                        let should_bind = match request_bound_id {
                            None => true,
                            Some(bound_id) if bound_id == ctx.id => true,
                            // Only a move that actually landed on a better tier rebinds; a
                            // temporary fallback keeps the original binding as before.
                            Some(bound_id)
                                if tier_migration_from.is_some_and(|(from_id, from_tier)| {
                                    from_id == bound_id
                                        && StickyTier::of(&ctx.credentials).is_better_than(
                                            from_tier,
                                            self.load_balancing_mode
                                                .lock()
                                                .fills_priority_tiers_in_order(),
                                        )
                                }) =>
                            {
                                true
                            }
                            Some(bound_id) => {
                                self.bound_credential_is_permanently_unavailable(bound_id)
                            }
                        };
                        // A binding to a new credential waits until its warmup is over; the
                        // bound credential itself (bound_id == ctx.id) only refreshes its binding.
                        let should_bind = should_bind
                            && (request_bound_id == Some(ctx.id)
                                || self.credential_accepts_session_binding(ctx.id, model))
                            && self.account_protection_sticky_enabled();
                        if should_bind {
                            self.bind_session_to_credential_for_request(sid, ctx.id)
                                .await;
                        }
                        in_flight_lease.attach_session_slot(SessionConcurrencySlot::acquire(
                            &self.session_concurrency,
                            sid,
                            ctx.id,
                        ));
                    }
                    return Ok((
                        CallContext {
                            sticky_bound,
                            fallback_from_sticky,
                            in_flight_lease: Some(in_flight_lease),
                            ..ctx
                        },
                        slot_lease,
                    ));
                }
                Err(e) => {
                    if e.downcast_ref::<AuxiliaryAttemptBudgetExhausted>()
                        .is_some()
                        || e.downcast_ref::<AuxiliaryConcurrencySaturated>().is_some()
                        || e.downcast_ref::<TokenRefreshAdmissionRejected>().is_some()
                    {
                        drop(in_flight_lease);
                        attempt_count += 1;
                        let excluded =
                            self.exclude_credentials_requiring_refresh(&mut local_excluded_ids);
                        tracing::warn!(
                            credential_id = id,
                            excluded_refresh_credentials = excluded,
                            "auxiliary refresh admission rejected; credential health is unchanged and this request will scan only ready-token/API-key candidates"
                        );
                        auxiliary_refresh_error = Some(e);
                        continue;
                    }
                    let failure =
                        e.downcast_ref::<RefreshFailure>()
                            .cloned()
                            .unwrap_or_else(|| {
                                RefreshFailure::new(
                                    RefreshFailureStage::Internal,
                                    RefreshFailureKind::Internal,
                                    None,
                                    None,
                                    false,
                                )
                            });
                    tracing::warn!(
                        credential_id = id,
                        refresh_stage = failure.stage.as_str(),
                        refresh_kind = failure.kind.as_str(),
                        upstream_status = ?failure.status,
                        retry_after_ms = ?failure
                            .retry_after
                            .map(|duration| duration.as_millis() as u64),
                        send_committed = failure.send_committed,
                        shared_failure_wave = failure.shared_failure_wave,
                        "token refresh failed"
                    );
                    refresh_failed_ids.push(id);
                    let has_available = if failure.shared_failure_wave {
                        // The leader owns the credential-health mutation for this wave. A waiter
                        // only excludes this credential from its own request; repeating an auth
                        // cooldown, invalid-grant disable, or Retry-After here would turn caller
                        // concurrency into health-state amplification.
                        local_excluded_ids.insert(id);
                        health_neutral_refresh_error = Some(failure.into());
                        self.entries.lock().iter().any(|entry| !entry.disabled)
                    } else if !refresh_failure_requires_health_action(&failure) {
                        // Local coordination/admission/persistence failures before the refresh
                        // request is committed do not describe credential health. They are
                        // request-local retry signals only; recording them as credential failures
                        // turns Redis/PgSQL jitter into account disable/cooldown amplification.
                        local_excluded_ids.insert(id);
                        health_neutral_refresh_error = Some(failure.into());
                        self.entries.lock().iter().any(|entry| !entry.disabled)
                    } else {
                        match failure.kind {
                            RefreshFailureKind::InvalidGrant => {
                                self.report_refresh_token_invalid_deferred(id)
                            }
                            RefreshFailureKind::CredentialAuth => {
                                self.report_transient_failure_kind(
                                    id,
                                    None,
                                    TransientFailureKind::Auth,
                                    failure.retry_after,
                                    format!(
                                        "token_refresh_{}",
                                        RefreshFailureKind::CredentialAuth.as_str()
                                    ),
                                )?;
                                self.report_refresh_failure(id)
                            }
                            RefreshFailureKind::RateLimited => self.report_transient_failure_kind(
                                id,
                                None,
                                TransientFailureKind::RateLimit,
                                failure.retry_after,
                                format!(
                                    "token_refresh_{}",
                                    RefreshFailureKind::RateLimited.as_str()
                                ),
                            )?,
                            _ => {
                                local_excluded_ids.insert(id);
                                health_neutral_refresh_error = Some(failure.into());
                                self.entries.lock().iter().any(|entry| !entry.disabled)
                            }
                        }
                    };
                    drop(in_flight_lease);
                    attempt_count += 1;
                    if !has_available {
                        let mut scheduler = LocalSchedulerError::new(
                            LocalSchedulerErrorKind::AllDisabled,
                            format!("所有账号均已禁用（0/{total}）"),
                        );
                        scheduler.refresh_failed_ids = refresh_failed_ids;
                        return Err(scheduler.into());
                    }
                }
            }
        }
    }

    /// 选择优先级最高的未禁用凭据作为当前凭据（内部方法）
    ///
    /// 纯粹按优先级选择，不排除当前凭据，用于优先级变更后立即生效
    fn select_highest_priority(&self) {
        let entries = self.entries.lock();
        let mut current_id = self.current_id.lock();

        // 选择优先级最高的未禁用凭据（不排除当前凭据）
        if let Some(best) = entries
            .iter()
            .filter(|entry| Self::entry_is_scheduler_available(entry))
            .min_by_key(|e| e.credentials.priority)
        {
            if best.id != *current_id {
                tracing::info!(
                    "优先级变更后切换凭据: #{} -> #{}（优先级 {}）",
                    *current_id,
                    best.id,
                    best.credentials.priority
                );
                *current_id = best.id;
            }
        }
    }

    /// 尝试使用指定凭据获取有效 Token
    ///
    /// 使用双重检查锁定模式，确保同一时间只有一个刷新操作
    ///
    /// # Arguments
    /// * `id` - 凭据 ID，用于更新正确的条目
    /// * `credentials` - 凭据信息
    async fn reload_credential_for_refresh_until(
        &self,
        id: u64,
        deadline: tokio::time::Instant,
    ) -> anyhow::Result<KiroCredentials> {
        let Some(store) = self.postgres_store.as_ref() else {
            let entries = self.entries.lock();
            return entries
                .iter()
                .find(|entry| entry.id == id)
                .map(|entry| entry.credentials.clone())
                .ok_or_else(|| {
                    anyhow::Error::new(RefreshFailure::new(
                        RefreshFailureStage::Internal,
                        RefreshFailureKind::Internal,
                        None,
                        None,
                        false,
                    ))
                });
        };
        let authoritative = credential_pgsql_sync_until(
            "等待跨实例刷新时读取 PgSQL 权威凭据",
            deadline,
            store.load_credential_with_runtime_state(id),
        )
        .await
        .map_err(|_| {
            let kind = if tokio::time::Instant::now() >= deadline {
                RefreshFailureKind::Timeout
            } else {
                RefreshFailureKind::Persistence
            };
            anyhow::Error::new(RefreshFailure::new(
                RefreshFailureStage::Persistence,
                kind,
                None,
                None,
                false,
            ))
        })?;
        let (latest, runtime_state) = authoritative.ok_or_else(|| {
            anyhow::Error::new(RefreshFailure::new(
                RefreshFailureStage::Coordination,
                RefreshFailureKind::Coordination,
                None,
                None,
                false,
            ))
        })?;
        let mut entries = self.entries.lock();
        let entry = entries
            .iter_mut()
            .find(|entry| entry.id == id)
            .ok_or_else(|| {
                anyhow::Error::new(RefreshFailure::new(
                    RefreshFailureStage::Internal,
                    RefreshFailureKind::Internal,
                    None,
                    None,
                    false,
                ))
            })?;
        if latest.storage_revision >= entry.credentials.storage_revision {
            entry.credentials = latest;
            Self::recompute_entry_disabled(entry);
        }
        if let Some(state) = runtime_state.as_ref() {
            Self::apply_runtime_state_if_newer(entry, state);
        }
        Ok(entry.credentials.clone())
    }

    #[cfg(test)]
    async fn try_ensure_token(
        &self,
        id: u64,
        credentials: &KiroCredentials,
        update_refresh_health: bool,
    ) -> anyhow::Result<CallContext> {
        self.try_ensure_token_with_budgets_and_auxiliary_budget(
            id,
            credentials,
            update_refresh_health,
            TokenRefreshBudgets::default(),
            None,
        )
        .await
    }

    async fn try_ensure_token_with_auxiliary_budget(
        &self,
        id: u64,
        credentials: &KiroCredentials,
        update_refresh_health: bool,
        auxiliary_attempt_budget: Option<Arc<AuxiliaryAttemptBudget>>,
        request_kiro_version: Option<&str>,
    ) -> anyhow::Result<CallContext> {
        self.try_ensure_token_with_budgets_and_auxiliary_budget_and_lead(
            id,
            credentials,
            update_refresh_health,
            TokenRefreshBudgets::default(),
            auxiliary_attempt_budget,
            None,
            request_kiro_version,
        )
        .await
    }

    #[cfg(test)]
    async fn try_ensure_token_with_budgets(
        &self,
        id: u64,
        credentials: &KiroCredentials,
        update_refresh_health: bool,
        budgets: TokenRefreshBudgets,
    ) -> anyhow::Result<CallContext> {
        self.try_ensure_token_with_budgets_and_auxiliary_budget(
            id,
            credentials,
            update_refresh_health,
            budgets,
            None,
        )
        .await
    }

    #[cfg(test)]
    async fn try_ensure_token_with_budgets_and_auxiliary_budget(
        &self,
        id: u64,
        credentials: &KiroCredentials,
        update_refresh_health: bool,
        budgets: TokenRefreshBudgets,
        auxiliary_attempt_budget: Option<Arc<AuxiliaryAttemptBudget>>,
    ) -> anyhow::Result<CallContext> {
        self.try_ensure_token_with_budgets_and_auxiliary_budget_and_lead(
            id,
            credentials,
            update_refresh_health,
            budgets,
            auxiliary_attempt_budget,
            None,
            None,
        )
        .await
    }

    // 请求级版本快照需要贯穿刷新与恢复路径，与既有预算参数并列传入。
    #[allow(clippy::too_many_arguments)]
    async fn try_ensure_token_with_budgets_and_auxiliary_budget_and_lead(
        &self,
        id: u64,
        credentials: &KiroCredentials,
        update_refresh_health: bool,
        budgets: TokenRefreshBudgets,
        auxiliary_attempt_budget: Option<Arc<AuxiliaryAttemptBudget>>,
        refresh_lead: Option<StdDuration>,
        request_kiro_version: Option<&str>,
    ) -> anyhow::Result<CallContext> {
        // API Key 凭据直接使用 kiro_api_key 作为 Bearer Token，无需刷新
        if credentials.is_api_key_credential() {
            let credentials = self.resolve_proxy_for_credential(credentials.clone())?;
            let token = credentials
                .kiro_api_key
                .clone()
                .ok_or_else(|| anyhow::anyhow!("API Key 凭据缺少 kiroApiKey"))?;
            return Ok(CallContext {
                id,
                credentials,
                token,
                sticky_bound: false,
                fallback_from_sticky: false,
                in_flight_lease: None,
            });
        }

        // `is_token_expired` includes a five-minute safety margin. Using the wider ten-minute
        // "expiring soon" window here makes a freshly issued short-lived token immediately
        // refreshable again, so lock waiters serialize duplicate refresh sends instead of
        // coalescing behind the first successful refresh.
        let needs_refresh = token_needs_refresh(credentials, refresh_lead);
        let deadlines = budgets.deadlines()?;

        let creds = if needs_refresh {
            // 同一凭据只允许一个刷新任务；不同凭据互不阻塞。
            let refresh_state = self.refresh_state_for_credential(id);
            let _guard =
                acquire_refresh_lock_until(&refresh_state.gate, deadlines.coordination, id).await?;
            let refresh_reset_generation = refresh_state.generation();

            // 第二次检查：获取锁后重新读取凭据，因为其他请求可能已经完成刷新
            let current_creds = {
                let entries = self.entries.lock();
                entries
                    .iter()
                    .find(|e| e.id == id)
                    .map(|e| e.credentials.clone())
                    .ok_or_else(|| anyhow::anyhow!("凭据 #{} 不存在", id))?
            };

            if token_needs_refresh(&current_creds, refresh_lead) {
                let current_creds_for_proxy = self
                    .resolve_proxy_for_credential(current_creds.clone())
                    .map_err(|_| {
                        anyhow::Error::new(RefreshFailure::new(
                            RefreshFailureStage::Validation,
                            RefreshFailureKind::InvalidConfiguration,
                            None,
                            None,
                            false,
                        ))
                    })?;
                let effective_proxy = current_creds_for_proxy.effective_proxy(self.proxy.as_ref());
                let refresh_identity = {
                    let mut config = self.runtime_config();
                    if let Some(version) = request_kiro_version {
                        config.pin_kiro_version_for_request(version.to_string());
                    }
                    RefreshAttemptIdentity::from_refresh_request(
                        &current_creds_for_proxy,
                        &config,
                        effective_proxy.as_ref(),
                    )
                };
                if let Some(failure) = refresh_state.replay_failure(
                    &refresh_identity,
                    Instant::now(),
                    update_refresh_health,
                ) {
                    tracing::debug!(
                        credential_id = id,
                        refresh_stage = failure.stage.as_str(),
                        refresh_kind = failure.kind.as_str(),
                        "coalesced token refresh caller reused the current typed failure wave"
                    );
                    if update_refresh_health
                        && !failure.shared_failure_wave
                        && refresh_failure_requires_health_action(&failure)
                    {
                        self.apply_refresh_health_action(id, &failure, None, deadlines.total)
                            .await?;
                        return Err(failure.into_shared_failure_wave().into());
                    }
                    return Err(failure.into());
                }
                let mut redis_refresh_lease: Option<RedisRefreshLease> = None;
                let send_started = Arc::new(AtomicBool::new(false));
                let persisted_storage_revision = Arc::new(AtomicU64::new(0));
                let mut redis_lease_drop_guard = None;
                let mut refreshed_by_peer = None;
                if self.redis_store.is_some() {
                    match self
                        .begin_distributed_refresh_until(
                            id,
                            refresh_identity,
                            update_refresh_health,
                            deadlines.coordination,
                        )
                        .await?
                    {
                        DistributedRefreshDecision::Leader(lease) => {
                            redis_lease_drop_guard = self.redis_store.as_ref().map(|redis| {
                                RedisRefreshLeaseDropGuard::new(
                                    redis.clone(),
                                    self.postgres_store.clone(),
                                    lease.clone(),
                                    send_started.clone(),
                                    persisted_storage_revision.clone(),
                                    current_creds.access_token.clone(),
                                )
                            });
                            redis_refresh_lease = Some(lease);
                        }
                        DistributedRefreshDecision::Replay(failure) => {
                            self.remember_refresh_block(
                                id,
                                current_creds.storage_revision,
                                &failure,
                                failure.wave_until,
                            );
                            return Err(failure.into());
                        }
                        DistributedRefreshDecision::Succeeded {
                            generation,
                            storage_revision,
                        } => {
                            let latest = self
                                .reload_credential_for_refresh_until(id, deadlines.coordination)
                                .await?;
                            let token_changed = latest.access_token != current_creds.access_token;
                            if latest.storage_revision < storage_revision
                                || storage_revision == 0
                                || is_token_expired(&latest)
                                || !token_changed
                            {
                                tracing::warn!(
                                    credential_id = id,
                                    refresh_generation = generation,
                                    announced_storage_revision = storage_revision,
                                    authoritative_storage_revision = latest.storage_revision,
                                    token_changed,
                                    "Redis refresh success did not match the PostgreSQL authority"
                                );
                                return Err(RefreshFailure::new(
                                    RefreshFailureStage::Coordination,
                                    RefreshFailureKind::Coordination,
                                    None,
                                    None,
                                    false,
                                )
                                .into());
                            }
                            refreshed_by_peer = Some(latest);
                        }
                    }
                }

                if let Some(latest) = refreshed_by_peer {
                    refresh_state.clear_failure();
                    latest
                } else {
                    let (refresh_source, refresh_source_for_proxy, refresh_effective_proxy) =
                        if let Some(lease) = redis_refresh_lease.as_ref() {
                            let authoritative = self
                                .reload_credential_for_refresh_until(id, deadlines.coordination)
                                .await?;
                            Self::ensure_refresh_state_generation(
                                &refresh_state,
                                refresh_reset_generation,
                                false,
                            )?;
                            let authoritative_for_proxy = self
                                .resolve_proxy_for_credential(authoritative.clone())
                                .map_err(|_| {
                                    anyhow::Error::new(RefreshFailure::new(
                                        RefreshFailureStage::Validation,
                                        RefreshFailureKind::InvalidConfiguration,
                                        None,
                                        None,
                                        false,
                                    ))
                                })?;
                            let authoritative_proxy =
                                authoritative_for_proxy.effective_proxy(self.proxy.as_ref());
                            let authoritative_identity = {
                                let mut config = self.runtime_config();
                                if let Some(version) = request_kiro_version {
                                    config.pin_kiro_version_for_request(version.to_string());
                                }
                                RefreshAttemptIdentity::from_refresh_request(
                                    &authoritative_for_proxy,
                                    &config,
                                    authoritative_proxy.as_ref(),
                                )
                            };
                            if lease.identity != authoritative_identity.0 {
                                let failure = RefreshFailure::new(
                                    RefreshFailureStage::Coordination,
                                    RefreshFailureKind::Coordination,
                                    None,
                                    None,
                                    false,
                                );
                                let failure = self
                                    .complete_or_cancel_distributed_refresh_failure_until(
                                        lease,
                                        &failure,
                                        false,
                                        deadlines.total,
                                    )
                                    .await?;
                                if let Some(guard) = redis_lease_drop_guard.as_mut() {
                                    guard.disarm();
                                }
                                return Err(failure.into());
                            }
                            (authoritative, authoritative_for_proxy, authoritative_proxy)
                        } else {
                            (
                                current_creds.clone(),
                                current_creds_for_proxy.clone(),
                                effective_proxy.clone(),
                            )
                        };
                    let mut cancellation_guard = RefreshFailureWaveDropGuard::new(
                        refresh_state.clone(),
                        refresh_identity,
                        refresh_reset_generation,
                        send_started.clone(),
                    );
                    let refreshed_and_persisted = async {
                        // Validate the final refresh source after any Redis/PostgreSQL authority
                        // reload, but before constructing an HTTP client or consuming admission.
                        // Invalid local configuration is health-neutral and must not create
                        // avoidable client-cache/RPM/concurrency pressure during a failure wave.
                        validate_refresh_token(&refresh_source_for_proxy)?;
                        let mut config = self.runtime_config();
                        if let Some(version) = request_kiro_version {
                            config.pin_kiro_version_for_request(version.to_string());
                        }
                        let admission = RefreshSendAdmission::new_with_send_started_marker(
                            auxiliary_attempt_budget.clone(),
                            self.auxiliary_concurrency_controller(),
                            self.auxiliary_runtime.token_refresh_admission_controller(),
                            send_started.clone(),
                        );
                        let client = self
                            .refresh_http_client(
                                config.tls_backend,
                                refresh_effective_proxy.as_ref(),
                            )
                            .await
                            .map_err(|_| {
                                anyhow::Error::new(RefreshFailure::new(
                                    RefreshFailureStage::Internal,
                                    RefreshFailureKind::Internal,
                                    None,
                                    None,
                                    false,
                                ))
                            })?;
                        let refresh_result = refresh_token_until(
                            &refresh_source_for_proxy,
                            &config,
                            client,
                            Some(admission),
                            deadlines.work,
                            "Token 刷新上游阶段",
                        )
                        .await;
                        let mut new_creds = refresh_result?;
                        Self::ensure_refresh_state_generation(
                            &refresh_state,
                            refresh_reset_generation,
                            true,
                        )?;
                        new_creds.proxy_url = refresh_source.proxy_url.clone();
                        new_creds.proxy_username = refresh_source.proxy_username.clone();
                        new_creds.proxy_password = refresh_source.proxy_password.clone();
                        new_creds.proxy_resource_id = refresh_source.proxy_resource_id;

                        if is_token_expired(&new_creds)
                            || new_creds.access_token == refresh_source.access_token
                        {
                            return Err(RefreshFailure::new(
                                RefreshFailureStage::ResponseValidate,
                                RefreshFailureKind::MissingToken,
                                Some(200),
                                None,
                                true,
                            )
                            .into());
                        }

                        new_creds = self
                            .persist_refreshed_credential_fields(
                                id,
                                &refresh_source,
                                new_creds,
                                true,
                                None,
                                deadlines.work,
                                deadlines.total,
                            )
                            .await
                            .map_err(|_| {
                                anyhow::Error::new(RefreshFailure::new(
                                    RefreshFailureStage::Persistence,
                                    RefreshFailureKind::Persistence,
                                    None,
                                    None,
                                    true,
                                ))
                            })?;
                        persisted_storage_revision
                            .store(new_creds.storage_revision, Ordering::Release);
                        Ok::<KiroCredentials, anyhow::Error>(new_creds)
                    }
                    .await;
                    if redis_refresh_lease.is_some() {
                        cancellation_guard.disarm();
                    }
                    let refreshed = match (redis_refresh_lease.as_ref(), refreshed_and_persisted) {
                        (Some(lease), Ok(refreshed)) => {
                            Self::ensure_refresh_state_generation(
                                &refresh_state,
                                refresh_reset_generation,
                                true,
                            )?;
                            self.complete_or_cancel_distributed_refresh_success_until(
                                lease,
                                refreshed.storage_revision,
                                deadlines.total,
                            )
                            .await?;
                            if let Some(guard) = redis_lease_drop_guard.as_mut() {
                                guard.disarm();
                            }
                            refreshed
                        }
                        (Some(lease), Err(error)) => {
                            let synthetic_failure = RefreshFailure::new(
                                RefreshFailureStage::Coordination,
                                RefreshFailureKind::Coordination,
                                None,
                                None,
                                false,
                            );
                            let failure = error
                                .downcast_ref::<RefreshFailure>()
                                .unwrap_or(&synthetic_failure);
                            let shared = self
                                .complete_or_cancel_distributed_refresh_failure_until(
                                    lease,
                                    failure,
                                    update_refresh_health,
                                    deadlines.total,
                                )
                                .await?;
                            if let Some(guard) = redis_lease_drop_guard.as_mut() {
                                guard.disarm();
                            }
                            if error.downcast_ref::<RefreshFailure>().is_some() {
                                self.remember_refresh_block(
                                    id,
                                    current_creds.storage_revision,
                                    &shared,
                                    shared.wave_until,
                                );
                                return Err(shared.into());
                            }
                            return Err(error);
                        }
                        (None, Ok(refreshed)) => refreshed,
                        (None, Err(error)) => {
                            if let Some(failure) = error.downcast_ref::<RefreshFailure>() {
                                let now = Instant::now();
                                let delay = refresh_state.record_failure(
                                    refresh_identity,
                                    failure,
                                    now,
                                    update_refresh_health,
                                );
                                self.remember_refresh_block(
                                    id,
                                    current_creds.storage_revision,
                                    failure,
                                    delay.map(|delay| now + delay),
                                );
                                cancellation_guard.disarm();
                                if update_refresh_health
                                    && refresh_failure_requires_health_action(failure)
                                {
                                    self.apply_refresh_health_action(
                                        id,
                                        failure,
                                        None,
                                        deadlines.total,
                                    )
                                    .await?;
                                    return Err(failure.clone().into_shared_failure_wave().into());
                                }
                            }
                            if !send_started.load(Ordering::Acquire) {
                                cancellation_guard.disarm();
                            }
                            return Err(error);
                        }
                    };
                    Self::ensure_refresh_state_generation(
                        &refresh_state,
                        refresh_reset_generation,
                        true,
                    )?;
                    {
                        let mut entries = self.entries.lock();
                        if let Some(entry) = entries.iter_mut().find(|entry| entry.id == id) {
                            Self::merge_refresh_fields(&mut entry.credentials, &refreshed);
                        }
                    }
                    if let Some(redis) = &self.redis_store {
                        let payload =
                            token_refreshed_event_payload(&self.scheduler_instance_id, id);
                        match tokio::time::timeout_at(
                            deadlines.total,
                            redis.publish_credentials_changed(payload),
                        )
                        .await
                        {
                            Ok(Ok(())) => {}
                            Ok(Err(err)) => tracing::warn!(
                                credential_id = id,
                                "发布 Token 刷新通知失败，其他实例将通过定时同步恢复: {}",
                                err
                            ),
                            Err(_) => tracing::warn!(
                                credential_id = id,
                                "发布 Token 刷新通知超过总期限，其他实例将通过定时同步恢复"
                            ),
                        }
                    }
                    cancellation_guard.disarm();
                    refresh_state.clear_failure();
                    refreshed
                }
            } else {
                // 其他请求已经完成刷新，直接使用新凭据
                refresh_state.clear_failure();
                tracing::debug!("Token 已被其他请求刷新，跳过刷新");
                current_creds
            }
        } else {
            credentials.clone()
        };

        self.token_context_from_credentials_until(id, creds, update_refresh_health, deadlines.total)
            .await
    }

    async fn token_context_from_credentials_until(
        &self,
        id: u64,
        creds: KiroCredentials,
        update_refresh_health: bool,
        deadline: tokio::time::Instant,
    ) -> anyhow::Result<CallContext> {
        let creds = self.resolve_proxy_for_credential(creds)?;
        let token = creds
            .access_token
            .clone()
            .ok_or_else(|| anyhow::anyhow!("没有可用的 accessToken"))?;

        if update_refresh_health {
            let reset_generation = {
                let mut entries = self.entries.lock();
                if let Some(entry) = entries.iter_mut().find(|e| e.id == id) {
                    let reset_generation =
                        (entry.refresh_failure_count != 0).then_some(entry.runtime_generation);
                    entry.refresh_failure_count = 0;
                    reset_generation
                } else {
                    None
                }
            };
            if let Some(expected_generation) = reset_generation {
                self.persist_runtime_patch_best_effort_until(
                    id,
                    CredentialRuntimeStatePatch {
                        refresh_failure_count: Some(0),
                        expected_generation: Some(expected_generation),
                        ..Default::default()
                    },
                    deadline,
                )
                .await;
            }
        }

        Ok(CallContext {
            id,
            credentials: creds,
            token,
            sticky_bound: false,
            fallback_from_sticky: false,
            in_flight_lease: None,
        })
    }

    fn resolve_proxy_for_credential(
        &self,
        mut creds: KiroCredentials,
    ) -> anyhow::Result<KiroCredentials> {
        if creds.proxy_url.is_some() {
            return Ok(creds);
        }
        let availability = {
            let resources = self.proxy_resources.lock();
            credential_proxy_availability(&creds, &resources)
        };
        let Some(availability) = availability else {
            return Ok(creds);
        };

        match availability {
            ProxyResourceAvailability::Available(resource) => {
                creds.proxy_url = Some(resource.proxy_url);
                creds.proxy_username = resource.proxy_username;
                creds.proxy_password = resource.proxy_password;
                Ok(creds)
            }
            unavailable => Err(proxy_unavailable_error(creds.id, unavailable)),
        }
    }

    fn preserve_proxy_fields(
        mut credentials: KiroCredentials,
        source: &KiroCredentials,
    ) -> KiroCredentials {
        credentials.proxy_url = source.proxy_url.clone();
        credentials.proxy_username = source.proxy_username.clone();
        credentials.proxy_password = source.proxy_password.clone();
        credentials.proxy_resource_id = source.proxy_resource_id;
        credentials
    }

    fn credential_from_entry(entry: &CredentialEntry) -> KiroCredentials {
        let mut cred = entry.credentials.clone();
        cred.id = Some(entry.id);
        cred.disabled = if entry.runtime_persistence_degraded {
            entry.credentials.disabled
        } else {
            entry.disabled
        };
        cred.canonicalize_auth_method();
        cred.normalize_supported_models();
        cred.normalize_api_key_defaults();
        cred.normalize_external_idp_defaults();
        cred
    }

    /// 池里已有同一 refreshToken（API Key 凭据比较 kiroApiKey）时返回“凭据已存在”。
    fn ensure_credential_not_duplicated(&self, credential: &KiroCredentials) -> anyhow::Result<()> {
        let api_key = credential.is_api_key_credential();
        let (secret, label) = if api_key {
            (credential.kiro_api_key.as_deref(), "kiroApiKey")
        } else {
            (credential.refresh_token.as_deref(), "refreshToken")
        };
        let secret = secret.ok_or_else(|| anyhow::anyhow!("缺少 {}", label))?;
        let candidate = sha256_hex(secret);
        let duplicate = self.entries.lock().iter().any(|entry| {
            let existing = if api_key {
                entry.credentials.kiro_api_key.as_deref()
            } else {
                entry.credentials.refresh_token.as_deref()
            };
            existing.map(sha256_hex).as_deref() == Some(candidate.as_str())
        });
        if duplicate {
            anyhow::bail!("凭据已存在（{} 重复）", label);
        }
        Ok(())
    }

    fn ensure_machine_id_available(
        &self,
        credentials: &KiroCredentials,
        excluded_id: Option<u64>,
    ) -> anyhow::Result<()> {
        let config = self.runtime_config();
        let candidate = machine_id::generate_from_credentials(credentials, &config);
        let conflict = {
            let entries = self.entries.lock();
            entries
                .iter()
                .filter(|entry| Some(entry.id) != excluded_id)
                .find(|entry| {
                    machine_id::generate_from_credentials(&entry.credentials, &config) == candidate
                })
                .map(|entry| entry.id)
        };
        if let Some(other_id) = conflict {
            anyhow::bail!(
                "machineId 与账号 #{} 冲突：每个账号必须使用独立 machineId",
                other_id
            );
        }
        Ok(())
    }

    fn merge_refresh_fields(target: &mut KiroCredentials, source: &KiroCredentials) {
        target.access_token = source.access_token.clone();
        target.refresh_token = source.refresh_token.clone();
        target.profile_arn = source.profile_arn.clone();
        target.expires_at = source.expires_at.clone();
        target.scopes = source.scopes.clone();
        target.created_at = source.created_at.clone();
        target.updated_at = source.updated_at.clone();
        target.storage_revision = source.storage_revision;
    }

    fn merge_credential_update(
        base: &KiroCredentials,
        requested: &KiroCredentials,
        current: &KiroCredentials,
    ) -> anyhow::Result<KiroCredentials> {
        if base.id != requested.id || base.id != current.id {
            anyhow::bail!("凭据 CAS 三方合并的 id 不一致");
        }
        let base_filter = (base.model_filter_mode, &base.supported_models);
        let requested_filter = (requested.model_filter_mode, &requested.supported_models);
        let current_filter = (current.model_filter_mode, &current.supported_models);
        if requested_filter != base_filter
            && current_filter != base_filter
            && current_filter != requested_filter
        {
            anyhow::bail!("账号模型筛选已被其他实例并发修改");
        }
        let base_value = serde_json::to_value(base)?;
        let requested_value = serde_json::to_value(requested)?;
        let mut merged_value = serde_json::to_value(current)?;
        let base_fields = base_value
            .as_object()
            .ok_or_else(|| anyhow::anyhow!("凭据基线不是 JSON 对象"))?;
        let requested_fields = requested_value
            .as_object()
            .ok_or_else(|| anyhow::anyhow!("凭据更新不是 JSON 对象"))?;
        let merged_fields = merged_value
            .as_object_mut()
            .ok_or_else(|| anyhow::anyhow!("当前凭据不是 JSON 对象"))?;
        let changed_fields: HashSet<&String> = base_fields
            .keys()
            .chain(requested_fields.keys())
            .filter(|key| base_fields.get(*key) != requested_fields.get(*key))
            .collect();
        for key in changed_fields {
            let base_value = base_fields.get(key);
            let requested_value = requested_fields.get(key);
            let current_value = merged_fields.get(key);
            if current_value != base_value && current_value != requested_value {
                anyhow::bail!("凭据字段 {} 已被其他实例并发修改", key);
            }
            if let Some(value) = requested_fields.get(key) {
                merged_fields.insert(key.clone(), value.clone());
            } else {
                merged_fields.remove(key);
            }
        }

        let mut merged: KiroCredentials = serde_json::from_value(merged_value)?;
        merged.id = current.id;
        merged.created_at = current.created_at.clone();
        merged.updated_at = current.updated_at.clone();
        merged.storage_revision = current.storage_revision;
        merged.canonicalize_auth_method();
        merged.normalize_supported_models();
        merged.normalize_api_key_defaults();
        merged.normalize_external_idp_defaults();
        Ok(merged)
    }

    fn credential_update_is_applied(
        base: &KiroCredentials,
        requested: &KiroCredentials,
        current: &KiroCredentials,
    ) -> anyhow::Result<bool> {
        let base_value = serde_json::to_value(base)?;
        let requested_value = serde_json::to_value(requested)?;
        let current_value = serde_json::to_value(current)?;
        let base_fields = base_value
            .as_object()
            .ok_or_else(|| anyhow::anyhow!("凭据基线不是 JSON 对象"))?;
        let requested_fields = requested_value
            .as_object()
            .ok_or_else(|| anyhow::anyhow!("凭据更新不是 JSON 对象"))?;
        let current_fields = current_value
            .as_object()
            .ok_or_else(|| anyhow::anyhow!("当前凭据不是 JSON 对象"))?;
        Ok(base_fields
            .keys()
            .chain(requested_fields.keys())
            .filter(|key| base_fields.get(*key) != requested_fields.get(*key))
            .all(|key| current_fields.get(key) == requested_fields.get(key)))
    }

    fn credential_runtime_patch_is_applied(
        base: &KiroCredentials,
        requested: &KiroCredentials,
        current: &KiroCredentials,
        runtime: Option<&CredentialRuntimeStateRow>,
        patch: &CredentialRuntimeStatePatch,
    ) -> anyhow::Result<bool> {
        if !Self::credential_update_is_applied(base, requested, current)?
            || patch
                .credential_disabled
                .is_some_and(|disabled| current.disabled != disabled)
            || patch.last_used_at.is_some()
        {
            return Ok(false);
        }
        let Some(runtime) = runtime else {
            return Ok(false);
        };
        if let Some(expected_generation) = patch.expected_generation {
            let applied_generation = expected_generation
                .checked_add(u64::from(patch.advance_generation))
                .ok_or_else(|| anyhow::anyhow!("凭据运行态 generation 已溢出"))?;
            if runtime.generation != applied_generation {
                return Ok(false);
            }
        }
        if patch
            .failure_count
            .is_some_and(|value| runtime.failure_count != value)
            || patch
                .refresh_failure_count
                .is_some_and(|value| runtime.refresh_failure_count != value)
            || patch
                .warmup_remaining
                .is_some_and(|value| runtime.warmup_remaining != value)
        {
            return Ok(false);
        }
        Ok(match &patch.disabled_reason {
            CredentialRuntimeDisabledReasonPatch::Preserve => true,
            CredentialRuntimeDisabledReasonPatch::Set(reason) => {
                runtime.disabled_reason.as_ref() == Some(reason)
            }
            CredentialRuntimeDisabledReasonPatch::Clear => runtime.disabled_reason.is_none(),
        })
    }

    fn refresh_fields_match(
        current: &KiroCredentials,
        requested: &CredentialRefreshFieldsPatch,
    ) -> bool {
        requested
            .access_token
            .as_ref()
            .is_none_or(|value| current.access_token.as_ref() == Some(value))
            && requested
                .refresh_token
                .as_ref()
                .is_none_or(|value| current.refresh_token.as_ref() == Some(value))
            && requested
                .profile_arn
                .as_ref()
                .is_none_or(|value| current.profile_arn.as_ref() == Some(value))
            && requested
                .expires_at
                .as_ref()
                .is_none_or(|value| current.expires_at.as_ref() == Some(value))
            && requested
                .scopes
                .as_ref()
                .is_none_or(|value| current.scopes.as_ref() == Some(value))
    }

    async fn persist_refreshed_credential_fields(
        &self,
        id: u64,
        expected_credentials: &KiroCredentials,
        refreshed_credentials: KiroCredentials,
        accept_fresh_conflict: bool,
        rejected_access_token: Option<&str>,
        work_deadline: tokio::time::Instant,
        reconciliation_deadline: tokio::time::Instant,
    ) -> anyhow::Result<KiroCredentials> {
        let Some(store) = &self.postgres_store else {
            return Ok(refreshed_credentials);
        };
        let expected = CredentialRefreshExpectedContext::from_credentials(expected_credentials)?;
        let patch = CredentialRefreshFieldsPatch {
            access_token: refreshed_credentials.access_token.clone(),
            refresh_token: refreshed_credentials.refresh_token.clone(),
            profile_arn: refreshed_credentials.profile_arn.clone(),
            expires_at: refreshed_credentials.expires_at.clone(),
            scopes: refreshed_credentials.scopes.clone(),
        };
        let first_attempt = credential_pgsql_sync_until(
            "Token 刷新后字段级 CAS 写入 PgSQL",
            work_deadline,
            store.update_credential_refresh_fields_cas(id, &expected, &patch),
        )
        .await;
        let outcome = match first_attempt {
            Ok(outcome) => outcome,
            Err(first_err) => {
                tracing::warn!(
                    credential_id = id,
                    "Token 字段级 CAS 首次结果不确定，使用相同前置条件安全重试: {}",
                    first_err
                );
                match credential_pgsql_sync_until(
                    "Token 刷新后字段级 CAS 安全重试",
                    reconciliation_deadline,
                    store.update_credential_refresh_fields_cas(id, &expected, &patch),
                )
                .await
                {
                    Ok(outcome) => outcome,
                    Err(retry_err) => {
                        let current = credential_pgsql_sync_until(
                            "Token 刷新 CAS 未知提交后读取 PgSQL 权威凭据",
                            reconciliation_deadline,
                            store.load_credential(id),
                        )
                        .await?;
                        if let Some(current) = current {
                            if Self::refresh_fields_match(&current, &patch) {
                                return Ok(current);
                            }
                        }
                        return Err(anyhow::anyhow!(
                            "Token 刷新 CAS 结果不确定；首次错误: {}；重试错误: {}",
                            first_err,
                            retry_err
                        ));
                    }
                }
            }
        };
        match outcome {
            CredentialRefreshFieldsCasOutcome::Applied(saved) => Ok(saved),
            CredentialRefreshFieldsCasOutcome::Conflict {
                current: Some(current),
            } if Self::refresh_fields_match(&current, &patch)
                || (accept_fresh_conflict
                    && !is_token_expired(&current)
                    && rejected_access_token.is_none_or(|rejected| {
                        current.access_token.as_deref() != Some(rejected)
                    })) =>
            {
                tracing::debug!(
                    credential_id = id,
                    "Token 已由其他写入刷新，采用 PgSQL 权威凭据"
                );
                Ok(current)
            }
            CredentialRefreshFieldsCasOutcome::Conflict { current: Some(_) } => {
                anyhow::bail!("凭据 #{} 刷新上下文已变更，拒绝写入旧刷新结果", id)
            }
            CredentialRefreshFieldsCasOutcome::Conflict { current: None } => {
                anyhow::bail!("凭据 #{} 已删除，拒绝写入刷新结果", id)
            }
        }
    }

    fn apply_runtime_state_if_newer(
        entry: &mut CredentialEntry,
        state: &CredentialRuntimeStateRow,
    ) -> bool {
        if state.revision <= entry.runtime_revision {
            return false;
        }
        let persisted_reason = state
            .disabled_reason
            .as_deref()
            .and_then(DisabledReason::from_str);
        let next_reason = persisted_reason
            .or_else(|| entry.credentials.disabled.then_some(DisabledReason::Manual));
        let next_disabled = entry.runtime_persistence_quarantined || next_reason.is_some();
        let changed = entry.failure_count != state.failure_count
            || entry.refresh_failure_count != state.refresh_failure_count
            || entry.warmup_remaining != state.warmup_remaining
            || entry.runtime_generation != state.generation
            || entry.disabled != next_disabled
            || entry.disabled_reason != next_reason;
        entry.failure_count = state.failure_count;
        entry.refresh_failure_count = state.refresh_failure_count;
        entry.warmup_remaining = state.warmup_remaining;
        entry.disabled = next_disabled;
        entry.disabled_reason = next_reason;
        entry.runtime_generation = state.generation;
        entry.runtime_revision = state.revision;
        changed
    }

    fn recompute_entry_disabled(entry: &mut CredentialEntry) {
        if entry.credentials.disabled && entry.disabled_reason.is_none() {
            entry.disabled_reason = Some(DisabledReason::Manual);
        }
        entry.disabled = entry.runtime_persistence_quarantined
            || entry.credentials.disabled
            || entry.disabled_reason.is_some();
    }

    /// Credentials that could take a request right now apart from concurrency: enabled, not
    /// quota-blocked, proxy usable and not cooling down. Used for the pool circuit ratio.
    fn local_dispatchable_credential_count(&self) -> usize {
        let entries = self.entries.lock();
        let proxy_resources = self.proxy_resources.lock();
        let now = Instant::now();
        entries
            .iter()
            .filter(|entry| {
                Self::entry_is_scheduler_available(entry)
                    && credential_proxy_is_dispatchable(&entry.credentials, &proxy_resources)
                    && entry_any_cooldown_remaining(entry, now).is_none()
            })
            .count()
    }

    fn entry_is_scheduler_available(entry: &CredentialEntry) -> bool {
        !entry.disabled && !entry.account_quota_blocked()
    }

    fn any_scheduler_available(entries: &[CredentialEntry]) -> bool {
        entries.iter().any(Self::entry_is_scheduler_available)
    }

    // Only a positive, fully consumed upstream limit is conclusive. A missing
    // breakdown deserializes as 0/0. Overage and the billing boundary matter.
    fn confirmed_exhaustion(info: &CredentialAccountInfoRow, now: DateTime<Utc>) -> bool {
        info.usage_limit.is_finite()
            && info.usage_limit > 0.0
            && info.current_usage.is_finite()
            && info.current_usage >= info.usage_limit
            && info.remaining.is_finite()
            && info.remaining <= 0.0
            && info
                .overage_status
                .as_deref()
                .is_some_and(|s| s.trim().eq_ignore_ascii_case("disabled"))
            && info
                .next_reset_at
                .is_none_or(|reset| reset.is_finite() && reset > now.timestamp() as f64)
    }

    fn account_info_quota_block_until(
        entry: &CredentialEntry,
        info: &CredentialAccountInfoRow,
        now: DateTime<Utc>,
    ) -> Option<DateTime<Utc>> {
        let checked = DateTime::parse_from_rfc3339(&info.checked_at)
            .ok()?
            .with_timezone(&Utc);
        if checked > now {
            return None;
        }
        // Old API-key snapshots may contain only the actual remaining field.
        // Keep their existing temporary guard without making it a durable ban.
        let legacy_key = entry.credentials.is_api_key_credential()
            && info.usage_limit == 0.0
            && info.current_usage == 0.0
            && info
                .overage_status
                .as_deref()
                .is_some_and(|s| s.trim().eq_ignore_ascii_case("disabled"))
            && info.remaining.is_finite()
            && info.remaining <= 0.0;
        if !legacy_key && !Self::confirmed_exhaustion(info, now) {
            return None;
        }
        let mut until = checked
            .checked_add_signed(chrono::Duration::from_std(ACCOUNT_INFO_QUOTA_GUARD_TTL).ok()?)?;
        if let Some(reset) = info.next_reset_at {
            until = until.min(DateTime::from_timestamp(reset as i64, 0)?);
        }
        (until > now).then_some(until)
    }

    fn apply_account_info_quota_guard(
        entry: &mut CredentialEntry,
        account_info: Option<&CredentialAccountInfoRow>,
    ) -> bool {
        let until = account_info
            .and_then(|info| Self::account_info_quota_block_until(entry, info, Utc::now()));
        let changed = entry.account_quota_block_until != until;
        entry.account_quota_block_until = until;
        changed
    }

    /// Called only on a successful live usage query, never on a cache hit or reload.
    /// The existing disable path persists the reason, clears sticky state and reselects.
    fn apply_live_quota(&self, id: u64, revision: u64, usage: &UsageLimitsResponse) {
        let info = Self::account_info_row_from_usage_limits(usage);
        if Self::confirmed_exhaustion(&info, Utc::now()) {
            self.disable_for_quota(id, Some(revision));
        }
    }

    fn account_info_row_from_usage_limits(
        usage_limits: &UsageLimitsResponse,
    ) -> CredentialAccountInfoRow {
        let current_usage = usage_limits.current_usage();
        let usage_limit = usage_limits.usage_limit();
        let remaining = (usage_limit - current_usage).max(0.0);
        let usage_percentage = if usage_limit > 0.0 {
            (current_usage / usage_limit * 100.0).min(100.0)
        } else {
            0.0
        };
        let credit_bonus = usage_limits.active_bonus_limit().max(0.0);
        let credit_base = (usage_limit - credit_bonus).max(0.0);

        CredentialAccountInfoRow {
            subscription_title: usage_limits.subscription_title().map(str::to_string),
            current_usage,
            usage_limit,
            remaining,
            usage_percentage,
            credit_limit: usage_limit,
            credit_remaining: remaining,
            credit_base,
            credit_bonus,
            overage_status: usage_limits.overage_status(),
            overage_capability: usage_limits.overage_capability().map(str::to_string),
            overage_cap: usage_limits.overage_cap(),
            overage_rate: usage_limits.overage_rate(),
            current_overages: usage_limits.current_overages(),
            next_reset_at: usage_limits.next_date_reset,
            checked_at: Utc::now().to_rfc3339(),
        }
    }

    async fn refresh_quota_exhausted_account_info_snapshot(&self, id: u64) -> anyhow::Result<()> {
        let usage_limits = self.get_usage_limits_for(id).await?;
        let info = Self::account_info_row_from_usage_limits(&usage_limits);
        if let Some(store) = &self.postgres_store {
            let previous = store
                .save_credential_account_info_returning_previous(id, &info)
                .await?;
            self.record_account_quota_transition(id, previous, &info, "quota_exhausted_refresh");
        }
        self.apply_account_info_snapshot_for_credential(id, &info);
        self.publish_credentials_changed("credential_quota_account_info_refreshed");
        Ok(())
    }

    /// Subscription tier of credential `id` and whether that tier has a model list yet.
    pub(crate) fn credential_subscription_tier(&self, id: u64) -> Option<(&'static str, bool)> {
        let tier = self
            .entries
            .lock()
            .iter()
            .find(|entry| entry.id == id)
            .map(|entry| entry.credentials.subscription_tier())?;
        let has_list = self
            .config
            .read()
            .subscription_model_lists
            .get(tier)
            .is_some_and(|list| !list.models.is_empty());
        Some((tier, has_list))
    }

    /// Stores the model list of a subscription tier. With `only_if_missing`, an existing list is
    /// kept (the automatic Free fetch runs once and never overwrites a manual edit).
    pub(crate) fn set_subscription_model_list(
        &self,
        tier: &str,
        list: crate::model::config::SubscriptionModelList,
        only_if_missing: bool,
    ) -> anyhow::Result<bool> {
        if only_if_missing
            && self
                .config
                .read()
                .subscription_model_lists
                .get(tier)
                .is_some_and(|existing| !existing.models.is_empty())
        {
            return Ok(false);
        }
        let tier = tier.to_string();
        self.update_runtime_config(move |config| {
            if only_if_missing
                && config
                    .subscription_model_lists
                    .get(&tier)
                    .is_some_and(|existing| !existing.models.is_empty())
            {
                return;
            }
            config.subscription_model_lists.insert(tier, list);
        })?;
        Ok(true)
    }

    /// Registers the observer of subscription changes (set once at startup).
    pub(crate) fn set_subscription_tier_observer(&self, observer: SubscriptionTierObserver) {
        let _ = self.subscription_tier_observer.set(observer);
    }

    /// After the upstream rejected a model on credential `id`: refresh its account info
    /// (subscription, quota) in the background, at most once per account per
    /// [`MODEL_REJECTION_REFRESH_INTERVAL`]. A changed subscription reaches the tier observer
    /// through [`Self::get_usage_limits_for`]; dispatch then follows the new tier's model list.
    pub(crate) fn spawn_model_rejection_account_refresh(self: &Arc<Self>, id: u64) {
        // Same preconditions as the quota-exhausted refresh: the snapshot lives in PgSQL.
        if self.postgres_store.is_none() || tokio::runtime::Handle::try_current().is_err() {
            return;
        }
        {
            let now = Instant::now();
            let mut refreshes = self.model_rejection_refreshes.lock();
            if refreshes.get(&id).is_some_and(|started| {
                now.duration_since(*started) < MODEL_REJECTION_REFRESH_INTERVAL
            }) {
                return;
            }
            refreshes.retain(|_, started| {
                now.duration_since(*started) < MODEL_REJECTION_REFRESH_INTERVAL
            });
            refreshes.insert(id, now);
        }
        let manager = Arc::clone(self);
        tokio::spawn(async move {
            match manager.get_usage_limits_for(id).await {
                Ok(usage_limits) => {
                    {
                        let info = Self::account_info_row_from_usage_limits(&usage_limits);
                        if let Some(store) = &manager.postgres_store {
                            match store
                                .save_credential_account_info_returning_previous(id, &info)
                                .await
                            {
                                Ok(previous) => manager.record_account_quota_transition(
                                    id,
                                    previous,
                                    &info,
                                    "model_rejection_refresh",
                                ),
                                Err(error) => tracing::warn!(
                                    credential_id = id,
                                    "模型被拒后保存账号信息失败: {}",
                                    error
                                ),
                            }
                        }
                        manager.apply_account_info_snapshot_for_credential(id, &info);
                        manager.publish_credentials_changed("model_rejection_account_refreshed");
                    }
                    tracing::info!(
                        credential_id = id,
                        subscription_tier = manager
                            .credential_subscription_tier(id)
                            .map_or("unknown", |(tier, _)| tier),
                        "上游拒绝模型后已刷新账号信息"
                    );
                }
                Err(error) => {
                    tracing::warn!(
                        credential_id = id,
                        "上游拒绝模型后刷新账号信息失败: {}",
                        error
                    );
                }
            }
        });
    }

    fn spawn_quota_exhausted_account_info_refresh(self: &Arc<Self>, id: u64) {
        if self.postgres_store.is_none() {
            tracing::debug!(
                credential_id = id,
                "QuotaExceeded 首次打标后跳过主动额度查询：未配置 PgSQL 账号信息快照存储"
            );
            return;
        }
        if tokio::runtime::Handle::try_current().is_err() {
            tracing::debug!(
                credential_id = id,
                "QuotaExceeded 首次打标后跳过主动额度查询：当前线程没有 tokio runtime"
            );
            return;
        }

        let manager = Arc::clone(self);
        tokio::spawn(async move {
            match manager
                .refresh_quota_exhausted_account_info_snapshot(id)
                .await
            {
                Ok(()) => tracing::info!(
                    credential_id = id,
                    "QuotaExceeded 首次打标后已主动刷新账号额度快照"
                ),
                Err(err) => tracing::warn!(
                    credential_id = id,
                    "QuotaExceeded 首次打标后主动刷新账号额度快照失败: {}",
                    err
                ),
            }
        });
    }

    fn apply_loaded_account_info(
        &self,
        account_info: &HashMap<u64, CredentialAccountInfoRow>,
    ) -> bool {
        let mut entries = self.entries.lock();
        let mut changed = false;
        for entry in entries.iter_mut() {
            changed |= Self::apply_account_info_quota_guard(entry, account_info.get(&entry.id));
        }
        changed
    }

    /// Logs a quota state change between two account-info snapshots. Called after the snapshot
    /// is saved, off the request path; the write is queued and never awaited.
    pub(crate) fn record_account_quota_transition(
        &self,
        id: u64,
        previous: Option<AccountQuotaFigures>,
        info: &CredentialAccountInfoRow,
        trigger: &'static str,
    ) {
        let Some(store) = self.postgres_store.clone() else {
            return;
        };
        let next = AccountQuotaFigures {
            current_usage: info.current_usage,
            usage_limit: info.usage_limit,
            current_overages: info.current_overages,
        };
        let Some(kind) = quota_transition(previous, next) else {
            return;
        };
        let (reason, reason_label) = match kind {
            AccountEventKind::OverageStarted => ("account_info_overage_started", "开始超额"),
            AccountEventKind::QuotaExhausted => ("account_info_quota_exhausted", "额度用完"),
            _ => ("account_info_quota_recovered", "额度恢复"),
        };
        let label = self.credential_label_for_audit(id);
        let overage = (next.current_usage - next.usage_limit)
            .max(next.current_overages)
            .max(0.0);
        record_account_event(
            store,
            "system-account-info",
            AccountEvent {
                kind,
                source: AccountSource::Local,
                account_id: id,
                account_label: label,
                reason: reason.to_string(),
                reason_label: reason_label.to_string(),
                detail: serde_json::json!({
                    "trigger": trigger,
                    "currentUsage": next.current_usage,
                    "usageLimit": next.usage_limit,
                    "overage": overage,
                    "previousUsage": previous.map(|figures| figures.current_usage),
                    "subscriptionTitle": info.subscription_title,
                }),
            },
        );
    }

    pub(crate) fn apply_account_info_snapshot_for_credential(
        &self,
        credential_id: u64,
        account_info: &CredentialAccountInfoRow,
    ) -> bool {
        let changed = {
            let mut entries = self.entries.lock();
            let Some(entry) = entries.iter_mut().find(|entry| entry.id == credential_id) else {
                tracing::debug!(
                    credential_id,
                    "账号信息快照已保存，但本地运行态未找到对应凭据，跳过调度态刷新"
                );
                return false;
            };
            Self::apply_account_info_quota_guard(entry, Some(account_info))
        };

        if changed {
            self.select_highest_priority();
            self.notify_dispatch_state_changed();
            self.publish_credentials_changed("credential_account_info_updated");
        }

        changed
    }

    /// 非破坏性地将当前凭据快照 upsert 到 PgSQL。
    ///
    /// 该方法只用于旧数据补全、环境变量凭据导入等 bootstrap 场景。底层
    /// `save_credentials` 不再删除未出现在当前内存快照里的数据库凭据。
    fn persist_credentials(&self) -> anyhow::Result<bool> {
        let credentials: Vec<KiroCredentials> = {
            let entries = self.entries.lock();
            entries.iter().map(Self::credential_from_entry).collect()
        };

        let Some(store) = &self.postgres_store else {
            return Ok(false);
        };
        let store = store.clone();
        let saved = block_on_credential_pgsql("保存凭据到 PgSQL", async move {
            store.save_credentials(&credentials).await
        })?;
        let saved_by_id: HashMap<u64, KiroCredentials> = saved
            .into_iter()
            .filter_map(|credential| credential.id.map(|id| (id, credential)))
            .collect();
        let mut entries = self.entries.lock();
        for entry in entries.iter_mut() {
            let Some(saved) = saved_by_id.get(&entry.id) else {
                continue;
            };
            if saved.storage_revision >= entry.credentials.storage_revision {
                entry.credentials = saved.clone();
                Self::recompute_entry_disabled(entry);
            }
        }
        tracing::debug!("已保存凭据到 PgSQL");
        Ok(true)
    }

    fn persist_credential_update(
        &self,
        base: &KiroCredentials,
        requested: &KiroCredentials,
    ) -> anyhow::Result<KiroCredentials> {
        let id = base
            .id
            .filter(|id| requested.id == Some(*id))
            .ok_or_else(|| anyhow::anyhow!("凭据 CAS 更新缺少一致的 id"))?;
        let saved = if let Some(store) = &self.postgres_store {
            let store = store.clone();
            let base = base.clone();
            let requested = requested.clone();
            block_on_storage("保存凭据到 PgSQL", async move {
                let deadline = tokio::time::Instant::now() + CREDENTIAL_PGSQL_WORKFLOW_TIMEOUT;
                let mut candidate = requested.clone();
                let mut last_error = None;
                for attempt in 1..=4 {
                    match credential_pgsql_sync_until(
                        "保存凭据到 PgSQL",
                        deadline,
                        store.upsert_credential(&candidate),
                    )
                    .await
                    {
                        Ok(CredentialUpsertCasOutcome::Applied(saved)) => return Ok(saved),
                        Ok(CredentialUpsertCasOutcome::Conflict { current }) => {
                            if Self::credential_update_is_applied(&base, &requested, &current)? {
                                return Ok(current);
                            }
                            candidate = Self::merge_credential_update(&base, &requested, &current)?;
                        }
                        Err(err) => {
                            tracing::warn!(
                                credential_id = id,
                                attempt,
                                "凭据 CAS 写入结果不确定，读取 PgSQL 权威值后重试: {}",
                                err
                            );
                            last_error = Some(err);
                            let current = credential_pgsql_sync_until(
                                "凭据 CAS 未知提交后读取 PgSQL 权威值",
                                deadline,
                                store.load_credential(id),
                            )
                            .await?
                            .ok_or_else(|| anyhow::anyhow!("凭据 #{} 已删除", id))?;
                            if Self::credential_update_is_applied(&base, &requested, &current)? {
                                return Ok(current);
                            }
                            candidate = Self::merge_credential_update(&base, &requested, &current)?;
                        }
                    }
                }
                if let Some(err) = last_error {
                    anyhow::bail!("凭据 #{} CAS 在总期限内未确认: {}", id, err);
                }
                anyhow::bail!("凭据 #{} CAS 冲突重试耗尽或超过总期限", id)
            })?
        } else {
            let mut entries = self.entries.lock();
            let entry = entries
                .iter_mut()
                .find(|entry| entry.id == id)
                .ok_or_else(|| anyhow::anyhow!("凭据不存在: {}", id))?;
            let current = Self::credential_from_entry(entry);
            let saved = Self::merge_credential_update(base, requested, &current)?;
            entry.credentials = saved.clone();
            Self::recompute_entry_disabled(entry);
            self.invalidate_model_capability_cohorts();
            return Ok(saved);
        };

        let mut entries = self.entries.lock();
        if let Some(entry) = entries.iter_mut().find(|entry| entry.id == id) {
            if saved.storage_revision >= entry.credentials.storage_revision {
                entry.credentials = saved.clone();
                Self::recompute_entry_disabled(entry);
            }
        }
        self.invalidate_model_capability_cohorts();
        Ok(saved)
    }

    fn persist_credential_update_best_effort(
        &self,
        operation: &'static str,
        base: KiroCredentials,
        requested: KiroCredentials,
    ) {
        let Some(store) = &self.postgres_store else {
            return;
        };
        let Some(id) = base.id.filter(|id| requested.id == Some(*id)) else {
            tracing::warn!("跳过异步凭据持久化：CAS 更新缺少一致的 id");
            return;
        };
        let store = store.clone();
        spawn_best_effort_storage_task(operation, async move {
            let deadline = tokio::time::Instant::now() + CREDENTIAL_PGSQL_WORKFLOW_TIMEOUT;
            let mut candidate = requested.clone();
            let mut last_error = None;
            for attempt in 1..=4 {
                match credential_pgsql_sync_until(
                    operation,
                    deadline,
                    store.upsert_credential(&candidate),
                )
                .await
                {
                    Ok(CredentialUpsertCasOutcome::Applied(_saved)) => return Ok(()),
                    Ok(CredentialUpsertCasOutcome::Conflict { current }) => {
                        if Self::credential_update_is_applied(&base, &requested, &current)? {
                            return Ok(());
                        }
                        candidate = Self::merge_credential_update(&base, &requested, &current)?;
                    }
                    Err(err) => {
                        tracing::warn!(
                            credential_id = id,
                            attempt,
                            "异步凭据 CAS 写入结果不确定，读取 PgSQL 权威值后重试: {}",
                            err
                        );
                        last_error = Some(err);
                        let current = credential_pgsql_sync_until(
                            "异步凭据 CAS 未知提交后读取 PgSQL 权威值",
                            deadline,
                            store.load_credential(id),
                        )
                        .await?
                        .ok_or_else(|| anyhow::anyhow!("凭据 #{} 已删除", id))?;
                        if Self::credential_update_is_applied(&base, &requested, &current)? {
                            return Ok(());
                        }
                        candidate = Self::merge_credential_update(&base, &requested, &current)?;
                    }
                }
            }
            if let Some(err) = last_error {
                anyhow::bail!("凭据 #{} 异步 CAS 在总期限内未确认: {}", id, err);
            }
            anyhow::bail!("凭据 #{} 异步 CAS 冲突重试耗尽或超过总期限", id)
        });
    }

    fn persist_credential_update_with_runtime_patch(
        &self,
        base: &KiroCredentials,
        requested: &KiroCredentials,
        mut patch: CredentialRuntimeStatePatch,
    ) -> anyhow::Result<KiroCredentials> {
        let id = base
            .id
            .filter(|id| requested.id == Some(*id))
            .ok_or_else(|| anyhow::anyhow!("凭据 CAS 更新缺少一致的 id"))?;
        let current_generation = self
            .entries
            .lock()
            .iter()
            .find(|entry| entry.id == id)
            .map(|entry| entry.runtime_generation)
            .ok_or_else(|| anyhow::anyhow!("凭据不存在: {}", id))?;
        patch.expected_generation.get_or_insert(current_generation);
        let Some(store) = &self.postgres_store else {
            let mut entries = self.entries.lock();
            let entry = entries
                .iter_mut()
                .find(|entry| entry.id == id)
                .ok_or_else(|| anyhow::anyhow!("凭据不存在: {}", id))?;
            let current = Self::credential_from_entry(entry);
            let mut saved = Self::merge_credential_update(base, requested, &current)?;
            if let Some(value) = patch.failure_count {
                entry.failure_count = value;
            }
            if let Some(value) = patch.refresh_failure_count {
                entry.refresh_failure_count = value;
            }
            if let Some(value) = patch.warmup_remaining {
                entry.warmup_remaining = value;
            }
            match &patch.disabled_reason {
                CredentialRuntimeDisabledReasonPatch::Preserve => {}
                CredentialRuntimeDisabledReasonPatch::Set(reason) => {
                    entry.disabled_reason = DisabledReason::from_str(reason);
                }
                CredentialRuntimeDisabledReasonPatch::Clear => entry.disabled_reason = None,
            }
            if let Some(disabled) = patch.credential_disabled {
                saved.disabled = disabled;
            }
            if let Some(last_used_at) = patch.last_used_at {
                let replace = entry
                    .last_used_at
                    .as_ref()
                    .is_none_or(|existing| rfc3339_is_after(&last_used_at, existing));
                if replace {
                    entry.last_used_at = Some(last_used_at);
                }
            }
            if patch.advance_generation {
                entry.runtime_generation = entry
                    .runtime_generation
                    .checked_add(1)
                    .ok_or_else(|| anyhow::anyhow!("凭据运行态 generation 已溢出"))?;
            }
            entry.credentials = saved.clone();
            Self::recompute_entry_disabled(entry);
            self.invalidate_model_capability_cohorts();
            return Ok(saved);
        };
        if self.runtime_persistence_recovery_pending_for_credential(id) {
            let saved = self.persist_credential_update(base, requested)?;
            let current_generation = self
                .entries
                .lock()
                .iter()
                .find(|entry| entry.id == id)
                .map(|entry| entry.runtime_generation)
                .ok_or_else(|| anyhow::anyhow!("凭据不存在: {}", id))?;
            patch.expected_generation = Some(current_generation);
            let operation_id = uuid::Uuid::new_v4();
            self.enqueue_admin_runtime_patch_for_recovery(id, operation_id, patch)?;
            tracing::warn!(
                credential_id = id,
                %operation_id,
                "凭据运行态持久化仍在恢复；Admin 凭据配置已保存，运行态 patch 已进入后台重放队列"
            );
            return Ok(saved);
        }

        let store = store.clone();
        let base = base.clone();
        let requested = requested.clone();
        let operation_id = uuid::Uuid::new_v4();
        let patch_for_store = patch.clone();
        let (saved, runtime) = block_on_storage("原子更新凭据及运行态", async move {
            let deadline = tokio::time::Instant::now() + CREDENTIAL_PGSQL_SYNC_TIMEOUT;
            let mut candidate = requested.clone();
            let mut last_error = None;
            for attempt in 1..=2 {
                let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
                if remaining.is_zero() {
                    break;
                }
                let attempt_timeout = remaining / 2;
                let outcome = credential_pgsql_sync_with_timeout(
                    "原子更新凭据及运行态",
                    attempt_timeout,
                    store.update_credential_with_runtime_patch_cas(
                        &candidate,
                        operation_id,
                        &patch_for_store,
                    ),
                )
                .await;
                match outcome {
                    Ok(CredentialWithRuntimePatchCasOutcome::Applied {
                        credential,
                        runtime,
                    }) => return Ok((credential, runtime)),
                    Ok(CredentialWithRuntimePatchCasOutcome::Conflict { current }) => {
                        tracing::debug!(
                            credential_id = id,
                            current_revision = current.storage_revision,
                            "原子凭据 CAS 冲突，一致读取凭据及运行态后协调"
                        );
                    }
                    Err(err) => {
                        last_error = Some(err);
                    }
                }

                let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
                if remaining.is_zero() {
                    break;
                }
                let read_timeout = if attempt == 1 {
                    remaining / 2
                } else {
                    remaining
                };
                let (current, runtime) = credential_pgsql_sync_with_timeout(
                    "原子凭据 CAS 后一致读取权威值",
                    read_timeout,
                    store.load_credential_with_runtime_state(id),
                )
                .await?
                .ok_or_else(|| anyhow::anyhow!("凭据 #{} 已删除", id))?;
                if Self::credential_runtime_patch_is_applied(
                    &base,
                    &requested,
                    &current,
                    runtime.as_ref(),
                    &patch_for_store,
                )? {
                    return Ok((
                        current.clone(),
                        CredentialRuntimeStateMutationResult {
                            state: runtime
                                .ok_or_else(|| anyhow::anyhow!("凭据 #{} 缺少运行态", id))?,
                            credential_disabled: current.disabled,
                            applied: true,
                        },
                    ));
                }
                if attempt == 2 {
                    break;
                }
                candidate = Self::merge_credential_update(&base, &requested, &current)?;
            }
            if let Some(err) = last_error {
                anyhow::bail!("凭据 #{} 原子 CAS 在总期限内未确认: {}", id, err);
            }
            anyhow::bail!("凭据 #{} 原子 CAS 超过总期限", id)
        })?;

        let mut entries = self.entries.lock();
        if let Some(entry) = entries.iter_mut().find(|entry| entry.id == id) {
            if saved.storage_revision >= entry.credentials.storage_revision {
                entry.credentials = saved.clone();
                entry.credentials.disabled = runtime.credential_disabled;
                if runtime.state.revision > entry.runtime_revision {
                    Self::apply_runtime_state_if_newer(entry, &runtime.state);
                } else {
                    Self::recompute_entry_disabled(entry);
                }
            }
        }
        self.invalidate_model_capability_cohorts();
        Ok(saved)
    }

    fn persist_credential_mutation(
        &self,
        id: u64,
        mutate: impl FnOnce(&mut KiroCredentials) -> anyhow::Result<()>,
    ) -> anyhow::Result<KiroCredentials> {
        let base = {
            let entries = self.entries.lock();
            entries
                .iter()
                .find(|entry| entry.id == id)
                .map(Self::credential_from_entry)
                .ok_or_else(|| anyhow::anyhow!("凭据不存在: {}", id))?
        };
        let mut requested = base.clone();
        mutate(&mut requested)?;
        requested.canonicalize_auth_method();
        requested.normalize_supported_models();
        requested.normalize_api_key_defaults();
        requested.normalize_external_idp_defaults();
        self.persist_credential_update(&base, &requested)
    }

    fn persist_credential_capacity_mutation(
        &self,
        id: u64,
        mutate: impl FnOnce(&mut KiroCredentials) -> anyhow::Result<bool>,
    ) -> anyhow::Result<KiroCredentials> {
        let base = {
            let entries = self.entries.lock();
            entries
                .iter()
                .find(|entry| entry.id == id)
                .map(Self::credential_from_entry)
                .ok_or_else(|| anyhow::anyhow!("凭据不存在: {}", id))?
        };
        let mut requested = base.clone();
        let capacity_changed = mutate(&mut requested)?;
        requested.canonicalize_auth_method();
        requested.normalize_supported_models();
        requested.normalize_api_key_defaults();
        requested.normalize_external_idp_defaults();

        if capacity_changed {
            // 容量变更只推进 runtime generation（让在途的容量租约失效），
            // 不重置 warmup。warmup 表达的是「这个账号还需要多少次请求才算热」，
            // 属于账号自身的运行进度；改并发/RPM 是调整容量上限，两者语义无关。
            // 过去在这里顺手重置 warmup，导致单个或批量修改账号属性时
            // 账号被重新打回预热状态，warmup 只应由显式开关（见
            // `set_warmup_remaining`）、新增账号与全局运行时配置变更来改写。
            self.persist_credential_update_with_runtime_patch(
                &base,
                &requested,
                CredentialRuntimeStatePatch {
                    advance_generation: true,
                    ..Default::default()
                },
            )
        } else {
            self.persist_credential_update(&base, &requested)
        }
    }

    /// Applies another instance's token refresh of credential `id`: reads that credential from
    /// PgSQL and takes its token fields when they are newer, the same merge the refreshing
    /// instance made locally. A refresh changes nothing else, so this replaces the full reload of
    /// every credential that each refresh used to trigger.
    pub fn reload_refreshed_credential_from_postgres(&self, id: u64) -> anyhow::Result<bool> {
        let Some(store) = &self.postgres_store else {
            return Ok(false);
        };
        let store = store.clone();
        let loaded = block_on_storage("从 PgSQL 读取刷新后的凭据", async move {
            credential_pgsql_sync_with_timeout(
                "从 PgSQL 读取刷新后的凭据",
                CREDENTIAL_PGSQL_SYNC_TIMEOUT,
                store.load_credential_with_runtime_state(id),
            )
            .await
        })?;
        let Some((latest, _)) = loaded else {
            return Ok(false);
        };
        let mut entries = self.entries.lock();
        let Some(entry) = entries.iter_mut().find(|entry| entry.id == id) else {
            return Ok(false);
        };
        if latest.storage_revision <= entry.credentials.storage_revision {
            return Ok(false);
        }
        Self::merge_refresh_fields(&mut entry.credentials, &latest);
        Ok(true)
    }

    pub fn reload_credentials_from_postgres(&self) -> anyhow::Result<bool> {
        let Some(store) = &self.postgres_store else {
            return Ok(false);
        };
        let proxy_changed = self.reload_proxy_resources_from_postgres()?;
        // A reload can overlap an Admin import/delete while its repeatable-read transaction
        // is in flight. Discard that entire old snapshot, including its removal side effects,
        // and read once more. Never hold the entries lock across storage I/O or retry forever.
        for _ in 0..2 {
            let membership_epoch = self.credential_membership_epoch.load(Ordering::Acquire);
            let store = store.clone();
            let (credentials, runtime_states, account_info) =
                block_on_storage("从 PgSQL 一致性重新加载凭据和运行态", async move {
                    credential_pgsql_sync_with_timeout(
                        "从 PgSQL 一致性重新加载凭据和运行态",
                        CREDENTIAL_PGSQL_SYNC_TIMEOUT,
                        store.load_credentials_with_runtime_state_and_account_info(),
                    )
                    .await
                })?;
            if let Some(changed) = self.apply_loaded_credentials_snapshot(
                membership_epoch,
                credentials,
                runtime_states,
                account_info,
            ) {
                if proxy_changed {
                    self.invalidate_model_capability_cohorts();
                }
                return Ok(changed || proxy_changed);
            }
            tracing::debug!("凭据成员在 PgSQL 快照读取期间改变，丢弃旧快照并有界重读");
        }
        anyhow::bail!("凭据成员持续变化，保留当前内存快照并等待下一次同步")
    }

    fn apply_loaded_credentials_snapshot(
        &self,
        membership_epoch: u64,
        credentials: Vec<KiroCredentials>,
        runtime_states: HashMap<u64, CredentialRuntimeStateRow>,
        account_info: HashMap<u64, CredentialAccountInfoRow>,
    ) -> Option<bool> {
        let by_id: HashMap<u64, KiroCredentials> = credentials
            .into_iter()
            .filter_map(|credential| credential.id.map(|id| (id, credential)))
            .collect();
        let mut entries = self.entries.lock();
        if self.credential_membership_epoch.load(Ordering::Acquire) != membership_epoch {
            return None;
        }
        let mut changed = false;
        let mut membership_changed = false;
        let non_deleted_ids: HashSet<u64> = by_id.keys().copied().collect();
        let removed_ids: Vec<u64> = entries
            .iter()
            .filter(|entry| !non_deleted_ids.contains(&entry.id))
            .map(|entry| entry.id)
            .collect();
        let before_len = entries.len();
        entries.retain(|entry| non_deleted_ids.contains(&entry.id));
        if entries.len() != before_len {
            changed = true;
            membership_changed = true;
        }
        self.retain_refresh_states_for_ids(&non_deleted_ids);
        let existing_ids: HashSet<u64> = entries.iter().map(|entry| entry.id).collect();
        for entry in entries.iter_mut() {
            if let Some(credential) = by_id.get(&entry.id) {
                let mut credential = credential.clone();
                credential.canonicalize_auth_method();
                credential.normalize_supported_models();
                credential.normalize_api_key_defaults();
                credential.normalize_external_idp_defaults();
                // A notification-triggered reload may read a snapshot taken before a newer local
                // write committed (e.g. two Admin edits in quick succession). Never let that older
                // revision overwrite the newer credential this instance already holds.
                if credential.storage_revision < entry.credentials.storage_revision {
                    credential = entry.credentials.clone();
                }
                if entry.credentials.disabled != credential.disabled
                    || !entry.credentials.same_dispatch_config(&credential)
                {
                    changed = true;
                }
                if entry.runtime_persistence_degraded {
                    credential.disabled = entry.credentials.disabled;
                } else {
                    let previous_disabled = entry.disabled;
                    let previous_reason = entry.disabled_reason;
                    entry.credentials = credential.clone();
                    if let Some(state) = runtime_states.get(&entry.id) {
                        if state.revision > entry.runtime_revision {
                            changed |= Self::apply_runtime_state_if_newer(entry, state);
                        } else if state.revision == entry.runtime_revision {
                            if entry.disabled_reason == Some(DisabledReason::Manual)
                                && !credential.disabled
                            {
                                entry.disabled_reason = None;
                            } else if entry.disabled_reason.is_none() && credential.disabled {
                                entry.disabled_reason = Some(DisabledReason::Manual);
                            }
                            Self::recompute_entry_disabled(entry);
                        }
                    } else if entry.runtime_revision == 0 {
                        entry.disabled_reason =
                            credential.disabled.then_some(DisabledReason::Manual);
                        Self::recompute_entry_disabled(entry);
                    }
                    changed |= entry.disabled != previous_disabled
                        || entry.disabled_reason != previous_reason;
                }
                changed |= Self::apply_account_info_quota_guard(entry, account_info.get(&entry.id));
                entry.credentials = credential;
            }
        }
        for (id, mut credential) in by_id {
            if existing_ids.contains(&id) {
                continue;
            }
            credential.canonicalize_auth_method();
            credential.normalize_supported_models();
            credential.normalize_api_key_defaults();
            credential.normalize_external_idp_defaults();
            let mut entry = CredentialEntry {
                id,
                disabled: credential.disabled,
                disabled_reason: if credential.disabled {
                    Some(DisabledReason::Manual)
                } else {
                    None
                },
                account_quota_block_until: None,
                credentials: credential,
                failure_count: 0,
                refresh_failure_count: 0,
                runtime_revision: 0,
                runtime_generation: 0,
                runtime_persistence_degraded: false,
                runtime_persistence_quarantined: false,
                removal_in_progress: false,
                success_count: 0,
                total_selection_count: 0,
                last_used_at: None,
                cooldown_until: None,
                refresh_block: None,
                cooldown_reason: None,
                model_cooldowns: HashMap::new(),
                rate_limit_available_at: None,
                in_flight_requests: 0,
                in_flight_leases: Vec::new(),
                warmup_remaining: 0,
                health: SchedulerHealthState::default(),
                model_health: HashMap::new(),
                selection_events: VecDeque::new(),
                last_auto_heal_at: None,
                auto_heal_consecutive_rounds: 0,
                upstream_fault_streak: 0,
                upstream_fault_seq: 0,
                redis_full_until: None,
                last_upstream_fault_concentrated: false,
                degrade_scores: HashMap::new(),
            };
            if let Some(state) = runtime_states.get(&id) {
                Self::apply_runtime_state_if_newer(&mut entry, state);
            }
            Self::apply_account_info_quota_guard(&mut entry, account_info.get(&id));
            entries.push(entry);
            changed = true;
            membership_changed = true;
        }
        if membership_changed {
            self.credential_membership_epoch
                .fetch_add(1, Ordering::Release);
        }
        if changed {
            entries.sort_by_key(|entry| (entry.credentials.priority, entry.id));
        }
        drop(entries);
        for id in removed_ids {
            self.clear_pending_persistence_for_credential(id);
        }
        if changed {
            self.load_stats();
        }
        if changed {
            self.select_highest_priority();
        }
        if changed {
            self.invalidate_model_capability_cohorts();
        }
        Some(changed)
    }

    pub fn reload_proxy_resources_from_postgres(&self) -> anyhow::Result<bool> {
        let Some(store) = &self.postgres_store else {
            return Ok(false);
        };
        let store = store.clone();
        let resources = block_on_credential_pgsql("从 PgSQL 重新加载代理资源", async move {
            store.load_proxy_resources().await
        })?;
        let next: HashMap<u64, ProxyResourceRuntime> = resources
            .into_iter()
            .map(ProxyResourceRuntime::from)
            .map(|resource| (resource.id, resource))
            .collect();
        let mut current = self.proxy_resources.lock();
        let changed = current.len() != next.len()
            || next.iter().any(|(id, next_resource)| {
                current.get(id).is_none_or(|current_resource| {
                    current_resource.name != next_resource.name
                        || current_resource.proxy_url != next_resource.proxy_url
                        || current_resource.proxy_username != next_resource.proxy_username
                        || current_resource.proxy_password != next_resource.proxy_password
                        || current_resource.enabled != next_resource.enabled
                })
            });
        if changed {
            *current = next;
            tracing::info!("已重新加载 {} 个代理资源", current.len());
        }
        drop(current);
        if changed {
            self.invalidate_model_capability_cohorts();
        }
        Ok(changed)
    }

    /// 返回当前运行时快照中不存在的代理资源 ID。
    ///
    /// 批量导入在真正写入凭据前使用该检查，避免无效代理导致导入进行到中途才失败。
    /// 这里只读代理资源快照，不改变任何调度状态。
    pub fn missing_proxy_resource_ids(&self, ids: &[u64]) -> Vec<u64> {
        let resources = self.proxy_resources.lock();
        let mut seen = HashSet::new();
        ids.iter()
            .copied()
            .filter(|id| seen.insert(*id) && !resources.contains_key(id))
            .collect()
    }

    fn publish_runtime_config_changed(&self, version: Option<i64>, reason: &str) {
        publish_redis_runtime_config_changed(
            self.redis_store.as_ref(),
            version,
            reason,
            &self.scheduler_instance_id,
        );
    }

    pub(crate) fn publish_kiro_version_state_changed(&self, reason: &str) {
        publish_redis_kiro_version_state_changed(
            self.redis_store.as_ref(),
            reason,
            &self.scheduler_instance_id,
        );
    }

    pub(crate) async fn reload_kiro_version_state_from_postgres(&self) -> anyhow::Result<bool> {
        let Some(store) = &self.postgres_store else {
            return Ok(false);
        };
        let Some(state) = store.load_kiro_version_state().await? else {
            return Ok(false);
        };
        crate::kiro::kiro_version::replace_state(state);
        Ok(true)
    }

    fn publish_credentials_changed(&self, reason: &str) {
        publish_redis_credentials_changed(
            self.postgres_store.as_ref(),
            self.redis_store.as_ref(),
            reason,
            &self.scheduler_instance_id,
        );
    }

    pub fn publish_admin_credentials_changed(&self, reason: &str) {
        self.publish_credentials_changed(reason);
    }

    pub(crate) fn notify_dispatch_state_changed(&self) {
        self.capacity_signal.notify_state_changed();
    }

    /// Whether a runtime event payload was published by this instance. This instance already
    /// applied its own change locally, so reloading on its own event is pure overhead.
    pub(crate) fn runtime_event_is_from_this_instance(&self, payload: &str) -> bool {
        serde_json::from_str::<serde_json::Value>(payload)
            .ok()
            .and_then(|event| {
                event
                    .get("sourceInstanceId")
                    .and_then(serde_json::Value::as_str)
                    .map(|source| source == self.scheduler_instance_id.as_ref())
            })
            .unwrap_or(false)
    }

    pub(crate) fn notify_remote_dispatch_state_changed(&self, payload: &str) -> bool {
        let Ok(event) = serde_json::from_str::<serde_json::Value>(payload) else {
            tracing::debug!("忽略无法解析的 Redis dispatch wakeup");
            return false;
        };
        if event
            .get("sourceInstanceId")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|source| source == self.scheduler_instance_id.as_ref())
        {
            return false;
        }

        if let Some(credential_id) = event
            .get("credentialId")
            .and_then(serde_json::Value::as_u64)
        {
            self.scheduler_redis_dirty_credential_ids
                .lock()
                .insert(credential_id);
        } else {
            self.scheduler_redis_full_sync_requested
                .fetch_add(1, Ordering::AcqRel);
            *self.last_scheduler_redis_sync_at.lock() = None;
        }
        self.refresh_scheduler_state_from_redis_best_effort();
        true
    }

    /// 从 PgSQL 加载统计数据并应用到当前条目。
    fn load_stats(&self) {
        self.load_stats_inner(true);
    }

    fn refresh_stats_from_postgres(&self) {
        self.load_stats_inner(false);
    }

    fn load_stats_inner(&self, log_info: bool) {
        let Some(store) = &self.postgres_store else {
            return;
        };
        let store = store.clone();
        let stats = match block_on_storage("从 PgSQL 加载凭据统计", async move {
            credential_pgsql_sync_with_timeout(
                "从 PgSQL 加载凭据统计",
                CREDENTIAL_PGSQL_SYNC_TIMEOUT,
                store.load_credential_stats(),
            )
            .await
        }) {
            Ok(stats) => stats,
            Err(e) => {
                tracing::warn!("{}", e);
                return;
            }
        };

        let mut entries = self.entries.lock();
        for entry in entries.iter_mut() {
            if let Some(s) = stats.get(&entry.id) {
                entry.success_count = entry.success_count.max(s.success_count);
                entry.total_selection_count = entry.total_selection_count.max(s.selection_count);
                if let Some(last_used_at) = s.last_used_at.as_ref() {
                    let replace = entry
                        .last_used_at
                        .as_ref()
                        .is_none_or(|existing| rfc3339_is_after(last_used_at, existing));
                    if replace {
                        entry.last_used_at = Some(last_used_at.clone());
                    }
                }
            }
        }
        *self.last_stats_save_at.lock() = Some(Instant::now());
        if log_info {
            tracing::info!("已从 PgSQL 加载 {} 条凭据统计", stats.len());
        } else {
            tracing::debug!("已刷新 {} 条 PgSQL 凭据统计", stats.len());
        }
    }

    /// 将当前统计数据持久化到 PgSQL
    fn save_stats(&self) {
        if self.postgres_store.is_none() {
            return;
        }
        self.flush_pending_runtime_mutations();
        let deadline = Instant::now()
            .checked_add(CREDENTIAL_PGSQL_SYNC_TIMEOUT)
            .unwrap_or_else(Instant::now);
        let _ = self.flush_one_pending_stats_batch_until(deadline);
        if self.refresh_stats_dirty_from_pending() {
            *self.last_stats_save_at.lock() = Some(Instant::now());
        }
    }

    fn flush_one_pending_stats_batch_until(&self, deadline: Instant) -> StatsBatchFlushOutcome {
        let Some(store) = &self.postgres_store else {
            return StatsBatchFlushOutcome::NoWork;
        };
        let stats_batch = {
            let mut deltas = self.pending_stats_deltas.lock();
            let mut batches = self.pending_stats_batches.lock();
            if batches.is_empty() && !deltas.is_empty() {
                batches.push_back(PendingCredentialStatsBatch {
                    operation_id: uuid::Uuid::new_v4(),
                    deltas: std::mem::take(&mut *deltas),
                });
            }
            batches.front().cloned()
        };
        let Some(batch) = stats_batch else {
            return StatsBatchFlushOutcome::NoWork;
        };
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            self.mark_stats_dirty();
            return StatsBatchFlushOutcome::Failed;
        }

        let store = store.clone();
        let batch_to_write = batch.clone();
        if let Err(e) = block_on_storage("保存凭据统计增量到 PgSQL", async move {
            credential_pgsql_sync_with_timeout(
                "保存凭据统计增量到 PgSQL",
                remaining.min(CREDENTIAL_PGSQL_SYNC_TIMEOUT),
                store.apply_credential_stats_deltas(
                    batch_to_write.operation_id,
                    &batch_to_write.deltas,
                ),
            )
            .await
        }) {
            tracing::warn!("{}", e);
            self.mark_stats_dirty();
            return StatsBatchFlushOutcome::Failed;
        }
        let mut batches = self.pending_stats_batches.lock();
        if batches
            .front()
            .is_some_and(|pending| pending.operation_id == batch.operation_id)
        {
            batches.pop_front();
        }
        StatsBatchFlushOutcome::Persisted
    }

    fn drain_stats_until_with_runtime_limit(
        &self,
        deadline: Instant,
        runtime_attempt_limit: usize,
    ) -> bool {
        let mut failed_runtime_ids = HashSet::new();
        let mut stats_batch_failed = false;
        loop {
            let before = self.pending_persistence_backlog();
            if before.is_empty() {
                self.stats_dirty.store(false, Ordering::Release);
                return true;
            }
            if Instant::now() >= deadline {
                break;
            }

            let stats_outcome = if stats_batch_failed {
                StatsBatchFlushOutcome::NoWork
            } else {
                let outcome = self.flush_one_pending_stats_batch_until(deadline);
                stats_batch_failed = outcome == StatsBatchFlushOutcome::Failed;
                outcome
            };
            let runtime_progress = self.flush_pending_runtime_mutations_until(
                deadline,
                runtime_attempt_limit,
                &mut failed_runtime_ids,
            );
            let after = self.pending_persistence_backlog();
            if after.is_empty() {
                self.stats_dirty.store(false, Ordering::Release);
                *self.last_stats_save_at.lock() = Some(Instant::now());
                return true;
            }

            let made_progress = runtime_progress
                || stats_outcome == StatsBatchFlushOutcome::Persisted
                || after != before;
            if !made_progress {
                break;
            }
        }

        self.refresh_stats_dirty_from_pending()
    }

    fn mark_stats_dirty(&self) {
        self.stats_dirty.store(true, Ordering::Release);
    }

    fn refresh_stats_dirty_from_pending(&self) -> bool {
        let stats = self.pending_stats_deltas.lock();
        let batches = self.pending_stats_batches.lock();
        let mutations = self.pending_runtime_mutations.lock();
        let empty = stats.is_empty() && batches.is_empty() && mutations.is_empty();
        self.stats_dirty.store(!empty, Ordering::Release);
        empty
    }

    fn clear_pending_persistence_for_credential(&self, id: u64) {
        let mut stats = self.pending_stats_deltas.lock();
        let batches = self.pending_stats_batches.lock();
        let mut mutations = self.pending_runtime_mutations.lock();
        stats.remove(&id);
        mutations.remove(&id);

        if stats.is_empty() && batches.is_empty() && mutations.is_empty() {
            self.stats_dirty.store(false, Ordering::Release);
        }
    }

    fn pending_persistence_backlog(&self) -> PendingPersistenceBacklog {
        let stats = self.pending_stats_deltas.lock();
        let batches = self.pending_stats_batches.lock();
        let mutations = self.pending_runtime_mutations.lock();
        PendingPersistenceBacklog {
            stats_batches: batches.len(),
            stats_deltas: stats.len(),
            runtime_mutations: mutations.values().map(VecDeque::len).sum(),
        }
    }

    fn runtime_mutation_backlog(&self) -> (usize, u64) {
        let pending = self
            .pending_runtime_mutations
            .lock()
            .values()
            .map(VecDeque::len)
            .sum();
        (
            pending,
            self.overflow_runtime_mutations.load(Ordering::Acquire),
        )
    }

    fn has_pending_runtime_mutations(&self, id: u64) -> bool {
        self.pending_runtime_mutations
            .lock()
            .get(&id)
            .is_some_and(|queue| !queue.is_empty())
    }

    fn runtime_persistence_recovery_pending_for_credential(&self, id: u64) -> bool {
        self.has_pending_runtime_mutations(id)
            || self
                .entries
                .lock()
                .iter()
                .find(|entry| entry.id == id)
                .is_some_and(|entry| entry.runtime_persistence_degraded)
    }

    /// Whether applying `patch` would leave the account's dispatch state unchanged.
    fn runtime_patch_is_dispatch_neutral(
        entry: &CredentialEntry,
        patch: &CredentialRuntimeStatePatch,
    ) -> bool {
        let reason_unchanged = match &patch.disabled_reason {
            CredentialRuntimeDisabledReasonPatch::Preserve => true,
            CredentialRuntimeDisabledReasonPatch::Clear => entry.disabled_reason.is_none(),
            CredentialRuntimeDisabledReasonPatch::Set(reason) => {
                entry.disabled_reason == DisabledReason::from_str(reason)
            }
        };
        reason_unchanged
            && patch
                .credential_disabled
                .is_none_or(|disabled| disabled == entry.credentials.disabled)
            && patch
                .failure_count
                .is_none_or(|count| count == entry.failure_count)
            && patch
                .refresh_failure_count
                .is_none_or(|count| count == entry.refresh_failure_count)
            && patch
                .warmup_remaining
                .is_none_or(|remaining| remaining == entry.warmup_remaining)
    }

    fn apply_runtime_patch_to_entry(
        entry: &mut CredentialEntry,
        patch: &CredentialRuntimeStatePatch,
    ) -> anyhow::Result<()> {
        if let Some(failure_count) = patch.failure_count {
            entry.failure_count = failure_count;
        }
        if let Some(refresh_failure_count) = patch.refresh_failure_count {
            entry.refresh_failure_count = refresh_failure_count;
        }
        if let Some(warmup_remaining) = patch.warmup_remaining {
            entry.warmup_remaining = warmup_remaining;
        }
        match &patch.disabled_reason {
            CredentialRuntimeDisabledReasonPatch::Preserve => {}
            CredentialRuntimeDisabledReasonPatch::Set(reason) => {
                entry.disabled_reason = DisabledReason::from_str(reason);
            }
            CredentialRuntimeDisabledReasonPatch::Clear => {
                entry.disabled_reason = None;
            }
        }
        if let Some(credential_disabled) = patch.credential_disabled {
            entry.credentials.disabled = credential_disabled;
        }
        if let Some(last_used_at) = patch.last_used_at.as_ref() {
            let replace = entry
                .last_used_at
                .as_ref()
                .is_none_or(|existing| rfc3339_is_after(last_used_at, existing));
            if replace {
                entry.last_used_at = Some(last_used_at.clone());
            }
        }
        if patch.advance_generation {
            entry.runtime_generation = entry
                .runtime_generation
                .checked_add(1)
                .ok_or_else(|| anyhow::anyhow!("凭据运行态 generation 已溢出"))?;
        }
        Self::recompute_entry_disabled(entry);
        Ok(())
    }

    fn runtime_patch_is_dispatch_neutral_for(
        &self,
        id: u64,
        patch: &CredentialRuntimeStatePatch,
    ) -> bool {
        self.entries
            .lock()
            .iter()
            .find(|entry| entry.id == id)
            .is_some_and(|entry| Self::runtime_patch_is_dispatch_neutral(entry, patch))
    }

    fn enqueue_admin_runtime_patch_for_recovery(
        &self,
        id: u64,
        operation_id: uuid::Uuid,
        patch: CredentialRuntimeStatePatch,
    ) -> anyhow::Result<()> {
        let mutation = PendingCredentialRuntimeMutation::Patch {
            operation_id,
            patch: patch.clone(),
            dispatch_neutral: self.runtime_patch_is_dispatch_neutral_for(id, &patch),
        };
        if !self.enqueue_pending_runtime_mutation(id, mutation) {
            anyhow::bail!("凭据不存在: {}", id);
        }
        let mut entries = self.entries.lock();
        let entry = entries
            .iter_mut()
            .find(|entry| entry.id == id)
            .ok_or_else(|| anyhow::anyhow!("凭据不存在: {}", id))?;
        Self::apply_runtime_patch_to_entry(entry, &patch)?;
        Ok(())
    }

    fn enqueue_pending_runtime_mutation(
        &self,
        id: u64,
        mutation: PendingCredentialRuntimeMutation,
    ) -> bool {
        let mut entries = self.entries.lock();
        let Some(entry_index) = entries.iter().position(|entry| entry.id == id) else {
            return false;
        };
        let operation_id = mutation.operation_id();
        let mutation_requires_quarantine = mutation.requires_dispatch_quarantine();
        let (over_soft_budget, requires_quarantine) = {
            let mut pending = self.pending_runtime_mutations.lock();
            if pending.values().any(|queue| {
                queue
                    .iter()
                    .any(|queued| queued.operation_id() == operation_id)
            }) {
                let requires_quarantine = pending.get(&id).is_some_and(|queue| {
                    queue.iter().any(|item| item.requires_dispatch_quarantine())
                });
                (false, requires_quarantine)
            } else {
                let total = pending.values().map(VecDeque::len).sum::<usize>();
                let queue = pending.entry(id).or_default();
                let requires_quarantine = mutation_requires_quarantine
                    || queue.iter().any(|item| item.requires_dispatch_quarantine());
                let coalesced_tail = queue
                    .back_mut()
                    .is_some_and(|previous| mutation.coalesce_into_previous(previous));
                let over_soft_budget = !coalesced_tail
                    && (total >= SOFT_PENDING_RUNTIME_MUTATIONS_TOTAL
                        || queue.len() >= SOFT_PENDING_RUNTIME_MUTATIONS_PER_CREDENTIAL);
                if !coalesced_tail {
                    queue.push_back(mutation);
                }
                (over_soft_budget, requires_quarantine)
            }
        };
        if over_soft_budget {
            let overflow = self
                .overflow_runtime_mutations
                .fetch_add(1, Ordering::AcqRel)
                .saturating_add(1);
            tracing::warn!(
                credential_id = id,
                %operation_id,
                overflow,
                "PgSQL 凭据运行态 FIFO 超过软预算；为避免丢失已在途结果仍保留 mutation，仅含调度状态转换的队列继续隔离"
            );
        }
        entries[entry_index].runtime_persistence_degraded = true;
        entries[entry_index].runtime_persistence_quarantined = requires_quarantine;
        Self::recompute_entry_disabled(&mut entries[entry_index]);
        drop(entries);
        self.mark_stats_dirty();
        true
    }

    async fn persist_pending_runtime_mutation(
        store: Arc<PostgresStore>,
        id: u64,
        mutation: PendingCredentialRuntimeMutation,
    ) -> anyhow::Result<PersistedCredentialRuntimeMutation> {
        match mutation {
            PendingCredentialRuntimeMutation::Success {
                operation_id,
                expected_generation,
                success_count,
            } => store
                .record_credential_success_at_generation_with_count(
                    id,
                    operation_id,
                    expected_generation,
                    success_count,
                )
                .await
                .map(|result| PersistedCredentialRuntimeMutation {
                    state: result.state,
                    credential_disabled: Some(result.credential_disabled),
                    applied: result.applied,
                }),
            PendingCredentialRuntimeMutation::ApiFailure {
                operation_id,
                expected_generation,
                last_used_at,
            } => store
                .record_credential_api_failure_at_generation(
                    id,
                    operation_id,
                    expected_generation,
                    &last_used_at,
                    MAX_FAILURES_PER_CREDENTIAL,
                )
                .await
                .map(|result| PersistedCredentialRuntimeMutation {
                    state: result.state,
                    credential_disabled: Some(result.credential_disabled),
                    applied: result.applied,
                }),
            PendingCredentialRuntimeMutation::RefreshFailure {
                operation_id,
                expected_generation,
                last_used_at,
            } => store
                .record_credential_refresh_failure_at_generation(
                    id,
                    operation_id,
                    expected_generation,
                    &last_used_at,
                    MAX_FAILURES_PER_CREDENTIAL,
                )
                .await
                .map(|result| PersistedCredentialRuntimeMutation {
                    state: result.state,
                    credential_disabled: Some(result.credential_disabled),
                    applied: result.applied,
                }),
            PendingCredentialRuntimeMutation::Disable {
                operation_id,
                expected_generation,
                reason,
                failure_count,
                refresh_failure_count,
                last_used_at,
            } => store
                .mark_credential_disabled_at_generation(
                    id,
                    operation_id,
                    expected_generation,
                    &reason,
                    CredentialRuntimeFailureCounts {
                        failure_count,
                        refresh_failure_count,
                    },
                    &last_used_at,
                )
                .await
                .map(|result| PersistedCredentialRuntimeMutation {
                    state: result.state,
                    credential_disabled: Some(result.credential_disabled),
                    applied: result.applied,
                }),
            PendingCredentialRuntimeMutation::Patch {
                operation_id,
                patch,
                ..
            } => store
                .patch_credential_runtime_state(id, operation_id, &patch)
                .await
                .map(|result| PersistedCredentialRuntimeMutation {
                    state: result.state,
                    credential_disabled: Some(result.credential_disabled),
                    applied: result.applied,
                }),
        }
    }

    fn flush_pending_runtime_mutations(&self) {
        self.flush_pending_runtime_mutations_with_budget(RUNTIME_MUTATION_FLUSH_BUDGET);
    }

    fn flush_pending_runtime_mutations_with_budget(&self, budget: StdDuration) {
        let deadline = Instant::now()
            .checked_add(budget)
            .unwrap_or_else(Instant::now);
        let mut failed_ids = HashSet::new();
        self.flush_pending_runtime_mutations_until(
            deadline,
            RUNTIME_MUTATION_FLUSH_LIMIT,
            &mut failed_ids,
        );
    }

    fn flush_pending_runtime_mutations_until(
        &self,
        deadline: Instant,
        attempt_limit: usize,
        failed_ids: &mut HashSet<u64>,
    ) -> bool {
        let Some(store) = &self.postgres_store else {
            return false;
        };
        let mut attempted = 0;
        let mut recovered_any = false;
        let mut persisted_any = false;
        while attempted < attempt_limit {
            let mut ids: Vec<u64> = self
                .pending_runtime_mutations
                .lock()
                .keys()
                .filter(|&&id| !failed_ids.contains(&id))
                .copied()
                .collect();
            if ids.is_empty() {
                break;
            }
            ids.sort_unstable();
            let cursor = self.runtime_mutation_flush_cursor.load(Ordering::Acquire);
            if let Some(split) = ids.iter().position(|id| *id > cursor) {
                ids.rotate_left(split);
            }

            let mut round_succeeded = false;
            for id in ids {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if attempted >= attempt_limit || remaining.is_zero() {
                    break;
                }
                self.runtime_mutation_flush_cursor
                    .store(id, Ordering::Release);
                let mutation = {
                    let pending = self.pending_runtime_mutations.lock();
                    pending.get(&id).and_then(|queue| queue.front()).cloned()
                };
                let Some(mutation) = mutation else {
                    continue;
                };
                let is_api_failure_mutation = matches!(
                    &mutation,
                    PendingCredentialRuntimeMutation::ApiFailure { .. }
                );
                attempted += 1;
                let operation_id = mutation.operation_id();
                let store = store.clone();
                let result = block_on_storage("重放 PgSQL 凭据运行态 mutation", async move {
                    credential_pgsql_sync_with_timeout(
                        "重放 PgSQL 凭据运行态 mutation",
                        remaining.min(CREDENTIAL_PGSQL_SYNC_TIMEOUT),
                        Self::persist_pending_runtime_mutation(store, id, mutation),
                    )
                    .await
                });
                let persisted = match result {
                    Ok(persisted) => persisted,
                    Err(err) => {
                        tracing::warn!(
                            credential_id = id,
                            %operation_id,
                            "PgSQL 凭据运行态 mutation 重放失败，保留 FIFO 等待下次重试: {}",
                            err
                        );
                        failed_ids.insert(id);
                        self.mark_stats_dirty();
                        continue;
                    }
                };
                if is_api_failure_mutation
                    && persisted.applied
                    && persisted.state.failure_count == MAX_FAILURES_PER_CREDENTIAL
                    && persisted.state.disabled_reason.as_deref()
                        == Some(DisabledReason::TooManyFailures.as_str())
                {
                    self.record_scheduler_credential_audit(
                        "auto_disable_credential",
                        id,
                        DisabledReason::TooManyFailures,
                        "api_failure_threshold",
                        "连续 API 调用失败达到阈值，已自动禁用凭据",
                        serde_json::json!({
                            "failureCount": persisted.state.failure_count,
                        }),
                    );
                }
                if !persisted.applied {
                    tracing::info!(
                        credential_id = id,
                        %operation_id,
                        authoritative_generation = persisted.state.generation,
                        "已丢弃 reset 前创建的过期 PgSQL 凭据运行态 mutation"
                    );
                }
                round_succeeded = true;
                persisted_any = true;
                let (queue_empty, requires_quarantine) = {
                    let mut pending = self.pending_runtime_mutations.lock();
                    let mut queue_empty = false;
                    let mut requires_quarantine = false;
                    if let Some(queue) = pending.get_mut(&id) {
                        if queue
                            .front()
                            .is_some_and(|queued| queued.operation_id() == operation_id)
                        {
                            queue.pop_front();
                        }
                        queue_empty = queue.is_empty();
                        requires_quarantine =
                            queue.iter().any(|item| item.requires_dispatch_quarantine());
                    }
                    if queue_empty {
                        pending.remove(&id);
                    }
                    (queue_empty, requires_quarantine)
                };
                {
                    let mut entries = self.entries.lock();
                    if let Some(entry) = entries.iter_mut().find(|entry| entry.id == id) {
                        entry.runtime_persistence_degraded = !queue_empty;
                        entry.runtime_persistence_quarantined = requires_quarantine;
                        Self::apply_persisted_runtime_mutation_to_entry(entry, &persisted);
                        Self::recompute_entry_disabled(entry);
                    }
                }
                recovered_any |= queue_empty;
            }
            if !round_succeeded {
                break;
            }
            if Instant::now() >= deadline {
                break;
            }
        }
        if recovered_any {
            // Only this instance's local view lagged behind PgSQL; the credentials themselves did
            // not change. Broadcasting made every instance reload all credentials from PgSQL on
            // each 5-second flush that recovered anything (about 700 times an hour in
            // production), which kept worker threads busy and slowed scheduling. Other instances
            // read runtime state on their periodic sync instead.
            self.select_highest_priority();
            self.invalidate_model_capability_cohorts();
            self.notify_dispatch_state_changed();
        }
        if !self.pending_runtime_mutations.lock().is_empty() {
            self.mark_stats_dirty();
        }
        persisted_any
    }

    fn cleanup_runtime_mutation_history_throttled(&self) {
        let Some(store) = &self.postgres_store else {
            return;
        };
        let now = Instant::now();
        {
            let mut last_cleanup_at = self.last_runtime_mutation_cleanup_at.lock();
            if last_cleanup_at.is_some_and(|last| {
                now.saturating_duration_since(last) < CREDENTIAL_RUNTIME_MUTATION_CLEANUP_INTERVAL
            }) {
                return;
            }
            *last_cleanup_at = Some(now);
        }

        let store = store.clone();
        match block_on_storage("清理 PgSQL 凭据运行态 mutation 幂等记录", async move {
            cleanup_runtime_mutation_history_batches(
                store,
                CREDENTIAL_RUNTIME_MUTATION_RETENTION,
                CREDENTIAL_RUNTIME_MUTATION_CLEANUP_LIMIT,
                CREDENTIAL_RUNTIME_MUTATION_CLEANUP_MAX_BATCHES,
                CREDENTIAL_RUNTIME_MUTATION_CLEANUP_BUDGET,
            )
            .await
        }) {
            Ok(report) => {
                if report.removed > 0 {
                    tracing::info!(
                        removed = report.removed,
                        batches = report.batches,
                        "已清理过期的 PgSQL 凭据运行态 mutation 幂等记录"
                    );
                }
                if report.saturated {
                    tracing::warn!(
                        removed = report.removed,
                        batches = report.batches,
                        "PgSQL 凭据运行态 mutation 清理达到单次预算或批次上限"
                    );
                }
            }
            Err(err) => {
                tracing::warn!("清理 PgSQL 凭据运行态 mutation 幂等记录失败: {}", err);
            }
        }
    }

    pub fn spawn_background_token_refresh_worker(
        self: &Arc<Self>,
    ) -> BackgroundTokenRefreshWorkerHandle {
        let first_tick = tokio::time::Instant::now()
            + StdDuration::from_secs(self.runtime_config().token_refresh_background_interval_secs);
        self.spawn_background_token_refresh_worker_inner(first_tick)
    }

    #[cfg(test)]
    fn spawn_background_token_refresh_worker_inner_for_test(
        self: &Arc<Self>,
        first_tick: tokio::time::Instant,
    ) -> BackgroundTokenRefreshWorkerHandle {
        self.spawn_background_token_refresh_worker_inner(first_tick)
    }

    fn spawn_background_token_refresh_worker_inner(
        self: &Arc<Self>,
        first_tick: tokio::time::Instant,
    ) -> BackgroundTokenRefreshWorkerHandle {
        let (shutdown, mut shutdown_requested) = oneshot::channel();
        let manager = Arc::clone(self);
        let task = tokio::spawn(async move {
            let mut next_tick = Box::pin(tokio::time::sleep_until(first_tick));
            let mut last_pass = BackgroundTokenRefreshPassReport::default();
            loop {
                tokio::select! {
                    _ = &mut shutdown_requested => break,
                    _ = &mut next_tick => {
                        let result = AssertUnwindSafe(manager.run_background_token_refresh_pass())
                            .catch_unwind()
                            .await;
                        match result {
                            Ok(report) => {
                                last_pass = report;
                                if report.attempted > 0 || report.failed > 0 {
                                    tracing::info!(
                                        scanned = report.scanned,
                                        attempted = report.attempted,
                                        refreshed = report.refreshed,
                                        skipped = report.skipped,
                                        failed = report.failed,
                                        "后台 Token 主动刷新扫描完成"
                                    );
                                }
                            }
                            Err(_) => {
                                tracing::error!("后台 Token 主动刷新扫描发生 panic，worker 将继续运行");
                            }
                        }
                        let interval_secs = manager
                            .runtime_config()
                            .token_refresh_background_interval_secs;
                        next_tick = Box::pin(tokio::time::sleep(
                            StdDuration::from_secs(interval_secs),
                        ));
                    }
                }
            }
            last_pass
        });
        BackgroundTokenRefreshWorkerHandle {
            shutdown: Some(shutdown),
            task,
        }
    }

    async fn run_background_token_refresh_pass(&self) -> BackgroundTokenRefreshPassReport {
        let mut config = self.runtime_config();
        config.snapshot_kiro_version_for_request();
        let request_kiro_version = config.effective_kiro_version();
        if !config.token_refresh_background_enabled {
            return BackgroundTokenRefreshPassReport::default();
        }
        let lead = StdDuration::from_secs(config.token_refresh_background_lead_secs);
        let jitter_max_secs = (config.token_refresh_background_jitter_enabled
            && config.token_refresh_background_jitter_max_secs > 0)
            .then_some(config.token_refresh_background_jitter_max_secs);
        let candidates = {
            let entries = self.entries.lock();
            entries
                .iter()
                .filter(|entry| {
                    !entry.disabled
                        && !entry.credentials.disabled
                        && !entry.credentials.is_api_key_credential()
                        && entry
                            .credentials
                            .refresh_token
                            .as_deref()
                            .is_some_and(|token| !token.trim().is_empty())
                })
                .map(|entry| (entry.id, entry.credentials.clone()))
                .collect::<Vec<_>>()
        };

        let mut report = BackgroundTokenRefreshPassReport {
            scanned: candidates.len(),
            ..Default::default()
        };
        for (id, credentials) in candidates {
            let lead = effective_background_refresh_lead(lead, id, jitter_max_secs);
            if !token_needs_refresh(&credentials, Some(lead)) {
                report.skipped += 1;
                continue;
            }
            report.attempted += 1;
            match self
                .try_ensure_token_with_budgets_and_auxiliary_budget_and_lead(
                    id,
                    &credentials,
                    true,
                    TokenRefreshBudgets::default(),
                    None,
                    Some(lead),
                    Some(&request_kiro_version),
                )
                .await
            {
                Ok(_) => report.refreshed += 1,
                Err(err) => {
                    report.failed += 1;
                    tracing::warn!(
                        credential_id = id,
                        error = %err,
                        "后台 Token 主动刷新失败，将在下一轮按既有退避/协调状态重试"
                    );
                }
            }
        }
        report
    }

    /// Refreshes this instance's Redis heartbeat and releases the leases of instances whose
    /// heartbeat has expired, so a killed process gives its concurrency slots back within
    /// `SCHEDULER_INSTANCE_HEARTBEAT_TTL` instead of after `credentialInFlightLeaseMaxSecs`.
    pub(crate) async fn heartbeat_and_reclaim_dead_instance_leases(&self) {
        let Some(redis) = &self.redis_store else {
            return;
        };
        if let Err(err) = tokio::time::timeout(
            SCHEDULER_INSTANCE_HEARTBEAT_OP_TIMEOUT,
            redis.heartbeat_scheduler_instance(
                &self.scheduler_instance_id,
                SCHEDULER_INSTANCE_HEARTBEAT_TTL,
            ),
        )
        .await
        .map_err(|_| anyhow::anyhow!("timed out"))
        .and_then(|result| result)
        {
            tracing::warn!("刷新 Redis 调度实例心跳失败: {}", err);
            return;
        }
        let active_lease_ids = self.active_own_in_flight_lease_ids();
        if let Err(err) = tokio::time::timeout(
            SCHEDULER_INSTANCE_HEARTBEAT_OP_TIMEOUT,
            redis.touch_instance_in_flight_leases(&self.scheduler_instance_id, &active_lease_ids),
        )
        .await
        .map_err(|_| anyhow::anyhow!("timed out"))
        .and_then(|result| result)
        {
            tracing::warn!("刷新本实例 Redis 并发租约活跃时间失败: {}", err);
        }
        let reclaimed = tokio::time::timeout(
            SCHEDULER_INSTANCE_HEARTBEAT_OP_TIMEOUT,
            redis.reclaim_dead_instance_leases(&self.scheduler_instance_id),
        )
        .await;
        if let Ok(Ok((_, _, live_others))) = &reclaimed {
            let single = *live_others == 0;
            if self.redis_single_instance.swap(single, Ordering::AcqRel) != single {
                tracing::info!(
                    live_other_instances = live_others,
                    "Redis 调度实例数变化；单实例时 Redis 不可用不影响本地调度"
                );
            }
        }
        match reclaimed {
            Ok(Ok((dead, released, _))) if dead > 0 => {
                tracing::warn!(
                    dead_instances = dead,
                    released_leases = released,
                    "已回收心跳过期实例遗留的 Redis 并发租约"
                );
                if released > 0 {
                    *self.last_scheduler_redis_sync_at.lock() = None;
                    self.scheduler_redis_full_sync_requested
                        .fetch_add(1, Ordering::AcqRel);
                    self.refresh_scheduler_state_from_redis_best_effort();
                    self.notify_dispatch_state_changed();
                }
            }
            Ok(Ok(_)) => {}
            Ok(Err(err)) => tracing::warn!("回收心跳过期实例的 Redis 并发租约失败: {}", err),
            Err(_) => tracing::warn!("回收心跳过期实例的 Redis 并发租约超时"),
        }
    }

    /// Leases this process holds that showed activity (a stream chunk, a non-stream body read,
    /// or being taken) since about the previous heartbeat. Only these are refreshed in Redis, so
    /// Redis's last activity time stays within a heartbeat of the local one and a lease that
    /// stopped moving expires there about when the local copy does.
    fn active_own_in_flight_lease_ids(&self) -> Vec<u64> {
        let window = self
            .in_flight_lease_max_age()
            .map_or(SCHEDULER_INSTANCE_HEARTBEAT_TTL, |max_age| {
                max_age.min(SCHEDULER_INSTANCE_HEARTBEAT_TTL)
            });
        let now = Instant::now();
        self.entries
            .lock()
            .iter()
            .flat_map(|entry| entry.in_flight_leases.iter())
            .filter(|lease| {
                lease.locally_owned && now.saturating_duration_since(lease.last_seen_at) <= window
            })
            .map(|lease| lease.id)
            .collect()
    }

    /// Marks the process as stopping and wakes every queued dispatch so it answers instead of
    /// waiting for a slot. Requests already holding a slot are not affected.
    pub(crate) fn begin_shutdown(&self) {
        self.stopping.store(true, Ordering::Release);
        self.notify_dispatch_state_changed();
    }

    /// Releases every Redis lease this instance owns. Called when the process is stopping so
    /// the next instance starts with free slots even if in-flight requests never finish.
    pub(crate) async fn release_own_in_flight_leases(&self, timeout: StdDuration) -> usize {
        let Some(redis) = &self.redis_store else {
            return 0;
        };
        match tokio::time::timeout(
            timeout,
            redis.release_instance_in_flight_leases(&self.scheduler_instance_id),
        )
        .await
        {
            Ok(Ok(released)) => released,
            Ok(Err(err)) => {
                tracing::warn!("退出时释放本实例 Redis 并发租约失败: {}", err);
                0
            }
            Err(_) => {
                tracing::warn!("退出时释放本实例 Redis 并发租约超时");
                0
            }
        }
    }

    pub fn spawn_scheduler_instance_heartbeat_worker(
        self: &Arc<Self>,
    ) -> Option<tokio::task::JoinHandle<()>> {
        self.redis_store.as_ref()?;
        let manager = Arc::downgrade(self);
        Some(tokio::spawn(async move {
            let mut interval = tokio::time::interval(SCHEDULER_INSTANCE_HEARTBEAT_INTERVAL);
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                interval.tick().await;
                let Some(manager) = manager.upgrade() else {
                    return;
                };
                manager.heartbeat_and_reclaim_dead_instance_leases().await;
            }
        }))
    }

    pub fn spawn_stats_flush_worker(self: &Arc<Self>) -> StatsFlushWorkerHandle {
        self.spawn_stats_flush_worker_inner(
            tokio::time::Instant::now(),
            RUNTIME_MUTATION_FLUSH_LIMIT,
        )
    }

    fn spawn_stats_flush_worker_inner(
        self: &Arc<Self>,
        first_tick: tokio::time::Instant,
        final_runtime_attempt_limit: usize,
    ) -> StatsFlushWorkerHandle {
        let (shutdown, mut shutdown_requested) = oneshot::channel();
        let manager = Arc::clone(self);
        let task = tokio::spawn(async move {
            let mut interval =
                tokio::time::interval_at(first_tick, CREDENTIAL_STATS_FLUSH_MIN_INTERVAL);
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            let shutdown_deadline = loop {
                tokio::select! {
                    request = &mut shutdown_requested => {
                        break request.unwrap_or_else(|_| {
                            Instant::now()
                                .checked_add(
                                    RUNTIME_MUTATION_FLUSH_BUDGET
                                        .saturating_add(CREDENTIAL_PGSQL_SYNC_TIMEOUT),
                                )
                                .unwrap_or_else(Instant::now)
                        });
                    }
                    _ = interval.tick() => {
                        let _ = manager.cleanup_expired_in_flight_leases_throttled();
                        manager.save_stats();
                        manager.cleanup_runtime_mutation_history_throttled();
                    }
                }
            };
            manager.drain_stats_until_with_runtime_limit(
                shutdown_deadline,
                final_runtime_attempt_limit,
            )
        });
        StatsFlushWorkerHandle {
            shutdown: Some(shutdown),
            task,
            manager: Arc::clone(self),
        }
    }

    /// 从 PgSQL 加载凭据运行态（失败计数、禁用原因、预热次数）。
    fn load_runtime_state(&self) -> bool {
        let Some(store) = &self.postgres_store else {
            return false;
        };
        let store = store.clone();
        let states = match block_on_storage("从 PgSQL 加载凭据运行态", async move {
            credential_pgsql_sync_with_timeout(
                "从 PgSQL 加载凭据运行态",
                CREDENTIAL_PGSQL_SYNC_TIMEOUT,
                store.load_credential_runtime_state(),
            )
            .await
        }) {
            Ok(states) => states,
            Err(e) => {
                tracing::warn!("{}", e);
                return false;
            }
        };

        let changed = self.apply_loaded_runtime_states(&states);
        tracing::info!("已从 PgSQL 加载 {} 条凭据运行态", states.len());
        changed
    }

    fn apply_loaded_runtime_states(
        &self,
        states: &HashMap<u64, CredentialRuntimeStateRow>,
    ) -> bool {
        let mut entries = self.entries.lock();
        let mut changed = false;
        for entry in entries.iter_mut() {
            if entry.runtime_persistence_degraded {
                continue;
            }
            if let Some(state) = states.get(&entry.id) {
                changed |= Self::apply_runtime_state_if_newer(entry, state);
            }
        }
        changed
    }

    fn persist_success_state(&self, id: u64, expected_generation: u64, last_used_at: &str) -> bool {
        let operation_id = uuid::Uuid::new_v4();
        let queue_without_attempt = self.postgres_store.is_some()
            && (self.has_pending_runtime_mutations(id)
                || self
                    .entries
                    .lock()
                    .iter()
                    .find(|entry| entry.id == id)
                    .is_some_and(|entry| entry.runtime_persistence_degraded));
        if queue_without_attempt {
            self.enqueue_pending_runtime_mutation(
                id,
                PendingCredentialRuntimeMutation::Success {
                    operation_id,
                    expected_generation,
                    success_count: 1,
                },
            );
        }
        if !queue_without_attempt {
            if let Some(store) = &self.postgres_store {
                let store = store.clone();
                match block_on_credential_pgsql("原子记录 PgSQL 凭据调用成功", async move {
                    store
                        .record_credential_success_if_runtime_dirty_at_generation(
                            id,
                            operation_id,
                            expected_generation,
                        )
                        .await
                }) {
                    Ok(result) => {
                        let disabled = {
                            let mut entries = self.entries.lock();
                            let Some(entry) = entries.iter_mut().find(|entry| entry.id == id)
                            else {
                                return false;
                            };
                            Self::apply_runtime_mutation_result_to_entry(entry, &result);
                            entry.disabled
                        };
                        self.record_success_stats_delta(id, last_used_at);
                        return disabled;
                    }
                    Err(err) => {
                        tracing::warn!(
                            credential_id = id,
                            %operation_id,
                            "{}；保留相同 operation ID 等待 PgSQL 恢复后重放",
                            err
                        );
                        self.enqueue_pending_runtime_mutation(
                            id,
                            PendingCredentialRuntimeMutation::Success {
                                operation_id,
                                expected_generation,
                                success_count: 1,
                            },
                        );
                    }
                }
            }
        }

        self.record_success_stats_delta(id, last_used_at);
        self.entries
            .lock()
            .iter()
            .find(|entry| entry.id == id)
            .is_some_and(|entry| entry.disabled)
    }

    fn should_probe_persisted_runtime_success_state(&self, id: u64) -> bool {
        if self.postgres_store.is_none() {
            return false;
        }
        let now = Instant::now();
        let mut last_probe_at = self.last_runtime_success_reconcile_probe_at.lock();
        if last_probe_at.get(&id).is_some_and(|last| {
            now.saturating_duration_since(*last) < PERSISTED_RUNTIME_SUCCESS_RECONCILE_MIN_INTERVAL
        }) {
            return false;
        }
        last_probe_at.insert(id, now);
        #[cfg(test)]
        self.runtime_success_reconcile_probe_attempts
            .fetch_add(1, Ordering::AcqRel);
        true
    }

    #[cfg(test)]
    fn runtime_success_reconcile_probe_attempts(&self) -> u64 {
        self.runtime_success_reconcile_probe_attempts
            .load(Ordering::Acquire)
    }

    fn record_success_stats_delta(&self, id: u64, last_used_at: &str) {
        let mut pending = self.pending_stats_deltas.lock();
        let entry = pending.entry(id).or_default();
        entry.success_delta = entry.success_delta.saturating_add(1);
        entry.last_used_at = Some(last_used_at.to_string());
        drop(pending);
        self.mark_stats_dirty();
    }

    #[allow(dead_code)]
    fn persist_disabled_state(
        &self,
        id: u64,
        expected_generation: u64,
        reason: DisabledReason,
        failure_count: Option<u32>,
        refresh_failure_count: Option<u32>,
        last_used_at: &str,
    ) {
        let operation_id = uuid::Uuid::new_v4();
        let mutation = PendingCredentialRuntimeMutation::Disable {
            operation_id,
            expected_generation,
            reason: reason.as_str().to_string(),
            failure_count,
            refresh_failure_count,
            last_used_at: last_used_at.to_string(),
        };
        let Some(store) = &self.postgres_store else {
            return;
        };
        if self.has_pending_runtime_mutations(id)
            || self
                .entries
                .lock()
                .iter()
                .find(|entry| entry.id == id)
                .is_some_and(|entry| entry.runtime_persistence_degraded)
        {
            self.enqueue_pending_runtime_mutation(id, mutation);
            return;
        }

        let store = store.clone();
        let mutation_to_write = mutation.clone();
        let result = block_on_storage("原子禁用 PgSQL 凭据运行态", async move {
            credential_pgsql_sync_with_timeout(
                "原子禁用 PgSQL 凭据运行态",
                CREDENTIAL_PGSQL_SYNC_TIMEOUT,
                Self::persist_pending_runtime_mutation(store, id, mutation_to_write),
            )
            .await
        });
        match result {
            Ok(persisted) => {
                let mut entries = self.entries.lock();
                if let Some(entry) = entries.iter_mut().find(|entry| entry.id == id) {
                    Self::apply_persisted_runtime_mutation_to_entry(entry, &persisted);
                }
            }
            Err(err) => {
                tracing::warn!(
                    credential_id = id,
                    %operation_id,
                    "{}；保留相同 operation ID 等待 PgSQL 恢复后重放",
                    err
                );
                self.enqueue_pending_runtime_mutation(id, mutation);
            }
        }
    }

    /// 请求热路径使用的禁用持久化：本地状态已经生效，PgSQL durable mutation 进入 FIFO。
    fn persist_disabled_state_deferred(
        &self,
        id: u64,
        expected_generation: u64,
        reason: DisabledReason,
        failure_count: Option<u32>,
        refresh_failure_count: Option<u32>,
        last_used_at: &str,
    ) {
        if self.postgres_store.is_none() {
            return;
        }
        self.enqueue_pending_runtime_mutation(
            id,
            PendingCredentialRuntimeMutation::Disable {
                operation_id: uuid::Uuid::new_v4(),
                expected_generation,
                reason: reason.as_str().to_string(),
                failure_count,
                refresh_failure_count,
                last_used_at: last_used_at.to_string(),
            },
        );
    }

    fn apply_runtime_mutation_result(
        &self,
        id: u64,
        result: &CredentialRuntimeStateMutationResult,
    ) {
        let mut entries = self.entries.lock();
        let Some(entry) = entries.iter_mut().find(|entry| entry.id == id) else {
            return;
        };
        Self::apply_runtime_mutation_result_to_entry(entry, result);
    }

    fn apply_runtime_mutation_result_to_entry(
        entry: &mut CredentialEntry,
        result: &CredentialRuntimeStateMutationResult,
    ) {
        Self::apply_authoritative_runtime_state_to_entry(
            entry,
            &result.state,
            Some(result.credential_disabled),
        );
    }

    fn apply_persisted_runtime_mutation_to_entry(
        entry: &mut CredentialEntry,
        persisted: &PersistedCredentialRuntimeMutation,
    ) {
        if persisted.state.generation < entry.runtime_generation {
            return;
        }
        Self::apply_authoritative_runtime_state_to_entry(
            entry,
            &persisted.state,
            if persisted.applied {
                persisted.credential_disabled
            } else {
                None
            },
        );
    }

    fn apply_authoritative_runtime_state_to_entry(
        entry: &mut CredentialEntry,
        state: &CredentialRuntimeStateRow,
        credential_disabled: Option<bool>,
    ) {
        if state.revision < entry.runtime_revision {
            return;
        }
        if let Some(disabled) = credential_disabled {
            entry.credentials.disabled = disabled;
        }
        if state.revision > entry.runtime_revision {
            Self::apply_runtime_state_if_newer(entry, state);
        } else {
            Self::recompute_entry_disabled(entry);
        }
    }

    fn persist_runtime_patch_value(
        &self,
        id: u64,
        mut patch: CredentialRuntimeStatePatch,
    ) -> anyhow::Result<bool> {
        for (field, value) in [
            ("failure_count", patch.failure_count),
            ("refresh_failure_count", patch.refresh_failure_count),
            ("warmup_remaining", patch.warmup_remaining),
        ] {
            if value.is_some_and(|value| i32::try_from(value).is_err()) {
                anyhow::bail!("凭据运行态字段 {} 超出 PgSQL INTEGER 范围", field);
            }
        }
        let Some(store) = &self.postgres_store else {
            return Ok(false);
        };
        let expected_generation = self
            .entries
            .lock()
            .iter()
            .find(|entry| entry.id == id)
            .map(|entry| entry.runtime_generation)
            .ok_or_else(|| anyhow::anyhow!("凭据不存在: {}", id))?;
        patch.expected_generation.get_or_insert(expected_generation);

        let operation_id = uuid::Uuid::new_v4();
        if self.runtime_persistence_recovery_pending_for_credential(id) {
            self.enqueue_admin_runtime_patch_for_recovery(id, operation_id, patch)?;
            tracing::warn!(
                credential_id = id,
                %operation_id,
                "凭据运行态持久化仍在恢复；Admin 运行态 patch 已在本地生效并进入后台重放队列"
            );
            return Ok(true);
        }

        let store = store.clone();
        let result = block_on_storage("原子更新 PgSQL 凭据运行态字段", async move {
            credential_pgsql_sync_with_timeout(
                "原子更新 PgSQL 凭据运行态字段",
                CREDENTIAL_PGSQL_SYNC_TIMEOUT,
                store.patch_credential_runtime_state(id, operation_id, &patch),
            )
            .await
        });
        match result {
            Ok(result) => {
                self.apply_runtime_mutation_result(id, &result);
                if result.applied {
                    Ok(true)
                } else {
                    anyhow::bail!(
                        "凭据 #{} 运行态 generation 已由其他实例推进，请重试 Admin 更新",
                        id
                    )
                }
            }
            Err(err) => {
                if let Err(reload_err) = self.reload_credentials_from_postgres() {
                    tracing::warn!(
                        credential_id = id,
                        %operation_id,
                        "Admin 运行态 patch 失败后重新加载 PgSQL 权威状态也失败: {}",
                        reload_err
                    );
                }
                Err(anyhow::anyhow!(
                    "{}；operation {} 未进入后台重放队列",
                    err,
                    operation_id
                ))
            }
        }
    }

    async fn persist_runtime_patch_best_effort_until(
        &self,
        id: u64,
        mut patch: CredentialRuntimeStatePatch,
        deadline: tokio::time::Instant,
    ) {
        let Some(store) = &self.postgres_store else {
            return;
        };
        if [
            patch.failure_count,
            patch.refresh_failure_count,
            patch.warmup_remaining,
        ]
        .into_iter()
        .flatten()
        .any(|value| i32::try_from(value).is_err())
        {
            tracing::error!(credential_id = id, "拒绝不可持久化的凭据运行态 patch");
            return;
        }
        let Some(expected_generation) = self
            .entries
            .lock()
            .iter()
            .find(|entry| entry.id == id)
            .map(|entry| entry.runtime_generation)
        else {
            return;
        };
        patch.expected_generation.get_or_insert(expected_generation);
        let operation_id = uuid::Uuid::new_v4();
        let mutation = PendingCredentialRuntimeMutation::Patch {
            operation_id,
            patch: patch.clone(),
            dispatch_neutral: self.runtime_patch_is_dispatch_neutral_for(id, &patch),
        };
        if self.has_pending_runtime_mutations(id)
            || self
                .entries
                .lock()
                .iter()
                .find(|entry| entry.id == id)
                .is_some_and(|entry| entry.runtime_persistence_degraded)
        {
            self.enqueue_pending_runtime_mutation(id, mutation);
            return;
        }
        let store = store.clone();
        let result = credential_pgsql_sync_until(
            "原子更新 PgSQL 凭据运行态字段",
            deadline,
            store.patch_credential_runtime_state(id, operation_id, &patch),
        )
        .await;
        match result {
            Ok(result) => self.apply_runtime_mutation_result(id, &result),
            Err(err) => {
                tracing::warn!(
                    credential_id = id,
                    %operation_id,
                    "{}；保留字段级 mutation 等待 PgSQL 恢复后重放",
                    err
                );
                if self.entries.lock().iter().any(|entry| entry.id == id) {
                    self.enqueue_pending_runtime_mutation(id, mutation);
                }
            }
        }
    }

    fn delete_persisted_credential_state(&self, id: u64) -> anyhow::Result<bool> {
        let Some(store) = &self.postgres_store else {
            return Ok(false);
        };
        let store = store.clone();
        block_on_credential_pgsql("删除凭据持久化状态", async move {
            store.soft_delete_credential(id).await?;
            store.delete_credential_stats_and_runtime(id).await
        })?;
        Ok(true)
    }

    fn refresh_scheduler_state_from_redis(&self) -> anyhow::Result<()> {
        let Some(redis) = &self.redis_store else {
            return Ok(());
        };

        let now = Instant::now();
        let targeted_dirty = !self.scheduler_redis_dirty_credential_ids.lock().is_empty();
        let full_sync_dirty = self
            .scheduler_redis_full_sync_requested
            .load(Ordering::Acquire)
            != self
                .scheduler_redis_full_sync_applied
                .load(Ordering::Acquire);
        if !targeted_dirty && !full_sync_dirty {
            let mut last_sync_at = self.last_scheduler_redis_sync_at.lock();
            if last_sync_at.is_some_and(|last| {
                now.saturating_duration_since(last) < SCHEDULER_REDIS_SYNC_MIN_INTERVAL
            }) {
                return Ok(());
            }
            *last_sync_at = Some(now);
            self.scheduler_redis_full_sync_requested
                .fetch_add(1, Ordering::AcqRel);
        }

        if self
            .scheduler_redis_sync_in_flight
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Ok(());
        }

        if tokio::runtime::Handle::try_current().is_err() {
            self.scheduler_redis_sync_in_flight
                .store(false, Ordering::Release);
            return self.refresh_scheduler_state_from_redis_force();
        }

        let redis = redis.clone();
        let entries = self.entries.clone();
        let (config_rpm, in_flight_max_age, jitter) = {
            let config = self.config.read();
            (
                config.credential_rpm.unwrap_or(0),
                (config.credential_in_flight_lease_max_secs > 0)
                    .then(|| StdDuration::from_secs(config.credential_in_flight_lease_max_secs)),
                config.scheduling_jitter.band(),
            )
        };
        let sync_in_flight = self.scheduler_redis_sync_in_flight.clone();
        let full_sync_requested = self.scheduler_redis_full_sync_requested.clone();
        let full_sync_applied = self.scheduler_redis_full_sync_applied.clone();
        let dirty_credential_ids = self.scheduler_redis_dirty_credential_ids.clone();
        let last_sync_at = self.last_scheduler_redis_sync_at.clone();
        let capacity_signal = self.capacity_signal.clone();
        let released_lease_tombstones = self.released_in_flight_lease_tombstones.clone();
        let breaker = self.scheduler_redis_snapshot_breaker.clone();

        tokio::spawn(async move {
            loop {
                tokio::time::sleep(SCHEDULER_REDIS_REMOTE_SYNC_DEBOUNCE).await;
                let target_full_generation = full_sync_requested.load(Ordering::Acquire);
                let full_sync = target_full_generation != full_sync_applied.load(Ordering::Acquire);
                let ids = if full_sync {
                    dirty_credential_ids.lock().clear();
                    entries
                        .lock()
                        .iter()
                        .map(|entry| entry.id)
                        .collect::<Vec<_>>()
                } else {
                    dirty_credential_ids.lock().drain().collect::<Vec<_>>()
                };

                if ids.is_empty() {
                    if full_sync {
                        full_sync_applied.store(target_full_generation, Ordering::Release);
                        *last_sync_at.lock() = Some(Instant::now());
                    }
                } else {
                    let result = Self::execute_scheduler_redis_operation(
                        breaker.clone(),
                        SCHEDULER_REDIS_SNAPSHOT_OP_TIMEOUT,
                        if full_sync {
                            "从 Redis 后台全量同步调度运行态"
                        } else {
                            "从 Redis 后台定点同步调度运行态"
                        },
                        || {},
                        redis.scheduler_state_for_credentials(&ids),
                    )
                    .await;
                    match result {
                        SchedulerRedisExecutionOutcome::Completed(mut states) => {
                            filter_released_in_flight_leases_from_scheduler_states(
                                &released_lease_tombstones,
                                &mut states,
                            );
                            if full_sync {
                                apply_redis_scheduler_states_with_global_rpm(
                                    &entries,
                                    config_rpm,
                                    in_flight_max_age,
                                    states,
                                    jitter,
                                );
                                full_sync_applied.store(target_full_generation, Ordering::Release);
                                *last_sync_at.lock() = Some(Instant::now());
                            } else {
                                apply_redis_scheduler_states_for_ids_with_global_rpm(
                                    &entries,
                                    config_rpm,
                                    in_flight_max_age,
                                    states,
                                    jitter,
                                );
                            }
                            capacity_signal.notify_state_changed();
                        }
                        SchedulerRedisExecutionOutcome::NotStarted(reason) => {
                            if full_sync {
                                *last_sync_at.lock() = None;
                            } else {
                                dirty_credential_ids.lock().extend(ids.iter().copied());
                            }
                            tracing::debug!(
                                operation = "从 Redis 后台同步调度运行态",
                                ?reason,
                                "Redis 调度状态后台同步未准入，沿用本地调度缓存"
                            );
                            let delay = breaker.retry_after().unwrap_or_else(|| {
                                SCHEDULER_REDIS_SYNC_MIN_INTERVAL
                                    .saturating_mul(2)
                                    .min(SCHEDULER_REDIS_DEGRADED_BACKOFF_MAX)
                            });
                            tokio::time::sleep(delay).await;
                        }
                        SchedulerRedisExecutionOutcome::Failed { .. } => {
                            if full_sync {
                                *last_sync_at.lock() = None;
                            } else {
                                dirty_credential_ids.lock().extend(ids.iter().copied());
                            }
                            tracing::debug!(
                                operation = "从 Redis 后台同步调度运行态",
                                timeout_ms = SCHEDULER_REDIS_SNAPSHOT_OP_TIMEOUT.as_millis() as u64,
                                "Redis 调度状态后台同步失败，沿用本地调度缓存"
                            );
                            let delay = breaker.retry_after().unwrap_or_else(|| {
                                SCHEDULER_REDIS_SYNC_MIN_INTERVAL
                                    .saturating_mul(2)
                                    .min(SCHEDULER_REDIS_DEGRADED_BACKOFF_MAX)
                            });
                            tokio::time::sleep(delay).await;
                        }
                    }
                }

                let still_dirty = full_sync_requested.load(Ordering::Acquire)
                    != full_sync_applied.load(Ordering::Acquire)
                    || !dirty_credential_ids.lock().is_empty();
                if still_dirty {
                    continue;
                }

                sync_in_flight.store(false, Ordering::Release);
                let raced_dirty = full_sync_requested.load(Ordering::Acquire)
                    != full_sync_applied.load(Ordering::Acquire)
                    || !dirty_credential_ids.lock().is_empty();
                if raced_dirty
                    && sync_in_flight
                        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                        .is_ok()
                {
                    continue;
                }
                break;
            }
        });
        Ok(())
    }

    fn refresh_scheduler_state_from_redis_force(&self) -> anyhow::Result<()> {
        let Some(redis) = &self.redis_store else {
            return Ok(());
        };
        let ids: Vec<u64> = {
            let entries = self.entries.lock();
            entries.iter().map(|entry| entry.id).collect()
        };
        if ids.is_empty() {
            return Ok(());
        }

        let redis = redis.clone();
        if let Some(states) = self
            .block_on_scheduler_redis_state_sync("从 Redis 同步调度运行态", async move {
                redis.scheduler_state_for_credentials(&ids).await
            })
        {
            self.apply_scheduler_states(states);
            *self.last_scheduler_redis_sync_at.lock() = Some(Instant::now());
            let requested = self
                .scheduler_redis_full_sync_requested
                .load(Ordering::Acquire);
            self.scheduler_redis_full_sync_applied
                .store(requested, Ordering::Release);
            self.scheduler_redis_dirty_credential_ids.lock().clear();
            self.capacity_signal.notify_state_changed();
        }
        Ok(())
    }

    fn refresh_scheduler_state_from_redis_for_ids(&self, ids: &HashSet<u64>) -> anyhow::Result<()> {
        let Some(redis) = &self.redis_store else {
            return Ok(());
        };
        if ids.is_empty() {
            return Ok(());
        }
        let ids: Vec<u64> = {
            let entries = self.entries.lock();
            entries
                .iter()
                .filter(|entry| ids.contains(&entry.id))
                .map(|entry| entry.id)
                .collect()
        };
        if ids.is_empty() {
            return Ok(());
        }
        let redis = redis.clone();
        if let Some(states) = self
            .block_on_scheduler_redis_state_sync("从 Redis 同步指定凭据调度运行态", async move {
                redis.scheduler_state_for_credentials(&ids).await
            })
        {
            self.apply_scheduler_states_for_ids(states);
            Ok(())
        } else {
            anyhow::bail!("Redis 调度运行态未在热路径超时内返回")
        }
    }

    fn refresh_scheduler_state_from_redis_best_effort(&self) {
        if let Err(err) = self.refresh_scheduler_state_from_redis() {
            tracing::warn!("从 Redis 同步调度运行态失败: {}", err);
        }
    }

    fn refresh_scheduler_state_from_redis_force_best_effort(&self) {
        if let Err(err) = self.refresh_scheduler_state_from_redis_force() {
            tracing::warn!("从 Redis 同步调度运行态失败: {}", err);
        }
    }

    fn apply_scheduler_states(&self, mut states: HashMap<u64, SchedulerCredentialState>) {
        filter_released_in_flight_leases_from_scheduler_states(
            &self.released_in_flight_lease_tombstones,
            &mut states,
        );
        apply_redis_scheduler_states(&self.entries, &self.config, states);
    }

    fn apply_scheduler_states_for_ids(&self, mut states: HashMap<u64, SchedulerCredentialState>) {
        filter_released_in_flight_leases_from_scheduler_states(
            &self.released_in_flight_lease_tombstones,
            &mut states,
        );
        apply_redis_scheduler_states_for_ids(&self.entries, &self.config, states);
    }

    fn record_scheduler_selection(
        &self,
        id: u64,
        request_weight_units: u32,
        record_in_redis: bool,
    ) {
        let request_weight_units = normalize_capacity_weight_units(request_weight_units);
        let now = Instant::now();
        {
            let mut entries = self.entries.lock();
            if let Some(entry) = entries.iter_mut().find(|entry| entry.id == id) {
                record_local_selection(entry, now, request_weight_units);
            }
        }
        if record_in_redis {
            if let Some(redis) = &self.redis_store {
                let redis = redis.clone();
                let global_rpm = self.config.read().credential_rpm.unwrap_or(0);
                let jitter = self.scheduling_jitter();
                let rpm = {
                    let entries = self.entries.lock();
                    entries
                        .iter()
                        .find(|entry| entry.id == id)
                        .map(|entry| effective_rpm(entry, global_rpm, jitter))
                        .unwrap_or(global_rpm)
                };
                spawn_best_effort_storage_task("记录 Redis 调度选中次数", async move {
                    redis
                        .record_scheduler_selection(id, rpm, request_weight_units)
                        .await?;
                    Ok(())
                });
            }
        }
        let mut pending = self.pending_stats_deltas.lock();
        let entry = pending.entry(id).or_default();
        entry.selection_delta = entry.selection_delta.saturating_add(1);
        self.mark_stats_dirty();
    }

    /// The rest of [`Self::record_scheduler_selection`] for a selection already recorded in the
    /// local window by [`Self::reserve_local_selection`]: selection stats, and a best-effort
    /// Redis record that mirrors the window (for another instance that may start, and for the
    /// health counts). It passes no RPM: Redis must not set its rate-limit mark from its own
    /// count, which syncs merge back into local selection as a block.
    fn record_scheduler_selection_stats(&self, id: u64, request_weight_units: u32) {
        let request_weight_units = normalize_capacity_weight_units(request_weight_units);
        if let Some(redis) = &self.redis_store {
            let redis = redis.clone();
            spawn_best_effort_storage_task("记录 Redis 调度选中次数", async move {
                redis
                    .record_scheduler_selection(id, 0, request_weight_units)
                    .await?;
                Ok(())
            });
        }
        let mut pending = self.pending_stats_deltas.lock();
        let entry = pending.entry(id).or_default();
        entry.selection_delta = entry.selection_delta.saturating_add(1);
        self.mark_stats_dirty();
    }

    fn clear_scheduler_state_for_credential(&self, id: u64, clear_in_flight: bool) {
        clear_scheduler_state_for_credential_local(&self.entries, id, clear_in_flight);
        clear_scheduler_state_for_credential_redis(self.redis_store.as_ref(), id, clear_in_flight);
    }

    fn set_scheduler_dispatch_block_for_credential(&self, id: u64) -> anyhow::Result<()> {
        let Some(redis) = &self.redis_store else {
            return Ok(());
        };
        let redis = redis.clone();
        block_on_storage("设置 Redis 凭据调度阻断", async move {
            redis
                .set_scheduler_dispatch_block(id, SCHEDULER_DISPATCH_BLOCK_TTL_SECS)
                .await
        })?;
        Ok(())
    }

    fn clear_scheduler_dispatch_block_for_credential(&self, id: u64) -> anyhow::Result<()> {
        let Some(redis) = &self.redis_store else {
            return Ok(());
        };
        let redis = redis.clone();
        block_on_storage("清理 Redis 凭据调度阻断", async move {
            redis.clear_scheduler_dispatch_block(id).await
        })?;
        Ok(())
    }

    fn clear_scheduler_dispatch_blocks_deferred(&self, ids: &[u64]) {
        let Some(redis) = &self.redis_store else {
            return;
        };
        if ids.is_empty() {
            return;
        }
        let redis = redis.clone();
        let ids = ids.to_vec();
        spawn_best_effort_storage_task("异步清理 Redis 凭据调度阻断", async move {
            for id in ids {
                redis.clear_scheduler_dispatch_block(id).await?;
            }
            Ok(())
        });
    }

    fn set_scheduler_dispatch_block_for_credential_deferred(&self, id: u64) {
        let Some(redis) = &self.redis_store else {
            return;
        };
        let redis = redis.clone();
        spawn_best_effort_storage_task("异步设置 Redis 凭据调度阻断", async move {
            redis
                .set_scheduler_dispatch_block(id, SCHEDULER_DISPATCH_BLOCK_TTL_SECS)
                .await
        });
    }

    /// Read the scheduler state before a destructive credential operation. Redis is authoritative
    /// when enabled, so a stale local snapshot must not make an active credential look idle.
    fn in_flight_requests_for_credential(&self, id: u64) -> anyhow::Result<u32> {
        self.cleanup_expired_in_flight_leases_local_first();
        if self.redis_store.is_some() {
            self.refresh_scheduler_state_from_redis_for_ids(&HashSet::from([id]))?;
        }
        Ok(self
            .entries
            .lock()
            .iter()
            .find(|entry| entry.id == id)
            .map(|entry| entry.in_flight_requests)
            .unwrap_or(0))
    }

    /// 报告指定凭据 API 调用成功
    ///
    /// 重置该凭据的失败计数
    ///
    /// # Arguments
    /// * `id` - 凭据 ID（来自 CallContext）
    #[allow(dead_code)]
    pub fn report_success(&self, id: u64) {
        self.report_success_with_latency(id, None, None);
    }

    pub fn report_success_with_latency(
        &self,
        id: u64,
        model: Option<&str>,
        latency: Option<StdDuration>,
    ) {
        let Some(success) = self.record_success_local(id, model, latency) else {
            return;
        };
        self.record_local_pool_risk_circuit_success();
        let should_persist = success.runtime_state_changed
            || self.has_pending_runtime_mutations(id)
            || self.should_probe_persisted_runtime_success_state(id);
        let disabled = if should_persist {
            self.persist_success_state(id, success.expected_generation, &success.last_used_at)
        } else {
            self.record_success_stats_delta(id, &success.last_used_at);
            false
        };
        if disabled {
            self.select_highest_priority();
            self.clear_disabled_credential_request_state(id);
        }
        self.record_scheduler_success_health(id, model, latency, success.alpha);
        if success.runtime_state_changed || disabled {
            self.notify_dispatch_state_changed();
        }
    }

    /// Request/stream completion path variant: update local scheduling state immediately and
    /// enqueue durable PgSQL/Redis side effects. This keeps stream terminal and response body
    /// cleanup independent from PgSQL/Redis latency spikes.
    pub fn report_success_with_latency_deferred(
        &self,
        id: u64,
        model: Option<&str>,
        latency: Option<StdDuration>,
    ) {
        let Some(success) = self.record_success_local(id, model, latency) else {
            return;
        };
        self.record_local_pool_risk_circuit_success();
        if success.runtime_state_changed
            || self.has_pending_runtime_mutations(id)
            || self.should_probe_persisted_runtime_success_state(id)
        {
            let operation_id = uuid::Uuid::new_v4();
            self.enqueue_pending_runtime_mutation(
                id,
                PendingCredentialRuntimeMutation::Success {
                    operation_id,
                    expected_generation: success.expected_generation,
                    success_count: 1,
                },
            );
        }
        self.record_success_stats_delta(id, &success.last_used_at);
        self.record_scheduler_success_health(id, model, latency, success.alpha);
        // The freed slot already wakes one waiter per released unit when the lease drops.
        // Waking every waiter on each success made all queued requests contend for the
        // selection gate at the request completion rate.
        if success.runtime_state_changed {
            self.notify_dispatch_state_changed();
        }
    }

    fn record_success_local(
        &self,
        id: u64,
        model: Option<&str>,
        latency: Option<StdDuration>,
    ) -> Option<SuccessReportOutcome> {
        let (alpha, degrade_enabled, degrade_decay, degrade_half_life_ms, degrade_resume_score) = {
            let config = self.config.read();
            (
                config.scheduler_error_ewma_alpha.clamp(0.01, 1.0),
                config.credential_degrade_enabled,
                config.credential_degrade_success_decay,
                (config.credential_degrade_half_life_secs.max(1) as f64) * 1000.0,
                (config.credential_degrade_suspend_score
                    * config.credential_degrade_resume_ratio.clamp(0.0, 1.0))
                .max(0.0),
            )
        };
        let now_ms = Utc::now().timestamp_millis();
        let mut entries = self.entries.lock();
        let entry = entries.iter_mut().find(|e| e.id == id)?;
        let runtime_state_changed = entry.failure_count > 0
            || entry.refresh_failure_count > 0
            || entry.warmup_remaining > 0
            || entry.runtime_persistence_degraded
            || entry.disabled;
        entry.failure_count = 0;
        entry.refresh_failure_count = 0;
        entry.auto_heal_consecutive_rounds = 0;
        entry.upstream_fault_streak = 0;
        let expected_generation = entry.runtime_generation;
        if entry.warmup_remaining > 0 {
            entry.warmup_remaining -= 1;
        }
        entry.success_count += 1;
        let now = Utc::now().to_rfc3339();
        entry.last_used_at = Some(now.clone());
        {
            let health = entry_effective_health_mut(entry, model);
            health.recent_error_rate *= 1.0 - alpha;
            health.transient_failure_streak = health.transient_failure_streak.saturating_sub(1);
            if let Some(latency) = latency {
                let latency_ms = latency.as_millis() as f64;
                health.latency_ewma_ms = Some(
                    health
                        .latency_ewma_ms
                        .map(|previous| previous + alpha * (latency_ms - previous))
                        .unwrap_or(latency_ms),
                );
            }
        }
        if degrade_enabled {
            degrade::apply_success(
                &mut entry.degrade_scores,
                model,
                degrade_decay,
                now_ms,
                degrade_half_life_ms,
                degrade_resume_score,
            );
        }
        tracing::debug!(
            "凭据 #{} API 调用成功（累计 {} 次）",
            id,
            entry.success_count
        );
        Some(SuccessReportOutcome {
            expected_generation,
            last_used_at: now,
            runtime_state_changed,
            alpha,
        })
    }

    fn record_scheduler_success_health(
        &self,
        id: u64,
        model: Option<&str>,
        latency: Option<StdDuration>,
        alpha: f64,
    ) {
        if let Some(redis) = &self.redis_store {
            let redis = redis.clone();
            let model_for_redis = model.map(str::to_string);
            spawn_best_effort_storage_task("记录 Redis 调度成功健康状态", async move {
                redis
                    .record_scheduler_success(id, model_for_redis.as_deref(), latency, alpha)
                    .await?;
                Ok(())
            });
        }
    }

    /// 报告指定凭据遇到上游瞬态错误，按 Retry-After 或默认值临时冷却。
    ///
    /// 不增加 failure_count，不禁用凭据；冷却到期后自动重新参与调度。
    #[allow(dead_code)]
    pub fn report_transient_failure(
        &self,
        id: u64,
        model: Option<&str>,
        retry_after: Option<StdDuration>,
        reason: impl Into<String>,
    ) -> anyhow::Result<bool> {
        self.report_transient_failure_kind(
            id,
            model,
            TransientFailureKind::Protocol,
            retry_after,
            reason,
        )
    }

    pub fn report_transient_failure_kind(
        &self,
        id: u64,
        model: Option<&str>,
        kind: TransientFailureKind,
        retry_after: Option<StdDuration>,
        reason: impl Into<String>,
    ) -> anyhow::Result<bool> {
        let reason = reason.into();
        let (base, max, multiplier, jitter, probation, alpha) =
            self.transient_failure_settings(kind);
        let coalesce_window = Self::transient_failure_coalesce_window(base);
        let now = Instant::now();
        let now_ms = Utc::now().timestamp_millis();

        {
            let mut entries = self.entries.lock();
            let Some(entry) = entries.iter_mut().find(|e| e.id == id) else {
                return Ok(Self::any_scheduler_available(&entries));
            };

            if entry.disabled {
                return Ok(Self::any_scheduler_available(&entries));
            }
        }

        let (duration, coalesced, redis_retry_after) = {
            let mut entries = self.entries.lock();
            // Most of the other enabled accounts already cooling: the upstream is throttling or
            // failing the whole pool, not this account. A full back-off on each of them keeps the
            // pool idle for tens of seconds after the upstream recovers (a 429 without
            // Retry-After cools for 30 s and doubles), so these cooldowns are capped and the pool
            // probes the upstream again soon. Auth failures are always about the account.
            let pool_wide = kind != TransientFailureKind::Auth && {
                let others = entries
                    .iter()
                    .filter(|other| other.id != id && !other.disabled)
                    .count();
                let cooling = entries
                    .iter()
                    .filter(|other| {
                        other.id != id
                            && !other.disabled
                            && entry_cooldown_remaining(other, model, now).is_some()
                    })
                    .count();
                others > 0 && cooling * 2 >= others
            };
            let Some(entry) = entries.iter_mut().find(|entry| entry.id == id) else {
                return Ok(Self::any_scheduler_available(&entries));
            };
            let model = model.map(str::trim).filter(|value| !value.is_empty());
            let model_key = model.map(model_state_key);
            let existing_until = if let Some(key) = &model_key {
                entry
                    .model_cooldowns
                    .get(key)
                    .map(|cooldown| cooldown.until)
            } else {
                entry.cooldown_until
            };
            let coalesced = {
                let health = entry_effective_health_mut(entry, model);
                let same_kind = health.last_error_kind.as_deref() == Some(kind.as_str());
                let in_same_failure_wave = health.last_error_at_ms.is_some_and(|last_at| {
                    now_ms >= last_at
                        && now_ms.saturating_sub(last_at) <= coalesce_window.as_millis() as i64
                });
                retry_after.is_none()
                    && existing_until.is_some_and(|until| until > now)
                    && same_kind
                    && in_same_failure_wave
            };
            let streak = {
                let health = entry_effective_health_mut(entry, model);
                if coalesced {
                    health.transient_failure_streak = health.transient_failure_streak.max(1);
                } else {
                    health.transient_failure_streak =
                        health.transient_failure_streak.saturating_add(1);
                }
                health.recent_error_rate += alpha * (1.0 - health.recent_error_rate);
                health.last_error_kind = Some(kind.as_str().to_string());
                health.last_error_reason = Some(reason.clone());
                health.last_error_at_ms = Some(now_ms);
                health.transient_failure_streak
            };
            let mut duration =
                Self::local_cooldown_duration(retry_after, base, max, multiplier, jitter, streak);
            // Redis recomputes the cooldown from the same inputs; hand it the capped length as an
            // explicit retry-after, or the next state sync brings the long cooldown back.
            let mut redis_retry_after = retry_after;
            if pool_wide && retry_after.is_none() && duration > POOL_WIDE_COOLDOWN_CAP {
                // Spread over one to two caps by account: the same length for every account
                // made the whole pool come back in the same second, all hit the still-throttling
                // upstream at once and cool again together, in waves of idle seconds.
                let spread_ms = POOL_WIDE_COOLDOWN_CAP.as_millis() as u64;
                let offset_ms = id
                    .wrapping_mul(0x9e37_79b9_7f4a_7c15)
                    .wrapping_add(now_ms as u64 / 1000)
                    % spread_ms.max(1);
                duration = POOL_WIDE_COOLDOWN_CAP + StdDuration::from_millis(offset_ms);
                redis_retry_after = Some(duration);
            }
            let candidate_until = now + duration;
            let until = if coalesced {
                existing_until.unwrap_or(candidate_until)
            } else {
                existing_until
                    .filter(|existing| *existing >= candidate_until)
                    .unwrap_or(candidate_until)
            };
            if let (Some(model), Some(key)) = (model, model_key) {
                let should_update = entry
                    .model_cooldowns
                    .get(&key)
                    .is_none_or(|existing| until > existing.until);
                if should_update {
                    entry.model_cooldowns.insert(
                        key,
                        CredentialModelCooldown {
                            model: model_state_key(model),
                            until,
                            reason: Some(reason.clone()),
                        },
                    );
                }
            } else if entry.cooldown_until.is_none_or(|existing| until > existing) {
                entry.cooldown_until = Some(until);
                entry.cooldown_reason = Some(reason.clone());
            }
            let health = entry_effective_health_mut(entry, model);
            health.probation_until_ms = Some(health.probation_until_ms.unwrap_or(0).max(
                now_ms
                    + until.saturating_duration_since(now).as_millis() as i64
                    + probation.as_millis() as i64,
            ));
            entry.last_used_at = Some(Utc::now().to_rfc3339());
            (
                until.saturating_duration_since(now),
                coalesced,
                redis_retry_after,
            )
        };

        if !coalesced {
            if let Some(redis) = &self.redis_store {
                let redis = redis.clone();
                let reason_for_redis = reason.clone();
                let model_for_redis = model.map(str::to_string);
                spawn_best_effort_storage_task("写入 Redis 凭据临时冷却与健康状态", async move {
                    redis
                        .record_scheduler_transient_failure(
                            id,
                            model_for_redis.as_deref(),
                            kind.as_str(),
                            &reason_for_redis,
                            redis_retry_after,
                            base,
                            max,
                            multiplier,
                            jitter,
                            probation,
                            alpha,
                            coalesce_window,
                        )
                        .await?;
                    Ok(())
                });
            }
        }

        if coalesced {
            tracing::debug!(
                "凭据 #{} 因 {} 瞬态错误仍处于同一波冷却，未放大退避，剩余约 {} 秒: {}",
                id,
                kind.as_str(),
                duration.as_secs(),
                reason
            );
        } else {
            tracing::warn!(
                "凭据 #{} 因 {} 瞬态错误进入临时冷却 {} 秒: {}",
                id,
                kind.as_str(),
                duration.as_secs(),
                reason
            );
        }

        let has_alternate = {
            let entries = self.entries.lock();
            let proxy_resources = self.proxy_resources.lock();
            let config = self.runtime_config_snapshot();
            let max_concurrent_requests = config.credential_max_concurrent_requests;
            let global_rpm = config.credential_rpm.unwrap_or(0);
            entries.iter().any(|e| {
                e.id != id
                    && credential_is_dispatchable(
                        &proxy_resources,
                        e,
                        model,
                        Instant::now(),
                        max_concurrent_requests,
                        global_rpm,
                        1,
                        &config.subscription_model_lists,
                        config.scheduling_jitter.band(),
                    )
            })
        };
        self.notify_dispatch_state_changed();
        Ok(has_alternate)
    }

    /// 报告指定会话在该凭据上的 API 调用成功，并清理 sticky 软失败计数。
    #[allow(dead_code)]
    pub fn report_success_for_session(&self, id: u64, session_id: Option<&str>) {
        self.report_success_for_session_with_latency(id, None, session_id, None);
    }

    pub fn report_success_for_session_with_latency(
        &self,
        id: u64,
        model: Option<&str>,
        session_id: Option<&str>,
        latency: Option<StdDuration>,
    ) {
        self.report_success_with_latency(id, model, latency);
        if let Some(sid) = session_id {
            self.clear_session_soft_failure(sid, id);
        }
    }

    pub fn report_success_for_session_with_latency_deferred(
        &self,
        id: u64,
        model: Option<&str>,
        session_id: Option<&str>,
        latency: Option<StdDuration>,
    ) {
        self.report_success_with_latency_deferred(id, model, latency);
        if let Some(sid) = session_id {
            self.clear_session_soft_failure_deferred(sid, id);
        }
    }

    /// 报告指定凭据 API 调用失败
    ///
    /// 增加失败计数，达到阈值时禁用凭据并切换到优先级最高的可用凭据
    /// 返回是否还有可用凭据可以重试
    ///
    /// # Arguments
    /// * `id` - 凭据 ID（来自 CallContext）
    #[allow(dead_code)]
    pub fn report_failure(&self, id: u64) -> bool {
        let expected_generation = {
            let entries = self.entries.lock();
            let Some(entry) = entries.iter().find(|entry| entry.id == id) else {
                return Self::any_scheduler_available(&entries);
            };
            if entry.disabled {
                return Self::any_scheduler_available(&entries);
            }
            entry.runtime_generation
        };

        let last_used_at = Utc::now().to_rfc3339();
        let operation_id = uuid::Uuid::new_v4();
        let queue_without_attempt = self.postgres_store.is_some()
            && (self.has_pending_runtime_mutations(id)
                || self
                    .entries
                    .lock()
                    .iter()
                    .find(|entry| entry.id == id)
                    .is_some_and(|entry| entry.runtime_persistence_degraded));
        let mut persistence_failed = queue_without_attempt;
        let persisted_state = (!queue_without_attempt)
            .then_some(self.postgres_store.as_ref())
            .flatten()
            .and_then(|store| {
                let store = store.clone();
                let last_used_at = last_used_at.clone();
                match block_on_credential_pgsql("原子记录 PgSQL 凭据 API 失败", async move {
                    store
                        .record_credential_api_failure_at_generation(
                            id,
                            operation_id,
                            expected_generation,
                            &last_used_at,
                            MAX_FAILURES_PER_CREDENTIAL,
                        )
                        .await
                }) {
                    Ok(state) => Some(state),
                    Err(err) => {
                        persistence_failed = true;
                        tracing::warn!(
                            credential_id = id,
                            %operation_id,
                            "{}；本次先更新本地失败计数，等待 PgSQL 恢复后按 FIFO 重放",
                            err
                        );
                        None
                    }
                }
            });

        let (failure_count, mut disabled, auto_disabled) = {
            let mut entries = self.entries.lock();
            let entry = match entries.iter_mut().find(|e| e.id == id) {
                Some(e) => e,
                None => return Self::any_scheduler_available(&entries),
            };

            if entry.disabled {
                return Self::any_scheduler_available(&entries);
            }

            if let Some(result) = persisted_state.as_ref() {
                Self::apply_runtime_mutation_result_to_entry(entry, result);
            } else {
                entry.failure_count = entry.failure_count.saturating_add(1);
                if entry.failure_count >= MAX_FAILURES_PER_CREDENTIAL {
                    entry.disabled = true;
                    entry.disabled_reason = Some(DisabledReason::TooManyFailures);
                }
            }
            entry.last_used_at = Some(last_used_at.clone());
            let failure_count = entry.failure_count;
            let disabled = entry.disabled;
            let auto_disabled = entry.disabled_reason == Some(DisabledReason::TooManyFailures)
                && failure_count == MAX_FAILURES_PER_CREDENTIAL
                && persisted_state.as_ref().is_none_or(|result| result.applied);

            tracing::warn!(
                "凭据 #{} API 调用失败（{}/{}）",
                id,
                failure_count,
                MAX_FAILURES_PER_CREDENTIAL
            );

            if disabled {
                tracing::error!("凭据 #{} 已连续失败 {} 次，已被禁用", id, failure_count);
            }
            (failure_count, disabled, auto_disabled)
        };

        if persistence_failed {
            self.enqueue_pending_runtime_mutation(
                id,
                PendingCredentialRuntimeMutation::ApiFailure {
                    operation_id,
                    expected_generation,
                    last_used_at: last_used_at.clone(),
                },
            );
            disabled = true;
        }

        if disabled {
            self.select_highest_priority();
            self.clear_disabled_credential_request_state(id);
        }
        if auto_disabled
            && (self.postgres_store.is_none()
                || persisted_state
                    .as_ref()
                    .is_some_and(|result| result.applied))
        {
            self.record_scheduler_credential_audit(
                "auto_disable_credential",
                id,
                DisabledReason::TooManyFailures,
                "api_failure_threshold",
                "连续 API 调用失败达到阈值，已自动禁用凭据",
                serde_json::json!({ "failureCount": failure_count }),
            );
        }
        let result = {
            let entries = self.entries.lock();
            Self::any_scheduler_available(&entries)
        };
        if auto_disabled {
            self.publish_credentials_changed("credential_failure_reported");
            self.invalidate_model_capability_cohorts();
        }
        self.notify_dispatch_state_changed();
        result
    }

    /// 请求热路径版本：只更新本地调度状态并把 PgSQL mutation 放入 FIFO，绝不等待 PgSQL。
    pub fn report_failure_deferred(&self, id: u64) -> bool {
        let expected_generation = {
            let entries = self.entries.lock();
            let Some(entry) = entries.iter().find(|entry| entry.id == id) else {
                return Self::any_scheduler_available(&entries);
            };
            if entry.disabled {
                return Self::any_scheduler_available(&entries);
            }
            entry.runtime_generation
        };

        let last_used_at = Utc::now().to_rfc3339();
        let operation_id = uuid::Uuid::new_v4();
        let (failure_count, disabled, auto_disabled) = {
            let mut entries = self.entries.lock();
            let entry = match entries.iter_mut().find(|entry| entry.id == id) {
                Some(entry) => entry,
                None => return Self::any_scheduler_available(&entries),
            };
            if entry.disabled {
                return Self::any_scheduler_available(&entries);
            }

            entry.failure_count = entry.failure_count.saturating_add(1);
            if entry.failure_count >= MAX_FAILURES_PER_CREDENTIAL {
                entry.disabled = true;
                entry.disabled_reason = Some(DisabledReason::TooManyFailures);
            }
            entry.last_used_at = Some(last_used_at.clone());
            let failure_count = entry.failure_count;
            let disabled = entry.disabled;
            let auto_disabled = entry.disabled_reason == Some(DisabledReason::TooManyFailures)
                && failure_count == MAX_FAILURES_PER_CREDENTIAL;

            tracing::warn!(
                "凭据 #{} API 调用失败（{}/{}）",
                id,
                failure_count,
                MAX_FAILURES_PER_CREDENTIAL
            );
            if disabled {
                tracing::error!("凭据 #{} 已连续失败 {} 次，已被禁用", id, failure_count);
            }
            (failure_count, disabled, auto_disabled)
        };

        if self.postgres_store.is_some() {
            self.enqueue_pending_runtime_mutation(
                id,
                PendingCredentialRuntimeMutation::ApiFailure {
                    operation_id,
                    expected_generation,
                    last_used_at: last_used_at.clone(),
                },
            );
        }

        if disabled {
            self.select_highest_priority();
            self.clear_disabled_credential_request_state(id);
        }
        if auto_disabled && self.postgres_store.is_none() {
            self.record_scheduler_credential_audit(
                "auto_disable_credential",
                id,
                DisabledReason::TooManyFailures,
                "api_failure_threshold",
                "连续 API 调用失败达到阈值，已自动禁用凭据",
                serde_json::json!({ "failureCount": failure_count }),
            );
        }
        let result = {
            let entries = self.entries.lock();
            Self::any_scheduler_available(&entries)
        };
        if auto_disabled {
            self.publish_credentials_changed("credential_failure_reported");
            self.invalidate_model_capability_cohorts();
        }
        self.notify_dispatch_state_changed();
        result
    }

    /// 报告指定凭据额度已用尽
    ///
    /// 用于处理 402 Payment Required 且 reason 表示额度用尽的场景：
    /// - 立即禁用该凭据（不等待连续失败阈值）
    /// - 切换到下一个可用凭据继续重试
    /// - 返回是否还有可用凭据
    #[allow(dead_code)]
    pub fn report_quota_exhausted(&self, id: u64) -> bool {
        self.disable_for_quota(id, None)
    }

    fn disable_for_quota(&self, id: u64, live_revision: Option<u64>) -> bool {
        let last_used_at: String;
        let expected_generation: u64;
        let result = {
            let mut entries = self.entries.lock();
            let mut current_id = self.current_id.lock();

            let entry = match entries.iter_mut().find(|e| e.id == id) {
                Some(e) => e,
                None => return Self::any_scheduler_available(&entries),
            };

            if entry.disabled
                || entry.removal_in_progress
                || live_revision.is_some_and(|rev| entry.credentials.storage_revision != rev)
            {
                return Self::any_scheduler_available(&entries);
            }
            expected_generation = entry.runtime_generation;

            entry.disabled = true;
            entry.disabled_reason = Some(DisabledReason::QuotaExceeded);
            let now = Utc::now().to_rfc3339();
            entry.last_used_at = Some(now.clone());
            last_used_at = now;
            // 设为阈值，便于在管理面板中直观看到该凭据已不可用
            entry.failure_count = MAX_FAILURES_PER_CREDENTIAL;

            tracing::error!("凭据 #{} 额度已用尽，已被禁用", id);

            // 切换到优先级最高的可用凭据
            if let Some(next) = entries
                .iter()
                .filter(|entry| Self::entry_is_scheduler_available(entry))
                .min_by_key(|e| e.credentials.priority)
            {
                *current_id = next.id;
                tracing::info!(
                    "已切换到凭据 #{}（优先级 {}）",
                    next.id,
                    next.credentials.priority
                );
                true
            } else {
                tracing::error!("所有凭据均已禁用！");
                false
            }
        };
        self.clear_disabled_credential_request_state(id);
        self.persist_disabled_state(
            id,
            expected_generation,
            DisabledReason::QuotaExceeded,
            Some(MAX_FAILURES_PER_CREDENTIAL),
            None,
            &last_used_at,
        );
        self.record_scheduler_credential_audit(
            "auto_disable_credential",
            id,
            DisabledReason::QuotaExceeded,
            if live_revision.is_some() {
                "live_account_info_exhausted"
            } else {
                "upstream_quota_exhausted"
            },
            "上游返回额度耗尽，已自动禁用凭据并切换调度",
            serde_json::json!({
                "failureCountSetTo": MAX_FAILURES_PER_CREDENTIAL,
            }),
        );
        self.publish_credentials_changed("credential_quota_exhausted");
        self.invalidate_model_capability_cohorts();
        self.notify_dispatch_state_changed();
        result
    }

    /// 请求热路径版本：额度耗尽先本地禁用并切换，PgSQL 禁用 mutation 异步重放。
    #[allow(dead_code)]
    pub fn report_quota_exhausted_deferred(&self, id: u64) -> bool {
        self.report_quota_exhausted_deferred_inner(id).0
    }

    /// 请求热路径版本，并在首次标记 QuotaExceeded 后异步补齐账号额度快照。
    pub fn report_quota_exhausted_deferred_with_account_info_refresh(
        self: &Arc<Self>,
        id: u64,
    ) -> bool {
        let (result, first_marked_quota_exceeded) = self.report_quota_exhausted_deferred_inner(id);
        if first_marked_quota_exceeded {
            self.spawn_quota_exhausted_account_info_refresh(id);
        }
        result
    }

    fn report_quota_exhausted_deferred_inner(&self, id: u64) -> (bool, bool) {
        let last_used_at: String;
        let expected_generation: u64;
        let result = {
            let mut entries = self.entries.lock();
            let mut current_id = self.current_id.lock();

            let entry = match entries.iter_mut().find(|entry| entry.id == id) {
                Some(entry) => entry,
                None => return (Self::any_scheduler_available(&entries), false),
            };

            if entry.disabled {
                return (Self::any_scheduler_available(&entries), false);
            }
            expected_generation = entry.runtime_generation;

            entry.disabled = true;
            entry.disabled_reason = Some(DisabledReason::QuotaExceeded);
            let now = Utc::now().to_rfc3339();
            entry.last_used_at = Some(now.clone());
            last_used_at = now;
            entry.failure_count = MAX_FAILURES_PER_CREDENTIAL;

            tracing::error!("凭据 #{} 额度已用尽，已被禁用", id);

            if let Some(next) = entries
                .iter()
                .filter(|entry| Self::entry_is_scheduler_available(entry))
                .min_by_key(|entry| entry.credentials.priority)
            {
                *current_id = next.id;
                tracing::info!(
                    "已切换到凭据 #{}（优先级 {}）",
                    next.id,
                    next.credentials.priority
                );
                true
            } else {
                tracing::error!("所有凭据均已禁用！");
                false
            }
        };
        self.clear_disabled_credential_request_state(id);
        self.persist_disabled_state_deferred(
            id,
            expected_generation,
            DisabledReason::QuotaExceeded,
            Some(MAX_FAILURES_PER_CREDENTIAL),
            None,
            &last_used_at,
        );
        self.record_scheduler_credential_audit(
            "auto_disable_credential",
            id,
            DisabledReason::QuotaExceeded,
            "upstream_quota_exhausted",
            "上游返回额度耗尽，已自动禁用凭据并切换调度",
            serde_json::json!({
                "failureCountSetTo": MAX_FAILURES_PER_CREDENTIAL,
            }),
        );
        self.publish_credentials_changed("credential_quota_exhausted");
        self.invalidate_model_capability_cohorts();
        self.notify_dispatch_state_changed();
        (result, true)
    }

    /// 记录一次风控类事故（舰队级熔断计数），返回记录后的熔断状态。
    ///
    /// 已被禁用的凭据没有新的隔离动作会发生，不计入窗口。开关关闭时是纯 no-op。
    pub(crate) fn record_fleet_risk_incident(&self, id: u64) -> bool {
        let config = self.runtime_config_snapshot();
        if !config.fleet_risk_breaker.enabled {
            return false;
        }
        let threshold = {
            let entries = self.entries.lock();
            if entries.iter().any(|entry| entry.id == id && entry.disabled) {
                return false;
            }
            config.fleet_risk_breaker.threshold_for(entries.len())
        };
        let mut breaker = self.fleet_risk_breaker.lock();
        fleet_breaker::record_incident(
            &mut breaker,
            id,
            Instant::now(),
            &config.fleet_risk_breaker,
            threshold,
        )
    }

    /// 舰队级熔断打开期间替代自动隔离的上报路径：记录转人工审计与 PgSQL 事件，
    /// 账号保持可用。调用方须持有 entries 锁的临界区之外调用。
    fn escalate_fleet_breaker_manual_review(
        &self,
        id: u64,
        reason: CredentialRiskControlReason,
        detail_summary: &str,
    ) {
        tracing::error!(
            credential_id = id,
            reason = reason.event_reason(),
            "凭据 #{} 命中上游{}；舰队级风控熔断已打开，本次不自动禁用，转人工处理",
            id,
            reason.label()
        );
        self.record_scheduler_credential_audit(
            "fleet_risk_breaker_manual_review",
            id,
            reason.disabled_reason(),
            "fleet_risk_breaker_open",
            "舰队级风控熔断打开期间暂停自动隔离，账号保持可用，等待人工处理",
            serde_json::json!({
                "riskReason": reason.event_reason(),
                "upstreamErrorSummary": detail_summary,
                "autoDisableSkipped": true,
            }),
        );
        if let Some(store) = &self.postgres_store {
            let store = store.clone();
            let event_reason = reason.event_reason().to_string();
            let detail_summary = detail_summary.to_string();
            spawn_best_effort_storage_task("记录舰队熔断转人工事件到 PgSQL", async move {
                store
                    .record_credential_event(
                        Some(id),
                        "fleet_risk_breaker_manual_review",
                        Some(&event_reason),
                        serde_json::json!({
                            "riskReason": event_reason,
                            "upstreamErrorSummary": detail_summary,
                            "autoDisableSkipped": true,
                        }),
                    )
                    .await
            });
        }
    }

    /// 报告指定凭据被上游明确风控、暂停或锁定。
    ///
    /// 这类错误不是普通瞬态 429，也不是连续失败阈值问题；继续调度该凭据通常只会
    /// 放大风控。这里立即禁用并记录独立原因，后台可通过 reset/enable 人工恢复。
    #[allow(dead_code)]
    pub(crate) fn report_risk_controlled_outcome(
        &self,
        id: u64,
        reason: CredentialRiskControlReason,
        detail: impl Into<String>,
    ) -> RiskControlReportOutcome {
        let detail = detail.into();
        let detail_summary = truncate_for_audit(&detail, 500);
        let disabled_reason = reason.disabled_reason();
        let config = self.runtime_config_snapshot();
        let mut fleet_breaker_paused = false;
        if config.fleet_risk_breaker.enabled {
            fleet_breaker_paused = self.record_fleet_risk_incident(id);
        }
        if fleet_breaker_paused {
            self.escalate_fleet_breaker_manual_review(id, reason, &detail_summary);
            let circuit = self.local_pool_risk_circuit_snapshot(Instant::now());
            return RiskControlReportOutcome {
                has_available_credentials: Self::any_scheduler_available(&self.entries.lock()),
                circuit_open: circuit.open,
                retry_after_secs: circuit
                    .retry_after
                    .map(|duration| duration.as_secs().saturating_add(1).max(1)),
            };
        }
        let last_used_at: String;
        let expected_generation: u64;
        let ever_succeeded: bool;
        let result = {
            let mut entries = self.entries.lock();
            let mut current_id = self.current_id.lock();

            let entry = match entries.iter_mut().find(|e| e.id == id) {
                Some(e) => e,
                None => {
                    // The credential is gone: nothing to count, report the current state.
                    let circuit = self.local_pool_risk_circuit_snapshot(Instant::now());
                    return RiskControlReportOutcome {
                        has_available_credentials: Self::any_scheduler_available(&entries),
                        circuit_open: circuit.open,
                        retry_after_secs: circuit
                            .retry_after
                            .map(|duration| duration.as_secs().saturating_add(1).max(1)),
                    };
                }
            };

            if entry.disabled {
                // Already disabled, usually by a concurrent request on the same credential that
                // was counted then; counting it again would inflate the pool circuit.
                let circuit = self.local_pool_risk_circuit_snapshot(Instant::now());
                return RiskControlReportOutcome {
                    has_available_credentials: Self::any_scheduler_available(&entries),
                    circuit_open: circuit.open,
                    retry_after_secs: circuit
                        .retry_after
                        .map(|duration| duration.as_secs().saturating_add(1).max(1)),
                };
            }
            expected_generation = entry.runtime_generation;
            ever_succeeded = entry.success_count > 0;

            entry.disabled = true;
            entry.disabled_reason = Some(disabled_reason);
            let now = Utc::now().to_rfc3339();
            entry.last_used_at = Some(now.clone());
            last_used_at = now;
            entry.failure_count = MAX_FAILURES_PER_CREDENTIAL;

            tracing::error!(
                credential_id = id,
                reason = reason.event_reason(),
                detail = %detail,
                "凭据 #{} 命中上游{}，已被禁用",
                id,
                reason.label()
            );

            if let Some(next) = entries
                .iter()
                .filter(|entry| Self::entry_is_scheduler_available(entry))
                .min_by_key(|e| e.credentials.priority)
            {
                *current_id = next.id;
                tracing::info!(
                    "已切换到凭据 #{}（优先级 {}）",
                    next.id,
                    next.credentials.priority
                );
                true
            } else {
                tracing::error!("所有凭据均已禁用！");
                false
            }
        };
        let dispatchable_now = self.local_dispatchable_credential_count();
        let circuit = self.record_local_pool_risk_circuit_failure(
            id,
            reason,
            ever_succeeded,
            dispatchable_now,
        );
        self.clear_disabled_credential_request_state(id);
        self.persist_disabled_state(
            id,
            expected_generation,
            disabled_reason,
            Some(MAX_FAILURES_PER_CREDENTIAL),
            None,
            &last_used_at,
        );
        if let Some(store) = &self.postgres_store {
            let store = store.clone();
            let event_reason = reason.event_reason().to_string();
            let detail_value = serde_json::json!({
                "reason": event_reason,
                "detail": detail,
            });
            spawn_best_effort_storage_task("记录凭据风控事件到 PgSQL", async move {
                store
                    .record_credential_event(
                        Some(id),
                        "credential_risk_controlled",
                        Some(&event_reason),
                        detail_value,
                    )
                    .await
            });
        }
        self.record_scheduler_credential_audit(
            "auto_disable_credential",
            id,
            disabled_reason,
            "upstream_risk_controlled",
            if matches!(
                reason,
                CredentialRiskControlReason::SelectedModelRefusal
                    | CredentialRiskControlReason::ModelAccessRestricted
            ) {
                "上游返回明确拒答或模型访问受限，按运营策略禁用号池账号；不表示上游永久封号"
            } else {
                "上游返回风控、暂停或锁定状态，已自动禁用凭据并切换调度"
            },
            serde_json::json!({
                "riskReason": reason.event_reason(),
                "upstreamErrorSummary": detail_summary,
                "failureCountSetTo": MAX_FAILURES_PER_CREDENTIAL,
            }),
        );
        self.publish_credentials_changed("credential_risk_controlled");
        self.invalidate_model_capability_cohorts();
        self.notify_dispatch_state_changed();
        RiskControlReportOutcome {
            has_available_credentials: result,
            circuit_open: circuit.open,
            retry_after_secs: circuit
                .retry_after
                .map(|duration| duration.as_secs().saturating_add(1).max(1)),
        }
    }

    /// 请求热路径版本：本地风险禁用立即生效，PgSQL/Redis 副作用全部异步执行。
    pub(crate) fn report_risk_controlled_outcome_deferred(
        &self,
        id: u64,
        reason: CredentialRiskControlReason,
        detail: impl Into<String>,
    ) -> RiskControlReportOutcome {
        let detail = detail.into();
        let detail_summary = truncate_for_audit(&detail, 500);
        let disabled_reason = reason.disabled_reason();
        let config = self.runtime_config_snapshot();
        let mut fleet_breaker_paused = false;
        if config.fleet_risk_breaker.enabled {
            fleet_breaker_paused = self.record_fleet_risk_incident(id);
        }
        if fleet_breaker_paused {
            self.escalate_fleet_breaker_manual_review(id, reason, &detail_summary);
            let circuit = self.local_pool_risk_circuit_snapshot(Instant::now());
            return RiskControlReportOutcome {
                has_available_credentials: Self::any_scheduler_available(&self.entries.lock()),
                circuit_open: circuit.open,
                retry_after_secs: circuit
                    .retry_after
                    .map(|duration| duration.as_secs().saturating_add(1).max(1)),
            };
        }
        let last_used_at: String;
        let expected_generation: u64;
        let ever_succeeded: bool;
        let result = {
            let mut entries = self.entries.lock();
            let mut current_id = self.current_id.lock();

            let entry = match entries.iter_mut().find(|entry| entry.id == id) {
                Some(entry) => entry,
                None => {
                    // The credential is gone: nothing to count, report the current state.
                    let circuit = self.local_pool_risk_circuit_snapshot(Instant::now());
                    return RiskControlReportOutcome {
                        has_available_credentials: Self::any_scheduler_available(&entries),
                        circuit_open: circuit.open,
                        retry_after_secs: circuit
                            .retry_after
                            .map(|duration| duration.as_secs().saturating_add(1).max(1)),
                    };
                }
            };

            if entry.disabled {
                // Already disabled, usually by a concurrent request on the same credential that
                // was counted then; counting it again would inflate the pool circuit.
                let circuit = self.local_pool_risk_circuit_snapshot(Instant::now());
                return RiskControlReportOutcome {
                    has_available_credentials: Self::any_scheduler_available(&entries),
                    circuit_open: circuit.open,
                    retry_after_secs: circuit
                        .retry_after
                        .map(|duration| duration.as_secs().saturating_add(1).max(1)),
                };
            }
            expected_generation = entry.runtime_generation;
            ever_succeeded = entry.success_count > 0;

            entry.disabled = true;
            entry.disabled_reason = Some(disabled_reason);
            let now = Utc::now().to_rfc3339();
            entry.last_used_at = Some(now.clone());
            last_used_at = now;
            entry.failure_count = MAX_FAILURES_PER_CREDENTIAL;

            tracing::error!(
                credential_id = id,
                reason = reason.event_reason(),
                detail = %detail,
                "凭据 #{} 命中上游{}，已被禁用",
                id,
                reason.label()
            );

            if let Some(next) = entries
                .iter()
                .filter(|entry| Self::entry_is_scheduler_available(entry))
                .min_by_key(|entry| entry.credentials.priority)
            {
                *current_id = next.id;
                tracing::info!(
                    "已切换到凭据 #{}（优先级 {}）",
                    next.id,
                    next.credentials.priority
                );
                true
            } else {
                tracing::error!("所有凭据均已禁用！");
                false
            }
        };
        let dispatchable_now = self.local_dispatchable_credential_count();
        let circuit = self.record_local_pool_risk_circuit_failure(
            id,
            reason,
            ever_succeeded,
            dispatchable_now,
        );
        self.clear_disabled_credential_request_state(id);
        self.persist_disabled_state_deferred(
            id,
            expected_generation,
            disabled_reason,
            Some(MAX_FAILURES_PER_CREDENTIAL),
            None,
            &last_used_at,
        );
        if let Some(store) = &self.postgres_store {
            let store = store.clone();
            let event_reason = reason.event_reason().to_string();
            let detail_value = serde_json::json!({
                "reason": event_reason,
                "detail": detail,
            });
            spawn_best_effort_storage_task("记录凭据风控事件到 PgSQL", async move {
                store
                    .record_credential_event(
                        Some(id),
                        "credential_risk_controlled",
                        Some(&event_reason),
                        detail_value,
                    )
                    .await
            });
        }
        self.record_scheduler_credential_audit(
            "auto_disable_credential",
            id,
            disabled_reason,
            "upstream_risk_controlled",
            if matches!(
                reason,
                CredentialRiskControlReason::SelectedModelRefusal
                    | CredentialRiskControlReason::ModelAccessRestricted
            ) {
                "上游返回明确拒答或模型访问受限，按运营策略禁用号池账号；不表示上游永久封号"
            } else {
                "上游返回风控、暂停或锁定状态，已自动禁用凭据并切换调度"
            },
            serde_json::json!({
                "riskReason": reason.event_reason(),
                "upstreamErrorSummary": detail_summary,
                "failureCountSetTo": MAX_FAILURES_PER_CREDENTIAL,
            }),
        );
        self.publish_credentials_changed("credential_risk_controlled");
        self.invalidate_model_capability_cohorts();
        self.notify_dispatch_state_changed();
        RiskControlReportOutcome {
            has_available_credentials: result,
            circuit_open: circuit.open,
            retry_after_secs: circuit
                .retry_after
                .map(|duration| duration.as_secs().saturating_add(1).max(1)),
        }
    }

    /// 报告指定凭据刷新 Token 失败。
    ///
    /// 连续刷新失败达到阈值后禁用凭据并切换，阈值内保持当前凭据不切换，
    /// 与 API 401/403 的累计失败策略保持一致。
    pub fn report_refresh_failure(&self, id: u64) -> bool {
        let expected_generation = {
            let entries = self.entries.lock();
            let Some(entry) = entries.iter().find(|entry| entry.id == id) else {
                return Self::any_scheduler_available(&entries);
            };
            if entry.disabled {
                return Self::any_scheduler_available(&entries);
            }
            entry.runtime_generation
        };

        let last_used_at = Utc::now().to_rfc3339();
        let operation_id = uuid::Uuid::new_v4();
        let queue_without_attempt = self.postgres_store.is_some()
            && (self.has_pending_runtime_mutations(id)
                || self
                    .entries
                    .lock()
                    .iter()
                    .find(|entry| entry.id == id)
                    .is_some_and(|entry| entry.runtime_persistence_degraded));
        let mut persistence_failed = queue_without_attempt;
        let persisted_state = (!queue_without_attempt)
            .then_some(self.postgres_store.as_ref())
            .flatten()
            .and_then(|store| {
                let store = store.clone();
                let last_used_at = last_used_at.clone();
                match block_on_credential_pgsql("原子记录 PgSQL 凭据 Token 刷新失败", async move {
                    store
                        .record_credential_refresh_failure_at_generation(
                            id,
                            operation_id,
                            expected_generation,
                            &last_used_at,
                            MAX_FAILURES_PER_CREDENTIAL,
                        )
                        .await
                }) {
                    Ok(state) => Some(state),
                    Err(err) => {
                        persistence_failed = true;
                        tracing::warn!(
                            credential_id = id,
                            %operation_id,
                            "{}；本次先更新本地刷新失败计数，等待 PgSQL 恢复后按 FIFO 重放",
                            err
                        );
                        None
                    }
                }
            });

        let (refresh_failure_count, mut disabled, auto_disabled) = {
            let mut entries = self.entries.lock();
            let entry = match entries.iter_mut().find(|entry| entry.id == id) {
                Some(entry) => entry,
                None => return Self::any_scheduler_available(&entries),
            };
            if entry.disabled {
                return Self::any_scheduler_available(&entries);
            }

            if let Some(result) = persisted_state.as_ref() {
                Self::apply_runtime_mutation_result_to_entry(entry, result);
            } else {
                entry.refresh_failure_count = entry.refresh_failure_count.saturating_add(1);
                if entry.refresh_failure_count >= MAX_FAILURES_PER_CREDENTIAL {
                    entry.disabled = true;
                    entry.disabled_reason = Some(DisabledReason::TooManyRefreshFailures);
                }
            }
            entry.last_used_at = Some(last_used_at.clone());

            let refresh_failure_count = entry.refresh_failure_count;
            let auto_disabled = entry.disabled_reason
                == Some(DisabledReason::TooManyRefreshFailures)
                && refresh_failure_count == MAX_FAILURES_PER_CREDENTIAL;
            tracing::warn!(
                "凭据 #{} Token 刷新失败（{}/{}）",
                id,
                refresh_failure_count,
                MAX_FAILURES_PER_CREDENTIAL
            );
            if auto_disabled {
                tracing::error!(
                    "凭据 #{} Token 已连续刷新失败 {} 次，已被禁用",
                    id,
                    refresh_failure_count
                );
            }
            (refresh_failure_count, entry.disabled, auto_disabled)
        };

        if persistence_failed {
            self.enqueue_pending_runtime_mutation(
                id,
                PendingCredentialRuntimeMutation::RefreshFailure {
                    operation_id,
                    expected_generation,
                    last_used_at: last_used_at.clone(),
                },
            );
            disabled = true;
        }

        if disabled {
            self.select_highest_priority();
            self.clear_disabled_credential_request_state(id);
        }
        if auto_disabled {
            self.record_scheduler_credential_audit(
                "auto_disable_credential",
                id,
                DisabledReason::TooManyRefreshFailures,
                "token_refresh_failure_threshold",
                "连续 Token 刷新失败达到阈值，已自动禁用凭据",
                serde_json::json!({ "refreshFailureCount": refresh_failure_count }),
            );
        }
        let result = {
            let entries = self.entries.lock();
            Self::any_scheduler_available(&entries)
        };
        if auto_disabled {
            self.publish_credentials_changed("credential_refresh_failure_reported");
            self.invalidate_model_capability_cohorts();
        }
        self.notify_dispatch_state_changed();
        result
    }

    /// 报告指定凭据的 refreshToken 永久失效（invalid_grant）。
    ///
    /// 立即禁用凭据，不累计、不重试。
    /// 返回是否还有可用凭据。
    #[allow(dead_code)]
    pub fn report_refresh_token_invalid(&self, id: u64) -> bool {
        let last_used_at: String;
        let expected_generation: u64;
        let result = {
            let mut entries = self.entries.lock();
            let mut current_id = self.current_id.lock();

            let entry = match entries.iter_mut().find(|e| e.id == id) {
                Some(e) => e,
                None => return Self::any_scheduler_available(&entries),
            };

            if entry.disabled {
                return Self::any_scheduler_available(&entries);
            }
            expected_generation = entry.runtime_generation;

            let now = Utc::now().to_rfc3339();
            entry.last_used_at = Some(now.clone());
            last_used_at = now;
            entry.disabled = true;
            entry.disabled_reason = Some(DisabledReason::InvalidRefreshToken);

            tracing::error!(
                "凭据 #{} refreshToken 已失效 (invalid_grant)，已立即禁用",
                id
            );

            if let Some(next) = entries
                .iter()
                .filter(|entry| Self::entry_is_scheduler_available(entry))
                .min_by_key(|e| e.credentials.priority)
            {
                *current_id = next.id;
                tracing::info!(
                    "已切换到凭据 #{}（优先级 {}）",
                    next.id,
                    next.credentials.priority
                );
                true
            } else {
                tracing::error!("所有凭据均已禁用！");
                false
            }
        };
        self.clear_disabled_credential_request_state(id);
        self.persist_disabled_state(
            id,
            expected_generation,
            DisabledReason::InvalidRefreshToken,
            None,
            None,
            &last_used_at,
        );
        self.record_scheduler_credential_audit(
            "auto_disable_credential",
            id,
            DisabledReason::InvalidRefreshToken,
            "refresh_token_invalid_grant",
            "refreshToken 永久失效，已自动禁用凭据并切换调度",
            serde_json::json!({
                "upstreamReason": "invalid_grant",
            }),
        );
        self.publish_credentials_changed("credential_refresh_token_invalid");
        self.invalidate_model_capability_cohorts();
        self.notify_dispatch_state_changed();
        result
    }

    /// 请求热路径版本：invalid_grant 先本地禁用，durable disable 进入 FIFO。
    pub fn report_refresh_token_invalid_deferred(&self, id: u64) -> bool {
        let last_used_at: String;
        let expected_generation: u64;
        let result = {
            let mut entries = self.entries.lock();
            let mut current_id = self.current_id.lock();

            let entry = match entries.iter_mut().find(|entry| entry.id == id) {
                Some(entry) => entry,
                None => return Self::any_scheduler_available(&entries),
            };

            if entry.disabled {
                return Self::any_scheduler_available(&entries);
            }
            expected_generation = entry.runtime_generation;

            let now = Utc::now().to_rfc3339();
            entry.last_used_at = Some(now.clone());
            last_used_at = now;
            entry.disabled = true;
            entry.disabled_reason = Some(DisabledReason::InvalidRefreshToken);

            tracing::error!(
                "凭据 #{} refreshToken 已失效 (invalid_grant)，已立即禁用",
                id
            );

            if let Some(next) = entries
                .iter()
                .filter(|entry| Self::entry_is_scheduler_available(entry))
                .min_by_key(|entry| entry.credentials.priority)
            {
                *current_id = next.id;
                tracing::info!(
                    "已切换到凭据 #{}（优先级 {}）",
                    next.id,
                    next.credentials.priority
                );
                true
            } else {
                tracing::error!("所有凭据均已禁用！");
                false
            }
        };
        self.clear_disabled_credential_request_state(id);
        self.persist_disabled_state_deferred(
            id,
            expected_generation,
            DisabledReason::InvalidRefreshToken,
            None,
            None,
            &last_used_at,
        );
        self.record_scheduler_credential_audit(
            "auto_disable_credential",
            id,
            DisabledReason::InvalidRefreshToken,
            "refresh_token_invalid_grant",
            "refreshToken 永久失效，已自动禁用凭据并切换调度",
            serde_json::json!({
                "upstreamReason": "invalid_grant",
            }),
        );
        self.publish_credentials_changed("credential_refresh_token_invalid");
        self.invalidate_model_capability_cohorts();
        self.notify_dispatch_state_changed();
        result
    }

    /// 切换到优先级最高的可用凭据
    ///
    /// 返回是否成功切换
    pub fn switch_to_next(&self) -> bool {
        let entries = self.entries.lock();
        let mut current_id = self.current_id.lock();

        // 选择优先级最高的未禁用凭据（排除当前凭据）
        if let Some(next) = entries
            .iter()
            .filter(|entry| Self::entry_is_scheduler_available(entry) && entry.id != *current_id)
            .min_by_key(|e| e.credentials.priority)
        {
            *current_id = next.id;
            tracing::info!(
                "已切换到凭据 #{}（优先级 {}）",
                next.id,
                next.credentials.priority
            );
            true
        } else {
            // 没有其他可用凭据，检查当前凭据是否可用
            entries
                .iter()
                .any(|entry| entry.id == *current_id && Self::entry_is_scheduler_available(entry))
        }
    }

    // ========================================================================
    // Admin API 方法
    // ========================================================================

    /// Return the stable local credential cohort that can participate in model dispatch.
    ///
    /// This is a deliberately small, storage-free snapshot for validating a previously observed
    /// model-capability contract. It does not refresh tokens, synchronize Redis/PgSQL state, hash
    /// credentials, or inspect transient cooldown/RPM/concurrency state. Transient availability
    /// must not make an upstream schema appear and disappear between retries.
    pub(crate) fn local_model_capability_cohorts(&self) -> Arc<Vec<KiroModelCapabilityCohort>> {
        let generation = self
            .model_capability_cohort_generation
            .load(Ordering::Acquire);
        let mut cache = self.model_capability_cohort_cache.lock();
        if cache.generation == generation {
            return cache.cohorts.clone();
        }
        let config = self.runtime_config_snapshot();
        let entries = self.entries.lock();
        let proxy_resources = self.proxy_resources.lock();
        let mut cohorts = BTreeMap::<KiroModelCapabilityCohortKey, Vec<u64>>::new();
        for entry in entries.iter().filter(|entry| {
            !entry.disabled
                && credential_proxy_is_dispatchable(&entry.credentials, &proxy_resources)
        }) {
            let credentials = &entry.credentials;
            let normalize = |value: Option<&str>, fallback: &str| {
                value
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .unwrap_or(fallback)
                    .to_ascii_lowercase()
            };
            let mut supported_models = credentials
                .supported_models
                .iter()
                .map(|model| model.trim().to_ascii_lowercase())
                .filter(|model| !model.is_empty())
                .collect::<Vec<_>>();
            supported_models.sort_unstable();
            supported_models.dedup();
            let key = KiroModelCapabilityCohortKey {
                endpoint_family: normalize(
                    credentials.endpoint.as_deref(),
                    &config.default_endpoint,
                ),
                auth_method: if credentials.is_api_key_credential() {
                    "api_key".to_string()
                } else {
                    normalize(credentials.auth_method.as_deref(), "unknown")
                },
                provider: normalize(credentials.provider.as_deref(), "unknown"),
                effective_auth_region: credentials
                    .effective_auth_region(&config)
                    .trim()
                    .to_ascii_lowercase(),
                effective_api_region: credentials
                    .effective_api_region(&config)
                    .trim()
                    .to_ascii_lowercase(),
                subscription_class: normalize(credentials.subscription_title.as_deref(), "unknown"),
                supported_models,
                model_filter_mode: credentials.model_filter_mode,
            };
            cohorts.entry(key).or_default().push(entry.id);
        }
        let cohorts = cohorts
            .into_iter()
            .map(|(key, mut credential_ids)| {
                credential_ids.sort_unstable();
                KiroModelCapabilityCohort {
                    key,
                    credential_ids,
                }
            })
            .collect::<Vec<_>>();
        cache.generation = generation;
        cache.cohorts = Arc::new(cohorts);
        cache.keys = Arc::new(
            cache
                .cohorts
                .iter()
                .map(|cohort| cohort.key.clone())
                .collect(),
        );
        #[cfg(test)]
        {
            cache.rebuilds = cache.rebuilds.saturating_add(1);
        }
        cache.cohorts.clone()
    }

    pub(crate) fn local_model_capability_cohort_keys(
        &self,
    ) -> Arc<Vec<KiroModelCapabilityCohortKey>> {
        let generation = self
            .model_capability_cohort_generation
            .load(Ordering::Acquire);
        {
            let cache = self.model_capability_cohort_cache.lock();
            if cache.generation == generation {
                return cache.keys.clone();
            }
        }
        // Populate or refresh both Arc snapshots through the single cold rebuild path.
        let _ = self.local_model_capability_cohorts();
        self.model_capability_cohort_cache.lock().keys.clone()
    }

    pub(crate) fn model_capability_cohort_keys_for_credentials(
        &self,
        credential_ids: &[u64],
    ) -> Vec<KiroModelCapabilityCohortKey> {
        let requested = credential_ids.iter().copied().collect::<HashSet<_>>();
        let mut keys = self
            .local_model_capability_cohorts()
            .iter()
            .filter(|cohort| {
                cohort
                    .credential_ids
                    .iter()
                    .any(|credential_id| requested.contains(credential_id))
            })
            .map(|cohort| cohort.key.clone())
            .collect::<Vec<_>>();
        keys.sort();
        keys.dedup();
        keys
    }

    fn invalidate_model_capability_cohorts(&self) {
        self.model_capability_cohort_generation
            .fetch_add(1, Ordering::AcqRel);
        self.model_capability_cohort_changed.notify_one();
    }

    /// Resolves when the capability cohorts change or after `max_wait`, whichever comes first.
    pub(crate) async fn wait_model_capability_cohort_change(&self, max_wait: std::time::Duration) {
        let _ =
            tokio::time::timeout(max_wait, self.model_capability_cohort_changed.notified()).await;
    }

    #[cfg(test)]
    pub(crate) fn model_capability_cohort_rebuilds(&self) -> u64 {
        self.model_capability_cohort_cache.lock().rebuilds
    }

    /// 获取管理器状态快照（用于 Admin API）
    pub fn snapshot(&self) -> ManagerSnapshot {
        self.cleanup_expired_in_flight_leases_local_first();
        self.refresh_stats_from_postgres();
        self.refresh_scheduler_state_from_redis_best_effort();
        let config = self.runtime_config_snapshot();
        let mut entries = self.entries.lock();
        if self.redis_store.is_none() {
            refresh_local_selection_windows_locked(&mut entries, Instant::now());
        }
        let current_id = *self.current_id.lock();
        let available = entries.iter().filter(|e| !e.disabled).count();
        let now = Instant::now();
        let now_ms = Utc::now().timestamp_millis();
        let max_concurrent_requests = config.credential_max_concurrent_requests;
        let global_rpm = config.credential_rpm.unwrap_or(0);
        let lease_max_age = (config.credential_in_flight_lease_max_secs > 0)
            .then(|| StdDuration::from_secs(config.credential_in_flight_lease_max_secs));
        let local_global_in_flight = entries
            .iter()
            .map(|entry| entry.in_flight_requests)
            .sum::<u32>();
        let global_capacity = SchedulerGlobalCapacityState {
            in_flight_requests: local_global_in_flight,
            queued_requests: self.queued_requests.load(Ordering::Acquire),
        };
        let proxy_resources = self.proxy_resources.lock();
        let score_candidates: Vec<_> = entries
            .iter()
            .filter(|entry| {
                credential_is_dispatchable(
                    &proxy_resources,
                    entry,
                    None,
                    now,
                    max_concurrent_requests,
                    global_rpm,
                    1,
                    &config.subscription_model_lists,
                    config.scheduling_jitter.band(),
                )
            })
            .collect();
        let score_total_recent: u64 = score_candidates
            .iter()
            .map(|entry| entry.health.recent_selection_count_60s as u64)
            .sum();
        let score_candidate_count = score_candidates.len();
        let entries_snapshot = entries
            .iter()
            .map(|entry| {
                runtime_snapshot_from_entry(
                    entry,
                    &config,
                    &proxy_resources,
                    self.proxy.as_ref(),
                    max_concurrent_requests,
                    lease_max_age,
                    now,
                    now_ms,
                    score_total_recent,
                    score_candidate_count,
                    sha256_hex,
                    mask_api_key,
                )
            })
            .collect();

        ManagerSnapshot {
            entries: entries_snapshot,
            current_id,
            total: entries.len(),
            available,
            global_in_flight_requests: global_capacity.in_flight_requests,
            queued_requests: global_capacity.queued_requests,
            global_max_concurrent_requests: config.dispatch_global_max_concurrent_requests,
            max_queued_requests: config.dispatch_max_queued_requests,
        }
    }

    /// 获取轻量凭据基础快照（用于 Admin 列表首屏）。
    ///
    /// 该路径不主动同步 PgSQL/Redis，也不计算调度评分，避免列表请求被外部存储拖慢。
    pub fn base_snapshot(&self) -> ManagerBaseSnapshot {
        self.cleanup_expired_in_flight_leases_local_first();
        let config = self.runtime_config_snapshot();
        let entries = self.entries.lock();
        let current_id = *self.current_id.lock();
        let available = entries.iter().filter(|e| !e.disabled).count();
        let global_in_flight_requests = entries.iter().map(|entry| entry.in_flight_requests).sum();
        let proxy_resources = self.proxy_resources.lock();
        let entries_snapshot = entries
            .iter()
            .map(|entry| {
                base_snapshot_from_entry(
                    entry,
                    &config,
                    &proxy_resources,
                    self.proxy.as_ref(),
                    sha256_hex,
                    mask_api_key,
                )
            })
            .collect();

        ManagerBaseSnapshot {
            entries: entries_snapshot,
            current_id,
            total: entries.len(),
            available,
            global_in_flight_requests,
            queued_requests: self.queued_requests.load(Ordering::Acquire),
            global_max_concurrent_requests: config.dispatch_global_max_concurrent_requests,
            max_queued_requests: config.dispatch_max_queued_requests,
            runtime_fresh: self.redis_store.is_none(),
        }
    }

    /// 获取凭据数量和全局调度容量快照。
    ///
    /// 该路径只读计数和全局容量，不构造每个凭据的运行态详情，供 Admin 顶部概览高频轮询使用。
    pub fn summary_snapshot(&self) -> ManagerSummarySnapshot {
        self.cleanup_expired_in_flight_leases_local_first();
        let config = self.runtime_config_snapshot();
        let now = Instant::now();
        let (current_id, total, available, local_global_in_flight, account_states) = {
            let entries = self.entries.lock();
            let enabled = || entries.iter().filter(|entry| !entry.disabled);
            let account_states = ManagerAccountStateCounts {
                schedulable: enabled()
                    .filter(|entry| entry_global_cooldown_remaining(entry, now).is_none())
                    .count(),
                cooling_down: enabled()
                    .filter(|entry| entry_any_cooldown_remaining(entry, now).is_some())
                    .count(),
                in_use: enabled()
                    .filter(|entry| entry.in_flight_requests > 0)
                    .count(),
                failing: enabled()
                    .filter(|entry| entry.failure_count > 0 || entry.refresh_failure_count > 0)
                    .count(),
            };
            (
                *self.current_id.lock(),
                entries.len(),
                enabled().count(),
                entries.iter().map(|entry| entry.in_flight_requests).sum(),
                account_states,
            )
        };
        let (global_capacity, runtime_fresh) = if self.redis_store.is_some() {
            (self.global_capacity_state(), true)
        } else {
            (
                SchedulerGlobalCapacityState {
                    in_flight_requests: local_global_in_flight,
                    queued_requests: self.queued_requests.load(Ordering::Acquire),
                },
                true,
            )
        };

        ManagerSummarySnapshot {
            current_id,
            total,
            available,
            global_in_flight_requests: global_capacity.in_flight_requests,
            queued_requests: global_capacity.queued_requests,
            global_max_concurrent_requests: config.dispatch_global_max_concurrent_requests,
            max_queued_requests: config.dispatch_max_queued_requests,
            runtime_fresh,
            account_states,
        }
    }

    /// 获取指定凭据的运行态快照（用于 Admin 当前页补充）。
    pub fn runtime_snapshot_for_ids(&self, ids: &[u64]) -> ManagerRuntimeSnapshot {
        self.cleanup_expired_in_flight_leases_local_first();
        let ids: HashSet<u64> = ids.iter().copied().collect();
        let mut runtime_fresh = self.redis_store.is_none();
        if self.redis_store.is_some() && !ids.is_empty() {
            runtime_fresh = match self.refresh_scheduler_state_from_redis_for_ids(&ids) {
                Ok(()) => true,
                Err(err) => {
                    tracing::warn!("从 Redis 同步指定凭据调度运行态失败: {}", err);
                    false
                }
            };
        }

        let config = self.runtime_config_snapshot();
        let mut entries = self.entries.lock();
        let now = Instant::now();
        if self.redis_store.is_none() {
            refresh_local_selection_windows_locked(&mut entries, now);
        }
        let current_id = *self.current_id.lock();
        let available = entries.iter().filter(|e| !e.disabled).count();
        let now_ms = Utc::now().timestamp_millis();
        let max_concurrent_requests = config.credential_max_concurrent_requests;
        let global_rpm = config.credential_rpm.unwrap_or(0);
        let lease_max_age = (config.credential_in_flight_lease_max_secs > 0)
            .then(|| StdDuration::from_secs(config.credential_in_flight_lease_max_secs));
        let proxy_resources = self.proxy_resources.lock();
        let score_candidates: Vec<_> = entries
            .iter()
            .filter(|entry| {
                credential_is_dispatchable(
                    &proxy_resources,
                    entry,
                    None,
                    now,
                    max_concurrent_requests,
                    global_rpm,
                    1,
                    &config.subscription_model_lists,
                    config.scheduling_jitter.band(),
                )
            })
            .collect();
        let score_total_recent: u64 = score_candidates
            .iter()
            .map(|entry| entry.health.recent_selection_count_60s as u64)
            .sum();
        let score_candidate_count = score_candidates.len();
        let entries_snapshot = entries
            .iter()
            .filter(|entry| ids.is_empty() || ids.contains(&entry.id))
            .map(|entry| {
                runtime_snapshot_from_entry(
                    entry,
                    &config,
                    &proxy_resources,
                    self.proxy.as_ref(),
                    max_concurrent_requests,
                    lease_max_age,
                    now,
                    now_ms,
                    score_total_recent,
                    score_candidate_count,
                    sha256_hex,
                    mask_api_key,
                )
            })
            .collect();

        ManagerRuntimeSnapshot {
            entries: entries_snapshot,
            current_id,
            total: entries.len(),
            available,
            runtime_fresh,
        }
    }

    /// 单个账号的画像快照：按请求组装的同一套解析函数聚合该账号此刻生效的
    /// 版本串 / machineId / 端点 / 区域 / 代理与派生来源（只读，不改任何状态）。
    pub fn profile_snapshot_for_credential(
        &self,
        credential_id: u64,
    ) -> Option<CredentialProfileSnapshot> {
        let config = self.runtime_config_snapshot();
        let entries = self.entries.lock();
        let entry = entries.iter().find(|entry| entry.id == credential_id)?;
        let proxy_resources = self.proxy_resources.lock();
        Some(profile_snapshot_from_entry(
            entry,
            &config,
            &proxy_resources,
            self.proxy.as_ref(),
        ))
    }

    /// 导出完整凭据快照（包含 refreshToken / kiroApiKey 等敏感字段）。
    ///
    /// 仅供 Admin API 显式导出使用；不改变调度状态，也不触发持久化。
    pub fn export_credentials(&self) -> Vec<KiroCredentials> {
        let mut credentials: Vec<KiroCredentials> = {
            let entries = self.entries.lock();
            entries
                .iter()
                .map(|entry| {
                    let mut credentials = entry.credentials.clone();
                    credentials.canonicalize_auth_method();
                    credentials.normalize_api_key_defaults();
                    credentials.normalize_external_idp_defaults();
                    credentials.disabled = entry.disabled;
                    credentials
                })
                .collect()
        };

        credentials.sort_by_key(|credential| (credential.priority, credential.id.unwrap_or(0)));
        credentials
    }

    /// 设置凭据禁用状态（Admin API）
    pub fn set_disabled(&self, id: u64, disabled: bool) -> anyhow::Result<()> {
        {
            let entries = self.entries.lock();
            entries
                .iter()
                .find(|e| e.id == id)
                .ok_or_else(|| anyhow::anyhow!("凭据不存在: {}", id))?;
        }
        self.invalidate_refresh_state_for_credential(id);
        let patch = CredentialRuntimeStatePatch {
            failure_count: (!disabled).then_some(0),
            refresh_failure_count: (!disabled).then_some(0),
            disabled_reason: if disabled {
                CredentialRuntimeDisabledReasonPatch::Set(
                    DisabledReason::Manual.as_str().to_string(),
                )
            } else {
                CredentialRuntimeDisabledReasonPatch::Clear
            },
            credential_disabled: Some(disabled),
            advance_generation: true,
            ..Default::default()
        };
        let persisted = if disabled {
            self.persist_runtime_patch_value(id, patch)?
        } else {
            let base = self
                .entries
                .lock()
                .iter()
                .find(|entry| entry.id == id)
                .map(Self::credential_from_entry)
                .ok_or_else(|| anyhow::anyhow!("凭据不存在: {}", id))?;
            let mut requested = base.clone();
            requested.disabled = false;
            requested.verified_model_catalog = None;
            requested.verified_model_catalog_expires_at_ms = None;
            // Clearing the catalog and enabling must share a credential/runtime CAS. A separate
            // runtime patch advances the persisted credential revision without returning it.
            self.persist_credential_update_with_runtime_patch(&base, &requested, patch)?;
            true
        };

        {
            let mut entries = self.entries.lock();
            let entry = entries
                .iter_mut()
                .find(|e| e.id == id)
                .ok_or_else(|| anyhow::anyhow!("凭据不存在: {}", id))?;
            if !persisted {
                entry.credentials.disabled = disabled;
                entry.disabled = disabled;
                entry.disabled_reason = disabled.then_some(DisabledReason::Manual);
                if !disabled {
                    entry.failure_count = 0;
                    entry.refresh_failure_count = 0;
                }
            }
            if !disabled {
                entry.auto_heal_consecutive_rounds = 0;
                entry.last_auto_heal_at = None;
                entry.upstream_fault_streak = 0;
            }
            entry.cooldown_until = None;
            entry.refresh_block = None;
            entry.cooldown_reason = None;
            entry.model_cooldowns.clear();
            entry.rate_limit_available_at = None;
        }
        if disabled {
            self.set_scheduler_dispatch_block_for_credential(id)?;
            self.unbind_sessions_for_credential(id);
            self.clear_scheduler_state_for_credential(id, false);
        } else {
            self.clear_scheduler_dispatch_block_for_credential(id)?;
            self.clear_scheduler_state_for_credential(id, false);
            self.select_highest_priority();
        }
        self.invalidate_model_capability_cohorts();
        self.notify_dispatch_state_changed();
        self.publish_credentials_changed("credential_disabled_updated");
        Ok(())
    }

    /// 设置凭据优先级（Admin API）
    ///
    /// 修改优先级后会立即按新优先级重新选择当前凭据。
    pub fn set_priority(&self, id: u64, priority: u32) -> anyhow::Result<()> {
        self.persist_credential_mutation(id, |credential| {
            credential.priority = priority;
            Ok(())
        })?;
        self.select_highest_priority();
        self.notify_dispatch_state_changed();
        self.publish_credentials_changed("credential_priority_updated");
        Ok(())
    }

    /// 设置凭据 VM 槽位开关（Admin API）。
    pub fn set_credential_vm_enabled(&self, id: u64, enabled: bool) -> anyhow::Result<()> {
        self.persist_credential_mutation(id, |credential| {
            credential.vm_enabled = Some(enabled);
            Ok(())
        })?;
        self.notify_dispatch_state_changed();
        self.publish_credentials_changed("credential_vm_enabled_updated");
        Ok(())
    }

    pub fn credential_is_vm_enabled(&self, id: u64) -> bool {
        self.entries
            .lock()
            .iter()
            .find(|entry| entry.id == id)
            .is_some_and(|entry| entry.credentials.is_vm_enabled())
    }

    pub fn vm_enabled_credential_ids(&self) -> std::collections::HashSet<u64> {
        self.entries
            .lock()
            .iter()
            .filter(|entry| entry.credentials.is_vm_enabled())
            .map(|entry| entry.id)
            .collect()
    }

    /// 设置凭据 Fast 值（Admin API）。
    ///
    /// 0 表示关闭。新会话立即按新的 Fast 档调度；已有 sticky 会话按
    /// `TIER_STICKY_MIGRATION_INTERVAL` 逐个迁移，不会一次性切走。
    pub fn set_credential_fast(&self, id: u64, fast: u32) -> anyhow::Result<()> {
        self.persist_credential_mutation(id, |credential| {
            credential.fast = fast;
            Ok(())
        })?;
        self.notify_dispatch_state_changed();
        self.publish_credentials_changed("credential_fast_updated");
        Ok(())
    }

    /// 设置凭据路由调度规则（Admin API）。
    ///
    /// 规则只决定后续请求能否调度到这个账号；已有 sticky 绑定在路由不允许时不再复用，
    /// 但绑定本身保留，同一会话换到允许的路由时仍可回到原账号。
    pub fn set_credential_route_policy(
        &self,
        id: u64,
        route_mode: crate::model::config::ExternalPoolRouteMode,
        route_rules: Vec<String>,
    ) -> anyhow::Result<()> {
        let route_rules = crate::model::config::normalize_route_rules(&route_rules);
        self.persist_credential_mutation(id, |credential| {
            credential.route_mode = route_mode;
            credential.route_rules = route_rules;
            Ok(())
        })?;
        self.notify_dispatch_state_changed();
        self.publish_credentials_changed("credential_route_policy_updated");
        Ok(())
    }

    /// 设置凭据级最大并发覆盖（Admin API）。
    ///
    /// `None` 表示继承全局 `credentialMaxConcurrentRequests`；
    /// `Some(0)` 表示该凭据不限并发；
    /// `Some(n)` 表示该凭据最多同时处理 n 个请求。
    pub fn set_credential_max_concurrent_requests(
        &self,
        id: u64,
        max_concurrent_requests: Option<u32>,
    ) -> anyhow::Result<()> {
        self.persist_credential_capacity_mutation(id, |credential| {
            let changed = credential.max_concurrent_requests != max_concurrent_requests;
            credential.max_concurrent_requests = max_concurrent_requests;
            Ok(changed)
        })?;

        self.notify_dispatch_state_changed();
        self.publish_credentials_changed("credential_concurrency_updated");
        Ok(())
    }

    /// 设置凭据级 RPM 覆盖（Admin API）。
    ///
    /// `None` 表示继承全局 `credentialRpm`；
    /// `Some(0)` 表示该凭据不做本地 RPM 限制；
    /// `Some(n)` 表示该凭据每分钟最多调度 n 次。
    pub fn set_credential_rpm(&self, id: u64, rpm: Option<u32>) -> anyhow::Result<()> {
        self.persist_credential_capacity_mutation(id, |credential| {
            let changed = credential.rpm != rpm;
            credential.rpm = rpm;
            Ok(changed)
        })?;

        self.clear_rate_limit_for_credential(id);
        self.notify_dispatch_state_changed();
        self.publish_credentials_changed("credential_rpm_updated");
        Ok(())
    }

    /// 设置 429 临时风控自动禁用开关（Admin API）。
    pub fn set_credential_rate_limit_auto_disable(
        &self,
        id: u64,
        enabled: bool,
    ) -> anyhow::Result<()> {
        self.persist_credential_mutation(id, |credential| {
            credential.rate_limit_auto_disable_enabled = Some(enabled);
            Ok(())
        })?;

        self.notify_dispatch_state_changed();
        self.publish_credentials_changed("credential_rate_limit_auto_disable_updated");
        Ok(())
    }

    /// 设置凭据支持模型列表（Admin API）。
    ///
    /// 空列表表示不限制该凭据可调度的模型。
    pub fn credential_model_filter_mode(
        &self,
        id: u64,
    ) -> anyhow::Result<crate::model::model_support::ModelFilterMode> {
        self.entries
            .lock()
            .iter()
            .find(|entry| entry.id == id)
            .map(|entry| entry.credentials.model_filter_mode)
            .ok_or_else(|| anyhow::anyhow!("账号不存在: {id}"))
    }

    pub fn set_credential_supported_models(
        &self,
        id: u64,
        supported_models: Vec<String>,
    ) -> anyhow::Result<Vec<String>> {
        self.set_credential_model_filter(id, None, supported_models)
    }

    pub(crate) fn set_forced_target_model_deferred(
        &self,
        id: u64,
        target: Option<String>,
    ) -> anyhow::Result<()> {
        let target = target
            .map(|value| crate::model::model_identity::canonical_model_id(&value))
            .filter(|value| !value.is_empty());
        if let Some(model) = &target
            && (model.len() > 200
                || !model
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"-_.:/".contains(&byte)))
        {
            anyhow::bail!("底层目标模型名称无效");
        }
        self.persist_credential_mutation(id, |credential| {
            credential.forced_target_model = target.clone();
            Ok(())
        })?;
        Ok(())
    }

    pub fn set_credential_model_filter(
        &self,
        id: u64,
        model_filter_mode: Option<crate::model::model_support::ModelFilterMode>,
        supported_models: Vec<String>,
    ) -> anyhow::Result<Vec<String>> {
        let saved =
            self.set_credential_model_filter_deferred(id, model_filter_mode, supported_models)?;
        self.notify_dispatch_state_changed();
        self.publish_credentials_changed("credential_supported_models_updated");
        Ok(saved)
    }

    pub(crate) fn set_credential_model_filter_deferred(
        &self,
        id: u64,
        model_filter_mode: Option<crate::model::model_support::ModelFilterMode>,
        supported_models: Vec<String>,
    ) -> anyhow::Result<Vec<String>> {
        let saved = self.persist_credential_mutation(id, |credential| {
            credential.supported_models = supported_models;
            credential.verified_model_catalog = None;
            credential.verified_model_catalog_expires_at_ms = None;
            if let Some(mode) = model_filter_mode {
                credential.model_filter_mode = mode;
            }
            credential.normalize_supported_models();
            Ok(())
        })?;

        Ok(saved.supported_models)
    }

    /// 设置凭据 Region 覆盖值（Admin API）。
    ///
    /// `region` 是旧兼容字段，主要作为 Auth Region 回退；`auth_region`
    /// 控制 token 刷新；`api_region` 控制 q.{region}.amazonaws.com 请求。
    pub fn set_credential_regions(
        &self,
        id: u64,
        region: Option<Option<String>>,
        auth_region: Option<Option<String>>,
        api_region: Option<Option<String>>,
    ) -> anyhow::Result<()> {
        self.persist_credential_mutation(id, |credential| {
            let region_changed = region.is_some() || auth_region.is_some() || api_region.is_some();
            if let Some(value) = region {
                credential.region = value;
            }
            if let Some(value) = auth_region {
                credential.auth_region = value;
            }
            if let Some(value) = api_region {
                credential.api_region = value;
            }
            if region_changed && !credential.is_api_key_credential() {
                credential.access_token = None;
                credential.expires_at = None;
                credential.subscription_title = None;
                if api_region_conflicts_with_profile_arn(credential) {
                    credential.profile_arn = None;
                }
            }
            Ok(())
        })?;

        self.publish_credentials_changed("credential_regions_updated");
        self.notify_dispatch_state_changed();
        Ok(())
    }

    pub fn update_credential_auth(
        &self,
        id: u64,
        update: CredentialAuthUpdate,
        reset_runtime_state: bool,
    ) -> anyhow::Result<()> {
        let (base, mut credential) = {
            let entries = self.entries.lock();
            let entry = entries
                .iter()
                .find(|e| e.id == id)
                .ok_or_else(|| anyhow::anyhow!("凭据不存在: {}", id))?;
            let base = Self::credential_from_entry(entry);
            (base.clone(), base)
        };

        apply_credential_auth_update(&mut credential, update);
        credential.canonicalize_auth_method();
        credential.normalize_api_key_defaults();
        credential.normalize_external_idp_defaults();
        if credential.is_api_key_credential() {
            let api_key = credential
                .kiro_api_key
                .as_deref()
                .ok_or_else(|| anyhow::anyhow!("API Key 凭据缺少 kiroApiKey"))?;
            if api_key.trim().is_empty() {
                anyhow::bail!("kiroApiKey 为空");
            }
        } else {
            validate_refresh_token(&credential)?;
        }

        {
            let entries = self.entries.lock();
            if credential.is_api_key_credential() {
                let new_hash = credential.kiro_api_key.as_deref().map(sha256_hex);
                if let Some(new_hash) = new_hash.as_deref() {
                    let duplicate = entries.iter().any(|entry| {
                        entry.id != id
                            && entry
                                .credentials
                                .kiro_api_key
                                .as_deref()
                                .map(sha256_hex)
                                .as_deref()
                                == Some(new_hash)
                    });
                    if duplicate {
                        anyhow::bail!("凭据已存在（kiroApiKey 重复）");
                    }
                }
            } else {
                let new_hash = credential.refresh_token.as_deref().map(sha256_hex);
                if let Some(new_hash) = new_hash.as_deref() {
                    let duplicate = entries.iter().any(|entry| {
                        entry.id != id
                            && entry
                                .credentials
                                .refresh_token
                                .as_deref()
                                .map(sha256_hex)
                                .as_deref()
                                == Some(new_hash)
                    });
                    if duplicate {
                        anyhow::bail!("凭据已存在（refreshToken 重复）");
                    }
                }
            }
        }
        self.ensure_machine_id_available(&credential, Some(id))?;

        self.invalidate_refresh_state_for_credential(id);

        if reset_runtime_state {
            self.persist_credential_update_with_runtime_patch(
                &base,
                &credential,
                CredentialRuntimeStatePatch {
                    failure_count: Some(0),
                    refresh_failure_count: Some(0),
                    disabled_reason: CredentialRuntimeDisabledReasonPatch::Clear,
                    credential_disabled: Some(false),
                    advance_generation: true,
                    ..Default::default()
                },
            )?;
            let mut entries = self.entries.lock();
            let entry = entries
                .iter_mut()
                .find(|e| e.id == id)
                .ok_or_else(|| anyhow::anyhow!("凭据不存在: {}", id))?;
            entry.cooldown_until = None;
            entry.refresh_block = None;
            entry.cooldown_reason = None;
            entry.model_cooldowns.clear();
            entry.rate_limit_available_at = None;
            entry.health = SchedulerHealthState::default();
            entry.model_health.clear();
            entry.selection_events.clear();
            drop(entries);
            self.clear_scheduler_dispatch_block_for_credential(id)?;
            self.clear_scheduler_state_for_credential(id, false);
        } else {
            self.persist_credential_update(&base, &credential)?;
        }

        self.publish_credentials_changed("credential_auth_updated");
        self.notify_dispatch_state_changed();
        Ok(())
    }

    #[allow(dead_code)]
    pub fn update_credential_profile_arn(
        &self,
        id: u64,
        profile_arn: Option<String>,
    ) -> anyhow::Result<()> {
        let profile_arn = profile_arn
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());
        self.persist_credential_mutation(id, |credential| {
            credential.profile_arn = profile_arn;
            Ok(())
        })?;
        self.publish_credentials_changed("credential_profile_arn_updated");
        Ok(())
    }

    /// 请求热路径版本：本地 profileArn 立即生效，PgSQL 凭据 CAS 异步持久化。
    /// 当前内存中的 profileArn（管理端比较同步前后的值用）。
    pub fn credential_profile_arn(&self, id: u64) -> Option<String> {
        self.entries
            .lock()
            .iter()
            .find(|entry| entry.id == id)
            .and_then(|entry| entry.credentials.profile_arn.clone())
    }

    pub fn update_credential_profile_arn_deferred(
        &self,
        id: u64,
        profile_arn: Option<String>,
    ) -> anyhow::Result<()> {
        let profile_arn = profile_arn
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());
        let (base, requested) = {
            let mut entries = self.entries.lock();
            let entry = entries
                .iter_mut()
                .find(|entry| entry.id == id)
                .ok_or_else(|| anyhow::anyhow!("凭据不存在: {}", id))?;
            let base = Self::credential_from_entry(entry);
            if entry.credentials.profile_arn == profile_arn {
                return Ok(());
            }
            entry.credentials.profile_arn = profile_arn;
            let requested = Self::credential_from_entry(entry);
            (base, requested)
        };
        self.invalidate_model_capability_cohorts();
        self.persist_credential_update_best_effort(
            "异步保存凭据 profileArn 到 PgSQL",
            base,
            requested,
        );
        self.publish_credentials_changed("credential_profile_arn_updated");
        Ok(())
    }

    /// 重置凭据失败计数并重新启用（Admin API）
    pub fn reset_and_enable(&self, id: u64) -> anyhow::Result<()> {
        {
            let entries = self.entries.lock();
            let entry = entries
                .iter()
                .find(|e| e.id == id)
                .ok_or_else(|| anyhow::anyhow!("凭据不存在: {}", id))?;
            if entry.disabled_reason == Some(DisabledReason::InvalidConfig) {
                anyhow::bail!("凭据 #{} 因配置无效被禁用，请修正配置后重启服务", id);
            }
        }
        self.invalidate_refresh_state_for_credential(id);
        let persisted = self.persist_runtime_patch_value(
            id,
            CredentialRuntimeStatePatch {
                failure_count: Some(0),
                refresh_failure_count: Some(0),
                disabled_reason: CredentialRuntimeDisabledReasonPatch::Clear,
                credential_disabled: Some(false),
                advance_generation: true,
                ..Default::default()
            },
        )?;

        {
            let mut entries = self.entries.lock();
            let entry = entries
                .iter_mut()
                .find(|e| e.id == id)
                .ok_or_else(|| anyhow::anyhow!("凭据不存在: {}", id))?;
            if entry.disabled_reason == Some(DisabledReason::InvalidConfig) {
                anyhow::bail!("凭据 #{} 因配置无效被禁用，请修正配置后重启服务", id);
            }
            if !persisted {
                entry.failure_count = 0;
                entry.refresh_failure_count = 0;
                entry.credentials.disabled = false;
                entry.disabled = false;
                entry.disabled_reason = None;
            }
            entry.auto_heal_consecutive_rounds = 0;
            entry.last_auto_heal_at = None;
            entry.upstream_fault_streak = 0;
            entry.cooldown_until = None;
            entry.refresh_block = None;
            entry.cooldown_reason = None;
            entry.model_cooldowns.clear();
            entry.rate_limit_available_at = None;
        }
        self.select_highest_priority();
        self.clear_scheduler_dispatch_block_for_credential(id)?;
        self.clear_scheduler_state_for_credential(id, false);
        self.invalidate_model_capability_cohorts();
        self.notify_dispatch_state_changed();
        self.publish_credentials_changed("credential_reset_and_enabled");
        Ok(())
    }

    /// 获取指定凭据的使用额度（Admin API）
    pub async fn get_usage_limits_for(&self, id: u64) -> anyhow::Result<UsageLimitsResponse> {
        let mut config = self.runtime_config();
        config.snapshot_kiro_version_for_request();
        let request_kiro_version = config.effective_kiro_version();
        let ctx = self
            .acquire_context_for_credential_with_version(id, Some(&request_kiro_version))
            .await?;
        let token = ctx.token;
        let credentials = ctx.credentials;

        let effective_proxy = credentials.effective_proxy(self.proxy.as_ref());
        let usage_limits =
            get_usage_limits(&credentials, &config, &token, effective_proxy.as_ref()).await?;
        self.apply_live_quota(id, credentials.storage_revision, &usage_limits);

        // 上游只负责提供可验证的身份提示；仅在本地 email 为空时写回，
        // 避免覆盖管理员手工维护的账号标签或发生并发覆盖。
        if let Some(email) = usage_limits.email() {
            let email = email.to_string();
            let current_email = self
                .entries
                .lock()
                .iter()
                .find(|entry| entry.id == id)
                .and_then(|entry| entry.credentials.email.clone());
            if current_email
                .as_deref()
                .is_none_or(|value| value.trim().is_empty())
            {
                if let Err(error) = self.persist_credential_mutation(id, |credential| {
                    if credential
                        .email
                        .as_deref()
                        .is_none_or(|value| value.trim().is_empty())
                    {
                        credential.email = Some(email.clone());
                    }
                    Ok(())
                }) {
                    tracing::warn!(
                        "上游 email 自动补齐后持久化失败（不影响本次查询）: {}",
                        error
                    );
                } else {
                    self.publish_credentials_changed("credential_email_updated");
                }
            }
        }

        // provider 同样只在本地为空时写回：Portal GetUserInfo 返回的 idp 是账号的实际身份提供方，
        // 用于卡片展示和后续 Portal 请求的 Idp cookie；导入时已带 provider 的账号不改。
        if let Some(idp) = usage_limits.idp() {
            let idp = idp.to_string();
            let provider_missing = self
                .entries
                .lock()
                .iter()
                .find(|entry| entry.id == id)
                .is_some_and(|entry| {
                    entry
                        .credentials
                        .provider
                        .as_deref()
                        .is_none_or(|value| value.trim().is_empty())
                });
            if provider_missing {
                if let Err(error) = self.persist_credential_mutation(id, |credential| {
                    if credential
                        .provider
                        .as_deref()
                        .is_none_or(|value| value.trim().is_empty())
                    {
                        credential.provider = Some(idp.clone());
                    }
                    Ok(())
                }) {
                    tracing::warn!(
                        "上游 provider 自动补齐后持久化失败（不影响本次查询）: {}",
                        error
                    );
                } else {
                    self.publish_credentials_changed("credential_provider_updated");
                }
            }
        }

        // 更新订阅等级到凭据（仅在发生变化时持久化）
        if let Some(subscription_title) = usage_limits.subscription_title() {
            let old_title = self
                .entries
                .lock()
                .iter()
                .find(|entry| entry.id == id)
                .map(|entry| entry.credentials.subscription_title.clone());
            if old_title
                .as_ref()
                .is_some_and(|title| title.as_deref() != Some(subscription_title))
            {
                let requested_title = subscription_title.to_string();
                if let Err(e) = self.persist_credential_mutation(id, |credential| {
                    credential.subscription_title = Some(requested_title);
                    Ok(())
                }) {
                    tracing::warn!("订阅等级更新后持久化失败（不影响本次请求）: {}", e);
                } else {
                    tracing::info!(
                        "凭据 #{} 订阅等级已更新: {:?} -> {}",
                        id,
                        old_title.flatten(),
                        subscription_title
                    );
                    self.publish_credentials_changed("subscription_title_updated");
                    if let Some(observer) = self.subscription_tier_observer.get() {
                        observer(
                            id,
                            crate::model::model_support::subscription_tier_key(Some(
                                subscription_title,
                            )),
                        );
                    }
                }
            }
        }

        Ok(usage_limits)
    }

    /// 设置指定凭据的上游 Overages 开关并返回刷新后的 usageLimits。
    pub async fn set_overage_status_for(
        &self,
        id: u64,
        enabled: bool,
    ) -> anyhow::Result<UsageLimitsResponse> {
        let mut config = self.runtime_config();
        config.snapshot_kiro_version_for_request();
        let request_kiro_version = config.effective_kiro_version();
        let ctx = self
            .acquire_context_for_credential_with_version(id, Some(&request_kiro_version))
            .await?;
        let token = ctx.token;
        let credentials = ctx.credentials;

        let effective_proxy = credentials.effective_proxy(self.proxy.as_ref());
        set_overage_status(
            &credentials,
            &config,
            &token,
            effective_proxy.as_ref(),
            enabled,
        )
        .await?;

        let usage_limits =
            get_usage_limits(&credentials, &config, &token, effective_proxy.as_ref()).await?;
        self.apply_live_quota(id, credentials.storage_revision, &usage_limits);
        Ok(usage_limits)
    }

    /// 为不在凭据池里的凭据（号库账号、导入前的能力发现）刷新 token 并构造调用上下文。
    ///
    /// 使用凭据绑定的代理资源；不保存 token、不启用 / 禁用任何池内凭据，也不占用调度并发槽。
    pub async fn acquire_context_for_external_credentials(
        &self,
        credentials: KiroCredentials,
    ) -> anyhow::Result<CallContext> {
        let request_kiro_version = self.runtime_config().effective_kiro_version();
        self.acquire_context_for_external_credentials_with_version(
            credentials,
            Some(&request_kiro_version),
        )
        .await
    }

    pub async fn acquire_context_for_external_credentials_with_version(
        &self,
        mut credentials: KiroCredentials,
        request_kiro_version: Option<&str>,
    ) -> anyhow::Result<CallContext> {
        credentials.canonicalize_auth_method();
        credentials.normalize_api_key_defaults();
        credentials.normalize_external_idp_defaults();

        if credentials.is_api_key_credential() {
            let credentials = self.resolve_proxy_for_credential(credentials)?;
            let token = credentials
                .kiro_api_key
                .clone()
                .ok_or_else(|| anyhow::anyhow!("API Key 凭据缺少 kiroApiKey"))?;
            return Ok(CallContext {
                id: EXTERNAL_CREDENTIAL_CONTEXT_ID,
                credentials,
                token,
                sticky_bound: false,
                fallback_from_sticky: false,
                in_flight_lease: None,
            });
        }

        let source_credentials = credentials.clone();
        let credentials = self.resolve_proxy_for_credential(credentials)?;
        let effective_proxy = credentials.effective_proxy(self.proxy.as_ref());
        let mut config = self.runtime_config();
        if let Some(version) = request_kiro_version {
            config.pin_kiro_version_for_request(version.to_string());
        }
        let admission = RefreshSendAdmission::new(
            None,
            self.auxiliary_concurrency_controller(),
            self.auxiliary_runtime.token_refresh_admission_controller(),
        );
        let client = self
            .refresh_http_client(config.tls_backend, effective_proxy.as_ref())
            .await?;
        let refreshed =
            refresh_token_with_region_rotation(&credentials, &config, client, Some(admission))
                .await?
                .credentials;
        let refreshed = Self::preserve_proxy_fields(refreshed, &source_credentials);
        self.token_context_from_credentials_until(
            EXTERNAL_CREDENTIAL_CONTEXT_ID,
            refreshed,
            false,
            tokio::time::Instant::now() + CREDENTIAL_PGSQL_WORKFLOW_TIMEOUT,
        )
        .await
    }

    /// Refreshes a credential that is not in the pool (the account inventory) and returns the
    /// refreshed credential, so the caller can store a rotated refresh token. Uses the same refresh
    /// path and proxy handling as pool accounts; nothing is added to the pool or the scheduler.
    pub async fn refresh_detached_credential(
        &self,
        credentials: KiroCredentials,
    ) -> anyhow::Result<KiroCredentials> {
        let source = credentials.clone();
        let refreshed = self
            .acquire_context_for_external_credentials(credentials)
            .await?
            .credentials;
        // The call context carries the proxy resource resolved into a URL and password. The
        // stored credential keeps its own binding, or a change to the resource never reaches it.
        Ok(Self::preserve_proxy_fields(refreshed, &source))
    }

    /// A call context for a credential outside the pool whose access token (or API key) is
    /// still good: resolves its proxy, does not refresh, takes no scheduling slot.
    pub fn detached_call_context(
        &self,
        mut credentials: KiroCredentials,
    ) -> anyhow::Result<CallContext> {
        credentials.canonicalize_auth_method();
        credentials.normalize_api_key_defaults();
        credentials.normalize_external_idp_defaults();
        let credentials = self.resolve_proxy_for_credential(credentials)?;
        let token = if credentials.is_api_key_credential() {
            credentials.kiro_api_key.clone()
        } else {
            credentials.access_token.clone()
        }
        .filter(|token| !token.is_empty())
        .ok_or_else(|| anyhow::anyhow!("凭据缺少可用 token"))?;
        Ok(CallContext {
            id: EXTERNAL_CREDENTIAL_CONTEXT_ID,
            credentials,
            token,
            sticky_bound: false,
            fallback_from_sticky: false,
            in_flight_lease: None,
        })
    }

    /// Queries quota and subscription for a credential that is not in the pool, using an access
    /// token that is still valid. Does not refresh.
    pub async fn usage_limits_for_detached_credential(
        &self,
        credentials: &KiroCredentials,
    ) -> anyhow::Result<UsageLimitsResponse> {
        let resolved = self.resolve_proxy_for_credential(credentials.clone())?;
        let token = if resolved.is_api_key_credential() {
            resolved.kiro_api_key.clone()
        } else {
            resolved.access_token.clone()
        }
        .ok_or_else(|| anyhow::anyhow!("凭据缺少可用 token"))?;
        let effective_proxy = resolved.effective_proxy(self.proxy.as_ref());
        let config = self.runtime_config();
        get_usage_limits(&resolved, &config, &token, effective_proxy.as_ref()).await
    }

    /// Whether a proxy resource exists and is enabled in the runtime snapshot.
    pub fn proxy_resource_enabled(&self, id: u64) -> bool {
        self.proxy_resources
            .lock()
            .get(&id)
            .is_some_and(|resource| resource.enabled)
    }

    pub(crate) fn inventory_push_proxy(
        &self,
        credentials: KiroCredentials,
    ) -> anyhow::Result<Option<ProxyConfig>> {
        let resolved = self.resolve_proxy_for_credential(credentials)?;
        Ok(resolved.effective_proxy(self.proxy.as_ref()))
    }

    #[cfg(test)]
    pub async fn add_credential(&self, new_cred: KiroCredentials) -> anyhow::Result<u64> {
        self.add_credential_with_setup(new_cred, |_| async { None })
            .await
    }

    /// Apply the importer's model policy after validating the token, before
    /// publishing the account to either the database or the scheduler.
    pub(crate) async fn add_credential_with_setup<F, Fut>(
        &self,
        new_cred: KiroCredentials,
        setup: F,
    ) -> anyhow::Result<u64>
    where
        F: FnOnce(KiroCredentials) -> Fut,
        Fut: std::future::Future<Output = Option<Vec<String>>>,
    {
        let mut new_cred = new_cred;
        new_cred.canonicalize_auth_method();
        new_cred.normalize_api_key_defaults();
        new_cred.normalize_external_idp_defaults();

        // 1. 基本验证
        if let Some(resource_id) = new_cred.proxy_resource_id {
            let exists = self.proxy_resources.lock().contains_key(&resource_id);
            if !exists {
                anyhow::bail!("代理资源不存在: {}", resource_id);
            }
        }

        if new_cred.is_api_key_credential() {
            let api_key = new_cred
                .kiro_api_key
                .as_deref()
                .ok_or_else(|| anyhow::anyhow!("API Key 凭据缺少 kiroApiKey"))?;
            if api_key.trim().is_empty() {
                anyhow::bail!("kiroApiKey 为空");
            }
        } else {
            validate_refresh_token(&new_cred)?;
        }

        // 2. 刷新 token 之前先查一次重复，避免对已有账号发起网络刷新；写库前在 credential_insert_gate
        //    里还会再查一次，覆盖并发导入同一账号的情况。
        self.ensure_credential_not_duplicated(&new_cred)?;
        self.ensure_machine_id_available(&new_cred, None)?;
        let dedup_probe = new_cred.clone();

        // 3. 验证凭据有效性（API Key 无需网络刷新）
        let (mut validated_cred, learned_auth_region) = if new_cred.is_api_key_credential() {
            (new_cred.clone(), None)
        } else {
            let new_cred_for_proxy = self.resolve_proxy_for_credential(new_cred.clone())?;
            let effective_proxy = new_cred_for_proxy.effective_proxy(self.proxy.as_ref());
            let mut config = self.runtime_config();
            config.snapshot_kiro_version_for_request();
            let admission = RefreshSendAdmission::new(
                None,
                self.auxiliary_concurrency_controller(),
                self.auxiliary_runtime.token_refresh_admission_controller(),
            );
            let client = self
                .refresh_http_client(config.tls_backend, effective_proxy.as_ref())
                .await?;
            let refreshed = refresh_token_with_region_rotation(
                &new_cred_for_proxy,
                &config,
                client,
                Some(admission),
            )
            .await?;
            (refreshed.credentials, refreshed.learned_auth_region)
        };

        // 4. 保留用户输入的元数据
        validated_cred.priority = new_cred.priority;
        validated_cred.auth_method = new_cred.auth_method.map(|m| {
            if m.eq_ignore_ascii_case("builder-id") || m.eq_ignore_ascii_case("iam") {
                "idc".to_string()
            } else {
                m
            }
        });
        if new_cred.profile_arn.is_some() {
            validated_cred.profile_arn = new_cred.profile_arn;
        }
        validated_cred.client_id = new_cred.client_id;
        validated_cred.client_secret = new_cred.client_secret;
        validated_cred.token_endpoint = new_cred.token_endpoint;
        validated_cred.issuer_url = new_cred.issuer_url;
        validated_cred.scopes = new_cred.scopes;
        validated_cred.region = new_cred.region;
        validated_cred.auth_region = new_cred.auth_region;
        if let Some(region) = learned_auth_region {
            tracing::info!(auth_region = %region, "导入时在非默认 Auth Region 刷新成功，已记录为账号 authRegion");
            validated_cred.auth_region = Some(region);
        }
        validated_cred.api_region = new_cred.api_region;
        validated_cred.machine_id = new_cred.machine_id;
        validated_cred.email = new_cred.email;
        validated_cred.proxy_url = new_cred.proxy_url;
        validated_cred.proxy_username = new_cred.proxy_username;
        validated_cred.proxy_password = new_cred.proxy_password;
        validated_cred.proxy_resource_id = new_cred.proxy_resource_id;
        validated_cred.kiro_api_key = new_cred.kiro_api_key;
        validated_cred.endpoint = new_cred.endpoint;
        validated_cred.normalize_api_key_defaults();
        validated_cred.normalize_external_idp_defaults();
        validated_cred.model_filter_mode = new_cred.model_filter_mode;
        validated_cred.supported_models = new_cred.supported_models;
        if let Some(models) = setup(validated_cred.clone()).await {
            validated_cred.supported_models = models;
            validated_cred.normalize_supported_models();
            validated_cred.model_filter_mode =
                crate::model::model_support::ModelFilterMode::Allowlist;
        }
        let initial_disabled = new_cred.disabled;
        let warmup_remaining = self.runtime_config().credential_warmup_requests;
        let initial_runtime_patch = CredentialRuntimeStatePatch {
            failure_count: Some(0),
            refresh_failure_count: Some(0),
            disabled_reason: if initial_disabled {
                CredentialRuntimeDisabledReasonPatch::Set(
                    DisabledReason::Manual.as_str().to_string(),
                )
            } else {
                CredentialRuntimeDisabledReasonPatch::Clear
            },
            warmup_remaining: Some(warmup_remaining),
            credential_disabled: Some(initial_disabled),
            ..Default::default()
        };
        // 5. 复查重复、写库、登记到内存这三步串行，否则并发导入同一账号时两边都能通过上面的预检。
        //    原始 token 和刷新后返回的 token 都要查：刷新可能换发新的 refreshToken。PgSQL 的唯一索引
        //    仍会拒绝重复，这里提前拦下，并让内存列表与数据库保持一致。
        let _insert_guard = self.credential_insert_gate.lock().await;
        self.ensure_credential_not_duplicated(&dedup_probe)?;
        self.ensure_credential_not_duplicated(&validated_cred)?;
        self.ensure_machine_id_available(&dedup_probe, None)?;
        let (new_id, persisted_runtime) = if let Some(store) = &self.postgres_store {
            validated_cred.disabled = initial_disabled;
            let operation_id = uuid::Uuid::new_v4();
            let (inserted, runtime) = credential_pgsql_sync_with_timeout(
                "原子新增凭据及初始运行态",
                CREDENTIAL_PGSQL_SYNC_TIMEOUT,
                store.insert_credential_with_runtime_patch(
                    &validated_cred,
                    operation_id,
                    &initial_runtime_patch,
                ),
            )
            .await?;
            let id = inserted
                .id
                .ok_or_else(|| anyhow::anyhow!("PgSQL 新增凭据未返回 id"))?;
            validated_cred = inserted;
            (id, Some(runtime))
        } else {
            let id = {
                let entries = self.entries.lock();
                entries.iter().map(|e| e.id).max().unwrap_or(0) + 1
            };
            validated_cred.id = Some(id);
            (id, None)
        };

        // 账号 ID 已经确定后再补齐 identity profile，确保无 token 的凭据也不会
        // 因为临时导入对象缺少 id 而落入共享 fallback bucket。
        let identity_changed =
            machine_id::ensure_identity_fields(&mut validated_cred, &self.runtime_config());
        if identity_changed {
            if let Some(store) = &self.postgres_store {
                let saved = credential_pgsql_sync_with_timeout(
                    "保存新增凭据 identity profile",
                    CREDENTIAL_PGSQL_SYNC_TIMEOUT,
                    store.upsert_credential(&validated_cred),
                )
                .await?;
                match saved {
                    CredentialUpsertCasOutcome::Applied(saved) => validated_cred = saved,
                    CredentialUpsertCasOutcome::Conflict { .. } => {
                        anyhow::bail!("新增凭据 identity profile 写入发生并发冲突")
                    }
                }
            }
        }

        let persisted_state = persisted_runtime.as_ref().map(|runtime| &runtime.state);
        let persisted_disabled = persisted_runtime
            .as_ref()
            .map_or(initial_disabled, |runtime| runtime.credential_disabled);
        let persisted_reason = persisted_state
            .and_then(|state| state.disabled_reason.as_deref())
            .and_then(DisabledReason::from_str)
            .or_else(|| persisted_disabled.then_some(DisabledReason::Manual));

        self.register_added_credential_entry(
            CredentialEntry {
                id: new_id,
                credentials: validated_cred,
                failure_count: persisted_state.map_or(0, |state| state.failure_count),
                refresh_failure_count: persisted_state
                    .map_or(0, |state| state.refresh_failure_count),
                runtime_revision: persisted_state.map_or(0, |state| state.revision),
                runtime_generation: persisted_state.map_or(0, |state| state.generation),
                runtime_persistence_degraded: false,
                runtime_persistence_quarantined: false,
                removal_in_progress: false,
                disabled: persisted_disabled,
                disabled_reason: persisted_reason,
                account_quota_block_until: None,
                success_count: 0,
                total_selection_count: 0,
                last_used_at: None,
                cooldown_until: None,
                refresh_block: None,
                cooldown_reason: None,
                model_cooldowns: HashMap::new(),
                rate_limit_available_at: None,
                in_flight_requests: 0,
                in_flight_leases: Vec::new(),
                warmup_remaining: persisted_state
                    .map_or(warmup_remaining, |state| state.warmup_remaining),
                health: SchedulerHealthState::default(),
                model_health: HashMap::new(),
                selection_events: VecDeque::new(),
                last_auto_heal_at: None,
                auto_heal_consecutive_rounds: 0,
                upstream_fault_streak: 0,
                upstream_fault_seq: 0,
                redis_full_until: None,
                last_upstream_fault_concentrated: false,
                degrade_scores: HashMap::new(),
            },
            persisted_state,
        );

        // 6. 无 PgSQL 的测试模式需要在这里补持久化；PgSQL 模式上面已先写库再更新内存。
        if self.postgres_store.is_none() {
            self.persist_credentials()?;
        }
        self.invalidate_model_capability_cohorts();
        self.publish_credentials_changed("credential_added");
        self.notify_dispatch_state_changed();

        tracing::info!("成功添加凭据 #{}", new_id);
        Ok(new_id)
    }

    fn register_added_credential_entry(
        &self,
        added: CredentialEntry,
        persisted_state: Option<&CredentialRuntimeStateRow>,
    ) {
        let mut entries = self.entries.lock();
        if let Some(existing) = entries.iter_mut().find(|entry| entry.id == added.id) {
            // A reload may already have observed the newly committed row before the importing
            // task registered it locally. Keep a single ID and any newer runtime/lease state.
            if added.credentials.storage_revision >= existing.credentials.storage_revision {
                existing.credentials = added.credentials;
                Self::recompute_entry_disabled(existing);
            }
            if let Some(state) = persisted_state {
                Self::apply_runtime_state_if_newer(existing, state);
            }
        } else {
            entries.push(added);
        }
        self.credential_membership_epoch
            .fetch_add(1, Ordering::Release);
    }

    /// 设置凭据预热剩余请求数。0 表示关闭预热。
    pub fn set_warmup_remaining(&self, id: u64, warmup_remaining: u32) -> anyhow::Result<()> {
        {
            let entries = self.entries.lock();
            entries
                .iter()
                .find(|e| e.id == id)
                .ok_or_else(|| anyhow::anyhow!("凭据不存在: {}", id))?;
        }
        let persisted = self.persist_runtime_patch_value(
            id,
            CredentialRuntimeStatePatch {
                warmup_remaining: Some(warmup_remaining),
                advance_generation: true,
                ..Default::default()
            },
        )?;

        if !persisted {
            let mut entries = self.entries.lock();
            let entry = entries
                .iter_mut()
                .find(|e| e.id == id)
                .ok_or_else(|| anyhow::anyhow!("凭据不存在: {}", id))?;
            entry.warmup_remaining = warmup_remaining;
        }
        self.publish_credentials_changed("credential_warmup_updated");
        self.notify_dispatch_state_changed();
        Ok(())
    }

    pub fn set_credential_proxy(
        &self,
        id: u64,
        proxy_resource_id: Option<u64>,
        proxy_url: Option<String>,
        proxy_username: Option<String>,
        proxy_password: Option<String>,
    ) -> anyhow::Result<()> {
        if let Some(resource_id) = proxy_resource_id {
            let exists = self.proxy_resources.lock().contains_key(&resource_id);
            if !exists {
                anyhow::bail!("代理资源不存在: {}", resource_id);
            }
        }

        self.persist_credential_mutation(id, |credential| {
            credential.proxy_resource_id = proxy_resource_id;
            credential.proxy_url = proxy_url;
            credential.proxy_username = proxy_username;
            credential.proxy_password = proxy_password;
            Ok(())
        })?;
        self.publish_credentials_changed("credential_proxy_updated");
        self.notify_dispatch_state_changed();
        Ok(())
    }

    /// Deletes enabled or disabled credentials after active leases and refreshes have drained.
    pub fn delete_credential(&self, id: u64) -> anyhow::Result<()> {
        self.delete_credential_after_keeping(id, |_| Ok(()))
            .map_err(KeepThenDeleteError::into_error)
    }

    /// Deletes a credential after `keep` stored its latest copy somewhere else (the
    /// account inventory). `keep` runs after the same checks as a plain delete and while the
    /// token refresh gate is held, so the copy has the refresh token that is being deleted and no
    /// refresh can rotate it in between. Nothing is deleted when `keep` fails; when the delete
    /// fails after `keep` succeeded, the error hands `keep`'s result back so it can be undone.
    pub fn delete_credential_after_keeping<T>(
        &self,
        id: u64,
        keep: impl FnOnce(&KiroCredentials) -> anyhow::Result<T>,
    ) -> Result<T, KeepThenDeleteError<T>> {
        {
            let mut entries = self.entries.lock();
            let entry = entries
                .iter_mut()
                .find(|entry| entry.id == id)
                .ok_or_else(|| {
                    KeepThenDeleteError::NotKept(anyhow::anyhow!("凭据不存在: {}", id))
                })?;
            if entry.removal_in_progress {
                return Err(KeepThenDeleteError::NotKept(anyhow::anyhow!(
                    "账号 #{} 正在删除或移入库存，请稍后重试",
                    id
                )));
            }
            entry.removal_in_progress = true;
        }
        let _removal_guard = CredentialRemovalGuard { manager: self, id };

        self.set_scheduler_dispatch_block_for_credential(id)
            .map_err(KeepThenDeleteError::NotKept)?;
        let in_flight_requests = self
            .in_flight_requests_for_credential(id)
            .map_err(KeepThenDeleteError::NotKept)?;
        if in_flight_requests > 0 {
            return Err(KeepThenDeleteError::NotKept(anyhow::anyhow!(
                "凭据 #{} 仍有 {} 个请求正在执行，请等待请求完成后再删除",
                id,
                in_flight_requests
            )));
        }

        // 行级软删除，并清理该凭据的统计/运行态残留。成功后再更新本进程快照。
        let refresh_state = self.refresh_state_for_credential(id);
        let _refresh_guard = refresh_state.gate.try_lock().map_err(|_| {
            KeepThenDeleteError::NotKept(anyhow::anyhow!(
                "凭据 #{} 正在刷新 Token，请稍后再删除",
                id
            ))
        })?;
        let latest = {
            let entries = self.entries.lock();
            let entry = entries.iter().find(|e| e.id == id).ok_or_else(|| {
                KeepThenDeleteError::NotKept(anyhow::anyhow!("凭据不存在: {}", id))
            })?;
            let mut credentials = entry.credentials.clone();
            credentials.canonicalize_auth_method();
            credentials.normalize_api_key_defaults();
            credentials.normalize_external_idp_defaults();
            credentials.disabled = entry.disabled;
            credentials
        };
        let kept = keep(&latest).map_err(KeepThenDeleteError::NotKept)?;
        if let Err(error) = self.delete_persisted_credential_state(id) {
            return Err(KeepThenDeleteError::DeleteFailed { kept, error });
        }

        let was_current = {
            let mut entries = self.entries.lock();
            let current_id = *self.current_id.lock();
            let was_current = current_id == id;
            entries.retain(|e| e.id != id);
            self.credential_membership_epoch
                .fetch_add(1, Ordering::Release);
            was_current
        };
        self.clear_pending_persistence_for_credential(id);

        // 如果删除的是当前凭据，切换到优先级最高的可用凭据
        if was_current {
            self.select_highest_priority();
        }
        self.unbind_sessions_for_credential(id);
        // The precondition above guarantees this process currently sees no active lease. Keep
        // the non-destructive cleanup mode so an in-flight guard owned by another instance can
        // still release naturally instead of having its capacity erased underneath it.
        self.clear_scheduler_state_for_credential(id, false);
        self.remove_refresh_state_for_credential(id);
        self.invalidate_model_capability_cohorts();
        self.notify_dispatch_state_changed();

        // 如果删除后没有任何凭据，将 current_id 重置为 0（与初始化行为保持一致）
        {
            let entries = self.entries.lock();
            if entries.is_empty() {
                let mut current_id = self.current_id.lock();
                *current_id = 0;
                tracing::info!("所有凭据已删除，current_id 已重置为 0");
            }
        }

        self.publish_credentials_changed("credential_deleted");

        tracing::info!("已删除凭据 #{}", id);
        Ok(kept)
    }

    /// 强制刷新指定凭据的 Token（Admin API）
    ///
    /// 无条件调用上游 API 重新获取 access token，不检查是否过期。
    /// 适用于排查问题、Token 异常但未过期、主动更新凭据状态等场景。
    pub async fn force_refresh_token_for(&self, id: u64) -> anyhow::Result<()> {
        self.force_refresh_token_for_with_budgets(id, TokenRefreshBudgets::default())
            .await
    }

    fn automatic_recovery_context_is_current(
        credentials: &KiroCredentials,
        expected_access_token: &str,
        expected_storage_revision: u64,
    ) -> anyhow::Result<bool> {
        if credentials.storage_revision < expected_storage_revision {
            return Err(RefreshFailure::new(
                RefreshFailureStage::Coordination,
                RefreshFailureKind::Coordination,
                None,
                None,
                false,
            )
            .into());
        }
        Ok(credentials.access_token.as_deref() == Some(expected_access_token))
    }

    /// Conditionally recover an access token rejected by an inference or MCP request.
    ///
    /// Unlike the Admin force-refresh API, this request-path operation is tied to the exact
    /// access-token generation observed by the failed call and consumes that request's auxiliary
    /// attempt budget. Concurrent callers share the same typed positive or negative result.
    pub(crate) async fn recover_invalid_access_token_for(
        &self,
        id: u64,
        expected_access_token: &str,
        expected_storage_revision: u64,
        auxiliary_attempt_budget: Arc<AuxiliaryAttemptBudget>,
        request_kiro_version: Option<&str>,
    ) -> anyhow::Result<AutomaticTokenRecoveryOutcome> {
        let initial_credentials = {
            let entries = self.entries.lock();
            entries
                .iter()
                .find(|entry| entry.id == id)
                .map(|entry| entry.credentials.clone())
                .ok_or_else(|| anyhow::anyhow!("凭据不存在: {}", id))?
        };
        if !Self::automatic_recovery_context_is_current(
            &initial_credentials,
            expected_access_token,
            expected_storage_revision,
        )? {
            return Ok(AutomaticTokenRecoveryOutcome::CredentialChanged);
        }
        auxiliary_attempt_budget.ensure_available(AuxiliaryAttemptKind::TokenRefresh)?;

        let deadlines = TokenRefreshBudgets::default().deadlines()?;
        let refresh_state = self.refresh_state_for_credential(id);
        let _guard =
            acquire_refresh_lock_until(&refresh_state.gate, deadlines.coordination, id).await?;
        let refresh_reset_generation = refresh_state.generation();

        // The failed request can wait behind another refresh or an Admin credential update. Only
        // the exact token generation that produced the upstream auth error may initiate a send.
        let locked_credentials = {
            let entries = self.entries.lock();
            entries
                .iter()
                .find(|entry| entry.id == id)
                .map(|entry| entry.credentials.clone())
                .ok_or_else(|| anyhow::anyhow!("凭据不存在: {}", id))?
        };
        if !Self::automatic_recovery_context_is_current(
            &locked_credentials,
            expected_access_token,
            expected_storage_revision,
        )? {
            refresh_state.clear_failure();
            return Ok(AutomaticTokenRecoveryOutcome::CredentialChanged);
        }
        auxiliary_attempt_budget.ensure_available(AuxiliaryAttemptKind::TokenRefresh)?;

        let credentials_for_proxy = self
            .resolve_proxy_for_credential(locked_credentials.clone())
            .map_err(|_| {
                anyhow::Error::new(RefreshFailure::new(
                    RefreshFailureStage::Validation,
                    RefreshFailureKind::InvalidConfiguration,
                    None,
                    None,
                    false,
                ))
            })?;
        let effective_proxy = credentials_for_proxy.effective_proxy(self.proxy.as_ref());
        let refresh_identity = {
            let mut config = self.runtime_config();
            if let Some(version) = request_kiro_version {
                config.pin_kiro_version_for_request(version.to_string());
            }
            RefreshAttemptIdentity::from_automatic_recovery_request(
                &credentials_for_proxy,
                expected_access_token,
                &config,
                effective_proxy.as_ref(),
            )
        };
        if let Some(failure) = refresh_state.replay_failure(&refresh_identity, Instant::now(), true)
        {
            tracing::debug!(
                credential_id = id,
                refresh_stage = failure.stage.as_str(),
                refresh_kind = failure.kind.as_str(),
                "automatic auth recovery reused the current typed failure wave"
            );
            if !failure.shared_failure_wave && refresh_failure_requires_health_action(&failure) {
                self.apply_refresh_health_action(id, &failure, None, deadlines.total)
                    .await?;
            }
            return Err(failure.into_shared_failure_wave().into());
        }

        let mut redis_refresh_lease = None;
        let send_started = Arc::new(AtomicBool::new(false));
        let persisted_storage_revision = Arc::new(AtomicU64::new(0));
        let mut redis_lease_drop_guard = None;
        let mut refresh_source = locked_credentials;
        let mut refresh_source_for_proxy = credentials_for_proxy;
        let mut refresh_effective_proxy = effective_proxy;
        if self.redis_store.is_some() {
            match self
                .begin_distributed_refresh_until(id, refresh_identity, true, deadlines.coordination)
                .await?
            {
                DistributedRefreshDecision::Replay(failure) => return Err(failure.into()),
                DistributedRefreshDecision::Succeeded {
                    generation,
                    storage_revision,
                } => {
                    let latest = self
                        .reload_credential_for_refresh_until(id, deadlines.coordination)
                        .await?;
                    let token_changed =
                        latest.access_token.as_deref() != Some(expected_access_token);
                    if storage_revision == 0
                        || latest.storage_revision < storage_revision
                        || is_token_expired(&latest)
                        || !token_changed
                    {
                        tracing::warn!(
                            credential_id = id,
                            refresh_generation = generation,
                            announced_storage_revision = storage_revision,
                            authoritative_storage_revision = latest.storage_revision,
                            token_changed,
                            "Automatic recovery Redis success failed PostgreSQL authority checks"
                        );
                        return Err(RefreshFailure::new(
                            RefreshFailureStage::Coordination,
                            RefreshFailureKind::Coordination,
                            None,
                            None,
                            false,
                        )
                        .into());
                    }
                    {
                        let mut entries = self.entries.lock();
                        let entry = entries
                            .iter_mut()
                            .find(|entry| entry.id == id)
                            .ok_or_else(|| anyhow::anyhow!("凭据不存在: {}", id))?;
                        Self::merge_refresh_fields(&mut entry.credentials, &latest);
                    }
                    refresh_state.clear_failure();
                    return Ok(AutomaticTokenRecoveryOutcome::CredentialChanged);
                }
                DistributedRefreshDecision::Leader(lease) => {
                    redis_lease_drop_guard = self.redis_store.as_ref().map(|redis| {
                        RedisRefreshLeaseDropGuard::new(
                            redis.clone(),
                            self.postgres_store.clone(),
                            lease.clone(),
                            send_started.clone(),
                            persisted_storage_revision.clone(),
                            Some(expected_access_token.to_string()),
                        )
                    });
                    let authoritative = self
                        .reload_credential_for_refresh_until(id, deadlines.coordination)
                        .await?;
                    if !Self::automatic_recovery_context_is_current(
                        &authoritative,
                        expected_access_token,
                        expected_storage_revision,
                    )? {
                        let failure = RefreshFailure::new(
                            RefreshFailureStage::Coordination,
                            RefreshFailureKind::Coordination,
                            None,
                            None,
                            false,
                        );
                        let failure = self
                            .complete_or_cancel_distributed_refresh_failure_until(
                                &lease,
                                &failure,
                                false,
                                deadlines.total,
                            )
                            .await?;
                        if let Some(guard) = redis_lease_drop_guard.as_mut() {
                            guard.disarm();
                        }
                        return Err(failure.into());
                    }
                    let authoritative_for_proxy = self
                        .resolve_proxy_for_credential(authoritative.clone())
                        .map_err(|_| {
                            anyhow::Error::new(RefreshFailure::new(
                                RefreshFailureStage::Validation,
                                RefreshFailureKind::InvalidConfiguration,
                                None,
                                None,
                                false,
                            ))
                        })?;
                    let authoritative_proxy =
                        authoritative_for_proxy.effective_proxy(self.proxy.as_ref());
                    let authoritative_identity = {
                        let mut config = self.runtime_config();
                        if let Some(version) = request_kiro_version {
                            config.pin_kiro_version_for_request(version.to_string());
                        }
                        RefreshAttemptIdentity::from_automatic_recovery_request(
                            &authoritative_for_proxy,
                            expected_access_token,
                            &config,
                            authoritative_proxy.as_ref(),
                        )
                    };
                    if authoritative_identity.0 != lease.identity {
                        let failure = RefreshFailure::new(
                            RefreshFailureStage::Coordination,
                            RefreshFailureKind::Coordination,
                            None,
                            None,
                            false,
                        );
                        let failure = self
                            .complete_or_cancel_distributed_refresh_failure_until(
                                &lease,
                                &failure,
                                false,
                                deadlines.total,
                            )
                            .await?;
                        if let Some(guard) = redis_lease_drop_guard.as_mut() {
                            guard.disarm();
                        }
                        return Err(failure.into());
                    }
                    refresh_source = authoritative;
                    refresh_source_for_proxy = authoritative_for_proxy;
                    refresh_effective_proxy = authoritative_proxy;
                    redis_refresh_lease = Some(lease);
                }
            }
        }

        Self::ensure_refresh_state_generation(&refresh_state, refresh_reset_generation, false)?;
        auxiliary_attempt_budget.ensure_available(AuxiliaryAttemptKind::TokenRefresh)?;
        let mut config = self.runtime_config();
        if let Some(version) = request_kiro_version {
            config.pin_kiro_version_for_request(version.to_string());
        }
        let admission = RefreshSendAdmission::new_with_send_started_marker(
            Some(auxiliary_attempt_budget),
            self.auxiliary_concurrency_controller(),
            self.auxiliary_runtime.token_refresh_admission_controller(),
            send_started.clone(),
        );
        let mut cancellation_guard = RefreshFailureWaveDropGuard::new(
            refresh_state.clone(),
            refresh_identity,
            refresh_reset_generation,
            send_started.clone(),
        );
        let client = self
            .refresh_http_client(config.tls_backend, refresh_effective_proxy.as_ref())
            .await
            .map_err(|_| {
                anyhow::Error::new(RefreshFailure::new(
                    RefreshFailureStage::Internal,
                    RefreshFailureKind::Internal,
                    None,
                    None,
                    false,
                ))
            })?;
        let refresh_result = refresh_token_until(
            &refresh_source_for_proxy,
            &config,
            client,
            Some(admission),
            deadlines.work,
            "automatic auth recovery upstream stage",
        )
        .await;
        if redis_refresh_lease.is_some() {
            cancellation_guard.disarm();
        }

        let mut new_credentials = match refresh_result {
            Ok(credentials) => credentials,
            Err(error) => {
                if let Some(lease) = redis_refresh_lease.as_ref() {
                    let synthetic_failure = RefreshFailure::new(
                        RefreshFailureStage::Coordination,
                        RefreshFailureKind::Coordination,
                        None,
                        None,
                        false,
                    );
                    let failure = error
                        .downcast_ref::<RefreshFailure>()
                        .unwrap_or(&synthetic_failure);
                    let shared = self
                        .complete_or_cancel_distributed_refresh_failure_until(
                            lease,
                            failure,
                            true,
                            deadlines.total,
                        )
                        .await?;
                    if let Some(guard) = redis_lease_drop_guard.as_mut() {
                        guard.disarm();
                    }
                    if error.downcast_ref::<RefreshFailure>().is_some() {
                        return Err(shared.into());
                    }
                } else if let Some(failure) = error.downcast_ref::<RefreshFailure>() {
                    refresh_state.record_failure(refresh_identity, failure, Instant::now(), true);
                    cancellation_guard.disarm();
                    if refresh_failure_requires_health_action(failure) {
                        self.apply_refresh_health_action(id, failure, None, deadlines.total)
                            .await?;
                        return Err(failure.clone().into_shared_failure_wave().into());
                    }
                }
                if !send_started.load(Ordering::Acquire) {
                    cancellation_guard.disarm();
                }
                return Err(error);
            }
        };
        Self::ensure_refresh_state_generation(&refresh_state, refresh_reset_generation, true)?;
        new_credentials.proxy_url = refresh_source.proxy_url.clone();
        new_credentials.proxy_username = refresh_source.proxy_username.clone();
        new_credentials.proxy_password = refresh_source.proxy_password.clone();
        new_credentials.proxy_resource_id = refresh_source.proxy_resource_id;
        if is_token_expired(&new_credentials)
            || new_credentials.access_token.as_deref() == Some(expected_access_token)
        {
            let failure = RefreshFailure::new(
                RefreshFailureStage::ResponseValidate,
                RefreshFailureKind::MissingToken,
                Some(200),
                None,
                true,
            );
            if let Some(lease) = redis_refresh_lease.as_ref() {
                let shared = self
                    .complete_or_cancel_distributed_refresh_failure_until(
                        lease,
                        &failure,
                        false,
                        deadlines.total,
                    )
                    .await?;
                if let Some(guard) = redis_lease_drop_guard.as_mut() {
                    guard.disarm();
                }
                return Err(shared.into());
            }
            refresh_state.record_failure(refresh_identity, &failure, Instant::now(), true);
            cancellation_guard.disarm();
            return Err(failure.into());
        }
        new_credentials = self
            .persist_refreshed_credential_fields(
                id,
                &refresh_source,
                new_credentials,
                true,
                Some(expected_access_token),
                deadlines.work,
                deadlines.total,
            )
            .await
            .map_err(|_| {
                anyhow::Error::new(RefreshFailure::new(
                    RefreshFailureStage::Persistence,
                    RefreshFailureKind::Persistence,
                    None,
                    None,
                    true,
                ))
            })?;
        persisted_storage_revision.store(new_credentials.storage_revision, Ordering::Release);
        if new_credentials.access_token.as_deref() == Some(expected_access_token) {
            persisted_storage_revision.store(0, Ordering::Release);
            let failure = RefreshFailure::new(
                RefreshFailureStage::Persistence,
                RefreshFailureKind::Persistence,
                None,
                None,
                true,
            );
            if let Some(lease) = redis_refresh_lease.as_ref() {
                let shared = self
                    .complete_or_cancel_distributed_refresh_failure_until(
                        lease,
                        &failure,
                        false,
                        deadlines.total,
                    )
                    .await?;
                if let Some(guard) = redis_lease_drop_guard.as_mut() {
                    guard.disarm();
                }
                return Err(shared.into());
            }
            refresh_state.record_failure(refresh_identity, &failure, Instant::now(), true);
            cancellation_guard.disarm();
            return Err(failure.into());
        }
        Self::ensure_refresh_state_generation(&refresh_state, refresh_reset_generation, true)?;
        if let Some(lease) = redis_refresh_lease.as_ref() {
            self.complete_or_cancel_distributed_refresh_success_until(
                lease,
                new_credentials.storage_revision,
                deadlines.total,
            )
            .await?;
            if let Some(guard) = redis_lease_drop_guard.as_mut() {
                guard.disarm();
            }
        }
        {
            let mut entries = self.entries.lock();
            let entry = entries
                .iter_mut()
                .find(|entry| entry.id == id)
                .ok_or_else(|| anyhow::anyhow!("凭据不存在: {}", id))?;
            Self::merge_refresh_fields(&mut entry.credentials, &new_credentials);
        }
        if let Some(redis) = &self.redis_store {
            let payload = token_refreshed_event_payload(&self.scheduler_instance_id, id);
            let _ = tokio::time::timeout_at(
                deadlines.total,
                redis.publish_credentials_changed(payload),
            )
            .await;
        }
        cancellation_guard.disarm();
        refresh_state.clear_failure();
        Ok(AutomaticTokenRecoveryOutcome::Refreshed)
    }

    async fn force_refresh_token_for_with_budgets(
        &self,
        id: u64,
        budgets: TokenRefreshBudgets,
    ) -> anyhow::Result<()> {
        let request_kiro_version = self.runtime_config().effective_kiro_version();
        let initial_credentials = {
            let entries = self.entries.lock();
            entries
                .iter()
                .find(|entry| entry.id == id)
                .map(|entry| entry.credentials.clone())
                .ok_or_else(|| anyhow::anyhow!("凭据不存在: {}", id))?
        };
        let deadlines = budgets.deadlines()?;
        let refresh_state = self.refresh_state_for_credential(id);
        let credentials_for_proxy = self
            .resolve_proxy_for_credential(initial_credentials.clone())
            .map_err(|_| {
                anyhow::Error::new(RefreshFailure::new(
                    RefreshFailureStage::Validation,
                    RefreshFailureKind::InvalidConfiguration,
                    None,
                    None,
                    false,
                ))
            })?;
        let effective_proxy = credentials_for_proxy.effective_proxy(self.proxy.as_ref());
        let refresh_identity = {
            let mut config = self.runtime_config();
            config.pin_kiro_version_for_request(request_kiro_version.clone());
            RefreshAttemptIdentity::from_refresh_request(
                &credentials_for_proxy,
                &config,
                effective_proxy.as_ref(),
            )
        };

        let mut local_guard = None;
        let mut redis_refresh_lease = None;
        let mut redis_lease_drop_guard = None;
        if self.redis_store.is_some() {
            let mut force_begin = true;
            loop {
                let begin = self
                    .begin_distributed_refresh_once_until(
                        id,
                        refresh_identity,
                        false,
                        None,
                        force_begin,
                        deadlines.coordination,
                    )
                    .await?;
                match begin {
                    RedisRefreshBegin::Leader(lease) => {
                        if local_guard.is_none() {
                            match refresh_state.gate.try_lock() {
                                Ok(guard) => local_guard = Some(guard),
                                Err(_) => {
                                    self.cancel_distributed_refresh_until(
                                        &lease,
                                        false,
                                        deadlines.coordination,
                                    )
                                    .await?;
                                    local_guard = Some(
                                        acquire_refresh_lock_until(
                                            &refresh_state.gate,
                                            deadlines.coordination,
                                            id,
                                        )
                                        .await?,
                                    );
                                    force_begin = false;
                                    continue;
                                }
                            }
                        }
                        redis_lease_drop_guard = self.redis_store.as_ref().map(|redis| {
                            RedisRefreshLeaseDropGuard::new(
                                redis.clone(),
                                self.postgres_store.clone(),
                                lease.clone(),
                                Arc::new(AtomicBool::new(false)),
                                Arc::new(AtomicU64::new(0)),
                                initial_credentials.access_token.clone(),
                            )
                        });
                        redis_refresh_lease = Some(lease);
                        break;
                    }
                    RedisRefreshBegin::Wait { poll_after, .. } => {
                        drop(local_guard.take());
                        force_begin = false;
                        let wake_at =
                            (tokio::time::Instant::now() + poll_after).min(deadlines.coordination);
                        tokio::time::sleep_until(wake_at).await;
                    }
                    RedisRefreshBegin::Replay {
                        outcome,
                        health_claim,
                    } => {
                        drop(local_guard.take());
                        let failure = refresh_failure_from_redis(&outcome);
                        if let Some(claim) = health_claim.as_ref() {
                            self.apply_refresh_health_action(
                                id,
                                &failure,
                                Some(claim),
                                deadlines.coordination,
                            )
                            .await?;
                        }
                        return Err(failure.into_shared_failure_wave().into());
                    }
                    RedisRefreshBegin::Succeeded {
                        generation,
                        storage_revision,
                    } => {
                        let latest = self
                            .reload_credential_for_refresh_until(id, deadlines.coordination)
                            .await?;
                        if storage_revision == 0 || latest.storage_revision < storage_revision {
                            return Err(RefreshFailure::new(
                                RefreshFailureStage::Coordination,
                                RefreshFailureKind::Coordination,
                                None,
                                None,
                                false,
                            )
                            .into());
                        }
                        {
                            let mut entries = self.entries.lock();
                            if let Some(entry) = entries.iter_mut().find(|entry| entry.id == id) {
                                Self::merge_refresh_fields(&mut entry.credentials, &latest);
                            }
                        }
                        drop(local_guard.take());
                        refresh_state.clear_failure();
                        tracing::info!(
                            credential_id = id,
                            refresh_generation = generation,
                            "凭据 #{} Token 已由并发刷新完成",
                            id
                        );
                        return Ok(());
                    }
                }
            }
        } else {
            local_guard = Some(
                acquire_refresh_lock_until(&refresh_state.gate, deadlines.coordination, id).await?,
            );
        }

        let send_started = Arc::new(AtomicBool::new(false));
        let persisted_storage_revision = Arc::new(AtomicU64::new(0));
        if let Some(guard) = redis_lease_drop_guard.as_mut() {
            guard.send_started = send_started.clone();
            guard.persisted_storage_revision = persisted_storage_revision.clone();
        }

        let refresh_and_publish_result = async {
            let credentials = {
                let entries = self.entries.lock();
                entries
                    .iter()
                    .find(|entry| entry.id == id)
                    .map(|entry| entry.credentials.clone())
                    .ok_or_else(|| anyhow::anyhow!("凭据不存在: {}", id))?
            };
            let mut new_creds = {
                let credentials_for_proxy = self
                    .resolve_proxy_for_credential(credentials.clone())
                    .map_err(|_| {
                        anyhow::Error::new(RefreshFailure::new(
                            RefreshFailureStage::Validation,
                            RefreshFailureKind::InvalidConfiguration,
                            None,
                            None,
                            false,
                        ))
                    })?;
                let effective_proxy = credentials_for_proxy.effective_proxy(self.proxy.as_ref());
                let mut config = self.runtime_config();
                config.pin_kiro_version_for_request(request_kiro_version.clone());
                let admission = RefreshSendAdmission::new_with_send_started_marker(
                    None,
                    self.auxiliary_concurrency_controller(),
                    self.auxiliary_runtime.token_refresh_admission_controller(),
                    send_started.clone(),
                );
                let client = self
                    .refresh_http_client(config.tls_backend, effective_proxy.as_ref())
                    .await
                    .map_err(|_| {
                        anyhow::Error::new(RefreshFailure::new(
                            RefreshFailureStage::Internal,
                            RefreshFailureKind::Internal,
                            None,
                            None,
                            false,
                        ))
                    })?;
                refresh_token_until(
                    &credentials_for_proxy,
                    &config,
                    client,
                    Some(admission),
                    deadlines.work,
                    "强制刷新 Token 上游阶段",
                )
                .await?
            };
            new_creds.proxy_url = credentials.proxy_url.clone();
            new_creds.proxy_username = credentials.proxy_username.clone();
            new_creds.proxy_password = credentials.proxy_password.clone();
            new_creds.proxy_resource_id = credentials.proxy_resource_id;
            new_creds = self
                .persist_refreshed_credential_fields(
                    id,
                    &credentials,
                    new_creds,
                    false,
                    None,
                    deadlines.work,
                    deadlines.total,
                )
                .await
                .map_err(|_| {
                    anyhow::Error::new(RefreshFailure::new(
                        RefreshFailureStage::Persistence,
                        RefreshFailureKind::Persistence,
                        None,
                        None,
                        true,
                    ))
                })?;
            persisted_storage_revision.store(new_creds.storage_revision, Ordering::Release);
            let expected_generation = {
                let mut entries = self.entries.lock();
                let entry = entries
                    .iter_mut()
                    .find(|entry| entry.id == id)
                    .ok_or_else(|| anyhow::anyhow!("凭据不存在: {}", id))?;
                Self::merge_refresh_fields(&mut entry.credentials, &new_creds);
                entry.refresh_failure_count = 0;
                entry.runtime_generation
            };
            self.persist_runtime_patch_best_effort_until(
                id,
                CredentialRuntimeStatePatch {
                    refresh_failure_count: Some(0),
                    expected_generation: Some(expected_generation),
                    ..Default::default()
                },
                deadlines.total,
            )
            .await;
            if let Some(store) = &self.postgres_store {
                let store = store.clone();
                spawn_best_effort_storage_task("记录强制刷新凭据事件到 PgSQL", async move {
                    store
                        .record_credential_event(
                            Some(id),
                            "credentials_changed",
                            Some("credential_force_refreshed"),
                            serde_json::json!({ "reason": "credential_force_refreshed" }),
                        )
                        .await
                });
            }
            if let Some(redis) = &self.redis_store {
                let payload = serde_json::json!({
                    "kind": "credentials_changed",
                    "reason": "credential_force_refreshed",
                    "changedAt": Utc::now().to_rfc3339(),
                })
                .to_string();
                match tokio::time::timeout_at(
                    deadlines.total,
                    redis.publish_credentials_changed(payload),
                )
                .await
                {
                    Ok(Ok(())) => {}
                    Ok(Err(err)) => tracing::warn!(
                        credential_id = id,
                        "发布强制刷新凭据通知失败，其他实例将通过定时同步恢复: {}",
                        err
                    ),
                    Err(_) => tracing::warn!(
                        credential_id = id,
                        "发布强制刷新凭据通知超过总期限，其他实例将通过定时同步恢复"
                    ),
                }
            }
            Ok::<(), anyhow::Error>(())
        }
        .await;

        let result = match (redis_refresh_lease.as_ref(), refresh_and_publish_result) {
            (Some(lease), Ok(())) => {
                self.complete_or_cancel_distributed_refresh_success_until(
                    lease,
                    persisted_storage_revision.load(Ordering::Acquire),
                    deadlines.total,
                )
                .await?;
                if let Some(guard) = redis_lease_drop_guard.as_mut() {
                    guard.disarm();
                }
                Ok(())
            }
            (Some(lease), Err(error)) => {
                let synthetic_failure = RefreshFailure::new(
                    RefreshFailureStage::Coordination,
                    RefreshFailureKind::Coordination,
                    None,
                    None,
                    false,
                );
                let failure = error
                    .downcast_ref::<RefreshFailure>()
                    .unwrap_or(&synthetic_failure);
                let shared = if self.postgres_store.is_some() {
                    self.complete_or_cancel_distributed_refresh_failure_until(
                        lease,
                        failure,
                        false,
                        deadlines.total,
                    )
                    .await?
                } else {
                    self.cancel_distributed_refresh_until(
                        lease,
                        failure.send_committed,
                        deadlines.total,
                    )
                    .await?;
                    failure.clone()
                };
                if let Some(guard) = redis_lease_drop_guard.as_mut() {
                    guard.disarm();
                }
                if error.downcast_ref::<RefreshFailure>().is_some() {
                    Err(shared.into())
                } else {
                    Err(error)
                }
            }
            (None, result) => result,
        };
        drop(local_guard.take());
        result?;
        refresh_state.clear_failure();
        tracing::info!("凭据 #{} Token 已强制刷新", id);
        Ok(())
    }
    /// 获取负载均衡模式（Admin API）
    pub fn get_load_balancing_mode(&self) -> String {
        self.load_balancing_mode.lock().as_str().to_string()
    }

    /// 设置负载均衡模式（Admin API）
    pub fn set_load_balancing_mode(&self, mode: String) -> anyhow::Result<()> {
        let parsed = mode
            .parse::<LoadBalancingMode>()
            .map_err(anyhow::Error::msg)?;

        let _write = self.runtime_config_write.lock();
        let previous_mode = *self.load_balancing_mode.lock();
        if previous_mode == parsed {
            return Ok(());
        }

        let config_mode = mode.clone();
        if let Err(error) = self.try_update_runtime_config_locked(|config| {
            config.load_balancing_mode = config_mode;
            Ok(())
        }) {
            drop(_write);
            self.reload_after_runtime_config_conflict(&error);
            return Err(error);
        }

        tracing::info!("负载均衡模式已设置为: {}", mode);
        Ok(())
    }
}

impl Drop for MultiTokenManager {
    fn drop(&mut self) {
        if !self.refresh_stats_dirty_from_pending() {
            tracing::warn!("MultiTokenManager 释放时仍有未刷盘统计；应先关闭 stats flush worker");
        }
    }
}

#[cfg(test)]
#[path = "manager_tests.rs"]
mod tests;

/// Per-manager, one-shot test synchronization after a real selection and content
/// gate. No table locks, sleeps, or production behavior are involved.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct TestSelectedDispatchBarrier {
    pub(crate) entered: tokio::sync::Notify,
    pub(crate) resume: tokio::sync::Notify,
}
