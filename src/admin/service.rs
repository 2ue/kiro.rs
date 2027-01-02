//! Admin API 业务逻辑服务

#[path = "model_diagnostics.rs"]
mod model_diagnostics;

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration as StdDuration, Instant};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use futures::{StreamExt, stream};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::error::AdminServiceError;
use super::types::{
    AccessKeysResponse, AddCredentialRequest, AddCredentialResponse,
    AuxiliaryUpstreamRuntimeResponse, BalanceResponse, BatchCreateKiroApiKeyItem,
    BatchCreateKiroApiKeysRequest, BatchCreateKiroApiKeysResponse, BatchCredentialImportDefaults,
    BatchCredentialImportDuplicateMode, BatchCredentialImportItem, BatchCredentialImportRequest,
    BatchCredentialImportResponse, BatchDeleteCredentialsRequest, BatchProxyResourceImportItem,
    BatchProxyResourceImportRequest, BatchProxyResourceImportResponse, BatchUpdateCredentialItem,
    BatchUpdateCredentialsRequest, BatchUpdateCredentialsResponse, BulkCredentialActionError,
    BulkCredentialActionResponse, ClearInFlightRequest, CreateKiroApiKeyItem,
    CreateKiroApiKeyRequest, CreateProxyResourceRequest, CreateRequestApiKeyRequest,
    CredentialAccountInfo, CredentialAccountInfoItem, CredentialAccountInfoListResponse,
    CredentialCooldown, CredentialCreditSummaryResponse, CredentialDiagnosticsResponse,
    CredentialInfoRefreshItem, CredentialInfoRefreshResponse, CredentialListItem,
    CredentialListResponse, CredentialRuntimeItem, CredentialRuntimeResponse, CredentialStatusItem,
    CredentialSummaryResponse, CredentialUsageSummaryItem, CredentialUsageSummaryResponse,
    CredentialsPageResponse, CredentialsStatusResponse, DeleteKiroApiKeyRequest,
    DiscoverExternalPoolSupportedModelsRequest, ExternalPoolTestRequest, ListKiroApiKeysRequest,
    LoadBalancingModeResponse, ManualModelResponse, ProfileArnSyncItem, ProfileArnSyncMode,
    ProfileArnSyncResponse, ProxyResourceBatchTestItem, ProxyResourceBatchTestResponse,
    ProxyResourceImportEntry, ProxyResourceResponse, ProxyResourceTestRequest,
    ProxyResourceTestResponse, ProxyResourcesResponse, RefreshCredentialInfoRequest,
    RequestApiKeyItem, RequestKeyUsageLimitItem, RequestKeyUsageLimitsResponse,
    RuntimeConfigResponse, ScoreProfileApplyResponse, ScoreProfileBackup, ScoreProfileResponse,
    ScoreProfileRestoreResponse, ScoreProfileRow, SetCredentialConcurrencyRequest,
    SetCredentialOverageRequest, SetCredentialProxyRequest,
    SetCredentialRateLimitAutoDisableRequest, SetCredentialRegionsRequest,
    SetCredentialRoutePolicyRequest, SetCredentialRpmRequest, SetCredentialVmEnabledResponse,
    SetLoadBalancingModeRequest, SetSubscriptionModelListRequest, SetSupportedModelsRequest,
    SetWarmupRequest, SubscriptionModelListItem, SubscriptionModelListsResponse,
    SupportedModelsResponse, SyncProfileArnRequest, SyncSubscriptionModelListRequest,
    TestCredentialRequest, TestCredentialResponse, TokenRefreshAdmissionRuntimeResponse,
    UpdateAdminApiKeyRequest, UpdateCredentialAuthRequest, UpdateProxyResourceRequest,
    UpdateRequestApiKeyRequest, UpdateRuntimeConfigRequest, UpsertManualModelPriceRequest,
    UpsertManualModelRequest, UsageCleanupJobStatus, UsageCleanupMode, UsageCleanupPreviewResponse,
    UsageCleanupRequest, UsageCleanupResumeRequest, UsageCleanupStatusResponse,
    UsageDashboardAccountItem, UsageDashboardAccountsResponse,
};
use crate::anthropic::request_key_limits::{
    KeyLimitPeriod, limited_periods, spawn_seed_from_history, validate_key_limits,
};
use crate::anthropic::{
    inference_attempt_budget::{
        MAX_AUXILIARY_UPSTREAM_MAX_CONCURRENT_REQUESTS, MAX_INFERENCE_UPSTREAM_MAX_ATTEMPTS,
        MIN_AUXILIARY_UPSTREAM_MAX_CONCURRENT_REQUESTS, MIN_INFERENCE_UPSTREAM_MAX_ATTEMPTS,
    },
    model_capabilities::{
        MANUAL_SOURCE, ModelCapabilitiesCatalog, ModelCapabilitiesStatus, ModelCapabilityItem,
        ModelResolutionSource, normalize_model_id, normalize_supported_input_types,
    },
    pricing::{PricingCatalog, PricingStatus},
    prompt_cache::PromptCacheTracker,
    prompt_cache_creation_control::PromptCacheCreationController,
    request_admission::RequestAdmissionController,
    usage::{
        UsageDashboardCredentialAggregate, UsageDashboardResponse, UsageExternalPoolRiskCostConfig,
        UsageExternalPoolRiskQuery, UsageExternalPoolRiskResponse, UsageOverviewExternalResponse,
        UsageOverviewLocalResponse, UsageOverviewRankingsResponse, UsageOverviewResponse,
        UsageOverviewSeriesResponse, UsageOverviewSpec, UsageOverviewSummaryResponse, UsageRecord,
        UsageRecordQuery, UsageRecorder, UsageRecorderStats, UsageRecordsPageResult,
        UsageRecordsResult, UsageSummary, resolve_usage_overview_spec,
    },
};
use crate::common::auth::{RequestApiKeyStore, request_api_key_id as stable_request_api_key_id};
use crate::external_pool::{
    CreateExternalPoolRequest, ExternalPool, ExternalPoolAuthType, ExternalPoolManager,
    ExternalPoolTestResponse, ExternalPoolsStatusResponse, SetExternalPoolEnabledRequest,
    UpdateExternalPoolRequest, external_pool_messages_url, external_pool_models_url,
};
use crate::http_client::{
    ProxyConfig, build_client, response_bytes_with_limit_and_body_timeout,
    response_text_with_limit_and_body_timeout, send_with_response_header_timeout,
};
use crate::kiro::model::available_models::KiroAvailableModelCatalog;
use crate::kiro::model::credentials::{KiroCredentials, profile_arn_region};
use crate::kiro::model::events::Event;
use crate::kiro::model::requests::{
    ConversationState, CurrentMessage, KiroRequest, UserInputMessage,
};
use crate::kiro::model::usage_limits::UsageLimitsResponse;
use crate::kiro::parser::decoder::EventStreamDecoder;
use crate::kiro::provider::KiroProvider;
use crate::kiro::token_manager::{
    CredentialAuthUpdate, CredentialBaseSnapshot, CredentialEntrySnapshot,
    CredentialProfileSnapshot, KeepThenDeleteError, MultiTokenManager, RefreshFailure,
    RefreshFailureKind, RefreshFailureStage, RuntimeConfigConflict,
};
use crate::model::config::{
    Config, ExternalPoolsConfig, MAX_LOCAL_BERSERK_ROUND_DELAY_MS, MAX_LOCAL_BERSERK_ROUNDS,
    MAX_LOCAL_RETRY_HANDOFF_AFTER_FAILURES, MAX_TOKEN_REFRESH_BACKGROUND_INTERVAL_SECS,
    MAX_TOKEN_REFRESH_BACKGROUND_LEAD_SECS, MAX_TOKEN_REFRESH_BURST, MAX_TOKEN_REFRESH_MAX_RPM,
    MIN_LOCAL_RETRY_HANDOFF_AFTER_FAILURES, MIN_TOKEN_REFRESH_BACKGROUND_INTERVAL_SECS,
    MIN_TOKEN_REFRESH_BACKGROUND_LEAD_SECS, MIN_TOKEN_REFRESH_BURST, MIN_TOKEN_REFRESH_MAX_RPM,
    RequestAdmissionConfig, RequestApiKeyPolicy, normalize_defined_cache_routes,
};
use crate::model::model_support::normalize_supported_models;
use crate::storage::account_events::{AccountEvent, AccountEventKind, AccountSource};
use crate::storage::postgres::{
    AccountEventSummaryResponse, AdminAuditLogFilter, AdminAuditLogPage, CreateProxyResourceRow,
    CredentialAccountInfoRow, NewUsageCleanupJob, PostgresStore, PostgresUsageStore,
    ProxyResourceRow, UpdateProxyResourceRow, UsageCleanupJobProgress, UsageCleanupJobRow,
};
use crate::storage::redis_cache::{RedisPatternDeleteStats, RedisStore};

async fn run_kiro_api_key_batch<F, Fut>(
    ids: Vec<u64>,
    prefix: &str,
    accounts: &HashMap<u64, (Option<String>, bool)>,
    mut create: F,
) -> BatchCreateKiroApiKeysResponse
where
    F: FnMut(u64, String) -> Fut,
    Fut: std::future::Future<Output = Result<CreateKiroApiKeyItem, AdminServiceError>>,
{
    let total = ids.len();
    let mut items = Vec::with_capacity(total);
    let mut keys = Vec::new();
    for id in ids {
        let (email, is_api_key) = match accounts.get(&id) {
            Some(account) => account.clone(),
            None => {
                items.push(BatchCreateKiroApiKeyItem {
                    credential_id: id,
                    email: None,
                    ok: false,
                    skipped: false,
                    result: None,
                    error: Some(AdminServiceError::NotFound { id }.to_string()),
                });
                continue;
            }
        };
        if is_api_key {
            items.push(BatchCreateKiroApiKeyItem {
                credential_id: id,
                email,
                ok: true,
                skipped: true,
                result: None,
                error: Some("账号本身已经是 Kiro API Key，已跳过".to_string()),
            });
            continue;
        }
        match create(id, format!("{prefix}-{id}")).await {
            Ok(result) => {
                keys.push(result.clone());
                items.push(BatchCreateKiroApiKeyItem {
                    credential_id: id,
                    email,
                    ok: true,
                    skipped: false,
                    result: Some(result),
                    error: None,
                });
            }
            Err(error) => items.push(BatchCreateKiroApiKeyItem {
                credential_id: id,
                email,
                ok: false,
                skipped: false,
                result: None,
                error: Some(error.to_string()),
            }),
        }
    }
    BatchCreateKiroApiKeysResponse {
        total,
        success: keys.len(),
        skipped: items.iter().filter(|item| item.skipped).count(),
        failed: items.iter().filter(|item| !item.ok).count(),
        items,
        keys,
    }
}

/// 账号信息缓存过期时间（秒），5 分钟
const BALANCE_CACHE_TTL_SECS: i64 = 300;
const DEFAULT_CREDENTIALS_PAGE_LIMIT: usize = 12;
const MAX_CREDENTIALS_PAGE_LIMIT: usize = 500;
/// 账号列表每页上限，与前端分页选项的最大值一致。
const MAX_CREDENTIALS_LIST_PAGE_LIMIT: usize = 1000;
const MIN_CREDENTIAL_INFO_REFRESH_CONCURRENCY: u32 = 1;
const MAX_CREDENTIAL_INFO_REFRESH_CONCURRENCY: u32 = 16;
const MAX_LOCAL_RATE_LIMIT_RETRIES: u32 = 20;
const CREDENTIAL_INFO_REFRESH_TOTAL_BUDGET: StdDuration = StdDuration::from_secs(120);
const MIN_LOCAL_RATE_LIMIT_RETRY_DELAY: StdDuration = StdDuration::from_millis(50);
const MAX_LOCAL_RATE_LIMIT_RETRY_DELAY: StdDuration = StdDuration::from_secs(5);
const DEFAULT_VALIDATION_TEST_PROMPT: &str = "hi";
const MAX_MANUAL_MODEL_ID_LEN: usize = 160;
const USAGE_CLEANUP_DEFAULT_MAX_BATCHES: usize = 10_000;
const MAX_PROXY_RESOURCE_IMPORT_ITEMS: usize = 5_000;
const MAX_RUNTIME_CONFIG_AUDIT_CHANGES: usize = 200;
const MAX_RUNTIME_CONFIG_AUDIT_STRING_CHARS: usize = 160;
const MAX_RUNTIME_CONFIG_AUDIT_ARRAY_ITEMS: usize = 20;

const USAGE_CLEANUP_MAX_BATCHES: usize = 10_000;
const USAGE_CLEANUP_DEFAULT_OLDER_THAN_DAYS: u32 = 0;
const USAGE_CLEANUP_DEFAULT_BATCH_SIZE: usize = 10_000;
const USAGE_CLEANUP_MAX_BATCH_SIZE: usize = 10_000;
const USAGE_CLEANUP_MAX_ROWS: u64 = 50_000_000;
const USAGE_CLEANUP_LEASE_SECS: u64 = 30;
const USAGE_CLEANUP_HEARTBEAT_ATTEMPT_TIMEOUT_MS: u64 = 2_000;
const USAGE_CLEANUP_HEARTBEAT_MAX_ATTEMPTS: usize = 3;
const USAGE_CLEANUP_HEARTBEAT_RETRY_MS: u64 = 100;
const USAGE_CLEANUP_RECOVERY_POLL_MIN_SECS: u64 = 1;
const USAGE_CLEANUP_RECOVERY_POLL_MAX_SECS: u64 = 15;
const USAGE_CLEANUP_LOCK_CONTENTION_MAX_RETRIES: usize = 5;
const USAGE_CLEANUP_LOCK_CONTENTION_RETRY_MS: u64 = 25;
const USAGE_CLEANUP_LOCK_CONTENTION_MAX_RETRY_MS: u64 = 400;
const ADMIN_USAGE_CACHE_TTL_SECS: usize = 2;
const ADMIN_EXTERNAL_POOL_STATUS_CACHE_TTL_SECS: usize = 2;
const ADMIN_CACHE_DEFAULT_LOCAL_TTL_SECS: usize = 2;
const ADMIN_CACHE_REDIS_READ_TIMEOUT: StdDuration = StdDuration::from_millis(250);
const ADMIN_CACHE_LOCAL_STALE_TTL_SECS: u64 = 30;
const DEFAULT_PROXY_TEST_URL: &str = "https://api.ipify.org?format=json";
const PROXY_TEST_TIMEOUT_SECS: u64 = 12;
const PROXY_TEST_PREVIEW_CHARS: usize = 300;
const ADMIN_EXTERNAL_POOL_TEST_RESPONSE_MAX_BYTES: usize = 64 * 1024;
const ADMIN_MODEL_TEST_RESPONSE_MAX_BYTES: usize = 4 * 1024 * 1024;

fn map_runtime_config_error(error: anyhow::Error) -> AdminServiceError {
    match error.downcast::<AdminServiceError>() {
        Ok(error) => error,
        Err(error) => match error.downcast::<RuntimeConfigConflict>() {
            Ok(_) => AdminServiceError::Conflict(
                "运行配置已在其他实例更新，请加载最新配置后再保存".into(),
            ),
            Err(error) => AdminServiceError::InternalError(error.to_string()),
        },
    }
}

/// 积分单价只用于总览换算。0 视为未配置；负数、非有限值或明显离谱的值拒绝写入。
fn normalize_kiro_credit_unit_price_usd(
    value: Option<f64>,
) -> Result<Option<f64>, AdminServiceError> {
    match value {
        None => Ok(None),
        Some(0.0) => Ok(None),
        Some(price) if price.is_finite() && price > 0.0 && price <= 100.0 => Ok(Some(price)),
        Some(_) => Err(AdminServiceError::InvalidCredential(
            "kiroCreditUnitPriceUsd 必须是 0 到 100 之间的美元数值".to_string(),
        )),
    }
}

fn effective_credential_info_refresh_concurrency(config: &Config) -> usize {
    config.credential_info_refresh_concurrency.clamp(
        MIN_CREDENTIAL_INFO_REFRESH_CONCURRENCY,
        MAX_CREDENTIAL_INFO_REFRESH_CONCURRENCY,
    ) as usize
}

fn local_rate_limit_retry_after(error: &anyhow::Error) -> Option<StdDuration> {
    error
        .chain()
        .find_map(|cause| cause.downcast_ref::<RefreshFailure>())
        .filter(|failure| {
            failure.stage == RefreshFailureStage::Coordination
                && failure.kind == RefreshFailureKind::RateLimited
        })
        .and_then(|failure| failure.retry_after)
}

fn local_rate_limit_retry_delay(retry_after: StdDuration) -> StdDuration {
    retry_after.clamp(
        MIN_LOCAL_RATE_LIMIT_RETRY_DELAY,
        MAX_LOCAL_RATE_LIMIT_RETRY_DELAY,
    )
}

async fn retry_local_rate_limited<T, F, Fut>(
    deadline: tokio::time::Instant,
    mut refresh: F,
) -> (Result<T, AdminServiceError>, u32)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T, AdminServiceError>>,
{
    let mut retries = 0;
    loop {
        match refresh().await {
            Err(error @ AdminServiceError::LocalRateLimited { retry_after, .. })
                if retries < MAX_LOCAL_RATE_LIMIT_RETRIES =>
            {
                let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
                if remaining.is_zero() {
                    return (Err(error), retries);
                }

                let delay = local_rate_limit_retry_delay(retry_after);
                if delay >= remaining {
                    tokio::time::sleep(remaining).await;
                    return (Err(error), retries);
                }

                tokio::time::sleep(delay).await;
                retries += 1;
            }
            result => return (result, retries),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct CredentialListQuery {
    pub q: Option<String>,
    pub credential_id: Option<u64>,
    pub account: Option<String>,
    pub region: Option<String>,
    pub model: Option<String>,
    pub endpoint: Option<String>,
    pub priority: Option<u32>,
    pub rpm: Option<u32>,
    pub concurrency: Option<u32>,
    pub status: Option<String>,
    pub disabled_reason: Option<String>,
    pub enabled: Option<bool>,
    pub runtime_status: Option<String>,
    pub auth_method: Option<String>,
    pub subscription: Option<String>,
    pub proxy_resource_id: Option<u64>,
    pub sort_by: Option<String>,
    pub sort_order: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CredentialSortBy {
    Default,
    Id,
    CreatedAt,
    UpdatedAt,
    Priority,
    LastUsedAt,
    SuccessCount,
    FailureCount,
    RefreshFailureCount,
    EstimatedCost,
    UsagePercentage,
    RemainingQuota,
    InFlightRequests,
    SchedulerScore,
}

impl CredentialSortBy {
    fn parse(value: Option<&str>) -> Self {
        match value
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "id" => Self::Id,
            "created_at" | "created-at" | "createdat" => Self::CreatedAt,
            "updated_at" | "updated-at" | "updatedat" => Self::UpdatedAt,
            "priority" => Self::Priority,
            "last_used_at" | "last-used-at" | "lastusedat" => Self::LastUsedAt,
            "success_count" | "success-count" | "successcount" => Self::SuccessCount,
            "failure_count" | "failure-count" | "failurecount" => Self::FailureCount,
            "refresh_failure_count" | "refresh-failure-count" | "refreshfailurecount" => {
                Self::RefreshFailureCount
            }
            "estimated_cost" | "estimated-cost" | "estimatedcost" | "cost" => Self::EstimatedCost,
            "usage_percentage" | "usage-percentage" | "usagepercentage" | "usage" => {
                Self::UsagePercentage
            }
            "remaining_quota" | "remaining-quota" | "remainingquota" | "remaining" => {
                Self::RemainingQuota
            }
            "in_flight_requests" | "in-flight-requests" | "inflightrequests" | "in_flight" => {
                Self::InFlightRequests
            }
            "scheduler_score" | "scheduler-score" | "schedulerscore" => Self::SchedulerScore,
            _ => Self::Default,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CredentialSortOrder {
    Asc,
    Desc,
}

impl CredentialSortOrder {
    fn parse(value: Option<&str>, sort_by: CredentialSortBy) -> Self {
        match value
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "asc" | "ascending" => Self::Asc,
            "desc" | "descending" => Self::Desc,
            _ => default_sort_order(sort_by),
        }
    }

    fn apply(self, ordering: std::cmp::Ordering) -> std::cmp::Ordering {
        match self {
            Self::Asc => ordering,
            Self::Desc => ordering.reverse(),
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct CredentialStatusBuildOptions {
    include_account_info: bool,
    include_cost_summary: bool,
}

impl CredentialStatusBuildOptions {
    const LIGHT: Self = Self {
        include_account_info: false,
        include_cost_summary: false,
    };

    const WITH_ACCOUNT_INFO_AND_COST_SUMMARY: Self = Self {
        include_account_info: true,
        include_cost_summary: true,
    };
}

#[derive(Debug, Clone)]
struct CredentialLookupLabel {
    email: Option<String>,
    disabled: bool,
}

/// 缓存的账号信息条目（含时间戳）
#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedBalance {
    /// 缓存时间（Unix 秒）
    cached_at: f64,
    /// 缓存的账号信息数据
    data: BalanceResponse,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CredentialCreditTier {
    Free,
    Students,
    Pro,
    ProPlus,
    Power,
    ProMax,
}

#[derive(Debug, Clone, Copy)]
struct CredentialCreditSnapshot {
    limit: f64,
    remaining: f64,
    base: f64,
    bonus: f64,
}

/// 积分以上游 getUsageLimits 为准：`usage_limit` 已包含基础额度、激活的试用和奖励额度，
/// 同订阅的账号上限并不相同（59138 上 KIRO PRO 有 759～1317），不能按订阅写死。
/// 只有上游没给出上限时，才按订阅档位的名义额度估算。
fn credit_snapshot_for_subscription(
    subscription_title: Option<&str>,
    current_usage: f64,
    usage_limit: f64,
    active_bonus_limit: f64,
) -> CredentialCreditSnapshot {
    let limit = if usage_limit > 0.0 {
        usage_limit
    } else {
        credential_credit_tier(subscription_title)
            .map(credential_credit_base)
            .unwrap_or(0.0)
    };
    let bonus = active_bonus_limit.clamp(0.0, limit);
    CredentialCreditSnapshot {
        limit,
        remaining: (limit - current_usage).max(0.0),
        base: limit - bonus,
        bonus,
    }
}

fn credit_snapshot_from_persisted_fields(
    subscription_title: Option<&str>,
    current_usage: f64,
    usage_limit: f64,
    credit_limit: f64,
    credit_remaining: f64,
    credit_base: f64,
    credit_bonus: f64,
) -> CredentialCreditSnapshot {
    if usage_limit > 0.0 {
        // 快照存了上游真实上限，按它重算，旧版按档位写死的积分字段读出来也会被纠正。
        // 奖励额度沿用快照里记下的拆分，只用于展示。
        let bonus = if (credit_base + credit_bonus - usage_limit).abs() < 0.5 {
            credit_bonus
        } else {
            0.0
        };
        return credit_snapshot_for_subscription(
            subscription_title,
            current_usage,
            usage_limit,
            bonus,
        );
    }
    if credit_limit > 0.0 || credit_remaining > 0.0 || credit_base > 0.0 || credit_bonus > 0.0 {
        return CredentialCreditSnapshot {
            limit: credit_limit,
            remaining: credit_remaining,
            base: credit_base,
            bonus: credit_bonus,
        };
    }
    credit_snapshot_for_subscription(subscription_title, current_usage, 0.0, 0.0)
}

/// 订阅档位的名义额度，只在上游没有返回 `usage_limit` 时作为估算兜底。
fn credential_credit_base(tier: CredentialCreditTier) -> f64 {
    match tier {
        CredentialCreditTier::Free => 50.0,
        CredentialCreditTier::Students => 1_000.0,
        CredentialCreditTier::Pro => 1_000.0,
        CredentialCreditTier::ProPlus => 2_000.0,
        CredentialCreditTier::Power => 10_000.0,
        CredentialCreditTier::ProMax => 5_000.0,
    }
}

fn credential_credit_tier(subscription_title: Option<&str>) -> Option<CredentialCreditTier> {
    let title = subscription_title?.trim().to_ascii_lowercase();
    if title.is_empty() {
        return None;
    }
    let compact: String = title
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .collect();
    if title.contains("free") {
        return Some(CredentialCreditTier::Free);
    }
    if compact.contains("student") {
        return Some(CredentialCreditTier::Students);
    }
    if title.contains("power") {
        return Some(CredentialCreditTier::Power);
    }
    if compact.contains("promax") {
        return Some(CredentialCreditTier::ProMax);
    }
    if title.contains("pro+") || compact.contains("proplus") {
        return Some(CredentialCreditTier::ProPlus);
    }
    if compact.contains("pro") {
        return Some(CredentialCreditTier::Pro);
    }
    None
}

fn balance_cache_key(id: u64) -> String {
    format!("balance:{}", id)
}

fn admin_usage_summary_cache_key(high_cache_threshold: i32) -> String {
    format!("admin_cache:usage:summary:{}", high_cache_threshold)
}

fn admin_usage_dashboard_cache_key(timezone: Option<&str>, high_cache_threshold: i32) -> String {
    let timezone = timezone
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("default")
        .replace(':', "_");
    format!(
        "admin_cache:usage:dashboard:{}:{}",
        timezone, high_cache_threshold
    )
}

fn admin_usage_overview_cache_key(spec: &UsageOverviewSpec) -> String {
    let timezone = spec.timezone.trim().replace([':', '/', ' '], "_");
    let range_identity = match spec.range_key.as_deref() {
        Some(key) => format!("preset:{}", key),
        None => format!(
            "custom:{}:{}",
            spec.requested_from.to_rfc3339(),
            spec.requested_to.to_rfc3339()
        ),
    };
    format!(
        "admin_cache:usage:overview:{}:{}:{}:{}:{}:{}",
        timezone,
        range_identity,
        spec.from.to_rfc3339(),
        spec.to.to_rfc3339(),
        spec.granularity,
        spec.top_n
    )
}

fn admin_external_pool_status_cache_key() -> &'static str {
    "admin_cache:external_pools:status"
}

fn admin_external_pool_list_cache_key() -> &'static str {
    "admin_cache:external_pools:list"
}

fn mask_secret(value: &str) -> String {
    if value.is_empty() {
        return "未配置".to_string();
    }
    if value.len() <= 10 {
        let head = value.chars().take(2).collect::<String>();
        let tail = value
            .chars()
            .rev()
            .take(2)
            .collect::<String>()
            .chars()
            .rev()
            .collect::<String>();
        return format!("{}...{}", head, tail);
    }
    let head = value.chars().take(6).collect::<String>();
    let tail = value
        .chars()
        .rev()
        .take(4)
        .collect::<String>()
        .chars()
        .rev()
        .collect::<String>();
    format!("{}...{}", head, tail)
}

/// 正在导入的账号登记；析构时从 `credential_imports_in_flight` 移除。
struct CredentialImportClaim {
    key: Option<String>,
    in_flight: Arc<Mutex<HashSet<String>>>,
}

impl CredentialImportClaim {
    fn acquire(
        in_flight: &Arc<Mutex<HashSet<String>>>,
        secret: Option<&str>,
        label: &str,
    ) -> Result<Self, AdminServiceError> {
        let key = secret
            .filter(|value| !value.is_empty())
            .map(credential_secret_hash);
        if let Some(key) = &key
            && !in_flight.lock().insert(key.clone())
        {
            return Err(AdminServiceError::Conflict(format!(
                "凭据已存在（{} 重复，另一个导入正在处理同一账号）",
                label
            )));
        }
        Ok(Self {
            key,
            in_flight: in_flight.clone(),
        })
    }
}

impl Drop for CredentialImportClaim {
    fn drop(&mut self) {
        if let Some(key) = self.key.take() {
            self.in_flight.lock().remove(&key);
        }
    }
}

fn credential_secret_hash(value: &str) -> String {
    hex::encode(Sha256::digest(value.as_bytes()))
}

fn request_api_key_items(
    keys: &[String],
    policies: &[RequestApiKeyPolicy],
) -> Vec<RequestApiKeyItem> {
    let policy_by_key = policies
        .iter()
        .map(|policy| (policy.api_key.as_str(), policy))
        .collect::<HashMap<_, _>>();
    keys.iter()
        .enumerate()
        .map(|(index, key)| {
            let policy = policy_by_key.get(key.as_str()).copied();
            RequestApiKeyItem {
                id: crate::common::auth::request_api_key_id(key),
                api_key: key.clone(),
                masked_api_key: mask_secret(key),
                primary: index == 0,
                name: policy
                    .map(|policy| policy.name.clone())
                    .filter(|name| !name.is_empty())
                    .unwrap_or_else(|| format!("请求 Key {}", index + 1)),
                enabled: policy.map(|policy| policy.enabled).unwrap_or(true),
                trusted_internal_probe: policy
                    .map(|policy| policy.trusted_internal_probe)
                    .unwrap_or(false),
                request_admission: policy.and_then(|policy| policy.request_admission),
                usage_limits: policy
                    .map(|policy| policy.usage_limits.clone())
                    .unwrap_or_default(),
            }
        })
        .collect()
}

fn access_keys_response(
    request_api_keys: &[String],
    policies: &[RequestApiKeyPolicy],
    default_request_admission: RequestAdmissionConfig,
    admin_api_key: &str,
) -> AccessKeysResponse {
    let primary = request_api_keys.first().cloned().unwrap_or_default();
    AccessKeysResponse {
        request_api_key: primary.clone(),
        masked_request_api_key: mask_secret(&primary),
        request_api_keys: request_api_key_items(request_api_keys, policies),
        default_request_admission,
        admin_api_key: admin_api_key.to_string(),
        masked_admin_api_key: mask_secret(admin_api_key),
    }
}

fn deserialize_admin_cache_value<T: DeserializeOwned>(value: &Value) -> Option<T> {
    match serde_json::from_value(value.clone()) {
        Ok(value) => Some(value),
        Err(err) => {
            tracing::warn!("反序列化 Admin 本地缓存失败: {}", err);
            None
        }
    }
}

fn generate_request_api_key() -> String {
    let mut bytes = [0u8; 32];
    bytes[..16].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    bytes[16..].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    format!("sk-kiro-rs-{}", URL_SAFE_NO_PAD.encode(bytes))
}

fn remove_request_api_key_by_id(
    keys: &mut Vec<String>,
    key_id: &str,
) -> Result<String, AdminServiceError> {
    let index = keys
        .iter()
        .position(|key| crate::common::auth::request_api_key_id(key) == key_id)
        .ok_or_else(|| AdminServiceError::InvalidCredential("调用 API Key 不存在".to_string()))?;
    if keys.len() <= 1 {
        return Err(AdminServiceError::Conflict(
            "至少需要保留一个调用 API Key".to_string(),
        ));
    }
    Ok(keys.remove(index))
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct CredentialsBackupExport {
    format: &'static str,
    exported_at: String,
    credentials: Vec<KiroCredentials>,
}

/// Admin 服务
///
/// 封装所有 Admin API 的业务逻辑
pub struct AdminService {
    token_manager: Arc<MultiTokenManager>,
    postgres_store: Arc<PostgresStore>,
    /// Optional independent Redis for usage/statistics/Admin caches and cleanup only.
    observability_redis_store: Option<Arc<RedisStore>>,
    request_api_key_store: Arc<RequestApiKeyStore>,
    request_admission: Arc<RequestAdmissionController>,
    /// 已注册的端点名称集合（用于 add_credential 校验）
    known_endpoints: HashSet<String>,
    usage_recorder: Arc<UsageRecorder>,
    prompt_cache: Arc<PromptCacheTracker>,
    prompt_cache_creation_controller: Arc<PromptCacheCreationController>,
    pricing_catalog: Arc<PricingCatalog>,
    model_capabilities: Arc<ModelCapabilitiesCatalog>,
    kiro_provider: Arc<KiroProvider>,
    external_pool_manager: Arc<ExternalPoolManager>,
    /// vm 二期：槽位池（slots.enabled 时注入）。
    slot_pool: Option<Arc<crate::kiro::slots::SlotPool>>,
    /// refreshToken / kiroApiKey 哈希 → 正在导入。同一账号同时提交两次时，第二次直接返回“凭据已存在”，
    /// 不再刷新 token 或发现模型；不同账号的导入互不等待。
    credential_imports_in_flight: Arc<Mutex<HashSet<String>>>,
    usage_cleanup: Arc<Mutex<UsageCleanupRuntime>>,
    admin_cache_shadow: Arc<Mutex<HashMap<String, AdminCacheEntry>>>,
}

pub struct AdminServiceDependencies {
    pub token_manager: Arc<MultiTokenManager>,
    pub known_endpoints: Vec<String>,
    pub usage_recorder: Arc<UsageRecorder>,
    pub prompt_cache: Arc<PromptCacheTracker>,
    pub prompt_cache_creation_controller: Arc<PromptCacheCreationController>,
    pub pricing_catalog: Arc<PricingCatalog>,
    pub model_capabilities: Arc<ModelCapabilitiesCatalog>,
    pub kiro_provider: Arc<KiroProvider>,
    pub postgres_store: Arc<PostgresStore>,
    pub observability_redis_store: Option<Arc<RedisStore>>,
    pub request_api_key_store: Arc<RequestApiKeyStore>,
    pub request_admission: Arc<RequestAdmissionController>,
    pub external_pool_manager: Arc<ExternalPoolManager>,
    pub slot_pool: Option<Arc<crate::kiro::slots::SlotPool>>,
}

#[derive(Debug, Clone)]
struct UsageCleanupPlan {
    mode: UsageCleanupMode,
    include_summary: bool,
    cutoff: DateTime<Utc>,
    batch_size: usize,
    max_batches: usize,
    max_rows: Option<u64>,
    pause_ms_between_batches: u64,
}

#[derive(Debug)]
struct UsageCleanupRuntime {
    status: UsageCleanupStatusResponse,
    cancel: Option<Arc<AtomicBool>>,
}

#[derive(Debug, Clone)]
struct AdminCacheEntry {
    value: Value,
    fresh_until: Instant,
    stale_until: Instant,
}

impl Default for UsageCleanupRuntime {
    fn default() -> Self {
        Self {
            status: UsageCleanupStatusResponse {
                job_id: None,
                status: UsageCleanupJobStatus::Idle,
                phase: "idle".to_string(),
                mode: None,
                include_summary: false,
                cutoff_at: None,
                batch_size: 0,
                max_batches: 0,
                max_rows: None,
                pause_ms_between_batches: 0,
                matched_rows: None,
                remaining_rows: None,
                processed_rows: 0,
                last_batch_rows: 0,
                batches: 0,
                redis_deleted_keys: 0,
                redis_delete_commands: 0,
                redis_max_command_keys: 0,
                redis_scan_passes: 0,
                redis_used_del_fallback: false,
                redis_pass_limit_reached: false,
                cancel_requested: false,
                stop_reason: None,
                started_at: None,
                updated_at: None,
                finished_at: None,
                last_error: None,
            },
            cancel: None,
        }
    }
}

impl AdminService {
    /// Per target model of the forced mapping (or the given comma-separated models): whether the
    /// upstream catalog serves it, and how many enabled accounts may take it.
    /// Built-in knowledge entries and, for `text`, the facts a user message would get.
    pub fn forced_model_knowledge(&self, text: Option<&str>) -> serde_json::Value {
        let configured = self
            .token_manager
            .runtime_config()
            .forced_model_mapping
            .clone()
            .normalized()
            .knowledge;
        let preview = text.map(|text| {
            let (facts, block) =
                crate::anthropic::forced_model::preview_knowledge(text, &configured);
            serde_json::json!({"text": text, "facts": facts, "block": block})
        });
        serde_json::json!({
        "builtin": crate::anthropic::forced_model::builtin_knowledge_entries(),
        "configuredCount": configured.len(),
        "preview": preview,
           })
    }

    pub fn forced_model_targets(&self, models: Option<&str>) -> serde_json::Value {
        let runtime_config = self.token_manager.runtime_config();
        let targets: Vec<String> = match models {
            Some(list) => list
                .split(',')
                .map(|model| model.trim().to_ascii_lowercase())
                .filter(|model| !model.is_empty())
                .collect(),
            None => runtime_config
                .forced_model_mapping
                .clone()
                .normalized()
                .targets(),
        };
        let items: Vec<serde_json::Value> = targets
            .iter()
            .map(|target| {
                let resolution = self.model_capabilities.resolve_model_with_mapping(
                    target,
                    runtime_config.model_resolution_mode,
                    &runtime_config.model_mapping,
                );
                let upstream = resolution.upstream_model.clone();
                let in_catalog = upstream
                    .as_deref()
                    .is_some_and(|model| self.model_capabilities.contains_model(model));
                let accounts = upstream
                    .as_deref()
                    .map(|model| self.token_manager.enabled_credentials_serving_model(model))
                    .unwrap_or(0);
                serde_json::json!({
                    "model": target,
                    "upstreamModel": upstream,
                    "inCatalog": in_catalog,
                    "enabledAccounts": accounts,
                })
            })
            .collect();
        serde_json::json!({ "targets": items })
    }

    /// Every forced mapping target must resolve to a model the upstream catalog serves. A catalog
    /// that has not been synced from an account yet (empty, or only the built-in seed) cannot be
    /// checked and is accepted.
    fn validate_forced_model_targets(
        &self,
        config: &crate::model::forced_model_mapping::ForcedModelMappingConfig,
    ) -> Result<(), AdminServiceError> {
        for model in &config.listed_models {
            if model.len() > 200
                || !model
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-[]".contains(&b))
                || crate::anthropic::forced_model::display_spec_for(model).is_none()
            {
                return Err(AdminServiceError::InvalidCredential(format!(
                    "强制模型收敛的对外模型名称无法解析: {model}"
                )));
            }
        }
        let status = self.model_capabilities.status();
        let synced = status.models.iter().any(|item| {
            item.source.as_deref() != Some(crate::anthropic::model_capabilities::SEED_SOURCE)
        });
        if !config.any_route_enabled() || !synced {
            return Ok(());
        }
        let runtime_config = self.token_manager.runtime_config();
        for target in config.targets() {
            let resolution = self.model_capabilities.resolve_model_with_mapping(
                &target,
                runtime_config.model_resolution_mode,
                &runtime_config.model_mapping,
            );
            let served = resolution
                .upstream_model
                .as_deref()
                .is_some_and(|model| self.model_capabilities.contains_model(model));
            if !served {
                return Err(AdminServiceError::InvalidCredential(format!(
                    "强制模型收敛的目标模型在上游模型目录中不存在: {target}"
                )));
            }
        }
        Ok(())
    }

    pub(super) fn screening_store(&self) -> Arc<PostgresStore> {
        self.postgres_store.clone()
    }

    fn screening_revision(config: &Config) -> String {
        let view = (
            config.request_screening.response_view(),
            config.reasoning_extraction_guard,
        );
        let encoded = serde_json::to_vec(&view).expect("screening response serializes");
        let mut digest = Sha256::new();
        digest.update(encoded);
        if let Some(change_id) = &config.screening_change_id {
            digest.update(change_id.as_bytes());
        }
        hex::encode(digest.finalize())
    }

    pub(super) fn update_screening_settings(
        &self,
        update: super::screening_handlers::ScreeningSettingsUpdate,
    ) -> Result<RuntimeConfigResponse, AdminServiceError> {
        let mut detail = Value::Null;
        self.token_manager
            .try_update_runtime_config(|config| {
                if Self::screening_revision(config) != update.screening_revision {
                    return Err(AdminServiceError::Conflict(
                        "请求筛查已在其他位置更新，请加载最新配置后再保存".into(),
                    )
                    .into());
                }
                let before = config.clone();
                config.request_screening = update
                    .request_screening
                    .merge_update(&config.request_screening)
                    .map_err(AdminServiceError::InvalidCredential)?;
                config.reasoning_extraction_guard = update.reasoning_extraction_guard;
                detail = Self::runtime_config_audit_detail(&before, config);
                Ok(())
            })
            .map_err(map_runtime_config_error)?;
        self.audit(
            "update_runtime_config",
            "runtime_config",
            Some("default".to_string()),
            true,
            None,
            detail,
        );
        Ok(self.get_runtime_config())
    }

    pub(super) fn change_screening_rule(
        &self,
        incident_id: &str,
        change: super::screening_handlers::RuleChange,
    ) -> Result<String, AdminServiceError> {
        let action = change.action();
        let mut rule_id = String::new();
        let mut validation_error = None;
        self.token_manager
            .try_update_runtime_config(|config| {
                rule_id = change
                    .apply(&mut config.request_screening)
                    .and_then(|id| {
                        config
                            .request_screening
                            .validate()
                            .map_err(anyhow::Error::msg)?;
                        Ok(id)
                    })
                    .inspect_err(|error| validation_error = Some(error.to_string()))?;
                Ok(())
            })
            .map_err(|error| match validation_error {
                Some(msg) => AdminServiceError::Conflict(msg),
                None if error.downcast_ref::<RuntimeConfigConflict>().is_some() => {
                    map_runtime_config_error(error)
                }
                None => AdminServiceError::InternalError("规则保存失败，配置未生效".into()),
            })?;
        self.audit(
            "change_screening_rule",
            "request_screening",
            Some(rule_id.clone()),
            true,
            None,
            json!({"incidentId":incident_id,"action":action}),
        );
        Ok(rule_id)
    }

    pub fn new(dependencies: AdminServiceDependencies) -> Self {
        let AdminServiceDependencies {
            token_manager,
            known_endpoints,
            usage_recorder,
            prompt_cache,
            prompt_cache_creation_controller,
            pricing_catalog,
            model_capabilities,
            kiro_provider,
            postgres_store,
            observability_redis_store,
            request_api_key_store,
            request_admission,
            external_pool_manager,
            slot_pool,
        } = dependencies;
        assert!(
            observability_redis_store
                .as_ref()
                .is_none_or(|redis| redis.is_observability()),
            "Admin observability caches must not receive the business Redis store"
        );
        let service = Self {
            token_manager,
            postgres_store,
            observability_redis_store,
            request_api_key_store,
            request_admission,
            known_endpoints: known_endpoints.into_iter().collect(),
            usage_recorder,
            prompt_cache,
            prompt_cache_creation_controller,
            pricing_catalog,
            model_capabilities,
            kiro_provider,
            external_pool_manager,
            slot_pool,
            credential_imports_in_flight: Arc::new(Mutex::new(HashSet::new())),
            usage_cleanup: Arc::new(Mutex::new(UsageCleanupRuntime::default())),
            admin_cache_shadow: Arc::new(Mutex::new(HashMap::new())),
        };
        service.resume_persisted_usage_cleanup();
        service
    }

    fn invalidate_balance_cache(&self, id: u64) {
        let Some(redis) = self.observability_redis_store.clone() else {
            return;
        };
        tokio::spawn(async move {
            if let Err(err) = redis.del(balance_cache_key(id)).await {
                tracing::warn!("清理 observability Redis 账号信息缓存失败: {}", err);
            }
        });
    }

    fn read_admin_cache<T: DeserializeOwned>(&self, key: &str) -> Option<T> {
        let now = Instant::now();
        let stale_value = {
            let mut shadow = self.admin_cache_shadow.lock();
            match shadow.get(key) {
                Some(entry) if entry.fresh_until > now => {
                    return deserialize_admin_cache_value(&entry.value);
                }
                Some(entry) if entry.stale_until > now => Some(entry.value.clone()),
                Some(_) => {
                    shadow.remove(key);
                    None
                }
                None => None,
            }
        };

        let Some(redis) = self.observability_redis_store.clone() else {
            return stale_value.and_then(|value| deserialize_admin_cache_value(&value));
        };
        let key = key.to_string();
        let redis_key = key.clone();
        match block_on_admin_store(async move {
            tokio::time::timeout(
                ADMIN_CACHE_REDIS_READ_TIMEOUT,
                redis.get_json::<Value>(redis_key),
            )
            .await
            .map_err(|_| anyhow::anyhow!("Redis Admin 缓存读取超时"))?
        }) {
            Ok(Some(value)) => {
                self.write_admin_cache_shadow(
                    key.clone(),
                    value.clone(),
                    ADMIN_CACHE_DEFAULT_LOCAL_TTL_SECS,
                );
                deserialize_admin_cache_value(&value)
            }
            Ok(None) => stale_value.and_then(|value| deserialize_admin_cache_value(&value)),
            Err(err) => {
                tracing::warn!("读取 observability Redis Admin 缓存失败: {}", err);
                stale_value.and_then(|value| deserialize_admin_cache_value(&value))
            }
        }
    }

    fn write_admin_cache<T>(&self, key: String, value: T, ttl_secs: usize)
    where
        T: Serialize,
    {
        let value = match serde_json::to_value(&value) {
            Ok(value) => value,
            Err(err) => {
                tracing::warn!("序列化 Admin 缓存失败: {}", err);
                return;
            }
        };
        self.write_admin_cache_shadow(key.clone(), value.clone(), ttl_secs);
        let Some(redis) = self.observability_redis_store.clone() else {
            return;
        };
        tokio::spawn(async move {
            if let Err(err) = redis.set_json(key, &value, ttl_secs).await {
                tracing::warn!("写入 observability Redis Admin 缓存失败: {}", err);
            }
        });
    }

    /// Usage summary/dashboard cache writes must complete before the caller returns.
    ///
    /// Cleanup invalidates the same Redis keys in a later phase. Fire-and-forget writes can
    /// otherwise finish after that invalidation and resurrect a pre-cleanup aggregate.
    fn write_usage_admin_cache<T>(&self, key: String, value: T, ttl_secs: usize)
    where
        T: Serialize,
    {
        let value = match serde_json::to_value(&value) {
            Ok(value) => value,
            Err(err) => {
                tracing::warn!("序列化 Usage Admin 缓存失败: {}", err);
                return;
            }
        };
        self.write_admin_cache_shadow(key.clone(), value.clone(), ttl_secs);
        let Some(redis) = self.observability_redis_store.clone() else {
            return;
        };
        if let Err(err) =
            block_on_admin_store(async move { redis.set_json(key, &value, ttl_secs).await })
        {
            tracing::warn!("写入 observability Redis Usage Admin 缓存失败: {}", err);
        }
    }

    fn write_admin_cache_shadow(&self, key: String, value: Value, ttl_secs: usize) {
        let now = Instant::now();
        let fresh_ttl = StdDuration::from_secs(ttl_secs.max(1) as u64);
        let stale_ttl = StdDuration::from_secs(ADMIN_CACHE_LOCAL_STALE_TTL_SECS);
        self.admin_cache_shadow.lock().insert(
            key,
            AdminCacheEntry {
                value,
                fresh_until: now + fresh_ttl,
                stale_until: now + fresh_ttl + stale_ttl,
            },
        );
    }

    fn invalidate_admin_cache_pattern(&self, pattern: &'static str) {
        invalidate_admin_cache_shadow(&self.admin_cache_shadow, pattern);
        let Some(redis) = self.observability_redis_store.clone() else {
            return;
        };
        tokio::spawn(async move {
            if let Err(err) = redis.del_pattern(pattern).await {
                tracing::warn!("清理 observability Redis Admin 缓存失败: {}", err);
            }
        });
    }

    fn invalidate_external_pool_admin_cache_with_pool(
        &self,
        reason: &'static str,
        pool: &ExternalPool,
    ) {
        self.external_pool_manager
            .notify_external_pool_data_changed_with_local_pool(reason, pool);
        self.invalidate_admin_cache_pattern("admin_cache:external_pools:*");
    }

    fn invalidate_external_pool_admin_cache_for_delete(&self, reason: &'static str, pool_id: u64) {
        self.external_pool_manager
            .notify_external_pool_deleted(reason, pool_id);
        self.invalidate_admin_cache_pattern("admin_cache:external_pools:*");
    }

    pub fn get_access_keys(&self, admin_api_key: &str) -> AccessKeysResponse {
        let config = self.token_manager.runtime_config();
        access_keys_response(
            &config.request_api_keys(),
            &config.request_api_key_policies(),
            config.request_admission.normalized(),
            admin_api_key,
        )
    }

    fn persist_request_api_keys(
        &self,
        expected_version: Option<i64>,
        keys: Vec<String>,
        policies: Vec<RequestApiKeyPolicy>,
        action: &'static str,
        detail: serde_json::Value,
    ) -> Result<(), AdminServiceError> {
        if keys.is_empty() {
            return Err(AdminServiceError::InvalidCredential(
                "至少需要保留一个调用 API Key".to_string(),
            ));
        }
        validate_request_api_key_policies(&keys, &policies)
            .map_err(AdminServiceError::InvalidCredential)?;

        self.token_manager
            .try_update_runtime_config_at_version(expected_version, |config| {
                config.set_request_api_keys(keys);
                config.set_request_api_key_policies(policies);
                Ok(())
            })
            .map_err(map_runtime_config_error)?;
        let config = self.token_manager.runtime_config();
        self.refresh_request_api_key_runtime(&config);
        self.seed_request_key_usage_counters(&config);
        self.audit(
            action,
            "security_keys",
            Some("apiKeys".to_string()),
            true,
            None,
            detail,
        );
        Ok(())
    }

    /// Adds usage already recorded in the period to each limited window, once per window, so a
    /// new limit counts what was spent before it was set. Runs in the background.
    fn seed_request_key_usage_counters(&self, config: &Config) {
        spawn_seed_from_history(
            self.request_admission.usage_limits().clone(),
            self.postgres_store.clone(),
            limited_periods(&config.request_api_key_policies()),
        );
    }

    /// Current usage against each limit of every request key that has limits.
    pub async fn get_request_key_usage_limits(
        &self,
    ) -> Result<RequestKeyUsageLimitsResponse, AdminServiceError> {
        let config = self.token_manager.runtime_config();
        let limiter = self.request_admission.usage_limits().clone();
        let now = chrono::Utc::now();
        let mut items = Vec::new();
        for policy in config.request_api_key_policies() {
            if policy.usage_limits.is_empty() {
                continue;
            }
            let key_id = stable_request_api_key_id(&policy.api_key);
            let (statuses, error) = match limiter.statuses(&key_id, now).await {
                Ok(statuses) => (statuses.unwrap_or_default(), None),
                Err(err) => (Vec::new(), Some(err.to_string())),
            };
            items.push(RequestKeyUsageLimitItem {
                key_id,
                enabled: policy.enabled,
                statuses,
                error,
            });
        }
        Ok(RequestKeyUsageLimitsResponse {
            timezone: "Asia/Shanghai".to_string(),
            items,
        })
    }

    /// Clears the current window of one limit period for a key, so it starts from zero.
    pub async fn reset_request_key_usage(
        &self,
        key_id: &str,
        period: KeyLimitPeriod,
    ) -> Result<(), AdminServiceError> {
        let config = self.token_manager.runtime_config();
        if !config
            .request_api_keys()
            .iter()
            .any(|key| stable_request_api_key_id(key) == key_id)
        {
            return Err(AdminServiceError::InvalidCredential(
                "调用 API Key 不存在".to_string(),
            ));
        }
        self.request_admission
            .usage_limits()
            .reset(key_id, period)
            .await
            .map_err(|err| AdminServiceError::InternalError(format!("重置 Key 用量失败: {err}")))?;
        self.audit(
            "reset_request_key_usage",
            "security_keys",
            Some(key_id.to_string()),
            true,
            None,
            json!({ "period": period.as_str() }),
        );
        Ok(())
    }

    fn refresh_request_api_key_runtime(&self, config: &Config) {
        let policies = config.request_api_key_policies();
        let disabled = policies
            .iter()
            .filter(|policy| !policy.enabled)
            .map(|policy| policy.api_key.as_str())
            .collect::<Vec<_>>();
        self.request_api_key_store
            .replace_keys_with_disabled(config.request_api_keys(), disabled);
        let overrides = policies
            .iter()
            .filter_map(|policy| {
                let admission = policy.request_admission?;
                let identity = self.request_api_key_store.authenticate(&policy.api_key)?;
                Some((identity, admission))
            })
            .collect::<Vec<_>>();
        self.request_admission
            .update_policies(config.request_admission, overrides);
        self.request_admission.usage_limits().update_limits(
            policies
                .iter()
                .filter(|policy| policy.enabled)
                .map(|policy| {
                    (
                        stable_request_api_key_id(&policy.api_key),
                        policy.usage_limits.clone(),
                    )
                }),
        );
    }

    pub fn create_request_api_key(
        &self,
        req: CreateRequestApiKeyRequest,
        admin_api_key: &str,
    ) -> Result<AccessKeysResponse, AdminServiceError> {
        let next_key = req
            .api_key
            .as_deref()
            .map(str::trim)
            .filter(|key| !key.is_empty())
            .map(str::to_string)
            .unwrap_or_else(generate_request_api_key);
        if next_key.len() < 8 {
            return Err(AdminServiceError::InvalidCredential(
                "调用 API Key 至少需要 8 个字符".to_string(),
            ));
        }

        let current_config = self.token_manager.runtime_config();
        let mut keys = current_config.request_api_keys();
        let mut policies = current_config.request_api_key_policies();
        if keys.iter().any(|key| key == &next_key) {
            return Err(AdminServiceError::Conflict(
                "调用 API Key 已存在".to_string(),
            ));
        }
        let admission = req
            .request_admission
            .unwrap_or(current_config.request_admission);
        admission
            .validate()
            .map_err(AdminServiceError::InvalidCredential)?;
        let usage_limits = req.usage_limits.unwrap_or_default();
        validate_key_limits(&usage_limits).map_err(AdminServiceError::InvalidCredential)?;
        keys.push(next_key.clone());
        policies.push(RequestApiKeyPolicy {
            api_key: next_key.clone(),
            name: req.name.unwrap_or_default(),
            enabled: req.enabled.unwrap_or(true),
            request_admission: Some(admission),
            usage_limits,
            trusted_internal_probe: req.trusted_internal_probe.unwrap_or(false),
        });
        self.persist_request_api_keys(
            current_config.runtime_config_db_version,
            keys,
            policies,
            "create_request_api_key",
            json!({
                "keyId": stable_request_api_key_id(&next_key),
                "maskedApiKey": mask_secret(&next_key),
            }),
        )?;
        Ok(self.get_access_keys(admin_api_key))
    }

    pub fn update_request_api_key(
        &self,
        key_id: &str,
        req: UpdateRequestApiKeyRequest,
        admin_api_key: &str,
    ) -> Result<AccessKeysResponse, AdminServiceError> {
        let current_config = self.token_manager.runtime_config();
        let mut keys = current_config.request_api_keys();
        let mut policies = current_config.request_api_key_policies();
        let index = keys
            .iter()
            .position(|key| stable_request_api_key_id(key) == key_id)
            .ok_or_else(|| {
                AdminServiceError::InvalidCredential("调用 API Key 不存在".to_string())
            })?;
        let next_key = match req.api_key.as_deref() {
            Some(key) if key.trim().is_empty() => {
                return Err(AdminServiceError::InvalidCredential(
                    "调用 API Key 不能为空".to_string(),
                ));
            }
            Some(key) => key.trim().to_string(),
            None => keys[index].clone(),
        };
        if next_key.len() < 8 {
            return Err(AdminServiceError::InvalidCredential(
                "调用 API Key 至少需要 8 个字符".to_string(),
            ));
        }
        if let Some(admission) = req.request_admission {
            admission
                .validate()
                .map_err(AdminServiceError::InvalidCredential)?;
        }
        if let Some(usage_limits) = req.usage_limits.as_ref() {
            validate_key_limits(usage_limits).map_err(AdminServiceError::InvalidCredential)?;
        }
        if keys
            .iter()
            .enumerate()
            .any(|(existing_index, key)| existing_index != index && key == &next_key)
        {
            return Err(AdminServiceError::Conflict(
                "调用 API Key 已存在".to_string(),
            ));
        }
        let previous_key = keys[index].clone();
        keys[index] = next_key.clone();
        if let Some(policy) = policies
            .iter_mut()
            .find(|policy| policy.api_key == previous_key)
        {
            policy.api_key = next_key.clone();
            if let Some(name) = req.name.as_ref() {
                policy.name = name.clone();
            }
            if let Some(enabled) = req.enabled {
                policy.enabled = enabled;
            }
            if let Some(admission) = req.request_admission {
                policy.request_admission = Some(admission);
            }
            if let Some(usage_limits) = req.usage_limits.clone() {
                policy.usage_limits = usage_limits;
            }
            if let Some(trusted_internal_probe) = req.trusted_internal_probe {
                policy.trusted_internal_probe = trusted_internal_probe;
            }
        } else if req.name.is_some()
            || req.enabled.is_some()
            || req.request_admission.is_some()
            || req.usage_limits.is_some()
            || req.trusted_internal_probe.is_some()
        {
            policies.push(RequestApiKeyPolicy {
                api_key: next_key.clone(),
                name: req.name.unwrap_or_default(),
                enabled: req.enabled.unwrap_or(true),
                request_admission: req.request_admission,
                usage_limits: req.usage_limits.clone().unwrap_or_default(),
                trusted_internal_probe: req.trusted_internal_probe.unwrap_or(false),
            });
        }
        self.persist_request_api_keys(
            current_config.runtime_config_db_version,
            keys,
            policies,
            "update_request_api_key",
            json!({
                "keyId": key_id,
                "nextKeyId": stable_request_api_key_id(&next_key),
                "maskedApiKey": mask_secret(&next_key),
            }),
        )?;
        Ok(self.get_access_keys(admin_api_key))
    }

    pub fn delete_request_api_key(
        &self,
        key_id: &str,
        admin_api_key: &str,
    ) -> Result<AccessKeysResponse, AdminServiceError> {
        let current_config = self.token_manager.runtime_config();
        let mut keys = current_config.request_api_keys();
        let mut policies = current_config.request_api_key_policies();
        remove_request_api_key_by_id(&mut keys, key_id)?;
        policies.retain(|policy| stable_request_api_key_id(&policy.api_key) != key_id);
        self.persist_request_api_keys(
            current_config.runtime_config_db_version,
            keys,
            policies,
            "delete_request_api_key",
            json!({ "keyId": key_id }),
        )?;
        Ok(self.get_access_keys(admin_api_key))
    }

    pub fn list_external_pools(&self) -> Result<Vec<ExternalPool>, AdminServiceError> {
        let cache_key = admin_external_pool_list_cache_key();
        if let Some(cached) = self.read_admin_cache::<Vec<ExternalPool>>(cache_key) {
            return Ok(cached);
        }

        let store = self.postgres_store.clone();
        let pools = block_on_admin_store(async move { store.list_external_pools(true).await })
            .map_err(|err| AdminServiceError::InternalError(err.to_string()))?;
        self.write_admin_cache(
            cache_key.to_string(),
            pools.clone(),
            ADMIN_EXTERNAL_POOL_STATUS_CACHE_TTL_SECS,
        );
        Ok(pools)
    }

    pub fn create_external_pool(
        &self,
        mut request: CreateExternalPoolRequest,
    ) -> Result<ExternalPool, AdminServiceError> {
        request.supported_models =
            Self::normalize_external_pool_supported_models(request.supported_models);
        let store = self.postgres_store.clone();
        let pool =
            block_on_admin_store(async move { store.create_external_pool_unmasked(request).await })
                .map_err(|err| AdminServiceError::InvalidCredential(err.to_string()))?;
        self.audit(
            "create_external_pool",
            "external_pool",
            Some(pool.id.to_string()),
            true,
            None,
            json!({ "name": pool.name, "baseUrl": pool.base_url }),
        );
        self.invalidate_external_pool_admin_cache_with_pool("create", &pool);
        Ok(pool.masked_for_admin_response())
    }

    /// 复制外部账号。Key 从不下发给浏览器，所以在服务端读未脱敏的原账号，原样带上 Key 和全部配置
    /// 新建一条，再走和新建一样的审计与缓存刷新。副本默认停用：它和原账号用的是同一个上游 Key。
    pub fn copy_external_pool(
        &self,
        id: u64,
        request: crate::external_pool::CopyExternalPoolRequest,
    ) -> Result<ExternalPool, AdminServiceError> {
        let store = self.postgres_store.clone();
        let source = block_on_admin_store(async move { store.get_external_pool(id, false).await })
            .map_err(|err| AdminServiceError::InternalError(err.to_string()))?
            .ok_or(AdminServiceError::NotFound { id })?;
        let name = match request
            .name
            .map(|name| name.trim().to_string())
            .filter(|name| !name.is_empty())
        {
            Some(name) => name,
            None => {
                let store = self.postgres_store.clone();
                let taken =
                    block_on_admin_store(async move { store.list_external_pools(true).await })
                        .map_err(|err| AdminServiceError::InternalError(err.to_string()))?
                        .into_iter()
                        .map(|pool| pool.name)
                        .collect();
                crate::external_pool::external_pool_copy_name(&source.name, &taken)
            }
        };
        let mut create = CreateExternalPoolRequest::copy_of(&source, name).ok_or_else(|| {
            AdminServiceError::InvalidCredential(format!("外部账号 #{id} 没有可复制的 Key"))
        })?;
        create.supported_models =
            Self::normalize_external_pool_supported_models(create.supported_models);
        let store = self.postgres_store.clone();
        let pool =
            block_on_admin_store(async move { store.create_external_pool_unmasked(create).await })
                .map_err(|err| AdminServiceError::InvalidCredential(err.to_string()))?;
        self.audit(
            "copy_external_pool",
            "external_pool",
            Some(pool.id.to_string()),
            true,
            None,
            json!({ "name": pool.name, "baseUrl": pool.base_url, "sourceId": id }),
        );
        self.invalidate_external_pool_admin_cache_with_pool("create", &pool);
        Ok(pool.masked_for_admin_response())
    }

    pub fn update_external_pool(
        &self,
        id: u64,
        mut request: UpdateExternalPoolRequest,
    ) -> Result<ExternalPool, AdminServiceError> {
        request.supported_models = request
            .supported_models
            .map(Self::normalize_external_pool_supported_models);
        let store = self.postgres_store.clone();
        let pool =
            block_on_admin_store(
                async move { store.update_external_pool_unmasked(id, request).await },
            )
            .map_err(|err| AdminServiceError::InvalidCredential(err.to_string()))?
            .ok_or(AdminServiceError::NotFound { id })?;
        self.audit(
            "update_external_pool",
            "external_pool",
            Some(id.to_string()),
            true,
            None,
            json!({ "name": pool.name, "baseUrl": pool.base_url }),
        );
        self.invalidate_external_pool_admin_cache_with_pool("update", &pool);
        Ok(pool.masked_for_admin_response())
    }

    pub fn set_external_pool_supported_models(
        &self,
        id: u64,
        request: SetSupportedModelsRequest,
    ) -> Result<SupportedModelsResponse, AdminServiceError> {
        let supported_models =
            Self::normalize_external_pool_supported_models(request.supported_models);
        let store = self.postgres_store.clone();
        let pool = block_on_admin_store(async move {
            store
                .update_external_pool_unmasked(
                    id,
                    crate::external_pool::UpdateExternalPoolRequest {
                        supported_models: Some(supported_models),
                        model_filter_mode: request.model_filter_mode,
                        ..Default::default()
                    },
                )
                .await
        })
        .map_err(|err| AdminServiceError::InvalidCredential(err.to_string()))?
        .ok_or(AdminServiceError::NotFound { id })?;
        self.audit(
            "set_external_pool_supported_models",
            "external_pool",
            Some(id.to_string()),
            true,
            None,
            json!({ "supportedModels": pool.supported_models.clone() }),
        );
        self.invalidate_external_pool_admin_cache_with_pool("supported_models", &pool);
        Ok(SupportedModelsResponse {
            count: pool.supported_models.len(),
            model_filter_mode: pool.model_filter_mode,
            supported_models: pool.supported_models,
        })
    }

    pub async fn sync_external_pool_supported_models(
        &self,
        id: u64,
        request: DiscoverExternalPoolSupportedModelsRequest,
    ) -> Result<SupportedModelsResponse, AdminServiceError> {
        let supported_models = self
            .discover_external_pool_supported_model_ids(Some(id), request)
            .await?;
        let store = self.postgres_store.clone();
        let supported_models_for_store = supported_models.clone();
        let pool = block_on_admin_store(async move {
            store
                .update_external_pool_unmasked(
                    id,
                    crate::external_pool::UpdateExternalPoolRequest {
                        supported_models: Some(supported_models_for_store),
                        model_filter_mode: Some(
                            crate::model::model_support::ModelFilterMode::Allowlist,
                        ),
                        ..Default::default()
                    },
                )
                .await
        })
        .map_err(|err| AdminServiceError::InvalidCredential(err.to_string()))?
        .ok_or(AdminServiceError::NotFound { id })?;
        self.audit(
            "sync_external_pool_supported_models",
            "external_pool",
            Some(id.to_string()),
            true,
            None,
            json!({
                "supportedModels": pool.supported_models.clone(),
            }),
        );
        self.invalidate_external_pool_admin_cache_with_pool("supported_models_sync", &pool);
        Ok(SupportedModelsResponse {
            count: pool.supported_models.len(),
            model_filter_mode: pool.model_filter_mode,
            supported_models: pool.supported_models,
        })
    }

    /// 使用外部池自身的兼容 /v1/models 接口发现模型，只返回可编辑建议，不写回。
    pub async fn discover_external_pool_supported_models(
        &self,
        id: Option<u64>,
        request: DiscoverExternalPoolSupportedModelsRequest,
    ) -> Result<SupportedModelsResponse, AdminServiceError> {
        let supported_models = self
            .discover_external_pool_supported_model_ids(id, request)
            .await?;
        Ok(SupportedModelsResponse {
            count: supported_models.len(),
            model_filter_mode: crate::model::model_support::ModelFilterMode::Allowlist,
            supported_models,
        })
    }

    async fn discover_external_pool_supported_model_ids(
        &self,
        id: Option<u64>,
        request: DiscoverExternalPoolSupportedModelsRequest,
    ) -> Result<Vec<String>, AdminServiceError> {
        let saved_pool = if let Some(id) = id {
            let store = self.postgres_store.clone();
            Some(
                block_on_admin_store(async move { store.get_external_pool(id, false).await })
                    .map_err(|err| AdminServiceError::InternalError(err.to_string()))?
                    .ok_or(AdminServiceError::NotFound { id })?,
            )
        } else {
            None
        };

        let base_url = request
            .base_url
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
            .or_else(|| saved_pool.as_ref().map(|pool| pool.base_url.clone()))
            .ok_or_else(|| {
                AdminServiceError::InvalidCredential("外部池 Base URL 不能为空".to_string())
            })?;
        let api_key = request
            .api_key
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
            .or_else(|| saved_pool.as_ref().and_then(|pool| pool.api_key.clone()))
            .ok_or_else(|| {
                AdminServiceError::InvalidCredential("外部池 Key 不能为空".to_string())
            })?;
        let auth_type = request
            .auth_type
            .or_else(|| saved_pool.as_ref().map(|pool| pool.auth_type))
            .unwrap_or(ExternalPoolAuthType::Bearer);
        let url = external_pool_models_url(&base_url).map_err(|err| {
            AdminServiceError::InvalidCredential(format!("外部池模型列表 URL 无效: {err}"))
        })?;
        let config = self.token_manager.runtime_config();
        let timeout_secs = config
            .external_pools
            .external_pool_request_timeout_secs
            .clamp(1, 60);
        let client = build_client(None, timeout_secs, config.tls_backend)
            .map_err(|err| AdminServiceError::InternalError(err.to_string()))?;
        let mut request_builder = client
            .get(url)
            .header("accept", "application/json")
            .header("anthropic-version", "2023-06-01");
        match auth_type {
            ExternalPoolAuthType::Bearer => {
                request_builder = request_builder.bearer_auth(api_key);
            }
            ExternalPoolAuthType::XApiKey => {
                request_builder = request_builder.header("x-api-key", api_key);
            }
        }
        let response = send_with_response_header_timeout(request_builder, timeout_secs)
            .await
            .map_err(|err| {
                AdminServiceError::InvalidCredential(format!("外部池模型列表请求失败: {err}"))
            })?;
        let status = response.status();
        let body =
            response_text_with_limit_and_body_timeout(response, timeout_secs, 4 * 1024 * 1024)
                .await
                .map_err(|err| {
                    AdminServiceError::InvalidCredential(format!("读取外部池模型列表失败: {err}"))
                })?;
        if !status.is_success() {
            let suffix = body.chars().take(500).collect::<String>();
            return Err(AdminServiceError::InvalidCredential(format!(
                "外部池模型列表请求失败: {} {}",
                status, suffix
            )));
        }
        let supported_models = Self::normalize_external_pool_supported_models(
            extract_model_ids_from_models_response(&body),
        );
        if supported_models.is_empty() {
            return Err(AdminServiceError::InvalidCredential(
                "外部池模型列表响应中没有可识别的模型 ID".to_string(),
            ));
        }
        Ok(supported_models)
    }

    pub fn delete_external_pool(&self, id: u64) -> Result<(), AdminServiceError> {
        let store = self.postgres_store.clone();
        let deleted =
            block_on_admin_store(async move { store.soft_delete_external_pool(id).await })
                .map_err(|err| AdminServiceError::InternalError(err.to_string()))?;
        if !deleted {
            return Err(AdminServiceError::NotFound { id });
        }
        self.audit_account_change(
            "delete_external_pool",
            AccountEventKind::Deleted,
            AccountSource::External,
            id,
            format!("#{id}"),
            "删除外部池",
            json!({}),
        );
        self.invalidate_external_pool_admin_cache_for_delete("delete", id);
        Ok(())
    }

    pub fn set_external_pool_enabled(
        &self,
        id: u64,
        request: SetExternalPoolEnabledRequest,
    ) -> Result<ExternalPool, AdminServiceError> {
        let store = self.postgres_store.clone();
        let pool = block_on_admin_store(async move {
            store
                .set_external_pool_enabled_unmasked(id, request.enabled)
                .await
        })
        .map_err(|err| AdminServiceError::InternalError(err.to_string()))?
        .ok_or(AdminServiceError::NotFound { id })?;
        let (kind, reason_label) = if request.enabled {
            (AccountEventKind::ManualEnabled, "手动启用")
        } else {
            (AccountEventKind::ManualDisabled, "手动禁用")
        };
        self.audit_account_change(
            "set_external_pool_enabled",
            kind,
            AccountSource::External,
            id,
            pool.name.clone(),
            reason_label,
            json!({ "enabled": request.enabled }),
        );
        self.invalidate_external_pool_admin_cache_with_pool("enabled", &pool);
        Ok(pool.masked_for_admin_response())
    }

    pub fn clear_external_pool_auto_disabled(
        &self,
        id: u64,
    ) -> Result<ExternalPool, AdminServiceError> {
        let store = self.postgres_store.clone();
        let pool = block_on_admin_store(async move {
            store.clear_external_pool_auto_disabled_unmasked(id).await
        })
        .map_err(|err| AdminServiceError::InternalError(err.to_string()))?
        .ok_or(AdminServiceError::NotFound { id })?;
        self.audit_account_change(
            "clear_external_pool_auto_disabled",
            AccountEventKind::ManualEnabled,
            AccountSource::External,
            id,
            pool.name.clone(),
            "清除自动禁用",
            json!({}),
        );
        self.invalidate_external_pool_admin_cache_with_pool("clear_auto_disabled", &pool);
        Ok(pool.masked_for_admin_response())
    }

    pub fn clear_external_pool_cooldown(&self, id: u64) -> Result<ExternalPool, AdminServiceError> {
        let store = self.postgres_store.clone();
        let pool = block_on_admin_store(async move { store.get_external_pool(id, true).await })
            .map_err(|err| AdminServiceError::InternalError(err.to_string()))?
            .ok_or(AdminServiceError::NotFound { id })?;
        let manager = self.external_pool_manager.clone();
        let deleted = block_on_admin_store(async move { manager.clear_pool_cooldowns(id).await })
            .map_err(|err| AdminServiceError::InternalError(err.to_string()))?;
        self.audit(
            "clear_external_pool_cooldown",
            "external_pool",
            Some(id.to_string()),
            true,
            None,
            json!({ "deletedKeys": deleted }),
        );
        self.invalidate_admin_cache_pattern("admin_cache:external_pools:*");
        Ok(pool.masked_for_admin_response())
    }

    pub fn get_external_pool_status(
        &self,
    ) -> Result<ExternalPoolsStatusResponse, AdminServiceError> {
        let cache_key = admin_external_pool_status_cache_key();
        if let Some(cached) = self.read_admin_cache::<ExternalPoolsStatusResponse>(cache_key) {
            return Ok(cached);
        }

        let manager = self.external_pool_manager.clone();
        let config = self.token_manager.runtime_config().external_pools;
        let pools = block_on_admin_store(async move { manager.status(&config).await })
            .map_err(|err| AdminServiceError::InternalError(err.to_string()))?;
        let response = ExternalPoolsStatusResponse { pools };
        self.write_admin_cache(
            cache_key.to_string(),
            response.clone(),
            ADMIN_EXTERNAL_POOL_STATUS_CACHE_TTL_SECS,
        );
        Ok(response)
    }

    pub fn test_external_pool(
        &self,
        id: u64,
        req: Option<ExternalPoolTestRequest>,
    ) -> Result<ExternalPoolTestResponse, AdminServiceError> {
        let store = self.postgres_store.clone();
        let pool = block_on_admin_store(async move { store.get_external_pool(id, false).await })
            .map_err(|err| AdminServiceError::InternalError(err.to_string()))?
            .ok_or(AdminServiceError::NotFound { id })?;
        block_on_admin_store(async move {
            let model = req
                .as_ref()
                .map(|req| req.model.trim().to_string())
                .filter(|model| !model.is_empty());
            let url = if model.is_some() {
                external_pool_messages_url(&pool.base_url)?
            } else {
                external_pool_models_url(&pool.base_url)?
            };
            let client = reqwest::Client::builder()
                .timeout(StdDuration::from_secs(15))
                .build()?;
            let mut request = if let Some(model) = model.as_deref() {
                let prompt = req
                    .as_ref()
                    .and_then(|req| req.prompt.as_deref())
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .unwrap_or("hi");
                client.post(url).json(&json!({
                    "model": model,
                    "max_tokens": 32,
                    "messages": [
                        {"role": "user", "content": prompt}
                    ],
                    "stream": false
                }))
            } else {
                client.get(url)
            };
            match pool.auth_type {
                crate::external_pool::ExternalPoolAuthType::Bearer => {
                    request = request.bearer_auth(pool.api_key.unwrap_or_default());
                }
                crate::external_pool::ExternalPoolAuthType::XApiKey => {
                    request = request.header("x-api-key", pool.api_key.unwrap_or_default());
                }
            }
            let result = request.send().await;
            Ok::<ExternalPoolTestResponse, anyhow::Error>(match result {
                Ok(response) => {
                    let status = response.status();
                    let body = match response_text_with_limit_and_body_timeout(
                        response,
                        15,
                        ADMIN_EXTERNAL_POOL_TEST_RESPONSE_MAX_BYTES,
                    )
                    .await
                    {
                        Ok(body) => body,
                        Err(error) => {
                            return Ok(ExternalPoolTestResponse {
                                ok: false,
                                status: Some(status.as_u16()),
                                message: format!("读取外部池测试响应失败: {error}"),
                                model,
                                response: None,
                            });
                        }
                    };
                    let response_text = if status.is_success() {
                        extract_external_pool_test_response_text(&body)
                    } else {
                        None
                    };
                    ExternalPoolTestResponse {
                        ok: status.is_success(),
                        status: Some(status.as_u16()),
                        message: if status.is_success() {
                            if model.is_some() {
                                "外部池模型调用测试通过".to_string()
                            } else {
                                "外部池模型列表测试通过".to_string()
                            }
                        } else {
                            let suffix = body.chars().take(300).collect::<String>();
                            if suffix.is_empty() {
                                format!("外部池测试失败: {}", status)
                            } else {
                                format!("外部池测试失败: {}; {}", status, suffix)
                            }
                        },
                        model,
                        response: response_text,
                    }
                }
                Err(err) => ExternalPoolTestResponse {
                    ok: false,
                    status: None,
                    message: err.to_string(),
                    model,
                    response: None,
                },
            })
        })
        .map_err(|err| AdminServiceError::InternalError(err.to_string()))
    }

    pub fn update_admin_api_key(
        &self,
        req: UpdateAdminApiKeyRequest,
    ) -> Result<AccessKeysResponse, AdminServiceError> {
        let next_admin_api_key = req.admin_api_key.trim();
        if next_admin_api_key.is_empty() {
            return Err(AdminServiceError::InvalidCredential(
                "adminApiKey 不能为空".to_string(),
            ));
        }
        if next_admin_api_key.len() < 8 {
            return Err(AdminServiceError::InvalidCredential(
                "adminApiKey 至少需要 8 个字符".to_string(),
            ));
        }

        let next_admin_api_key = next_admin_api_key.to_string();
        self.token_manager
            .update_runtime_config(|config| {
                config.admin_api_key = Some(next_admin_api_key.clone());
            })
            .map_err(map_runtime_config_error)?;
        self.audit(
            "update_admin_api_key",
            "security_keys",
            Some("adminApiKey".to_string()),
            true,
            None,
            json!({
                "maskedAdminApiKey": mask_secret(&next_admin_api_key),
            }),
        );

        Ok(self.get_access_keys(&next_admin_api_key))
    }

    fn credential_lookup(&self) -> HashMap<u64, CredentialLookupLabel> {
        self.token_manager
            .base_snapshot()
            .entries
            .into_iter()
            .map(|credential| {
                (
                    credential.id,
                    CredentialLookupLabel {
                        email: credential.email,
                        disabled: credential.disabled,
                    },
                )
            })
            .collect()
    }

    fn credential_from_request(
        &self,
        req: AddCredentialRequest,
        disabled: bool,
    ) -> Result<KiroCredentials, AdminServiceError> {
        if let Some(ref name) = req.endpoint {
            let name = name.trim();
            if !name.is_empty() && !self.known_endpoints.contains(name) {
                let mut known: Vec<&str> =
                    self.known_endpoints.iter().map(|s| s.as_str()).collect();
                known.sort();
                return Err(AdminServiceError::InvalidCredential(format!(
                    "未知端点 \"{}\"，已注册端点: {:?}",
                    name, known
                )));
            }
        }

        let (route_mode, route_rules) =
            validated_credential_route_policy(SetCredentialRoutePolicyRequest {
                route_mode: req.route_mode,
                route_rules: req.route_rules.clone(),
            })?;
        let auth_method = resolve_add_credential_auth_method(&req);
        let mut credentials = KiroCredentials {
            id: None,
            created_at: None,
            updated_at: None,
            storage_revision: 0,
            access_token: req.access_token,
            refresh_token: req.refresh_token,
            profile_arn: req.profile_arn,
            expires_at: req.expires_at,
            auth_method: Some(auth_method),
            provider: req.provider,
            client_id: req.client_id,
            client_secret: req.client_secret,
            token_endpoint: req.token_endpoint,
            issuer_url: req.issuer_url,
            scopes: req.scopes,
            priority: req.priority,
            fast: req.fast,
            route_mode,
            route_rules,
            max_concurrent_requests: req.max_concurrent_requests,
            rpm: req.rpm,
            rate_limit_auto_disable_enabled: req.rate_limit_auto_disable_enabled,
            region: req.region,
            auth_region: req.auth_region,
            api_region: req.api_region,
            machine_id: req.machine_id,
            kiro_version: req.kiro_version,
            system_version: req.system_version,
            node_version: req.node_version,
            machine_id_source: None,
            fingerprint_version: None,
            email: req.email,
            subscription_title: None,
            supported_models: req.supported_models,
            verified_model_catalog: None,
            verified_model_catalog_expires_at_ms: None,
            model_filter_mode: req.model_filter_mode,
            forced_target_model: req.forced_target_model,
            proxy_url: req.proxy_url,
            proxy_username: req.proxy_username,
            proxy_password: req.proxy_password,
            proxy_resource_id: req.proxy_resource_id,
            disabled,
            kiro_api_key: req.kiro_api_key,
            endpoint: req.endpoint,
            tags: req.tags,
            vm_enabled: req.vm_enabled,
        };
        credentials
            .validate_api_key_import_fields()
            .map_err(|reason| {
                AdminServiceError::InvalidCredential(format!(
                    "API-key import fields are invalid: {reason}"
                ))
            })?;
        credentials.canonicalize_auth_method();
        credentials.normalize_supported_models();
        credentials.normalize_api_key_defaults();
        credentials.normalize_external_idp_defaults();
        credentials.normalize_tags().map_err(|reason| {
            AdminServiceError::InvalidCredential(format!("账号标签无效: {reason}"))
        })?;
        if credentials.api_region.as_deref().is_none_or(str::is_empty) {
            if let Some(region) = credentials
                .profile_arn
                .as_deref()
                .and_then(profile_arn_region)
            {
                credentials.api_region = Some(region.to_string());
            }
        }
        if let Some(ref name) = credentials.endpoint {
            if !self.known_endpoints.contains(name) {
                let mut known: Vec<&str> =
                    self.known_endpoints.iter().map(|s| s.as_str()).collect();
                known.sort();
                return Err(AdminServiceError::InvalidCredential(format!(
                    "未知端点 \"{}\"，已注册端点: {:?}",
                    name, known
                )));
            }
        }
        Ok(credentials)
    }

    /// 登记一个正在导入的账号；同一账号已在导入中时返回“凭据已存在”。返回值析构时撤销登记。
    fn claim_credential_import(
        &self,
        credential: &KiroCredentials,
    ) -> Result<CredentialImportClaim, AdminServiceError> {
        let (secret, label) = if credential.is_api_key_credential() {
            (credential.kiro_api_key.as_deref(), "kiroApiKey")
        } else {
            (credential.refresh_token.as_deref(), "refreshToken")
        };
        CredentialImportClaim::acquire(&self.credential_imports_in_flight, secret, label)
    }

    fn reject_duplicate_credential_before_auxiliary_calls(
        &self,
        credential: &KiroCredentials,
    ) -> Result<(), AdminServiceError> {
        let (candidate_hash, duplicate_label, api_key) = if credential.is_api_key_credential() {
            let Some(value) = credential
                .kiro_api_key
                .as_deref()
                .filter(|value| !value.is_empty())
            else {
                return Ok(());
            };
            (credential_secret_hash(value), "kiroApiKey", true)
        } else {
            let Some(value) = credential
                .refresh_token
                .as_deref()
                .filter(|value| !value.is_empty())
            else {
                return Ok(());
            };
            (credential_secret_hash(value), "refreshToken", false)
        };
        let duplicate = self
            .token_manager
            .snapshot()
            .entries
            .into_iter()
            .any(|entry| {
                if api_key {
                    entry.api_key_hash.as_deref() == Some(candidate_hash.as_str())
                } else {
                    entry.refresh_token_hash.as_deref() == Some(candidate_hash.as_str())
                }
            });
        if duplicate {
            return Err(AdminServiceError::Conflict(format!(
                "凭据已存在（{} 重复）",
                duplicate_label
            )));
        }
        Ok(())
    }

    fn invalidate_all_credential_caches(&self) {
        let snapshot = self.token_manager.snapshot();
        for entry in snapshot.entries {
            self.invalidate_balance_cache(entry.id);
        }
    }

    fn reload_proxy_resources_after_admin_change(&self) {
        if let Err(err) = self.token_manager.reload_proxy_resources_from_postgres() {
            tracing::warn!("重新加载代理资源失败: {}", err);
        }
        if let Err(err) = self.token_manager.reload_credentials_from_postgres() {
            tracing::warn!("代理资源变更后重新加载凭据失败: {}", err);
        }
        self.token_manager
            .publish_admin_credentials_changed("proxy_resources_changed");
        self.token_manager.notify_dispatch_state_changed();
    }

    /// Admin audit row that also shows up in the account change view.
    fn audit_account_change(
        &self,
        action: &'static str,
        kind: AccountEventKind,
        source: AccountSource,
        account_id: u64,
        account_label: String,
        reason_label: &'static str,
        detail: serde_json::Value,
    ) {
        let (_, object_type, object_id, detail) = AccountEvent {
            kind,
            source,
            account_id,
            account_label,
            reason: action.to_string(),
            reason_label: reason_label.to_string(),
            detail,
        }
        .into_audit_parts();
        self.audit(action, object_type, Some(object_id), true, None, detail);
    }

    fn runtime_config_audit_detail(before: &Config, after: &Config) -> Value {
        let Ok(before) = serde_json::to_value(before) else {
            return json!({
                "kind": "runtime_config_change",
                "changedCount": 0,
                "changes": [],
                "truncated": false,
                "error": "无法序列化保存前配置",
            });
        };
        let Ok(after) = serde_json::to_value(after) else {
            return json!({
                "kind": "runtime_config_change",
                "changedCount": 0,
                "changes": [],
                "truncated": false,
                "error": "无法序列化保存后配置",
            });
        };

        let mut changes = Vec::new();
        Self::append_runtime_config_changes("", &before, &after, &mut changes);
        let truncated = changes.len() >= MAX_RUNTIME_CONFIG_AUDIT_CHANGES;
        json!({
            "kind": "runtime_config_change",
            "changedCount": changes.len(),
            "changes": changes,
            "truncated": truncated,
        })
    }

    fn append_runtime_config_changes(
        path: &str,
        before: &Value,
        after: &Value,
        changes: &mut Vec<Value>,
    ) {
        if before == after || changes.len() >= MAX_RUNTIME_CONFIG_AUDIT_CHANGES {
            return;
        }
        if Self::runtime_config_audit_sensitive_path(path) {
            changes.push(json!({
                "path": path,
                "before": "[已隐藏]",
                "after": "[已隐藏]",
                "redacted": true,
            }));
            return;
        }

        match (before, after) {
            (Value::Object(before), Value::Object(after)) => {
                let mut keys = BTreeSet::new();
                keys.extend(before.keys());
                keys.extend(after.keys());
                for key in keys {
                    let child_path = if path.is_empty() {
                        key.to_string()
                    } else {
                        format!("{path}.{key}")
                    };
                    let missing = Value::Null;
                    Self::append_runtime_config_changes(
                        &child_path,
                        before.get(key).unwrap_or(&missing),
                        after.get(key).unwrap_or(&missing),
                        changes,
                    );
                    if changes.len() >= MAX_RUNTIME_CONFIG_AUDIT_CHANGES {
                        return;
                    }
                }
            }
            (Value::Array(before), Value::Array(after)) => {
                changes.push(json!({
                    "path": path,
                    "before": Self::summarize_runtime_config_array(before),
                    "after": Self::summarize_runtime_config_array(after),
                }));
            }
            _ => {
                changes.push(json!({
                    "path": path,
                    "before": Self::summarize_runtime_config_value(before),
                    "after": Self::summarize_runtime_config_value(after),
                }));
            }
        }
    }

    fn runtime_config_audit_sensitive_path(path: &str) -> bool {
        path.split('.')
            .map(|segment| segment.split('[').next().unwrap_or(segment))
            .any(|segment| {
                matches!(
                    segment,
                    "apiKey"
                        | "apiKeys"
                        | "aliyunAccessKeyId"
                        | "aliyunAccessKeySecret"
                        | "adminApiKey"
                        | "countTokensApiKey"
                        | "accessToken"
                        | "apiToken"
                        | "authorization"
                        | "clientSecret"
                        | "kiroApiKey"
                        | "proxyPassword"
                        | "password"
                        | "refreshToken"
                        | "secret"
                        | "token"
                )
            })
    }

    fn summarize_runtime_config_value(value: &Value) -> Value {
        match value {
            Value::String(value) => {
                let truncated: String = value
                    .chars()
                    .take(MAX_RUNTIME_CONFIG_AUDIT_STRING_CHARS)
                    .collect();
                if truncated.chars().count() < value.chars().count() {
                    Value::String(format!("{truncated}…"))
                } else {
                    Value::String(truncated)
                }
            }
            Value::Object(object) => json!({
                "type": "object",
                "keys": object.len(),
            }),
            Value::Array(array) => Self::summarize_runtime_config_array(array),
            value => value.clone(),
        }
    }

    fn summarize_runtime_config_array(array: &[Value]) -> Value {
        let mut summary = serde_json::Map::new();
        summary.insert("count".to_string(), json!(array.len()));
        if array.len() <= MAX_RUNTIME_CONFIG_AUDIT_ARRAY_ITEMS
            && array.iter().all(|item| {
                matches!(
                    item,
                    Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_)
                )
            })
        {
            summary.insert(
                "items".to_string(),
                Value::Array(
                    array
                        .iter()
                        .map(Self::summarize_runtime_config_value)
                        .collect(),
                ),
            );
        }
        Value::Object(summary)
    }

    fn normalize_audit_detail(value: Value) -> Value {
        Self::normalize_audit_value("", value)
    }

    fn normalize_audit_value(path: &str, value: Value) -> Value {
        if Self::runtime_config_audit_sensitive_path(path) {
            return Value::String("[已隐藏]".to_string());
        }
        match value {
            Value::String(value) => {
                let truncated: String = value
                    .chars()
                    .take(MAX_RUNTIME_CONFIG_AUDIT_STRING_CHARS)
                    .collect();
                if truncated.chars().count() < value.chars().count() {
                    Value::String(format!("{truncated}…"))
                } else {
                    Value::String(truncated)
                }
            }
            Value::Array(values) => {
                let count = values.len();
                let item_limit = if path.ends_with("changes") {
                    MAX_RUNTIME_CONFIG_AUDIT_CHANGES
                } else {
                    MAX_RUNTIME_CONFIG_AUDIT_ARRAY_ITEMS
                };
                let items = values
                    .into_iter()
                    .take(item_limit)
                    .enumerate()
                    .map(|(index, item)| {
                        Self::normalize_audit_value(&format!("{path}[{index}]"), item)
                    })
                    .collect::<Vec<_>>();
                if path.ends_with("changes") || count <= item_limit {
                    return Value::Array(items);
                }
                let mut summary = serde_json::Map::new();
                summary.insert("count".to_string(), json!(count));
                summary.insert("items".to_string(), Value::Array(items));
                summary.insert("truncated".to_string(), Value::Bool(true));
                Value::Object(summary)
            }
            Value::Object(values) => {
                let mut normalized = serde_json::Map::new();
                for (key, item) in values.into_iter().take(MAX_RUNTIME_CONFIG_AUDIT_CHANGES) {
                    let child_path = if path.is_empty() {
                        key.clone()
                    } else {
                        format!("{path}.{key}")
                    };
                    normalized.insert(key, Self::normalize_audit_value(&child_path, item));
                }
                Value::Object(normalized)
            }
            value => value,
        }
    }

    pub(super) fn audit(
        &self,
        action: &'static str,
        object_type: &'static str,
        object_id: Option<String>,
        success: bool,
        error_message: Option<String>,
        detail: serde_json::Value,
    ) {
        let detail = Self::normalize_audit_detail(detail);
        let store = self.postgres_store.clone();
        tokio::spawn(async move {
            if let Err(err) = store
                .record_admin_audit_log(
                    "admin-api",
                    action,
                    object_type,
                    object_id.as_deref(),
                    success,
                    error_message.as_deref(),
                    detail,
                )
                .await
            {
                tracing::warn!("写入 Admin 审计日志失败: {}", err);
            }
        });
    }

    /// 获取所有凭据状态
    pub fn get_all_credentials(&self) -> CredentialsStatusResponse {
        let (
            total,
            available,
            current_id,
            global_in_flight_requests,
            queued_requests,
            global_max_concurrent_requests,
            max_queued_requests,
            credentials,
        ) = self.credential_status_items(
            CredentialStatusBuildOptions::WITH_ACCOUNT_INFO_AND_COST_SUMMARY,
        );

        CredentialsStatusResponse {
            total,
            available,
            current_id,
            global_in_flight_requests,
            queued_requests,
            global_max_concurrent_requests,
            max_queued_requests,
            credentials,
        }
    }

    /// 分页获取凭据状态。
    pub fn get_credentials_page(
        &self,
        page: usize,
        limit: usize,
        query: CredentialListQuery,
    ) -> CredentialsPageResponse {
        let page = normalize_page(page);
        let limit = normalize_credentials_limit(limit);
        let (
            total,
            available,
            current_id,
            global_in_flight_requests,
            queued_requests,
            global_max_concurrent_requests,
            max_queued_requests,
            credentials,
        ) = self.credential_status_items(
            CredentialStatusBuildOptions::WITH_ACCOUNT_INFO_AND_COST_SUMMARY,
        );
        let mut filtered: Vec<_> = credentials
            .into_iter()
            .filter(|credential| credential_matches_query(credential, &query))
            .collect();
        sort_credentials_for_admin_display_with_query(&mut filtered, &query);
        let filtered_total = filtered.len();
        let filtered_available = filtered
            .iter()
            .filter(|credential| !credential.disabled)
            .count();
        let total_pages = total_pages(filtered_total, limit);
        let start = page.saturating_sub(1).saturating_mul(limit);
        let credentials = filtered.into_iter().skip(start).take(limit).collect();

        CredentialsPageResponse {
            total,
            available,
            current_id,
            global_in_flight_requests,
            queued_requests,
            global_max_concurrent_requests,
            max_queued_requests,
            page,
            limit,
            total_pages,
            filtered_total,
            filtered_available,
            credentials,
        }
    }

    /// 轻量分页获取凭据基础字段。
    pub fn get_credentials_list(
        &self,
        page: usize,
        limit: usize,
        query: CredentialListQuery,
    ) -> CredentialListResponse {
        let page = normalize_page(page);
        let limit = normalize_credentials_limit(limit);
        if query.runtime_status.is_some()
            || query
                .status
                .as_deref()
                .is_some_and(status_requires_runtime_filter)
        {
            let detailed = self
                .credential_status_items(CredentialStatusBuildOptions {
                    include_account_info: true,
                    include_cost_summary: false,
                })
                .7;
            let matching_ids: HashSet<u64> = detailed
                .iter()
                .filter(|credential| credential_matches_query(credential, &query))
                .map(|credential| credential.id)
                .collect();
            let snapshot = self.token_manager.base_snapshot();
            let default_endpoint = self.token_manager.runtime_config().default_endpoint;
            let mut filtered: Vec<_> = snapshot
                .entries
                .into_iter()
                .filter(|entry| matching_ids.contains(&entry.id))
                .map(|entry| credential_list_item_from_base(entry, &default_endpoint))
                .collect();
            sort_credential_list_items_for_admin_display_with_query(&mut filtered, &query);
            let filtered_total = filtered.len();
            let filtered_available = filtered
                .iter()
                .filter(|credential| !credential.disabled)
                .count();
            let total_pages = total_pages(filtered_total, limit);
            let start = page.saturating_sub(1).saturating_mul(limit);
            let items = filtered.into_iter().skip(start).take(limit).collect();
            return CredentialListResponse {
                page,
                limit,
                total: snapshot.total,
                available: snapshot.available,
                filtered_total,
                filtered_available,
                total_pages,
                items,
            };
        }
        let snapshot = self.token_manager.base_snapshot();
        let default_endpoint = self.token_manager.runtime_config().default_endpoint;
        let mut filtered: Vec<_> = snapshot
            .entries
            .into_iter()
            .map(|entry| credential_list_item_from_base(entry, &default_endpoint))
            .filter(|credential| credential_base_matches_query(credential, &query))
            .collect();
        sort_credential_list_items_for_admin_display_with_query(&mut filtered, &query);
        let filtered_total = filtered.len();
        let filtered_available = filtered
            .iter()
            .filter(|credential| !credential.disabled)
            .count();
        let total_pages = total_pages(filtered_total, limit);
        let start = page.saturating_sub(1).saturating_mul(limit);
        let items = filtered.into_iter().skip(start).take(limit).collect();

        CredentialListResponse {
            page,
            limit,
            total: snapshot.total,
            available: snapshot.available,
            filtered_total,
            filtered_available,
            total_pages,
            items,
        }
    }

    /// 获取凭据数量和全局调度容量概览。
    pub fn get_credentials_summary(&self) -> CredentialSummaryResponse {
        let snapshot = self.token_manager.summary_snapshot();
        let detailed = self
            .credential_status_items(CredentialStatusBuildOptions {
                include_account_info: true,
                include_cost_summary: false,
            })
            .7;
        let quota_exhausted = detailed
            .iter()
            .filter(|credential| is_quota_exhausted(credential))
            .count();
        let account_error = detailed
            .iter()
            .filter(|credential| is_account_error(credential))
            .count();
        let cooling = detailed
            .iter()
            .filter(|credential| is_cooling_account(credential))
            .count();
        let normal = detailed
            .iter()
            .filter(|credential| is_normal_account(credential))
            .count();
        let unavailable = detailed
            .iter()
            .filter(|credential| is_unavailable_account(credential))
            .count();
        CredentialSummaryResponse {
            total: snapshot.total,
            available: snapshot.available,
            disabled: snapshot.total.saturating_sub(snapshot.available),
            current_id: (snapshot.current_id > 0).then_some(snapshot.current_id),
            global_in_flight_requests: snapshot.global_in_flight_requests,
            queued_requests: snapshot.queued_requests,
            global_max_concurrent_requests: snapshot.global_max_concurrent_requests,
            max_queued_requests: snapshot.max_queued_requests,
            updated_at: Utc::now().to_rfc3339(),
            runtime_fresh: snapshot.runtime_fresh,
            schedulable: snapshot.account_states.schedulable,
            cooling_down: snapshot.account_states.cooling_down,
            in_use: snapshot.account_states.in_use,
            failing: snapshot.account_states.failing,
            normal,
            cooling,
            quota_exhausted,
            account_error,
            unavailable,
        }
    }

    pub fn get_credentials_facets(
        &self,
        query: CredentialListQuery,
    ) -> super::types::CredentialFacetsResponse {
        let credentials = self
            .credential_status_items(CredentialStatusBuildOptions {
                include_account_info: true,
                include_cost_summary: false,
            })
            .7;
        credential_filter_facets(&credentials, &query)
    }

    pub fn get_credentials_runtime(&self, ids: &[u64]) -> CredentialRuntimeResponse {
        if ids.is_empty() {
            return CredentialRuntimeResponse {
                items: Vec::new(),
                updated_at: Utc::now().to_rfc3339(),
                fresh: true,
            };
        }

        let snapshot = self.token_manager.runtime_snapshot_for_ids(ids);
        CredentialRuntimeResponse {
            items: snapshot
                .entries
                .into_iter()
                .map(|entry| credential_runtime_item_from_snapshot(entry, snapshot.current_id))
                .collect(),
            updated_at: Utc::now().to_rfc3339(),
            fresh: snapshot.runtime_fresh,
        }
    }

    /// 单个账号的画像快照（只读）：聚合该账号此刻生效的完整客户端画像。
    pub fn get_credential_profile_snapshot(
        &self,
        credential_id: u64,
    ) -> Result<CredentialProfileSnapshot, AdminServiceError> {
        self.token_manager
            .profile_snapshot_for_credential(credential_id)
            .ok_or(AdminServiceError::NotFound { id: credential_id })
    }

    pub fn get_credential_diagnostics(
        &self,
        credential_id: u64,
        page: usize,
        limit: usize,
    ) -> CredentialDiagnosticsResponse {
        let runtime = self
            .token_manager
            .runtime_snapshot_for_ids(&[credential_id])
            .entries
            .into_iter()
            .next()
            .map(|entry| {
                credential_runtime_item_from_snapshot(entry, self.token_manager.current_id())
            });
        let mut result =
            self.usage_recorder
                .query_credential_error_page(credential_id, page, limit);
        self.enrich_usage_record_labels(&mut result.records);
        CredentialDiagnosticsResponse {
            credential_id,
            runtime,
            page: result.page,
            limit: result.limit,
            has_next: result.has_next,
            records: result.records,
            generated_at: Utc::now().to_rfc3339(),
        }
    }

    /// 快照之后本地记录的各账号计量积分，失败时返回空表（估算退化为快照值）。
    fn metering_since_account_info(&self, ids: Option<&[u64]>) -> HashMap<u64, f64> {
        let store = self.postgres_store.clone();
        let ids = ids.map(<[u64]>::to_vec);
        block_on_admin_store(async move {
            store
                .credential_metering_since_account_info(ids.as_deref())
                .await
        })
        .unwrap_or_else(|err| {
            tracing::warn!("汇总额度快照之后的本地积分消耗失败: {}", err);
            HashMap::new()
        })
    }

    pub async fn get_credentials_account_info(
        &self,
        ids: &[u64],
    ) -> CredentialAccountInfoListResponse {
        let (info, metered) = if ids.is_empty() {
            (HashMap::new(), HashMap::new())
        } else {
            let info = match block_on_admin_store({
                let store = self.postgres_store.clone();
                let ids = ids.to_vec();
                async move { store.load_credential_account_info_for_ids(&ids).await }
            }) {
                Ok(info) => info,
                Err(err) => {
                    tracing::warn!("按 ID 加载凭据账号信息失败: {}", err);
                    HashMap::new()
                }
            };
            (info, self.metering_since_account_info(Some(ids)))
        };
        CredentialAccountInfoListResponse {
            items: ids
                .iter()
                .filter_map(|id| {
                    info.get(id).map(|row| {
                        credential_account_info_item_from_row(
                            *id,
                            row,
                            Some(metered.get(id).copied().unwrap_or(0.0)),
                        )
                    })
                })
                .collect(),
            updated_at: Utc::now().to_rfc3339(),
            fresh: true,
        }
    }

    pub fn get_credentials_usage_summary(&self, ids: &[u64]) -> CredentialUsageSummaryResponse {
        let summaries = self.usage_recorder.credential_cost_summary_for_ids(ids);
        CredentialUsageSummaryResponse {
            items: ids
                .iter()
                .filter_map(|id| {
                    summaries.get(id).map(|summary| CredentialUsageSummaryItem {
                        id: *id,
                        estimated_cost_usd: summary.estimated_cost_usd,
                        original_cost_usd: summary.original_cost_usd,
                        kiro_metering_usage: summary.kiro_metering_usage,
                        priced_requests: summary.priced_requests,
                        unpriced_requests: summary.unpriced_requests,
                    })
                })
                .collect(),
            updated_at: Utc::now().to_rfc3339(),
            fresh: true,
        }
    }

    pub async fn get_credential_credit_summary(
        &self,
    ) -> Result<CredentialCreditSummaryResponse, AdminServiceError> {
        let account_info = self
            .postgres_store
            .load_credential_account_info()
            .await
            .map_err(|e| AdminServiceError::InternalError(e.to_string()))?;
        let credentials = self.token_manager.base_snapshot().entries;

        let total_credentials = credentials.len();
        let enabled_credentials = credentials
            .iter()
            .filter(|credential| !credential.disabled)
            .count();
        let disabled_credentials = total_credentials.saturating_sub(enabled_credentials);
        let mut total_credit_limit = 0.0;
        let mut total_credit_remaining = 0.0;
        let mut total_estimated_credit_remaining = 0.0;
        let mut enabled_estimated_credit_remaining = 0.0;
        let mut total_current_usage = 0.0;
        let mut enabled_credit_limit = 0.0;
        let mut enabled_credit_remaining = 0.0;
        let mut disabled_credit_limit = 0.0;
        let mut disabled_credit_remaining = 0.0;
        let mut total_estimated_cost_usd = 0.0;
        let mut total_original_cost_usd = 0.0;
        let mut enabled_estimated_cost_usd = 0.0;
        let mut enabled_original_cost_usd = 0.0;
        let mut disabled_estimated_cost_usd = 0.0;
        let mut disabled_original_cost_usd = 0.0;
        let mut last_checked_at: Option<String> = None;
        let credential_ids: Vec<u64> = credentials.iter().map(|credential| credential.id).collect();
        let cost_summaries = self
            .usage_recorder
            .credential_cost_summary_for_ids(&credential_ids);
        let metered = self.metering_since_account_info(None);

        for credential in &credentials {
            if let Some(summary) = cost_summaries.get(&credential.id) {
                total_estimated_cost_usd += summary.estimated_cost_usd;
                total_original_cost_usd += summary.original_cost_usd;
                if credential.disabled {
                    disabled_estimated_cost_usd += summary.estimated_cost_usd;
                    disabled_original_cost_usd += summary.original_cost_usd;
                } else {
                    enabled_estimated_cost_usd += summary.estimated_cost_usd;
                    enabled_original_cost_usd += summary.original_cost_usd;
                }
            }

            let Some(info) = account_info.get(&credential.id).map(|row| {
                account_info_from_row_with_metering(
                    row,
                    Some(metered.get(&credential.id).copied().unwrap_or(0.0)),
                )
            }) else {
                continue;
            };
            let estimated_remaining = info.estimated_remaining.unwrap_or(info.credit_remaining);
            total_credit_limit += info.credit_limit;
            total_credit_remaining += info.credit_remaining;
            total_estimated_credit_remaining += estimated_remaining;
            total_current_usage += info.current_usage;
            if credential.disabled {
                disabled_credit_limit += info.credit_limit;
                disabled_credit_remaining += info.credit_remaining;
            } else {
                enabled_credit_limit += info.credit_limit;
                enabled_credit_remaining += info.credit_remaining;
                enabled_estimated_credit_remaining += estimated_remaining;
            }
            if last_checked_at
                .as_ref()
                .map(|current| info.checked_at > *current)
                .unwrap_or(true)
            {
                last_checked_at = Some(info.checked_at.clone());
            }
        }

        Ok(CredentialCreditSummaryResponse {
            total_credentials,
            enabled_credentials,
            disabled_credentials,
            total_credit_limit,
            total_credit_remaining,
            total_current_usage,
            enabled_credit_limit,
            enabled_credit_remaining,
            disabled_credit_limit,
            disabled_credit_remaining,
            total_estimated_credit_remaining,
            enabled_estimated_credit_remaining,
            total_estimated_cost_usd,
            total_original_cost_usd,
            enabled_estimated_cost_usd,
            enabled_original_cost_usd,
            disabled_estimated_cost_usd,
            disabled_original_cost_usd,
            last_checked_at,
        })
    }

    fn credential_status_items(
        &self,
        options: CredentialStatusBuildOptions,
    ) -> (
        usize,
        usize,
        u64,
        u32,
        u32,
        u32,
        u32,
        Vec<CredentialStatusItem>,
    ) {
        let snapshot = self.token_manager.snapshot();
        let default_endpoint = self.token_manager.runtime_config().default_endpoint;
        let cost_summary = options
            .include_cost_summary
            .then(|| self.usage_recorder.credential_cost_summary());
        let account_info = if options.include_account_info {
            match block_on_admin_store({
                let store = self.postgres_store.clone();
                async move { store.load_credential_account_info().await }
            }) {
                Ok(info) => Some(info),
                Err(err) => {
                    tracing::warn!("加载凭据账号信息快照失败: {}", err);
                    None
                }
            }
        } else {
            None
        };

        let mut credentials: Vec<CredentialStatusItem> = snapshot
            .entries
            .into_iter()
            .map(|entry| {
                let cost = cost_summary
                    .as_ref()
                    .and_then(|summary| summary.get(&entry.id).copied())
                    .unwrap_or_default();
                let info = account_info
                    .as_ref()
                    .and_then(|info| info.get(&entry.id))
                    .map(account_info_from_row);
                let mut item = credential_status_item_from_snapshot(
                    entry,
                    &default_endpoint,
                    snapshot.current_id,
                );
                item.account_info = info;
                item.estimated_cost_usd = cost.estimated_cost_usd;
                item.kiro_metering_usage = cost.kiro_metering_usage;
                item.priced_requests = cost.priced_requests;
                item.unpriced_requests = cost.unpriced_requests;
                item
            })
            .collect();

        sort_credentials_for_admin_display(&mut credentials);

        (
            snapshot.total,
            snapshot.available,
            snapshot.current_id,
            snapshot.global_in_flight_requests,
            snapshot.queued_requests,
            snapshot.global_max_concurrent_requests,
            snapshot.max_queued_requests,
            credentials,
        )
    }

    /// 设置凭据禁用状态
    pub async fn set_disabled(&self, id: u64, disabled: bool) -> Result<(), AdminServiceError> {
        let current_id = self.token_manager.current_id();

        self.token_manager
            .set_disabled(id, disabled)
            .map_err(|e| self.classify_error(e, id))?;
        self.invalidate_balance_cache(id);
        if disabled {
            self.prompt_cache.clear_credential(id);
            self.prompt_cache_creation_controller.clear_credential(id);
        }
        if let Some(slot_pool) = self.slot_pool.as_ref()
            && slot_pool.is_enabled()
            && let Err(error) = slot_pool.reconcile_credential(id).await
        {
            tracing::warn!(
                credential_id = id,
                disabled,
                error = %error,
                "凭据禁用状态变化后同步槽位失败"
            );
        }

        // 只有禁用的是当前凭据时才尝试切换到下一个
        if disabled && id == current_id {
            let _ = self.token_manager.switch_to_next();
        }
        let (kind, reason_label) = if disabled {
            (AccountEventKind::ManualDisabled, "手动禁用")
        } else {
            (AccountEventKind::ManualEnabled, "手动启用")
        };
        self.audit_account_change(
            "set_credential_disabled",
            kind,
            AccountSource::Local,
            id,
            self.token_manager.credential_label_for_audit(id),
            reason_label,
            json!({ "disabled": disabled }),
        );
        Ok(())
    }

    /// 设置凭据优先级
    pub fn set_priority(&self, id: u64, priority: u32) -> Result<(), AdminServiceError> {
        self.token_manager
            .set_priority(id, priority)
            .map_err(|e| self.classify_error(e, id))?;
        self.invalidate_balance_cache(id);
        self.audit(
            "set_credential_priority",
            "credential",
            Some(id.to_string()),
            true,
            None,
            json!({ "priority": priority }),
        );
        Ok(())
    }

    /// 设置凭据 Fast 值（0 表示关闭）
    pub fn set_credential_fast(&self, id: u64, fast: u32) -> Result<(), AdminServiceError> {
        self.token_manager
            .set_credential_fast(id, fast)
            .map_err(|e| self.classify_error(e, id))?;
        self.audit(
            "set_credential_fast",
            "credential",
            Some(id.to_string()),
            true,
            None,
            json!({ "fast": fast }),
        );
        Ok(())
    }

    /// 设置单账号 VM 槽位开关。
    pub async fn set_credential_vm_enabled(
        &self,
        id: u64,
        enabled: bool,
    ) -> Result<SetCredentialVmEnabledResponse, AdminServiceError> {
        self.token_manager
            .set_credential_vm_enabled(id, enabled)
            .map_err(|e| self.classify_error(e, id))?;
        let warning = self.apply_vm_slot_toggle(id, enabled).await;
        let slot = match self.slot_pool.as_ref() {
            Some(pool) if pool.is_enabled() => pool.slot_record(id).await.ok().flatten(),
            _ => None,
        };
        self.audit(
            "set_credential_vm_enabled",
            "credential",
            Some(id.to_string()),
            warning.is_none(),
            warning.clone(),
            json!({ "vmEnabled": enabled }),
        );
        Ok(SetCredentialVmEnabledResponse {
            success: true,
            credential_id: id,
            vm_enabled: enabled,
            slot,
            warning,
        })
    }

    async fn apply_vm_slot_toggle(&self, id: u64, enabled: bool) -> Option<String> {
        let pool = self.slot_pool.as_ref()?;
        if !pool.is_enabled() {
            return None;
        }
        if enabled {
            pool.enable_vm_for_credential(id)
                .await
                .err()
                .map(|error| format!("开启 VM 槽位失败: {error}"))
        } else {
            pool.disable_vm_for_credential(id)
                .await
                .err()
                .map(|error| format!("关闭 VM 槽位失败: {error}"))
        }
    }

    /// 设置账号路由调度规则
    pub fn set_credential_route_policy(
        &self,
        id: u64,
        req: SetCredentialRoutePolicyRequest,
    ) -> Result<(), AdminServiceError> {
        let (route_mode, route_rules) = validated_credential_route_policy(req)?;
        self.token_manager
            .set_credential_route_policy(id, route_mode, route_rules.clone())
            .map_err(|e| self.classify_error(e, id))?;
        self.audit(
            "set_credential_route_policy",
            "credential",
            Some(id.to_string()),
            true,
            None,
            json!({ "routeMode": route_mode.as_str(), "routeRules": route_rules }),
        );
        Ok(())
    }

    /// 设置凭据级最大并发覆盖
    pub fn set_credential_concurrency(
        &self,
        id: u64,
        req: SetCredentialConcurrencyRequest,
    ) -> Result<(), AdminServiceError> {
        self.token_manager
            .set_credential_max_concurrent_requests(id, req.max_concurrent_requests)
            .map_err(|e| self.classify_error(e, id))?;
        self.audit(
            "set_credential_concurrency",
            "credential",
            Some(id.to_string()),
            true,
            None,
            json!({ "maxConcurrentRequests": req.max_concurrent_requests }),
        );
        Ok(())
    }

    /// 设置凭据级 RPM 覆盖
    pub fn set_credential_rpm(
        &self,
        id: u64,
        req: SetCredentialRpmRequest,
    ) -> Result<(), AdminServiceError> {
        self.token_manager
            .set_credential_rpm(id, req.rpm)
            .map_err(|e| self.classify_error(e, id))?;
        self.audit(
            "set_credential_rpm",
            "credential",
            Some(id.to_string()),
            true,
            None,
            json!({ "rpm": req.rpm }),
        );
        Ok(())
    }

    /// 设置 429 临时风控自动禁用开关
    pub fn set_credential_rate_limit_auto_disable(
        &self,
        id: u64,
        req: SetCredentialRateLimitAutoDisableRequest,
    ) -> Result<(), AdminServiceError> {
        self.token_manager
            .set_credential_rate_limit_auto_disable(id, req.enabled)
            .map_err(|e| self.classify_error(e, id))?;
        self.audit(
            "set_credential_rate_limit_auto_disable",
            "credential",
            Some(id.to_string()),
            true,
            None,
            json!({ "enabled": req.enabled }),
        );
        Ok(())
    }

    /// 设置凭据支持模型列表。空列表表示不限制模型调度。
    pub fn set_credential_supported_models(
        &self,
        id: u64,
        req: SetSupportedModelsRequest,
    ) -> Result<SupportedModelsResponse, AdminServiceError> {
        let supported_models = self
            .token_manager
            .set_credential_model_filter(id, req.model_filter_mode, req.supported_models)
            .map_err(|e| self.classify_error(e, id))?;
        self.audit(
            "set_credential_supported_models",
            "credential",
            Some(id.to_string()),
            true,
            None,
            json!({ "supportedModels": supported_models.clone() }),
        );
        Ok(SupportedModelsResponse {
            count: supported_models.len(),
            model_filter_mode: self
                .token_manager
                .credential_model_filter_mode(id)
                .map_err(|e| self.classify_error(e, id))?,
            supported_models,
        })
    }

    /// 使用指定凭据调用上游模型列表接口，并写回该凭据的支持模型列表。
    pub async fn sync_credential_supported_models(
        &self,
        id: u64,
    ) -> Result<SupportedModelsResponse, AdminServiceError> {
        let review = self.token_manager.model_sync_snapshot(id);
        let models = self.discover_credential_model_ids(id).await?;
        let supported_models = Self::normalize_discovered_supported_models(models.clone());
        let supported_models = if let Some(review) = review {
            // The explicit filter, catalog and any confirmed disable share one CAS.
            if !self
                .token_manager
                .apply_model_access_review(review, models)
                .await
                .map_err(|e| self.classify_error(e, id))?
            {
                return Err(AdminServiceError::InvalidCredential(format!(
                    "账号 #{id} 已变更，请重新同步模型"
                )));
            }
            supported_models
        } else {
            self.token_manager
                .set_credential_model_filter(
                    id,
                    Some(crate::model::model_support::ModelFilterMode::Allowlist),
                    supported_models,
                )
                .map_err(|e| self.classify_error(e, id))?
        };
        self.audit(
            "sync_credential_supported_models",
            "credential",
            Some(id.to_string()),
            true,
            None,
            json!({ "supportedModels": supported_models.clone() }),
        );
        Ok(SupportedModelsResponse {
            count: supported_models.len(),
            model_filter_mode: crate::model::model_support::ModelFilterMode::Allowlist,
            supported_models,
        })
    }

    /// 使用指定凭据调用上游模型列表接口，只返回可编辑建议，不写回。
    pub async fn discover_credential_supported_models(
        &self,
        id: u64,
    ) -> Result<SupportedModelsResponse, AdminServiceError> {
        let supported_models = Self::normalize_discovered_supported_models(
            self.discover_credential_model_ids(id).await?,
        );
        Ok(SupportedModelsResponse {
            count: supported_models.len(),
            model_filter_mode: crate::model::model_support::ModelFilterMode::Allowlist,
            supported_models,
        })
    }

    async fn discover_credential_model_ids(
        &self,
        id: u64,
    ) -> Result<Vec<String>, AdminServiceError> {
        let models = self
            .kiro_provider
            .list_available_models_for_credential(id)
            .await
            .map_err(|err| {
                AdminServiceError::InvalidCredential(format!(
                    "同步账号 #{} 支持模型失败: {}",
                    id, err
                ))
            })?;
        Ok(models.into_iter().map(|model| model.model_id).collect())
    }

    fn normalize_discovered_supported_models(model_ids: Vec<String>) -> Vec<String> {
        normalize_supported_models(model_ids)
    }

    fn normalize_external_pool_supported_models(model_ids: Vec<String>) -> Vec<String> {
        normalize_supported_models(model_ids)
    }

    async fn discover_supported_models_for_external_credential(
        &self,
        credential: KiroCredentials,
    ) -> anyhow::Result<Vec<String>> {
        let models = self
            .kiro_provider
            .list_available_models_for_external_credentials(credential)
            .await
            .map_err(|err| anyhow::anyhow!("API Key 模型发现失败: {}", err))?;
        Ok(Self::normalize_discovered_supported_models(
            models
                .into_iter()
                .map(|model| model.model_id)
                .collect::<Vec<_>>(),
        ))
    }

    pub fn set_credential_regions(
        &self,
        id: u64,
        req: SetCredentialRegionsRequest,
    ) -> Result<(), AdminServiceError> {
        let region = normalize_optional_update(req.region);
        let auth_region = normalize_optional_update(req.auth_region);
        let api_region = normalize_optional_update(req.api_region);
        self.token_manager
            .set_credential_regions(id, region.clone(), auth_region.clone(), api_region.clone())
            .map_err(|e| self.classify_error(e, id))?;
        self.invalidate_balance_cache(id);
        self.audit(
            "set_credential_regions",
            "credential",
            Some(id.to_string()),
            true,
            None,
            json!({
                "region": region,
                "authRegion": auth_region,
                "apiRegion": api_region,
            }),
        );
        Ok(())
    }

    /// 重置失败计数并重新启用
    pub fn reset_and_enable(&self, id: u64) -> Result<(), AdminServiceError> {
        self.token_manager
            .reset_and_enable(id)
            .map_err(|e| self.classify_error(e, id))?;
        self.invalidate_balance_cache(id);
        self.audit_account_change(
            "reset_credential",
            AccountEventKind::ManualEnabled,
            AccountSource::Local,
            id,
            self.token_manager.credential_label_for_audit(id),
            "重置并启用",
            json!({}),
        );
        Ok(())
    }

    /// 获取凭据账号信息（带缓存）。force=true 时绕过 Redis 缓存，适合订阅复查。
    pub async fn get_account_info(
        &self,
        id: u64,
        force: bool,
    ) -> Result<BalanceResponse, AdminServiceError> {
        // 账号 email 不在 credential_account_info 快照中。若本地尚未补齐 email，
        // 即使额度缓存仍新鲜，也必须回源一次，让同一条 getUsageLimits 响应补齐
        // subscription、usage 和 userInfo.email。
        let email_missing = self
            .token_manager
            .base_snapshot()
            .entries
            .into_iter()
            .find(|entry| entry.id == id)
            .and_then(|entry| entry.email)
            .is_none_or(|email| email.trim().is_empty());
        if !force && !email_missing {
            if let Some(redis) = self.observability_redis_store.as_ref() {
                if let Ok(Some(cached)) =
                    redis.get_json::<CachedBalance>(balance_cache_key(id)).await
                {
                    let now = Utc::now().timestamp() as f64;
                    if (now - cached.cached_at) < BALANCE_CACHE_TTL_SECS as f64 {
                        tracing::debug!("凭据 #{} 账号信息命中 Redis 缓存", id);
                        let cached_data = normalize_balance_credit_snapshot(&cached.data);
                        self.save_account_info_snapshot(&cached_data).await?;
                        return Ok(cached_data);
                    }
                }
            }
        }

        // 缓存未命中或已过期，从上游获取
        let balance = normalize_balance_credit_snapshot(&self.fetch_balance(id).await?);
        self.save_account_info_snapshot(&balance).await?;

        let cached = CachedBalance {
            cached_at: Utc::now().timestamp() as f64,
            data: balance.clone(),
        };
        if let Some(redis) = self.observability_redis_store.as_ref() {
            if let Err(err) = redis
                .set_json(
                    balance_cache_key(id),
                    &cached,
                    BALANCE_CACHE_TTL_SECS as usize,
                )
                .await
            {
                tracing::warn!("保存 observability Redis 账号信息缓存失败: {}", err);
            }
        }

        Ok(balance)
    }

    /// 兼容旧调用名。
    pub async fn get_balance(&self, id: u64) -> Result<BalanceResponse, AdminServiceError> {
        self.get_account_info(id, false).await
    }

    /// 批量补全或重新识别 IdC / External IdP 账号的 profileArn。
    pub async fn sync_credentials_profile_arn(
        &self,
        req: SyncProfileArnRequest,
    ) -> Result<ProfileArnSyncResponse, AdminServiceError> {
        let mut ids = req.ids;
        ids.sort_unstable();
        ids.dedup();
        if ids.is_empty() {
            return Err(AdminServiceError::InvalidCredential(
                "请至少选择一个凭据".to_string(),
            ));
        }
        if ids.len() > MAX_CREDENTIALS_PAGE_LIMIT {
            return Err(AdminServiceError::InvalidCredential(format!(
                "单次最多处理 {} 个凭据",
                MAX_CREDENTIALS_PAGE_LIMIT
            )));
        }
        let concurrency =
            effective_credential_info_refresh_concurrency(&self.token_manager.runtime_config());
        let labels = self.credential_lookup();
        let snapshot = self.token_manager.base_snapshot();
        let mut items = stream::iter(ids.into_iter().map(|id| {
            let email = labels.get(&id).and_then(|item| item.email.clone());
            let before = snapshot
                .entries
                .iter()
                .find(|entry| entry.id == id)
                .map(|entry| (entry.auth_method.clone(), entry.has_profile_arn));
            async move {
                let item = |status, profile_kind, error| ProfileArnSyncItem {
                    id,
                    email: email.clone(),
                    status,
                    profile_kind,
                    error,
                };
                let Some((auth_method, had_profile_arn)) = before else {
                    return item("failed", None, Some(format!("凭据不存在: {id}")));
                };
                let auth_method = auth_method.unwrap_or_default();
                if !matches!(auth_method.as_str(), "idc" | "external_idp") {
                    return item(
                        "skipped",
                        None,
                        Some("该认证类型不使用 profileArn 发现".to_string()),
                    );
                }
                if req.mode == ProfileArnSyncMode::Fill && had_profile_arn {
                    return item("skipped", None, None);
                }
                let previous = self.token_manager.credential_profile_arn(id);
                let result = match req.mode {
                    ProfileArnSyncMode::Fill => self
                        .kiro_provider
                        .ensure_profile_arn_for_credential(id)
                        .await
                        .map(|()| self.token_manager.credential_profile_arn(id)),
                    ProfileArnSyncMode::Rediscover => self
                        .kiro_provider
                        .rediscover_profile_arn_for_credential(id)
                        .await
                        .map(|discovered| discovered.or_else(|| previous.clone())),
                };
                match result {
                    Ok(current) => {
                        let kind = current.as_deref().map(|arn| {
                            if crate::kiro::protocol::is_placeholder_profile_arn(arn) {
                                "builder_id"
                            } else {
                                "organization"
                            }
                        });
                        if current.is_none() {
                            item(
                                "failed",
                                Some("none"),
                                Some("上游没有返回可用的 profileArn".to_string()),
                            )
                        } else if current == previous {
                            item("unchanged", kind, None)
                        } else {
                            self.invalidate_balance_cache(id);
                            item("updated", kind, None)
                        }
                    }
                    Err(error) => item("failed", None, Some(error.to_string())),
                }
            }
        }))
        .buffer_unordered(concurrency)
        .collect::<Vec<_>>()
        .await;
        items.sort_unstable_by_key(|item| item.id);
        let count = |status: &str| items.iter().filter(|item| item.status == status).count();
        let response = ProfileArnSyncResponse {
            total: items.len(),
            updated: count("updated"),
            unchanged: count("unchanged"),
            skipped: count("skipped"),
            failed: count("failed"),
            items,
        };
        self.audit(
            "sync_credentials_profile_arn",
            "credential",
            None,
            response.failed == 0,
            None,
            json!({
                "mode": format!("{:?}", req.mode),
                "total": response.total,
                "updated": response.updated,
                "failed": response.failed,
            }),
        );
        Ok(response)
    }

    pub async fn refresh_credentials_info(
        &self,
        req: RefreshCredentialInfoRequest,
    ) -> Result<CredentialInfoRefreshResponse, AdminServiceError> {
        let mut ids = req.ids;
        ids.sort_unstable();
        ids.dedup();
        if ids.is_empty() {
            return Err(AdminServiceError::InvalidCredential(
                "请至少选择一个凭据".to_string(),
            ));
        }
        if ids.len() > MAX_CREDENTIALS_PAGE_LIMIT {
            return Err(AdminServiceError::InvalidCredential(format!(
                "单次最多查询 {} 个凭据",
                MAX_CREDENTIALS_PAGE_LIMIT
            )));
        }

        let deadline = tokio::time::Instant::now() + CREDENTIAL_INFO_REFRESH_TOTAL_BUDGET;
        let concurrency =
            effective_credential_info_refresh_concurrency(&self.token_manager.runtime_config());
        let labels = self.credential_lookup();
        let mut items = stream::iter(ids.into_iter().map(|id| {
            let label = labels.get(&id).cloned();
            async move {
                let (result, _) =
                    retry_local_rate_limited(deadline, || self.get_account_info(id, req.force))
                        .await;
                match result {
                    Ok(info) => CredentialInfoRefreshItem {
                        id,
                        email: label.as_ref().and_then(|item| item.email.clone()),
                        disabled: label.as_ref().map(|item| item.disabled).unwrap_or(false),
                        ok: true,
                        info: Some(info),
                        error: None,
                    },
                    Err(err) => CredentialInfoRefreshItem {
                        id,
                        email: label.as_ref().and_then(|item| item.email.clone()),
                        disabled: label.as_ref().map(|item| item.disabled).unwrap_or(false),
                        ok: false,
                        info: None,
                        error: Some(err.to_string()),
                    },
                }
            }
        }))
        .buffer_unordered(concurrency)
        .collect::<Vec<_>>()
        .await;
        items.sort_unstable_by_key(|item| item.id);
        let total = items.len();
        let success = items.iter().filter(|item| item.ok).count();
        Ok(CredentialInfoRefreshResponse {
            total,
            success,
            failed: total.saturating_sub(success),
            items,
        })
    }

    /// 使用指定凭据发起一次模型调用测试。
    pub async fn test_credential(
        &self,
        id: u64,
        req: TestCredentialRequest,
    ) -> Result<TestCredentialResponse, AdminServiceError> {
        let prompt = req
            .prompt
            .unwrap_or_else(|| DEFAULT_VALIDATION_TEST_PROMPT.to_string());
        let (model, model_id, prompt, request_body) =
            self.build_model_test_request(&req.model, &prompt)?;

        let started_at = std::time::Instant::now();
        let api_response = self
            .kiro_provider
            .call_api_with_credential(id, &request_body)
            .await
            .map_err(|e| self.classify_test_error(e, id))?;
        let credential_id = api_response.credential_id();
        let response_text = self.read_model_test_response(api_response).await?;

        Ok(TestCredentialResponse {
            success: true,
            credential_id,
            model,
            model_id,
            prompt,
            response: response_text,
            duration_ms: started_at.elapsed().as_millis() as u64,
        })
    }

    /// Reads a model test reply within the size and time limits and returns its text.
    async fn read_model_test_response(
        &self,
        api_response: crate::kiro::provider::KiroApiResponse,
    ) -> Result<String, AdminServiceError> {
        let runtime_config = self.token_manager.runtime_config();
        let (response, completion) = api_response.into_parts();
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .map(str::to_string);
        let body_bytes = match response_bytes_with_limit_and_body_timeout(
            response,
            runtime_config.kiro_upstream_response_timeout_secs,
            ADMIN_MODEL_TEST_RESPONSE_MAX_BYTES,
        )
        .await
        {
            Ok(bytes) => bytes,
            Err(e) => {
                completion.release();
                return Err(AdminServiceError::UpstreamError(format!(
                    "读取测试响应失败: {}",
                    e
                )));
            }
        };
        let response_text = parse_model_test_response(&body_bytes, content_type.as_deref())?;
        completion.release();
        Ok(response_text)
    }

    /// The model test request for an inventory account, with the pool test's default prompt:
    /// (model, model id, prompt, body).
    pub(super) fn inventory_model_test_request(
        &self,
        model: &str,
        prompt: Option<&str>,
    ) -> Result<(String, String, String, String), AdminServiceError> {
        self.build_model_test_request(model, prompt.unwrap_or(DEFAULT_VALIDATION_TEST_PROMPT))
    }

    /// Sends a model test for an inventory account with a context built outside the pool and
    /// returns the reply text.
    pub(super) async fn inventory_call_model_test(
        &self,
        ctx: crate::kiro::token_manager::CallContext,
        request_body: &str,
        label: String,
    ) -> Result<String, AdminServiceError> {
        let api_response = self
            .kiro_provider
            .call_api_with_detached_context(ctx, request_body, label)
            .await
            .map_err(|e| AdminServiceError::UpstreamError(format!("测试调用失败: {e}")))?;
        self.read_model_test_response(api_response).await
    }

    fn build_model_test_request(
        &self,
        model: &str,
        prompt: &str,
    ) -> Result<(String, String, String, String), AdminServiceError> {
        let model = model.trim();
        if model.is_empty() {
            return Err(AdminServiceError::InvalidCredential(
                "请选择测试模型".to_string(),
            ));
        }
        let prompt = prompt.trim();
        if prompt.is_empty() {
            return Err(AdminServiceError::InvalidCredential(
                "测试消息不能为空".to_string(),
            ));
        }

        let runtime_config = self.token_manager.runtime_config();
        let model_resolution = self
            .model_capabilities
            .resolve_model_with_subscription_catalog(
                model,
                runtime_config.model_resolution_mode,
                &runtime_config.model_mapping,
                &runtime_config.subscription_model_lists,
            );
        if model_resolution.source == ModelResolutionSource::Unsupported {
            return Err(AdminServiceError::InvalidCredential(format!(
                "不支持的测试模型: {}",
                model
            )));
        }
        let model_id = model_resolution.upstream_model.clone().ok_or_else(|| {
            AdminServiceError::InvalidCredential(format!("不支持的测试模型: {}", model))
        })?;

        let conversation_id = uuid::Uuid::new_v4().to_string();
        let agent_continuation_id = uuid::Uuid::new_v4().to_string();
        let wire_model_id = model_resolution
            .wire_model_id
            .unwrap_or_else(|| crate::model::model_identity::legacy_kiro_wire_model_id(&model_id));
        let user_input = UserInputMessage::new(prompt, &wire_model_id).with_origin("AI_EDITOR");
        let conversation_state = ConversationState::new(conversation_id)
            .with_agent_continuation_id(agent_continuation_id)
            .with_agent_task_type("vibe")
            .with_chat_trigger_type("MANUAL")
            .with_current_message(CurrentMessage::new(user_input));
        let kiro_request = KiroRequest {
            conversation_state,
            profile_arn: None,
            additional_model_request_fields: None,
            tool_cache_point_insert_after: Vec::new(),
            cache_point_plan_recording_enabled: true,
        };
        let request_body = serde_json::to_string(&kiro_request)
            .map_err(|e| AdminServiceError::InternalError(format!("序列化测试请求失败: {}", e)))?;
        Ok((
            normalize_model_id(model),
            model_id,
            prompt.to_string(),
            request_body,
        ))
    }

    /// 从上游获取账号信息（无缓存）
    async fn fetch_balance(&self, id: u64) -> Result<BalanceResponse, AdminServiceError> {
        // 额度查询不经过 provider 的请求前补全；组织 IdC 先查出真实 profileArn，
        // 否则只能带 Builder ID 占位去查而被拒。已有 ARN 或已确认的账号直接跳过。
        if let Err(error) = self
            .kiro_provider
            .ensure_profile_arn_for_credential(id)
            .await
        {
            tracing::debug!(
                credential_id = id,
                "额度查询前补全 profileArn 失败: {}",
                error
            );
        }
        let usage = self
            .token_manager
            .get_usage_limits_for(id)
            .await
            .map_err(|e| self.classify_balance_error(e, id))?;

        Ok(balance_response_from_usage(id, usage))
    }

    pub async fn set_credential_overage(
        &self,
        id: u64,
        req: SetCredentialOverageRequest,
    ) -> Result<BalanceResponse, AdminServiceError> {
        let usage = self
            .token_manager
            .set_overage_status_for(id, req.enabled)
            .await
            .map_err(|e| self.classify_balance_error(e, id))?;
        let balance = balance_response_from_usage(id, usage);
        self.save_account_info_snapshot(&balance).await?;
        self.invalidate_balance_cache(id);
        Ok(balance)
    }

    async fn save_account_info_snapshot(
        &self,
        balance: &BalanceResponse,
    ) -> Result<(), AdminServiceError> {
        let balance = normalize_balance_credit_snapshot(balance);
        let info = CredentialAccountInfoRow {
            subscription_title: balance.subscription_title.clone(),
            current_usage: balance.current_usage,
            usage_limit: balance.usage_limit,
            remaining: balance.remaining,
            usage_percentage: balance.usage_percentage,
            credit_limit: balance.credit_limit,
            credit_remaining: balance.credit_remaining,
            credit_base: balance.credit_base,
            credit_bonus: balance.credit_bonus,
            overage_status: balance.overage_status.clone(),
            overage_capability: balance.overage_capability.clone(),
            overage_cap: balance.overage_cap,
            overage_rate: balance.overage_rate,
            current_overages: balance.current_overages,
            next_reset_at: balance.next_reset_at,
            checked_at: balance.checked_at.clone(),
        };
        let previous = match self
            .postgres_store
            .save_credential_account_info_returning_previous(balance.id, &info)
            .await
        {
            Ok(previous) => previous,
            Err(err) => {
                let message = format!("保存凭据账号信息快照失败: {}", err);
                tracing::warn!(credential_id = balance.id, "{}", message);
                return Err(AdminServiceError::InternalError(message));
            }
        };
        self.token_manager.record_account_quota_transition(
            balance.id,
            previous,
            &info,
            "account_info_query",
        );
        let _ = self
            .token_manager
            .apply_account_info_snapshot_for_credential(balance.id, &info);
        Ok(())
    }

    /// 添加新凭据
    pub async fn add_credential(
        &self,
        req: AddCredentialRequest,
    ) -> Result<AddCredentialResponse, AdminServiceError> {
        let auto_discover_supported_models = single_add_auto_discover_supported_models(&req);
        self.add_credential_with_model_discovery(req, auto_discover_supported_models)
            .await
    }

    fn credential_email_and_is_api_key(
        &self,
        id: u64,
    ) -> Result<(Option<String>, bool), AdminServiceError> {
        let entry = self
            .token_manager
            .base_snapshot()
            .entries
            .into_iter()
            .find(|entry| entry.id == id)
            .ok_or(AdminServiceError::NotFound { id })?;
        Ok((
            entry.email,
            entry.api_key_hash.is_some()
                || entry
                    .auth_method
                    .as_deref()
                    .is_some_and(|method| method.eq_ignore_ascii_case("api_key")),
        ))
    }

    async fn create_kiro_api_key_item(
        &self,
        credential_id: u64,
        label: String,
        email: Option<String>,
    ) -> Result<CreateKiroApiKeyItem, AdminServiceError> {
        if label.trim().is_empty() || label.trim().chars().count() > 64 {
            return Err(AdminServiceError::InvalidCredential(
                "密钥名称须为 1–64 个字符".to_string(),
            ));
        }
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            crate::storage::kiro_api_keys::check_available(self.postgres_store.pool()),
        )
        .await
        .map_err(|_| {
            AdminServiceError::InternalError("官方 Key 存储不可用，未发起创建".to_string())
        })?
        .map_err(|_| {
            AdminServiceError::InternalError("官方 Key 存储不可用，未发起创建".to_string())
        })?;
        let created = self
            .kiro_provider
            .create_kiro_api_key_for_credential(credential_id, &label)
            .await
            .map_err(|error| AdminServiceError::UpstreamError(error.to_string()))?;
        let key = crate::storage::kiro_api_keys::StoredKiroApiKey {
            credential_id,
            key_id: created.key_id,
            api_key: created.api_key,
            label: created.label,
            key_prefix: created.key_prefix,
            region: created.region,
            profile_arn: created.profile_arn,
            created_at: created.created_at,
        };
        Ok(self.persist_kiro_api_key_result(key, email).await)
    }

    async fn persist_kiro_api_key_result(
        &self,
        key: crate::storage::kiro_api_keys::StoredKiroApiKey,
        email: Option<String>,
    ) -> CreateKiroApiKeyItem {
        let saved = if key.key_id.trim().is_empty() {
            false
        } else {
            matches!(
                tokio::time::timeout(
                    std::time::Duration::from_secs(5),
                    crate::storage::kiro_api_keys::save(self.postgres_store.pool(), &key)
                )
                .await,
                Ok(Ok(()))
            )
        };
        let warning = if saved {
            None
        } else {
            Some(if key.key_id.trim().is_empty() {
                "官方 Key 已创建，但上游缺少 Key ID，无法保存管理；请立即导出，并在官方控制台管理删除".to_string()
            } else {
                "官方 Key 已创建但保存失败；请立即导出或重试保存，勿重复创建".to_string()
            })
        };
        CreateKiroApiKeyItem {
            key,
            email,
            persisted: saved,
            warning,
        }
    }

    pub async fn save_kiro_api_key(
        &self,
        key: crate::storage::kiro_api_keys::StoredKiroApiKey,
    ) -> Result<CreateKiroApiKeyItem, AdminServiceError> {
        let (email, is_key) = self.credential_email_and_is_api_key(key.credential_id)?;
        if is_key
            || key.key_id.trim().is_empty()
            || key.key_id.len() > 512
            || !key.api_key.starts_with("ksk_")
            || key.api_key.len() <= 4
            || key.api_key.len() > 8192
            || !matches!(key.region.as_str(), "us-east-1" | "eu-central-1")
            || key.profile_arn.len() > 2048
            || key.label.chars().count() > 64
        {
            return Err(AdminServiceError::InvalidCredential(
                "无效的官方 Key 保存记录或来源账号".to_string(),
            ));
        }
        Ok(self.persist_kiro_api_key_result(key, email).await)
    }

    pub async fn list_kiro_api_keys(
        &self,
        req: ListKiroApiKeysRequest,
    ) -> Result<Vec<CreateKiroApiKeyItem>, AdminServiceError> {
        let requested = req.credential_ids.into_iter().collect::<HashSet<_>>();
        let accounts = self
            .token_manager
            .base_snapshot()
            .entries
            .into_iter()
            .filter(|entry| {
                (requested.is_empty() || requested.contains(&entry.id))
                    && entry.api_key_hash.is_none()
                    && !entry
                        .auth_method
                        .as_deref()
                        .is_some_and(|method| method.eq_ignore_ascii_case("api_key"))
            })
            .map(|entry| (entry.id, entry.email))
            .collect::<HashMap<_, _>>();
        let ids = accounts.keys().copied().collect::<Vec<_>>();
        let keys = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            crate::storage::kiro_api_keys::list(self.postgres_store.pool(), &ids, req.offset),
        )
        .await
        .map_err(|_| AdminServiceError::InternalError("读取官方 Key 超时".to_string()))?
        .map_err(|_| AdminServiceError::InternalError("读取官方 Key 失败".to_string()))?;
        Ok(keys
            .into_iter()
            .map(|key| CreateKiroApiKeyItem {
                email: accounts.get(&key.credential_id).cloned().flatten(),
                key,
                persisted: true,
                warning: None,
            })
            .collect())
    }

    pub async fn delete_kiro_api_key(
        &self,
        req: DeleteKiroApiKeyRequest,
    ) -> Result<(), AdminServiceError> {
        let (_, is_key) = self.credential_email_and_is_api_key(req.credential_id)?;
        if is_key {
            return Err(AdminServiceError::InvalidCredential(
                "API Key 导入账号不能管理官方 Key".to_string(),
            ));
        }
        let key = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            crate::storage::kiro_api_keys::get(
                self.postgres_store.pool(),
                req.credential_id,
                &req.key_id,
            ),
        )
        .await
        .map_err(|_| AdminServiceError::InternalError("读取官方 Key 超时".to_string()))?
        .map_err(|_| AdminServiceError::InternalError("读取官方 Key 失败".to_string()))?;
        let Some(key) = key else {
            return Ok(());
        };
        self.kiro_provider
            .delete_kiro_api_key_for_credential(
                req.credential_id,
                &key.key_id,
                &key.region,
                &key.profile_arn,
            )
            .await
            .map_err(|e| AdminServiceError::UpstreamError(e.to_string()))?;
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            crate::storage::kiro_api_keys::remove(
                self.postgres_store.pool(),
                req.credential_id,
                &req.key_id,
            ),
        )
        .await
        .map_err(|_| {
            AdminServiceError::InternalError(
                "官方 Key 已撤销，本地清理超时，请重试删除".to_string(),
            )
        })?
        .map_err(|_| {
            AdminServiceError::InternalError(
                "官方 Key 已撤销，本地清理失败，请重试删除".to_string(),
            )
        })?;
        self.audit(
            "delete_kiro_api_key",
            "credential",
            Some(req.credential_id.to_string()),
            true,
            None,
            json!({"label":key.label,"region":key.region}),
        );
        Ok(())
    }

    /// 为单个 OAuth 账号创建一个 Kiro 官方 API Key。
    pub async fn create_kiro_api_key(
        &self,
        req: CreateKiroApiKeyRequest,
    ) -> Result<CreateKiroApiKeyItem, AdminServiceError> {
        let (email, is_api_key) = self.credential_email_and_is_api_key(req.credential_id)?;
        if is_api_key {
            return Err(AdminServiceError::InvalidCredential(
                "该账号本身已经是 Kiro API Key".to_string(),
            ));
        }
        let result = self
            .create_kiro_api_key_item(req.credential_id, req.label, email)
            .await?;
        self.audit(
            "create_kiro_api_key",
            "credential",
            Some(req.credential_id.to_string()),
            true,
            None,
            json!({ "region": result.key.region, "label": result.key.label, "persisted": result.persisted }),
        );
        Ok(result)
    }

    /// 串行批量创建官方 API Key。已是 API Key 的账号会记录为 skipped，
    /// 单个账号失败只影响该条，继续处理后续账号。
    pub async fn batch_create_kiro_api_keys(
        &self,
        req: BatchCreateKiroApiKeysRequest,
    ) -> Result<BatchCreateKiroApiKeysResponse, AdminServiceError> {
        let snapshot = self.token_manager.base_snapshot();
        let mut ids = if req.credential_ids.is_empty() {
            snapshot
                .entries
                .iter()
                .map(|entry| entry.id)
                .collect::<Vec<_>>()
        } else {
            req.credential_ids
        };
        ids.sort_unstable();
        ids.dedup();
        if ids.is_empty() {
            return Err(AdminServiceError::InvalidCredential(
                "没有可创建官方 API Key 的账号".to_string(),
            ));
        }
        if ids.len() > MAX_CREDENTIALS_PAGE_LIMIT {
            return Err(AdminServiceError::InvalidCredential(format!(
                "单次最多创建 {} 个官方 API Key",
                MAX_CREDENTIALS_PAGE_LIMIT
            )));
        }

        let prefix = req
            .label_prefix
            .filter(|prefix| !prefix.trim().is_empty())
            .unwrap_or_else(|| "kiro-key".to_string())
            .trim()
            .to_string();
        if prefix.chars().count() > 43 {
            return Err(AdminServiceError::InvalidCredential(
                "密钥名称前缀不能超过 43 个字符".to_string(),
            ));
        }

        let accounts = snapshot
            .entries
            .into_iter()
            .map(|entry| {
                let is_api_key = entry.api_key_hash.is_some()
                    || entry
                        .auth_method
                        .as_deref()
                        .is_some_and(|method| method.eq_ignore_ascii_case("api_key"));
                (entry.id, (entry.email, is_api_key))
            })
            .collect::<HashMap<_, _>>();
        let response = run_kiro_api_key_batch(ids, &prefix, &accounts, |id, label| {
            let email = accounts.get(&id).and_then(|(email, _)| email.clone());
            self.create_kiro_api_key_item(id, label, email)
        })
        .await;
        let BatchCreateKiroApiKeysResponse {
            total,
            success,
            skipped,
            failed,
            ..
        } = &response;
        self.audit(
            "batch_create_kiro_api_keys",
            "credential",
            None,
            *failed == 0,
            (*failed > 0).then(|| format!("{} 条创建失败", failed)),
            json!({ "total": total, "success": success, "skipped": skipped, "failed": failed }),
        );
        Ok(response)
    }

    async fn add_credential_with_model_discovery(
        &self,
        req: AddCredentialRequest,
        auto_discover_supported_models: bool,
    ) -> Result<AddCredentialResponse, AdminServiceError> {
        let email = req.email.clone();
        let warmup_remaining = req.warmup_remaining;
        let enable_overage_after_import = req.enable_overage_after_import.unwrap_or(false);
        let disabled = req.disabled.unwrap_or(false);
        let new_cred = self.credential_from_request(req, disabled)?;
        self.reject_duplicate_credential_before_auxiliary_calls(&new_cred)?;
        let _in_flight = self.claim_credential_import(&new_cred)?;
        let mut warning = None;
        let credential_id = self
            .token_manager
            .add_credential_with_setup(new_cred, |validated| async {
                if !should_discover_import_models(&validated, auto_discover_supported_models) {
                    return None;
                }
                let result = self
                    .kiro_provider
                    .list_available_models_before_insert(validated)
                    .await;
                let failure = match result {
                    Ok(models) => {
                        let models = Self::normalize_discovered_supported_models(
                            models.into_iter().map(|model| model.model_id).collect(),
                        );
                        if !models.is_empty() {
                            return Some(models);
                        }
                        "上游返回的模型目录为空"
                    }
                    Err(_) => "查询上游模型目录失败",
                };
                tracing::warn!(reason = failure, "导入账号未能自动发现模型");
                warning = Some(format!(
                    "{failure}，未写入账号准入模型，将沿用现有订阅等级限制。请手动同步支持模型"
                ));
                None
            })
            .await
            .map_err(|e| self.classify_add_error(e))?;
        if let Some(warmup_remaining) = warmup_remaining {
            self.token_manager
                .set_warmup_remaining(credential_id, warmup_remaining)
                .map_err(|e| self.classify_error(e, credential_id))?;
        }

        if enable_overage_after_import {
            if let Err(err) = self
                .set_credential_overage(
                    credential_id,
                    SetCredentialOverageRequest { enabled: true },
                )
                .await
            {
                warning = Some(match warning.take() {
                    Some(existing) => format!("{}；超额开启失败: {}", existing, err),
                    None => format!("超额开启失败: {}", err),
                });
            }
        }

        // 导入的 IdC 账号没有 profileArn 时先查一次：组织账号查到真实 ARN 后，额度查询、
        // 模型列表和验活才会带对 profile。失败只记录警告，请求前的自动补全会再试。
        if let Err(error) = self
            .kiro_provider
            .ensure_profile_arn_for_credential(credential_id)
            .await
        {
            tracing::warn!(
                credential_id,
                "导入后补全 profileArn 失败（不影响导入）: {}",
                error
            );
        }

        // 导入时同步补齐订阅、额度和 email。查询失败只记录警告，不影响凭据导入；
        // get_usage_limits_for 使用 health-neutral refresh，不会把失败写入调度健康。
        if let Err(error) = self.get_balance(credential_id).await {
            tracing::warn!(
                credential_id,
                "导入后同步补齐订阅、额度和 email 失败（不影响导入和正常调度）: {}",
                error
            );
        }
        if let Some(slot_pool) = self.slot_pool.as_ref() {
            for slot_warning in slot_pool.after_credential_import(credential_id).await {
                warning = Some(match warning.take() {
                    Some(existing) => format!("{}；{}", existing, slot_warning),
                    None => slot_warning,
                });
            }
        }
        self.audit(
            "add_credential",
            "credential",
            Some(credential_id.to_string()),
            true,
            None,
            json!({ "email": email }),
        );

        Ok(AddCredentialResponse {
            success: true,
            message: format!("凭据添加成功，ID: {}", credential_id),
            credential_id,
            email,
            warning,
        })
    }

    pub(crate) fn slot_pool_handle(&self) -> Option<Arc<crate::kiro::slots::SlotPool>> {
        self.slot_pool.clone()
    }

    pub fn update_credential_auth(
        &self,
        id: u64,
        req: UpdateCredentialAuthRequest,
    ) -> Result<(), AdminServiceError> {
        if let Some(ref name) = req.endpoint {
            if !name.trim().is_empty() && !self.known_endpoints.contains(name) {
                let mut known: Vec<&str> =
                    self.known_endpoints.iter().map(|s| s.as_str()).collect();
                known.sort();
                return Err(AdminServiceError::InvalidCredential(format!(
                    "未知端点 \"{}\"，已注册端点: {:?}",
                    name, known
                )));
            }
        }

        let reset_runtime_state = req.reset_runtime_state;
        let update = CredentialAuthUpdate {
            access_token: req.access_token,
            expires_at: req.expires_at,
            refresh_token: req.refresh_token,
            auth_method: req.auth_method,
            provider: req.provider,
            client_id: req.client_id,
            client_secret: req.client_secret,
            token_endpoint: req.token_endpoint,
            issuer_url: req.issuer_url,
            scopes: req.scopes,
            kiro_api_key: req.kiro_api_key,
            region: req.region,
            auth_region: req.auth_region,
            api_region: req.api_region,
            machine_id: req.machine_id,
            kiro_version: req.kiro_version,
            system_version: req.system_version,
            node_version: req.node_version,
            email: req.email,
            endpoint: req.endpoint,
        };
        self.token_manager
            .update_credential_auth(id, update, reset_runtime_state)
            .map_err(|e| self.classify_error(e, id))?;

        if let Ok(ctx) = block_on_admin_store(self.token_manager.acquire_context_for_credential(id))
        {
            let current_credential = ctx.credentials;
            if current_credential.is_api_key_credential()
                && current_credential.model_filter_mode
                    == crate::model::model_support::ModelFilterMode::Allowlist
                && current_credential.supported_models.is_empty()
            {
                match block_on_admin_store(
                    self.discover_supported_models_for_external_credential(current_credential),
                ) {
                    Ok(supported_models) if !supported_models.is_empty() => {
                        if let Err(err) = self
                            .token_manager
                            .set_credential_supported_models(id, supported_models)
                        {
                            tracing::warn!(
                                credential_id = id,
                                "API Key 凭据自动写回支持模型失败: {}",
                                err
                            );
                        } else {
                            tracing::info!(credential_id = id, "API Key 凭据已自动写回支持模型");
                        }
                    }
                    Ok(_) => {
                        tracing::warn!(
                            credential_id = id,
                            "API Key 凭据自动发现支持模型返回空列表，保留当前白名单"
                        );
                    }
                    Err(err) => {
                        tracing::warn!(
                            credential_id = id,
                            "API Key 凭据自动发现支持模型失败，保留当前白名单: {}",
                            err
                        );
                    }
                }
            }
        } else {
            tracing::warn!(
                credential_id = id,
                "更新后无法获取凭据上下文，跳过 API Key 支持模型自动发现"
            );
        }

        self.invalidate_balance_cache(id);
        self.audit(
            "update_credential_auth",
            "credential",
            Some(id.to_string()),
            true,
            None,
            json!({ "resetRuntimeState": reset_runtime_state }),
        );
        Ok(())
    }

    pub async fn batch_import_credentials(
        &self,
        req: BatchCredentialImportRequest,
    ) -> Result<BatchCredentialImportResponse, AdminServiceError> {
        if req.credentials.is_empty() {
            return Err(AdminServiceError::InvalidCredential(
                "没有可导入的凭据".to_string(),
            ));
        }
        if req.credentials.len() > MAX_CREDENTIALS_PAGE_LIMIT {
            return Err(AdminServiceError::InvalidCredential(format!(
                "单次最多导入 {} 个凭据",
                MAX_CREDENTIALS_PAGE_LIMIT
            )));
        }

        let total = req.credentials.len();
        let mut items = Vec::with_capacity(total);
        let auto_discover_supported_models = req.auto_discover_supported_models;
        let proxy_resource_ids =
            normalized_batch_proxy_resource_ids(&req.defaults.proxy_resource_ids);
        if !proxy_resource_ids.is_empty() {
            let missing_proxy_resource_ids = self
                .token_manager
                .missing_proxy_resource_ids(&proxy_resource_ids);
            if !missing_proxy_resource_ids.is_empty() {
                return Err(AdminServiceError::InvalidCredential(format!(
                    "代理资源不存在或已删除: {:?}",
                    missing_proxy_resource_ids
                )));
            }
        }
        for (index, credential) in req.credentials.into_iter().enumerate() {
            let import_index = index + 1;
            let round_robin_proxy_resource_id = proxy_resource_ids
                .get(index % proxy_resource_ids.len().max(1))
                .copied();
            let mut credential = apply_batch_import_defaults(
                credential,
                &req.defaults,
                round_robin_proxy_resource_id,
            );
            if credential.auto_discover_supported_models.is_none() {
                credential.auto_discover_supported_models = Some(auto_discover_supported_models);
            }
            let credential_auto_discover_supported_models = credential
                .auto_discover_supported_models
                .unwrap_or(auto_discover_supported_models);
            let email = credential.email.clone();
            match self
                .add_credential_with_model_discovery(
                    credential,
                    credential_auto_discover_supported_models,
                )
                .await
            {
                Ok(response) => items.push(BatchCredentialImportItem {
                    index: import_index,
                    ok: true,
                    skipped: false,
                    credential_id: Some(response.credential_id),
                    email: response.email.or(email),
                    error: None,
                    warning: response.warning,
                }),
                Err(err)
                    if req.duplicate_mode == BatchCredentialImportDuplicateMode::Skip
                        && is_duplicate_credential_error(&err) =>
                {
                    items.push(BatchCredentialImportItem {
                        index: import_index,
                        ok: true,
                        skipped: true,
                        credential_id: None,
                        email,
                        error: Some(err.to_string()),
                        warning: None,
                    });
                }
                Err(err) => {
                    let message = err.to_string();
                    items.push(BatchCredentialImportItem {
                        index: import_index,
                        ok: false,
                        skipped: false,
                        credential_id: None,
                        email,
                        error: Some(message.clone()),
                        warning: None,
                    });
                    if !req.continue_on_error {
                        break;
                    }
                }
            }
        }

        let success = items.iter().filter(|item| item.ok && !item.skipped).count();
        let skipped = items.iter().filter(|item| item.skipped).count();
        let failed = items.iter().filter(|item| !item.ok).count();
        self.audit(
            "batch_import_credentials",
            "credential",
            None,
            failed == 0,
            (failed > 0).then(|| format!("{} 条导入失败", failed)),
            json!({ "total": total, "success": success, "skipped": skipped, "failed": failed }),
        );
        Ok(BatchCredentialImportResponse {
            total,
            success,
            skipped,
            failed,
            items,
        })
    }

    pub fn list_proxy_resources(&self) -> Result<ProxyResourcesResponse, AdminServiceError> {
        let resources = block_on_admin_store({
            let store = self.postgres_store.clone();
            async move { store.load_proxy_resources().await }
        })
        .map_err(|e| AdminServiceError::InternalError(e.to_string()))?;
        Ok(ProxyResourcesResponse {
            resources: resources.into_iter().map(proxy_resource_response).collect(),
        })
    }

    pub async fn test_proxy_resource_config(
        &self,
        req: ProxyResourceTestRequest,
    ) -> Result<ProxyResourceTestResponse, AdminServiceError> {
        let proxy_url = req
            .proxy_url
            .as_ref()
            .map(|value| required_trimmed(value.clone(), "代理 URL"))
            .transpose()?
            .ok_or_else(|| AdminServiceError::InvalidCredential("代理 URL 不能为空".to_string()))
            .and_then(|value| validate_proxy_url(&value))?;
        self.run_proxy_resource_test(
            proxy_url,
            optional_trimmed(req.proxy_username),
            optional_trimmed(req.proxy_password),
            req.test_url,
        )
        .await
    }

    pub async fn test_proxy_resource(
        &self,
        id: u64,
        req: ProxyResourceTestRequest,
    ) -> Result<ProxyResourceTestResponse, AdminServiceError> {
        let resource = self
            .postgres_store
            .get_proxy_resource(id)
            .await
            .map_err(|err| AdminServiceError::InternalError(err.to_string()))?
            .ok_or(AdminServiceError::NotFound { id })?;

        let result = self
            .run_proxy_resource_test(
                resource.proxy_url,
                resource.proxy_username,
                resource.proxy_password,
                req.test_url,
            )
            .await?;
        self.persist_proxy_resource_test(id, &result).await?;
        Ok(result)
    }

    pub async fn test_all_proxy_resources(
        &self,
        req: ProxyResourceTestRequest,
    ) -> Result<ProxyResourceBatchTestResponse, AdminServiceError> {
        let test_url = req.test_url.clone();
        let resources = self
            .postgres_store
            .load_proxy_resources()
            .await
            .map_err(|err| AdminServiceError::InternalError(err.to_string()))?;
        let results = stream::iter(resources.into_iter().map(|resource| {
            let test_url = test_url.clone();
            async move {
                let result = self
                    .run_proxy_resource_test(
                        resource.proxy_url.clone(),
                        resource.proxy_username.clone(),
                        resource.proxy_password.clone(),
                        test_url,
                    )
                    .await;
                (resource, result)
            }
        }))
        .buffer_unordered(16)
        .collect::<Vec<_>>()
        .await;

        let mut items = Vec::with_capacity(results.len());
        for (resource, result) in results {
            let result = result?;
            self.persist_proxy_resource_test(resource.id, &result)
                .await?;
            items.push(ProxyResourceBatchTestItem {
                resource_id: resource.id,
                name: resource.name,
                success: result.success,
                message: result.message,
                proxy_url: result.proxy_url,
                test_url: result.test_url,
                status: result.status,
                duration_ms: result.duration_ms,
                response_preview: result.response_preview,
            });
        }
        items.sort_by_key(|item| item.resource_id);
        let success = items.iter().filter(|item| item.success).count();
        Ok(ProxyResourceBatchTestResponse {
            total: items.len(),
            success,
            failed: items.len().saturating_sub(success),
            items,
        })
    }

    async fn persist_proxy_resource_test(
        &self,
        id: u64,
        result: &ProxyResourceTestResponse,
    ) -> Result<(), AdminServiceError> {
        self.postgres_store
            .update_proxy_resource_test(
                id,
                result.success,
                result.status,
                result.duration_ms,
                &result.message,
                &result.test_url,
            )
            .await
            .map_err(|err| AdminServiceError::InternalError(err.to_string()))
    }

    async fn run_proxy_resource_test(
        &self,
        proxy_url: String,
        proxy_username: Option<String>,
        proxy_password: Option<String>,
        test_url: Option<String>,
    ) -> Result<ProxyResourceTestResponse, AdminServiceError> {
        let test_url = validate_proxy_test_url(test_url)?;
        let started_at = Instant::now();
        let proxy = ProxyConfig {
            url: proxy_url.clone(),
            username: proxy_username,
            password: proxy_password,
        };
        let duration_ms = || started_at.elapsed().as_millis() as u64;
        let client = match build_client(
            Some(&proxy),
            PROXY_TEST_TIMEOUT_SECS,
            self.token_manager.runtime_config().tls_backend,
        ) {
            Ok(client) => client,
            Err(err) => {
                return Ok(ProxyResourceTestResponse {
                    success: false,
                    message: format!("代理配置无效: {}", err),
                    proxy_url,
                    test_url,
                    status: None,
                    duration_ms: duration_ms(),
                    response_preview: None,
                });
            }
        };

        let response = match send_with_response_header_timeout(
            client
                .get(&test_url)
                .header("user-agent", "kiro-rs-proxy-test/1.0"),
            PROXY_TEST_TIMEOUT_SECS,
        )
        .await
        {
            Ok(response) => response,
            Err(err) => {
                return Ok(ProxyResourceTestResponse {
                    success: false,
                    message: format!("代理连接失败: {}", err),
                    proxy_url,
                    test_url,
                    status: None,
                    duration_ms: duration_ms(),
                    response_preview: None,
                });
            }
        };

        let status = response.status();
        let status_u16 = status.as_u16();
        let body = match response_text_with_limit_and_body_timeout(
            response,
            PROXY_TEST_TIMEOUT_SECS,
            64 * 1024,
        )
        .await
        {
            Ok(body) => body,
            Err(err) => {
                return Ok(ProxyResourceTestResponse {
                    success: false,
                    message: format!("代理响应读取失败: {}", err),
                    proxy_url,
                    test_url,
                    status: Some(status_u16),
                    duration_ms: duration_ms(),
                    response_preview: None,
                });
            }
        };
        let response_preview = proxy_test_preview(&body);
        let success = status.is_success();
        let message = if success {
            "代理测试通过".to_string()
        } else {
            match response_preview.as_deref() {
                Some(preview) => format!("代理测试失败: HTTP {}; {}", status_u16, preview),
                None => format!("代理测试失败: HTTP {}", status_u16),
            }
        };

        Ok(ProxyResourceTestResponse {
            success,
            message,
            proxy_url,
            test_url,
            status: Some(status_u16),
            duration_ms: duration_ms(),
            response_preview,
        })
    }

    pub fn create_proxy_resource(
        &self,
        req: CreateProxyResourceRequest,
    ) -> Result<ProxyResourceResponse, AdminServiceError> {
        let name = required_trimmed(req.name, "代理名称")?;
        let proxy_url = validate_proxy_url(&required_trimmed(req.proxy_url, "代理 URL")?)?;
        let row = CreateProxyResourceRow {
            name: name.clone(),
            proxy_url: proxy_url.clone(),
            proxy_username: optional_trimmed(req.proxy_username),
            proxy_password: optional_trimmed(req.proxy_password),
            enabled: req.enabled,
            notes: optional_trimmed(req.notes),
        };
        let created = block_on_admin_store({
            let store = self.postgres_store.clone();
            async move { store.insert_proxy_resource(&row).await }
        })
        .map_err(|e| AdminServiceError::InternalError(e.to_string()))?;
        self.reload_proxy_resources_after_admin_change();
        self.audit(
            "create_proxy_resource",
            "proxy_resource",
            Some(created.id.to_string()),
            true,
            None,
            json!({ "name": name, "proxyUrl": proxy_url, "enabled": created.enabled }),
        );
        Ok(proxy_resource_response(created))
    }

    pub fn import_proxy_resources(
        &self,
        req: BatchProxyResourceImportRequest,
    ) -> Result<BatchProxyResourceImportResponse, AdminServiceError> {
        let mut candidates = Vec::new();
        if let Some(resources) = req.resources {
            candidates.extend(resources.into_iter().map(Ok));
        }
        if let Some(content) = req.content {
            candidates.extend(parse_proxy_resource_import_content(&content)?);
        }
        if candidates.is_empty() {
            return Err(AdminServiceError::InvalidCredential(
                "请提供代理内容或结构化代理资源列表".to_string(),
            ));
        }
        if candidates.len() > MAX_PROXY_RESOURCE_IMPORT_ITEMS {
            return Err(AdminServiceError::InvalidCredential(format!(
                "单次最多导入 {} 个代理资源",
                MAX_PROXY_RESOURCE_IMPORT_ITEMS
            )));
        }

        let prefix = optional_trimmed(req.name_prefix).unwrap_or_else(|| "proxy".to_string());
        let default_protocol = validate_proxy_import_default_protocol(req.default_protocol)?;
        let mut seen_keys = HashSet::new();
        if req.deduplicate {
            let existing = block_on_admin_store({
                let store = self.postgres_store.clone();
                async move { store.load_proxy_resources().await }
            })
            .map_err(|e| AdminServiceError::InternalError(e.to_string()))?;
            seen_keys.extend(existing.into_iter().map(|resource| {
                proxy_resource_dedupe_key(
                    &resource.proxy_url,
                    resource.proxy_username.as_deref(),
                    resource.proxy_password.as_deref(),
                )
            }));
        }
        let mut items = Vec::with_capacity(candidates.len());
        let mut created_count = 0usize;

        for (offset, candidate) in candidates.into_iter().enumerate() {
            let index = offset + 1;
            let entry = match candidate {
                Ok(entry) => entry,
                Err(error) => {
                    items.push(BatchProxyResourceImportItem {
                        index,
                        ok: false,
                        skipped: false,
                        resource_id: None,
                        name: None,
                        proxy_url: None,
                        error: Some(error),
                        warning: None,
                    });
                    if !req.continue_on_error {
                        break;
                    }
                    continue;
                }
            };

            let name =
                optional_trimmed(entry.name).unwrap_or_else(|| format!("{}-{}", prefix, index));
            let raw_proxy_url = match entry
                .proxy_url
                .and_then(|value| optional_trimmed(Some(value)))
            {
                Some(value) => value,
                None => {
                    items.push(BatchProxyResourceImportItem {
                        index,
                        ok: false,
                        skipped: false,
                        resource_id: None,
                        name: Some(name),
                        proxy_url: None,
                        error: Some("代理 URL 不能为空".to_string()),
                        warning: None,
                    });
                    if !req.continue_on_error {
                        break;
                    }
                    continue;
                }
            };
            let proxy_url =
                match validate_proxy_url_with_default_protocol(&raw_proxy_url, &default_protocol) {
                    Ok(value) => value,
                    Err(error) => {
                        items.push(BatchProxyResourceImportItem {
                            index,
                            ok: false,
                            skipped: false,
                            resource_id: None,
                            name: Some(name),
                            proxy_url: Some(raw_proxy_url),
                            error: Some(error.to_string()),
                            warning: None,
                        });
                        if !req.continue_on_error {
                            break;
                        }
                        continue;
                    }
                };
            let proxy_username = optional_trimmed(entry.proxy_username);
            let proxy_password = optional_trimmed(entry.proxy_password);
            if req.deduplicate {
                let dedupe_key = proxy_resource_dedupe_key(
                    &proxy_url,
                    proxy_username.as_deref(),
                    proxy_password.as_deref(),
                );
                if !seen_keys.insert(dedupe_key) {
                    items.push(BatchProxyResourceImportItem {
                        index,
                        ok: false,
                        skipped: true,
                        resource_id: None,
                        name: Some(name),
                        proxy_url: Some(proxy_url),
                        error: None,
                        warning: Some("重复代理，已跳过".to_string()),
                    });
                    continue;
                }
            }
            let row = CreateProxyResourceRow {
                name: name.clone(),
                proxy_url: proxy_url.clone(),
                proxy_username,
                proxy_password,
                enabled: entry.enabled.unwrap_or(req.enabled),
                notes: optional_trimmed(entry.notes),
            };
            let created = block_on_admin_store({
                let store = self.postgres_store.clone();
                let row = row.clone();
                async move { store.insert_proxy_resource(&row).await }
            });
            match created {
                Ok(created) => {
                    created_count += 1;
                    items.push(BatchProxyResourceImportItem {
                        index,
                        ok: true,
                        skipped: false,
                        resource_id: Some(created.id),
                        name: Some(created.name),
                        proxy_url: Some(created.proxy_url),
                        error: None,
                        warning: None,
                    });
                }
                Err(error) => {
                    items.push(BatchProxyResourceImportItem {
                        index,
                        ok: false,
                        skipped: false,
                        resource_id: None,
                        name: Some(name),
                        proxy_url: Some(proxy_url),
                        error: Some(error.to_string()),
                        warning: None,
                    });
                    if !req.continue_on_error {
                        break;
                    }
                }
            }
        }

        if created_count > 0 {
            self.reload_proxy_resources_after_admin_change();
        }
        let success = items.iter().filter(|item| item.ok).count();
        let skipped = items.iter().filter(|item| item.skipped).count();
        let failed = items.len().saturating_sub(success + skipped);
        self.audit(
            "batch_import_proxy_resources",
            "proxy_resource",
            None,
            failed == 0,
            (failed > 0).then(|| format!("{} 条导入失败", failed)),
            json!({ "total": items.len(), "success": success, "skipped": skipped, "failed": failed }),
        );
        Ok(BatchProxyResourceImportResponse {
            total: items.len(),
            success,
            skipped,
            failed,
            items,
        })
    }

    pub fn update_proxy_resource(
        &self,
        id: u64,
        req: UpdateProxyResourceRequest,
    ) -> Result<ProxyResourceResponse, AdminServiceError> {
        let name = match req.name {
            Some(value) => Some(required_trimmed(value, "代理名称")?),
            None => None,
        };
        let proxy_url = match req.proxy_url {
            Some(value) => Some(validate_proxy_url(&required_trimmed(value, "代理 URL")?)?),
            None => None,
        };
        let update = UpdateProxyResourceRow {
            name,
            proxy_url,
            proxy_username: if req.clear_username {
                Some(None)
            } else {
                req.proxy_username
                    .map(|value| optional_trimmed(Some(value)))
            },
            proxy_password: if req.clear_password {
                Some(None)
            } else {
                req.proxy_password
                    .map(|value| optional_trimmed(Some(value)))
            },
            enabled: req.enabled,
            notes: if req.clear_notes {
                Some(None)
            } else {
                req.notes.map(|value| optional_trimmed(Some(value)))
            },
        };
        let updated = block_on_admin_store({
            let store = self.postgres_store.clone();
            async move { store.update_proxy_resource(id, &update).await }
        })
        .map_err(|e| AdminServiceError::InternalError(e.to_string()))?
        .ok_or(AdminServiceError::NotFound { id })?;
        self.reload_proxy_resources_after_admin_change();
        self.audit(
            "update_proxy_resource",
            "proxy_resource",
            Some(id.to_string()),
            true,
            None,
            json!({ "enabled": updated.enabled }),
        );
        Ok(proxy_resource_response(updated))
    }

    pub fn delete_proxy_resource(&self, id: u64) -> Result<(), AdminServiceError> {
        let delete_result = block_on_admin_store({
            let store = self.postgres_store.clone();
            async move {
                store
                    .soft_delete_proxy_resource_clearing_disabled_bindings(id)
                    .await
            }
        })
        .map_err(|e| AdminServiceError::InternalError(e.to_string()))?;
        match delete_result {
            None => return Err(AdminServiceError::NotFound { id }),
            Some(outcome) if outcome.enabled_credential_count > 0 => {
                if outcome.cleared_disabled_credentials > 0 {
                    self.invalidate_all_credential_caches();
                    self.reload_proxy_resources_after_admin_change();
                }
                return Err(AdminServiceError::Conflict(format!(
                    "代理资源仍有 {} 个启用账号绑定，请先更换这些账号的代理后再删除{}",
                    outcome.enabled_credential_count,
                    if outcome.cleared_disabled_credentials > 0 {
                        format!(
                            "；已自动清除 {} 个已禁用账号的关联",
                            outcome.cleared_disabled_credentials
                        )
                    } else {
                        String::new()
                    }
                )));
            }
            Some(_) => {}
        }
        self.invalidate_all_credential_caches();
        self.reload_proxy_resources_after_admin_change();
        self.audit(
            "delete_proxy_resource",
            "proxy_resource",
            Some(id.to_string()),
            true,
            None,
            json!({}),
        );
        Ok(())
    }

    pub fn set_credential_proxy(
        &self,
        id: u64,
        req: SetCredentialProxyRequest,
    ) -> Result<(), AdminServiceError> {
        let proxy_url = normalize_proxy_url(req.proxy_url)?;
        self.token_manager
            .set_credential_proxy(
                id,
                req.proxy_resource_id,
                proxy_url,
                optional_trimmed(req.proxy_username),
                optional_trimmed(req.proxy_password),
            )
            .map_err(|e| self.classify_error(e, id))?;
        self.invalidate_balance_cache(id);
        self.audit(
            "set_credential_proxy",
            "credential",
            Some(id.to_string()),
            true,
            None,
            json!({ "proxyResourceId": req.proxy_resource_id }),
        );
        Ok(())
    }

    pub async fn batch_update_credentials(
        &self,
        req: BatchUpdateCredentialsRequest,
    ) -> Result<BatchUpdateCredentialsResponse, AdminServiceError> {
        if req.ids.is_empty() {
            return Err(AdminServiceError::InvalidCredential(
                "没有选择要修改的账号".to_string(),
            ));
        }
        if req.ids.len() > MAX_CREDENTIALS_LIST_PAGE_LIMIT {
            return Err(AdminServiceError::InvalidCredential(format!(
                "单次最多修改 {} 个账号",
                MAX_CREDENTIALS_LIST_PAGE_LIMIT
            )));
        }
        if req.disabled.is_none()
            && req.priority.is_none()
            && req.fast.is_none()
            && req.route_policy.is_none()
            && req.regions.is_none()
            && req.concurrency.is_none()
            && req.rpm.is_none()
            && req.rate_limit_auto_disable.is_none()
            && req.proxy.is_none()
            && req.proxy_resource_ids.is_empty()
            && req.model_filter.is_none()
            && req.forced_target_model.is_none()
            && req.vm_enabled.is_none()
        {
            return Err(AdminServiceError::InvalidCredential(
                "没有选择任何要修改的账号字段".to_string(),
            ));
        }

        let mut seen = HashSet::new();
        let ids: Vec<u64> = req.ids.into_iter().filter(|id| seen.insert(*id)).collect();
        let priority = req.priority.map(|value| value.priority);
        let fast = req.fast.map(|value| value.fast);
        let route_policy = match req.route_policy {
            Some(policy) => Some(validated_credential_route_policy(policy)?),
            None => None,
        };
        let regions = req.regions.map(|regions| {
            (
                normalize_optional_update(regions.region),
                normalize_optional_update(regions.auth_region),
                normalize_optional_update(regions.api_region),
            )
        });
        let concurrency = req.concurrency.map(|value| value.max_concurrent_requests);
        let rpm = req.rpm.map(|value| value.rpm);
        let rate_limit_auto_disable = req.rate_limit_auto_disable.map(|value| value.enabled);
        let model_filter = req.model_filter;
        let proxy = match req.proxy {
            Some(proxy) => Some((
                proxy.proxy_resource_id,
                normalize_proxy_url(proxy.proxy_url)?,
                optional_trimmed(proxy.proxy_username),
                optional_trimmed(proxy.proxy_password),
            )),
            None => None,
        };
        let rotation = normalized_batch_proxy_resource_ids(&req.proxy_resource_ids);
        if !rotation.is_empty() {
            let missing = self.token_manager.missing_proxy_resource_ids(&rotation);
            if !missing.is_empty() {
                return Err(AdminServiceError::InvalidCredential(format!(
                    "代理资源不存在或已删除: {:?}",
                    missing
                )));
            }
        }
        let proxy_assignments = batch_proxy_assignments(&ids, &rotation);

        let mut items = Vec::with_capacity(ids.len());
        let mut success = 0usize;
        let mut model_filter_changed = false;
        for id in ids {
            let mut error: Option<String> = None;
            if let Some(disabled) = req.disabled
                && let Err(err) = self.set_disabled(id, disabled).await
            {
                error = Some(err.to_string());
            }

            if error.is_none()
                && let Some(filter) = &model_filter
            {
                match self.token_manager.set_credential_model_filter_deferred(
                    id,
                    filter.model_filter_mode,
                    filter.supported_models.clone(),
                ) {
                    Ok(_) => model_filter_changed = true,
                    Err(err) => error = Some(err.to_string()),
                }
            }

            if error.is_none()
                && let Some(target) = &req.forced_target_model
            {
                match self
                    .token_manager
                    .set_forced_target_model_deferred(id, target.target.clone())
                {
                    Ok(()) => model_filter_changed = true,
                    Err(err) => error = Some(err.to_string()),
                }
            }

            if error.is_none()
                && let Some(priority) = priority
            {
                if let Err(err) = self
                    .token_manager
                    .set_priority(id, priority)
                    .map_err(|e| self.classify_error(e, id))
                {
                    error = Some(err.to_string());
                }
            }

            if error.is_none()
                && let Some((route_mode, route_rules)) = &route_policy
                && let Err(err) = self
                    .token_manager
                    .set_credential_route_policy(id, *route_mode, route_rules.clone())
                    .map_err(|e| self.classify_error(e, id))
            {
                error = Some(err.to_string());
            }

            if error.is_none()
                && let Some(fast) = fast
                && let Err(err) = self
                    .token_manager
                    .set_credential_fast(id, fast)
                    .map_err(|e| self.classify_error(e, id))
            {
                error = Some(err.to_string());
            }

            if error.is_none() {
                if let Some((region, auth_region, api_region)) = &regions {
                    if let Err(err) = self
                        .token_manager
                        .set_credential_regions(
                            id,
                            region.clone(),
                            auth_region.clone(),
                            api_region.clone(),
                        )
                        .map_err(|e| self.classify_error(e, id))
                    {
                        error = Some(err.to_string());
                    }
                }
            }

            if error.is_none() {
                if let Some(max_concurrent_requests) = concurrency {
                    if let Err(err) = self
                        .token_manager
                        .set_credential_max_concurrent_requests(id, max_concurrent_requests)
                        .map_err(|e| self.classify_error(e, id))
                    {
                        error = Some(err.to_string());
                    }
                }
            }

            if error.is_none() {
                if let Some(rpm) = rpm {
                    if let Err(err) = self
                        .token_manager
                        .set_credential_rpm(id, rpm)
                        .map_err(|e| self.classify_error(e, id))
                    {
                        error = Some(err.to_string());
                    }
                }
            }

            if error.is_none() {
                if let Some(enabled) = rate_limit_auto_disable {
                    if let Err(err) = self
                        .token_manager
                        .set_credential_rate_limit_auto_disable(id, enabled)
                        .map_err(|e| self.classify_error(e, id))
                    {
                        error = Some(err.to_string());
                    }
                }
            }

            if error.is_none()
                && let Some(proxy_resource_id) = proxy_assignments.get(&id).copied()
                && let Err(err) = self
                    .token_manager
                    .set_credential_proxy(id, Some(proxy_resource_id), None, None, None)
                    .map_err(|e| self.classify_error(e, id))
            {
                error = Some(err.to_string());
            }

            if error.is_none() && proxy_assignments.is_empty() {
                if let Some((proxy_resource_id, proxy_url, proxy_username, proxy_password)) = &proxy
                {
                    if let Err(err) = self
                        .token_manager
                        .set_credential_proxy(
                            id,
                            *proxy_resource_id,
                            proxy_url.clone(),
                            proxy_username.clone(),
                            proxy_password.clone(),
                        )
                        .map_err(|e| self.classify_error(e, id))
                    {
                        error = Some(err.to_string());
                    }
                }
            }

            if error.is_none()
                && let Some(vm_enabled) = req.vm_enabled
            {
                if let Err(err) = self.token_manager.set_credential_vm_enabled(id, vm_enabled) {
                    error = Some(err.to_string());
                } else if let Some(warning) = self.apply_vm_slot_toggle(id, vm_enabled).await {
                    error = Some(warning);
                }
            }

            if error.is_none() {
                self.invalidate_balance_cache(id);
                success += 1;
            }
            items.push(BatchUpdateCredentialItem {
                id,
                ok: error.is_none(),
                error,
            });
        }

        if model_filter_changed {
            self.token_manager.notify_dispatch_state_changed();
            self.token_manager
                .publish_admin_credentials_changed("credential_model_filter_batch_updated");
        }
        let failed = items.len().saturating_sub(success);
        self.audit(
            "batch_update_credentials",
            "credential",
            None,
            failed == 0,
            (failed > 0).then(|| format!("{} 个账号修改失败", failed)),
            json!({
                "total": items.len(),
                "success": success,
                "failed": failed,
                "disabled": req.disabled,
                "priority": priority.is_some(),
                "regions": regions.is_some(),
                "concurrency": concurrency.is_some(),
                "rpm": rpm.is_some(),
                "modelFilter": model_filter.is_some(),
                "forcedTargetModel": req.forced_target_model.as_ref().map(|value| &value.target),
                "vmEnabled": req.vm_enabled,
                "rateLimitAutoDisable": rate_limit_auto_disable.is_some(),
                "proxy": proxy.is_some() || !rotation.is_empty(),
                "proxyRotation": rotation,
            }),
        );
        Ok(BatchUpdateCredentialsResponse {
            total: items.len(),
            success,
            failed,
            items,
        })
    }

    /// 删除凭据
    pub async fn delete_credential(&self, id: u64) -> Result<(), AdminServiceError> {
        // Taken before the delete so the log still names the account afterwards.
        let label = self.token_manager.credential_label_for_audit(id);
        self.token_manager
            .delete_credential(id)
            .map_err(|e| self.classify_delete_error(e, id))?;
        if let Some(slot_pool) = self.slot_pool.as_ref()
            && slot_pool.is_enabled()
            && let Err(error) = slot_pool.destroy_slot(id).await
        {
            tracing::warn!(
                credential_id = id,
                error = %error,
                "删除凭据后清理槽位资源失败"
            );
        }
        self.clear_removed_credential_caches(id);
        self.audit_account_change(
            "delete_credential",
            AccountEventKind::Deleted,
            AccountSource::Local,
            id,
            label,
            "删除账号",
            json!({}),
        );

        Ok(())
    }

    /// Caches keyed by a credential that left the pool.
    fn clear_removed_credential_caches(&self, id: u64) {
        self.prompt_cache.clear_credential(id);
        self.prompt_cache_creation_controller.clear_credential(id);
        // 清理已删除凭据的账号信息缓存
        self.invalidate_balance_cache(id);
    }

    /// 服务端一次性删除全部已禁用凭据，避免前端为确认弹窗加载完整重列表。
    pub async fn delete_disabled_credentials(
        &self,
    ) -> Result<BulkCredentialActionResponse, AdminServiceError> {
        let disabled_ids: Vec<u64> = self
            .token_manager
            .base_snapshot()
            .entries
            .into_iter()
            .filter(|credential| credential.disabled)
            .map(|credential| credential.id)
            .collect();

        let total_matched = disabled_ids.len();
        let mut success = 0usize;
        let mut errors = Vec::new();

        for id in disabled_ids {
            match self.delete_credential(id).await {
                Ok(()) => {
                    success += 1;
                }
                Err(err) => {
                    errors.push(BulkCredentialActionError {
                        id,
                        message: err.to_string(),
                    });
                }
            }
        }

        let failed = errors.len();
        self.audit(
            "delete_disabled_credentials",
            "credential",
            None,
            failed == 0,
            (failed > 0).then(|| format!("{} 个已禁用凭据删除失败", failed)),
            json!({
                "totalMatched": total_matched,
                "success": success,
                "failed": failed,
            }),
        );

        Ok(BulkCredentialActionResponse {
            total_matched,
            total_attempted: total_matched,
            success,
            failed,
            skipped: 0,
            errors,
        })
    }

    /// 按指定 ID 批量删除凭据，启用和禁用账号均可。
    pub async fn batch_delete_credentials(
        &self,
        request: BatchDeleteCredentialsRequest,
    ) -> Result<BulkCredentialActionResponse, AdminServiceError> {
        let disable_first = request.disable_first;
        let mut ids = request.ids;
        ids.sort_unstable();
        ids.dedup();
        let total_matched = ids.len();
        let mut success = 0usize;
        let mut disabled_before_delete = 0usize;
        let mut errors = Vec::new();

        for id in ids {
            let mut disabled_for_delete = false;
            if disable_first {
                let current = self
                    .token_manager
                    .base_snapshot()
                    .entries
                    .into_iter()
                    .find(|entry| entry.id == id);
                if let Some(entry) = current {
                    disabled_for_delete = true;
                    if !entry.disabled {
                        match self.set_disabled(id, true).await {
                            Ok(()) => disabled_before_delete += 1,
                            Err(err) => {
                                errors.push(BulkCredentialActionError {
                                    id,
                                    message: err.to_string(),
                                });
                                continue;
                            }
                        }
                    }
                }
            }
            match self.delete_credential(id).await {
                Ok(()) => success += 1,
                Err(err) => {
                    let mut message = err.to_string();
                    if disable_first && disabled_for_delete {
                        message = format!("已禁用但未删除：{}", message);
                    }
                    errors.push(BulkCredentialActionError { id, message });
                }
            }
        }

        let failed = errors.len();
        self.audit(
            "batch_delete_credentials",
            "credential",
            None,
            failed == 0,
            (failed > 0).then(|| format!("{} 个账号删除失败", failed)),
            json!({
                "total": total_matched,
                "success": success,
                "failed": failed,
                "disableFirst": disable_first,
                "disabledBeforeDelete": disabled_before_delete,
            }),
        );

        Ok(BulkCredentialActionResponse {
            total_matched,
            total_attempted: total_matched,
            success,
            failed,
            skipped: 0,
            errors,
        })
    }

    /// 查询请求级 usage 记录。
    pub fn get_usage_records(&self, query: UsageRecordQuery) -> UsageRecordsResult {
        let mut result = self.usage_recorder.query(query);
        self.enrich_usage_record_labels(&mut result.records);
        result
    }

    /// 分页查询请求级 usage 记录。
    pub fn get_usage_records_page(
        &self,
        query: UsageRecordQuery,
        page: usize,
        limit: usize,
    ) -> UsageRecordsPageResult {
        let mut result = self.usage_recorder.query_page(query, page, limit);
        self.enrich_usage_record_labels(&mut result.records);
        result
    }

    fn enrich_usage_record_labels(&self, records: &mut [UsageRecord]) {
        let mut missing_ids = HashSet::new();
        for record in records.iter() {
            if let Some(id) = record.credential_id
                && record
                    .credential_label
                    .as_deref()
                    .is_none_or(|label| label.trim().is_empty())
            {
                missing_ids.insert(id);
            }
            for attempt in &record.credential_attempts {
                if attempt
                    .credential_label
                    .as_deref()
                    .is_none_or(|label| label.trim().is_empty())
                {
                    missing_ids.insert(attempt.credential_id);
                }
            }
            if let Some(samples) = record
                .error_metadata
                .as_ref()
                .and_then(|metadata| metadata.get("selectionFailure"))
                .and_then(|failure| failure.get("sampledAccounts"))
                .and_then(serde_json::Value::as_array)
            {
                for id in samples.iter().filter_map(|sample| {
                    let has_label = sample
                        .get("accountLabel")
                        .and_then(serde_json::Value::as_str)
                        .is_some_and(|label| !label.trim().is_empty());
                    (!has_label)
                        .then(|| sample.get("accountId").and_then(serde_json::Value::as_u64))
                        .flatten()
                }) {
                    missing_ids.insert(id);
                }
            }
        }
        let current_labels = self
            .token_manager
            .credential_display_labels(&missing_ids.into_iter().collect::<Vec<_>>());

        for record in records {
            let mut labels: HashMap<u64, String> = HashMap::new();
            if let (Some(id), Some(label)) =
                (record.credential_id, record.credential_label.as_ref())
                && !label.trim().is_empty()
            {
                labels.insert(id, label.clone());
            }
            for attempt in &record.credential_attempts {
                if let Some(label) = attempt
                    .credential_label
                    .as_ref()
                    .filter(|label| !label.trim().is_empty())
                {
                    labels
                        .entry(attempt.credential_id)
                        .or_insert_with(|| label.clone());
                }
            }

            let label_for = |id: u64| {
                labels
                    .get(&id)
                    .cloned()
                    .or_else(|| current_labels.get(&id).cloned())
            };
            if let Some(id) = record.credential_id
                && record
                    .credential_label
                    .as_deref()
                    .is_none_or(|label| label.trim().is_empty())
            {
                record.credential_label = label_for(id);
            }
            for attempt in &mut record.credential_attempts {
                if attempt
                    .credential_label
                    .as_deref()
                    .is_none_or(|label| label.trim().is_empty())
                {
                    attempt.credential_label = label_for(attempt.credential_id);
                }
            }
            if let Some(samples) = record
                .error_metadata
                .as_mut()
                .and_then(|metadata| metadata.get_mut("selectionFailure"))
                .and_then(|failure| failure.get_mut("sampledAccounts"))
                .and_then(serde_json::Value::as_array_mut)
            {
                for sample in samples {
                    let Some(id) = sample.get("accountId").and_then(serde_json::Value::as_u64)
                    else {
                        continue;
                    };
                    let Some(label) = label_for(id) else {
                        continue;
                    };
                    if let Some(sample) = sample.as_object_mut() {
                        let has_label = sample
                            .get("accountLabel")
                            .and_then(serde_json::Value::as_str)
                            .is_some_and(|existing| !existing.trim().is_empty());
                        if !has_label {
                            sample.insert("accountLabel".to_string(), label.into());
                        }
                    }
                }
            }
        }
    }

    /// 获取 usage 汇总。
    pub fn get_usage_summary(&self) -> UsageSummary {
        let high_cache_threshold = self.token_manager.runtime_config().high_cache_threshold;
        let cache_key = admin_usage_summary_cache_key(high_cache_threshold);
        if let Some(cached) = self.read_admin_cache::<UsageSummary>(&cache_key) {
            return cached;
        }

        let summary = self.usage_recorder.summary(high_cache_threshold);
        self.write_usage_admin_cache(cache_key, summary.clone(), ADMIN_USAGE_CACHE_TTL_SECS);
        summary
    }

    /// 获取 Redis-first 聚合的 usage 仪表盘数据。
    ///
    /// Redis 为空或未初始化时回退 PgSQL rollup，避免冷启动没有历史窗口数据。
    pub fn get_usage_dashboard(
        &self,
        timezone: Option<String>,
    ) -> Result<UsageDashboardResponse, AdminServiceError> {
        let high_cache_threshold = self.token_manager.runtime_config().high_cache_threshold;
        let cache_key = admin_usage_dashboard_cache_key(timezone.as_deref(), high_cache_threshold);
        if let Some(cached) = self.read_admin_cache::<UsageDashboardResponse>(&cache_key) {
            return Ok(cached);
        }

        let dashboard = self
            .usage_recorder
            .dashboard(timezone.as_deref(), high_cache_threshold)
            .map_err(|err| AdminServiceError::InternalError(err.to_string()))?;
        self.write_usage_admin_cache(cache_key, dashboard.clone(), ADMIN_USAGE_CACHE_TTL_SECS);
        Ok(dashboard)
    }

    pub fn get_usage_dashboard_overview(
        &self,
        timezone: Option<String>,
        range: Option<String>,
        from: Option<String>,
        to: Option<String>,
        granularity: Option<String>,
        top_n: Option<usize>,
    ) -> Result<UsageOverviewResponse, AdminServiceError> {
        let spec = self.resolve_usage_overview_spec(
            timezone.as_deref(),
            range.as_deref(),
            from.as_deref(),
            to.as_deref(),
            granularity.as_deref(),
            top_n,
        )?;
        self.get_cached_usage_dashboard_overview(spec)
    }

    fn get_cached_usage_dashboard_overview(
        &self,
        spec: UsageOverviewSpec,
    ) -> Result<UsageOverviewResponse, AdminServiceError> {
        let cache_key = admin_usage_overview_cache_key(&spec);
        if let Some(cached) = self.read_admin_cache::<UsageOverviewResponse>(&cache_key) {
            return Ok(cached);
        }

        let overview = self
            .usage_recorder
            .dashboard_overview(spec)
            .map_err(|err| AdminServiceError::InternalError(err.to_string()))?;
        self.write_usage_admin_cache(cache_key, overview.clone(), ADMIN_USAGE_CACHE_TTL_SECS);
        Ok(overview)
    }

    fn resolve_usage_overview_spec(
        &self,
        timezone: Option<&str>,
        range: Option<&str>,
        from: Option<&str>,
        to: Option<&str>,
        granularity: Option<&str>,
        top_n: Option<usize>,
    ) -> Result<crate::anthropic::usage::UsageOverviewSpec, AdminServiceError> {
        resolve_usage_overview_spec(Utc::now(), timezone, range, from, to, granularity, top_n)
            .map_err(|err| AdminServiceError::InvalidCredential(err.to_string()))
    }

    pub fn get_usage_dashboard_overview_summary(
        &self,
        timezone: Option<String>,
        range: Option<String>,
        from: Option<String>,
        to: Option<String>,
        granularity: Option<String>,
        top_n: Option<usize>,
    ) -> Result<UsageOverviewSummaryResponse, AdminServiceError> {
        let spec = self.resolve_usage_overview_spec(
            timezone.as_deref(),
            range.as_deref(),
            from.as_deref(),
            to.as_deref(),
            granularity.as_deref(),
            top_n,
        )?;
        let overview = self.get_cached_usage_dashboard_overview(spec)?;
        Ok(UsageOverviewSummaryResponse {
            generated_at: overview.generated_at.clone(),
            timezone: overview.timezone.clone(),
            range: overview.range.clone(),
            totals: overview.totals,
            external: crate::anthropic::usage::UsageOverviewExternalSummary {
                raw_cost_usd: overview.external.raw_cost_usd,
                shaped_cost_usd: overview.external.shaped_cost_usd,
                uplifted_cost_usd: overview.external.uplifted_cost_usd,
                reported_cost_usd: overview.external.reported_cost_usd,
                billable_cost_usd: overview.external.billable_cost_usd,
                profit_usd: overview.external.profit_usd,
                cost_floor_delta_usd: overview.external.cost_floor_delta_usd,
                cost_floor_applied_requests: overview.external.cost_floor_applied_requests,
            },
            local: crate::anthropic::usage::UsageOverviewLocalSummary {
                active_accounts: overview.local.active_accounts,
                accounts_total: overview.local.accounts_total,
            },
        })
    }

    pub fn get_usage_dashboard_overview_series(
        &self,
        timezone: Option<String>,
        range: Option<String>,
        from: Option<String>,
        to: Option<String>,
        granularity: Option<String>,
        top_n: Option<usize>,
    ) -> Result<UsageOverviewSeriesResponse, AdminServiceError> {
        let spec = self.resolve_usage_overview_spec(
            timezone.as_deref(),
            range.as_deref(),
            from.as_deref(),
            to.as_deref(),
            granularity.as_deref(),
            top_n,
        )?;
        let overview = self.get_cached_usage_dashboard_overview(spec)?;
        Ok(UsageOverviewSeriesResponse {
            generated_at: overview.generated_at,
            timezone: overview.timezone,
            range: overview.range,
            series: overview.series,
            series_groups: overview.series_groups,
        })
    }

    pub fn get_usage_dashboard_overview_local(
        &self,
        timezone: Option<String>,
        range: Option<String>,
        from: Option<String>,
        to: Option<String>,
        granularity: Option<String>,
        top_n: Option<usize>,
    ) -> Result<UsageOverviewLocalResponse, AdminServiceError> {
        let spec = self.resolve_usage_overview_spec(
            timezone.as_deref(),
            range.as_deref(),
            from.as_deref(),
            to.as_deref(),
            granularity.as_deref(),
            top_n,
        )?;
        let overview = self.get_cached_usage_dashboard_overview(spec)?;
        Ok(UsageOverviewLocalResponse {
            generated_at: overview.generated_at,
            timezone: overview.timezone,
            range: overview.range,
            local: overview.local,
        })
    }

    pub fn get_usage_dashboard_overview_external(
        &self,
        timezone: Option<String>,
        range: Option<String>,
        from: Option<String>,
        to: Option<String>,
        granularity: Option<String>,
        top_n: Option<usize>,
    ) -> Result<UsageOverviewExternalResponse, AdminServiceError> {
        let spec = self.resolve_usage_overview_spec(
            timezone.as_deref(),
            range.as_deref(),
            from.as_deref(),
            to.as_deref(),
            granularity.as_deref(),
            top_n,
        )?;
        let overview = self.get_cached_usage_dashboard_overview(spec)?;
        Ok(UsageOverviewExternalResponse {
            generated_at: overview.generated_at,
            timezone: overview.timezone,
            range: overview.range,
            external: overview.external,
        })
    }

    pub fn get_usage_dashboard_overview_rankings(
        &self,
        timezone: Option<String>,
        range: Option<String>,
        from: Option<String>,
        to: Option<String>,
        granularity: Option<String>,
        top_n: Option<usize>,
    ) -> Result<UsageOverviewRankingsResponse, AdminServiceError> {
        let spec = self.resolve_usage_overview_spec(
            timezone.as_deref(),
            range.as_deref(),
            from.as_deref(),
            to.as_deref(),
            granularity.as_deref(),
            top_n,
        )?;
        let overview = self.get_cached_usage_dashboard_overview(spec)?;
        Ok(UsageOverviewRankingsResponse {
            generated_at: overview.generated_at,
            timezone: overview.timezone,
            range: overview.range,
            total_requests: overview.totals.all.requests,
            total_local_requests: overview.totals.local.requests,
            total_errors: overview.totals.all.error_requests,
            top_models: overview.top_models,
            top_accounts: overview.top_accounts,
            top_keys: overview.top_keys,
            top_paths: overview.top_paths,
            top_errors: overview.top_errors,
        })
    }

    pub fn get_usage_dashboard_windows(
        &self,
        timezone: Option<String>,
    ) -> Result<crate::anthropic::usage::UsageDashboardWindowsResponse, AdminServiceError> {
        let high_cache_threshold = self.token_manager.runtime_config().high_cache_threshold;
        self.usage_recorder
            .dashboard_windows(timezone.as_deref(), high_cache_threshold)
            .map_err(|err| AdminServiceError::InternalError(err.to_string()))
    }

    pub fn get_usage_dashboard_series(
        &self,
        timezone: Option<String>,
    ) -> Result<crate::anthropic::usage::UsageDashboardSeriesResponse, AdminServiceError> {
        self.usage_recorder
            .dashboard_series(timezone.as_deref())
            .map_err(|err| AdminServiceError::InternalError(err.to_string()))
    }

    pub fn get_usage_dashboard_top(
        &self,
        timezone: Option<String>,
        window_key: Option<String>,
    ) -> Result<crate::anthropic::usage::UsageDashboardTopResponse, AdminServiceError> {
        self.usage_recorder
            .dashboard_top(timezone.as_deref(), window_key.as_deref())
            .map_err(|err| AdminServiceError::InternalError(err.to_string()))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn get_usage_dashboard_accounts(
        &self,
        timezone: Option<String>,
        window_key: Option<String>,
        page: usize,
        page_size: usize,
        q: Option<String>,
        status: Option<String>,
        sort_by: Option<String>,
        sort_order: Option<String>,
    ) -> UsageDashboardAccountsResponse {
        let page = page.max(1);
        let page_size = if page_size == 0 {
            50
        } else {
            page_size.clamp(20, 200)
        };
        let requested_window = window_key
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or("today");
        let (_, _, _, _, _, _, _, credentials) =
            self.credential_status_items(CredentialStatusBuildOptions::LIGHT);
        let credential_ids: Vec<u64> = credentials.iter().map(|credential| credential.id).collect();
        let (generated_at, resolved_timezone, resolved_window_key, aggregates, complete, reason) =
            match self.usage_recorder.dashboard_credential_aggregates(
                timezone.as_deref(),
                requested_window,
                &credential_ids,
            ) {
                Ok((generated_at, timezone, window_key, aggregates)) => {
                    (generated_at, timezone, window_key, aggregates, true, None)
                }
                Err(err) => {
                    tracing::warn!(error = %err, "读取 dashboard 全量账号统计失败");
                    (
                        Utc::now().to_rfc3339(),
                        crate::anthropic::usage::usage_dashboard_timezone(timezone.as_deref()).0,
                        requested_window.to_string(),
                        Vec::new(),
                        false,
                        Some(err.to_string()),
                    )
                }
            };

        let aggregate_by_id: HashMap<u64, UsageDashboardCredentialAggregate> = aggregates
            .into_iter()
            .map(|aggregate| (aggregate.credential_id, aggregate))
            .collect();

        // Account info is a persisted snapshot. Loading it is read-only and
        // must never trigger a token refresh or an upstream usage probe.
        let account_info = match block_on_admin_store({
            let store = self.postgres_store.clone();
            async move { store.load_credential_account_info().await }
        }) {
            Ok(info) => info,
            Err(err) => {
                tracing::warn!("加载 dashboard 账号积分快照失败: {}", err);
                HashMap::new()
            }
        };

        let configured_local_accounts = credentials.len();
        let window_active_local_accounts = credentials
            .iter()
            .filter(|credential| {
                aggregate_by_id
                    .get(&credential.id)
                    .is_some_and(|usage| usage.window_requests > 0)
            })
            .count();
        let window_idle_local_accounts =
            configured_local_accounts.saturating_sub(window_active_local_accounts);

        let q = q
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_lowercase);
        let status = status
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty() && *value != "all")
            .map(str::to_lowercase);

        let mut items: Vec<UsageDashboardAccountItem> = credentials
            .iter()
            .filter(|credential| {
                let status_matches = match status.as_deref() {
                    Some("enabled") => !credential.disabled,
                    Some("disabled") => credential.disabled,
                    Some("active") => aggregate_by_id
                        .get(&credential.id)
                        .is_some_and(|usage| usage.window_requests > 0),
                    Some("idle") => aggregate_by_id
                        .get(&credential.id)
                        .is_none_or(|usage| usage.window_requests == 0),
                    _ => true,
                };
                if !status_matches {
                    return false;
                }
                q.as_deref().is_none_or(|query| {
                    let haystack = format!(
                        "{} {} {} {}",
                        credential.id,
                        credential.email.as_deref().unwrap_or_default(),
                        credential.subscription_title.as_deref().unwrap_or_default(),
                        credential.endpoint
                    )
                    .to_lowercase();
                    haystack.contains(query)
                })
            })
            .map(|credential| {
                let usage = aggregate_by_id
                    .get(&credential.id)
                    .cloned()
                    .unwrap_or_default();
                let info = account_info.get(&credential.id).map(account_info_from_row);
                UsageDashboardAccountItem {
                    id: credential.id,
                    email: credential.email.clone(),
                    label: credential
                        .email
                        .clone()
                        .unwrap_or_else(|| format!("账号 #{}", credential.id)),
                    auth_method: credential.auth_method.clone(),
                    provider: credential.provider.clone(),
                    endpoint: credential.endpoint.clone(),
                    subscription_title: credential.subscription_title.clone(),
                    disabled: credential.disabled,
                    is_current: credential.is_current,
                    in_flight_requests: credential.in_flight_requests,
                    rate_limited: credential.rate_limited,
                    cooled_down: credential.cooled_down,
                    rpm: credential.rpm,
                    max_concurrent_requests: credential.max_concurrent_requests,
                    credit_limit: info.as_ref().map(|value| value.credit_limit),
                    credit_remaining: info.as_ref().map(|value| value.credit_remaining),
                    // 直接用上游已用量：「上限 − 剩余」在超额时会封顶在上限。
                    credit_used: info.as_ref().map(|value| value.current_usage.max(0.0)),
                    account_info_checked_at: info.as_ref().map(|value| value.checked_at.clone()),
                    window_requests: usage.window_requests,
                    window_error_requests: usage.window_error_requests,
                    window_total_input_tokens: usage.window_total_input_tokens,
                    window_total_output_tokens: usage.window_total_output_tokens,
                    window_estimated_cost_usd: usage.window_estimated_cost_usd,
                    window_original_cost_usd: usage.window_original_cost_usd,
                    window_kiro_metering_usage: usage.window_kiro_metering_usage,
                    window_priced_requests: usage.window_priced_requests,
                    window_unpriced_requests: usage.window_unpriced_requests,
                    lifetime_requests: usage.lifetime_requests,
                    lifetime_error_requests: usage.lifetime_error_requests,
                    lifetime_total_input_tokens: usage.lifetime_total_input_tokens,
                    lifetime_total_output_tokens: usage.lifetime_total_output_tokens,
                    lifetime_estimated_cost_usd: usage.lifetime_estimated_cost_usd,
                    lifetime_original_cost_usd: usage.lifetime_original_cost_usd,
                    lifetime_kiro_metering_usage: usage.lifetime_kiro_metering_usage,
                    lifetime_priced_requests: usage.lifetime_priced_requests,
                    lifetime_unpriced_requests: usage.lifetime_unpriced_requests,
                }
            })
            .collect();

        let sort_by = sort_by
            .as_deref()
            .unwrap_or("window_requests")
            .trim()
            .to_ascii_lowercase();
        let descending = !matches!(
            sort_order.as_deref().map(str::trim),
            Some("asc") | Some("ascending")
        );
        items.sort_by(|a, b| {
            let ordering = match sort_by.as_str() {
                "id" => a.id.cmp(&b.id),
                "window_error_requests" | "errors" => {
                    a.window_error_requests.cmp(&b.window_error_requests)
                }
                "window_estimated_cost_usd" | "cost" => a
                    .window_estimated_cost_usd
                    .total_cmp(&b.window_estimated_cost_usd),
                "lifetime_requests" => a.lifetime_requests.cmp(&b.lifetime_requests),
                "lifetime_estimated_cost_usd" => a
                    .lifetime_estimated_cost_usd
                    .total_cmp(&b.lifetime_estimated_cost_usd),
                _ => a.window_requests.cmp(&b.window_requests),
            };
            let ordering = if descending {
                ordering.reverse()
            } else {
                ordering
            };
            ordering.then_with(|| a.id.cmp(&b.id))
        });

        let filtered_total = items.len();
        let total_pages = total_pages(filtered_total, page_size);
        let start = page.saturating_sub(1).saturating_mul(page_size);
        let items = items.into_iter().skip(start).take(page_size).collect();

        UsageDashboardAccountsResponse {
            generated_at,
            timezone: resolved_timezone,
            window_key: resolved_window_key,
            page,
            page_size,
            total: configured_local_accounts,
            filtered_total,
            total_pages,
            configured_local_accounts,
            window_active_local_accounts,
            window_idle_local_accounts,
            complete,
            reason,
            items,
        }
    }

    pub fn get_usage_dashboard_breakdown(
        &self,
        timezone: Option<String>,
        window_key: String,
    ) -> Result<crate::anthropic::usage::UsageDashboardBreakdownResponse, AdminServiceError> {
        self.usage_recorder
            .dashboard_breakdown(timezone.as_deref(), &window_key)
            .map_err(|err| AdminServiceError::InternalError(err.to_string()))
    }

    pub fn get_usage_dashboard_external_pool_billing(
        &self,
        timezone: Option<String>,
        window_key: String,
    ) -> Result<crate::anthropic::usage::UsageDashboardExternalPoolBillingResponse, AdminServiceError>
    {
        self.usage_recorder
            .dashboard_external_pool_billing(timezone.as_deref(), &window_key)
            .map_err(|err| AdminServiceError::InternalError(err.to_string()))
    }

    pub fn get_usage_dashboard_external_pool_risk(
        &self,
        query: UsageExternalPoolRiskQuery,
    ) -> Result<UsageExternalPoolRiskResponse, AdminServiceError> {
        let config = self.token_manager.runtime_config();
        let cost_config = UsageExternalPoolRiskCostConfig {
            cost_floor_enabled: config
                .external_pools
                .external_pool_usage_projection_cost_floor_enabled,
            cost_floor_margin_percent: config
                .external_pools
                .external_pool_usage_projection_cost_floor_margin_percent,
        };
        self.usage_recorder
            .external_pool_usage_risk(query, cost_config)
            .map_err(|err| AdminServiceError::InternalError(err.to_string()))
    }

    /// 获取 usage 持久化 writer 状态。该状态只用于观测，不参与调度。
    pub fn get_usage_writer_stats(&self) -> UsageRecorderStats {
        self.usage_recorder.writer_stats()
    }

    /// 获取模型价格同步状态。
    pub fn get_model_pricing(&self) -> PricingStatus {
        self.pricing_catalog.status_for_models(
            self.model_capabilities
                .status()
                .models
                .into_iter()
                .map(|item| item.model),
        )
    }

    /// 手动同步模型价格。失败不影响调度，只体现在返回状态的 last_error。
    pub async fn sync_model_pricing(&self) -> PricingStatus {
        let _pricing_guard = self.pricing_catalog.mutation_guard().await;
        let mut status = self.pricing_catalog.sync().await;
        if let Err(err) = self.postgres_store.save_pricing_status(&status).await {
            tracing::warn!("保存手动同步后的模型价格到 PgSQL 失败: {}", err);
            if status.last_error.is_none() {
                status.last_error = Some(format!("价格已同步，但保存到 PgSQL 失败: {}", err));
            }
        }
        self.audit(
            "sync_model_pricing",
            "model_pricing",
            None,
            status.last_error.is_none(),
            status.last_error.clone(),
            json!({ "source": status.source, "modelCount": status.model_count }),
        );
        status
    }

    /// 仅调整目录的可发现性，保留调度与计价权限。
    pub async fn set_model_listed(
        &self,
        model: &str,
        listed: bool,
    ) -> Result<ModelCapabilitiesStatus, AdminServiceError> {
        let model = normalize_model_id(model);
        let status = self.model_capabilities.status();
        let item = status
            .models
            .iter()
            .find(|item| item.model == model)
            .ok_or_else(|| AdminServiceError::InvalidCredential("型号不在目录中".to_string()))?;
        self.postgres_store
            .set_model_listed(item, listed)
            .await
            .map_err(|error| {
                AdminServiceError::InternalError(format!("保存展示开关失败: {error}"))
            })?;
        self.audit(
            "set_model_listed",
            "model_capability",
            Some(model.clone()),
            true,
            None,
            json!({"listed":listed}),
        );
        Ok(self.model_capabilities.set_listed(&model, listed))
    }

    pub fn get_model_capabilities(&self) -> ModelCapabilitiesStatus {
        self.model_capabilities.status()
    }

    /// 返回强制映射配置使用的官方 Claude 目录、Kiro 同步目录和手动目录。
    pub fn forced_model_catalog(&self) -> serde_json::Value {
        let official = crate::anthropic::forced_model::display_model_listing()
            .into_iter()
            .map(|model| {
                serde_json::json!({
                    "model": model.id,
                    "displayName": model.display_name,
                    "maxInputTokens": model.max_input_tokens,
                    "maxOutputTokens": model.max_tokens,
                    "source": "claude-official",
                })
            })
            .collect::<Vec<_>>();
        let mut kiro = Vec::new();
        let mut custom = Vec::new();
        for item in self.model_capabilities.status().models {
            let value = serde_json::to_value(&item).unwrap_or_else(|_| {
                serde_json::json!({
                    "model": item.model.clone(),
                })
            });
            if item.source.as_deref() == Some(crate::anthropic::model_capabilities::MANUAL_SOURCE) {
                custom.push(value);
            } else {
                kiro.push(value);
            }
        }
        serde_json::json!({
            "official": official,
            "kiro": kiro,
            "custom": custom,
        })
    }

    /// 手动同步 Kiro 模型能力。失败不影响调度，只体现在返回状态的 last_error。
    pub async fn sync_model_capabilities(
        &self,
        credential_ids: Vec<u64>,
    ) -> ModelCapabilitiesStatus {
        let mut selected_ids = credential_ids;
        selected_ids.sort_unstable();
        selected_ids.dedup();
        let truncated_count = selected_ids.len().saturating_sub(32);
        if selected_ids.len() > 32 {
            selected_ids.truncate(32);
        }
        let status = if selected_ids.is_empty() {
            self.kiro_provider
                .list_available_models()
                .await
                .map(|models| self.model_capabilities.sync_from_kiro_catalog(models))
        } else {
            let mut merged_models = Vec::new();
            let mut errors = Vec::new();
            let mut successful_count = 0usize;
            if truncated_count > 0 {
                errors.push(format!(
                    "选择了 {} 个账号，本次最多同步前 32 个账号",
                    truncated_count + selected_ids.len()
                ));
            }
            for id in &selected_ids {
                match self
                    .kiro_provider
                    .list_available_models_for_credential(*id)
                    .await
                {
                    Ok(models) if !models.is_empty() => {
                        successful_count += 1;
                        merged_models.extend(models);
                    }
                    Ok(_) => errors.push(format!("账号 #{} 返回空模型列表", id)),
                    Err(err) => errors.push(format!("账号 #{}: {}", id, err)),
                }
            }
            if merged_models.is_empty() {
                Err(anyhow::anyhow!(errors.join("; ")))
            } else {
                let cohort_keys = self
                    .kiro_provider
                    .model_capability_cohort_keys_for_credentials(&selected_ids);
                let complete = errors.is_empty() && !cohort_keys.is_empty();
                let successful_cohort_count = if complete {
                    cohort_keys.len()
                } else {
                    successful_count.min(cohort_keys.len())
                };
                let catalog = KiroAvailableModelCatalog {
                    models: merged_models,
                    capability_cohort_keys: cohort_keys.clone(),
                    successful_cohort_count,
                    cohort_count: cohort_keys.len(),
                    complete,
                };
                let mut status = Ok(self.model_capabilities.sync_from_kiro_catalog(catalog));
                if !errors.is_empty() {
                    status = Ok(self.model_capabilities.record_sync_error(format!(
                        "已同步 {} 个账号，但部分账号失败或被截断：{}",
                        successful_count,
                        errors.join("; ")
                    )));
                }
                status
            }
        };
        let status = match status {
            Err(err) => {
                tracing::warn!(
                    credential_ids = ?selected_ids,
                    "同步 Kiro 模型能力失败，不影响请求调度: {}",
                    err
                );
                self.model_capabilities.record_sync_error(err.to_string())
            }
            Ok(status) => status,
        };
        let mut status = status;
        if let Err(err) = self
            .postgres_store
            .save_model_capabilities_status(&status)
            .await
        {
            tracing::warn!("保存模型能力到 PgSQL 失败: {}", err);
            if status.last_error.is_none() {
                status.last_error = Some(format!("模型能力已同步，但保存到 PgSQL 失败: {}", err));
            }
        }
        self.audit(
            "sync_model_capabilities",
            "model_capabilities",
            None,
            status.last_error.is_none(),
            status.last_error.clone(),
            json!({
                "source": status.source,
                "modelCount": status.model_count,
                "credentialIds": selected_ids
            }),
        );
        status
    }

    /// 添加或更新手动模型补充。手动项参与模型解析和可选计价。
    pub async fn upsert_manual_model(
        &self,
        req: UpsertManualModelRequest,
    ) -> Result<ManualModelResponse, AdminServiceError> {
        let _pricing_guard = self.pricing_catalog.mutation_guard().await;
        let item = manual_model_item_from_request(req.clone())?;
        let clear_pricing = req.clear_pricing;
        let pricing = req
            .pricing
            .as_ref()
            .map(|pricing| {
                pricing.to_pricing().ok_or_else(|| {
                    AdminServiceError::InvalidCredential(
                        "手动模型价格必须是有效的非负数字".to_string(),
                    )
                })
            })
            .transpose()?;
        let has_pricing = pricing.is_some();
        self.postgres_store
            .save_manual_model(&item, pricing, clear_pricing)
            .await
            .map_err(|err| {
                AdminServiceError::InternalError(format!("保存手动模型失败: {}", err))
            })?;
        self.model_capabilities.upsert_manual_model(item.clone());

        if let Some(pricing) = pricing {
            self.pricing_catalog
                .upsert_manual_price(&item.model, pricing);
        } else if clear_pricing {
            self.pricing_catalog.delete_manual_price(&item.model);
        }

        self.audit(
            "upsert_manual_model",
            "model_capabilities",
            Some(item.model.clone()),
            true,
            None,
            json!({
                "model": item.model,
                "hasPricing": has_pricing,
                "clearPricing": clear_pricing,
                "source": MANUAL_SOURCE,
            }),
        );
        Ok(ManualModelResponse::new(item.model, "手动模型已保存"))
    }

    /// 删除手动模型补充。只允许删除 source=manual 的模型，避免误删上游同步模型。
    pub async fn delete_manual_model(
        &self,
        model: String,
    ) -> Result<ManualModelResponse, AdminServiceError> {
        let _pricing_guard = self.pricing_catalog.mutation_guard().await;
        let model = normalize_model_id(&model);
        validate_manual_model_id(&model)?;
        let removed = self
            .postgres_store
            .delete_manual_model(&model)
            .await
            .map_err(|err| {
                AdminServiceError::InternalError(format!("删除手动模型失败: {}", err))
            })?;
        if !removed {
            return Err(AdminServiceError::InvalidCredential(format!(
                "手动模型不存在或该模型不是手动添加: {}",
                model
            )));
        }
        self.model_capabilities.delete_manual_model(&model);
        self.pricing_catalog.delete_manual_price(&model);
        self.audit(
            "delete_manual_model",
            "model_capabilities",
            Some(model.clone()),
            true,
            None,
            json!({ "model": model, "source": MANUAL_SOURCE }),
        );
        Ok(ManualModelResponse::new(model, "手动模型已删除"))
    }

    pub async fn upsert_manual_model_price(
        &self,
        req: UpsertManualModelPriceRequest,
    ) -> Result<ManualModelResponse, AdminServiceError> {
        let _pricing_guard = self.pricing_catalog.mutation_guard().await;
        let model = normalize_model_id(&req.model);
        validate_manual_model_id(&model)?;
        let pricing = req.pricing.to_pricing().ok_or_else(|| {
            AdminServiceError::InvalidCredential("模型价格必须是有效的非负数字".to_string())
        })?;
        if !pricing.is_usable() {
            return Err(AdminServiceError::InvalidCredential(
                "输入价和输出价不能同时为 0".to_string(),
            ));
        }
        self.postgres_store
            .save_manual_model_pricing(&model, pricing)
            .await
            .map_err(|err| {
                AdminServiceError::InternalError(format!("保存模型价格失败: {}", err))
            })?;
        self.pricing_catalog.upsert_manual_price(&model, pricing);
        self.audit(
            "upsert_manual_model_price",
            "model_pricing",
            Some(model.clone()),
            true,
            None,
            json!({ "model": model, "source": crate::anthropic::pricing::MANUAL_PRICING_SOURCE }),
        );
        Ok(ManualModelResponse::new(model, "模型价格已保存"))
    }

    pub async fn delete_manual_model_price(
        &self,
        model: String,
    ) -> Result<ManualModelResponse, AdminServiceError> {
        let _pricing_guard = self.pricing_catalog.mutation_guard().await;
        let model = normalize_model_id(&model);
        validate_manual_model_id(&model)?;
        let removed = self
            .postgres_store
            .delete_manual_model_pricing(&model)
            .await
            .map_err(|err| {
                AdminServiceError::InternalError(format!("删除模型价格失败: {}", err))
            })?;
        self.pricing_catalog.delete_manual_price(&model);
        if !removed {
            return Err(AdminServiceError::InvalidCredential(format!(
                "手动价格不存在或该模型不是手动价格: {}",
                model
            )));
        }
        self.audit(
            "delete_manual_model_price",
            "model_pricing",
            Some(model.clone()),
            true,
            None,
            json!({ "model": model, "source": crate::anthropic::pricing::MANUAL_PRICING_SOURCE }),
        );
        Ok(ManualModelResponse::new(model, "模型价格已删除"))
    }

    /// 订阅等级模型列表：每个已知等级一行，附带该等级的账号数。
    pub fn get_subscription_model_lists(&self) -> SubscriptionModelListsResponse {
        const TIERS: [&str; 6] = ["free", "students", "pro", "pro_plus", "pro_max", "power"];
        let config = self.token_manager.runtime_config();
        let snapshot = self.token_manager.snapshot();
        let mut counts: HashMap<&'static str, (usize, usize)> = HashMap::new();
        for entry in &snapshot.entries {
            let tier = crate::model::model_support::subscription_tier_key(
                entry.subscription_title.as_deref(),
            );
            let count = counts.entry(tier).or_default();
            count.0 += 1;
            if entry.model_filter_mode == crate::model::model_support::ModelFilterMode::Allowlist
                && entry.supported_models.is_empty()
            {
                count.1 += 1;
            }
        }
        let mut tiers: Vec<String> = TIERS.iter().map(|tier| tier.to_string()).collect();
        for tier in config.subscription_model_lists.keys() {
            if !tiers.contains(tier) {
                tiers.push(tier.clone());
            }
        }
        let items = tiers
            .into_iter()
            .map(|tier| {
                let list = config.subscription_model_lists.get(&tier);
                let (credential_count, tier_limited_count) =
                    counts.get(tier.as_str()).copied().unwrap_or_default();
                SubscriptionModelListItem {
                    metadata: list.map(|list| list.metadata.clone()).unwrap_or_default(),
                    credentials: snapshot
                        .entries
                        .iter()
                        .filter(|entry| {
                            crate::model::model_support::subscription_tier_key(
                                entry.subscription_title.as_deref(),
                            ) == tier
                        })
                        .map(|entry| crate::admin::types::SubscriptionModelCredential {
                            id: entry.id,
                            disabled: entry.disabled,
                        })
                        .collect(),
                    label: subscription_label(&tier).to_string(),
                    models: list.map(|list| list.models.clone()).unwrap_or_default(),
                    source: list.map(|list| list.source.clone()),
                    updated_at: list.and_then(|list| list.updated_at.clone()),
                    source_credential_id: list.and_then(|list| list.source_credential_id),
                    credential_count,
                    tier_limited_count,
                    tier,
                }
            })
            .collect();
        SubscriptionModelListsResponse { items }
    }

    fn validate_subscription_tier(tier: &str) -> Result<String, AdminServiceError> {
        let tier = tier.trim().to_ascii_lowercase();
        if matches!(
            tier.as_str(),
            "free" | "students" | "pro" | "pro_plus" | "pro_max" | "power"
        ) {
            Ok(tier)
        } else {
            Err(AdminServiceError::InvalidCredential(format!(
                "未知订阅等级: {tier}，可选 free、students、pro、pro_plus、pro_max、power"
            )))
        }
    }

    /// 手动设置一个等级的模型列表；空列表删除该等级的列表（不限制）。
    pub fn set_subscription_model_list(
        &self,
        tier: &str,
        req: SetSubscriptionModelListRequest,
    ) -> Result<SubscriptionModelListsResponse, AdminServiceError> {
        let tier = Self::validate_subscription_tier(tier)?;
        let models = normalize_supported_models(req.models);
        let removed = models.is_empty();
        let count = models.len();
        let mut metadata: std::collections::BTreeMap<
            String,
            crate::model::config::SubscriptionModelMetadata,
        > = self
            .token_manager
            .runtime_config()
            .subscription_model_lists
            .get(&tier)
            .map(|list| {
                list.metadata
                    .iter()
                    .filter(|(model, _)| models.contains(model))
                    .map(|(model, data)| (model.clone(), data.clone()))
                    .collect()
            })
            .unwrap_or_default();
        for (model, update) in req.metadata {
            let model = normalize_model_id(&model);
            if !models.contains(&model) {
                continue;
            }
            if update.rate_multiplier.as_ref().is_some_and(|rate| {
                rate.parse::<f64>()
                    .map_or(true, |rate| !rate.is_finite() || rate < 0.0)
            }) || update.max_input_tokens.is_some_and(|tokens| tokens <= 0)
            {
                return Err(AdminServiceError::InvalidCredential(format!(
                    "{model} 的倍率或窗口无效"
                )));
            }
            let existing = metadata.entry(model).or_default();
            if update.rate_multiplier.is_some() {
                existing.rate_multiplier = update.rate_multiplier;
            }
            if update.max_input_tokens.is_some() {
                existing.max_input_tokens = update.max_input_tokens;
            }
            if update.rate_unit.is_some() {
                existing.rate_unit = update.rate_unit;
            }
        }
        let list = crate::model::config::SubscriptionModelList {
            models,
            metadata,
            source: "manual".to_string(),
            updated_at: Some(Utc::now().to_rfc3339()),
            source_credential_id: None,
        };
        let key = tier.clone();
        self.token_manager
            .update_runtime_config(move |config| {
                if removed {
                    config.subscription_model_lists.remove(&key);
                } else {
                    config.subscription_model_lists.insert(key, list);
                }
            })
            .map_err(map_runtime_config_error)?;
        self.audit(
            "set_subscription_model_list",
            "subscription_model_list",
            Some(tier.clone()),
            true,
            None,
            json!({ "tier": tier, "count": count, "removed": removed }),
        );
        Ok(self.get_subscription_model_lists())
    }

    /// 用该等级的一个账号重新获取模型列表并覆盖保存（手动同步）。
    pub async fn sync_subscription_model_list(
        &self,
        tier: &str,
        req: SyncSubscriptionModelListRequest,
    ) -> Result<SubscriptionModelListsResponse, AdminServiceError> {
        let tier = Self::validate_subscription_tier(tier)?;
        let snapshot = self.token_manager.snapshot();
        let credential_id = match req.credential_id {
            Some(id) => {
                let entry = snapshot
                    .entries
                    .iter()
                    .find(|entry| entry.id == id)
                    .ok_or(AdminServiceError::NotFound { id })?;
                let actual = crate::model::model_support::subscription_tier_key(
                    entry.subscription_title.as_deref(),
                );
                if actual != tier {
                    return Err(AdminServiceError::InvalidCredential(format!(
                        "账号 #{id} 的订阅等级是 {actual}，不是 {tier}"
                    )));
                }
                id
            }
            None => snapshot
                .entries
                .iter()
                .filter(|entry| !entry.disabled)
                .find(|entry| {
                    crate::model::model_support::subscription_tier_key(
                        entry.subscription_title.as_deref(),
                    ) == tier
                })
                .map(|entry| entry.id)
                .ok_or_else(|| {
                    AdminServiceError::InvalidCredential(format!(
                        "没有可用的 {} 账号可以获取模型列表",
                        subscription_label(&tier)
                    ))
                })?,
        };
        let discovered = self
            .kiro_provider
            .list_available_models_for_credential(credential_id)
            .await
            .map_err(|error| {
                AdminServiceError::InvalidCredential(format!(
                    "同步账号 #{credential_id} 支持模型失败: {error}"
                ))
            })?;
        let metadata = discovered
            .iter()
            .map(|model| {
                (
                    normalize_model_id(&model.model_id),
                    crate::model::config::SubscriptionModelMetadata::from_kiro(model),
                )
            })
            .collect();
        let models = normalize_supported_models(discovered.into_iter().map(|model| model.model_id));
        if models.is_empty() {
            return Err(AdminServiceError::InvalidCredential(format!(
                "账号 #{credential_id} 返回空模型列表，未保存"
            )));
        }
        let count = models.len();
        let list = crate::model::config::SubscriptionModelList {
            models,
            source: "manual".to_string(),
            updated_at: Some(Utc::now().to_rfc3339()),
            source_credential_id: Some(credential_id),
            metadata,
        };
        let key = tier.clone();
        self.token_manager
            .update_runtime_config(move |config| {
                config.subscription_model_lists.insert(key, list);
            })
            .map_err(map_runtime_config_error)?;
        self.audit(
            "sync_subscription_model_list",
            "subscription_model_list",
            Some(tier.clone()),
            true,
            None,
            json!({ "tier": tier, "count": count, "credentialId": credential_id }),
        );
        Ok(self.get_subscription_model_lists())
    }

    /// 导出完整凭据。仅格式化当前内存快照，不修改凭据状态。
    ///
    /// `selected_ids` 和 `filter` 二选一：前者导出选中账号，后者按账号列表的筛选规则
    /// 导出匹配账号；都为空时导出全部。导出内容只有凭据配置，不带运行状态。
    pub fn export_credentials(
        &self,
        format: &str,
        selected_ids: &[u64],
        filter: Option<&CredentialListQuery>,
    ) -> Result<(String, String, usize), AdminServiceError> {
        if !selected_ids.is_empty() && filter.is_some() {
            return Err(AdminServiceError::InvalidCredential(
                "选中账号和筛选条件不能同时用于导出".to_string(),
            ));
        }
        let mut credentials = self.token_manager.export_credentials();
        let selected_id_set: HashSet<u64> = selected_ids.iter().copied().collect();
        let selected = !selected_id_set.is_empty();
        filter_export_credentials_by_ids(&mut credentials, &selected_id_set)?;
        if let Some(filter) = filter {
            let matching_ids: HashSet<u64> = self
                .credential_status_items(CredentialStatusBuildOptions {
                    include_account_info: true,
                    include_cost_summary: false,
                })
                .7
                .iter()
                .filter(|credential| credential_matches_query(credential, filter))
                .map(|credential| credential.id)
                .collect();
            credentials
                .retain(|credential| credential.id.is_some_and(|id| matching_ids.contains(&id)));
            if credentials.is_empty() {
                return Err(AdminServiceError::InvalidCredential(
                    "当前筛选条件下没有可导出的账号".to_string(),
                ));
            }
        }
        let credential_count = credentials.len();
        let normalized = format.trim().to_ascii_lowercase();
        let result = match normalized.as_str() {
            "" | "json" => {
                let body = serde_json::to_string_pretty(&credentials).map_err(|e| {
                    AdminServiceError::InternalError(format!("序列化凭据失败: {}", e))
                })?;
                Ok((body, "kiro-credentials.json".to_string(), credential_count))
            }
            "backup-json" | "wrapped-json" => {
                let export = CredentialsBackupExport {
                    format: "kiro-rs-credentials-backup",
                    exported_at: Utc::now().to_rfc3339(),
                    credentials,
                };
                let body = serde_json::to_string_pretty(&export).map_err(|e| {
                    AdminServiceError::InternalError(format!("序列化凭据失败: {}", e))
                })?;
                Ok((
                    body,
                    "kiro-credentials-backup.json".to_string(),
                    credential_count,
                ))
            }
            "jsonl" => {
                let mut lines = Vec::with_capacity(credentials.len());
                for credential in &credentials {
                    lines.push(serde_json::to_string(&credential).map_err(|e| {
                        AdminServiceError::InternalError(format!("序列化凭据失败: {}", e))
                    })?);
                }
                Ok((
                    lines.join("\n"),
                    "kiro-credentials.jsonl".to_string(),
                    credential_count,
                ))
            }
            _ => Err(AdminServiceError::InvalidCredential(format!(
                "不支持的导出格式: {}，可选 json、backup-json、jsonl",
                format
            ))),
        };
        self.audit(
            "export_credentials",
            "credential",
            None,
            result.is_ok(),
            result.as_ref().err().map(ToString::to_string),
            json!({
                "format": normalized,
                "count": credential_count,
                "selected": selected,
                "requestedIds": selected_ids.len(),
                "filter": filter.map(export_filter_audit_detail),
            }),
        );
        result
    }

    /// 兼容旧清空入口：提交一个有界、可审计的全量明细软删除任务。
    /// 若传入参数，则直接按参数执行；否则保持旧的全量清空语义。
    pub fn clear_usage_records(
        &self,
        request: Option<UsageCleanupRequest>,
    ) -> Result<UsageCleanupStatusResponse, AdminServiceError> {
        self.start_usage_cleanup(request.unwrap_or(UsageCleanupRequest {
            mode: UsageCleanupMode::SoftDelete,
            include_summary: false,
            older_than_days: Some(0),
            cutoff_before: None,
            batch_size: Some(USAGE_CLEANUP_DEFAULT_BATCH_SIZE),
            max_batches: None,
            max_rows: None,
            pause_ms_between_batches: None,
        }))
    }

    pub fn preview_usage_cleanup(
        &self,
        request: UsageCleanupRequest,
    ) -> Result<UsageCleanupPreviewResponse, AdminServiceError> {
        let plan = normalize_usage_cleanup_request(request)?;
        let store = PostgresUsageStore::new(self.postgres_store.clone());
        let preview = block_on_admin_store(async move {
            match plan.mode {
                UsageCleanupMode::SoftDelete => {
                    store.preview_soft_delete_cleanup(plan.cutoff).await
                }
                UsageCleanupMode::HardDelete => {
                    store.preview_hard_delete_cleanup(plan.cutoff).await
                }
            }
        })
        .map_err(|err| AdminServiceError::InternalError(err.to_string()))?;

        Ok(UsageCleanupPreviewResponse {
            mode: plan.mode,
            include_summary: plan.include_summary,
            cutoff_at: plan.cutoff.to_rfc3339(),
            matched_rows: preview.matched_rows,
            oldest_created_at: preview.oldest_created_at.map(|value| value.to_rfc3339()),
            newest_created_at: preview.newest_created_at.map(|value| value.to_rfc3339()),
        })
    }

    pub fn start_usage_cleanup(
        &self,
        request: UsageCleanupRequest,
    ) -> Result<UsageCleanupStatusResponse, AdminServiceError> {
        let plan = normalize_usage_cleanup_request(request)?;
        let store = PostgresUsageStore::new(self.postgres_store.clone());
        let now = Utc::now();
        let job_id = format!("usage-cleanup-{}", uuid::Uuid::new_v4().simple());
        let inserted = block_on_admin_store({
            let store = store.clone();
            let job_id = job_id.clone();
            let plan = plan.clone();
            async move {
                store
                    .create_cleanup_job(NewUsageCleanupJob {
                        job_id: &job_id,
                        mode: usage_cleanup_mode_value(plan.mode),
                        include_summary: plan.include_summary,
                        cutoff_at: plan.cutoff,
                        batch_size: plan.batch_size,
                        max_batches: plan.max_batches,
                        max_rows: plan.max_rows,
                        pause_ms_between_batches: plan.pause_ms_between_batches,
                    })
                    .await
            }
        })
        .map_err(|err| AdminServiceError::InternalError(err.to_string()))?;
        if !inserted {
            return Err(AdminServiceError::Conflict(
                "已有 usage 清理任务正在排队或运行".to_string(),
            ));
        }

        let cancel = Arc::new(AtomicBool::new(false));
        let status = UsageCleanupStatusResponse {
            job_id: Some(job_id.clone()),
            status: UsageCleanupJobStatus::Queued,
            phase: "postgres".to_string(),
            mode: Some(plan.mode),
            include_summary: plan.include_summary,
            cutoff_at: Some(plan.cutoff.to_rfc3339()),
            batch_size: plan.batch_size,
            max_batches: plan.max_batches,
            max_rows: plan.max_rows,
            pause_ms_between_batches: plan.pause_ms_between_batches,
            matched_rows: None,
            remaining_rows: None,
            processed_rows: 0,
            last_batch_rows: 0,
            batches: 0,
            redis_deleted_keys: 0,
            redis_delete_commands: 0,
            redis_max_command_keys: 0,
            redis_scan_passes: 0,
            redis_used_del_fallback: false,
            redis_pass_limit_reached: false,
            cancel_requested: false,
            stop_reason: None,
            started_at: Some(now.to_rfc3339()),
            updated_at: Some(now.to_rfc3339()),
            finished_at: None,
            last_error: None,
        };

        {
            let mut runtime = self.usage_cleanup.lock();
            runtime.status = status.clone();
            runtime.cancel = Some(cancel.clone());
        }

        self.audit(
            "start_usage_cleanup",
            "usage_record",
            None,
            true,
            None,
            json!({
                "jobId": job_id,
                "mode": plan.mode,
                "includeSummary": plan.include_summary,
                "cutoffAt": plan.cutoff.to_rfc3339(),
                "batchSize": plan.batch_size,
                "maxBatches": plan.max_batches,
                "maxRows": plan.max_rows,
                "submissionMode": "bounded_background_job",
            }),
        );
        self.spawn_usage_cleanup_job(job_id, cancel);
        Ok(status)
    }

    pub fn get_usage_cleanup_status(&self) -> UsageCleanupStatusResponse {
        let store = PostgresUsageStore::new(self.postgres_store.clone());
        match block_on_admin_store(async move { store.latest_cleanup_job().await }) {
            Ok(Some(job)) => {
                let status = usage_cleanup_status_from_row(&job);
                self.usage_cleanup.lock().status = status.clone();
                status
            }
            Ok(None) => self.usage_cleanup.lock().status.clone(),
            Err(err) => {
                tracing::warn!("读取 usage cleanup 持久状态失败，回退进程内状态: {}", err);
                self.usage_cleanup.lock().status.clone()
            }
        }
    }

    pub fn cancel_usage_cleanup(&self) -> Result<UsageCleanupStatusResponse, AdminServiceError> {
        let current = self.get_usage_cleanup_status();
        let Some(job_id) = current.job_id.clone() else {
            return Ok(current);
        };
        {
            let mut runtime = self.usage_cleanup.lock();
            if let Some(cancel) = &runtime.cancel {
                cancel.store(true, Ordering::Release);
            }
            runtime.status.cancel_requested = true;
            runtime.status.updated_at = Some(Utc::now().to_rfc3339());
        }
        let store = PostgresUsageStore::new(self.postgres_store.clone());
        let persisted = block_on_admin_store({
            let job_id = job_id.clone();
            async move { store.request_cleanup_cancel(&job_id).await }
        })
        .map_err(|err| AdminServiceError::InternalError(err.to_string()))?;
        let status = persisted
            .as_ref()
            .map(usage_cleanup_status_from_row)
            .unwrap_or_else(|| self.get_usage_cleanup_status());
        self.usage_cleanup.lock().status = status.clone();
        self.audit(
            "cancel_usage_cleanup",
            "usage_record",
            Some(job_id.clone()),
            persisted.is_some(),
            persisted
                .is_none()
                .then(|| "任务已经结束或不存在".to_string()),
            json!({ "jobId": job_id }),
        );
        Ok(status)
    }

    pub fn resume_usage_cleanup(
        &self,
        request: UsageCleanupResumeRequest,
    ) -> Result<UsageCleanupStatusResponse, AdminServiceError> {
        let job_id = request.job_id.trim();
        if job_id.is_empty() {
            return Err(AdminServiceError::InvalidCredential(
                "jobId 不能为空".to_string(),
            ));
        }
        let store = PostgresUsageStore::new(self.postgres_store.clone());
        let resumed = block_on_admin_store({
            let job_id = job_id.to_string();
            async move { store.requeue_cleanup_job(&job_id).await }
        })
        .map_err(|err| AdminServiceError::InternalError(err.to_string()))?
        .ok_or_else(|| {
            AdminServiceError::Conflict(
                "只有已暂停、失败或已取消的 usage 清理任务可以恢复".to_string(),
            )
        })?;
        let status = usage_cleanup_status_from_row(&resumed);
        let cancel = Arc::new(AtomicBool::new(false));
        {
            let mut runtime = self.usage_cleanup.lock();
            runtime.status = status.clone();
            runtime.cancel = Some(cancel.clone());
        }
        self.audit(
            "resume_usage_cleanup",
            "usage_record",
            Some(job_id.to_string()),
            true,
            None,
            json!({ "jobId": job_id, "phase": resumed.phase }),
        );
        self.spawn_usage_cleanup_job(job_id.to_string(), cancel);
        Ok(status)
    }

    fn spawn_usage_cleanup_job(&self, job_id: String, cancel: Arc<AtomicBool>) {
        let store = PostgresUsageStore::new(self.postgres_store.clone());
        let postgres = self.postgres_store.clone();
        let observability_redis = self.observability_redis_store.clone();
        let usage_recorder = self.usage_recorder.clone();
        let admin_cache_shadow = self.admin_cache_shadow.clone();
        let cleanup_state = self.usage_cleanup.clone();
        tokio::spawn(async move {
            run_usage_cleanup_job(
                job_id,
                store,
                postgres,
                observability_redis,
                usage_recorder,
                admin_cache_shadow,
                cleanup_state,
                cancel,
            )
            .await;
        });
    }

    fn resume_persisted_usage_cleanup(&self) {
        let store = PostgresUsageStore::new(self.postgres_store.clone());
        let postgres = self.postgres_store.clone();
        let observability_redis = self.observability_redis_store.clone();
        let usage_recorder = self.usage_recorder.clone();
        let admin_cache_shadow = self.admin_cache_shadow.clone();
        let cleanup_state = Arc::downgrade(&self.usage_cleanup);
        tokio::spawn(async move {
            let mut poll_delay = StdDuration::from_secs(USAGE_CLEANUP_RECOVERY_POLL_MIN_SECS);
            loop {
                let Some(cleanup_state) = cleanup_state.upgrade() else {
                    return;
                };
                match store.recoverable_cleanup_job().await {
                    Ok(Some(job)) => {
                        tracing::info!(
                            job_id = %job.job_id,
                            status = %job.status,
                            lease_until = ?job.lease_until,
                            "usage cleanup supervisor 发现可领取任务"
                        );
                        let cancel = Arc::new(AtomicBool::new(job.cancel_requested));
                        {
                            let mut runtime = cleanup_state.lock();
                            runtime.status = usage_cleanup_status_from_row(&job);
                            runtime.cancel = Some(cancel.clone());
                        }
                        run_usage_cleanup_job(
                            job.job_id,
                            store.clone(),
                            postgres.clone(),
                            observability_redis.clone(),
                            usage_recorder.clone(),
                            admin_cache_shadow.clone(),
                            cleanup_state,
                            cancel,
                        )
                        .await;
                        poll_delay = StdDuration::from_secs(USAGE_CLEANUP_RECOVERY_POLL_MIN_SECS);
                    }
                    Ok(None) => {
                        poll_delay = (poll_delay * 2)
                            .min(StdDuration::from_secs(USAGE_CLEANUP_RECOVERY_POLL_MAX_SECS));
                    }
                    Err(err) => {
                        tracing::warn!(error = %err, "读取待恢复 usage cleanup job 失败");
                        poll_delay = (poll_delay * 2)
                            .min(StdDuration::from_secs(USAGE_CLEANUP_RECOVERY_POLL_MAX_SECS));
                    }
                }
                tokio::time::sleep(poll_delay).await;
            }
        });
    }

    pub fn get_audit_logs_filtered(
        &self,
        page: usize,
        limit: usize,
        filter: AdminAuditLogFilter,
    ) -> AdminAuditLogPage {
        let store = self.postgres_store.clone();
        block_on_admin_store(async move {
            store
                .query_admin_audit_logs_filtered(page, limit, &filter)
                .await
        })
        .unwrap_or_else(|err| {
            tracing::warn!("查询 Admin 审计日志失败: {}", err);
            AdminAuditLogPage {
                page: page.max(1),
                limit: if limit == 0 { 20 } else { limit.min(1000) },
                has_next: false,
                records: Vec::new(),
            }
        })
    }

    pub fn get_account_event_summary(
        &self,
        hours: u32,
        account_source: Option<String>,
    ) -> AccountEventSummaryResponse {
        let since = chrono::Utc::now() - chrono::Duration::hours(i64::from(hours));
        let source = account_source
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());
        let store = self.postgres_store.clone();
        let query_source = source.clone();
        let items = block_on_admin_store(async move {
            store
                .summarize_account_events(since, query_source.as_deref())
                .await
        })
        .unwrap_or_else(|err| {
            tracing::warn!("统计账号异动失败: {}", err);
            Vec::new()
        });
        AccountEventSummaryResponse {
            hours,
            since: since.to_rfc3339(),
            account_source: source,
            items,
        }
    }

    pub async fn check_kiro_client_version(
        &self,
    ) -> Result<crate::kiro::kiro_version::LifecycleSnapshot, AdminServiceError> {
        let config = self.token_manager.runtime_config();
        let check = crate::kiro::kiro_version::check_now(&config).await;
        let check_error = check.as_ref().err().map(ToString::to_string);
        let next = match &check {
            Ok(version) => {
                crate::kiro::kiro_version::persist_check_result(
                    &self.postgres_store,
                    Some(version),
                    None,
                    &config.kiro_version,
                    false,
                )
                .await
            }
            Err(_) => {
                crate::kiro::kiro_version::persist_check_result(
                    &self.postgres_store,
                    None,
                    check_error.as_deref(),
                    &config.kiro_version,
                    false,
                )
                .await
            }
        }
        .map_err(|error| {
            AdminServiceError::InternalError(format!("保存 Kiro 版本检查状态失败: {error}"))
        })?;
        if let Err(error) = check {
            self.audit(
                "check_kiro_client_version",
                "kiro_client_version",
                None,
                false,
                Some(error.to_string()),
                json!({}),
            );
            return Err(AdminServiceError::UpstreamError(error.to_string()));
        }
        self.audit(
            "check_kiro_client_version",
            "kiro_client_version",
            None,
            true,
            None,
            json!({ "candidateVersion": next.candidate_version }),
        );
        Ok(crate::kiro::kiro_version::lifecycle_snapshot(
            &config.kiro_version,
            config.kiro_version_auto_sync_enabled,
        ))
    }

    pub async fn apply_kiro_client_version(
        &self,
        version: Option<&str>,
        pin: bool,
    ) -> Result<crate::kiro::kiro_version::LifecycleSnapshot, AdminServiceError> {
        let config = self.token_manager.runtime_config();
        let current = self
            .postgres_store
            .load_kiro_version_state()
            .await
            .map_err(|error| {
                AdminServiceError::InternalError(format!("读取 Kiro 版本状态失败: {error}"))
            })?
            .unwrap_or_default()
            .normalized();
        let result = if pin {
            let version = version.ok_or_else(|| {
                AdminServiceError::InvalidCredential("pin 操作必须指定 version".to_string())
            })?;
            crate::kiro::kiro_version::pin_version(&current, version, &config.kiro_version)
        } else {
            crate::kiro::kiro_version::apply_version(&current, version, &config.kiro_version)
        }
        .map_err(|error| AdminServiceError::InvalidCredential(error.to_string()))?;
        if !self
            .postgres_store
            .save_kiro_version_state_if_generation(&result, current.generation)
            .await
            .map_err(|error| {
                AdminServiceError::InternalError(format!("保存 Kiro active 版本失败: {error}"))
            })?
        {
            if let Ok(Some(latest)) = self.postgres_store.load_kiro_version_state().await {
                crate::kiro::kiro_version::replace_state(latest);
            }
            return Err(AdminServiceError::Conflict(
                "Kiro 版本状态已被其他实例更新，请刷新后重试".to_string(),
            ));
        }
        crate::kiro::kiro_version::replace_state(result.clone());
        if crate::kiro::kiro_version::active_changed(&current, &result) {
            self.token_manager
                .publish_kiro_version_state_changed(if pin {
                    "admin_version_pin"
                } else {
                    "admin_version_apply"
                });
        }
        self.audit(
            if pin {
                "pin_kiro_client_version"
            } else {
                "apply_kiro_client_version"
            },
            "kiro_client_version",
            None,
            true,
            None,
            json!({ "version": result.active_version, "source": result.active_source }),
        );
        Ok(crate::kiro::kiro_version::lifecycle_snapshot(
            &config.kiro_version,
            config.kiro_version_auto_sync_enabled,
        ))
    }

    pub async fn rollback_kiro_client_version(
        &self,
    ) -> Result<crate::kiro::kiro_version::LifecycleSnapshot, AdminServiceError> {
        let config = self.token_manager.runtime_config();
        let current = self
            .postgres_store
            .load_kiro_version_state()
            .await
            .map_err(|error| {
                AdminServiceError::InternalError(format!("读取 Kiro 版本状态失败: {error}"))
            })?
            .unwrap_or_default()
            .normalized();
        let result = crate::kiro::kiro_version::rollback_version(&current, &config.kiro_version)
            .map_err(|error| AdminServiceError::Conflict(error.to_string()))?;
        if !self
            .postgres_store
            .save_kiro_version_state_if_generation(&result, current.generation)
            .await
            .map_err(|error| {
                AdminServiceError::InternalError(format!("保存 Kiro 回退版本失败: {error}"))
            })?
        {
            if let Ok(Some(latest)) = self.postgres_store.load_kiro_version_state().await {
                crate::kiro::kiro_version::replace_state(latest);
            }
            return Err(AdminServiceError::Conflict(
                "Kiro 版本状态已被其他实例更新，请刷新后重试".to_string(),
            ));
        }
        crate::kiro::kiro_version::replace_state(result.clone());
        if crate::kiro::kiro_version::active_changed(&current, &result) {
            self.token_manager
                .publish_kiro_version_state_changed("admin_version_rollback");
        }
        self.audit(
            "rollback_kiro_client_version",
            "kiro_client_version",
            None,
            true,
            None,
            json!({ "version": result.active_version, "source": result.active_source }),
        );
        Ok(crate::kiro::kiro_version::lifecycle_snapshot(
            &config.kiro_version,
            config.kiro_version_auto_sync_enabled,
        ))
    }

    /// 获取运行时全局配置。
    pub fn get_runtime_config(&self) -> RuntimeConfigResponse {
        let config = self.token_manager.runtime_config();
        let auxiliary_concurrency = self.token_manager.auxiliary_concurrency_snapshot();
        let token_refresh_admission = self.token_manager.token_refresh_admission_snapshot();
        let refresh_clients = self.token_manager.refresh_client_cache_snapshot();
        RuntimeConfigResponse {
            screening_revision: Self::screening_revision(&config),
            proxy_url: config.proxy_url.clone(),
            proxy_username: config.proxy_username.clone(),
            proxy_password: config.proxy_password.clone(),
            credential_rpm: config.credential_rpm.unwrap_or(0),
            request_admission: config.request_admission.normalized(),
            credential_max_concurrent_requests: config.credential_max_concurrent_requests,
            credential_info_refresh_concurrency: config.credential_info_refresh_concurrency,
            kiro_credit_unit_price_usd: config.kiro_credit_unit_price_usd,
            credential_transient_cooldown_secs: config.credential_transient_cooldown_secs,
            credential_rate_limit_cooldown_secs: config.credential_rate_limit_cooldown_secs,
            credential_server_error_cooldown_secs: config.credential_server_error_cooldown_secs,
            credential_network_error_cooldown_secs: config.credential_network_error_cooldown_secs,
            credential_stream_error_cooldown_secs: config.credential_stream_error_cooldown_secs,
            credential_empty_turn_cooldown_enabled: config.credential_empty_turn_cooldown_enabled,
            refusal_protection: config.refusal_protection.clone().normalized(),
            credential_upstream_failure_cooldown_enabled: config
                .credential_upstream_failure_cooldown_enabled,
            credential_degrade_enabled: config.credential_degrade_enabled,
            credential_degrade_suspend_score: config.credential_degrade_suspend_score,
            credential_degrade_resume_ratio: config.credential_degrade_resume_ratio,
            credential_degrade_half_life_secs: config.credential_degrade_half_life_secs,
            credential_degrade_success_decay: config.credential_degrade_success_decay,
            credential_degrade_probe_percent: config.credential_degrade_probe_percent,
            credential_degrade_empty_turn_weight: config.credential_degrade_empty_turn_weight,
            credential_degrade_stream_weight: config.credential_degrade_stream_weight,
            empty_turn_error_status_code: config.empty_turn_error_status_code,
            empty_response_policy: config.effective_empty_response_policy(),
            empty_turn_retry_backoff_mode: config.empty_turn_retry_backoff_mode.clone(),
            empty_turn_retry_base_delay_ms: config.empty_turn_retry_base_delay_ms,
            empty_turn_retry_max_delay_ms: config.empty_turn_retry_max_delay_ms,
            empty_turn_retry_jitter_percent: config.empty_turn_retry_jitter_percent,
            credential_auto_heal_min_interval_secs: config.credential_auto_heal_min_interval_secs,
            credential_auto_heal_max_consecutive_rounds: config
                .credential_auto_heal_max_consecutive_rounds,
            kiro_version_auto_sync_enabled: config.kiro_version_auto_sync_enabled,
            kiro_version_latest: crate::kiro::kiro_version::latest(),
            kiro_version_lifecycle: crate::kiro::kiro_version::lifecycle_snapshot(
                &config.kiro_version,
                config.kiro_version_auto_sync_enabled,
            ),
            kiro_runtime_domain_enabled: config.kiro_runtime_domain_enabled,
            profile_self_consistency_enabled: config.profile_self_consistency_enabled,
            credential_protocol_error_cooldown_secs: config.credential_protocol_error_cooldown_secs,
            credential_auth_error_cooldown_secs: config.credential_auth_error_cooldown_secs,
            credential_cooldown_backoff_multiplier: config.credential_cooldown_backoff_multiplier,
            credential_cooldown_jitter_percent: config.credential_cooldown_jitter_percent,
            credential_probation_secs: config.credential_probation_secs,
            credential_max_cooldown_secs: config.credential_max_cooldown_secs,
            credential_dispatch_max_wait_secs: config.credential_dispatch_max_wait_secs,
            credential_session_max_concurrent_requests: config
                .credential_session_max_concurrent_requests,
            kiro_upstream_response_timeout_secs: config.kiro_upstream_response_timeout_secs,
            kiro_upstream_stream_idle_timeout_secs: config.kiro_upstream_stream_idle_timeout_secs,
            kiro_upstream_stream_max_duration_secs: config.kiro_upstream_stream_max_duration_secs,
            stream_keepalive_interval_secs: config.stream_keepalive_interval_secs,
            stream_pre_output_hold_secs: config.stream_pre_output_hold_secs,
            stream_first_output_timeout_secs: config.stream_first_output_timeout_secs,
            kiro_upstream_stream_retry_enabled: config.kiro_upstream_stream_retry_enabled,
            kiro_upstream_stream_retry_max_attempts: config.kiro_upstream_stream_retry_max_attempts,
            kiro_upstream_usage_only_retry_max_attempts: config
                .kiro_upstream_usage_only_retry_max_attempts,
            inference_upstream_max_attempts: config.inference_upstream_max_attempts,
            inference_first_output_timeout_secs: config.inference_first_output_timeout_secs,
            auxiliary_upstream_max_attempts: config.auxiliary_upstream_max_attempts,
            auxiliary_upstream_max_concurrent_requests: config
                .auxiliary_upstream_max_concurrent_requests,
            auxiliary_upstream_runtime: AuxiliaryUpstreamRuntimeResponse {
                configured_limit: auxiliary_concurrency.limit,
                in_flight: auxiliary_concurrency.in_flight,
                peak_in_flight: auxiliary_concurrency.peak_in_flight,
                rejected: auxiliary_concurrency.rejected,
                refresh_client_cache_entries: refresh_clients.entries,
                refresh_client_cache_max_entries: refresh_clients.max_entries,
                refresh_client_builds: refresh_clients.builds,
                refresh_client_hits: refresh_clients.hits,
                refresh_client_misses: refresh_clients.misses,
                refresh_client_cache_saturated: refresh_clients.saturated,
            },
            token_refresh_max_rpm: config.token_refresh_max_rpm,
            token_refresh_burst: config.token_refresh_burst,
            token_refresh_background_enabled: config.token_refresh_background_enabled,
            token_refresh_background_interval_secs: config.token_refresh_background_interval_secs,
            token_refresh_background_lead_secs: config.token_refresh_background_lead_secs,
            inventory_renew_min_interval_secs: config.inventory_renew_min_interval_secs,
            inventory_renew_max_per_pass: config.inventory_renew_max_per_pass,
            token_refresh_admission_runtime: TokenRefreshAdmissionRuntimeResponse {
                authority: token_refresh_admission.authority.as_str().to_string(),
                breaker_state: token_refresh_admission.breaker_state.to_string(),
                next_probe_after_ms: token_refresh_admission.next_probe_after_ms,
                configured_rpm: token_refresh_admission.configured_rpm,
                configured_burst: token_refresh_admission.configured_burst,
                admitted: token_refresh_admission.admitted,
                rate_limited: token_refresh_admission.rate_limited,
                coordination_rejected: token_refresh_admission.coordination_rejected,
                redis_errors: token_refresh_admission.redis_errors,
                last_retry_after_ms: token_refresh_admission.last_retry_after_ms,
                remaining_milli_tokens: token_refresh_admission.remaining_milli_tokens,
            },
            kiro_upstream_stream_retry_on_idle_timeout: config
                .kiro_upstream_stream_retry_on_idle_timeout,
            kiro_upstream_stream_retry_on_read_error: config
                .kiro_upstream_stream_retry_on_read_error,
            kiro_upstream_stream_retry_on_status_error: config
                .kiro_upstream_stream_retry_on_status_error,
            credential_retry_max_attempts: config.credential_retry_max_attempts,
            credential_prompt_logic_retry_enabled: config.credential_prompt_logic_retry_enabled,
            credential_prompt_logic_retry_max_attempts: config
                .credential_prompt_logic_retry_max_attempts,
            kiro_upstream_region_rotation_enabled: config.kiro_upstream_region_rotation_enabled,
            kiro_region_profile_arn_mismatch_allowed: config
                .kiro_region_profile_arn_mismatch_allowed,
            default_endpoint: config.default_endpoint.clone(),
            cli_protocol_version: config.cli_protocol_version.clone(),
            ide_protocol_version: config.ide_protocol_version.clone(),
            kiro_endpoint_fallback_enabled: config.kiro_endpoint_fallback_enabled,
            kiro_endpoint_fallback_order: config.kiro_endpoint_fallback_order.clone(),
            local_berserk_mode_enabled: config.local_berserk_mode_enabled,
            local_berserk_max_rounds: config.local_berserk_max_rounds,
            local_berserk_round_delay_ms: config.local_berserk_round_delay_ms,
            account_protection_enabled: config.account_protection_enabled,
            account_protection_session_sticky_enabled: config
                .account_protection_session_sticky_enabled,
            account_protection_request_jitter_enabled: config
                .account_protection_request_jitter_enabled,
            account_protection_request_jitter_min_ms: config
                .account_protection_request_jitter_min_ms,
            account_protection_request_jitter_max_ms: config
                .account_protection_request_jitter_max_ms,
            strip_system_reminders_enabled: config.strip_system_reminders_enabled,
            credential_in_flight_lease_max_secs: config.credential_in_flight_lease_max_secs,
            dispatch_global_max_concurrent_requests: config.dispatch_global_max_concurrent_requests,
            dispatch_max_queued_requests: config.dispatch_max_queued_requests,
            weighted_capacity: config.weighted_capacity.normalized(),
            credential_warmup_requests: config.credential_warmup_requests,
            credential_warmup_selection_percent: config.credential_warmup_selection_percent,
            credential_warmup_max_selection_percent: config.credential_warmup_max_selection_percent,
            scheduler_error_ewma_alpha: config.scheduler_error_ewma_alpha,
            scheduler_priority_weight: config.scheduler_priority_weight,
            scheduler_load_weight: config.scheduler_load_weight,
            scheduler_error_weight: config.scheduler_error_weight,
            scheduler_latency_weight: config.scheduler_latency_weight,
            scheduler_probation_weight: config.scheduler_probation_weight,
            scheduler_selection_pressure_weight: config.scheduler_selection_pressure_weight,
            scheduler_total_selection_weight: config.scheduler_total_selection_weight,
            scheduler_top_k: config.scheduler_top_k,
            selection_failure_sample_limit: config.selection_failure_sample_limit,
            selection_failure_record_enabled: config.selection_failure_record_enabled,
            compression_enabled: config.compression.enabled,
            whitespace_compression: config.compression.whitespace_compression,
            image_processing: config.image_processing.normalized(),
            body_conversion: config.body_conversion.clone(),
            prompt_injection: config.prompt_injection.clone().normalized(),
            route_features: config.route_features.clone().normalized(),
            claude_models_only: config.claude_models_only,
            missing_max_tokens: config.missing_max_tokens.normalized(),
            local_request_compat: config.local_request_compat,
            request_capture: config.request_capture.normalized(),
            payload_guard_enabled: config.payload_guard_enabled,
            payload_guard_mode: config.payload_guard_mode,
            payload_guard_max_bytes: config.payload_guard_max_bytes as u64,
            payload_guard_kiro_max_weight: config.payload_guard_kiro_max_weight as u64,
            payload_guard_safety_margin_bytes: config.payload_guard_safety_margin_bytes as u64,
            payload_guard_trim_history: config.payload_guard_trim_history,
            payload_guard_external_enabled: config.payload_guard_external_enabled,
            kiro_cache_point_enabled: config.kiro_cache_point_enabled,
            kiro_cache_point_tools_only: config.kiro_cache_point_tools_only,
            kiro_cache_point_record_plan: config.kiro_cache_point_record_plan,
            payload_shaping: config.payload_shaping,
            prompt_cache_target_read_ratio: config.prompt_cache_target_read_ratio,
            prompt_cache_token_scale: config.prompt_cache_token_scale,
            prompt_cache_max_simulated_input_tokens: config.prompt_cache_max_simulated_input_tokens,
            prompt_cache_cap_jitter_min_tokens: config.prompt_cache_cap_jitter_min_tokens,
            prompt_cache_cap_jitter_max_tokens: config.prompt_cache_cap_jitter_max_tokens,
            prompt_cache_scale_min_input_tokens: config.prompt_cache_scale_min_input_tokens,
            prompt_cache_creation_control: config.prompt_cache_creation_control.normalized(),
            prompt_cache_max_entries_per_account: config.prompt_cache_max_entries_per_account,
            prompt_cache_max_entries_global: config.prompt_cache_max_entries_global,
            prompt_cache_entry_ttl_secs: config.prompt_cache_entry_ttl_secs,
            prompt_cache_estimated_bytes_limit: config.prompt_cache_estimated_bytes_limit,
            reported_usage: config.reported_usage.normalized(),
            cache_policy: config
                .cache_policy
                .clone()
                .with_builtin_path_defaults()
                .with_legacy_defined_cache_route_defaults(&config.defined_cache_routes)
                .normalized(),
            defined_cache_routes: normalize_defined_cache_routes(&config.defined_cache_routes),
            external_pools: config.external_pools.clone(),
            high_cache_threshold: config.high_cache_threshold,
            compat_profile: config.compat_profile,
            kiro_agent_mode_strategy: config.kiro_agent_mode_strategy,
            model_resolution_mode: config.model_resolution_mode,
            model_mapping: config.model_mapping.clone().normalized(),
            forced_model_mapping: config.forced_model_mapping.clone().normalized(),
            extract_thinking: config.extract_thinking,
            force_hide_thinking: config.force_hide_thinking,
            reasoning_extraction_guard: config.reasoning_extraction_guard,
            request_screening: config.request_screening.response_view(),
            thinking_policy: config.thinking_policy.clone(),
            expose_proxy_warnings: config.expose_proxy_warnings,
            audit_log_retention_enabled: config.audit_log_retention_enabled,
            audit_log_retention_days: config.audit_log_retention_days,
        }
    }

    pub fn prompt_injection_catalog(&self) -> super::types::PromptInjectionCatalogResponse {
        use crate::model::prompt_injection::{MAX_TEXT_CHARS, MAX_TOTAL_TEXT_CHARS, catalog};
        super::types::PromptInjectionCatalogResponse {
            items: catalog::entries(),
            fixed: catalog::fixed_injections(),
            max_text_chars: MAX_TEXT_CHARS,
            max_total_text_chars: MAX_TOTAL_TEXT_CHARS,
        }
    }

    /// 用当前运行配置（或请求里的草稿）预览注入结果。草稿只用于这次调用，不会保存。
    pub fn preview_prompt_injection(
        &self,
        body: super::types::PromptInjectionPreviewBody,
    ) -> Result<crate::anthropic::PromptInjectionPreviewResponse, AdminServiceError> {
        let mut config = self.token_manager.runtime_config();
        if let Some(draft) = body.draft {
            if let Some(prompt_injection) = draft.prompt_injection {
                let prompt_injection = prompt_injection.normalized();
                prompt_injection
                    .validate()
                    .map_err(AdminServiceError::InvalidCredential)?;
                config.prompt_injection = prompt_injection;
            }
            if let Some(route_features) = draft.route_features {
                config.route_features = route_features.normalized();
            }
        }
        crate::anthropic::preview_prompt_injection(&config, body.request)
            .map_err(AdminServiceError::InvalidCredential)
    }

    /// 更新运行时全局配置，并写入 PgSQL。
    /// 满分配置备份的 id 前缀；和 `default` 那行同表存放，靠前缀区分。
    const SCORE_BACKUP_PREFIX: &'static str = "score-profile-backup-";

    /// 当前配置与满分配置的逐项差异，附带已有备份清单。
    pub async fn score_profile(&self) -> Result<ScoreProfileResponse, AdminServiceError> {
        let config = self.token_manager.runtime_config();
        Ok(ScoreProfileResponse {
            rows: super::score_profile::diff(&config)
                .into_iter()
                .map(|row| ScoreProfileRow {
                    path: row.path,
                    current: row.current,
                    target: row.target,
                    why: row.why,
                    changed: row.changed,
                })
                .collect(),
            pending: super::score_profile::diff(&config)
                .iter()
                .filter(|row| row.changed)
                .count(),
            backups: self.score_profile_backups().await?,
        })
    }

    pub async fn score_profile_backups(
        &self,
    ) -> Result<Vec<ScoreProfileBackup>, AdminServiceError> {
        let rows = self
            .postgres_store
            .list_runtime_config_backups(Self::SCORE_BACKUP_PREFIX)
            .await
            .map_err(|error| AdminServiceError::UpstreamError(error.to_string()))?;
        Ok(rows
            .into_iter()
            .map(|(id, label, created_at)| ScoreProfileBackup {
                id,
                label,
                created_at: created_at.to_rfc3339(),
            })
            .collect())
    }

    /// 先把当前配置存成备份，再写入满分配置。
    pub async fn apply_score_profile(
        &self,
        label: Option<String>,
    ) -> Result<ScoreProfileApplyResponse, AdminServiceError> {
        let current = self.token_manager.runtime_config();
        let label = label
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| {
                format!(
                    "满分配置应用前 {}",
                    chrono::Local::now().format("%Y-%m-%d %H:%M:%S")
                )
            });
        let backup_id = format!(
            "{}{}",
            Self::SCORE_BACKUP_PREFIX,
            chrono::Utc::now().format("%Y%m%dT%H%M%S%.3fZ")
        );
        self.postgres_store
            .save_runtime_config_backup(&backup_id, &label, &current)
            .await
            .map_err(|error| AdminServiceError::UpstreamError(error.to_string()))?;

        let mut updated = current.clone();
        let applied = super::score_profile::apply(&mut updated);
        self.token_manager
            .try_update_runtime_config_at_version(
                current.runtime_config_db_version,
                move |config| {
                    *config = updated;
                    Ok(())
                },
            )
            .map_err(map_runtime_config_error)?;

        let after = self.token_manager.runtime_config();
        Ok(ScoreProfileApplyResponse {
            applied,
            backup_id,
            backup_label: label,
            rows: super::score_profile::diff(&after)
                .into_iter()
                .map(|row| ScoreProfileRow {
                    path: row.path,
                    current: row.current,
                    target: row.target,
                    why: row.why,
                    changed: row.changed,
                })
                .collect(),
        })
    }

    /// 从一份备份恢复整份运行时配置。
    pub async fn restore_score_profile(
        &self,
        id: &str,
    ) -> Result<ScoreProfileRestoreResponse, AdminServiceError> {
        if !id.starts_with(Self::SCORE_BACKUP_PREFIX) {
            return Err(AdminServiceError::InvalidCredential(
                "只能恢复满分配置自动留下的备份".to_string(),
            ));
        }
        let expected_version = self
            .token_manager
            .runtime_config_snapshot()
            .runtime_config_db_version;
        let loaded = self
            .postgres_store
            .load_runtime_config_backup(id)
            .await
            .map_err(|error| AdminServiceError::UpstreamError(error.to_string()))?;
        let Some((config, label)) = loaded else {
            return Err(AdminServiceError::InvalidCredential(format!(
                "找不到备份 {id}"
            )));
        };
        self.token_manager
            .try_update_runtime_config_at_version(expected_version, move |current| {
                *current = config;
                Ok(())
            })
            .map_err(map_runtime_config_error)?;
        Ok(ScoreProfileRestoreResponse {
            restored_from: id.to_string(),
            restored_label: label,
        })
    }

    pub fn update_runtime_config(
        &self,
        req: UpdateRuntimeConfigRequest,
    ) -> Result<RuntimeConfigResponse, AdminServiceError> {
        let current_config = self.token_manager.runtime_config();
        if req.prompt_steering.is_some() || req.thinking_trigger_mode.is_some() {
            return Err(AdminServiceError::InvalidCredential(
                "promptSteering 和 thinkingTriggerMode 已停用，请改用 promptInjection 和 routeFeatures（请在新版管理后台的提示词注入页面编辑）".to_string(),
            ));
        }
        let request_admission = req
            .request_admission
            .unwrap_or(current_config.request_admission);
        let request_admission = normalize_admin_request_admission(request_admission)?;
        let credential_info_refresh_concurrency = req
            .credential_info_refresh_concurrency
            .unwrap_or(current_config.credential_info_refresh_concurrency);
        let kiro_credit_unit_price_usd = normalize_kiro_credit_unit_price_usd(
            req.kiro_credit_unit_price_usd
                .unwrap_or(current_config.kiro_credit_unit_price_usd),
        )?;
        let credential_dispatch_max_wait_secs = req
            .credential_dispatch_max_wait_secs
            .unwrap_or(current_config.credential_dispatch_max_wait_secs);
        let credential_session_max_concurrent_requests = req
            .credential_session_max_concurrent_requests
            .unwrap_or(current_config.credential_session_max_concurrent_requests);
        let kiro_upstream_response_timeout_secs = req
            .kiro_upstream_response_timeout_secs
            .unwrap_or(current_config.kiro_upstream_response_timeout_secs);
        let kiro_upstream_stream_idle_timeout_secs = req
            .kiro_upstream_stream_idle_timeout_secs
            .unwrap_or(current_config.kiro_upstream_stream_idle_timeout_secs);
        let kiro_upstream_stream_max_duration_secs = req
            .kiro_upstream_stream_max_duration_secs
            .unwrap_or(current_config.kiro_upstream_stream_max_duration_secs);
        let stream_keepalive_interval_secs = req
            .stream_keepalive_interval_secs
            .unwrap_or(current_config.stream_keepalive_interval_secs);
        let stream_pre_output_hold_secs = req
            .stream_pre_output_hold_secs
            .unwrap_or(current_config.stream_pre_output_hold_secs);
        let stream_first_output_timeout_secs = req
            .stream_first_output_timeout_secs
            .unwrap_or(current_config.stream_first_output_timeout_secs);
        let kiro_upstream_stream_retry_enabled = req
            .kiro_upstream_stream_retry_enabled
            .unwrap_or(current_config.kiro_upstream_stream_retry_enabled);
        let kiro_upstream_stream_retry_max_attempts = req
            .kiro_upstream_stream_retry_max_attempts
            .unwrap_or(current_config.kiro_upstream_stream_retry_max_attempts);
        let kiro_upstream_usage_only_retry_max_attempts = req
            .kiro_upstream_usage_only_retry_max_attempts
            .unwrap_or(current_config.kiro_upstream_usage_only_retry_max_attempts);
        let inference_upstream_max_attempts = req
            .inference_upstream_max_attempts
            .unwrap_or(current_config.inference_upstream_max_attempts);
        let inference_first_output_timeout_secs = req
            .inference_first_output_timeout_secs
            .unwrap_or(current_config.inference_first_output_timeout_secs);
        let auxiliary_upstream_max_attempts = req
            .auxiliary_upstream_max_attempts
            .unwrap_or(current_config.auxiliary_upstream_max_attempts);
        let auxiliary_upstream_max_concurrent_requests = req
            .auxiliary_upstream_max_concurrent_requests
            .unwrap_or(current_config.auxiliary_upstream_max_concurrent_requests);
        let token_refresh_max_rpm = req
            .token_refresh_max_rpm
            .unwrap_or(current_config.token_refresh_max_rpm);
        let token_refresh_burst = req
            .token_refresh_burst
            .unwrap_or(current_config.token_refresh_burst);
        let token_refresh_background_enabled = req
            .token_refresh_background_enabled
            .unwrap_or(current_config.token_refresh_background_enabled);
        let token_refresh_background_interval_secs = req
            .token_refresh_background_interval_secs
            .unwrap_or(current_config.token_refresh_background_interval_secs);
        let token_refresh_background_lead_secs = req
            .token_refresh_background_lead_secs
            .unwrap_or(current_config.token_refresh_background_lead_secs);
        let inventory_renew_min_interval_secs = req
            .inventory_renew_min_interval_secs
            .unwrap_or(current_config.inventory_renew_min_interval_secs);
        let inventory_renew_max_per_pass = req
            .inventory_renew_max_per_pass
            .unwrap_or(current_config.inventory_renew_max_per_pass);
        let kiro_upstream_stream_retry_on_idle_timeout = req
            .kiro_upstream_stream_retry_on_idle_timeout
            .unwrap_or(current_config.kiro_upstream_stream_retry_on_idle_timeout);
        let kiro_upstream_stream_retry_on_read_error = req
            .kiro_upstream_stream_retry_on_read_error
            .unwrap_or(current_config.kiro_upstream_stream_retry_on_read_error);
        let kiro_upstream_stream_retry_on_status_error = req
            .kiro_upstream_stream_retry_on_status_error
            .unwrap_or(current_config.kiro_upstream_stream_retry_on_status_error);
        let credential_retry_max_attempts = req
            .credential_retry_max_attempts
            .unwrap_or(current_config.credential_retry_max_attempts);
        let credential_prompt_logic_retry_enabled = req
            .credential_prompt_logic_retry_enabled
            .unwrap_or(current_config.credential_prompt_logic_retry_enabled);
        let credential_prompt_logic_retry_max_attempts = req
            .credential_prompt_logic_retry_max_attempts
            .unwrap_or(current_config.credential_prompt_logic_retry_max_attempts);
        let kiro_upstream_region_rotation_enabled = req
            .kiro_upstream_region_rotation_enabled
            .unwrap_or(current_config.kiro_upstream_region_rotation_enabled);
        let kiro_region_profile_arn_mismatch_allowed = req
            .kiro_region_profile_arn_mismatch_allowed
            .unwrap_or(current_config.kiro_region_profile_arn_mismatch_allowed);
        let default_endpoint = req
            .default_endpoint
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| current_config.default_endpoint.clone());
        if !self.known_endpoints.contains(&default_endpoint) {
            return Err(AdminServiceError::InvalidCredential(format!(
                "未知 Kiro 默认端点: {default_endpoint}"
            )));
        }
        let cli_protocol_version = normalize_protocol_version(
            req.cli_protocol_version.as_deref(),
            &current_config.cli_protocol_version,
            "cli",
        )?;
        let ide_protocol_version = normalize_protocol_version(
            req.ide_protocol_version.as_deref(),
            &current_config.ide_protocol_version,
            "ide",
        )?;
        let kiro_endpoint_fallback_enabled = req
            .kiro_endpoint_fallback_enabled
            .unwrap_or(current_config.kiro_endpoint_fallback_enabled);
        let kiro_endpoint_fallback_order = req
            .kiro_endpoint_fallback_order
            .as_ref()
            .cloned()
            .unwrap_or_else(|| current_config.kiro_endpoint_fallback_order.clone());
        let mut normalized_endpoint_fallback_order = Vec::new();
        let mut seen_endpoint_fallbacks = HashSet::new();
        for name in kiro_endpoint_fallback_order {
            let name = name.trim();
            if name.is_empty() || !seen_endpoint_fallbacks.insert(name.to_string()) {
                continue;
            }
            if !self.known_endpoints.contains(name) {
                return Err(AdminServiceError::InvalidCredential(format!(
                    "未知 Kiro fallback endpoint: {name}"
                )));
            }
            normalized_endpoint_fallback_order.push(name.to_string());
            if normalized_endpoint_fallback_order.len() == 8 {
                break;
            }
        }
        let local_berserk_mode_enabled = req
            .local_berserk_mode_enabled
            .unwrap_or(current_config.local_berserk_mode_enabled);
        let local_berserk_max_rounds = req
            .local_berserk_max_rounds
            .unwrap_or(current_config.local_berserk_max_rounds);
        let local_berserk_round_delay_ms = req
            .local_berserk_round_delay_ms
            .unwrap_or(current_config.local_berserk_round_delay_ms);
        let account_protection_enabled = req
            .account_protection_enabled
            .unwrap_or(current_config.account_protection_enabled);
        let account_protection_session_sticky_enabled = req
            .account_protection_session_sticky_enabled
            .unwrap_or(current_config.account_protection_session_sticky_enabled);
        let account_protection_request_jitter_enabled = req
            .account_protection_request_jitter_enabled
            .unwrap_or(current_config.account_protection_request_jitter_enabled);
        let account_protection_request_jitter_min_ms = req
            .account_protection_request_jitter_min_ms
            .unwrap_or(current_config.account_protection_request_jitter_min_ms);
        let account_protection_request_jitter_max_ms = req
            .account_protection_request_jitter_max_ms
            .unwrap_or(current_config.account_protection_request_jitter_max_ms);
        let strip_system_reminders_enabled = req
            .strip_system_reminders_enabled
            .unwrap_or(current_config.strip_system_reminders_enabled);
        if account_protection_request_jitter_max_ms > 60_000 {
            return Err(AdminServiceError::InvalidCredential(
                "accountProtectionRequestJitterMaxMs 不能超过 60000".to_string(),
            ));
        }
        if account_protection_request_jitter_min_ms > account_protection_request_jitter_max_ms {
            return Err(AdminServiceError::InvalidCredential(
                "accountProtectionRequestJitterMinMs 不能大于 MaxMs".to_string(),
            ));
        }
        let credential_in_flight_lease_max_secs = req
            .credential_in_flight_lease_max_secs
            .unwrap_or(current_config.credential_in_flight_lease_max_secs);
        let credential_rate_limit_cooldown_secs = req
            .credential_rate_limit_cooldown_secs
            .unwrap_or(current_config.credential_rate_limit_cooldown_secs);
        let credential_server_error_cooldown_secs = req
            .credential_server_error_cooldown_secs
            .unwrap_or(current_config.credential_server_error_cooldown_secs);
        let credential_network_error_cooldown_secs = req
            .credential_network_error_cooldown_secs
            .unwrap_or(current_config.credential_network_error_cooldown_secs);
        let credential_stream_error_cooldown_secs = req
            .credential_stream_error_cooldown_secs
            .unwrap_or(current_config.credential_stream_error_cooldown_secs);
        let credential_empty_turn_cooldown_enabled = req
            .credential_empty_turn_cooldown_enabled
            .unwrap_or(current_config.credential_empty_turn_cooldown_enabled);
        let refusal_protection = req
            .refusal_protection
            .clone()
            .unwrap_or_else(|| current_config.refusal_protection.clone())
            .normalized();
        let credential_upstream_failure_cooldown_enabled = req
            .credential_upstream_failure_cooldown_enabled
            .unwrap_or(current_config.credential_upstream_failure_cooldown_enabled);
        let DegradeSettings {
            enabled: credential_degrade_enabled,
            suspend_score: credential_degrade_suspend_score,
            resume_ratio: credential_degrade_resume_ratio,
            half_life_secs: credential_degrade_half_life_secs,
            success_decay: credential_degrade_success_decay,
            probe_percent: credential_degrade_probe_percent,
            empty_turn_weight: credential_degrade_empty_turn_weight,
            stream_weight: credential_degrade_stream_weight,
        } = resolve_degrade_settings(&req, &current_config);
        let empty_response_policy = req
            .empty_response_policy
            .clone()
            .unwrap_or_else(|| current_config.effective_empty_response_policy());
        empty_response_policy
            .validate()
            .map_err(AdminServiceError::InvalidCredential)?;
        let EmptyTurnSettings {
            status_code: empty_turn_error_status_code,
            backoff_mode: empty_turn_retry_backoff_mode,
            base_delay_ms: empty_turn_retry_base_delay_ms,
            max_delay_ms: empty_turn_retry_max_delay_ms,
            jitter_percent: empty_turn_retry_jitter_percent,
        } = resolve_empty_turn_settings(&req, &current_config);
        let credential_auto_heal_min_interval_secs = req
            .credential_auto_heal_min_interval_secs
            .unwrap_or(current_config.credential_auto_heal_min_interval_secs)
            .min(86_400);
        let credential_auto_heal_max_consecutive_rounds = req
            .credential_auto_heal_max_consecutive_rounds
            .unwrap_or(current_config.credential_auto_heal_max_consecutive_rounds)
            .min(1_000);
        let kiro_version_auto_sync_enabled = req
            .kiro_version_auto_sync_enabled
            .unwrap_or(current_config.kiro_version_auto_sync_enabled);
        let kiro_runtime_domain_enabled = req
            .kiro_runtime_domain_enabled
            .unwrap_or(current_config.kiro_runtime_domain_enabled);
        let profile_self_consistency_enabled = req
            .profile_self_consistency_enabled
            .unwrap_or(current_config.profile_self_consistency_enabled);
        let credential_protocol_error_cooldown_secs = req
            .credential_protocol_error_cooldown_secs
            .unwrap_or(current_config.credential_protocol_error_cooldown_secs);
        let credential_auth_error_cooldown_secs = req
            .credential_auth_error_cooldown_secs
            .unwrap_or(current_config.credential_auth_error_cooldown_secs);
        let credential_cooldown_backoff_multiplier = req
            .credential_cooldown_backoff_multiplier
            .unwrap_or(current_config.credential_cooldown_backoff_multiplier);
        let credential_cooldown_jitter_percent = req
            .credential_cooldown_jitter_percent
            .unwrap_or(current_config.credential_cooldown_jitter_percent);
        let credential_probation_secs = req
            .credential_probation_secs
            .unwrap_or(current_config.credential_probation_secs);
        let dispatch_global_max_concurrent_requests = req
            .dispatch_global_max_concurrent_requests
            .unwrap_or(current_config.dispatch_global_max_concurrent_requests);
        let dispatch_max_queued_requests = req
            .dispatch_max_queued_requests
            .unwrap_or(current_config.dispatch_max_queued_requests);
        let weighted_capacity = req
            .weighted_capacity
            .clone()
            .unwrap_or_else(|| current_config.weighted_capacity.clone())
            .normalized();
        let warmup_selection_percent = req
            .credential_warmup_selection_percent
            .unwrap_or(current_config.credential_warmup_selection_percent);
        let warmup_max_selection_percent = req
            .credential_warmup_max_selection_percent
            .unwrap_or(current_config.credential_warmup_max_selection_percent);
        let scheduler_error_ewma_alpha = req
            .scheduler_error_ewma_alpha
            .unwrap_or(current_config.scheduler_error_ewma_alpha);
        let scheduler_priority_weight = req
            .scheduler_priority_weight
            .unwrap_or(current_config.scheduler_priority_weight);
        let scheduler_load_weight = req
            .scheduler_load_weight
            .unwrap_or(current_config.scheduler_load_weight);
        let scheduler_error_weight = req
            .scheduler_error_weight
            .unwrap_or(current_config.scheduler_error_weight);
        let scheduler_latency_weight = req
            .scheduler_latency_weight
            .unwrap_or(current_config.scheduler_latency_weight);
        let scheduler_probation_weight = req
            .scheduler_probation_weight
            .unwrap_or(current_config.scheduler_probation_weight);
        let scheduler_selection_pressure_weight = req
            .scheduler_selection_pressure_weight
            .unwrap_or(current_config.scheduler_selection_pressure_weight);
        let scheduler_total_selection_weight = req
            .scheduler_total_selection_weight
            .unwrap_or(current_config.scheduler_total_selection_weight);
        let scheduler_top_k = req
            .scheduler_top_k
            .unwrap_or(current_config.scheduler_top_k);
        let selection_failure_sample_limit = req
            .selection_failure_sample_limit
            .unwrap_or(current_config.selection_failure_sample_limit);
        let selection_failure_record_enabled = req
            .selection_failure_record_enabled
            .unwrap_or(current_config.selection_failure_record_enabled);
        let prompt_cache_target_read_ratio = req
            .prompt_cache_target_read_ratio
            .unwrap_or(current_config.prompt_cache_target_read_ratio);
        let payload_guard_enabled = req
            .payload_guard_enabled
            .unwrap_or(current_config.payload_guard_enabled);
        let image_processing = req
            .image_processing
            .map(|config| config.normalized())
            .unwrap_or_else(|| current_config.image_processing.normalized());
        let body_conversion = req
            .body_conversion
            .clone()
            .unwrap_or_else(|| current_config.body_conversion.clone());
        let prompt_injection = req
            .prompt_injection
            .clone()
            .unwrap_or_else(|| current_config.prompt_injection.clone())
            .normalized();
        let route_features = req
            .route_features
            .clone()
            .unwrap_or_else(|| current_config.route_features.clone())
            .normalized();
        let claude_models_only = req
            .claude_models_only
            .unwrap_or(current_config.claude_models_only);
        let missing_max_tokens = req
            .missing_max_tokens
            .unwrap_or(current_config.missing_max_tokens)
            .normalized();
        let local_request_compat = req
            .local_request_compat
            .unwrap_or(current_config.local_request_compat);
        let request_capture = req
            .request_capture
            .as_ref()
            .unwrap_or(&current_config.request_capture)
            .normalized();
        let payload_guard_mode = req
            .payload_guard_mode
            .unwrap_or(current_config.payload_guard_mode);
        let payload_guard_max_bytes = req
            .payload_guard_max_bytes
            .and_then(|value| usize::try_from(value).ok())
            .unwrap_or(current_config.payload_guard_max_bytes);
        let payload_guard_kiro_max_weight = req
            .payload_guard_kiro_max_weight
            .and_then(|value| usize::try_from(value).ok())
            .unwrap_or(current_config.payload_guard_kiro_max_weight);
        let payload_guard_safety_margin_bytes = req
            .payload_guard_safety_margin_bytes
            .and_then(|value| usize::try_from(value).ok())
            .unwrap_or(current_config.payload_guard_safety_margin_bytes);
        let payload_guard_trim_history = req
            .payload_guard_trim_history
            .unwrap_or(current_config.payload_guard_trim_history);
        let payload_guard_external_enabled = req
            .payload_guard_external_enabled
            .unwrap_or(current_config.payload_guard_external_enabled);
        let kiro_cache_point_enabled = req
            .kiro_cache_point_enabled
            .unwrap_or(current_config.kiro_cache_point_enabled);
        let kiro_cache_point_tools_only = req
            .kiro_cache_point_tools_only
            .unwrap_or(current_config.kiro_cache_point_tools_only);
        let kiro_cache_point_record_plan = req
            .kiro_cache_point_record_plan
            .unwrap_or(current_config.kiro_cache_point_record_plan);
        let payload_shaping = req
            .payload_shaping
            .map(|patch| patch.apply_to(current_config.payload_shaping))
            .unwrap_or(current_config.payload_shaping);
        let prompt_cache_token_scale = req
            .prompt_cache_token_scale
            .unwrap_or(current_config.prompt_cache_token_scale);
        let prompt_cache_max_simulated_input_tokens = req
            .prompt_cache_max_simulated_input_tokens
            .unwrap_or(current_config.prompt_cache_max_simulated_input_tokens);
        let prompt_cache_cap_jitter_min_tokens = req
            .prompt_cache_cap_jitter_min_tokens
            .unwrap_or(current_config.prompt_cache_cap_jitter_min_tokens);
        let prompt_cache_cap_jitter_max_tokens = req
            .prompt_cache_cap_jitter_max_tokens
            .unwrap_or(current_config.prompt_cache_cap_jitter_max_tokens);
        let prompt_cache_scale_min_input_tokens = req
            .prompt_cache_scale_min_input_tokens
            .unwrap_or(current_config.prompt_cache_scale_min_input_tokens);
        let prompt_cache_creation_control = req
            .prompt_cache_creation_control
            .unwrap_or(current_config.prompt_cache_creation_control)
            .normalized();
        let prompt_cache_max_entries_per_account = req
            .prompt_cache_max_entries_per_account
            .unwrap_or(current_config.prompt_cache_max_entries_per_account);
        let prompt_cache_max_entries_global = req
            .prompt_cache_max_entries_global
            .unwrap_or(current_config.prompt_cache_max_entries_global);
        let prompt_cache_entry_ttl_secs = req
            .prompt_cache_entry_ttl_secs
            .unwrap_or(current_config.prompt_cache_entry_ttl_secs);
        let prompt_cache_estimated_bytes_limit = req
            .prompt_cache_estimated_bytes_limit
            .unwrap_or(current_config.prompt_cache_estimated_bytes_limit);
        let reported_usage = req
            .reported_usage
            .clone()
            .unwrap_or_else(|| current_config.reported_usage.clone())
            .normalized();
        let cache_policy_raw = req
            .cache_policy
            .clone()
            .unwrap_or_else(|| current_config.cache_policy.clone());
        let defined_cache_routes = match req.defined_cache_routes {
            Some(ref routes) => {
                let has_invalid = routes.iter().any(|route| {
                    let trimmed = route.trim();
                    !trimmed.is_empty()
                        && crate::model::config::normalize_defined_cache_route(trimmed).is_none()
                });
                if has_invalid {
                    return Err(AdminServiceError::InvalidCredential(
                        "自定义高缓存路由必须是 /dfcache/{name}，name 只能包含字母、数字、点、下划线或短横线"
                            .to_string(),
                    ));
                }
                normalize_defined_cache_routes(&routes)
            }
            None => normalize_defined_cache_routes(&current_config.defined_cache_routes),
        };
        let cache_policy = cache_policy_raw
            .clone()
            .with_builtin_path_defaults()
            .with_legacy_defined_cache_route_defaults(&defined_cache_routes)
            .normalized();
        let external_pools = req
            .external_pools
            .clone()
            .unwrap_or_else(|| current_config.external_pools.clone());
        let external_pool_policy_changed = external_pools != current_config.external_pools;
        let high_cache_threshold = req
            .high_cache_threshold
            .unwrap_or(current_config.high_cache_threshold);
        let compat_profile = req.compat_profile.unwrap_or(current_config.compat_profile);
        let kiro_agent_mode_strategy = req
            .kiro_agent_mode_strategy
            .unwrap_or(current_config.kiro_agent_mode_strategy);
        let model_resolution_mode = req
            .model_resolution_mode
            .unwrap_or(current_config.model_resolution_mode);
        let model_mapping = req
            .model_mapping
            .clone()
            .unwrap_or_else(|| current_config.model_mapping.clone())
            .normalized();
        let forced_model_mapping = req
            .forced_model_mapping
            .clone()
            .unwrap_or_else(|| current_config.forced_model_mapping.clone())
            .normalized();
        self.validate_forced_model_targets(&forced_model_mapping)?;
        let thinking_policy = req
            .thinking_policy
            .clone()
            .unwrap_or_else(|| current_config.thinking_policy.clone());
        thinking_policy
            .validate()
            .map_err(AdminServiceError::InvalidCredential)?;
        let request_screening = req
            .request_screening
            .as_ref()
            .map(|update| update.merge_update(&current_config.request_screening))
            .transpose()
            .map_err(AdminServiceError::InvalidCredential)?
            .unwrap_or_else(|| current_config.request_screening.clone());
        let force_hide_thinking = req
            .force_hide_thinking
            .unwrap_or(current_config.force_hide_thinking);
        let extract_thinking = req
            .extract_thinking
            .unwrap_or(current_config.extract_thinking);
        let expose_proxy_warnings = req
            .expose_proxy_warnings
            .unwrap_or(current_config.expose_proxy_warnings);
        let audit_log_retention_enabled = req
            .audit_log_retention_enabled
            .unwrap_or(current_config.audit_log_retention_enabled);
        let audit_log_retention_days = req
            .audit_log_retention_days
            .unwrap_or(current_config.audit_log_retention_days);
        if !(crate::model::config::MIN_AUDIT_LOG_RETENTION_DAYS
            ..=crate::model::config::MAX_AUDIT_LOG_RETENTION_DAYS)
            .contains(&audit_log_retention_days)
        {
            return Err(AdminServiceError::InvalidCredential(format!(
                "auditLogRetentionDays 必须在 {} 到 {} 天之间",
                crate::model::config::MIN_AUDIT_LOG_RETENTION_DAYS,
                crate::model::config::MAX_AUDIT_LOG_RETENTION_DAYS
            )));
        }

        validate_runtime_cooldown_settings(
            req.credential_transient_cooldown_secs,
            req.credential_max_cooldown_secs,
            &[
                credential_rate_limit_cooldown_secs,
                credential_server_error_cooldown_secs,
                credential_network_error_cooldown_secs,
                credential_stream_error_cooldown_secs,
                credential_protocol_error_cooldown_secs,
                credential_auth_error_cooldown_secs,
            ],
        )?;
        if !credential_cooldown_backoff_multiplier.is_finite()
            || !(1.0..=10.0).contains(&credential_cooldown_backoff_multiplier)
        {
            return Err(AdminServiceError::InvalidCredential(
                "credentialCooldownBackoffMultiplier 必须在 1 到 10 之间".to_string(),
            ));
        }
        if credential_session_max_concurrent_requests > 1_000 {
            return Err(AdminServiceError::InvalidCredential(
                "credentialSessionMaxConcurrentRequests 不能大于 1000".to_string(),
            ));
        }
        if credential_cooldown_jitter_percent > 100 {
            return Err(AdminServiceError::InvalidCredential(
                "credentialCooldownJitterPercent 不能大于 100".to_string(),
            ));
        }
        if credential_retry_max_attempts > 10_000 {
            return Err(AdminServiceError::InvalidCredential(
                "credentialRetryMaxAttempts 不能大于 10000".to_string(),
            ));
        }
        if !(MIN_CREDENTIAL_INFO_REFRESH_CONCURRENCY..=MAX_CREDENTIAL_INFO_REFRESH_CONCURRENCY)
            .contains(&credential_info_refresh_concurrency)
        {
            return Err(AdminServiceError::InvalidCredential(format!(
                "credentialInfoRefreshConcurrency 必须在 {} 到 {} 之间",
                MIN_CREDENTIAL_INFO_REFRESH_CONCURRENCY, MAX_CREDENTIAL_INFO_REFRESH_CONCURRENCY
            )));
        }
        validate_inference_upstream_max_attempts(inference_upstream_max_attempts)?;
        if inference_first_output_timeout_secs
            > crate::model::config::STREAM_FIRST_OUTPUT_TIMEOUT_MAX_SECS
        {
            return Err(AdminServiceError::InvalidCredential(format!(
                "inferenceFirstOutputTimeoutSecs 不能大于 {}",
                crate::model::config::STREAM_FIRST_OUTPUT_TIMEOUT_MAX_SECS
            )));
        }
        if !(1..=10).contains(&auxiliary_upstream_max_attempts) {
            return Err(AdminServiceError::InvalidCredential(
                "auxiliaryUpstreamMaxAttempts 必须在 1 到 10 之间".to_string(),
            ));
        }
        if !(MIN_AUXILIARY_UPSTREAM_MAX_CONCURRENT_REQUESTS
            ..=MAX_AUXILIARY_UPSTREAM_MAX_CONCURRENT_REQUESTS)
            .contains(&auxiliary_upstream_max_concurrent_requests)
        {
            return Err(AdminServiceError::InvalidCredential(format!(
                "auxiliaryUpstreamMaxConcurrentRequests 必须在 {} 到 {} 之间",
                MIN_AUXILIARY_UPSTREAM_MAX_CONCURRENT_REQUESTS,
                MAX_AUXILIARY_UPSTREAM_MAX_CONCURRENT_REQUESTS
            )));
        }
        if !(MIN_TOKEN_REFRESH_MAX_RPM..=MAX_TOKEN_REFRESH_MAX_RPM).contains(&token_refresh_max_rpm)
        {
            return Err(AdminServiceError::InvalidCredential(format!(
                "tokenRefreshMaxRpm 必须在 {} 到 {} 之间",
                MIN_TOKEN_REFRESH_MAX_RPM, MAX_TOKEN_REFRESH_MAX_RPM
            )));
        }
        if !(MIN_TOKEN_REFRESH_BURST..=MAX_TOKEN_REFRESH_BURST).contains(&token_refresh_burst) {
            return Err(AdminServiceError::InvalidCredential(format!(
                "tokenRefreshBurst 必须在 {} 到 {} 之间",
                MIN_TOKEN_REFRESH_BURST, MAX_TOKEN_REFRESH_BURST
            )));
        }
        if !(MIN_TOKEN_REFRESH_BACKGROUND_INTERVAL_SECS
            ..=MAX_TOKEN_REFRESH_BACKGROUND_INTERVAL_SECS)
            .contains(&token_refresh_background_interval_secs)
        {
            return Err(AdminServiceError::InvalidCredential(format!(
                "tokenRefreshBackgroundIntervalSecs 必须在 {} 到 {} 之间",
                MIN_TOKEN_REFRESH_BACKGROUND_INTERVAL_SECS,
                MAX_TOKEN_REFRESH_BACKGROUND_INTERVAL_SECS
            )));
        }
        if !(MIN_TOKEN_REFRESH_BACKGROUND_LEAD_SECS..=MAX_TOKEN_REFRESH_BACKGROUND_LEAD_SECS)
            .contains(&token_refresh_background_lead_secs)
        {
            return Err(AdminServiceError::InvalidCredential(format!(
                "tokenRefreshBackgroundLeadSecs 必须在 {} 到 {} 之间",
                MIN_TOKEN_REFRESH_BACKGROUND_LEAD_SECS, MAX_TOKEN_REFRESH_BACKGROUND_LEAD_SECS
            )));
        }
        {
            use crate::model::config::{
                MAX_INVENTORY_RENEW_MAX_PER_PASS, MAX_INVENTORY_RENEW_MIN_INTERVAL_SECS,
                MIN_INVENTORY_RENEW_MAX_PER_PASS, MIN_INVENTORY_RENEW_MIN_INTERVAL_SECS,
            };
            if !(MIN_INVENTORY_RENEW_MIN_INTERVAL_SECS..=MAX_INVENTORY_RENEW_MIN_INTERVAL_SECS)
                .contains(&inventory_renew_min_interval_secs)
            {
                return Err(AdminServiceError::InvalidCredential(format!(
                    "inventoryRenewMinIntervalSecs 必须在 {} 到 {} 之间",
                    MIN_INVENTORY_RENEW_MIN_INTERVAL_SECS, MAX_INVENTORY_RENEW_MIN_INTERVAL_SECS
                )));
            }
            if !(MIN_INVENTORY_RENEW_MAX_PER_PASS..=MAX_INVENTORY_RENEW_MAX_PER_PASS)
                .contains(&inventory_renew_max_per_pass)
            {
                return Err(AdminServiceError::InvalidCredential(format!(
                    "inventoryRenewMaxPerPass 必须在 {} 到 {} 之间",
                    MIN_INVENTORY_RENEW_MAX_PER_PASS, MAX_INVENTORY_RENEW_MAX_PER_PASS
                )));
            }
        }
        if credential_prompt_logic_retry_max_attempts > 10_000 {
            return Err(AdminServiceError::InvalidCredential(
                "credentialPromptLogicRetryMaxAttempts 不能大于 10000".to_string(),
            ));
        }
        validate_berserk_settings(local_berserk_max_rounds, local_berserk_round_delay_ms)?;
        if kiro_upstream_response_timeout_secs > 86_400 {
            return Err(AdminServiceError::InvalidCredential(
                "kiroUpstreamResponseTimeoutSecs 不能大于 86400".to_string(),
            ));
        }
        if kiro_upstream_stream_idle_timeout_secs > 86_400 {
            return Err(AdminServiceError::InvalidCredential(
                "kiroUpstreamStreamIdleTimeoutSecs 不能大于 86400".to_string(),
            ));
        }
        if kiro_upstream_stream_max_duration_secs
            > crate::model::config::KIRO_UPSTREAM_STREAM_MAX_DURATION_MAX_SECS
        {
            return Err(AdminServiceError::InvalidCredential(format!(
                "kiroUpstreamStreamMaxDurationSecs 不能大于 {}",
                crate::model::config::KIRO_UPSTREAM_STREAM_MAX_DURATION_MAX_SECS
            )));
        }
        if !(crate::model::config::STREAM_KEEPALIVE_INTERVAL_MIN_SECS
            ..=crate::model::config::STREAM_KEEPALIVE_INTERVAL_MAX_SECS)
            .contains(&stream_keepalive_interval_secs)
        {
            return Err(AdminServiceError::InvalidCredential(format!(
                "streamKeepaliveIntervalSecs 必须在 {}–{} 秒之间",
                crate::model::config::STREAM_KEEPALIVE_INTERVAL_MIN_SECS,
                crate::model::config::STREAM_KEEPALIVE_INTERVAL_MAX_SECS
            )));
        }
        validate_stream_pre_output_hold_secs(stream_pre_output_hold_secs)?;
        if stream_first_output_timeout_secs
            > crate::model::config::STREAM_FIRST_OUTPUT_TIMEOUT_MAX_SECS
        {
            return Err(AdminServiceError::InvalidCredential(format!(
                "streamFirstOutputTimeoutSecs 不能大于 {}",
                crate::model::config::STREAM_FIRST_OUTPUT_TIMEOUT_MAX_SECS
            )));
        }
        if kiro_upstream_stream_retry_max_attempts > 100 {
            return Err(AdminServiceError::InvalidCredential(
                "kiroUpstreamStreamRetryMaxAttempts 不能大于 100".to_string(),
            ));
        }
        if kiro_upstream_usage_only_retry_max_attempts > 100 {
            return Err(AdminServiceError::InvalidCredential(
                "kiroUpstreamUsageOnlyRetryMaxAttempts 不能大于 100".to_string(),
            ));
        }
        if !scheduler_error_ewma_alpha.is_finite()
            || !(0.01..=1.0).contains(&scheduler_error_ewma_alpha)
        {
            return Err(AdminServiceError::InvalidCredential(
                "schedulerErrorEwmaAlpha 必须在 0.01 到 1 之间".to_string(),
            ));
        }
        if [
            scheduler_priority_weight,
            scheduler_load_weight,
            scheduler_error_weight,
            scheduler_latency_weight,
            scheduler_probation_weight,
            scheduler_selection_pressure_weight,
            scheduler_total_selection_weight,
        ]
        .into_iter()
        .any(|value| !value.is_finite() || value < 0.0)
        {
            return Err(AdminServiceError::InvalidCredential(
                "调度评分权重必须为非负有限数字".to_string(),
            ));
        }
        if scheduler_top_k == 0 || scheduler_top_k > 100 {
            return Err(AdminServiceError::InvalidCredential(
                "schedulerTopK 必须在 1 到 100 之间".to_string(),
            ));
        }
        if selection_failure_sample_limit > 1000 {
            return Err(AdminServiceError::InvalidCredential(
                "selectionFailureSampleLimit 不能大于 1000".to_string(),
            ));
        }
        weighted_capacity
            .validate()
            .map_err(AdminServiceError::InvalidCredential)?;
        missing_max_tokens
            .validate()
            .map_err(AdminServiceError::InvalidCredential)?;
        request_capture
            .validate()
            .map_err(AdminServiceError::InvalidCredential)?;
        prompt_injection
            .validate()
            .map_err(AdminServiceError::InvalidCredential)?;
        if warmup_selection_percent > 100 {
            return Err(AdminServiceError::InvalidCredential(
                "credentialWarmupSelectionPercent 不能大于 100".to_string(),
            ));
        }
        if warmup_max_selection_percent > 100 {
            return Err(AdminServiceError::InvalidCredential(
                "credentialWarmupMaxSelectionPercent 不能大于 100".to_string(),
            ));
        }
        if !(0.0..=0.99).contains(&prompt_cache_target_read_ratio)
            || !prompt_cache_target_read_ratio.is_finite()
        {
            return Err(AdminServiceError::InvalidCredential(
                "promptCacheTargetReadRatio 必须在 0 到 0.99 之间".to_string(),
            ));
        }
        if payload_guard_enabled
            && payload_guard_max_bytes > 0
            && payload_guard_max_bytes < 64 * 1024
        {
            return Err(AdminServiceError::InvalidCredential(
                "payloadGuardMaxBytes 启用时必须为 0 或不小于 65536".to_string(),
            ));
        }
        if payload_guard_enabled
            && payload_guard_max_bytes > 0
            && payload_guard_max_bytes.saturating_sub(payload_guard_safety_margin_bytes) < 64 * 1024
        {
            return Err(AdminServiceError::InvalidCredential(
                "payloadGuardSafetyMarginBytes 不能让实际裁剪目标小于 65536".to_string(),
            ));
        }
        if !(1.0..=3.0).contains(&prompt_cache_token_scale) || !prompt_cache_token_scale.is_finite()
        {
            return Err(AdminServiceError::InvalidCredential(
                "promptCacheTokenScale 必须在 1 到 3 之间".to_string(),
            ));
        }
        if prompt_cache_max_simulated_input_tokens < 0 {
            return Err(AdminServiceError::InvalidCredential(
                "promptCacheMaxSimulatedInputTokens 不能小于 0".to_string(),
            ));
        }
        if prompt_cache_cap_jitter_min_tokens < 0 || prompt_cache_cap_jitter_max_tokens < 0 {
            return Err(AdminServiceError::InvalidCredential(
                "promptCacheCapJitterMinTokens 和 promptCacheCapJitterMaxTokens 不能小于 0"
                    .to_string(),
            ));
        }
        if prompt_cache_cap_jitter_min_tokens > prompt_cache_cap_jitter_max_tokens {
            return Err(AdminServiceError::InvalidCredential(
                "promptCacheCapJitterMinTokens 不能大于 promptCacheCapJitterMaxTokens".to_string(),
            ));
        }
        if prompt_cache_scale_min_input_tokens < 0 {
            return Err(AdminServiceError::InvalidCredential(
                "promptCacheScaleMinInputTokens 不能小于 0".to_string(),
            ));
        }
        reported_usage
            .validate()
            .map_err(AdminServiceError::InvalidCredential)?;
        prompt_cache_creation_control
            .validate()
            .map_err(AdminServiceError::InvalidCredential)?;
        if prompt_cache_max_entries_global > 0
            && prompt_cache_max_entries_per_account > prompt_cache_max_entries_global
        {
            return Err(AdminServiceError::InvalidCredential(
                "promptCacheMaxEntriesPerAccount 不能大于 promptCacheMaxEntriesGlobal".to_string(),
            ));
        }
        if prompt_cache_entry_ttl_secs == 0 {
            return Err(AdminServiceError::InvalidCredential(
                "promptCacheEntryTtlSecs 必须大于 0".to_string(),
            ));
        }
        let mut cache_validation_config = current_config.clone();
        cache_validation_config.prompt_cache_target_read_ratio = prompt_cache_target_read_ratio;
        cache_validation_config.prompt_cache_token_scale = prompt_cache_token_scale;
        cache_validation_config.prompt_cache_max_simulated_input_tokens =
            prompt_cache_max_simulated_input_tokens;
        cache_validation_config.prompt_cache_cap_jitter_min_tokens =
            prompt_cache_cap_jitter_min_tokens;
        cache_validation_config.prompt_cache_cap_jitter_max_tokens =
            prompt_cache_cap_jitter_max_tokens;
        cache_validation_config.prompt_cache_scale_min_input_tokens =
            prompt_cache_scale_min_input_tokens;
        cache_validation_config.prompt_cache_creation_control = prompt_cache_creation_control;
        cache_validation_config.prompt_cache_max_entries_per_account =
            prompt_cache_max_entries_per_account;
        cache_validation_config.prompt_cache_max_entries_global = prompt_cache_max_entries_global;
        cache_validation_config.prompt_cache_entry_ttl_secs = prompt_cache_entry_ttl_secs;
        cache_validation_config.prompt_cache_estimated_bytes_limit =
            prompt_cache_estimated_bytes_limit;
        cache_validation_config.reported_usage = reported_usage.clone();
        cache_validation_config.kiro_cache_point_enabled = kiro_cache_point_enabled;
        cache_validation_config.kiro_cache_point_tools_only = kiro_cache_point_tools_only;
        cache_validation_config.kiro_cache_point_record_plan = kiro_cache_point_record_plan;
        cache_policy_raw
            .validate(cache_validation_config.legacy_cache_route_policy_default())
            .map_err(AdminServiceError::InvalidCredential)?;
        request_screening
            .validate()
            .map_err(AdminServiceError::InvalidCredential)?;
        validate_external_pools_config(&external_pools)
            .map_err(AdminServiceError::InvalidCredential)?;
        if high_cache_threshold < 0 {
            return Err(AdminServiceError::InvalidCredential(
                "highCacheThreshold 不能小于 0".to_string(),
            ));
        }

        let credential_rpm = (req.credential_rpm > 0).then_some(req.credential_rpm);
        let compression = req.compression();

        let screening_patch = req.request_screening.clone();
        let expected_version = current_config.runtime_config_db_version;
        self.token_manager
            .try_update_runtime_config_at_version(expected_version, |config| {
                config.credential_rpm = credential_rpm;
                config.request_admission = request_admission;
                config.credential_max_concurrent_requests = req.credential_max_concurrent_requests;
                config.credential_info_refresh_concurrency = credential_info_refresh_concurrency;
                config.kiro_credit_unit_price_usd = kiro_credit_unit_price_usd;
                config.credential_transient_cooldown_secs = req.credential_transient_cooldown_secs;
                config.credential_rate_limit_cooldown_secs = credential_rate_limit_cooldown_secs;
                config.credential_server_error_cooldown_secs =
                    credential_server_error_cooldown_secs;
                config.credential_network_error_cooldown_secs =
                    credential_network_error_cooldown_secs;
                config.credential_stream_error_cooldown_secs =
                    credential_stream_error_cooldown_secs;
                config.credential_empty_turn_cooldown_enabled =
                    credential_empty_turn_cooldown_enabled;
                config.refusal_protection = refusal_protection;
                config.credential_upstream_failure_cooldown_enabled =
                    credential_upstream_failure_cooldown_enabled;
                config.credential_degrade_enabled = credential_degrade_enabled;
                config.credential_degrade_suspend_score = credential_degrade_suspend_score;
                config.credential_degrade_resume_ratio = credential_degrade_resume_ratio;
                config.credential_degrade_half_life_secs = credential_degrade_half_life_secs;
                config.credential_degrade_success_decay = credential_degrade_success_decay;
                config.credential_degrade_probe_percent = credential_degrade_probe_percent;
                config.credential_degrade_empty_turn_weight = credential_degrade_empty_turn_weight;
                config.credential_degrade_stream_weight = credential_degrade_stream_weight;
                config.empty_turn_error_status_code = empty_turn_error_status_code;
                config.empty_response_policy = empty_response_policy.clone();
                config.empty_turn_retry_backoff_mode = empty_turn_retry_backoff_mode.clone();
                config.empty_turn_retry_base_delay_ms = empty_turn_retry_base_delay_ms;
                config.empty_turn_retry_max_delay_ms = empty_turn_retry_max_delay_ms;
                config.empty_turn_retry_jitter_percent = empty_turn_retry_jitter_percent;
                config.credential_auto_heal_min_interval_secs =
                    credential_auto_heal_min_interval_secs;
                config.credential_auto_heal_max_consecutive_rounds =
                    credential_auto_heal_max_consecutive_rounds;
                config.kiro_version_auto_sync_enabled = kiro_version_auto_sync_enabled;
                config.kiro_runtime_domain_enabled = kiro_runtime_domain_enabled;
                config.profile_self_consistency_enabled = profile_self_consistency_enabled;
                config.credential_protocol_error_cooldown_secs =
                    credential_protocol_error_cooldown_secs;
                config.credential_auth_error_cooldown_secs = credential_auth_error_cooldown_secs;
                config.credential_cooldown_backoff_multiplier =
                    credential_cooldown_backoff_multiplier;
                config.credential_cooldown_jitter_percent = credential_cooldown_jitter_percent;
                config.credential_probation_secs = credential_probation_secs;
                config.credential_max_cooldown_secs = req.credential_max_cooldown_secs;
                config.credential_dispatch_max_wait_secs = credential_dispatch_max_wait_secs;
                config.credential_session_max_concurrent_requests =
                    credential_session_max_concurrent_requests;
                config.kiro_upstream_response_timeout_secs = kiro_upstream_response_timeout_secs;
                config.kiro_upstream_stream_idle_timeout_secs =
                    kiro_upstream_stream_idle_timeout_secs;
                config.kiro_upstream_stream_max_duration_secs =
                    kiro_upstream_stream_max_duration_secs;
                config.stream_keepalive_interval_secs = stream_keepalive_interval_secs;
                config.stream_pre_output_hold_secs = stream_pre_output_hold_secs;
                config.stream_first_output_timeout_secs = stream_first_output_timeout_secs;
                config.kiro_upstream_stream_retry_enabled = kiro_upstream_stream_retry_enabled;
                config.kiro_upstream_stream_retry_max_attempts =
                    kiro_upstream_stream_retry_max_attempts;
                config.kiro_upstream_usage_only_retry_max_attempts =
                    kiro_upstream_usage_only_retry_max_attempts;
                config.inference_upstream_max_attempts = inference_upstream_max_attempts;
                config.inference_first_output_timeout_secs = inference_first_output_timeout_secs;
                config.auxiliary_upstream_max_attempts = auxiliary_upstream_max_attempts;
                config.auxiliary_upstream_max_concurrent_requests =
                    auxiliary_upstream_max_concurrent_requests;
                config.token_refresh_max_rpm = token_refresh_max_rpm;
                config.token_refresh_burst = token_refresh_burst;
                config.token_refresh_background_enabled = token_refresh_background_enabled;
                config.token_refresh_background_interval_secs =
                    token_refresh_background_interval_secs;
                config.token_refresh_background_lead_secs = token_refresh_background_lead_secs;
                config.inventory_renew_min_interval_secs = inventory_renew_min_interval_secs;
                config.inventory_renew_max_per_pass = inventory_renew_max_per_pass;
                config.kiro_upstream_stream_retry_on_idle_timeout =
                    kiro_upstream_stream_retry_on_idle_timeout;
                config.kiro_upstream_stream_retry_on_read_error =
                    kiro_upstream_stream_retry_on_read_error;
                config.kiro_upstream_stream_retry_on_status_error =
                    kiro_upstream_stream_retry_on_status_error;
                config.credential_retry_max_attempts = credential_retry_max_attempts;
                config.credential_prompt_logic_retry_enabled =
                    credential_prompt_logic_retry_enabled;
                config.credential_prompt_logic_retry_max_attempts =
                    credential_prompt_logic_retry_max_attempts;
                config.kiro_upstream_region_rotation_enabled =
                    kiro_upstream_region_rotation_enabled;
                config.kiro_region_profile_arn_mismatch_allowed =
                    kiro_region_profile_arn_mismatch_allowed;
                config.default_endpoint = default_endpoint;
                config.cli_protocol_version = cli_protocol_version;
                config.ide_protocol_version = ide_protocol_version;
                config.kiro_endpoint_fallback_enabled = kiro_endpoint_fallback_enabled;
                config.kiro_endpoint_fallback_order = normalized_endpoint_fallback_order;
                config.local_berserk_mode_enabled = local_berserk_mode_enabled;
                config.local_berserk_max_rounds = local_berserk_max_rounds;
                config.local_berserk_round_delay_ms = local_berserk_round_delay_ms;
                config.account_protection_enabled = account_protection_enabled;
                config.account_protection_session_sticky_enabled =
                    account_protection_session_sticky_enabled;
                config.account_protection_request_jitter_enabled =
                    account_protection_request_jitter_enabled;
                config.account_protection_request_jitter_min_ms =
                    account_protection_request_jitter_min_ms;
                config.account_protection_request_jitter_max_ms =
                    account_protection_request_jitter_max_ms;
                config.strip_system_reminders_enabled = strip_system_reminders_enabled;
                config.credential_in_flight_lease_max_secs = credential_in_flight_lease_max_secs;
                config.dispatch_global_max_concurrent_requests =
                    dispatch_global_max_concurrent_requests;
                config.dispatch_max_queued_requests = dispatch_max_queued_requests;
                config.weighted_capacity = weighted_capacity;
                config.credential_warmup_requests = req.credential_warmup_requests;
                config.credential_warmup_selection_percent = warmup_selection_percent;
                config.credential_warmup_max_selection_percent = warmup_max_selection_percent;
                config.scheduler_error_ewma_alpha = scheduler_error_ewma_alpha;
                config.scheduler_priority_weight = scheduler_priority_weight;
                config.scheduler_load_weight = scheduler_load_weight;
                config.scheduler_error_weight = scheduler_error_weight;
                config.scheduler_latency_weight = scheduler_latency_weight;
                config.scheduler_probation_weight = scheduler_probation_weight;
                config.scheduler_selection_pressure_weight = scheduler_selection_pressure_weight;
                config.scheduler_total_selection_weight = scheduler_total_selection_weight;
                config.scheduler_top_k = scheduler_top_k;
                config.selection_failure_sample_limit = selection_failure_sample_limit;
                config.selection_failure_record_enabled = selection_failure_record_enabled;
                config.compression = compression.clone();
                config.image_processing = image_processing;
                config.body_conversion = body_conversion;
                config.prompt_injection = prompt_injection;
                config.route_features = route_features;
                config.claude_models_only = claude_models_only;
                config.missing_max_tokens = missing_max_tokens;
                config.local_request_compat = local_request_compat;
                config.request_capture = request_capture;
                config.payload_guard_enabled = payload_guard_enabled;
                config.payload_guard_mode = payload_guard_mode;
                config.payload_guard_max_bytes = payload_guard_max_bytes;
                config.payload_guard_kiro_max_weight = payload_guard_kiro_max_weight;
                config.payload_guard_safety_margin_bytes = payload_guard_safety_margin_bytes;
                config.payload_guard_trim_history = payload_guard_trim_history;
                config.payload_guard_external_enabled = payload_guard_external_enabled;
                config.kiro_cache_point_enabled = kiro_cache_point_enabled;
                config.kiro_cache_point_tools_only = kiro_cache_point_tools_only;
                config.kiro_cache_point_record_plan = kiro_cache_point_record_plan;
                config.payload_shaping = payload_shaping;
                config.prompt_cache_target_read_ratio = prompt_cache_target_read_ratio;
                config.prompt_cache_token_scale = prompt_cache_token_scale;
                config.prompt_cache_max_simulated_input_tokens =
                    prompt_cache_max_simulated_input_tokens;
                config.prompt_cache_cap_jitter_min_tokens = prompt_cache_cap_jitter_min_tokens;
                config.prompt_cache_cap_jitter_max_tokens = prompt_cache_cap_jitter_max_tokens;
                config.prompt_cache_scale_min_input_tokens = prompt_cache_scale_min_input_tokens;
                config.prompt_cache_creation_control = prompt_cache_creation_control;
                config.prompt_cache_max_entries_per_account = prompt_cache_max_entries_per_account;
                config.prompt_cache_max_entries_global = prompt_cache_max_entries_global;
                config.prompt_cache_entry_ttl_secs = prompt_cache_entry_ttl_secs;
                config.prompt_cache_estimated_bytes_limit = prompt_cache_estimated_bytes_limit;
                config.reported_usage = reported_usage;
                config.cache_policy = cache_policy;
                config.defined_cache_routes = defined_cache_routes;
                config.external_pools = external_pools;
                config.high_cache_threshold = high_cache_threshold;
                config.compat_profile = compat_profile;
                config.kiro_agent_mode_strategy = kiro_agent_mode_strategy;
                config.model_resolution_mode = model_resolution_mode;
                config.model_mapping = model_mapping;
                config.forced_model_mapping = forced_model_mapping;
                config.extract_thinking = extract_thinking;
                config.force_hide_thinking = force_hide_thinking;
                if let Some(guard) = req.reasoning_extraction_guard {
                    config.reasoning_extraction_guard = guard;
                }
                // Re-merge under the manager's write transaction, so an old
                // client's omitted field cannot restore a stale scope snapshot.
                if let Some(patch) = &screening_patch {
                    config.request_screening = patch
                        .merge_update(&config.request_screening)
                        .map_err(anyhow::Error::msg)?;
                }
                config.thinking_policy = thinking_policy.clone();
                config.expose_proxy_warnings = expose_proxy_warnings;
                config.audit_log_retention_enabled = audit_log_retention_enabled;
                config.audit_log_retention_days = audit_log_retention_days;
                Ok(())
            })
            .map_err(map_runtime_config_error)?;
        self.request_admission.update_config(request_admission);
        let updated_config = self.token_manager.runtime_config();
        self.refresh_request_api_key_runtime(&updated_config);
        let audit_detail = Self::runtime_config_audit_detail(&current_config, &updated_config);
        self.audit(
            "update_runtime_config",
            "runtime_config",
            Some("default".to_string()),
            true,
            None,
            audit_detail,
        );
        if external_pool_policy_changed {
            self.external_pool_manager
                .invalidate_external_pool_policy_state();
            self.invalidate_admin_cache_pattern("admin_cache:external_pools:*");
        }

        Ok(self.get_runtime_config())
    }

    /// 设置凭据预热剩余请求数。
    pub fn set_warmup(&self, id: u64, req: SetWarmupRequest) -> Result<(), AdminServiceError> {
        self.token_manager
            .set_warmup_remaining(id, req.warmup_remaining)
            .map_err(|e| AdminServiceError::InvalidCredential(e.to_string()))?;
        self.audit(
            "set_credential_warmup",
            "credential",
            Some(id.to_string()),
            true,
            None,
            json!({ "warmupRemaining": req.warmup_remaining }),
        );
        Ok(())
    }

    /// 清理指定凭据的并发占用 lease。
    pub fn clear_in_flight(
        &self,
        id: u64,
        req: ClearInFlightRequest,
    ) -> Result<usize, AdminServiceError> {
        let snapshot = self.token_manager.snapshot();
        if !snapshot.entries.iter().any(|entry| entry.id == id) {
            return Err(AdminServiceError::NotFound { id });
        }
        let min_idle = req.min_idle_secs.map(StdDuration::from_secs);
        let cleared = self.token_manager.clear_in_flight_leases(id, min_idle);
        self.audit(
            "clear_credential_in_flight",
            "credential",
            Some(id.to_string()),
            true,
            None,
            json!({ "minIdleSecs": req.min_idle_secs, "cleared": cleared }),
        );
        Ok(cleared)
    }

    /// 获取负载均衡模式
    pub fn get_load_balancing_mode(&self) -> LoadBalancingModeResponse {
        LoadBalancingModeResponse {
            mode: self.token_manager.get_load_balancing_mode(),
        }
    }

    /// 设置负载均衡模式
    pub fn set_load_balancing_mode(
        &self,
        req: SetLoadBalancingModeRequest,
    ) -> Result<LoadBalancingModeResponse, AdminServiceError> {
        req.mode
            .parse::<crate::kiro::token_manager::LoadBalancingMode>()
            .map_err(AdminServiceError::InvalidCredential)?;

        self.token_manager
            .set_load_balancing_mode(req.mode.clone())
            .map_err(map_runtime_config_error)?;
        self.audit(
            "set_load_balancing_mode",
            "runtime_config",
            Some("default".to_string()),
            true,
            None,
            json!({ "mode": req.mode }),
        );

        Ok(LoadBalancingModeResponse { mode: req.mode })
    }

    /// 强制刷新指定凭据的 Token
    pub async fn force_refresh_token(&self, id: u64) -> Result<(), AdminServiceError> {
        self.token_manager
            .force_refresh_token_for(id)
            .await
            .map_err(|e| self.classify_balance_error(e, id))?;
        self.invalidate_balance_cache(id);
        self.audit(
            "force_refresh_token",
            "credential",
            Some(id.to_string()),
            true,
            None,
            json!({}),
        );
        Ok(())
    }

    // ============ 错误分类 ============

    /// 分类简单操作错误（set_disabled, set_priority, reset_and_enable）
    fn classify_error(&self, e: anyhow::Error, id: u64) -> AdminServiceError {
        let msg = e.to_string();
        if msg.contains("不存在") {
            AdminServiceError::NotFound { id }
        } else {
            AdminServiceError::InternalError(msg)
        }
    }

    /// 分类账号信息查询错误（可能涉及上游 API 调用）
    fn classify_balance_error(&self, e: anyhow::Error, id: u64) -> AdminServiceError {
        let msg = e.to_string();
        let classified = self.classify_balance_error_message(msg.clone(), id);
        let Some(retry_after) = local_rate_limit_retry_after(&e) else {
            return classified;
        };

        AdminServiceError::LocalRateLimited {
            source: Box::new(classified),
            retry_after,
        }
    }

    fn classify_balance_error_message(&self, msg: String, id: u64) -> AdminServiceError {
        // 1. 凭据不存在
        if msg.contains("不存在") {
            return AdminServiceError::NotFound { id };
        }

        // 2. API Key 凭据不支持刷新：客户端请求错误，映射为 400
        if msg.contains("API Key 凭据不支持刷新") {
            return AdminServiceError::InvalidCredential(msg);
        }
        if msg.contains("refreshToken 已失效") || msg.contains("invalid_grant") {
            return AdminServiceError::InvalidCredential(msg);
        }

        // 3. 上游服务错误特征：HTTP 响应错误或网络错误
        let is_upstream_error =
            // HTTP 响应错误（来自 refresh_*_token 的错误消息）
            msg.contains("凭证已过期或无效") ||
            msg.contains("权限不足") ||
            msg.contains("已被限流") ||
            msg.contains("服务器错误") ||
            msg.contains("Token 刷新失败") ||
            msg.contains("暂时不可用") ||
            // 网络错误（reqwest 错误）
            msg.contains("error trying to connect") ||
            msg.contains("connection") ||
            msg.contains("timeout") ||
            msg.contains("timed out");

        if is_upstream_error {
            AdminServiceError::UpstreamError(msg)
        } else {
            // 4. 默认归类为内部错误（本地验证失败、配置错误等）
            // 包括：缺少 refreshToken、refreshToken 已被截断、无法生成 machineId 等
            AdminServiceError::InternalError(msg)
        }
    }

    fn classify_test_error(&self, e: anyhow::Error, id: u64) -> AdminServiceError {
        let msg = e.to_string();
        if msg.contains("不存在") {
            AdminServiceError::NotFound { id }
        } else if msg.contains("已禁用") || msg.contains("不支持") {
            AdminServiceError::InvalidCredential(msg)
        } else {
            AdminServiceError::UpstreamError(msg)
        }
    }

    /// 分类添加凭据错误
    fn classify_add_error(&self, e: anyhow::Error) -> AdminServiceError {
        if let Some(retry_after) = local_rate_limit_retry_after(&e) {
            return AdminServiceError::LocalRateLimited {
                source: Box::new(AdminServiceError::InternalError(e.to_string())),
                retry_after,
            };
        }
        let msg = e.to_string();

        if msg.contains("凭据已存在")
            || msg.contains("refreshToken 重复")
            || msg.contains("kiroApiKey 重复")
        {
            return AdminServiceError::Conflict(msg);
        }

        // 凭据验证失败（refreshToken 无效、格式错误等）
        let is_invalid_credential = msg.contains("缺少 refreshToken")
            || msg.contains("refreshToken 为空")
            || msg.contains("refreshToken 已被截断")
            || msg.contains("缺少 kiroApiKey")
            || msg.contains("kiroApiKey 为空")
            || msg.contains("代理资源不存在")
            || msg.contains("代理资源不存在或已禁用")
            || msg.contains("refreshToken 已失效")
            || msg.contains("invalid_grant")
            || msg.contains("凭证已过期或无效")
            || msg.contains("权限不足")
            || msg.contains("已被限流");

        if is_invalid_credential {
            AdminServiceError::InvalidCredential(msg)
        } else if msg.contains("error trying to connect")
            || msg.contains("connection")
            || msg.contains("timeout")
        {
            AdminServiceError::UpstreamError(msg)
        } else {
            AdminServiceError::InternalError(msg)
        }
    }

    /// 分类删除凭据错误
    fn classify_delete_error(&self, e: anyhow::Error, id: u64) -> AdminServiceError {
        let msg = e.to_string();
        if msg.contains("不存在") {
            AdminServiceError::NotFound { id }
        } else if msg.contains("正在执行")
            || msg.contains("正在刷新 Token")
            || msg.contains("正在删除或移入库存")
        {
            AdminServiceError::Conflict(msg)
        } else {
            AdminServiceError::InternalError(msg)
        }
    }
}

fn manual_model_item_from_request(
    req: UpsertManualModelRequest,
) -> Result<ModelCapabilityItem, AdminServiceError> {
    let model = normalize_model_id(&req.model);
    validate_manual_model_id(&model)?;
    let display_name = req
        .display_name
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(&model)
        .to_string();
    if matches!(req.max_input_tokens, Some(value) if value <= 0) {
        return Err(AdminServiceError::InvalidCredential(
            "输入上限必须大于 0，或留空".to_string(),
        ));
    }
    if matches!(req.max_output_tokens, Some(value) if value <= 0) {
        return Err(AdminServiceError::InvalidCredential(
            "输出上限必须大于 0，或留空".to_string(),
        ));
    }
    Ok(ModelCapabilityItem {
        listed: true,
        wire_model_id: None,
        model,
        display_name,
        description: req
            .description
            .and_then(|value| (!value.trim().is_empty()).then(|| value.trim().to_string())),
        max_input_tokens: req.max_input_tokens,
        max_output_tokens: req.max_output_tokens,
        supports_prompt_caching: req.supports_prompt_caching,
        supported_input_types: normalize_supported_input_types(req.supported_input_types),
        source: Some(MANUAL_SOURCE.to_string()),
    })
}

fn validate_manual_model_id(model: &str) -> Result<(), AdminServiceError> {
    if model.is_empty() {
        return Err(AdminServiceError::InvalidCredential(
            "模型 ID 不能为空".to_string(),
        ));
    }
    if model.len() > MAX_MANUAL_MODEL_ID_LEN {
        return Err(AdminServiceError::InvalidCredential(format!(
            "模型 ID 不能超过 {} 个字符",
            MAX_MANUAL_MODEL_ID_LEN
        )));
    }
    if !model.chars().all(|ch| {
        ch.is_ascii_lowercase()
            || ch.is_ascii_digit()
            || matches!(ch, '-' | '_' | '.' | ':' | '[' | ']')
    }) {
        return Err(AdminServiceError::InvalidCredential(
            "模型 ID 只能包含小写字母、数字、-、_、.、:、[、]".to_string(),
        ));
    }
    Ok(())
}

fn parse_json_model_test_response(body_bytes: &[u8]) -> Result<String, AdminServiceError> {
    let value: serde_json::Value = serde_json::from_slice(body_bytes)
        .map_err(|e| AdminServiceError::UpstreamError(format!("解析测试响应失败: {}", e)))?;
    if let Some(message) = json_model_test_error_message(&value) {
        return Err(AdminServiceError::UpstreamError(message));
    }
    let mut text = String::new();
    collect_json_model_test_text(&value, &mut text);
    if text.trim().is_empty() {
        return Err(AdminServiceError::UpstreamError(
            "模型调用成功但响应为空".to_string(),
        ));
    }
    Ok(text)
}

fn json_model_test_error_message(value: &serde_json::Value) -> Option<String> {
    let error = value.get("error")?;
    if error.is_null() {
        return None;
    }
    let message = error
        .as_str()
        .map(str::to_string)
        .or_else(|| {
            error
                .get("message")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string)
        })
        .or_else(|| {
            error
                .get("Message")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_else(|| error.to_string());
    Some(message)
}

fn collect_json_model_test_text(value: &serde_json::Value, out: &mut String) {
    match value {
        serde_json::Value::Object(map) => {
            if let Some(text) = map.get("text").and_then(serde_json::Value::as_str) {
                out.push_str(text);
            }
            for (key, child) in map {
                if key != "text" {
                    collect_json_model_test_text(child, out);
                }
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                collect_json_model_test_text(item, out);
            }
        }
        _ => {}
    }
}

fn parse_model_test_response(
    body_bytes: &[u8],
    content_type: Option<&str>,
) -> Result<String, AdminServiceError> {
    let media_type = content_type
        .and_then(|value| value.split(';').next())
        .map(str::trim)
        .map(str::to_ascii_lowercase);
    let trimmed_start = body_bytes
        .iter()
        .position(|byte| !byte.is_ascii_whitespace())
        .map(|index| &body_bytes[index..])
        .unwrap_or_default();
    let is_json = media_type
        .as_deref()
        .is_some_and(|media| media == "application/json" || media.ends_with("+json"))
        || trimmed_start.starts_with(b"{");
    if is_json {
        return parse_json_model_test_response(body_bytes);
    }
    let is_sse = media_type.as_deref() == Some("text/event-stream")
        || trimmed_start.starts_with(b"event:")
        || trimmed_start.starts_with(b"data:")
        || trimmed_start.starts_with(b":");
    let mut decoder = if is_sse {
        EventStreamDecoder::new_sse()
    } else {
        EventStreamDecoder::new()
    };
    decoder
        .feed(body_bytes)
        .map_err(|e| AdminServiceError::UpstreamError(format!("解析测试响应失败: {}", e)))?;

    let mut text_content = String::new();
    let mut invalid_state: Option<String> = None;
    let mut error: Option<String> = None;
    let mut exception: Option<String> = None;
    for result in decoder.decode_iter() {
        match result {
            Ok(frame) => match Event::from_frame(frame) {
                Ok(Event::AssistantResponse(resp)) => {
                    text_content.push_str(&resp.content);
                }
                Ok(Event::InvalidState(invalid)) => {
                    invalid_state = Some(invalid.error_text());
                }
                Ok(Event::Error {
                    error_code,
                    error_message,
                }) => {
                    error = Some(format!("{}: {}", error_code, error_message));
                }
                Ok(Event::Exception {
                    exception_type,
                    message,
                }) => {
                    exception = Some(format!("{}: {}", exception_type, message));
                }
                Ok(_) => {}
                Err(e) => {
                    tracing::warn!("测试响应事件解析失败: {}", e);
                }
            },
            Err(e) => {
                tracing::warn!("测试响应解码失败: {}", e);
            }
        }
    }

    if let Some(message) = invalid_state {
        return Err(AdminServiceError::UpstreamError(message));
    }
    if let Some(message) = error {
        return Err(AdminServiceError::UpstreamError(message));
    }
    if let Some(message) = exception {
        return Err(AdminServiceError::UpstreamError(message));
    }
    if text_content.trim().is_empty() {
        return Err(AdminServiceError::UpstreamError(
            "模型调用成功但响应为空".to_string(),
        ));
    }

    Ok(text_content)
}

fn normalize_page(page: usize) -> usize {
    page.max(1)
}

fn normalize_credentials_limit(limit: usize) -> usize {
    if limit == 0 {
        DEFAULT_CREDENTIALS_PAGE_LIMIT
    } else {
        limit.min(MAX_CREDENTIALS_LIST_PAGE_LIMIT)
    }
}

fn total_pages(total: usize, limit: usize) -> usize {
    if total == 0 { 0 } else { total.div_ceil(limit) }
}

fn required_trimmed(value: String, label: &str) -> Result<String, AdminServiceError> {
    let value = value.trim();
    if value.is_empty() {
        return Err(AdminServiceError::InvalidCredential(format!(
            "{}不能为空",
            label
        )));
    }
    Ok(value.to_string())
}

fn optional_trimmed(value: Option<String>) -> Option<String> {
    value
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn normalize_optional_update(value: Option<Option<String>>) -> Option<Option<String>> {
    value.map(|value| {
        value.and_then(|value| {
            let value = value.trim().to_string();
            (!value.is_empty()).then_some(value)
        })
    })
}

fn normalize_proxy_url(value: Option<String>) -> Result<Option<String>, AdminServiceError> {
    match value {
        Some(value) => {
            let value = value.trim();
            if value.is_empty() {
                Ok(None)
            } else if value.eq_ignore_ascii_case(KiroCredentials::PROXY_DIRECT) {
                Ok(Some(KiroCredentials::PROXY_DIRECT.to_string()))
            } else {
                validate_proxy_url(value).map(Some)
            }
        }
        None => Ok(None),
    }
}

fn validate_proxy_url(value: &str) -> Result<String, AdminServiceError> {
    validate_proxy_url_with_default_protocol(value, "http")
}

fn validate_proxy_import_default_protocol(
    value: Option<String>,
) -> Result<String, AdminServiceError> {
    let protocol = value
        .as_deref()
        .unwrap_or("http")
        .trim()
        .trim_end_matches("://")
        .to_lowercase();
    match protocol.as_str() {
        "http" | "https" | "socks5" | "socks5h" => Ok(protocol),
        "" => Ok("http".to_string()),
        other => Err(AdminServiceError::InvalidCredential(format!(
            "不支持的默认代理协议: {}，仅支持 http/https/socks5/socks5h",
            other
        ))),
    }
}

fn validate_proxy_url_with_default_protocol(
    value: &str,
    default_protocol: &str,
) -> Result<String, AdminServiceError> {
    let value = value.trim();
    let normalized = if value.contains("://") {
        value.to_string()
    } else {
        format!("{}://{}", default_protocol, value)
    };
    let parsed = url::Url::parse(&normalized).map_err(|_| {
        AdminServiceError::InvalidCredential(
            "代理 URL 必须是有效的 host:port 或 http://、https://、socks5://、socks5h:// 地址"
                .to_string(),
        )
    })?;
    match parsed.scheme() {
        "http" | "https" | "socks5" | "socks5h" => {
            if parsed.host_str().is_none() || parsed.port_or_known_default().is_none() {
                return Err(AdminServiceError::InvalidCredential(
                    "代理 URL 必须包含主机名和端口".to_string(),
                ));
            }
            Ok(normalized)
        }
        scheme => Err(AdminServiceError::InvalidCredential(format!(
            "不支持的代理协议: {}，仅支持 http/https/socks5/socks5h",
            scheme
        ))),
    }
}

fn proxy_resource_dedupe_key(
    proxy_url: &str,
    proxy_username: Option<&str>,
    proxy_password: Option<&str>,
) -> String {
    format!(
        "{}\n{}\n{}",
        proxy_url.trim().trim_end_matches('/').to_lowercase(),
        proxy_username.unwrap_or("").trim(),
        proxy_password.unwrap_or("").trim()
    )
}

fn parse_proxy_resource_import_content(
    content: &str,
) -> Result<Vec<Result<ProxyResourceImportEntry, String>>, AdminServiceError> {
    let content = content.trim();
    if content.is_empty() {
        return Ok(Vec::new());
    }

    if let Ok(value) = serde_json::from_str::<serde_json::Value>(content) {
        let values = match value {
            serde_json::Value::Array(values) => values,
            value => vec![value],
        };
        return Ok(values
            .into_iter()
            .map(|value| match value {
                serde_json::Value::String(line) => parse_proxy_import_line(&line),
                serde_json::Value::Object(_) => serde_json::from_value(value)
                    .map_err(|err| format!("代理对象格式无效: {}", err)),
                _ => Err("代理项必须是字符串或对象".to_string()),
            })
            .collect());
    }

    let mut items = Vec::new();
    for line in content
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
    {
        if line.starts_with('{') || line.starts_with('[') {
            let value = match serde_json::from_str::<serde_json::Value>(line) {
                Ok(value) => value,
                Err(err) if line.starts_with('{') => {
                    return Err(AdminServiceError::InvalidCredential(format!(
                        "JSONL 解析失败: {}",
                        err
                    )));
                }
                Err(_) => {
                    items.push(parse_proxy_import_line(line));
                    continue;
                }
            };
            match value {
                serde_json::Value::Array(values) => {
                    for value in values {
                        items.push(match value {
                            serde_json::Value::String(line) => parse_proxy_import_line(&line),
                            serde_json::Value::Object(_) => serde_json::from_value(value)
                                .map_err(|err| format!("代理对象格式无效: {}", err)),
                            _ => Err("代理项必须是字符串或对象".to_string()),
                        });
                    }
                }
                serde_json::Value::String(line) => items.push(parse_proxy_import_line(&line)),
                serde_json::Value::Object(_) => items.push(
                    serde_json::from_value(value)
                        .map_err(|err| format!("代理对象格式无效: {}", err)),
                ),
                _ => items.push(Err("代理项必须是字符串或对象".to_string())),
            }
        } else {
            items.push(parse_proxy_import_line(line));
        }
    }
    Ok(items)
}

fn parse_proxy_import_line(line: &str) -> Result<ProxyResourceImportEntry, String> {
    let line = line.trim();
    if line.is_empty() {
        return Err("代理项不能为空".to_string());
    }

    if line.contains("://") {
        if let Ok(mut parsed) = url::Url::parse(line) {
            let username = parsed.username().trim().to_string();
            let password = parsed.password().map(str::to_string);
            if !username.is_empty() || password.is_some() {
                let _ = parsed.set_username("");
                let _ = parsed.set_password(None);
                return Ok(ProxyResourceImportEntry {
                    name: None,
                    proxy_url: Some(parsed.to_string()),
                    proxy_username: (!username.is_empty()).then_some(username),
                    proxy_password: password,
                    enabled: None,
                    notes: None,
                });
            }
        }
        return Ok(ProxyResourceImportEntry {
            name: None,
            proxy_url: Some(line.to_string()),
            proxy_username: None,
            proxy_password: None,
            enabled: None,
            notes: None,
        });
    }

    if let Some((credentials, address)) = line.split_once('@') {
        if let Some((username, password)) = credentials.split_once(':') {
            return Ok(ProxyResourceImportEntry {
                name: None,
                proxy_url: Some(address.trim().to_string()),
                proxy_username: Some(username.trim().to_string()),
                proxy_password: Some(password.trim().to_string()),
                enabled: None,
                notes: None,
            });
        }
    }

    if line.starts_with('[') {
        if let Some(close) = line.find("]:") {
            let address = &line[..close + 1];
            let fields = line[close + 2..].splitn(3, ':').collect::<Vec<_>>();
            if fields.len() == 3 && fields[0].parse::<u16>().is_ok() {
                return Ok(ProxyResourceImportEntry {
                    name: None,
                    proxy_url: Some(format!("{}:{}", address, fields[0].trim())),
                    proxy_username: Some(fields[1].trim().to_string()),
                    proxy_password: Some(fields[2].trim().to_string()),
                    enabled: None,
                    notes: None,
                });
            }
        }
    }

    let (parts, separator) = if line.contains("----") {
        (
            line.split("----").map(str::trim).collect::<Vec<_>>(),
            "----",
        )
    } else if line.contains('|') {
        (line.split('|').map(str::trim).collect::<Vec<_>>(), "|")
    } else if line.contains('\t') {
        (line.split('\t').map(str::trim).collect::<Vec<_>>(), "\t")
    } else if line.contains(',') {
        (line.split(',').map(str::trim).collect::<Vec<_>>(), ",")
    } else {
        (line.splitn(4, ':').map(str::trim).collect::<Vec<_>>(), ":")
    };

    if separator == ":" && parts.len() == 4 {
        return Ok(ProxyResourceImportEntry {
            name: None,
            proxy_url: Some(format!("{}:{}", parts[0], parts[1])),
            proxy_username: Some(parts[2].to_string()),
            proxy_password: Some(parts[3].to_string()),
            enabled: None,
            notes: None,
        });
    }
    if parts.len() == 4 && separator != ":" {
        return Ok(ProxyResourceImportEntry {
            name: Some(parts[0].to_string()),
            proxy_url: Some(parts[1].to_string()),
            proxy_username: Some(parts[2].to_string()),
            proxy_password: Some(parts[3].to_string()),
            enabled: None,
            notes: None,
        });
    }
    if parts.len() == 3 {
        if separator != ":" && looks_like_host_port(parts[0]) {
            return Ok(ProxyResourceImportEntry {
                name: None,
                proxy_url: Some(parts[0].to_string()),
                proxy_username: Some(parts[1].to_string()),
                proxy_password: Some(parts[2].to_string()),
                enabled: None,
                notes: None,
            });
        }
        if separator != ":" {
            return Ok(ProxyResourceImportEntry {
                name: Some(parts[0].to_string()),
                proxy_url: Some(parts[1].to_string()),
                proxy_username: Some(parts[2].to_string()),
                proxy_password: None,
                enabled: None,
                notes: None,
            });
        }
    }
    if parts.len() == 2 && separator != ":" {
        return Ok(ProxyResourceImportEntry {
            name: Some(parts[0].to_string()),
            proxy_url: Some(parts[1].to_string()),
            proxy_username: None,
            proxy_password: None,
            enabled: None,
            notes: None,
        });
    }
    Ok(ProxyResourceImportEntry {
        name: None,
        proxy_url: Some(line.to_string()),
        proxy_username: None,
        proxy_password: None,
        enabled: None,
        notes: None,
    })
}

fn looks_like_host_port(value: &str) -> bool {
    let value = value.trim();
    if value.starts_with('[') {
        return value
            .rfind("]:")
            .is_some_and(|index| value[index + 2..].parse::<u16>().is_ok());
    }
    value
        .rsplit_once(':')
        .and_then(|(_, port)| port.parse::<u16>().ok())
        .is_some()
}

fn validate_proxy_test_url(value: Option<String>) -> Result<String, AdminServiceError> {
    let value = optional_trimmed(value).unwrap_or_else(|| DEFAULT_PROXY_TEST_URL.to_string());
    let parsed = url::Url::parse(&value).map_err(|_| {
        AdminServiceError::InvalidCredential(
            "代理测试 URL 必须是 http:// 或 https:// 开头的完整地址".to_string(),
        )
    })?;
    if parsed.host_str().is_none() {
        return Err(AdminServiceError::InvalidCredential(
            "代理测试 URL 必须包含主机名".to_string(),
        ));
    }
    match parsed.scheme() {
        "http" | "https" => Ok(value),
        scheme => Err(AdminServiceError::InvalidCredential(format!(
            "不支持的代理测试 URL 协议: {}，仅支持 http/https",
            scheme
        ))),
    }
}

fn proxy_test_preview(body: &str) -> Option<String> {
    let preview = body
        .trim()
        .chars()
        .take(PROXY_TEST_PREVIEW_CHARS)
        .collect::<String>();
    (!preview.is_empty()).then_some(preview)
}

fn validate_stream_pre_output_hold_secs(seconds: u64) -> Result<(), AdminServiceError> {
    if seconds > crate::model::config::STREAM_PRE_OUTPUT_HOLD_MAX_SECS {
        return Err(AdminServiceError::InvalidCredential(format!(
            "streamPreOutputHoldSecs 不能大于 {}",
            crate::model::config::STREAM_PRE_OUTPUT_HOLD_MAX_SECS
        )));
    }
    Ok(())
}

fn validate_inference_upstream_max_attempts(attempts: u32) -> Result<(), AdminServiceError> {
    if !(MIN_INFERENCE_UPSTREAM_MAX_ATTEMPTS..=MAX_INFERENCE_UPSTREAM_MAX_ATTEMPTS)
        .contains(&attempts)
    {
        return Err(AdminServiceError::InvalidCredential(format!(
            "inferenceUpstreamMaxAttempts 必须在 {} 到 {} 之间",
            MIN_INFERENCE_UPSTREAM_MAX_ATTEMPTS, MAX_INFERENCE_UPSTREAM_MAX_ATTEMPTS
        )));
    }
    Ok(())
}

fn validate_runtime_cooldown_settings(
    transient_cooldown_secs: u64,
    max_cooldown_secs: u64,
    typed_cooldown_secs: &[u64],
) -> Result<(), AdminServiceError> {
    if max_cooldown_secs == 0 {
        return Err(AdminServiceError::InvalidCredential(
            "credentialMaxCooldownSecs 必须大于 0".to_string(),
        ));
    }
    if transient_cooldown_secs == 0 {
        return Err(AdminServiceError::InvalidCredential(
            "credentialTransientCooldownSecs 必须大于 0".to_string(),
        ));
    }
    if typed_cooldown_secs.iter().any(|value| *value == 0) {
        return Err(AdminServiceError::InvalidCredential(
            "各错误类型基础冷却秒数必须大于 0".to_string(),
        ));
    }
    Ok(())
}

/// 归一化协议版本：只接受 `legacy` / `responses`，空值沿用当前值。
fn normalize_protocol_version(
    requested: Option<&str>,
    current: &str,
    family: &str,
) -> Result<String, AdminServiceError> {
    let Some(value) = requested.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(current.to_string());
    };
    let normalized = value.to_ascii_lowercase();
    match normalized.as_str() {
        "legacy" | "responses" => Ok(normalized),
        _ => Err(AdminServiceError::InvalidCredential(format!(
            "{family}ProtocolVersion 只支持 legacy 或 responses，收到: {value}"
        ))),
    }
}

/// 校验狂暴模式的两个数值参数。
///
/// 轮数上限 10：总尝试量是 账号数 × region数 × 轮数，放开轮数会让单个下游请求
/// 打出成百上千次上游调用。轮次间隔上限 60s：跨轮 sleep 期间并发 lease 仍被占用。
fn validate_berserk_settings(
    max_rounds: u32,
    round_delay_ms: u64,
) -> Result<(), AdminServiceError> {
    if !(1..=MAX_LOCAL_BERSERK_ROUNDS).contains(&max_rounds) {
        return Err(AdminServiceError::InvalidCredential(format!(
            "localBerserkMaxRounds 必须在 1 到 {MAX_LOCAL_BERSERK_ROUNDS} 之间"
        )));
    }
    if round_delay_ms > MAX_LOCAL_BERSERK_ROUND_DELAY_MS {
        return Err(AdminServiceError::InvalidCredential(format!(
            "localBerserkRoundDelayMs 不能大于 {MAX_LOCAL_BERSERK_ROUND_DELAY_MS}"
        )));
    }
    Ok(())
}

fn normalize_admin_request_admission(
    config: crate::model::config::RequestAdmissionConfig,
) -> Result<crate::model::config::RequestAdmissionConfig, AdminServiceError> {
    config
        .validate()
        .map_err(AdminServiceError::InvalidCredential)?;
    Ok(config.normalized())
}

fn validate_request_api_key_policies(
    keys: &[String],
    policies: &[RequestApiKeyPolicy],
) -> Result<(), String> {
    let mut seen = HashSet::new();
    if policies.len() > 10_000 {
        return Err("requestApiKeyPolicies 不能超过 10000 个".to_string());
    }
    for policy in policies {
        let key = policy.api_key.trim();
        if key.len() < 8 {
            return Err("managed request API Key 至少需要 8 个字符".to_string());
        }
        if !seen.insert(key.to_string()) {
            return Err("requestApiKeyPolicies 不能包含重复 Key".to_string());
        }
        if let Some(admission) = policy.request_admission {
            admission.validate()?;
        }
        validate_key_limits(&policy.usage_limits)?;
        if !keys.iter().any(|configured| configured == key) {
            return Err("managed request API Key 必须同时存在于 apiKey/apiKeys 列表".to_string());
        }
    }
    if !keys.iter().any(|key| {
        policies
            .iter()
            .find(|policy| policy.api_key.trim() == key)
            .map(|policy| policy.enabled)
            .unwrap_or(true)
    }) {
        return Err("至少需要保留一个启用的请求 API Key".to_string());
    }
    Ok(())
}

fn validate_external_pools_config(config: &ExternalPoolsConfig) -> Result<(), String> {
    if config.external_pool_global_max_concurrent_requests > 100_000 {
        return Err("externalPoolGlobalMaxConcurrentRequests 不能大于 100000".to_string());
    }
    if config.external_pool_max_queued_requests > 100_000 {
        return Err("externalPoolMaxQueuedRequests 不能大于 100000".to_string());
    }
    if config.external_pool_dispatch_max_wait_secs > 86_400 {
        return Err("externalPoolDispatchMaxWaitSecs 不能大于 86400".to_string());
    }
    if config.external_pool_retry_max_attempts > 10_000 {
        return Err("externalPoolRetryMaxAttempts 不能大于 10000".to_string());
    }
    if config
        .external_pool_retry_status_codes
        .iter()
        .any(|code| !(100..=599).contains(code))
    {
        return Err("externalPoolRetryStatusCodes 只能包含 100 到 599 的 HTTP 状态码".to_string());
    }
    if config.external_pool_retry_status_codes.len() > 100 {
        return Err("externalPoolRetryStatusCodes 不能超过 100 个".to_string());
    }
    if !(MIN_LOCAL_RETRY_HANDOFF_AFTER_FAILURES..=MAX_LOCAL_RETRY_HANDOFF_AFTER_FAILURES)
        .contains(&config.local_retry_handoff_after_failures)
    {
        return Err(format!(
            "localRetryHandoffAfterFailures 必须在 {} 到 {} 之间",
            MIN_LOCAL_RETRY_HANDOFF_AFTER_FAILURES, MAX_LOCAL_RETRY_HANDOFF_AFTER_FAILURES
        ));
    }
    if config.external_pool_same_pool_retry_count > 10 {
        return Err("externalPoolSamePoolRetryCount 不能大于 10".to_string());
    }
    if config.external_pool_same_pool_retry_delay_ms > 60_000 {
        return Err("externalPoolSamePoolRetryDelayMs 不能大于 60000".to_string());
    }
    if config
        .external_pool_same_pool_retry_status_codes
        .iter()
        .any(|code| !(100..=599).contains(code))
    {
        return Err(
            "externalPoolSamePoolRetryStatusCodes 只能包含 100 到 599 的 HTTP 状态码".to_string(),
        );
    }
    if config.external_pool_same_pool_retry_status_codes.len() > 100 {
        return Err("externalPoolSamePoolRetryStatusCodes 不能超过 100 个".to_string());
    }
    if config.external_pool_transient_failure_priority_penalty > 10_000 {
        return Err("externalPoolTransientFailurePriorityPenalty 不能大于 10000".to_string());
    }
    if config.external_pool_transient_failure_cooldown_threshold > 1_000 {
        return Err("externalPoolTransientFailureCooldownThreshold 不能大于 1000".to_string());
    }
    if config.external_pool_local_rescue_max_wait_secs > 300 {
        return Err("externalPoolLocalRescueMaxWaitSecs 不能大于 300".to_string());
    }
    if !(0.01..=1.0).contains(&config.external_pool_quality_ewma_alpha) {
        return Err("externalPoolQualityEwmaAlpha 必须在 0.01 到 1 之间".to_string());
    }
    for (label, weight) in [
        (
            "externalPoolQualityPriorityWeight",
            config.external_pool_quality_priority_weight,
        ),
        (
            "externalPoolQualityLoadWeight",
            config.external_pool_quality_load_weight,
        ),
        (
            "externalPoolQualityErrorWeight",
            config.external_pool_quality_error_weight,
        ),
        (
            "externalPoolQualityLatencyWeight",
            config.external_pool_quality_latency_weight,
        ),
        (
            "externalPoolQualityProbationWeight",
            config.external_pool_quality_probation_weight,
        ),
    ] {
        if !weight.is_finite() || weight < 0.0 {
            return Err(format!("{label} 必须是大于等于 0 的有限数"));
        }
        if weight > 1_000_000.0 {
            return Err(format!("{label} 不能大于 1000000"));
        }
    }
    if config.external_pool_quality_top_k > 100 {
        return Err("externalPoolQualityTopK 不能大于 100".to_string());
    }
    if config.external_pool_quality_min_samples > 10_000 {
        return Err("externalPoolQualityMinSamples 不能大于 10000".to_string());
    }
    if config.external_pool_quality_sample_ttl_secs > 86_400 {
        return Err("externalPoolQualitySampleTtlSecs 不能大于 86400".to_string());
    }
    if config.external_pool_degrade_window_secs > 86_400 {
        return Err("externalPoolDegradeWindowSecs 不能大于 86400".to_string());
    }
    if !(0.0..=1.0).contains(&config.external_pool_degrade_error_rate_threshold) {
        return Err("externalPoolDegradeErrorRateThreshold 必须在 0 到 1 之间".to_string());
    }
    if config.external_pool_degrade_probation_secs > 86_400 {
        return Err("externalPoolDegradeProbationSecs 不能大于 86400".to_string());
    }
    if config.external_pool_max_probation_secs > 86_400 {
        return Err("externalPoolMaxProbationSecs 不能大于 86400".to_string());
    }
    // 避让上限必须不小于单次避让时长，否则指数退避的上限语义自相矛盾。
    if config.external_pool_max_probation_secs < config.external_pool_degrade_probation_secs {
        return Err(
            "externalPoolMaxProbationSecs 不能小于 externalPoolDegradeProbationSecs".to_string(),
        );
    }
    if config.external_pool_probe_share_percent > 100 {
        return Err("externalPoolProbeSharePercent 不能大于 100".to_string());
    }
    if config.external_pool_recovery_ramp_secs > 86_400 {
        return Err("externalPoolRecoveryRampSecs 不能大于 86400".to_string());
    }
    if config.direct_external_model_rules.len() > 200 {
        return Err("directExternalModelRules 不能超过 200 条".to_string());
    }
    if config.direct_external_path_rules.len() > 200 {
        return Err("directExternalPathRules 不能超过 200 条".to_string());
    }
    if config.external_pool_route_rules.len() > 200 {
        return Err("externalPoolRouteRules 不能超过 200 条".to_string());
    }
    if config.local_pool_route_rules.len() > 200 {
        return Err("localPoolRouteRules 不能超过 200 条".to_string());
    }
    if config
        .direct_external_model_rules
        .iter()
        .chain(config.direct_external_path_rules.iter())
        .chain(config.external_pool_route_rules.iter())
        .chain(config.local_pool_route_rules.iter())
        .any(|rule| rule.len() > 256)
    {
        return Err("路由规则单条长度不能超过 256".to_string());
    }
    if config.local_pool_circuit_window_secs == 0
        || config.local_pool_circuit_window_secs > 24 * 60 * 60
    {
        return Err("localPoolCircuitWindowSecs 必须在 1 到 86400 之间".to_string());
    }
    if config.local_pool_circuit_open_after_failures == 0
        || config.local_pool_circuit_open_after_failures > 10_000
    {
        return Err("localPoolCircuitOpenAfterFailures 必须在 1 到 10000 之间".to_string());
    }
    if config.local_pool_circuit_require_distinct_credentials > 10_000 {
        return Err("localPoolCircuitRequireDistinctCredentials 不能大于 10000".to_string());
    }
    if config.local_pool_circuit_open_secs == 0
        || config.local_pool_circuit_open_secs > 24 * 60 * 60
    {
        return Err("localPoolCircuitOpenSecs 必须在 1 到 86400 之间".to_string());
    }
    if config.local_pool_circuit_min_ratio_percent > 100 {
        return Err("localPoolCircuitMinRatioPercent 必须在 0 到 100 之间".to_string());
    }
    if config.local_pool_circuit_half_open_probes == 0
        || config.local_pool_circuit_half_open_probes > 1_000
    {
        return Err("localPoolCircuitHalfOpenProbes 必须在 1 到 1000 之间".to_string());
    }
    if config.external_pool_auto_disable_failure_threshold == 0
        || config.external_pool_auto_disable_failure_threshold > 10_000
    {
        return Err("externalPoolAutoDisableFailureThreshold 必须在 1 到 10000 之间".to_string());
    }
    if config.external_pool_auto_disable_window_secs == 0
        || config.external_pool_auto_disable_window_secs > 24 * 60 * 60
    {
        return Err("externalPoolAutoDisableWindowSecs 必须在 1 到 86400 之间".to_string());
    }
    if config.external_pool_auto_disable_duration_secs > 365 * 24 * 60 * 60 {
        return Err("externalPoolAutoDisableDurationSecs 不能超过 365 天".to_string());
    }
    if config.external_pool_rate_limit_cooldown_secs == 0
        || config.external_pool_server_error_cooldown_secs == 0
        || config.external_pool_network_error_cooldown_secs == 0
        || config.external_pool_protocol_error_cooldown_secs == 0
        || config.external_pool_model_unavailable_cooldown_secs == 0
    {
        return Err("外部池错误冷却秒数必须大于 0".to_string());
    }
    if config.external_pool_request_timeout_secs > 86_400 {
        return Err("externalPoolRequestTimeoutSecs 不能大于 86400".to_string());
    }
    if config.external_pool_stream_request_timeout_secs > 86_400 {
        return Err("externalPoolStreamRequestTimeoutSecs 不能大于 86400".to_string());
    }
    if config.external_pool_stream_idle_timeout_secs > 86_400 {
        return Err("externalPoolStreamIdleTimeoutSecs 不能大于 86400".to_string());
    }
    if config.external_pool_stream_first_output_timeout_secs > 86_400 {
        return Err("externalPoolStreamFirstOutputTimeoutSecs 不能大于 86400".to_string());
    }
    if config.external_pool_usage_projection_uplift_percent > 200 {
        return Err("externalPoolUsageProjectionUpliftPercent 不能大于 200".to_string());
    }
    if config.external_pool_usage_projection_cost_floor_margin_percent > 200 {
        return Err("externalPoolUsageProjectionCostFloorMarginPercent 不能大于 200".to_string());
    }
    if config.external_pool_usage_projection_output_uplift_min_tokens < 0 {
        return Err("externalPoolUsageProjectionOutputUpliftMinTokens 不能小于 0".to_string());
    }
    if config.external_pool_usage_projection_output_uplift_percent > 200 {
        return Err("externalPoolUsageProjectionOutputUpliftPercent 不能大于 200".to_string());
    }
    if config.external_pool_usage_debug_dir.chars().count() > 512 {
        return Err("externalPoolUsageDebugDir 不能超过 512 个字符".to_string());
    }
    if config.external_pool_usage_debug_max_body_bytes > 1024 * 1024 {
        return Err("externalPoolUsageDebugMaxBodyBytes 不能大于 1048576".to_string());
    }
    if config.external_pool_usage_debug_max_files > 100_000 {
        return Err("externalPoolUsageDebugMaxFiles 不能大于 100000".to_string());
    }
    if config.external_pool_wire_debug_dir.chars().count() > 512 {
        return Err("externalPoolWireDebugDir 不能超过 512 个字符".to_string());
    }
    if config.external_pool_wire_debug_max_body_bytes > 1024 * 1024 {
        return Err("externalPoolWireDebugMaxBodyBytes 不能大于 1048576".to_string());
    }
    if config.external_pool_wire_debug_max_files > 100_000 {
        return Err("externalPoolWireDebugMaxFiles 不能大于 100000".to_string());
    }
    Ok(())
}

fn proxy_resource_response(row: ProxyResourceRow) -> ProxyResourceResponse {
    let has_password = row
        .proxy_password
        .as_deref()
        .map(|value| !value.is_empty())
        .unwrap_or(false);
    ProxyResourceResponse {
        id: row.id,
        name: row.name,
        proxy_url: row.proxy_url,
        proxy_username: row.proxy_username,
        proxy_password: row.proxy_password,
        has_password,
        enabled: row.enabled,
        notes: row.notes,
        created_at: row.created_at,
        updated_at: row.updated_at,
        credential_count: row.credential_count,
        last_test_at: row.last_test_at,
        last_test_success: row.last_test_success,
        last_test_status: row.last_test_status,
        last_test_duration_ms: row.last_test_duration_ms,
        last_test_message: row.last_test_message,
        last_test_url: row.last_test_url,
    }
}

fn apply_batch_import_defaults(
    mut credential: AddCredentialRequest,
    defaults: &BatchCredentialImportDefaults,
    round_robin_proxy_resource_id: Option<u64>,
) -> AddCredentialRequest {
    if credential.disabled.is_none() {
        credential.disabled = defaults.disabled;
    }
    if credential.priority == 0 {
        if let Some(priority) = defaults.priority {
            credential.priority = priority;
        }
    }
    if credential.fast == 0 {
        if let Some(fast) = defaults.fast {
            credential.fast = fast;
        }
    }
    if credential.max_concurrent_requests.is_none() {
        if let Some(max_concurrent_requests) = defaults.max_concurrent_requests {
            credential.max_concurrent_requests = max_concurrent_requests;
        }
    }
    if credential.rpm.is_none() {
        if let Some(rpm) = defaults.rpm {
            credential.rpm = rpm;
        }
    }
    if credential.rate_limit_auto_disable_enabled.is_none() {
        if let Some(enabled) = defaults.rate_limit_auto_disable_enabled {
            credential.rate_limit_auto_disable_enabled = Some(enabled);
        }
    }
    if credential.enable_overage_after_import.is_none() {
        credential.enable_overage_after_import = defaults.enable_overage_after_import;
    }
    if credential.provider.as_deref().is_none_or(str::is_empty) {
        credential.provider = defaults.provider.clone();
    }
    if credential.auth_region.as_deref().is_none_or(str::is_empty) {
        credential.auth_region = defaults.auth_region.clone();
    }
    if credential.api_region.as_deref().is_none_or(str::is_empty) {
        credential.api_region = defaults.api_region.clone();
    }
    let has_explicit_direct_proxy = credential_has_direct_proxy(&credential);
    if credential.proxy_resource_id.is_none() && !has_explicit_direct_proxy {
        if let Some(proxy_resource_id) = round_robin_proxy_resource_id {
            credential.proxy_resource_id = Some(proxy_resource_id);
        } else if let Some(proxy_resource_id) = defaults.proxy_resource_id {
            credential.proxy_resource_id = proxy_resource_id;
        }
    }
    if credential.proxy_resource_id.is_none() {
        if credential.proxy_url.as_deref().is_none_or(str::is_empty) {
            credential.proxy_url = defaults.proxy_url.clone();
        }
        if credential
            .proxy_username
            .as_deref()
            .is_none_or(str::is_empty)
        {
            credential.proxy_username = defaults.proxy_username.clone();
        }
        if credential
            .proxy_password
            .as_deref()
            .is_none_or(str::is_empty)
        {
            credential.proxy_password = defaults.proxy_password.clone();
        }
    }
    if credential.endpoint.as_deref().is_none_or(str::is_empty) {
        credential.endpoint = defaults.endpoint.clone();
    }
    if credential.warmup_remaining.is_none() {
        credential.warmup_remaining = defaults.warmup_remaining;
    }
    if credential.supported_models.is_empty() {
        if let Some(supported_models) = &defaults.supported_models {
            credential.supported_models = supported_models.clone();
            credential.model_filter_mode = defaults.model_filter_mode.unwrap_or_default();
        }
    }
    if credential.forced_target_model.is_none() {
        credential.forced_target_model = defaults.forced_target_model.clone();
    }
    if credential.tags.is_empty() {
        credential.tags = defaults.tags.clone();
    }
    if credential.vm_enabled.is_none() {
        credential.vm_enabled = defaults.vm_enabled;
    }
    credential
}

fn credential_has_direct_proxy(credential: &AddCredentialRequest) -> bool {
    credential
        .proxy_url
        .as_deref()
        .is_some_and(|value| !value.trim().is_empty())
        || credential
            .proxy_username
            .as_deref()
            .is_some_and(|value| !value.trim().is_empty())
        || credential
            .proxy_password
            .as_deref()
            .is_some_and(|value| !value.trim().is_empty())
}

fn normalized_batch_proxy_resource_ids(ids: &[u64]) -> Vec<u64> {
    let mut seen = HashSet::new();
    ids.iter().copied().filter(|id| seen.insert(*id)).collect()
}

/// Which proxy resource each account gets when a batch rotates over `rotation`: the n-th account
/// in `ids` takes `rotation[n % len]`. Empty when there is nothing to rotate over.
fn batch_proxy_assignments(ids: &[u64], rotation: &[u64]) -> HashMap<u64, u64> {
    if rotation.is_empty() {
        return HashMap::new();
    }
    ids.iter()
        .enumerate()
        .map(|(index, id)| (*id, rotation[index % rotation.len()]))
        .collect()
}

fn resolve_add_credential_auth_method(req: &AddCredentialRequest) -> String {
    KiroCredentials {
        auth_method: Some(req.auth_method.clone()),
        provider: req.provider.clone(),
        kiro_api_key: req.kiro_api_key.clone(),
        client_id: req.client_id.clone(),
        client_secret: req.client_secret.clone(),
        token_endpoint: req.token_endpoint.clone(),
        issuer_url: req.issuer_url.clone(),
        scopes: req.scopes.clone(),
        ..Default::default()
    }
    .effective_auth_kind()
    .map(|kind| kind.as_str())
    .unwrap_or("social")
    .to_string()
}

fn single_add_auto_discover_supported_models(req: &AddCredentialRequest) -> bool {
    req.auto_discover_supported_models
        .unwrap_or_else(|| resolve_add_credential_auth_method(req) == "api_key")
}

fn should_discover_import_models(credential: &KiroCredentials, enabled: bool) -> bool {
    enabled
        && credential.model_filter_mode == crate::model::model_support::ModelFilterMode::Allowlist
        && credential.supported_models.is_empty()
}

fn is_duplicate_credential_error(err: &AdminServiceError) -> bool {
    let message = err.to_string();
    message.contains("凭据已存在")
        || message.contains("kiroApiKey 重复")
        || message.contains("refreshToken 重复")
}

fn extract_external_pool_test_response_text(body: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(body).ok()?;
    value
        .get("content")
        .and_then(|content| content.as_array())
        .and_then(|items| {
            items.iter().find_map(|item| {
                item.get("text")
                    .and_then(|text| text.as_str())
                    .map(|text| text.trim().to_string())
                    .filter(|text| !text.is_empty())
            })
        })
        .or_else(|| {
            value
                .get("choices")
                .and_then(|choices| choices.as_array())
                .and_then(|choices| choices.first())
                .and_then(|choice| choice.get("message"))
                .and_then(|message| message.get("content"))
                .and_then(|content| content.as_str())
                .map(|text| text.trim().to_string())
                .filter(|text| !text.is_empty())
        })
}

fn account_info_from_row(row: &CredentialAccountInfoRow) -> CredentialAccountInfo {
    account_info_from_row_with_metering(row, None)
}

/// `metered_since_check` 是快照之后本地记录的计量积分，用来估算两次上游查询之间的剩余额度。
fn account_info_from_row_with_metering(
    row: &CredentialAccountInfoRow,
    metered_since_check: Option<f64>,
) -> CredentialAccountInfo {
    let credit = credit_snapshot_from_persisted_fields(
        row.subscription_title.as_deref(),
        row.current_usage,
        row.usage_limit,
        row.credit_limit,
        row.credit_remaining,
        row.credit_base,
        row.credit_bonus,
    );
    CredentialAccountInfo {
        subscription_title: row.subscription_title.clone(),
        current_usage: row.current_usage,
        usage_limit: row.usage_limit,
        remaining: row.remaining,
        usage_percentage: row.usage_percentage,
        credit_limit: credit.limit,
        credit_remaining: credit.remaining,
        credit_base: credit.base,
        credit_bonus: credit.bonus,
        overage_status: row.overage_status.clone(),
        overage_capability: row.overage_capability.clone(),
        overage_cap: row.overage_cap,
        overage_rate: row.overage_rate,
        current_overages: row.current_overages,
        next_reset_at: row.next_reset_at,
        checked_at: row.checked_at.clone(),
        metered_since_check,
        estimated_remaining: metered_since_check
            .map(|used| (credit.remaining - used.max(0.0)).max(0.0)),
    }
}

/// 校验并规范化账号路由规则，限制与外部池路由规则一致。
fn validated_credential_route_policy(
    req: SetCredentialRoutePolicyRequest,
) -> Result<(crate::model::config::ExternalPoolRouteMode, Vec<String>), AdminServiceError> {
    if req.route_rules.len() > 200 {
        return Err(AdminServiceError::InvalidCredential(
            "routeRules 不能超过 200 条".to_string(),
        ));
    }
    if req.route_rules.iter().any(|rule| rule.len() > 256) {
        return Err(AdminServiceError::InvalidCredential(
            "路由规则单条长度不能超过 256".to_string(),
        ));
    }
    let route_rules = crate::model::config::normalize_route_rules(&req.route_rules);
    if req.route_mode == crate::model::config::ExternalPoolRouteMode::AllowList
        && route_rules.is_empty()
    {
        return Err(AdminServiceError::InvalidCredential(
            "allow_list 模式至少需要一条路由规则，否则该账号不会承接任何请求".to_string(),
        ));
    }
    Ok((req.route_mode, route_rules))
}

fn credential_status_item_from_snapshot(
    entry: CredentialEntrySnapshot,
    default_endpoint: &str,
    current_id: u64,
) -> CredentialStatusItem {
    CredentialStatusItem {
        id: entry.id,
        created_at: entry.created_at,
        updated_at: entry.updated_at,
        priority: entry.priority,
        fast: entry.fast,
        route_mode: entry.route_mode,
        route_rules: entry.route_rules,
        disabled: entry.disabled,
        failure_count: entry.failure_count,
        is_current: entry.id == current_id,
        expires_at: entry.expires_at,
        auth_method: entry.auth_method,
        provider: entry.provider,
        region: entry.region,
        auth_region: entry.auth_region,
        api_region: entry.api_region,
        effective_auth_region: entry.effective_auth_region,
        effective_api_region: entry.effective_api_region,
        has_profile_arn: entry.has_profile_arn,
        identity: entry.identity,
        refresh_token_hash: entry.refresh_token_hash,
        api_key_hash: entry.api_key_hash,
        masked_api_key: entry.masked_api_key,
        email: entry.email,
        subscription_title: entry.subscription_title,
        tags: entry.tags,
        vm_enabled: entry.vm_enabled,
        account_info: None,
        success_count: entry.success_count,
        last_used_at: entry.last_used_at,
        supported_models: entry.supported_models,
        model_filter_mode: entry.model_filter_mode,
        forced_target_model: entry.forced_target_model,
        has_proxy: entry.has_proxy,
        proxy_url: entry.proxy_url,
        proxy_username: entry.proxy_username,
        proxy_password: entry.proxy_password,
        proxy_resource_id: entry.proxy_resource_id,
        proxy_resource_name: entry.proxy_resource_name,
        effective_proxy_url: entry.effective_proxy_url,
        effective_proxy_source: entry.effective_proxy_source,
        refresh_failure_count: entry.refresh_failure_count,
        disabled_reason: entry.disabled_reason,
        endpoint: entry
            .endpoint
            .unwrap_or_else(|| default_endpoint.to_string()),
        cooled_down: entry.cooled_down,
        cooldown_remaining_secs: entry.cooldown_remaining_secs,
        cooldown_reason: entry.cooldown_reason,
        rate_limited: entry.rate_limited,
        rate_limit_remaining_secs: entry.rate_limit_remaining_secs,
        in_flight_requests: entry.in_flight_requests,
        oldest_in_flight_age_secs: entry.oldest_in_flight_age_secs,
        newest_in_flight_idle_secs: entry.newest_in_flight_idle_secs,
        max_concurrent_requests: entry.max_concurrent_requests,
        max_concurrent_requests_override: entry.max_concurrent_requests_override,
        rpm: entry.rpm,
        rpm_override: entry.rpm_override,
        rate_limit_auto_disable_enabled: entry.rate_limit_auto_disable_enabled,
        in_flight_lease_max_secs: entry.in_flight_lease_max_secs,
        warmup_remaining: entry.warmup_remaining,
        transient_failure_streak: entry.transient_failure_streak,
        recent_error_rate: entry.recent_error_rate,
        latency_ewma_ms: entry.latency_ewma_ms,
        last_error_kind: entry.last_error_kind,
        last_error_reason: entry.last_error_reason,
        last_error_at_ms: entry.last_error_at_ms,
        in_probation: entry.in_probation,
        probation_remaining_secs: entry.probation_remaining_secs,
        scheduler_selection_count: entry.scheduler_selection_count,
        recent_scheduler_selection_count_10s: entry.recent_scheduler_selection_count_10s,
        recent_scheduler_selection_count_60s: entry.recent_scheduler_selection_count_60s,
        recent_scheduler_selection_count_5m: entry.recent_scheduler_selection_count_5m,
        scheduler_selection_pressure: entry.scheduler_selection_pressure,
        scheduler_score: entry.scheduler_score,
        estimated_cost_usd: 0.0,
        kiro_metering_usage: 0.0,
        priced_requests: 0,
        unpriced_requests: 0,
    }
}

fn credential_list_item_from_base(
    credential: CredentialBaseSnapshot,
    default_endpoint: &str,
) -> CredentialListItem {
    CredentialListItem {
        id: credential.id,
        created_at: credential.created_at,
        updated_at: credential.updated_at,
        priority: credential.priority,
        fast: credential.fast,
        route_mode: credential.route_mode,
        route_rules: credential.route_rules,
        disabled: credential.disabled,
        disabled_reason: credential.disabled_reason,
        auth_method: credential.auth_method,
        provider: credential.provider,
        region: credential.region,
        auth_region: credential.auth_region,
        api_region: credential.api_region,
        effective_auth_region: credential.effective_auth_region,
        effective_api_region: credential.effective_api_region,
        has_profile_arn: credential.has_profile_arn,
        identity: credential.identity,
        refresh_token_hash: credential.refresh_token_hash,
        api_key_hash: credential.api_key_hash,
        masked_api_key: credential.masked_api_key,
        email: credential.email,
        subscription_title: credential.subscription_title,
        tags: credential.tags,
        vm_enabled: credential.vm_enabled,
        supported_models: credential.supported_models,
        model_filter_mode: credential.model_filter_mode,
        forced_target_model: credential.forced_target_model,
        has_proxy: credential.has_proxy,
        proxy_url: credential.proxy_url,
        proxy_username: credential.proxy_username,
        proxy_password: credential.proxy_password,
        proxy_resource_id: credential.proxy_resource_id,
        proxy_resource_name: credential.proxy_resource_name,
        effective_proxy_url: credential.effective_proxy_url,
        effective_proxy_source: credential.effective_proxy_source,
        endpoint: credential
            .endpoint
            .unwrap_or_else(|| default_endpoint.to_string()),
        max_concurrent_requests: credential.max_concurrent_requests,
        max_concurrent_requests_override: credential.max_concurrent_requests_override,
        rpm: credential.rpm,
        rpm_override: credential.rpm_override,
        rate_limit_auto_disable_enabled: credential.rate_limit_auto_disable_enabled,
        warmup_remaining: credential.warmup_remaining,
    }
}

fn credential_runtime_item_from_snapshot(
    credential: CredentialEntrySnapshot,
    current_id: u64,
) -> CredentialRuntimeItem {
    CredentialRuntimeItem {
        id: credential.id,
        is_current: credential.id == current_id,
        failure_count: credential.failure_count,
        refresh_failure_count: credential.refresh_failure_count,
        success_count: credential.success_count,
        last_used_at: credential.last_used_at,
        expires_at: credential.expires_at,
        cooled_down: credential.cooled_down,
        cooldown_remaining_secs: credential.cooldown_remaining_secs,
        cooldown_reason: credential.cooldown_reason,
        cooldowns: credential
            .cooldowns
            .into_iter()
            .map(|cooldown| CredentialCooldown {
                model: cooldown.model,
                global: cooldown.global,
                remaining_secs: cooldown.remaining_secs,
                reason: cooldown.reason,
            })
            .collect(),
        rate_limited: credential.rate_limited,
        rate_limit_remaining_secs: credential.rate_limit_remaining_secs,
        in_flight_requests: credential.in_flight_requests,
        oldest_in_flight_age_secs: credential.oldest_in_flight_age_secs,
        newest_in_flight_idle_secs: credential.newest_in_flight_idle_secs,
        max_concurrent_requests: credential.max_concurrent_requests,
        rpm: credential.rpm,
        in_flight_lease_max_secs: credential.in_flight_lease_max_secs,
        transient_failure_streak: credential.transient_failure_streak,
        recent_error_rate: credential.recent_error_rate,
        latency_ewma_ms: credential.latency_ewma_ms,
        last_error_kind: credential.last_error_kind,
        last_error_reason: credential.last_error_reason,
        last_error_at_ms: credential.last_error_at_ms,
        in_probation: credential.in_probation,
        probation_remaining_secs: credential.probation_remaining_secs,
        scheduler_selection_count: credential.scheduler_selection_count,
        recent_scheduler_selection_count_10s: credential.recent_scheduler_selection_count_10s,
        recent_scheduler_selection_count_60s: credential.recent_scheduler_selection_count_60s,
        recent_scheduler_selection_count_5m: credential.recent_scheduler_selection_count_5m,
        scheduler_selection_pressure: credential.scheduler_selection_pressure,
        scheduler_score: credential.scheduler_score,
        supported_models: credential.supported_models,
        model_filter_mode: credential.model_filter_mode,
        forced_target_model: credential.forced_target_model,
    }
}

fn credential_account_info_item_from_row(
    id: u64,
    row: &CredentialAccountInfoRow,
    metered_since_check: Option<f64>,
) -> CredentialAccountInfoItem {
    let info = account_info_from_row_with_metering(row, metered_since_check);
    CredentialAccountInfoItem {
        id,
        subscription_title: info.subscription_title,
        current_usage: info.current_usage,
        usage_limit: info.usage_limit,
        remaining: info.remaining,
        usage_percentage: info.usage_percentage,
        credit_limit: info.credit_limit,
        credit_remaining: info.credit_remaining,
        credit_base: info.credit_base,
        credit_bonus: info.credit_bonus,
        overage_status: info.overage_status,
        overage_capability: info.overage_capability,
        overage_cap: info.overage_cap,
        overage_rate: info.overage_rate,
        current_overages: info.current_overages,
        next_reset_at: info.next_reset_at,
        checked_at: info.checked_at,
        metered_since_check: info.metered_since_check,
        estimated_remaining: info.estimated_remaining,
    }
}

fn balance_response_from_usage(id: u64, usage: UsageLimitsResponse) -> BalanceResponse {
    let current_usage = usage.current_usage();
    let usage_limit = usage.usage_limit();
    let remaining = (usage_limit - current_usage).max(0.0);
    let usage_percentage = if usage_limit > 0.0 {
        (current_usage / usage_limit * 100.0).min(100.0)
    } else {
        0.0
    };
    let credit = credit_snapshot_for_subscription(
        usage.subscription_title(),
        current_usage,
        usage_limit,
        usage.active_bonus_limit(),
    );
    BalanceResponse {
        id,
        checked_at: Utc::now().to_rfc3339(),
        subscription_title: usage.subscription_title().map(|s| s.to_string()),
        current_usage,
        usage_limit,
        remaining,
        usage_percentage,
        credit_limit: credit.limit,
        credit_remaining: credit.remaining,
        credit_base: credit.base,
        credit_bonus: credit.bonus,
        overage_status: usage.overage_status(),
        overage_capability: usage.overage_capability().map(str::to_string),
        overage_cap: usage.overage_cap(),
        overage_rate: usage.overage_rate(),
        current_overages: usage.current_overages(),
        next_reset_at: usage.next_date_reset,
    }
}

fn normalize_balance_credit_snapshot(balance: &BalanceResponse) -> BalanceResponse {
    let credit = credit_snapshot_from_persisted_fields(
        balance.subscription_title.as_deref(),
        balance.current_usage,
        balance.usage_limit,
        balance.credit_limit,
        balance.credit_remaining,
        balance.credit_base,
        balance.credit_bonus,
    );
    BalanceResponse {
        id: balance.id,
        checked_at: balance.checked_at.clone(),
        subscription_title: balance.subscription_title.clone(),
        current_usage: balance.current_usage,
        usage_limit: balance.usage_limit,
        remaining: balance.remaining,
        usage_percentage: balance.usage_percentage,
        credit_limit: credit.limit,
        credit_remaining: credit.remaining,
        credit_base: credit.base,
        credit_bonus: credit.bonus,
        overage_status: balance.overage_status.clone(),
        overage_capability: balance.overage_capability.clone(),
        overage_cap: balance.overage_cap,
        overage_rate: balance.overage_rate,
        current_overages: balance.current_overages,
        next_reset_at: balance.next_reset_at,
    }
}

fn default_sort_order(sort_by: CredentialSortBy) -> CredentialSortOrder {
    match sort_by {
        CredentialSortBy::Priority | CredentialSortBy::SchedulerScore => CredentialSortOrder::Asc,
        _ => CredentialSortOrder::Desc,
    }
}

fn sort_credentials_for_admin_display(credentials: &mut [CredentialStatusItem]) {
    credentials.sort_by(compare_credentials_default);
}

fn sort_credentials_for_admin_display_with_query(
    credentials: &mut [CredentialStatusItem],
    query: &CredentialListQuery,
) {
    let sort_by = CredentialSortBy::parse(query.sort_by.as_deref());
    if sort_by == CredentialSortBy::Default {
        sort_credentials_for_admin_display(credentials);
        return;
    }

    let sort_order = CredentialSortOrder::parse(query.sort_order.as_deref(), sort_by);
    credentials.sort_by(|a, b| {
        compare_credentials_by(a, b, sort_by, sort_order)
            .then_with(|| compare_credentials_default(a, b))
    });
}

fn sort_credential_list_items_for_admin_display_with_query(
    credentials: &mut [CredentialListItem],
    query: &CredentialListQuery,
) {
    let sort_by = CredentialSortBy::parse(query.sort_by.as_deref());
    if sort_by == CredentialSortBy::Default {
        credentials.sort_by(compare_credential_list_default);
        return;
    }

    let sort_order = CredentialSortOrder::parse(query.sort_order.as_deref(), sort_by);
    credentials.sort_by(|a, b| {
        compare_credential_list_by(a, b, sort_by, sort_order)
            .then_with(|| compare_credential_list_default(a, b))
    });
}

fn compare_credential_list_default(
    a: &CredentialListItem,
    b: &CredentialListItem,
) -> std::cmp::Ordering {
    let fast = |item: &CredentialListItem| fast_for_sort(item.fast, item.disabled);
    compare_fast_first(fast(a), fast(b))
        .then_with(|| a.disabled.cmp(&b.disabled))
        .then_with(|| {
            compare_option_ord_desc_some_first(a.created_at.as_ref(), b.created_at.as_ref())
        })
        .then_with(|| b.id.cmp(&a.id))
}

fn compare_credential_list_by(
    a: &CredentialListItem,
    b: &CredentialListItem,
    sort_by: CredentialSortBy,
    sort_order: CredentialSortOrder,
) -> std::cmp::Ordering {
    match sort_by {
        CredentialSortBy::Default => compare_credential_list_default(a, b),
        CredentialSortBy::Id => sort_order.apply(a.id.cmp(&b.id)),
        CredentialSortBy::CreatedAt => {
            compare_option_ord_some_first(a.created_at.as_ref(), b.created_at.as_ref(), sort_order)
        }
        CredentialSortBy::UpdatedAt => {
            compare_option_ord_some_first(a.updated_at.as_ref(), b.updated_at.as_ref(), sort_order)
        }
        CredentialSortBy::Priority => sort_order.apply(a.priority.cmp(&b.priority)),
        _ => compare_credential_list_default(a, b),
    }
}

/// Fast accounts lead the default list, higher Fast values first.
fn compare_fast_first(a: u32, b: u32) -> std::cmp::Ordering {
    b.cmp(&a)
}

/// Only a disabled account loses its Fast place. Cooling, rate limits, used-up quota and recent
/// failures come and go, and moving the card each time they do reorders the page on every
/// refresh.
fn fast_for_sort(fast: u32, disabled: bool) -> u32 {
    if disabled { 0 } else { fast }
}

fn effective_fast(credential: &CredentialStatusItem) -> u32 {
    fast_for_sort(credential.fast, credential.disabled)
}

fn compare_credentials_default(
    a: &CredentialStatusItem,
    b: &CredentialStatusItem,
) -> std::cmp::Ordering {
    compare_fast_first(effective_fast(a), effective_fast(b))
        .then_with(|| a.disabled.cmp(&b.disabled))
        .then_with(|| {
            compare_option_ord_desc_some_first(a.created_at.as_ref(), b.created_at.as_ref())
        })
        .then_with(|| b.id.cmp(&a.id))
}

fn compare_credentials_by(
    a: &CredentialStatusItem,
    b: &CredentialStatusItem,
    sort_by: CredentialSortBy,
    sort_order: CredentialSortOrder,
) -> std::cmp::Ordering {
    match sort_by {
        CredentialSortBy::Default => compare_credentials_default(a, b),
        CredentialSortBy::Id => sort_order.apply(a.id.cmp(&b.id)),
        CredentialSortBy::CreatedAt => {
            compare_option_ord_some_first(a.created_at.as_ref(), b.created_at.as_ref(), sort_order)
        }
        CredentialSortBy::UpdatedAt => {
            compare_option_ord_some_first(a.updated_at.as_ref(), b.updated_at.as_ref(), sort_order)
        }
        CredentialSortBy::Priority => sort_order.apply(a.priority.cmp(&b.priority)),
        CredentialSortBy::LastUsedAt => compare_option_ord_some_first(
            a.last_used_at.as_ref(),
            b.last_used_at.as_ref(),
            sort_order,
        ),
        CredentialSortBy::SuccessCount => sort_order.apply(a.success_count.cmp(&b.success_count)),
        CredentialSortBy::FailureCount => sort_order.apply(a.failure_count.cmp(&b.failure_count)),
        CredentialSortBy::RefreshFailureCount => {
            sort_order.apply(a.refresh_failure_count.cmp(&b.refresh_failure_count))
        }
        CredentialSortBy::EstimatedCost => {
            compare_f64(a.estimated_cost_usd, b.estimated_cost_usd, sort_order)
        }
        CredentialSortBy::UsagePercentage => compare_option_f64_some_first(
            a.account_info.as_ref().map(|info| info.usage_percentage),
            b.account_info.as_ref().map(|info| info.usage_percentage),
            sort_order,
        ),
        CredentialSortBy::RemainingQuota => compare_option_f64_some_first(
            a.account_info.as_ref().map(|info| info.remaining),
            b.account_info.as_ref().map(|info| info.remaining),
            sort_order,
        ),
        CredentialSortBy::InFlightRequests => {
            sort_order.apply(a.in_flight_requests.cmp(&b.in_flight_requests))
        }
        CredentialSortBy::SchedulerScore => {
            compare_f64(a.scheduler_score, b.scheduler_score, sort_order)
        }
    }
}

fn compare_option_ord_desc_some_first<T: Ord>(a: Option<&T>, b: Option<&T>) -> std::cmp::Ordering {
    compare_option_ord_some_first(a, b, CredentialSortOrder::Desc)
}

fn compare_option_ord_some_first<T: Ord>(
    a: Option<&T>,
    b: Option<&T>,
    sort_order: CredentialSortOrder,
) -> std::cmp::Ordering {
    match (a, b) {
        (Some(a), Some(b)) => sort_order.apply(a.cmp(b)),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    }
}

fn compare_option_f64_some_first(
    a: Option<f64>,
    b: Option<f64>,
    sort_order: CredentialSortOrder,
) -> std::cmp::Ordering {
    match (a, b) {
        (Some(a), Some(b)) => compare_f64(a, b, sort_order),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    }
}

fn compare_f64(a: f64, b: f64, sort_order: CredentialSortOrder) -> std::cmp::Ordering {
    sort_order.apply(a.total_cmp(&b))
}

fn credential_matches_query(
    credential: &CredentialStatusItem,
    query: &CredentialListQuery,
) -> bool {
    if query
        .enabled
        .is_some_and(|enabled| enabled == credential.disabled)
    {
        return false;
    }
    if let Some(credential_id) = query.credential_id {
        if credential.id != credential_id {
            return false;
        }
    }

    if query.disabled_reason.as_deref().is_some_and(|expected| {
        credential
            .disabled_reason
            .as_deref()
            .map(|reason| !reason.eq_ignore_ascii_case(expected.trim()))
            .unwrap_or(true)
    }) {
        return false;
    }

    if let Some(account) = query.account.as_deref() {
        let account = account.trim().to_lowercase();
        if !account.is_empty()
            && !credential_text_fields_match(
                &account,
                [
                    credential.email.as_deref(),
                    credential.masked_api_key.as_deref(),
                    credential.refresh_token_hash.as_deref(),
                    credential.api_key_hash.as_deref(),
                ],
            )
        {
            return false;
        }
    }

    if let Some(region) = query.region.as_deref() {
        let region = region.trim().to_lowercase();
        if !region.is_empty()
            && !credential_text_fields_match(
                &region,
                [
                    credential.region.as_deref(),
                    credential.auth_region.as_deref(),
                    credential.api_region.as_deref(),
                    Some(credential.effective_auth_region.as_str()),
                    Some(credential.effective_api_region.as_str()),
                ],
            )
        {
            return false;
        }
    }

    if let Some(model) = query.model.as_deref() {
        if !credential_models_match(
            &credential.supported_models,
            credential.model_filter_mode,
            model,
        ) {
            return false;
        }
    }

    if let Some(endpoint) = query.endpoint.as_deref() {
        let endpoint = endpoint.trim().to_lowercase();
        if !endpoint.is_empty() && !credential.endpoint.to_lowercase().contains(&endpoint) {
            return false;
        }
    }

    if let Some(priority) = query.priority {
        if credential.priority != priority {
            return false;
        }
    }

    if let Some(rpm) = query.rpm {
        if credential.rpm != rpm && credential.rpm_override != Some(rpm) {
            return false;
        }
    }

    if let Some(concurrency) = query.concurrency {
        if credential.max_concurrent_requests != concurrency
            && credential.max_concurrent_requests_override != Some(concurrency)
        {
            return false;
        }
    }

    if let Some(proxy_resource_id) = query.proxy_resource_id {
        if credential.proxy_resource_id != Some(proxy_resource_id) {
            return false;
        }
    }

    if let Some(auth_method) = query.auth_method.as_deref() {
        let expected = auth_method.trim().to_lowercase();
        if !expected.is_empty()
            && expected != "all"
            && credential
                .auth_method
                .as_deref()
                .map(|value| value.to_lowercase())
                .as_deref()
                != Some(expected.as_str())
        {
            return false;
        }
    }

    if query.runtime_status.as_deref().is_some_and(|statuses| {
        !statuses
            .split(',')
            .filter(|s| !s.trim().is_empty())
            .all(|status| credential_matches_runtime_status(credential, status.trim()))
    }) {
        return false;
    }

    if let Some(status) = query.status.as_deref() {
        let status = status.trim().to_lowercase();
        let matched = match status.as_str() {
            "" | "all" => true,
            "enabled" => !credential.disabled,
            "disabled" => credential.disabled,
            "current" => credential.is_current,
            "cooldown" | "cooling" => is_cooling_account(credential),
            "rate_limited" | "rate-limited" => credential.rate_limited,
            "quota_exhausted" | "quota-exhausted" => is_quota_exhausted(credential),
            "account_error" | "account-error" => is_account_error(credential),
            "normal" => is_normal_account(credential),
            "unknown" => credential_health_status(credential) == "unknown",
            "unavailable" => is_unavailable_account(credential),
            "proxy_blocked" | "proxy-blocked" => matches!(
                credential.effective_proxy_source.as_str(),
                "resource_disabled" | "resource_missing"
            ),
            "custom_priority" | "custom-priority" => credential.priority != 0,
            "custom_concurrency" | "custom-concurrency" => {
                credential.max_concurrent_requests_override.is_some()
            }
            "custom_rpm" | "custom-rpm" => credential.rpm_override.is_some(),
            "custom_scheduling" | "custom-scheduling" => {
                credential.priority != 0
                    || credential.max_concurrent_requests_override.is_some()
                    || credential.rpm_override.is_some()
            }
            "error" => {
                credential.failure_count > 0
                    || credential.refresh_failure_count > 0
                    || credential.last_error_kind.is_some()
            }
            "unknown_subscription" | "unknown-subscription" => {
                subscription_key(credential_subscription_title(credential).as_deref()) == "unknown"
            }
            _ => true,
        };
        if !matched {
            return false;
        }
    }

    if let Some(subscription) = query.subscription.as_deref() {
        let expected = subscription_filter_key(subscription);
        if expected.is_some() {
            let title = credential_subscription_title(credential);
            let key = subscription_key(title.as_deref());
            if expected.as_deref() != Some(key.as_str()) {
                return false;
            }
        }
    }

    if let Some(q) = query.q.as_deref() {
        let q = q.trim().to_lowercase();
        if !q.is_empty() && !credential_search_text(credential).contains(&q) {
            return false;
        }
    }

    true
}

fn credential_base_matches_query(
    credential: &CredentialListItem,
    query: &CredentialListQuery,
) -> bool {
    if query
        .enabled
        .is_some_and(|enabled| enabled == credential.disabled)
    {
        return false;
    }
    if let Some(credential_id) = query.credential_id {
        if credential.id != credential_id {
            return false;
        }
    }

    if query.disabled_reason.as_deref().is_some_and(|expected| {
        credential
            .disabled_reason
            .as_deref()
            .map(|reason| !reason.eq_ignore_ascii_case(expected.trim()))
            .unwrap_or(true)
    }) {
        return false;
    }

    if let Some(account) = query.account.as_deref() {
        let account = account.trim().to_lowercase();
        if !account.is_empty()
            && !credential_text_fields_match(
                &account,
                [
                    credential.email.as_deref(),
                    credential.masked_api_key.as_deref(),
                    credential.refresh_token_hash.as_deref(),
                    credential.api_key_hash.as_deref(),
                ],
            )
        {
            return false;
        }
    }

    if let Some(region) = query.region.as_deref() {
        let region = region.trim().to_lowercase();
        if !region.is_empty()
            && !credential_text_fields_match(
                &region,
                [
                    credential.region.as_deref(),
                    credential.auth_region.as_deref(),
                    credential.api_region.as_deref(),
                    Some(credential.effective_auth_region.as_str()),
                    Some(credential.effective_api_region.as_str()),
                ],
            )
        {
            return false;
        }
    }

    if let Some(model) = query.model.as_deref() {
        if !credential_models_match(
            &credential.supported_models,
            credential.model_filter_mode,
            model,
        ) {
            return false;
        }
    }

    if let Some(endpoint) = query.endpoint.as_deref() {
        let endpoint = endpoint.trim().to_lowercase();
        if !endpoint.is_empty() && !credential.endpoint.to_lowercase().contains(&endpoint) {
            return false;
        }
    }

    if let Some(priority) = query.priority {
        if credential.priority != priority {
            return false;
        }
    }

    if let Some(rpm) = query.rpm {
        if credential.rpm != rpm && credential.rpm_override != Some(rpm) {
            return false;
        }
    }

    if let Some(concurrency) = query.concurrency {
        if credential.max_concurrent_requests != concurrency
            && credential.max_concurrent_requests_override != Some(concurrency)
        {
            return false;
        }
    }

    if let Some(proxy_resource_id) = query.proxy_resource_id {
        if credential.proxy_resource_id != Some(proxy_resource_id) {
            return false;
        }
    }

    if let Some(auth_method) = query.auth_method.as_deref() {
        let expected = auth_method.trim().to_lowercase();
        if !expected.is_empty()
            && expected != "all"
            && credential
                .auth_method
                .as_deref()
                .map(|value| value.to_lowercase())
                .as_deref()
                != Some(expected.as_str())
        {
            return false;
        }
    }

    if let Some(status) = query.status.as_deref() {
        let status = status.trim().to_lowercase();
        let matched = match status.as_str() {
            "" | "all" => true,
            "enabled" => !credential.disabled,
            "disabled" => credential.disabled,
            "proxy_blocked" | "proxy-blocked" => matches!(
                credential.effective_proxy_source.as_str(),
                "resource_disabled" | "resource_missing"
            ),
            "custom_priority" | "custom-priority" => credential.priority != 0,
            "custom_concurrency" | "custom-concurrency" => {
                credential.max_concurrent_requests_override.is_some()
            }
            "custom_rpm" | "custom-rpm" => credential.rpm_override.is_some(),
            "custom_scheduling" | "custom-scheduling" => {
                credential.priority != 0
                    || credential.max_concurrent_requests_override.is_some()
                    || credential.rpm_override.is_some()
            }
            "unknown_subscription" | "unknown-subscription" => {
                subscription_key(credential.subscription_title.as_deref()) == "unknown"
            }
            // Runtime-owned statuses are hydrated separately; keep the base list broad.
            "current" | "cooldown" | "rate_limited" | "rate-limited" | "error" | "unavailable" => {
                true
            }
            _ => true,
        };
        if !matched {
            return false;
        }
    }

    if let Some(subscription) = query.subscription.as_deref() {
        let expected = subscription_filter_key(subscription);
        if expected.is_some() {
            let key = subscription_key(credential.subscription_title.as_deref());
            if expected.as_deref() != Some(key.as_str()) {
                return false;
            }
        }
    }

    if let Some(q) = query.q.as_deref() {
        let q = q.trim().to_lowercase();
        if !q.is_empty() && !credential_base_search_text(credential).contains(&q) {
            return false;
        }
    }

    true
}

fn status_requires_runtime_filter(status: &str) -> bool {
    matches!(
        status.trim().to_ascii_lowercase().as_str(),
        "current"
            | "cooldown"
            | "cooling"
            | "rate_limited"
            | "rate-limited"
            | "quota_exhausted"
            | "quota-exhausted"
            | "account_error"
            | "account-error"
            | "normal"
            | "unknown"
            | "unavailable"
            | "error"
    )
}

fn credential_text_fields_match<'a>(
    needle: &str,
    fields: impl IntoIterator<Item = Option<&'a str>>,
) -> bool {
    fields
        .into_iter()
        .flatten()
        .any(|value| value.trim().to_lowercase().contains(needle))
}

fn credential_models_match(
    supported_models: &[String],
    mode: crate::model::model_support::ModelFilterMode,
    model: &str,
) -> bool {
    let model = model.trim().to_lowercase();
    if model.is_empty() {
        return true;
    }
    if supported_models.is_empty() {
        return true;
    }
    let matched = supported_models
        .iter()
        .any(|value| value.to_lowercase().contains(&model));
    match mode {
        crate::model::model_support::ModelFilterMode::Allowlist => matched,
        crate::model::model_support::ModelFilterMode::Denylist => !matched,
    }
}

fn credential_subscription_title(credential: &CredentialStatusItem) -> Option<String> {
    credential
        .account_info
        .as_ref()
        .and_then(|info| info.subscription_title.clone())
        .or_else(|| credential.subscription_title.clone())
}

fn subscription_search_terms(title: Option<&str>) -> Vec<String> {
    let Some(title) = title.map(str::trim).filter(|value| !value.is_empty()) else {
        return Vec::new();
    };
    let key = subscription_key(Some(title));
    let label = subscription_label(&key);
    vec![title.to_string(), key, label.to_string()]
}

fn disabled_reason_search_label(reason: &str) -> &'static str {
    match reason {
        "Manual" => "手动禁用",
        "TooManyFailures" => "连续失败禁用",
        "TooManyRefreshFailures" => "刷新失败禁用",
        "QuotaExceeded" => "额度用尽",
        "InvalidRefreshToken" => "Token 失效",
        "InvalidConfig" => "配置无效",
        "TemporarilySuspended" => "账号暂停",
        "AccountSuspended" => "账号封禁",
        "AccountLocked" => "账号锁定",
        "NoClaudeModels" => "无可用 Claude 模型",
        "SelectedModelRefusal" => "selected-model 拒答",
        "ModelAccessRestricted" => "上游模型访问受限",
        _ => "",
    }
}

fn credential_system_tag_search_label(tag: &str) -> &'static str {
    match tag {
        "上游模型访问受限" => "模型权限受限",
        "上游selected-model拒答" => "selected-model 拒答",
        _ => "",
    }
}

fn credential_tag_search_terms(tags: &[String]) -> String {
    tags.iter()
        .flat_map(|tag| {
            let label = credential_system_tag_search_label(tag);
            if label.is_empty() {
                vec![tag.as_str()]
            } else {
                vec![tag.as_str(), label]
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn credential_search_text(credential: &CredentialStatusItem) -> String {
    [
        Some(credential.id.to_string()),
        Some(format!("#{}", credential.id)),
        Some(format!("id:{}", credential.id)),
        credential.email.clone(),
        credential.masked_api_key.clone(),
        credential.refresh_token_hash.clone(),
        credential.api_key_hash.clone(),
        credential_subscription_title(credential),
        Some(
            subscription_search_terms(credential_subscription_title(credential).as_deref())
                .join(" "),
        ),
        credential.proxy_resource_name.clone(),
        credential.proxy_url.clone(),
        credential.effective_proxy_url.clone(),
        Some(credential.effective_proxy_source.clone()),
        credential.disabled_reason.clone(),
        credential.disabled_reason.as_deref().map(|reason| {
            let label = disabled_reason_search_label(reason);
            if label.is_empty() {
                reason.to_string()
            } else {
                label.to_string()
            }
        }),
        Some(credential_tag_search_terms(&credential.tags)),
        credential.cooldown_reason.clone(),
        credential.last_error_kind.clone(),
        credential.last_error_reason.clone(),
        Some(credential.endpoint.clone()),
        credential.auth_method.clone(),
        credential.provider.clone(),
        credential.region.clone(),
        credential.auth_region.clone(),
        credential.api_region.clone(),
        Some(credential.effective_auth_region.clone()),
        Some(credential.effective_api_region.clone()),
        Some(credential.supported_models.join(" ")),
        Some(format!("priority:{}", credential.priority)),
        Some(format!(
            "concurrency:{}",
            credential.max_concurrent_requests
        )),
        credential
            .max_concurrent_requests_override
            .map(|value| format!("concurrency-override:{}", value)),
        Some(format!("rpm:{}", credential.rpm)),
        credential
            .rpm_override
            .map(|value| format!("rpm-override:{}", value)),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" ")
    .to_lowercase()
}

fn credential_base_search_text(credential: &CredentialListItem) -> String {
    [
        Some(credential.id.to_string()),
        Some(format!("#{}", credential.id)),
        Some(format!("id:{}", credential.id)),
        credential.email.clone(),
        credential.masked_api_key.clone(),
        credential.refresh_token_hash.clone(),
        credential.api_key_hash.clone(),
        credential.subscription_title.clone(),
        Some(subscription_search_terms(credential.subscription_title.as_deref()).join(" ")),
        credential.proxy_resource_name.clone(),
        credential.proxy_url.clone(),
        credential.effective_proxy_url.clone(),
        Some(credential.effective_proxy_source.clone()),
        credential.disabled_reason.clone(),
        credential.disabled_reason.as_deref().map(|reason| {
            let label = disabled_reason_search_label(reason);
            if label.is_empty() {
                reason.to_string()
            } else {
                label.to_string()
            }
        }),
        Some(credential_tag_search_terms(&credential.tags)),
        Some(credential.endpoint.clone()),
        credential.auth_method.clone(),
        credential.provider.clone(),
        credential.region.clone(),
        credential.auth_region.clone(),
        credential.api_region.clone(),
        Some(credential.effective_auth_region.clone()),
        Some(credential.effective_api_region.clone()),
        Some(credential.supported_models.join(" ")),
        Some(format!("priority:{}", credential.priority)),
        Some(format!(
            "concurrency:{}",
            credential.max_concurrent_requests
        )),
        credential
            .max_concurrent_requests_override
            .map(|value| format!("concurrency-override:{}", value)),
        Some(format!("rpm:{}", credential.rpm)),
        credential
            .rpm_override
            .map(|value| format!("rpm-override:{}", value)),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" ")
    .to_lowercase()
}

fn subscription_key(title: Option<&str>) -> String {
    crate::model::model_support::subscription_tier_key(title).to_string()
}

fn subscription_filter_key(value: &str) -> Option<String> {
    let value = value.trim();
    if value.is_empty() || value.eq_ignore_ascii_case("all") {
        return None;
    }
    let key = subscription_key(Some(value));
    if key == "unknown"
        && !matches!(
            value.to_ascii_lowercase().as_str(),
            "unknown" | "unknown_subscription" | "unknown-subscription" | "未知" | "未知订阅"
        )
    {
        return None;
    }
    Some(key)
}

fn subscription_label(key: &str) -> &'static str {
    match key {
        "free" => "Kiro Free",
        "students" => "Kiro Students",
        "pro" => "Kiro Pro",
        "pro_plus" => "Kiro Pro+",
        "pro_max" => "Kiro Pro Max",
        "power" => "Kiro Power",
        _ => "未知订阅",
    }
}

fn normalize_usage_cleanup_request(
    request: UsageCleanupRequest,
) -> Result<UsageCleanupPlan, AdminServiceError> {
    let now = Utc::now();
    let requested_cutoff = if let Some(value) = request
        .cutoff_before
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        DateTime::parse_from_rfc3339(value)
            .map_err(|err| {
                AdminServiceError::InvalidCredential(format!(
                    "cutoffBefore 不是有效 RFC3339 时间: {}",
                    err
                ))
            })?
            .with_timezone(&Utc)
    } else {
        let days = request
            .older_than_days
            .unwrap_or(USAGE_CLEANUP_DEFAULT_OLDER_THAN_DAYS);
        if days > 3650 {
            return Err(AdminServiceError::InvalidCredential(
                "olderThanDays 不能超过 3650".to_string(),
            ));
        }
        now - ChronoDuration::days(days as i64)
    };

    if requested_cutoff > now {
        return Err(AdminServiceError::InvalidCredential(
            "cutoffBefore 必须早于当前时间".to_string(),
        ));
    }

    // The explicit summary option is deliberately a simple, all-history action.
    // It is not combined with a partial date range or a row cap, which avoids
    // leaving the operator with a partially rebuilt set of aggregates.
    let cutoff = if request.include_summary {
        now
    } else {
        requested_cutoff
    };

    let batch_size = request
        .batch_size
        .unwrap_or(USAGE_CLEANUP_DEFAULT_BATCH_SIZE);
    if batch_size == 0 || batch_size > USAGE_CLEANUP_MAX_BATCH_SIZE {
        return Err(AdminServiceError::InvalidCredential(format!(
            "每批数量 batchSize 必须在 1..={} 之间",
            USAGE_CLEANUP_MAX_BATCH_SIZE
        )));
    }

    let max_rows = request
        .max_rows
        .filter(|value| *value > 0)
        .map(|value| {
            if value > USAGE_CLEANUP_MAX_ROWS {
                Err(AdminServiceError::InvalidCredential(format!(
                    "maxRows 不能超过 {}",
                    USAGE_CLEANUP_MAX_ROWS
                )))
            } else {
                Ok(value)
            }
        })
        .transpose()?;

    let max_rows = if request.include_summary {
        None
    } else {
        max_rows
    };

    let max_batches = request
        .max_batches
        .filter(|value| *value > 0)
        .unwrap_or(USAGE_CLEANUP_DEFAULT_MAX_BATCHES);
    if max_batches > USAGE_CLEANUP_MAX_BATCHES {
        return Err(AdminServiceError::InvalidCredential(
            "maxBatches 必须在 1..=10000 之间".to_string(),
        ));
    }

    let pause_ms_between_batches = request.pause_ms_between_batches.unwrap_or(10);
    if pause_ms_between_batches > 10_000 {
        return Err(AdminServiceError::InvalidCredential(
            "pauseMsBetweenBatches 不能超过 10000".to_string(),
        ));
    }

    let mode = if request.include_summary {
        UsageCleanupMode::SoftDelete
    } else {
        request.mode
    };

    Ok(UsageCleanupPlan {
        mode,
        include_summary: request.include_summary,
        cutoff,
        batch_size,
        max_batches,
        max_rows,
        pause_ms_between_batches,
    })
}

fn usage_cleanup_mode_value(mode: UsageCleanupMode) -> &'static str {
    match mode {
        UsageCleanupMode::SoftDelete => "soft_delete",
        UsageCleanupMode::HardDelete => "hard_delete",
    }
}

fn usage_cleanup_mode_from_value(value: &str) -> Option<UsageCleanupMode> {
    match value {
        "soft_delete" => Some(UsageCleanupMode::SoftDelete),
        "hard_delete" => Some(UsageCleanupMode::HardDelete),
        _ => None,
    }
}

fn usage_cleanup_status_value(status: UsageCleanupJobStatus) -> &'static str {
    match status {
        UsageCleanupJobStatus::Idle => "idle",
        UsageCleanupJobStatus::Queued => "queued",
        UsageCleanupJobStatus::Running => "running",
        UsageCleanupJobStatus::Paused => "paused",
        UsageCleanupJobStatus::Completed => "completed",
        UsageCleanupJobStatus::Cancelled => "cancelled",
        UsageCleanupJobStatus::Failed => "failed",
    }
}

fn usage_cleanup_status_from_value(value: &str) -> UsageCleanupJobStatus {
    match value {
        "queued" => UsageCleanupJobStatus::Queued,
        "running" => UsageCleanupJobStatus::Running,
        "paused" => UsageCleanupJobStatus::Paused,
        "completed" => UsageCleanupJobStatus::Completed,
        "cancelled" => UsageCleanupJobStatus::Cancelled,
        "failed" => UsageCleanupJobStatus::Failed,
        _ => UsageCleanupJobStatus::Failed,
    }
}

fn usage_cleanup_status_from_row(job: &UsageCleanupJobRow) -> UsageCleanupStatusResponse {
    UsageCleanupStatusResponse {
        job_id: Some(job.job_id.clone()),
        status: usage_cleanup_status_from_value(&job.status),
        phase: job.phase.clone(),
        mode: usage_cleanup_mode_from_value(&job.mode),
        include_summary: job.include_summary,
        cutoff_at: Some(job.cutoff_at.to_rfc3339()),
        batch_size: job.batch_size,
        max_batches: job.max_batches,
        max_rows: job.max_rows,
        pause_ms_between_batches: job.pause_ms_between_batches,
        matched_rows: job.matched_rows,
        remaining_rows: job.remaining_rows,
        processed_rows: job.processed_rows,
        last_batch_rows: job.last_batch_rows,
        batches: job.batches,
        redis_deleted_keys: job.redis_deleted_keys,
        redis_delete_commands: job.redis_delete_commands,
        redis_max_command_keys: job.redis_max_command_keys,
        redis_scan_passes: job.redis_scan_passes,
        redis_used_del_fallback: job.redis_used_del_fallback,
        redis_pass_limit_reached: job.redis_pass_limit_reached,
        cancel_requested: job.cancel_requested,
        stop_reason: job.stop_reason.clone(),
        started_at: Some(job.started_at.to_rfc3339()),
        updated_at: Some(job.updated_at.to_rfc3339()),
        finished_at: job.finished_at.map(|value| value.to_rfc3339()),
        last_error: job.last_error.clone(),
    }
}

fn usage_cleanup_run_batch_limit_reached(
    total_batches: usize,
    run_start_batches: usize,
    max_batches_per_run: usize,
) -> bool {
    total_batches.saturating_sub(run_start_batches) >= max_batches_per_run
}

fn usage_cleanup_run_rows_remaining(
    total_rows: u64,
    run_start_rows: u64,
    max_rows_per_run: u64,
) -> u64 {
    max_rows_per_run.saturating_sub(total_rows.saturating_sub(run_start_rows))
}

fn usage_cleanup_lock_contention_backoff(retry: usize) -> StdDuration {
    let multiplier = 1_u64 << retry.saturating_sub(1).min(8);
    StdDuration::from_millis(
        USAGE_CLEANUP_LOCK_CONTENTION_RETRY_MS
            .saturating_mul(multiplier)
            .min(USAGE_CLEANUP_LOCK_CONTENTION_MAX_RETRY_MS),
    )
}

async fn usage_cleanup_has_remaining(
    store: &PostgresUsageStore,
    plan: &UsageCleanupPlan,
) -> anyhow::Result<bool> {
    match plan.mode {
        UsageCleanupMode::SoftDelete => store.soft_delete_cleanup_has_remaining(plan.cutoff).await,
        UsageCleanupMode::HardDelete => store.hard_delete_cleanup_has_remaining(plan.cutoff).await,
    }
}

#[derive(Debug, Clone, Copy)]
struct UsageCleanupHeartbeatPolicy {
    lease_secs: u64,
    attempt_timeout: StdDuration,
    max_attempts: usize,
    retry_delay: StdDuration,
}

impl Default for UsageCleanupHeartbeatPolicy {
    fn default() -> Self {
        Self {
            lease_secs: USAGE_CLEANUP_LEASE_SECS,
            attempt_timeout: StdDuration::from_millis(USAGE_CLEANUP_HEARTBEAT_ATTEMPT_TIMEOUT_MS),
            max_attempts: USAGE_CLEANUP_HEARTBEAT_MAX_ATTEMPTS,
            retry_delay: StdDuration::from_millis(USAGE_CLEANUP_HEARTBEAT_RETRY_MS),
        }
    }
}

async fn renew_usage_cleanup_lease_with_retry(
    store: &PostgresUsageStore,
    job_id: &str,
    worker_id: &str,
    policy: UsageCleanupHeartbeatPolicy,
) -> anyhow::Result<Option<bool>> {
    let max_attempts = policy.max_attempts.max(1);
    let mut last_error = None;
    for attempt in 1..=max_attempts {
        match tokio::time::timeout(
            policy.attempt_timeout,
            store.renew_cleanup_job_lease(job_id, worker_id, policy.lease_secs),
        )
        .await
        {
            Ok(Ok(result)) => return Ok(result),
            Ok(Err(err)) => last_error = Some(err.to_string()),
            Err(_) => {
                last_error = Some(format!(
                    "lease renewal attempt timed out after {} ms",
                    policy.attempt_timeout.as_millis()
                ));
            }
        }
        if attempt < max_attempts {
            let multiplier = 1_u32 << (attempt.saturating_sub(1).min(8) as u32);
            tokio::time::sleep(policy.retry_delay.saturating_mul(multiplier)).await;
        }
    }
    anyhow::bail!(
        "usage cleanup lease renewal failed after {max_attempts} attempts: {}",
        last_error.unwrap_or_else(|| "unknown renewal failure".to_string())
    )
}

struct UsageCleanupLeaseHeartbeat {
    task: tokio::task::JoinHandle<()>,
}

impl Drop for UsageCleanupLeaseHeartbeat {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn spawn_usage_cleanup_lease_heartbeat(
    store: PostgresUsageStore,
    job_id: String,
    worker_id: String,
    cancel: Arc<AtomicBool>,
    lease_lost: Arc<AtomicBool>,
) -> UsageCleanupLeaseHeartbeat {
    let interval = StdDuration::from_secs((USAGE_CLEANUP_LEASE_SECS / 3).max(1));
    let policy = UsageCleanupHeartbeatPolicy::default();
    let task = tokio::spawn(async move {
        loop {
            tokio::time::sleep(interval).await;
            match renew_usage_cleanup_lease_with_retry(&store, &job_id, &worker_id, policy).await {
                Ok(Some(cancel_requested)) => {
                    if cancel_requested {
                        cancel.store(true, Ordering::Release);
                    }
                }
                Ok(None) => {
                    lease_lost.store(true, Ordering::Release);
                    cancel.store(true, Ordering::Release);
                    tracing::warn!(job_id, "usage cleanup heartbeat 检测到 lease 已丢失");
                    return;
                }
                Err(err) => {
                    lease_lost.store(true, Ordering::Release);
                    cancel.store(true, Ordering::Release);
                    tracing::warn!(job_id, error = %err, "usage cleanup heartbeat 续租失败");
                    return;
                }
            }
        }
    });
    UsageCleanupLeaseHeartbeat { task }
}

#[allow(clippy::too_many_arguments)]
async fn run_usage_cleanup_job(
    job_id: String,
    store: PostgresUsageStore,
    postgres: Arc<PostgresStore>,
    observability_redis: Option<Arc<RedisStore>>,
    usage_recorder: Arc<UsageRecorder>,
    admin_cache_shadow: Arc<Mutex<HashMap<String, AdminCacheEntry>>>,
    cleanup_state: Arc<Mutex<UsageCleanupRuntime>>,
    cancel: Arc<AtomicBool>,
) {
    let worker_id = format!("usage-cleanup-worker-{}", uuid::Uuid::new_v4().simple());
    let job = match store
        .claim_cleanup_job(&job_id, &worker_id, USAGE_CLEANUP_LEASE_SECS)
        .await
    {
        Ok(Some(job)) => job,
        Ok(None) => {
            match store.cleanup_job(&job_id).await {
                Ok(Some(job)) if !matches!(job.status.as_str(), "queued" | "running") => {
                    let mut runtime = cleanup_state.lock();
                    runtime.status = usage_cleanup_status_from_row(&job);
                    runtime.cancel = None;
                }
                Ok(Some(_)) => {
                    tracing::debug!(job_id, "usage cleanup job 已由其他 worker 领取");
                }
                Ok(None) => tracing::warn!(job_id, "usage cleanup job 在领取前已不存在"),
                Err(err) => tracing::warn!(job_id, error = %err, "读取 usage cleanup job 失败"),
            }
            return;
        }
        Err(err) => {
            tracing::warn!(job_id, error = %err, "领取 usage cleanup job 失败，交由 supervisor 稍后重试");
            return;
        }
    };

    cancel.store(job.cancel_requested, Ordering::Release);
    {
        let mut runtime = cleanup_state.lock();
        runtime.status = usage_cleanup_status_from_row(&job);
        runtime.cancel = Some(cancel.clone());
    }

    let mut processed_rows = job.processed_rows;
    // Like the batch limit, the row limit is a per-run budget: a resumed job gets a fresh one
    // instead of stopping at once because the rows of earlier runs already used it up.
    let run_start_rows = processed_rows;
    let mut batches = job.batches;
    let run_start_batches = batches;
    let mut phase = job.phase.clone();
    let mut redis_stats = RedisPatternDeleteStats {
        deleted_keys: job.redis_deleted_keys,
        scan_calls: 0,
        delete_commands: job.redis_delete_commands,
        max_command_keys: job.redis_max_command_keys,
        scan_passes: job.redis_scan_passes,
        used_del_fallback: job.redis_used_del_fallback,
        cancelled: false,
        pass_limit_reached: job.redis_pass_limit_reached,
    };
    let lease_lost = Arc::new(AtomicBool::new(false));
    let _heartbeat = spawn_usage_cleanup_lease_heartbeat(
        store.clone(),
        job_id.clone(),
        worker_id.clone(),
        cancel.clone(),
        lease_lost.clone(),
    );

    let Some(mode) = usage_cleanup_mode_from_value(&job.mode) else {
        let error = format!("invalid persisted cleanup mode: {}", job.mode);
        let _ = persist_usage_cleanup_progress(
            &store,
            &cleanup_state,
            &job_id,
            &worker_id,
            UsageCleanupJobStatus::Failed,
            &phase,
            processed_rows,
            0,
            batches,
            job.remaining_rows,
            Some("invalid_persisted_mode"),
            Some(&error),
            &redis_stats,
            true,
        )
        .await;
        tracing::error!(job_id, mode = %job.mode, "持久化 usage cleanup mode 非法");
        return;
    };
    let plan = UsageCleanupPlan {
        mode,
        include_summary: job.include_summary,
        cutoff: job.cutoff_at,
        batch_size: job.batch_size,
        max_batches: job.max_batches,
        max_rows: job.max_rows,
        pause_ms_between_batches: job.pause_ms_between_batches,
    };
    let cleanup_watermark = match plan.mode {
        UsageCleanupMode::SoftDelete => store
            .advance_soft_delete_cleanup_watermark(plan.cutoff)
            .await
            .map(Some),
        UsageCleanupMode::HardDelete => store.soft_delete_cleanup_watermark().await,
    };
    let cleanup_watermark = match cleanup_watermark {
        Ok(cutoff) => cutoff,
        Err(err) => {
            let error = err.to_string();
            let _ = persist_usage_cleanup_progress(
                &store,
                &cleanup_state,
                &job_id,
                &worker_id,
                UsageCleanupJobStatus::Failed,
                &phase,
                processed_rows,
                0,
                batches,
                job.remaining_rows,
                Some("postgres_cleanup_watermark_failed"),
                Some(&error),
                &redis_stats,
                true,
            )
            .await;
            return;
        }
    };
    if let Some(cutoff) = cleanup_watermark {
        if let Err(err) = usage_recorder.advance_cleanup_watermark(cutoff).await {
            let error = err.to_string();
            let _ = persist_usage_cleanup_progress(
                &store,
                &cleanup_state,
                &job_id,
                &worker_id,
                UsageCleanupJobStatus::Failed,
                &phase,
                processed_rows,
                0,
                batches,
                job.remaining_rows,
                Some("redis_cleanup_watermark_failed"),
                Some(&error),
                &redis_stats,
                true,
            )
            .await;
            return;
        }
    }
    if let Some(redis) = observability_redis.as_ref() {
        if let Err(err) = redis.invalidate_usage_derived_cache().await {
            let error = err.to_string();
            let _ = persist_usage_cleanup_progress(
                &store,
                &cleanup_state,
                &job_id,
                &worker_id,
                UsageCleanupJobStatus::Failed,
                &phase,
                processed_rows,
                0,
                batches,
                job.remaining_rows,
                Some("redis_usage_cache_invalidation_failed"),
                Some(&error),
                &redis_stats,
                true,
            )
            .await;
            return;
        }
    }
    let mut final_status = UsageCleanupJobStatus::Completed;
    let mut stop_reason = Some("no_more_rows".to_string());
    let mut last_error = None;
    let mut remaining_rows = None;
    let mut postgres_complete = phase != "postgres";

    if phase == "postgres" {
        let mut lock_contention_retries = 0_usize;
        loop {
            if cancel.load(Ordering::Acquire) {
                final_status = UsageCleanupJobStatus::Cancelled;
                stop_reason = Some("cancel_requested".to_string());
                break;
            }
            if usage_cleanup_run_batch_limit_reached(batches, run_start_batches, plan.max_batches) {
                match usage_cleanup_has_remaining(&store, &plan).await {
                    Ok(false) => {
                        remaining_rows = Some(0);
                        postgres_complete = true;
                    }
                    Ok(true) => {
                        final_status = UsageCleanupJobStatus::Paused;
                        stop_reason = Some("max_batches_reached".to_string());
                    }
                    Err(err) => {
                        final_status = UsageCleanupJobStatus::Failed;
                        stop_reason = Some("postgres_completion_probe_failed".to_string());
                        last_error = Some(err.to_string());
                    }
                }
                break;
            }

            if let Some(max_rows) = plan.max_rows {
                let remaining_budget =
                    usage_cleanup_run_rows_remaining(processed_rows, run_start_rows, max_rows);
                if remaining_budget == 0 {
                    match usage_cleanup_has_remaining(&store, &plan).await {
                        Ok(false) => {
                            remaining_rows = Some(0);
                            postgres_complete = true;
                        }
                        Ok(true) => {
                            final_status = UsageCleanupJobStatus::Paused;
                            stop_reason = Some("max_rows_reached".to_string());
                        }
                        Err(err) => {
                            final_status = UsageCleanupJobStatus::Failed;
                            stop_reason = Some("postgres_completion_probe_failed".to_string());
                            last_error = Some(err.to_string());
                        }
                    }
                    break;
                }
            }

            let batch_limit = plan
                .max_rows
                .map(|max_rows| {
                    usage_cleanup_run_rows_remaining(processed_rows, run_start_rows, max_rows)
                        .min(plan.batch_size as u64) as usize
                })
                .filter(|limit| *limit > 0)
                .unwrap_or(plan.batch_size);
            let batch_result = match plan.mode {
                UsageCleanupMode::SoftDelete => {
                    store
                        .soft_delete_cleanup_batch_preserving_summary(plan.cutoff, batch_limit)
                        .await
                }
                UsageCleanupMode::HardDelete => {
                    store
                        .hard_delete_cleanup_batch_preserving_summary(plan.cutoff, batch_limit)
                        .await
                }
            };
            let batch_result = match batch_result {
                Ok(result) => result,
                Err(err) => {
                    final_status = UsageCleanupJobStatus::Failed;
                    stop_reason = Some("postgres_batch_failed".to_string());
                    last_error = Some(err.to_string());
                    break;
                }
            };
            let batch_rows = batch_result.processed_rows;
            if batch_rows == 0 {
                match batch_result.has_remaining {
                    Some(false) => {
                        remaining_rows = Some(0);
                        postgres_complete = true;
                        break;
                    }
                    Some(true) => {
                        lock_contention_retries = lock_contention_retries.saturating_add(1);
                        if lock_contention_retries >= USAGE_CLEANUP_LOCK_CONTENTION_MAX_RETRIES {
                            final_status = UsageCleanupJobStatus::Paused;
                            stop_reason = Some("postgres_lock_contention".to_string());
                            remaining_rows = None;
                            break;
                        }
                        tokio::time::sleep(usage_cleanup_lock_contention_backoff(
                            lock_contention_retries,
                        ))
                        .await;
                        continue;
                    }
                    None => {
                        final_status = UsageCleanupJobStatus::Failed;
                        stop_reason = Some("postgres_batch_contract_invalid".to_string());
                        last_error = Some(
                            "empty cleanup batch did not include a completion probe".to_string(),
                        );
                        break;
                    }
                }
            }

            lock_contention_retries = 0;
            batches = batches.saturating_add(1);
            processed_rows = processed_rows.saturating_add(batch_rows);
            let persist_result = persist_usage_cleanup_progress(
                &store,
                &cleanup_state,
                &job_id,
                &worker_id,
                UsageCleanupJobStatus::Running,
                &phase,
                processed_rows,
                batch_rows,
                batches,
                None,
                None,
                None,
                &redis_stats,
                false,
            )
            .await;
            match persist_result {
                Ok(Some(cancel_requested)) => {
                    if cancel_requested {
                        cancel.store(true, Ordering::Release);
                    }
                }
                Ok(None) => {
                    tracing::warn!(job_id, "usage cleanup lease 已丢失，当前 worker 停止");
                    return;
                }
                Err(err) => {
                    tracing::warn!(job_id, error = %err, "持久化 usage cleanup 批次进度失败");
                    return;
                }
            }
            if batch_result.has_remaining == Some(false) {
                remaining_rows = Some(0);
                postgres_complete = true;
                break;
            }
            tokio::task::yield_now().await;
            if plan.pause_ms_between_batches > 0 {
                tokio::time::sleep(StdDuration::from_millis(plan.pause_ms_between_batches)).await;
            }
        }
    }

    if plan.include_summary && postgres_complete && final_status == UsageCleanupJobStatus::Completed
    {
        if let Err(err) = store.reset_usage_rollups_from_active_records().await {
            final_status = UsageCleanupJobStatus::Failed;
            stop_reason = Some("postgres_summary_cleanup_failed".to_string());
            last_error = Some(err.to_string());
            postgres_complete = false;
        } else {
            usage_recorder.invalidate_derived_caches();
        }
    }

    let needs_cache_cleanup = processed_rows > 0 || phase != "postgres" || plan.include_summary;
    if needs_cache_cleanup {
        if matches!(
            plan.mode,
            UsageCleanupMode::SoftDelete | UsageCleanupMode::HardDelete
        ) {
            usage_recorder.remove_memory_records_before(plan.cutoff);
        }
        if cancel.load(Ordering::Acquire) && final_status == UsageCleanupJobStatus::Completed {
            final_status = UsageCleanupJobStatus::Cancelled;
            stop_reason = Some("cancel_requested".to_string());
            remaining_rows = None;
        }

        // The in-process Admin cache is always invalidated. Redis cleanup is optional and must
        // never fall back to the business scheduler Redis when the observability store is absent.
        invalidate_admin_cache_shadow(&admin_cache_shadow, "admin_cache:usage:*");

        if let Some(redis) = observability_redis.as_deref() {
            if phase == "postgres" || phase == "redis_admin_cache" {
                phase = "redis_admin_cache".to_string();
                match invalidate_usage_admin_cache_after_cleanup(
                    redis,
                    &admin_cache_shadow,
                    Some(cancel.as_ref()),
                )
                .await
                {
                    Ok(stats) => {
                        let cancelled = stats.cancelled;
                        let pass_limit_reached = stats.pass_limit_reached;
                        merge_redis_delete_stats(&mut redis_stats, stats);
                        if lease_lost.load(Ordering::Acquire) {
                            return;
                        }
                        if pass_limit_reached {
                            final_status = UsageCleanupJobStatus::Failed;
                            stop_reason = Some("redis_admin_cache_pass_limit_reached".to_string());
                            last_error = Some(
                                "Redis admin cache cleanup did not converge within the pass limit"
                                    .to_string(),
                            );
                        } else if cancelled {
                            final_status = UsageCleanupJobStatus::Cancelled;
                            stop_reason = Some("cancel_requested_during_redis_cleanup".to_string());
                            remaining_rows = None;
                        } else {
                            phase = "redis_snapshots".to_string();
                            match persist_usage_cleanup_progress(
                                &store,
                                &cleanup_state,
                                &job_id,
                                &worker_id,
                                UsageCleanupJobStatus::Running,
                                &phase,
                                processed_rows,
                                0,
                                batches,
                                remaining_rows,
                                stop_reason.as_deref(),
                                last_error.as_deref(),
                                &redis_stats,
                                false,
                            )
                            .await
                            {
                                Ok(Some(cancel_requested)) => {
                                    if cancel_requested {
                                        cancel.store(true, Ordering::Release);
                                    }
                                }
                                Ok(None) => return,
                                Err(err) => {
                                    tracing::warn!(job_id, error = %err, "持久化 Redis admin cache 清理进度失败");
                                    return;
                                }
                            }
                        }
                    }
                    Err(err) => {
                        final_status = UsageCleanupJobStatus::Failed;
                        stop_reason = Some("redis_admin_cache_cleanup_failed".to_string());
                        last_error = Some(err.to_string());
                    }
                }
            }

            let force_snapshot_index_only = redis_stats.pass_limit_reached
                || (final_status == UsageCleanupJobStatus::Failed && phase == "redis_admin_cache");
            let must_invalidate_snapshot_index = phase == "redis_snapshots"
                || (processed_rows > 0
                    && (cancel.load(Ordering::Acquire) || force_snapshot_index_only));
            if must_invalidate_snapshot_index {
                let interrupted_phase = phase.clone();
                let index_only_cancel = AtomicBool::new(true);
                let snapshot_cancel = if force_snapshot_index_only {
                    &index_only_cancel
                } else {
                    cancel.as_ref()
                };
                match redis
                    .clear_usage_record_snapshots_bounded(Some(snapshot_cancel))
                    .await
                {
                    Ok(stats) => {
                        let cancelled = stats.cancelled;
                        let pass_limit_reached = stats.pass_limit_reached;
                        merge_redis_delete_stats(&mut redis_stats, stats);
                        if lease_lost.load(Ordering::Acquire) {
                            return;
                        }
                        if pass_limit_reached {
                            final_status = UsageCleanupJobStatus::Failed;
                            stop_reason = Some("redis_snapshot_pass_limit_reached".to_string());
                            last_error = Some(
                            "Redis usage snapshot cleanup did not converge within the pass limit"
                                .to_string(),
                        );
                        } else if cancelled && force_snapshot_index_only {
                            phase = interrupted_phase;
                        } else if cancelled {
                            final_status = UsageCleanupJobStatus::Cancelled;
                            stop_reason = Some("cancel_requested_during_redis_cleanup".to_string());
                            remaining_rows = None;
                            phase = if postgres_complete {
                                interrupted_phase
                            } else {
                                "postgres".to_string()
                            };
                        } else {
                            phase = if postgres_complete
                                && final_status == UsageCleanupJobStatus::Completed
                            {
                                "complete".to_string()
                            } else {
                                "postgres".to_string()
                            };
                        }
                    }
                    Err(err) => {
                        final_status = UsageCleanupJobStatus::Failed;
                        stop_reason = Some("redis_snapshot_cleanup_failed".to_string());
                        last_error = Some(err.to_string());
                    }
                }
            }
        } else {
            phase = if postgres_complete && final_status == UsageCleanupJobStatus::Completed {
                "complete".to_string()
            } else {
                "postgres".to_string()
            };
        }
    } else if postgres_complete && final_status == UsageCleanupJobStatus::Completed {
        phase = "complete".to_string();
    }

    if lease_lost.load(Ordering::Acquire) {
        return;
    }

    let final_persist = persist_usage_cleanup_progress(
        &store,
        &cleanup_state,
        &job_id,
        &worker_id,
        final_status,
        &phase,
        processed_rows,
        0,
        batches,
        remaining_rows,
        stop_reason.as_deref(),
        last_error.as_deref(),
        &redis_stats,
        true,
    )
    .await;
    match final_persist {
        Ok(Some(_)) => {}
        Ok(None) => return,
        Err(err) => {
            tracing::warn!(job_id, error = %err, "持久化 usage cleanup 最终状态失败");
            return;
        }
    }

    let success = final_status != UsageCleanupJobStatus::Failed;
    if let Err(err) = postgres
        .record_admin_audit_log(
            "usage-cleanup-worker",
            "finish_usage_cleanup",
            "usage_record",
            Some(&job_id),
            success,
            last_error.as_deref(),
            json!({
                "jobId": job_id,
                "status": usage_cleanup_status_value(final_status),
                "phase": phase,
                "processedRows": processed_rows,
                "batches": batches,
                "stopReason": stop_reason,
                "redisDeletedKeys": redis_stats.deleted_keys,
                "redisDeleteCommands": redis_stats.delete_commands,
                "redisMaxCommandKeys": redis_stats.max_command_keys,
                "redisScanPasses": redis_stats.scan_passes,
                "redisUsedDelFallback": redis_stats.used_del_fallback,
                "redisPassLimitReached": redis_stats.pass_limit_reached,
            }),
        )
        .await
    {
        tracing::warn!(job_id, error = %err, "写入 usage cleanup 完成审计失败");
    }
}

fn invalidate_admin_cache_shadow(
    admin_cache_shadow: &Arc<Mutex<HashMap<String, AdminCacheEntry>>>,
    pattern: &str,
) {
    let mut shadow = admin_cache_shadow.lock();
    if let Some(prefix) = pattern.strip_suffix('*') {
        shadow.retain(|key, _| !key.starts_with(prefix));
    } else {
        shadow.remove(pattern);
    }
}

async fn invalidate_usage_admin_cache_after_cleanup(
    redis: &RedisStore,
    admin_cache_shadow: &Arc<Mutex<HashMap<String, AdminCacheEntry>>>,
    cancel: Option<&AtomicBool>,
) -> anyhow::Result<RedisPatternDeleteStats> {
    invalidate_admin_cache_shadow(admin_cache_shadow, "admin_cache:usage:*");
    let mut stats = redis
        .delete_pattern_bounded("admin_cache:usage:*", cancel)
        .await?;
    let usage_summary_stats = redis.clear_usage_summary_aggregates_bounded(cancel).await?;
    merge_redis_delete_stats(&mut stats, usage_summary_stats);
    Ok(stats)
}

#[allow(clippy::too_many_arguments)]
async fn persist_usage_cleanup_progress(
    store: &PostgresUsageStore,
    cleanup_state: &Arc<Mutex<UsageCleanupRuntime>>,
    job_id: &str,
    worker_id: &str,
    status: UsageCleanupJobStatus,
    phase: &str,
    processed_rows: u64,
    last_batch_rows: u64,
    batches: usize,
    remaining_rows: Option<u64>,
    stop_reason: Option<&str>,
    last_error: Option<&str>,
    redis_stats: &RedisPatternDeleteStats,
    finished: bool,
) -> anyhow::Result<Option<bool>> {
    let cancel_requested = store
        .update_cleanup_job_progress(
            UsageCleanupJobProgress {
                job_id,
                worker_id,
                status: usage_cleanup_status_value(status),
                phase,
                processed_rows,
                last_batch_rows,
                batches,
                remaining_rows,
                stop_reason,
                last_error,
                redis_deleted_keys: redis_stats.deleted_keys,
                redis_delete_commands: redis_stats.delete_commands,
                redis_max_command_keys: redis_stats.max_command_keys,
                redis_scan_passes: redis_stats.scan_passes,
                redis_used_del_fallback: redis_stats.used_del_fallback,
                redis_pass_limit_reached: redis_stats.pass_limit_reached,
                finished,
            },
            USAGE_CLEANUP_LEASE_SECS,
        )
        .await?;
    if cancel_requested.is_none() {
        return Ok(None);
    }

    let now = Utc::now().to_rfc3339();
    let mut runtime = cleanup_state.lock();
    if runtime.status.job_id.as_deref() != Some(job_id) {
        return Ok(cancel_requested);
    }
    runtime.status.status = status;
    runtime.status.phase = phase.to_string();
    runtime.status.processed_rows = processed_rows;
    runtime.status.last_batch_rows = last_batch_rows;
    runtime.status.batches = batches;
    runtime.status.redis_deleted_keys = redis_stats.deleted_keys;
    runtime.status.redis_delete_commands = redis_stats.delete_commands;
    runtime.status.redis_max_command_keys = redis_stats.max_command_keys;
    runtime.status.redis_scan_passes = redis_stats.scan_passes;
    runtime.status.redis_used_del_fallback = redis_stats.used_del_fallback;
    runtime.status.redis_pass_limit_reached = redis_stats.pass_limit_reached;
    runtime.status.cancel_requested = cancel_requested.unwrap_or(false);
    runtime.status.updated_at = Some(now.clone());
    if let Some(remaining_rows) = remaining_rows {
        runtime.status.remaining_rows = Some(remaining_rows);
    } else if let Some(matched_rows) = runtime.status.matched_rows {
        runtime.status.remaining_rows = Some(matched_rows.saturating_sub(processed_rows));
    }
    if let Some(stop_reason) = stop_reason {
        runtime.status.stop_reason = Some(stop_reason.to_string());
    }
    if let Some(last_error) = last_error {
        runtime.status.last_error = Some(last_error.to_string());
    }
    if finished {
        runtime.status.finished_at = Some(now);
        runtime.cancel = None;
    }
    Ok(cancel_requested)
}

/// 审计里只记录实际用到的筛选条件。
fn export_filter_audit_detail(filter: &CredentialListQuery) -> serde_json::Value {
    let mut detail = serde_json::Map::new();
    let mut put = |key: &str, value: Option<serde_json::Value>| {
        if let Some(value) = value {
            detail.insert(key.to_string(), value);
        }
    };
    put("q", filter.q.clone().map(Into::into));
    put("credentialId", filter.credential_id.map(Into::into));
    put("account", filter.account.clone().map(Into::into));
    put("region", filter.region.clone().map(Into::into));
    put("model", filter.model.clone().map(Into::into));
    put("endpoint", filter.endpoint.clone().map(Into::into));
    put("priority", filter.priority.map(Into::into));
    put("rpm", filter.rpm.map(Into::into));
    put("concurrency", filter.concurrency.map(Into::into));
    put("status", filter.status.clone().map(Into::into));
    put(
        "disabledReason",
        filter.disabled_reason.clone().map(Into::into),
    );
    put("enabled", filter.enabled.map(Into::into));
    put(
        "runtimeStatus",
        filter.runtime_status.clone().map(Into::into),
    );
    put("authMethod", filter.auth_method.clone().map(Into::into));
    put("subscription", filter.subscription.clone().map(Into::into));
    put("proxyResourceId", filter.proxy_resource_id.map(Into::into));
    serde_json::Value::Object(detail)
}

fn filter_export_credentials_by_ids(
    credentials: &mut Vec<KiroCredentials>,
    selected_id_set: &HashSet<u64>,
) -> Result<(), AdminServiceError> {
    if selected_id_set.is_empty() {
        return Ok(());
    }

    credentials.retain(|credential| {
        credential
            .id
            .map(|id| selected_id_set.contains(&id))
            .unwrap_or(false)
    });
    let exported_ids: HashSet<u64> = credentials
        .iter()
        .filter_map(|credential| credential.id)
        .collect();
    let missing_ids: Vec<u64> = selected_id_set
        .iter()
        .copied()
        .filter(|id| !exported_ids.contains(id))
        .collect();
    if !missing_ids.is_empty() {
        return Err(AdminServiceError::InvalidCredential(format!(
            "选中的凭据不存在或不可导出: {:?}",
            missing_ids
        )));
    }
    Ok(())
}

/// Disable reasons that mean the account itself is unusable (rejected token, invalid config,
/// suspended or locked), whatever its quota snapshot says.
const ACCOUNT_ERROR_DISABLE_REASONS: &[&str] = &[
    "InvalidRefreshToken",
    "InvalidConfig",
    "TemporarilySuspended",
    "AccountSuspended",
    "AccountLocked",
    "NoClaudeModels",
    "ModelAccessRestricted",
];

fn route_scenario_disabled_reason_is_unusable(reason: &str) -> bool {
    reason == "QuotaExceeded" || ACCOUNT_ERROR_DISABLE_REASONS.contains(&reason)
}

fn has_account_error_disable_reason(credential: &CredentialStatusItem) -> bool {
    credential
        .disabled_reason
        .as_deref()
        .is_some_and(|reason| ACCOUNT_ERROR_DISABLE_REASONS.contains(&reason))
}

/// 只用于当前健康展示，不清除历史禁用原因或恢复调度。
pub(super) fn credential_quota_recovered(credential: &CredentialStatusItem) -> bool {
    if credential.disabled_reason.as_deref() != Some("QuotaExceeded") {
        return false;
    }
    let Some(info) = credential.account_info.as_ref() else {
        return false;
    };
    let Ok(checked_at) = DateTime::parse_from_rfc3339(&info.checked_at) else {
        return false;
    };
    // 耗尽禁用在 last_used_at 留下发生时间，缓存中的旧余额不能覆盖新耗尽。
    if let Some(last_used_at) = credential.last_used_at.as_deref() {
        let Ok(disabled_at) = DateTime::parse_from_rfc3339(last_used_at) else {
            return false;
        };
        if checked_at <= disabled_at {
            return false;
        }
    }

    let valid_limits = info.usage_limit.is_finite()
        && info.usage_limit >= 0.0
        && info.credit_limit.is_finite()
        && info.credit_limit >= 0.0;
    let usage_available = info.current_usage.is_finite()
        && info.current_usage >= 0.0
        && info.current_usage < info.usage_limit;
    let credits_available = info.credit_remaining.is_finite() && info.credit_remaining > 0.0;
    valid_limits
        && (info.usage_limit > 0.0 || info.credit_limit > 0.0)
        && (info.usage_limit == 0.0 || usage_available)
        && (info.credit_limit == 0.0 || credits_available)
}

/// 额度用尽：最近额度快照显示已用尽，或尚无后续恢复证据的 QuotaExceeded。
///
/// An explicit account-error disable reason wins over the quota snapshot: a free account that
/// ran past its limit and was later suspended upstream is an account error, not quota exhausted.
fn is_quota_exhausted(credential: &CredentialStatusItem) -> bool {
    if has_account_error_disable_reason(credential) {
        return false;
    }
    if credential.disabled_reason.as_deref() == Some("QuotaExceeded")
        && !credential_quota_recovered(credential)
    {
        return true;
    }

    credential.account_info.as_ref().is_some_and(|info| {
        (info.usage_limit > 0.0 && info.current_usage >= info.usage_limit)
            || (info.credit_limit > 0.0 && info.credit_remaining <= 0.0)
    })
}

/// 账号异常：账号本身出错（失效、配置无效、暂停/锁定，或认证失败仍未恢复），
/// 不包含额度用尽，也不包含限流、网络、流式等普通失败。
///
/// 只使用结构化信号：`last_error_reason` 是自由文本（可能包含上游响应体），
/// 子串匹配会把 `token_refresh_rate_limited`、`max tokens` 之类误判为账号异常。
fn is_account_error(credential: &CredentialStatusItem) -> bool {
    if has_account_error_disable_reason(credential) {
        return true;
    }
    if is_quota_exhausted(credential) {
        return false;
    }

    // 全局刷新错误与模型成功分别计数，不能用残留健康计数覆盖后来的成功证据。
    credential.last_error_kind.as_deref() == Some("auth")
        && credential.transient_failure_streak > 0
        && !credential_success_after_error(credential)
}

fn is_cooling_account(credential: &CredentialStatusItem) -> bool {
    !credential.disabled
        && credential.cooled_down
        && !is_quota_exhausted(credential)
        && !is_account_error(credential)
}

/// 不可用：已禁用、额度用尽或账号异常。冷却会自行恢复，不算在内。
fn is_unavailable_account(credential: &CredentialStatusItem) -> bool {
    credential.disabled || is_quota_exhausted(credential) || is_account_error(credential)
}

fn credential_success_after_error(credential: &CredentialStatusItem) -> bool {
    credential
        .last_error_at_ms
        .zip(credential.last_used_at.as_deref().and_then(|value| {
            DateTime::parse_from_rfc3339(value)
                .ok()
                .map(|date| date.timestamp_millis())
        }))
        .is_some_and(|(error, success)| success > error)
}

fn credential_health_status(credential: &CredentialStatusItem) -> &'static str {
    if is_account_error(credential) {
        "account_error"
    } else if is_quota_exhausted(credential) {
        "quota_exhausted"
    } else if credential.disabled
        && !credential_quota_recovered(credential)
        && credential
            .disabled_reason
            .as_deref()
            .is_some_and(|reason| !reason.is_empty() && reason != "Manual")
    {
        "unknown"
    } else {
        "normal"
    }
}

fn is_normal_account(credential: &CredentialStatusItem) -> bool {
    credential_health_status(credential) == "normal"
}

fn credential_matches_runtime_status(credential: &CredentialStatusItem, status: &str) -> bool {
    match status {
        "cooling" => credential.cooled_down,
        "rate_limited" => credential.rate_limited,
        "concurrency_full" => {
            credential.max_concurrent_requests > 0
                && credential.in_flight_requests >= credential.max_concurrent_requests
        }
        "probation" => credential.in_probation,
        "proxy_blocked" => matches!(
            credential.effective_proxy_source.as_str(),
            "resource_disabled" | "resource_missing"
        ),
        _ => false,
    }
}

fn credential_filter_facets(
    credentials: &[CredentialStatusItem],
    query: &CredentialListQuery,
) -> super::types::CredentialFacetsResponse {
    let mut enable_query = query.clone();
    enable_query.enabled = None;
    enable_query.status = None;
    let mut health_query = query.clone();
    health_query.status = None;
    let mut reason_query = query.clone();
    reason_query.disabled_reason = None;
    let mut response = super::types::CredentialFacetsResponse::default();
    for credential in credentials {
        if credential_matches_query(credential, &enable_query) {
            response.enable_all += 1;
            if credential.disabled {
                response.disabled += 1;
            } else {
                response.enabled += 1;
            }
        }
        if credential_matches_query(credential, &health_query) {
            response.health_all += 1;
            match credential_health_status(credential) {
                "normal" => response.normal += 1,
                "quota_exhausted" => response.quota_exhausted += 1,
                "account_error" => response.account_error += 1,
                _ => response.unknown += 1,
            }
        }
        if credential_matches_query(credential, &reason_query)
            && let Some(reason) = credential
                .disabled_reason
                .as_deref()
                .filter(|reason| !reason.is_empty())
        {
            *response
                .disabled_reason_counts
                .entry(reason.to_string())
                .or_default() += 1;
        }
    }
    response.health_by_id = credentials
        .iter()
        .filter(|credential| credential_matches_query(credential, query))
        .map(|credential| (credential.id, credential_health_status(credential)))
        .collect();
    response.updated_at = Utc::now().to_rfc3339();
    response
}

fn merge_redis_delete_stats(
    aggregate: &mut RedisPatternDeleteStats,
    current: RedisPatternDeleteStats,
) {
    aggregate.deleted_keys = aggregate.deleted_keys.saturating_add(current.deleted_keys);
    aggregate.scan_calls = aggregate.scan_calls.saturating_add(current.scan_calls);
    aggregate.delete_commands = aggregate
        .delete_commands
        .saturating_add(current.delete_commands);
    aggregate.max_command_keys = aggregate.max_command_keys.max(current.max_command_keys);
    aggregate.scan_passes = aggregate.scan_passes.saturating_add(current.scan_passes);
    aggregate.used_del_fallback |= current.used_del_fallback;
    aggregate.cancelled |= current.cancelled;
    aggregate.pass_limit_reached |= current.pass_limit_reached;
}

fn extract_model_ids_from_models_response(body: &str) -> Vec<String> {
    let Ok(value) = serde_json::from_str::<Value>(body) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    collect_model_ids_from_value(&value, &mut out);
    out
}

fn collect_model_ids_from_value(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::Array(items) => {
            for item in items {
                collect_model_id_item(item, out);
            }
        }
        Value::Object(map) => {
            for key in ["data", "models", "modelList", "items"] {
                if let Some(items) = map.get(key).and_then(|value| value.as_array()) {
                    for item in items {
                        collect_model_id_item(item, out);
                    }
                }
            }
            if let Some(default_model) = map.get("defaultModel") {
                collect_model_id_item(default_model, out);
            }
        }
        _ => {}
    }
}

fn collect_model_id_item(value: &Value, out: &mut Vec<String>) {
    if let Some(model) = value.as_str() {
        out.push(model.to_string());
        return;
    }
    let Some(map) = value.as_object() else {
        return;
    };
    for key in ["id", "model", "modelId", "model_id"] {
        if let Some(model) = map.get(key).and_then(|value| value.as_str()) {
            out.push(model.to_string());
            return;
        }
    }
}

#[cfg(test)]
#[path = "service_tests.rs"]
pub(super) mod tests;

// ============ 路由场景辅助 ============

/// Runs an admin store future on the current runtime (route scenarios).
pub(super) fn block_on_admin_store_public<T>(
    future: impl std::future::Future<Output = anyhow::Result<T>>,
) -> anyhow::Result<T> {
    block_on_admin_store(future)
}

impl AdminService {
    pub(super) fn route_scenario_store(&self) -> Arc<PostgresStore> {
        self.postgres_store.clone()
    }

    pub(super) fn route_scenario_runtime_config(
        &self,
    ) -> crate::model::config::ExternalPoolsConfig {
        self.token_manager.runtime_config().external_pools
    }

    /// Local accounts as (id, label, route policy). Accounts disabled because their quota ran out
    /// or their credential is no longer usable are left out: a scenario only covers accounts that
    /// can serve again. Manually disabled and failure-disabled accounts are kept.
    pub(super) fn route_scenario_local_accounts(
        &self,
    ) -> Vec<(u64, String, super::route_scenarios::RoutePolicy)> {
        self.token_manager
            .snapshot()
            .entries
            .into_iter()
            .filter(|entry| {
                !(entry.disabled
                    && entry
                        .disabled_reason
                        .as_deref()
                        .is_some_and(route_scenario_disabled_reason_is_unusable))
            })
            .map(|entry| {
                let label = entry
                    .email
                    .clone()
                    .filter(|email| !email.trim().is_empty())
                    .unwrap_or_else(|| format!("账号 #{}", entry.id));
                (
                    entry.id,
                    label,
                    super::route_scenarios::RoutePolicy {
                        route_mode: entry.route_mode,
                        route_rules: entry.route_rules,
                    },
                )
            })
            .collect()
    }

    /// Routes listed on the route policy page: built-in routes, configured path overrides and
    /// registered /dfcache routes.
    pub(super) fn route_scenario_routes(&self) -> Vec<String> {
        let config = self.token_manager.runtime_config();
        let mut routes: std::collections::BTreeSet<String> = ["/v1", "/cc", "/ha", "/na"]
            .into_iter()
            .map(str::to_string)
            .collect();
        let normalize =
            |path: &str| crate::model::config::normalize_route_rules(&[path.to_string()]);
        for path in config
            .cache_policy
            .path_overrides
            .keys()
            .chain(config.reported_usage.path_overrides.keys())
            .chain(config.prompt_injection.path_overrides.keys())
            .chain(config.route_features.path_overrides.keys())
            .chain(config.defined_cache_routes.iter())
        {
            routes.extend(
                normalize(path)
                    .into_iter()
                    .filter(|route| route != "*" && route != "/"),
            );
        }
        routes.into_iter().collect()
    }

    pub(super) fn route_scenario_active_id(&self) -> Option<u64> {
        self.token_manager.runtime_config().active_route_scenario_id
    }

    pub(super) fn set_route_scenario_active_id(&self, id: Option<u64>) {
        if let Err(err) = self
            .token_manager
            .update_runtime_config(|config| config.active_route_scenario_id = id)
        {
            tracing::warn!(error = %err, "记录当前路由场景失败");
        }
    }

    /// Writes the local and external pool-wide route policies in one runtime config update.
    pub(super) fn set_pool_route_policies(
        &self,
        local: &super::route_scenarios::RoutePolicy,
        external: &super::route_scenarios::RoutePolicy,
    ) -> Result<(), AdminServiceError> {
        self.token_manager
            .try_update_runtime_config(|config| {
                let pools = &mut config.external_pools;
                pools.local_pool_route_mode = local.route_mode;
                pools.local_pool_route_rules = local.route_rules.clone();
                pools.external_pool_route_mode = external.route_mode;
                pools.external_pool_route_rules = external.route_rules.clone();
                validate_external_pools_config(pools)
                    .map_err(AdminServiceError::InvalidCredential)?;
                Ok(())
            })
            .map_err(map_runtime_config_error)?;
        self.external_pool_manager
            .invalidate_external_pool_policy_state();
        self.invalidate_admin_cache_pattern("admin_cache:external_pools:*");
        Ok(())
    }

    pub(super) fn route_scenario_audit(
        &self,
        action: &'static str,
        id: u64,
        detail: serde_json::Value,
    ) {
        self.audit(
            action,
            "route_scenario",
            Some(id.to_string()),
            true,
            None,
            detail,
        );
    }
}

fn block_on_admin_store<T>(
    future: impl std::future::Future<Output = anyhow::Result<T>>,
) -> anyhow::Result<T> {
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        tokio::task::block_in_place(|| handle.block_on(future))
    } else {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(future)
    }
}

// Seams for the account inventory (`inventory.rs`). The inventory keeps its own table and worker;
// it only borrows the shared pool, runtime config, proxy snapshot and the pool import below.
impl AdminService {
    pub(super) fn inventory_pool(&self) -> sqlx::PgPool {
        self.postgres_store.pool().clone()
    }

    pub(super) fn inventory_postgres(&self) -> Arc<PostgresStore> {
        self.postgres_store.clone()
    }

    pub(super) fn inventory_token_manager(&self) -> Arc<MultiTokenManager> {
        self.token_manager.clone()
    }

    pub(super) fn inventory_runtime_config(&self) -> crate::model::config::Config {
        self.token_manager.runtime_config()
    }

    /// Same parsing and normalisation as the pool import.
    pub(super) fn inventory_credential_from_request(
        &self,
        req: AddCredentialRequest,
    ) -> Result<KiroCredentials, AdminServiceError> {
        self.credential_from_request(req, false)
    }

    /// Every pool account with its quota snapshot, for choosing accounts to move into
    /// the inventory.
    pub(super) fn inventory_credential_items(&self) -> Vec<CredentialStatusItem> {
        self.credential_status_items(CredentialStatusBuildOptions {
            include_account_info: true,
            include_cost_summary: false,
        })
        .7
    }

    /// Removes a pool account after `keep` stored its latest copy in the inventory, with
    /// the clean-up of a delete. The account event records the move, not a deletion reason.
    pub(super) fn remove_credential_into_inventory<T>(
        &self,
        id: u64,
        inventory_id: impl Fn(&T) -> u64,
        keep: impl FnOnce(&KiroCredentials) -> anyhow::Result<T>,
    ) -> Result<T, KeepThenDeleteError<T>> {
        let label = self.token_manager.credential_label_for_audit(id);
        let kept = self
            .token_manager
            .delete_credential_after_keeping(id, keep)?;
        self.clear_removed_credential_caches(id);
        self.audit_account_change(
            "move_credential_to_inventory",
            AccountEventKind::Deleted,
            AccountSource::Local,
            id,
            label,
            "移入库存",
            json!({ "inventoryId": inventory_id(&kept) }),
        );
        Ok(kept)
    }

    /// Delete errors in the admin API's terms (conflict for in-flight requests or a refresh).
    pub(super) fn inventory_delete_error(
        &self,
        error: anyhow::Error,
        id: u64,
    ) -> AdminServiceError {
        self.classify_delete_error(error, id)
    }

    /// The pool import used when an inventory account is pushed.
    pub(super) async fn add_credential_for_inventory(
        &self,
        req: AddCredentialRequest,
        auto_discover_supported_models: bool,
    ) -> Result<u64, AdminServiceError> {
        // Hitting the local refresh admission limit consumes nothing upstream; wait and retry
        // with the same rules the credential info refresh uses.
        let deadline = tokio::time::Instant::now() + CREDENTIAL_INFO_REFRESH_TOTAL_BUDGET;
        let (result, _) = retry_local_rate_limited(deadline, || {
            let req = req.clone();
            async move {
                self.add_credential_with_model_discovery(req, auto_discover_supported_models)
                    .await
            }
        })
        .await;
        result.map(|response| response.credential_id)
    }
}

// Seams for the read-only public pool view (`public_pool.rs`). The view keeps its own router and
// response types; it only borrows the account snapshot, the status rules and the runtime switch.
impl AdminService {
    pub(super) fn public_pool_enabled(&self) -> bool {
        self.token_manager.public_pool_view_enabled()
    }

    pub(super) fn public_pool_free_accounts(&self) -> crate::model::config::PublicPoolFreeAccounts {
        self.token_manager.public_pool_free_accounts()
    }

    pub(super) fn set_public_pool_config(
        &self,
        enabled: bool,
        free_accounts: crate::model::config::PublicPoolFreeAccounts,
    ) -> Result<(), AdminServiceError> {
        self.token_manager
            .update_runtime_config(|config| {
                config.public_pool_view_enabled = enabled;
                config.public_pool_free_accounts = free_accounts;
            })
            .map_err(map_runtime_config_error)?;
        self.audit(
            "set_public_pool_view",
            "runtime_config",
            Some("public_pool_view".to_string()),
            true,
            None,
            json!({ "enabled": enabled, "freeAccounts": free_accounts }),
        );
        Ok(())
    }

    /// Every account with its quota snapshot and usage totals, in the account page's default order.
    pub(super) fn public_pool_credentials(&self) -> Vec<CredentialStatusItem> {
        self.credential_status_items(
            CredentialStatusBuildOptions::WITH_ACCOUNT_INFO_AND_COST_SUMMARY,
        )
        .7
    }

    pub(super) fn public_pool_dispatch_summary(
        &self,
    ) -> crate::kiro::token_manager::ManagerSummarySnapshot {
        self.token_manager.summary_snapshot()
    }

    /// Per-model cooldowns live only in the runtime plane, not on `CredentialStatusItem`.
    pub(super) fn public_pool_cooldowns(
        &self,
        ids: &[u64],
    ) -> HashMap<u64, Vec<CredentialCooldown>> {
        let snapshot = self.token_manager.runtime_snapshot_for_ids(ids);
        // With a forced model mapping the cooldown model is the serving model, which the public
        // view must not reveal; the cooldown still shows, without its model.
        let hide_model = self.token_manager.forced_model_mapping_enabled();
        snapshot
            .entries
            .into_iter()
            .map(|entry| credential_runtime_item_from_snapshot(entry, snapshot.current_id))
            .filter(|item| !item.cooldowns.is_empty())
            .map(|item| {
                let mut cooldowns = item.cooldowns;
                if hide_model {
                    cooldowns
                        .iter_mut()
                        .for_each(|cooldown| cooldown.model = None);
                }
                (item.id, cooldowns)
            })
            .collect()
    }
}

/// The account page's health classification (`account_error`, `quota_exhausted`, `unknown`,
/// `normal`), shared with the inventory move.
/// The pool's subscription tier of a title: `free`, `pro`, `pro_plus`, ... or `unknown`.
pub(super) fn subscription_key_public(title: Option<&str>) -> String {
    subscription_key(title)
}

/// The tier a subscription filter value asks for, as the pool reads it; `None` is no filter.
pub(super) fn subscription_filter_key_public(value: &str) -> Option<String> {
    subscription_filter_key(value)
}

pub(super) fn credential_health_status_public(credential: &CredentialStatusItem) -> &'static str {
    credential_health_status(credential)
}

/// 公开账号池保留单层分类的正常口径，管理页的健康维度独立于启用和运行状态。
pub(super) fn credential_matches_status(credential: &CredentialStatusItem, status: &str) -> bool {
    if status.trim().eq_ignore_ascii_case("normal") {
        return !credential.disabled
            && !credential.cooled_down
            && !credential.rate_limited
            && !is_quota_exhausted(credential)
            && !is_account_error(credential);
    }
    credential_matches_query(
        credential,
        &CredentialListQuery {
            status: Some(status.to_string()),
            ..CredentialListQuery::default()
        },
    )
}

pub(super) fn balance_response_from_usage_public(
    id: u64,
    usage: UsageLimitsResponse,
) -> BalanceResponse {
    balance_response_from_usage(id, usage)
}

pub(super) fn apply_batch_import_defaults_public(
    credential: AddCredentialRequest,
    defaults: &BatchCredentialImportDefaults,
    round_robin_proxy_resource_id: Option<u64>,
) -> AddCredentialRequest {
    apply_batch_import_defaults(credential, defaults, round_robin_proxy_resource_id)
}

/// 劣化分配置的生效值：请求里没给的沿用当前值，非有限数回退到当前值，其余夹到合法区间。
/// 这样一次误填（负数、NaN、比例大于 1）不会把调度弄坏。
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct DegradeSettings {
    pub(super) enabled: bool,
    pub(super) suspend_score: f64,
    pub(super) resume_ratio: f64,
    pub(super) half_life_secs: u64,
    pub(super) success_decay: f64,
    pub(super) probe_percent: u32,
    pub(super) empty_turn_weight: f64,
    pub(super) stream_weight: f64,
}

pub(super) fn resolve_degrade_settings(
    req: &UpdateRuntimeConfigRequest,
    current: &crate::model::config::Config,
) -> DegradeSettings {
    let finite_or =
        |value: Option<f64>, current: f64| value.filter(|v| v.is_finite()).unwrap_or(current);
    DegradeSettings {
        enabled: req
            .credential_degrade_enabled
            .unwrap_or(current.credential_degrade_enabled),
        suspend_score: finite_or(
            req.credential_degrade_suspend_score,
            current.credential_degrade_suspend_score,
        )
        .clamp(0.0, 1000.0),
        resume_ratio: finite_or(
            req.credential_degrade_resume_ratio,
            current.credential_degrade_resume_ratio,
        )
        .clamp(0.0, 1.0),
        half_life_secs: req
            .credential_degrade_half_life_secs
            .unwrap_or(current.credential_degrade_half_life_secs)
            .clamp(1, 86_400),
        success_decay: finite_or(
            req.credential_degrade_success_decay,
            current.credential_degrade_success_decay,
        )
        .clamp(0.0, 1.0),
        probe_percent: req
            .credential_degrade_probe_percent
            .unwrap_or(current.credential_degrade_probe_percent)
            .min(100),
        empty_turn_weight: finite_or(
            req.credential_degrade_empty_turn_weight,
            current.credential_degrade_empty_turn_weight,
        )
        .clamp(0.0, 100.0),
        stream_weight: finite_or(
            req.credential_degrade_stream_weight,
            current.credential_degrade_stream_weight,
        )
        .clamp(0.0, 100.0),
    }
}

/// 空回状态码与重试节奏的生效值：状态码只允许 502/503/529；等待方式只允许
/// none/fixed/exponential；毫秒数与抖动夹到合法区间。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct EmptyTurnSettings {
    pub(super) status_code: u16,
    pub(super) backoff_mode: String,
    pub(super) base_delay_ms: u64,
    pub(super) max_delay_ms: u64,
    pub(super) jitter_percent: u32,
}

pub(super) fn resolve_empty_turn_settings(
    req: &UpdateRuntimeConfigRequest,
    current: &crate::model::config::Config,
) -> EmptyTurnSettings {
    let status_code = req
        .empty_turn_error_status_code
        .unwrap_or(current.empty_turn_error_status_code);
    let status_code = if matches!(status_code, 502 | 503 | 529) {
        status_code
    } else {
        502
    };
    let backoff_mode = req
        .empty_turn_retry_backoff_mode
        .as_deref()
        .unwrap_or(current.empty_turn_retry_backoff_mode.as_str())
        .trim()
        .to_ascii_lowercase();
    let backoff_mode = match backoff_mode.as_str() {
        "fixed" | "exponential" => backoff_mode,
        _ => "none".to_string(),
    };
    EmptyTurnSettings {
        status_code,
        backoff_mode,
        base_delay_ms: req
            .empty_turn_retry_base_delay_ms
            .unwrap_or(current.empty_turn_retry_base_delay_ms)
            .min(10_000),
        max_delay_ms: req
            .empty_turn_retry_max_delay_ms
            .unwrap_or(current.empty_turn_retry_max_delay_ms)
            .min(30_000),
        jitter_percent: req
            .empty_turn_retry_jitter_percent
            .unwrap_or(current.empty_turn_retry_jitter_percent)
            .min(100),
    }
}

#[cfg(test)]
mod model_test_response_parse_tests {
    use super::parse_model_test_response;

    #[test]
    fn parses_responses_sse_text() {
        let body = concat!(
            "event: response.output_text.delta\n",
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"OK\"}\n\n",
            "event: response.completed\n",
            "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\"}}\n\n"
        );
        let text = parse_model_test_response(body.as_bytes(), Some("text/event-stream"))
            .expect("sse parse");
        assert_eq!(text, "OK");
    }

    #[test]
    fn parses_json_text_and_error() {
        let body =
            br#"{"output":[{"type":"message","content":[{"type":"output_text","text":"hello"}]}]}"#;
        let text = parse_model_test_response(body, Some("application/json")).expect("json parse");
        assert_eq!(text, "hello");
        let err = parse_model_test_response(
            br#"{"error":{"message":"invalid profileArn"}}"#,
            Some("application/json"),
        )
        .expect_err("json error");
        assert!(err.to_string().contains("invalid profileArn"));
    }
}
