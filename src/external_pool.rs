use crate::common::upstream_usage::{RawUsageSource, UpstreamUsage};
use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    future::Future,
    path::PathBuf,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use axum::{
    body::Body,
    http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header},
    response::Response,
};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};
use bytes::Bytes;
use chrono::{DateTime, Utc};
use futures::{Stream, StreamExt};
use parking_lot::Mutex as SyncMutex;
use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use tokio::sync::{Mutex as AsyncMutex, Notify, OwnedMutexGuard, OwnedSemaphorePermit, Semaphore};
use tokio::time::{Instant, timeout};

use crate::{
    anthropic::{
        cache::{
            CacheAmplification, CacheSimulation, CacheUsage, RawUsage, ReportedCacheUsagePolicy,
        },
        envelope,
        inference_attempt_budget::{
            InferenceAttemptBudget, InferenceAttemptKind, InferenceAttemptRejection,
        },
        model_capabilities::ModelCapabilitiesCatalog,
        payload_guard::{
            PayloadByteBreakdown, PayloadGuardConfig, PayloadGuardError, PayloadGuardReport,
            breakdown_anthropic_messages_request, guard_anthropic_messages_request_reusing_body,
            sanitize_anthropic_messages_for_external_forwarding,
        },
        payload_guard_runtime::{
            PreparedExternalMessagesPayload, prepare_external_messages_payload,
        },
        pricing::PricingCatalog,
        prompt_cache::{
            KiroRsToolPromptCachePlan, PromptCacheBounds, PromptCacheProfile, PromptCacheScope,
            PromptCacheTracker, StableSegmentPromptCachePlan,
        },
        prompt_cache_creation_control::PromptCacheCreationController,
        request_facts::{
            RawMessagesBodyProbe, deserialize_messages_request_with_probe, probe_raw_messages_body,
            rewrite_raw_top_level_model_with_probe,
        },
        transcript_sanitizer::{
            RESPONSE_PROTOCOL_CONTAMINATION_DETAIL, ToolTranscriptSanitizer,
            collect_known_tool_names_from_request, sanitize_response_content,
        },
        types::MessagesRequest,
        upstream_timeout::UpstreamTimeoutKind,
        usage::{
            ExternalPoolAttempt, ExternalPoolBilling, ExternalPoolUsageSnapshot, UsageLatencyTrace,
            UsagePublicError, UsageRecord, UsageRecordStatus, UsageRouteKind, UsageRouteSubtype,
            UsageSource,
        },
    },
    common::{
        capacity_signal::{CapacitySignal, CapacityWaiter},
        upstream_error::RawUpstreamError,
    },
    http_client::{HttpSendError, response_bytes_with_limit_and_body_timeout},
    kiro::token_manager::storage_task::spawn_critical_storage_task,
    model::config::{
        ExternalPoolCapacityMode, ExternalPoolModelUnavailableCooldownMode, ExternalPoolRouteMode,
        ExternalPoolStreamResponseMode, ExternalPoolsConfig, KiroRsToolCachePolicy,
        ModelMappingRule, PromptCacheCreationControlConfig, PromptCacheSimulationMode,
        PromptCacheStrategyType, ReportedUsageConfig, StableSegmentCachePolicy,
        normalize_route_rules, route_rule_matches,
    },
    model::model_processing::{
        ModelProcessingConfig, ModelProcessingError, ModelProcessingInput, ModelProcessingMode,
        process_model,
    },
    model::model_support::{
        expand_claude_supported_model_variants, normalize_model_id, normalize_supported_models,
    },
    storage::{
        account_events::{
            AccountEvent, AccountSource, external_pool_disable_event, record_account_event,
        },
        postgres::PostgresStore,
        redis_cache::{
            ExternalPoolCoordinatorGuardError, ExternalPoolCoordinatorGuardState,
            ExternalPoolCoordinatorSnapshot, ExternalPoolCoordinatorSnapshotRequest,
            ExternalPoolLeaseAcquireResult as RedisExternalPoolLeaseAcquireResult,
            ExternalPoolLeaseReleaseRequest, ExternalPoolQualityState, RedisStore,
            external_pool_quality_key,
        },
    },
    token,
};

#[path = "external_pool/body_pipeline.rs"]
mod body_pipeline;
#[path = "external_pool/early_commit.rs"]
mod early_commit;
#[path = "external_pool/model_pipeline.rs"]
mod model_pipeline;
#[path = "external_pool/response_model.rs"]
mod response_model;
#[path = "external_pool/retry_pipeline.rs"]
mod retry_pipeline;
#[path = "external_pool/usage_projection.rs"]
mod usage_projection;
#[path = "external_pool/zero_usage_repair.rs"]
mod zero_usage_repair;

use early_commit::EarlyCommitTaskGuard;
pub use early_commit::ExternalEarlyCommitDownstream;
use early_commit::{EarlyCommitResponseReady, EarlyCommitTail, early_commit_response};
use usage_projection::ExternalUsageProjectionContext;

#[cfg(test)]
use crate::anthropic::request_facts::{
    raw_body_probe_invocations_for_current_thread, raw_messages_body_hints,
    rewrite_raw_top_level_model,
};

const DEFAULT_EXTERNAL_POOL_REQUEST_TIMEOUT_SECS: u64 = 180;
const EXTERNAL_POOL_LEASE_TOUCH_INTERVAL_SECS: u64 = 30;
/// Extra pre-output failovers allowed after the shared dispatch deadline has passed.
const EXTERNAL_POOL_PRE_OUTPUT_FAILOVERS_PAST_DEADLINE: u32 = 2;
const EXTERNAL_POOL_LEASE_MAX_AGE_SECS: u64 = DEFAULT_EXTERNAL_POOL_REQUEST_TIMEOUT_SECS * 2;
const EXTERNAL_POOL_LEASE_HEARTBEAT_RETRY_MILLIS: u64 = 250;
const EXTERNAL_POOL_QUEUE_LEASE_SAFETY_MARGIN_SECS: u64 = 60;
const EXTERNAL_POOL_QUEUE_LEASE_RENEW_INTERVAL_MAX_SECS: u64 = 20;
const EXTERNAL_POOL_QUEUE_REDIS_OPERATION_TIMEOUT: Duration = Duration::from_secs(2);
const EXTERNAL_POOL_COORDINATOR_REDIS_OPERATION_TIMEOUT: Duration = Duration::from_secs(2);
const EXTERNAL_POOL_QUEUE_REDIS_RETRY_DELAY: Duration = Duration::from_millis(50);
const EXTERNAL_POOL_RELEASE_FALLBACK_MAX_IN_FLIGHT: usize = 64;
const EXTERNAL_POOL_RELEASE_BATCH_SIZE: usize = 256;
const EXTERNAL_POOL_RELEASE_CAPACITY: usize = 65_536;
const EXTERNAL_POOL_RELEASE_RETRY_MAX_DELAY: Duration = Duration::from_secs(30);
const EXTERNAL_POOL_RETRY_AFTER_MAX_SECS: u64 = 7 * 24 * 60 * 60;
const EXTERNAL_POOL_COORDINATOR_MAX_IN_FLIGHT: usize = 256;
const EXTERNAL_POOL_COORDINATOR_BREAKER_BACKOFF_SECS: [u64; 6] = [1, 2, 4, 8, 16, 30];
const EXTERNAL_POOL_COORDINATOR_RECOVERY_GRACE_SECS: u64 = 35;
const EXTERNAL_POOL_COORDINATOR_RUN_ID_PROBE_INTERVAL_SECS: u64 = 5;
const EXTERNAL_POOL_COORDINATOR_RUNTIME_CONFIG_ID: &str = "external_pool_redis_coordination_epoch";
const EXTERNAL_POOL_COORDINATOR_POSTGRES_LOCK_ID: i64 = 0x4b49_524f_4558_5450;
const EXTERNAL_POOL_USAGE_DEBUG_DEFAULT_DIR: &str = "/tmp/kiro-rs/external-pool-usage-debug";
const EXTERNAL_POOL_USAGE_DEBUG_DEFAULT_MAX_BODY_BYTES: usize = 8 * 1024;
const EXTERNAL_POOL_USAGE_DEBUG_MAX_BODY_BYTES: usize = 1024 * 1024;
const EXTERNAL_POOL_USAGE_DEBUG_DEFAULT_MAX_FILES: u64 = 1_000;
const EXTERNAL_POOL_USAGE_DEBUG_USAGE_SAMPLE_LIMIT: usize = 20;
const EXTERNAL_POOL_USAGE_DEBUG_EVENT_SAMPLE_BYTES: usize = 2 * 1024;
const EXTERNAL_POOL_USAGE_DEBUG_USAGE_JSON_BYTES: usize = 4 * 1024;
static EXTERNAL_POOL_USAGE_DEBUG_WRITE_COUNT: AtomicU64 = AtomicU64::new(0);
const EXTERNAL_POOL_WIRE_DEBUG_DEFAULT_DIR: &str = "/tmp/kiro-rs/external-pool-wire-debug";
const EXTERNAL_POOL_WIRE_DEBUG_DEFAULT_MAX_BODY_BYTES: usize = 8 * 1024;
const EXTERNAL_POOL_WIRE_DEBUG_MAX_BODY_BYTES: usize = 1024 * 1024;
const EXTERNAL_POOL_WIRE_DEBUG_DEFAULT_MAX_FILES: u64 = 1_000;
const EXTERNAL_POOL_WIRE_DEBUG_TEXT_PREVIEW_CHARS: usize = 160;
const EXTERNAL_POOL_WIRE_DEBUG_LAST_MESSAGE_LIMIT: usize = 8;
const EXTERNAL_POOL_WIRE_DEBUG_TEXT_SAMPLE_LIMIT: usize = 4;
const EXTERNAL_POOL_WIRE_DEBUG_USAGE_SAMPLE_LIMIT: usize = 20;
const EXTERNAL_POOL_WIRE_DEBUG_EVENT_SAMPLE_BYTES: usize = 2 * 1024;
static EXTERNAL_POOL_WIRE_DEBUG_WRITE_COUNT: AtomicU64 = AtomicU64::new(0);
#[cfg(test)]
const EXTERNAL_POOL_AVAILABILITY_CACHE_TTL: Duration = Duration::from_millis(250);
const EXTERNAL_POOL_STATIC_SNAPSHOT_FRESH_TTL: Duration = Duration::from_secs(5);
const EXTERNAL_POOL_STATIC_SNAPSHOT_STALE_TTL: Duration = Duration::from_secs(30);
const EXTERNAL_POOL_STATIC_SNAPSHOT_FAILURE_RETRY: Duration = Duration::from_secs(1);
const EXTERNAL_POOL_STATIC_SNAPSHOT_REFRESH_TIMEOUT: Duration = Duration::from_millis(500);
const EXTERNAL_POOL_SELECTION_RUNTIME_SNAPSHOT_TTL: Duration = Duration::from_millis(100);
const EXTERNAL_POOL_SELECTION_POSTGRES_TIMEOUT: Duration = Duration::from_secs(2);
const EXTERNAL_POOL_AUTHORITATIVE_SNAPSHOT_TTL: Duration = Duration::from_millis(250);
const EXTERNAL_POOL_AUTHORITATIVE_SNAPSHOT_STALE_TTL: Duration = Duration::from_secs(30);
const EXTERNAL_POOL_AUTHORITATIVE_SNAPSHOT_FAILURE_RETRY: Duration = Duration::from_millis(100);
const EXTERNAL_POOL_AUTHORITATIVE_SNAPSHOT_WAIT_TIMEOUT: Duration = Duration::from_millis(2_250);
const EXTERNAL_POOL_SELECTION_MAX_IN_FLIGHT: usize = 32;
const EXTERNAL_POOL_SELECTION_BREAKER_BACKOFF_MILLIS: [u64; 4] = [100, 250, 500, 1_000];
const EXTERNAL_POOL_SELECTION_BREAKER_JITTER_PERCENT: u8 = 20;
const EXTERNAL_POOL_SELECTION_RETRY_AFTER: Duration = Duration::from_millis(250);
const EXTERNAL_POOL_DISPATCH_FENCE_TIMEOUT: Duration = Duration::from_millis(500);
const EXTERNAL_POOL_DISPATCH_FENCE_SHARED_WAIT_TIMEOUT: Duration = Duration::from_millis(600);
const EXTERNAL_POOL_LOCAL_MUTATION_AUTHORITATIVE_FRESH_TTL: Duration = Duration::from_secs(5);
const EXTERNAL_POOL_LOCAL_MUTATION_DISPATCH_TRUST_TTL: Duration = Duration::from_secs(30);
const EXTERNAL_POOL_AUTO_DISABLE_REDIS_TIMEOUT: Duration = Duration::from_millis(500);
const EXTERNAL_POOL_AUTO_DISABLE_POSTGRES_TIMEOUT: Duration = Duration::from_millis(500);
const EXTERNAL_POOL_AUTO_DISABLE_TRANSITION_CLAIM_TTL_SECS: usize = 5;
const EXTERNAL_POOL_SUCCESS_RESET_COALESCE_WINDOW: Duration = Duration::from_secs(1);
const EXTERNAL_POOL_SUCCESS_RESET_REDIS_TIMEOUT: Duration = Duration::from_millis(500);
/// 质量样本写入超时。质量数据是调度优化项，写入慢时直接放弃本次样本，
/// 绝不允许拖住后台任务或影响主请求。
const EXTERNAL_POOL_QUALITY_SAMPLE_REDIS_TIMEOUT: Duration = Duration::from_millis(500);
const EXTERNAL_POOL_QUALITY_SAMPLE_MAX_TASKS: usize = 32;
const EXTERNAL_POOL_SUCCESS_RESET_MAX_TASKS: usize = 64;
const EXTERNAL_POOL_SUCCESS_RESET_MAX_TRACKED_POOLS: usize = 4_096;
const EXTERNAL_POOL_TRANSIENT_FAILURE_WINDOW_SECS: usize = 30;
const EXTERNAL_POOL_STATIC_SNAPSHOT_JITTER_PERCENT: u8 = 10;
const MAX_RECORDED_EXTERNAL_ERROR_MESSAGE_BYTES: usize = 8192;
const EXTERNAL_POOL_MAX_SSE_EVENT_BUFFER_BYTES: usize = 1024 * 1024;
const EXTERNAL_POOL_STREAM_KEEPALIVE_INTERVAL_SECS: u64 = 5;
const EXTERNAL_POOL_ERROR_RESPONSE_MAX_BYTES: usize = 1024 * 1024;
const EXTERNAL_POOL_NON_STREAM_RESPONSE_MAX_BYTES: usize = 16 * 1024 * 1024;
const EXTERNAL_POOL_DEFAULT_RESPONSE_BODY_TIMEOUT_SECS: u64 = 180;
const SAFE_EXTERNAL_STREAM_ERROR_EVENT: &str = "external upstream emitted an error event";
const EXTERNAL_STREAM_PRE_OUTPUT_ERROR_EVENT: &str = "stream_pre_output_error_event";
const EXTERNAL_SUCCESS_ERROR_ENVELOPE: &str = "success_error_envelope";
const EXTERNAL_POOL_AUTO_DISABLE_REASONS: &[&str] = &[
    "auth_error",
    "security_lock",
    "quota_exhausted",
    "misconfigured_endpoint",
    "channel_disabled",
];

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ExternalPoolAuthType {
    Bearer,
    XApiKey,
}

impl Default for ExternalPoolAuthType {
    fn default() -> Self {
        Self::Bearer
    }
}

impl ExternalPoolAuthType {
    pub fn parse(value: &str) -> Self {
        Self::parse_known(value).unwrap_or_default()
    }

    pub(crate) fn parse_known(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "bearer" => Some(Self::Bearer),
            "x_api_key" | "x-api-key" | "xapikey" => Some(Self::XApiKey),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Bearer => "bearer",
            Self::XApiKey => "x_api_key",
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum ExternalPoolHeaderProfile {
    #[default]
    Generic,
    AnthropicPassthrough,
    ClaudeCodeMimic,
}

impl ExternalPoolHeaderProfile {
    pub fn parse(value: &str) -> Self {
        Self::parse_known(value).unwrap_or_default()
    }

    pub(crate) fn parse_known(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "generic" | "default" => Some(Self::Generic),
            "anthropic_passthrough" | "anthropic" | "claude_passthrough" => {
                Some(Self::AnthropicPassthrough)
            }
            "claude_code_mimic" | "claude-code-mimic" | "claude_mimic" => {
                Some(Self::ClaudeCodeMimic)
            }
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Generic => "generic",
            Self::AnthropicPassthrough => "anthropic_passthrough",
            Self::ClaudeCodeMimic => "claude_code_mimic",
        }
    }

    fn uses_anthropic_header_policy(self) -> bool {
        matches!(self, Self::AnthropicPassthrough | Self::ClaudeCodeMimic)
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum ExternalPoolWireProfile {
    #[default]
    Default,
    Http1TitleCase,
}

impl ExternalPoolWireProfile {
    pub fn parse(value: &str) -> Self {
        Self::parse_known(value).unwrap_or_default()
    }

    pub(crate) fn parse_known(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "default" | "generic" => Some(Self::Default),
            "http1_title_case" | "http1-title-case" | "claude_code_http1" => {
                Some(Self::Http1TitleCase)
            }
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Http1TitleCase => "http1_title_case",
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum ExternalPoolTlsProfile {
    #[default]
    Default,
    NativeTls,
}

impl ExternalPoolTlsProfile {
    pub fn parse(value: &str) -> Self {
        Self::parse_known(value).unwrap_or_default()
    }

    pub(crate) fn parse_known(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "default" | "rustls" => Some(Self::Default),
            "native_tls" | "native-tls" | "platform_tls" | "platform-tls" => Some(Self::NativeTls),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::NativeTls => "native_tls",
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ExternalPoolUsageProjectionMode {
    PassThrough,
    CurrentPathPolicy,
}

impl Default for ExternalPoolUsageProjectionMode {
    fn default() -> Self {
        Self::PassThrough
    }
}

impl ExternalPoolUsageProjectionMode {
    pub fn parse(value: &str) -> Self {
        Self::parse_known(value).unwrap_or_default()
    }

    pub(crate) fn parse_known(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "pass_through" | "passthrough" => Some(Self::PassThrough),
            "current_path_policy" => Some(Self::CurrentPathPolicy),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::PassThrough => "pass_through",
            Self::CurrentPathPolicy => "current_path_policy",
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ExternalPoolRequestBodyMode {
    Normalized,
    RawPassthrough,
}

impl Default for ExternalPoolRequestBodyMode {
    fn default() -> Self {
        Self::Normalized
    }
}

impl ExternalPoolRequestBodyMode {
    pub fn parse(value: &str) -> Self {
        Self::parse_known(value).unwrap_or_default()
    }

    pub(crate) fn parse_known(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "normalized" => Some(Self::Normalized),
            "raw_passthrough" | "raw" | "passthrough_body" => Some(Self::RawPassthrough),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Normalized => "normalized",
            Self::RawPassthrough => "raw_passthrough",
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ExternalPoolRawModelMode {
    None,
    ProbeOnly,
    RewriteTopLevel,
}

impl Default for ExternalPoolRawModelMode {
    fn default() -> Self {
        Self::None
    }
}

impl ExternalPoolRawModelMode {
    pub fn parse(value: &str) -> Self {
        Self::parse_known(value).unwrap_or_default()
    }

    pub(crate) fn parse_known(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "none" => Some(Self::None),
            "probe_only" | "probe" => Some(Self::ProbeOnly),
            "rewrite_top_level" | "rewrite" | "model_rewrite" => Some(Self::RewriteTopLevel),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::ProbeOnly => "probe_only",
            Self::RewriteTopLevel => "rewrite_top_level",
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ExternalPoolAutoDisablePolicy {
    Inherit,
    Disabled,
    Enabled,
}

impl Default for ExternalPoolAutoDisablePolicy {
    fn default() -> Self {
        Self::Inherit
    }
}

impl ExternalPoolAutoDisablePolicy {
    pub fn parse(value: &str) -> Self {
        Self::parse_known(value).unwrap_or_default()
    }

    pub(crate) fn parse_known(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "inherit" => Some(Self::Inherit),
            "disabled" => Some(Self::Disabled),
            "enabled" => Some(Self::Enabled),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Inherit => "inherit",
            Self::Disabled => "disabled",
            Self::Enabled => "enabled",
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum ExternalPoolStreamRetryMode {
    #[default]
    Inherit,
    Enabled,
    Disabled,
    /// 立即把上游 message_start（usage 清零）和 ping 发给下游；首个内容前出错仍换池重放，
    /// 重放成功时丢弃新一次的 message_start，全部失败时以 SSE error 事件收尾。
    EarlyCommit,
}

impl ExternalPoolStreamRetryMode {
    pub fn parse(value: &str) -> Self {
        Self::parse_known(value).unwrap_or_default()
    }

    pub(crate) fn parse_known(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "inherit" => Some(Self::Inherit),
            "enabled" => Some(Self::Enabled),
            "disabled" => Some(Self::Disabled),
            "early_commit" => Some(Self::EarlyCommit),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Inherit => "inherit",
            Self::Enabled => "enabled",
            Self::Disabled => "disabled",
            Self::EarlyCommit => "early_commit",
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ExternalPoolModelMappingMode {
    Passthrough,
    PassthroughMapping,
    DirectMapping,
    ProcessedMapping,
}

impl Default for ExternalPoolModelMappingMode {
    fn default() -> Self {
        Self::PassthroughMapping
    }
}

impl ExternalPoolModelMappingMode {
    pub(crate) fn requires_mapping(
        self,
        require_match: bool,
        body_mode: ExternalPoolRequestBodyMode,
        raw_model_mode: ExternalPoolRawModelMode,
    ) -> bool {
        require_match
            && self != Self::Passthrough
            && !(body_mode == ExternalPoolRequestBodyMode::RawPassthrough
                && raw_model_mode == ExternalPoolRawModelMode::None)
    }

    pub fn parse(value: &str) -> Self {
        Self::parse_known(value).unwrap_or_default()
    }

    pub(crate) fn parse_known(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "passthrough" | "pass_through" => Some(Self::Passthrough),
            "passthrough_mapping" | "pass_through_mapping" | "passthrough_with_mapping" => {
                Some(Self::PassthroughMapping)
            }
            "direct_mapping" | "direct" => Some(Self::DirectMapping),
            "processed_mapping" | "processed" => Some(Self::ProcessedMapping),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Passthrough => "passthrough",
            Self::PassthroughMapping => "passthrough_mapping",
            Self::DirectMapping => "direct_mapping",
            Self::ProcessedMapping => "processed_mapping",
        }
    }

    fn processing_mode(self) -> ModelProcessingMode {
        match self {
            Self::Passthrough => ModelProcessingMode::Passthrough,
            Self::PassthroughMapping => ModelProcessingMode::PassthroughMapping,
            Self::DirectMapping => ModelProcessingMode::MappingThenProcessed,
            Self::ProcessedMapping => ModelProcessingMode::ProcessedThenMapping,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalPool {
    pub id: u64,
    /// Monotonic PostgreSQL row revision used to fence selection-to-send races.
    #[serde(default = "default_external_pool_revision")]
    pub revision: u64,
    pub name: String,
    pub base_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub masked_api_key: Option<String>,
    pub auth_type: ExternalPoolAuthType,
    #[serde(default)]
    pub header_profile: ExternalPoolHeaderProfile,
    #[serde(default)]
    pub append_beta_query: bool,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub header_overrides: HashMap<String, String>,
    #[serde(default)]
    pub wire_profile: ExternalPoolWireProfile,
    #[serde(default)]
    pub tls_profile: ExternalPoolTlsProfile,
    pub enabled: bool,
    pub priority: i32,
    pub max_concurrent_requests: u32,
    pub usage_projection_mode: ExternalPoolUsageProjectionMode,
    #[serde(default)]
    pub raw_usage_source: RawUsageSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream_response_mode: Option<ExternalPoolStreamResponseMode>,
    #[serde(default)]
    pub request_body_mode: ExternalPoolRequestBodyMode,
    #[serde(default)]
    pub raw_model_mode: ExternalPoolRawModelMode,
    pub auto_disable_policy: ExternalPoolAutoDisablePolicy,
    #[serde(default)]
    pub pre_output_stream_retry_mode: ExternalPoolStreamRetryMode,
    pub auto_disabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_disabled_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_disabled_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_disabled_until: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_disabled_last_error: Option<String>,
    pub preserve_path: bool,
    #[serde(default)]
    pub normalize_model_version_dots: bool,
    #[serde(default)]
    pub model_mapping_mode: ExternalPoolModelMappingMode,
    #[serde(default)]
    pub model_mapping_require_match: bool,
    #[serde(default)]
    pub model_mapping_rules: Vec<ModelMappingRule>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub supported_models: Vec<String>,
    #[serde(default)]
    pub model_filter_mode: crate::model::model_support::ModelFilterMode,
    #[serde(default)]
    pub route_mode: ExternalPoolRouteMode,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub route_rules: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Secret-free, pre-normalized projection used only for cheap routing eligibility checks.
/// Dispatch always reloads an authoritative request-scoped `ExternalPool` from PostgreSQL.
#[derive(Debug, Clone)]
pub(crate) struct ExternalPoolEligibility {
    pub(crate) id: u64,
    pub(crate) enabled: bool,
    pub(crate) auto_disabled: bool,
    pub(crate) auto_disabled_until: Option<DateTime<Utc>>,
    pub(crate) supported_models: Arc<Vec<String>>,
    pub(crate) model_filter_mode: crate::model::model_support::ModelFilterMode,
    pub(crate) model_mapping_mode: ExternalPoolModelMappingMode,
    pub(crate) requires_mapping: bool,
    pub(crate) model_mapping_rules: Arc<Vec<ModelMappingRule>>,
    pub(crate) normalize_model_version_dots: bool,
    pub(crate) route_mode: ExternalPoolRouteMode,
    pub(crate) route_rules: Arc<Vec<String>>,
}

impl ExternalPoolEligibility {
    fn is_auto_disabled_at(&self, now: DateTime<Utc>) -> bool {
        self.auto_disabled
            && self
                .auto_disabled_until
                .map(|until| until > now)
                .unwrap_or(true)
    }
}

fn external_pool_eligibility_from_pool(pool: &ExternalPool) -> ExternalPoolEligibility {
    ExternalPoolEligibility {
        id: pool.id,
        enabled: pool.enabled,
        auto_disabled: pool.auto_disabled,
        auto_disabled_until: pool.auto_disabled_until,
        model_filter_mode: pool.model_filter_mode,
        model_mapping_mode: pool.model_mapping_mode,
        requires_mapping: pool.requires_mapping(),
        model_mapping_rules: Arc::new(pool.model_mapping_rules.clone()),
        normalize_model_version_dots: pool.normalize_model_version_dots,
        supported_models: Arc::new(normalize_supported_models(pool.supported_models.clone())),
        route_mode: pool.route_mode,
        route_rules: Arc::new(normalize_route_rules(&pool.route_rules)),
    }
}

impl ExternalPool {
    fn requires_mapping(&self) -> bool {
        self.model_mapping_mode.requires_mapping(
            self.model_mapping_require_match,
            self.request_body_mode,
            self.raw_model_mode,
        )
    }

    fn preflight_mapping_allowed(
        &self,
        candidates: Option<&[String]>,
        processed: Option<&str>,
    ) -> bool {
        !self.requires_mapping()
            || preflight_mapping_matches(
                self.model_mapping_mode,
                &self.model_mapping_rules,
                candidates,
                processed,
            )
    }

    pub fn is_auto_disabled_now(&self) -> bool {
        if !self.auto_disabled {
            return false;
        }
        self.auto_disabled_until
            .map(|until| until > Utc::now())
            .unwrap_or(true)
    }

    pub(crate) fn masked_for_admin_response(&self) -> Self {
        let mut masked = self.clone();
        if masked.masked_api_key.is_none() {
            masked.masked_api_key = self
                .api_key
                .as_deref()
                .map(mask_external_pool_key)
                .or_else(|| self.masked_api_key.clone());
        }
        masked.api_key = None;
        masked
    }
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(test, derive(Serialize))]
#[serde(rename_all = "camelCase")]
pub struct CreateExternalPoolRequest {
    pub name: String,
    pub base_url: String,
    pub api_key: String,
    #[serde(default)]
    pub auth_type: ExternalPoolAuthType,
    #[serde(default)]
    pub header_profile: ExternalPoolHeaderProfile,
    #[serde(default)]
    pub append_beta_query: bool,
    #[serde(default)]
    pub header_overrides: HashMap<String, String>,
    #[serde(default)]
    pub wire_profile: ExternalPoolWireProfile,
    #[serde(default)]
    pub tls_profile: ExternalPoolTlsProfile,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_priority")]
    pub priority: i32,
    #[serde(default = "default_external_pool_concurrency")]
    pub max_concurrent_requests: u32,
    #[serde(default)]
    pub usage_projection_mode: ExternalPoolUsageProjectionMode,
    #[serde(default)]
    pub raw_usage_source: RawUsageSource,
    #[serde(default)]
    pub stream_response_mode: Option<ExternalPoolStreamResponseMode>,
    #[serde(default)]
    pub request_body_mode: ExternalPoolRequestBodyMode,
    #[serde(default)]
    pub raw_model_mode: ExternalPoolRawModelMode,
    #[serde(default)]
    pub auto_disable_policy: ExternalPoolAutoDisablePolicy,
    #[serde(default)]
    pub pre_output_stream_retry_mode: ExternalPoolStreamRetryMode,
    #[serde(default = "default_true")]
    pub preserve_path: bool,
    #[serde(default)]
    pub normalize_model_version_dots: bool,
    #[serde(default)]
    pub model_mapping_mode: ExternalPoolModelMappingMode,
    #[serde(default)]
    pub model_mapping_require_match: bool,
    #[serde(default)]
    pub model_mapping_rules: Vec<ModelMappingRule>,
    #[serde(default)]
    pub supported_models: Vec<String>,
    #[serde(default)]
    pub model_filter_mode: crate::model::model_support::ModelFilterMode,
    #[serde(default)]
    pub route_mode: ExternalPoolRouteMode,
    #[serde(default)]
    pub route_rules: Vec<String>,
    #[serde(default)]
    pub notes: Option<String>,
}

impl CreateExternalPoolRequest {
    /// A disabled copy of `source`: every setting and the same key. `source` must have been read
    /// unmasked (`None` when it has no key). Runtime state (auto-disable, cooldowns, in-flight
    /// counts, usage history) is keyed by the pool id, so the new row starts without any.
    pub fn copy_of(source: &ExternalPool, name: String) -> Option<Self> {
        let api_key = source.api_key.clone().filter(|key| !key.is_empty())?;
        Some(Self {
            name,
            base_url: source.base_url.clone(),
            api_key,
            auth_type: source.auth_type,
            header_profile: source.header_profile,
            append_beta_query: source.append_beta_query,
            header_overrides: source.header_overrides.clone(),
            wire_profile: source.wire_profile,
            tls_profile: source.tls_profile,
            // Both would spend the same upstream key; the copy is enabled once it is edited.
            enabled: false,
            priority: source.priority,
            max_concurrent_requests: source.max_concurrent_requests,
            usage_projection_mode: source.usage_projection_mode,
            raw_usage_source: source.raw_usage_source,
            stream_response_mode: source.stream_response_mode,
            request_body_mode: source.request_body_mode,
            raw_model_mode: source.raw_model_mode,
            auto_disable_policy: source.auto_disable_policy,
            pre_output_stream_retry_mode: source.pre_output_stream_retry_mode,
            preserve_path: source.preserve_path,
            normalize_model_version_dots: source.normalize_model_version_dots,
            model_mapping_mode: source.model_mapping_mode,
            model_mapping_require_match: source.model_mapping_require_match,
            model_mapping_rules: source.model_mapping_rules.clone(),
            supported_models: source.supported_models.clone(),
            model_filter_mode: source.model_filter_mode,
            route_mode: source.route_mode,
            route_rules: source.route_rules.clone(),
            notes: source.notes.clone(),
        })
    }
}

/// `POST /external-pools/{id}/copy`. Without a name the copy is called "{source} 副本".
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CopyExternalPoolRequest {
    #[serde(default)]
    pub name: Option<String>,
}

const COPY_NAME_SUFFIX: &str = "副本";

/// "{source} 副本", or "{source} 副本 N" with the smallest N not in `taken`. A copy of a copy
/// is numbered from the original name instead of growing another suffix.
pub fn external_pool_copy_name(source: &str, taken: &HashSet<String>) -> String {
    let trimmed = source.trim();
    let root = trimmed
        .rsplit_once(' ')
        .filter(|(_, last)| last.chars().all(|ch| ch.is_ascii_digit()) && !last.is_empty())
        .map_or(trimmed, |(head, _)| head)
        .strip_suffix(COPY_NAME_SUFFIX)
        .map(str::trim_end)
        .filter(|root| !root.is_empty())
        .unwrap_or(trimmed);
    let base = format!("{root} {COPY_NAME_SUFFIX}");
    if !taken.contains(&base) {
        return base;
    }
    (2..)
        .map(|n| format!("{base} {n}"))
        .find(|candidate| !taken.contains(candidate))
        .expect("an unused copy number exists")
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateExternalPoolRequest {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub auth_type: Option<ExternalPoolAuthType>,
    #[serde(default)]
    pub header_profile: Option<ExternalPoolHeaderProfile>,
    #[serde(default)]
    pub append_beta_query: Option<bool>,
    #[serde(default)]
    pub header_overrides: Option<HashMap<String, String>>,
    #[serde(default)]
    pub wire_profile: Option<ExternalPoolWireProfile>,
    #[serde(default)]
    pub tls_profile: Option<ExternalPoolTlsProfile>,
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub priority: Option<i32>,
    #[serde(default)]
    pub max_concurrent_requests: Option<u32>,
    #[serde(default)]
    pub usage_projection_mode: Option<ExternalPoolUsageProjectionMode>,
    #[serde(default)]
    pub raw_usage_source: Option<RawUsageSource>,
    #[serde(
        default,
        deserialize_with = "deserialize_optional_stream_response_mode_update"
    )]
    pub stream_response_mode: Option<Option<ExternalPoolStreamResponseMode>>,
    #[serde(default)]
    pub request_body_mode: Option<ExternalPoolRequestBodyMode>,
    #[serde(default)]
    pub raw_model_mode: Option<ExternalPoolRawModelMode>,
    #[serde(default)]
    pub auto_disable_policy: Option<ExternalPoolAutoDisablePolicy>,
    #[serde(default)]
    pub pre_output_stream_retry_mode: Option<ExternalPoolStreamRetryMode>,
    #[serde(default)]
    pub preserve_path: Option<bool>,
    #[serde(default)]
    pub normalize_model_version_dots: Option<bool>,
    #[serde(default)]
    pub model_mapping_mode: Option<ExternalPoolModelMappingMode>,
    #[serde(default)]
    pub model_mapping_require_match: Option<bool>,
    #[serde(default)]
    pub model_mapping_rules: Option<Vec<ModelMappingRule>>,
    #[serde(default)]
    pub supported_models: Option<Vec<String>>,
    #[serde(default)]
    pub model_filter_mode: Option<crate::model::model_support::ModelFilterMode>,
    #[serde(default)]
    pub route_mode: Option<ExternalPoolRouteMode>,
    #[serde(default)]
    pub route_rules: Option<Vec<String>>,
    #[serde(default)]
    pub notes: Option<String>,
}

fn deserialize_optional_stream_response_mode_update<'de, D>(
    deserializer: D,
) -> Result<Option<Option<ExternalPoolStreamResponseMode>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<ExternalPoolStreamResponseMode>::deserialize(deserializer).map(Some)
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetExternalPoolEnabledRequest {
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalPoolStatus {
    pub pool: ExternalPool,
    pub in_flight: u32,
    pub cooldown_remaining_secs: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cooldown_reason: Option<String>,
    pub transient_failure_streak: u32,
    pub transient_failure_ttl_secs: u64,
    pub dispatchable: bool,
    pub skipped_reason: Option<String>,
    /// 被动质量采样视图；主开关关闭或样本为空时为 `None`。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quality: Option<ExternalPoolQualityView>,
}

/// 管理端展示用的质量状态视图。
///
/// 与内部 `ExternalPoolQualityState` 分离：内部结构用绝对时间戳，
/// 管理端需要的是"还剩多少秒"这类相对量，且不应随内部字段调整而破坏 API。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalPoolQualityView {
    /// 失败率 EWMA，范围 `0.0..=1.0`。
    pub recent_error_rate: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ttft_ewma_ms: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latency_ewma_ms: Option<f64>,
    pub sample_count: u64,
    /// 样本是否已达到参与评分的门槛。
    pub scoring_active: bool,
    /// 是否处于临时避让（降低调度优先级）。
    pub in_probation: bool,
    /// 避让剩余秒数；未避让时为 0。
    pub probation_remaining_secs: u64,
    /// 连续避让层级，用于展示指数退避进展。
    pub probation_level: u32,
    /// 恢复爬坡进度 `0.0..=1.0`；`1.0` 表示已完全恢复。
    pub recovery_progress: f64,
}

impl ExternalPoolQualityView {
    fn from_state(
        quality: &ExternalPoolQualityState,
        config: &ExternalPoolsConfig,
        now_ms: i64,
    ) -> Self {
        let in_probation = quality.is_in_probation(now_ms);
        let probation_remaining_secs = quality
            .probation_until_ms
            .map(|until_ms| until_ms.saturating_sub(now_ms).max(0) as u64 / 1_000)
            .unwrap_or(0);
        let ramp_ms = (config.external_pool_recovery_ramp_secs as i64).saturating_mul(1_000);
        Self {
            recent_error_rate: quality.recent_error_rate,
            ttft_ewma_ms: quality.ttft_ewma_ms,
            latency_ewma_ms: quality.latency_ewma_ms,
            sample_count: quality.sample_count,
            scoring_active: quality.has_enough_samples(config.external_pool_quality_min_samples),
            in_probation,
            probation_remaining_secs,
            probation_level: quality.probation_level,
            recovery_progress: quality.recovery_progress(now_ms, ramp_ms),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalPoolsStatusResponse {
    pub pools: Vec<ExternalPoolStatus>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalPoolTestResponse {
    pub ok: bool,
    pub status: Option<u16>,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response: Option<String>,
}

#[derive(Default)]
pub(crate) struct ExternalRouteRequestPreparationCache {
    normalized_base: OnceLock<Result<Arc<body_pipeline::NormalizedRequestBase>, PayloadGuardError>>,
    raw_projection_payload: OnceLock<Option<Arc<MessagesRequest>>>,
    known_tool_names: OnceLock<Arc<Vec<String>>>,
    usage_projection_template:
        OnceLock<Option<Arc<usage_projection::ExternalUsageProjectionTemplate>>>,
    #[cfg(test)]
    operation_counts: ExternalRequestPreparationOperationCountState,
}

#[cfg(test)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ExternalRequestPreparationOperationCounts {
    pub(crate) raw_payload_parses: u64,
    pub(crate) normalized_base_builds: u64,
    pub(crate) normalized_original_value_parses: u64,
    pub(crate) normalized_json_serializations: u64,
    pub(crate) payload_guard_serializations: u64,
    pub(crate) known_tool_name_builds: u64,
    pub(crate) usage_projection_builds: u64,
}

#[cfg(test)]
#[derive(Default)]
struct ExternalRequestPreparationOperationCountState {
    raw_payload_parses: AtomicU64,
    normalized_base_builds: AtomicU64,
    normalized_original_value_parses: AtomicU64,
    normalized_json_serializations: AtomicU64,
    payload_guard_serializations: AtomicU64,
    known_tool_name_builds: AtomicU64,
    usage_projection_builds: AtomicU64,
}

impl ExternalRouteRequestPreparationCache {
    fn record_raw_payload_parse(&self) {
        #[cfg(test)]
        self.operation_counts
            .raw_payload_parses
            .fetch_add(1, Ordering::Relaxed);
    }

    fn record_normalized_base_build(&self) {
        #[cfg(test)]
        self.operation_counts
            .normalized_base_builds
            .fetch_add(1, Ordering::Relaxed);
    }

    fn record_normalized_original_value_parse(&self) {
        #[cfg(test)]
        self.operation_counts
            .normalized_original_value_parses
            .fetch_add(1, Ordering::Relaxed);
    }

    fn record_normalized_json_serialization(&self) {
        #[cfg(test)]
        self.operation_counts
            .normalized_json_serializations
            .fetch_add(1, Ordering::Relaxed);
    }

    fn record_payload_guard_serializations(&self, count: usize) {
        #[cfg(test)]
        self.operation_counts
            .payload_guard_serializations
            .fetch_add(count as u64, Ordering::Relaxed);
        #[cfg(not(test))]
        let _ = count;
    }

    fn record_known_tool_name_build(&self) {
        #[cfg(test)]
        self.operation_counts
            .known_tool_name_builds
            .fetch_add(1, Ordering::Relaxed);
    }

    fn record_usage_projection_build(&self) {
        #[cfg(test)]
        self.operation_counts
            .usage_projection_builds
            .fetch_add(1, Ordering::Relaxed);
    }

    #[cfg(test)]
    fn operation_counts(&self) -> ExternalRequestPreparationOperationCounts {
        ExternalRequestPreparationOperationCounts {
            raw_payload_parses: self
                .operation_counts
                .raw_payload_parses
                .load(Ordering::Relaxed),
            normalized_base_builds: self
                .operation_counts
                .normalized_base_builds
                .load(Ordering::Relaxed),
            normalized_original_value_parses: self
                .operation_counts
                .normalized_original_value_parses
                .load(Ordering::Relaxed),
            normalized_json_serializations: self
                .operation_counts
                .normalized_json_serializations
                .load(Ordering::Relaxed),
            payload_guard_serializations: self
                .operation_counts
                .payload_guard_serializations
                .load(Ordering::Relaxed),
            known_tool_name_builds: self
                .operation_counts
                .known_tool_name_builds
                .load(Ordering::Relaxed),
            usage_projection_builds: self
                .operation_counts
                .usage_projection_builds
                .load(Ordering::Relaxed),
        }
    }
}

#[derive(Clone)]
pub struct ExternalRouteRequest {
    pub force_hide_thinking: bool,
    /// Frozen, route-resolved opt-in. Raw/normalized retries share the same decision.
    pub(crate) integer_output_constraint_enabled: bool,
    /// Immutable bytes after entry defaults, before compatibility/body transformations.
    pub effective_raw_body: Bytes,
    /// Probe bound to `effective_raw_body`; shared across every failover candidate.
    pub(crate) effective_raw_probe: Option<Arc<RawMessagesBodyProbe>>,
    pub(crate) preparation_cache: Arc<ExternalRouteRequestPreparationCache>,
    /// Mutable working serialization used by normalized/local processing.
    pub raw_body: Bytes,
    pub headers: HeaderMap,
    pub endpoint: String,
    pub payload: Option<MessagesRequest>,
    pub body_mode_filter: Option<ExternalPoolRequestBodyMode>,
    pub model_hint: Option<String>,
    /// 调用方请求体里的原始模型名；返回给调用方的 `model` 一律用它，不暴露映射后或上游实际的模型。
    pub client_model: Option<String>,
    /// 路由缓存策略里的零用量估算规则。
    pub zero_usage_repair: crate::model::config::ZeroUsageRepairPolicy,
    pub stream_hint: Option<bool>,
    pub request_input_tokens: i32,
    pub upstream_model: Option<String>,
    pub model_resolution_source: Option<String>,
    pub model_resolution_note: Option<String>,
    pub route_subtype: UsageRouteSubtype,
    pub fallback_reason: Option<String>,
    pub direct_policy_reason: Option<String>,
    pub local_attempted: bool,
    pub local_preflight: Option<serde_json::Value>,
    pub local_attempts: Vec<crate::kiro::call_trace::KiroCredentialAttempt>,
    pub reported_usage: ReportedUsageConfig,
    pub prompt_cache: Arc<PromptCacheTracker>,
    pub prompt_cache_creation_controller: Arc<PromptCacheCreationController>,
    pub prompt_cache_strategy_type: PromptCacheStrategyType,
    pub prompt_cache_simulation_mode: PromptCacheSimulationMode,
    pub prompt_cache_route_namespace: Option<String>,
    /// Route cache TTL mode for external pools (`cacheTtl.externalPool`).
    pub cache_ttl_mode: crate::model::config::CacheTtlMode,
    pub prompt_cache_target_read_ratio: f64,
    pub prompt_cache_token_scale: f64,
    pub prompt_cache_max_simulated_input_tokens: i32,
    pub prompt_cache_cap_jitter_min_tokens: i32,
    pub prompt_cache_cap_jitter_max_tokens: i32,
    pub prompt_cache_scale_min_input_tokens: i32,
    pub prompt_cache_creation_control: PromptCacheCreationControlConfig,
    pub prompt_cache_bounds: PromptCacheBounds,
    pub kiro_rs_tool_cache_policy: KiroRsToolCachePolicy,
    pub kiro_rs_tool_plus_cache_policy: crate::model::config::KiroRsToolPlusCachePolicy,
    pub stable_segment_cache_policy: StableSegmentCachePolicy,
    /// 路由的 hitShaping 参数；`bounded_high_cache` 外部池投影收口时使用（读取倍数上限、读写最小值）。
    pub cache_hit_shaping_policy: crate::model::config::CacheHitShapingPolicy,
    pub model_capabilities: Arc<ModelCapabilitiesCatalog>,
    pub pricing_catalog: Arc<PricingCatalog>,
    pub request_id: String,
    pub error_id: String,
    pub recorder: Arc<crate::anthropic::usage::UsageRecorder>,
    pub started_at: Instant,
    /// 流式首个语义输出前最多静默保留多久（与本地 `streamPreOutputHoldSecs` 一致，从请求开始计）。
    /// 到期且已缓冲 message_start 时提前提交并开始保活，放弃之后的首输出前换池；None 表示一直保留。
    pub stream_pre_output_hold: Option<Duration>,
    /// 提前提交模式下已打开的下游 SSE 通道。设置后，首个内容前的 message_start（usage 清零）
    /// 和 ping 直接写入通道，换池重放时不再重复发送 message_start。
    pub early_commit: Option<Arc<ExternalEarlyCommitDownstream>>,
    pub first_token_latency_ms: Arc<AtomicU64>,
    pub latency_trace: Arc<ExternalLatencyTraceState>,
    pub payload_breakdown: Option<PayloadByteBreakdown>,
    pub payload_guard_report: Option<PayloadGuardReport>,
    pub payload_guard_external_enabled: bool,
    pub payload_guard_initial_config: PayloadGuardConfig,
    pub payload_guard_retry_config: Option<PayloadGuardConfig>,
    pub inference_attempt_budget: Arc<InferenceAttemptBudget>,
    pub request_api_key_id: Option<String>,
}

/// Owns cancellation before an external response body can install its stream
/// usage guard. The outer guard also covers authoritative snapshot loading;
/// the inner guard adds exact selected-pool and physical-send attribution.
#[derive(Clone)]
struct ExternalCancellationAttribution {
    pool: Option<ExternalPool>,
    pending_selection: bool,
    attempts: Vec<ExternalPoolAttempt>,
    selected_at: Instant,
    sends_before_selection: u32,
}

struct ExternalPreResponseUsageGuard {
    manager: ExternalPoolManager,
    route: Option<ExternalRouteRequest>,
    attribution: Arc<SyncMutex<ExternalCancellationAttribution>>,
}

impl ExternalPreResponseUsageGuard {
    fn new(
        manager: &ExternalPoolManager,
        route: &ExternalRouteRequest,
        attribution: Option<Arc<SyncMutex<ExternalCancellationAttribution>>>,
    ) -> Self {
        Self {
            manager: manager.clone(),
            route: route
                .inference_attempt_budget
                .pool_screening()
                .is_some()
                .then(|| route.clone()),
            attribution: attribution.unwrap_or_else(|| {
                Arc::new(SyncMutex::new(ExternalCancellationAttribution {
                    pool: None,
                    pending_selection: false,
                    attempts: Vec::new(),
                    selected_at: Instant::now(),
                    sends_before_selection: route
                        .inference_attempt_budget
                        .snapshot()
                        .external_attempts,
                }))
            }),
        }
    }
    fn select(&self, pool: &ExternalPool, attempts: &[ExternalPoolAttempt]) {
        let Some(route) = self.route.as_ref() else {
            return;
        };
        let mut state = self.attribution.lock();
        state.pool = Some(pool.clone());
        state.pending_selection = true;
        state.attempts = attempts.to_vec();
        state.selected_at = Instant::now();
        state.sends_before_selection = route.inference_attempt_budget.snapshot().external_attempts;
    }
    fn complete_attempts(&self, attempts: &[ExternalPoolAttempt]) {
        if self.route.is_none() {
            return;
        }
        let mut state = self.attribution.lock();
        state.attempts = attempts.to_vec();
        state.pending_selection = false;
    }
    fn disarm(mut self) {
        self.route = None;
    }
}

impl Drop for ExternalPreResponseUsageGuard {
    fn drop(&mut self) {
        let Some(route) = self.route.as_ref() else {
            return;
        };
        if route.inference_attempt_budget.pool_screening().is_none()
            || route.inference_attempt_budget.has_final_usage()
        {
            return;
        }
        // Front-end cancellation can precede abort-polling the early-commit
        // background task. Both owners must see the same exact attribution.
        let mut state = self.attribution.lock().clone();
        if state.pending_selection
            && let Some(pool) = state.pool.as_ref()
        {
            let sent = route.inference_attempt_budget.snapshot().external_attempts
                > state.sends_before_selection;
            state.attempts.push(ExternalPoolAttempt {
                attempt: state.attempts.len().saturating_add(1) as u32,
                pool_id: pool.id,
                pool_name: pool.name.clone(),
                outbound_model: None,
                status: None,
                action: if sent {
                    "client_dropped"
                } else {
                    "selected_not_sent"
                }
                .into(),
                duration_ms: state.selected_at.elapsed().as_millis() as u64,
                error_type: Some("client_dropped".into()),
                error_message: Some("Client disconnected before an external response".into()),
                raw_upstream_error: None,
            });
        }
        self.manager
            .record_external_client_dropped(route, state.pool.as_ref(), state.attempts);
    }
}

fn route_allows_degraded_fallback_local_lease(route: &ExternalRouteRequest) -> bool {
    matches!(
        route.route_subtype,
        UsageRouteSubtype::ExternalFallbackPreflight
            | UsageRouteSubtype::ExternalFallbackAfterLocalAttempts
    ) && route.fallback_reason.as_deref() == Some("local_scheduler_redis_degraded")
}

impl ExternalRouteRequest {
    fn payload(&self) -> Option<&MessagesRequest> {
        self.payload.as_ref()
    }

    fn is_stream(&self) -> bool {
        self.payload
            .as_ref()
            .map(|payload| payload.stream)
            .or(self.stream_hint)
            .unwrap_or(false)
    }

    fn requested_model(&self) -> String {
        self.payload
            .as_ref()
            .map(|payload| payload.model.clone())
            .or_else(|| self.model_hint.clone())
            .unwrap_or_else(|| "unknown".to_string())
    }

    fn model_candidates_for_support(&self) -> [Option<&str>; 4] {
        [
            self.payload.as_ref().map(|payload| payload.model.as_str()),
            self.model_hint.as_deref(),
            (matches!(
                self.model_resolution_source.as_deref(),
                Some("alias" | "family_normalized")
            ))
            .then_some(self.upstream_model.as_deref())
            .flatten(),
            None,
        ]
    }

    fn model_cooldown_candidates(&self) -> Vec<String> {
        let mut out = Vec::new();
        for model in [
            self.payload.as_ref().map(|payload| payload.model.as_str()),
            self.model_hint.as_deref(),
            self.upstream_model.as_deref(),
        ]
        .into_iter()
        .flatten()
        {
            if let Some(normalized) = normalize_external_pool_model_cooldown_key_model(model)
                .filter(|normalized| !out.iter().any(|existing| existing == normalized))
            {
                out.push(normalized);
            }
        }
        out
    }

    fn requested_max_tokens(&self) -> Option<i32> {
        if let Some(max_tokens) = self
            .payload
            .as_ref()
            .and_then(|payload| (payload.max_tokens > 0).then_some(payload.max_tokens))
        {
            return Some(max_tokens);
        }

        requested_max_tokens_from_raw_body(&self.effective_raw_body).or_else(|| {
            if self.raw_body == self.effective_raw_body {
                None
            } else {
                requested_max_tokens_from_raw_body(&self.raw_body)
            }
        })
    }

    fn stable_conversation_id(&self) -> Option<String> {
        self.payload
            .as_ref()
            .and_then(crate::anthropic::converter::extract_stable_conversation_id)
    }

    fn reset_preparation_cache(&mut self) {
        self.preparation_cache = Arc::new(ExternalRouteRequestPreparationCache::default());
    }

    #[cfg(test)]
    fn preparation_operation_counts(&self) -> ExternalRequestPreparationOperationCounts {
        self.preparation_cache.operation_counts()
    }
}

fn external_route_raw_projection_payload(
    route: &ExternalRouteRequest,
) -> Option<Arc<MessagesRequest>> {
    route
        .preparation_cache
        .raw_projection_payload
        .get_or_init(|| {
            let probe = route
                .effective_raw_probe
                .as_deref()
                .filter(|probe| probe.matches_body(&route.effective_raw_body))?;
            route.preparation_cache.record_raw_payload_parse();
            deserialize_messages_request_with_probe(&route.effective_raw_body, probe)
                .ok()
                .map(Arc::new)
        })
        .clone()
}

fn requested_max_tokens_from_raw_body(body: &Bytes) -> Option<i32> {
    if body.is_empty() {
        return None;
    }
    serde_json::from_slice::<serde_json::Value>(body)
        .ok()
        .and_then(|value| value.get("max_tokens").and_then(|value| value.as_i64()))
        .filter(|value| *value > 0 && *value <= i32::MAX as i64)
        .map(|value| value as i32)
}

#[derive(Debug, Default)]
pub struct ExternalLatencyTraceState {
    upstream_header_ms: AtomicU64,
    downstream_first_byte_ms: AtomicU64,
    first_upstream_chunk_ms: AtomicU64,
    first_output_delta_ms: AtomicU64,
    stream_gap_to_first_output_ms: AtomicU64,
    chunks_before_first_output: AtomicU64,
    events_before_first_output: AtomicU64,
}

impl ExternalLatencyTraceState {
    fn elapsed_ms(started_at: Instant) -> u64 {
        started_at.elapsed().as_millis().max(1) as u64
    }

    fn store_once(field: &AtomicU64, value: u64) {
        if field.load(Ordering::Relaxed) > 0 {
            return;
        }
        let _ = field.compare_exchange(0, value, Ordering::AcqRel, Ordering::Acquire);
    }

    fn mark_upstream_header(&self, started_at: Instant) {
        Self::store_once(&self.upstream_header_ms, Self::elapsed_ms(started_at));
    }

    fn mark_downstream_first_byte(&self, started_at: Instant) {
        Self::store_once(&self.downstream_first_byte_ms, Self::elapsed_ms(started_at));
    }

    fn mark_first_upstream_chunk(&self, started_at: Instant) {
        Self::store_once(&self.first_upstream_chunk_ms, Self::elapsed_ms(started_at));
    }

    fn mark_first_output(&self, elapsed_ms: u64, chunks_before: u32, events_before: u32) {
        Self::store_once(&self.first_output_delta_ms, elapsed_ms);
        self.chunks_before_first_output
            .store(chunks_before as u64, Ordering::Release);
        self.events_before_first_output
            .store(events_before as u64, Ordering::Release);
        if let Some(first_chunk_ms) = load_nonzero(&self.first_upstream_chunk_ms) {
            self.stream_gap_to_first_output_ms
                .store(elapsed_ms.saturating_sub(first_chunk_ms), Ordering::Release);
        }
    }

    fn snapshot(&self) -> Option<UsageLatencyTrace> {
        let first_output_delta_ms = load_nonzero(&self.first_output_delta_ms);
        let trace = UsageLatencyTrace {
            inference_attempts: None,
            auxiliary_attempts: None,
            capacity_weight_units: None,
            estimated_input_tokens: None,
            payload_guard_ms: None,
            upstream_header_ms: load_nonzero(&self.upstream_header_ms),
            credential_dispatch_elapsed_ms: None,
            upstream_header_wait_ms: None,
            downstream_first_byte_ms: load_nonzero(&self.downstream_first_byte_ms),
            first_upstream_chunk_ms: load_nonzero(&self.first_upstream_chunk_ms),
            first_output_delta_ms,
            first_thinking_delta_ms: None,
            first_visible_text_delta_ms: None,
            stream_gap_to_first_output_ms: load_nonzero(&self.stream_gap_to_first_output_ms),
            chunks_before_first_output: first_output_delta_ms
                .map(|_| self.chunks_before_first_output.load(Ordering::Acquire) as u32),
            events_before_first_output: first_output_delta_ms
                .map(|_| self.events_before_first_output.load(Ordering::Acquire) as u32),
            upstream_bytes_before_first_output: None,
            upstream_frames_before_first_output: None,
            upstream_events_before_first_output: None,
            upstream_frames_without_downstream_events_before_first_output: None,
            upstream_pending_chunks_before_first_output: None,
            upstream_frame_decode_errors_before_first_output: None,
            upstream_event_parse_errors_before_first_output: None,
            upstream_event_types_before_first_output: None,
            stream_retry_attempts: None,
            stream_retry_reasons: None,
            stream_retry_dispatch_failures: None,
            client_dropped_ms: None,
            terminal_reason: None,
            upstream_message_status: None,
            saw_upstream_completed: None,
            stop_reason_source: None,
            suspected_intent_preamble_end_turn: None,
            intent_preamble_risk: None,
            suspected_tool_context_leak_end_turn: None,
            tool_context_leak_markers: None,
            suppressed_tool_context_leak_blocks: None,
            suppressed_tool_context_leak_chars: None,
            suppressed_tool_context_leak_kinds: None,
            assistant_tail_intent_hint: None,
            end_turn_anomaly_reason: None,
            end_turn_anomaly_risk: None,
            upstream_eof_without_completed: None,
            last_upstream_event_type: None,
            last_upstream_events: None,
            saw_upstream_assistant_response: None,
            saw_upstream_tool_use: None,
            saw_upstream_metadata: None,
            last_assistant_content_chars: None,
            filtered_trivial_text_blocks: None,
            filtered_trivial_text_chars: None,
            tool_choice_violation: None,
            dropped_tool_uses: None,
            websearch_mode: None,
            web_search_requests: None,
        };
        (!trace.is_empty()).then_some(trace)
    }
}

fn load_nonzero(value: &AtomicU64) -> Option<u64> {
    let value = value.load(Ordering::Acquire);
    (value > 0).then_some(value)
}

fn external_pool_coordination_monotonic_ms() -> u64 {
    static STARTED_AT: OnceLock<Instant> = OnceLock::new();
    STARTED_AT
        .get_or_init(Instant::now)
        .elapsed()
        .as_millis()
        .min(u64::MAX as u128) as u64
}

fn external_dispatch_deadline(
    route: &ExternalRouteRequest,
    config: &ExternalPoolsConfig,
) -> Option<Instant> {
    let timeout_secs = if route.is_stream() {
        config
            .external_pool_stream_request_timeout_secs
            .max(config.external_pool_request_timeout_secs)
    } else {
        config.external_pool_request_timeout_secs
    };
    let configured =
        (timeout_secs > 0).then(|| route.started_at + Duration::from_secs(timeout_secs));
    let shared = route
        .inference_attempt_budget
        .dispatch_deadline()
        .map(Instant::from_std);
    match (configured, shared) {
        (Some(configured), Some(shared)) => Some(configured.min(shared)),
        (Some(configured), None) => Some(configured),
        (None, Some(shared)) => Some(shared),
        (None, None) => None,
    }
}

/// 非流式请求自身的超时预算：从请求开始算 `externalPoolRequestTimeoutSecs`，换池重试共用这一个预算。
///
/// 共享调度截止时间（`credentialDispatchMaxWaitSecs`，默认 30 秒）只约束排队和换池前的等待，
/// 不参与这里的计算；否则请求发出后会在 30 秒处被切断，慢但正常的非流式响应永远拿不到。
fn external_non_stream_request_remaining(
    route: &ExternalRouteRequest,
    config: &ExternalPoolsConfig,
) -> Option<Duration> {
    (!route.is_stream() && config.external_pool_request_timeout_secs > 0)
        .then(|| route.started_at + Duration::from_secs(config.external_pool_request_timeout_secs))
        .map(|deadline| deadline.saturating_duration_since(Instant::now()))
        .filter(|duration| !duration.is_zero())
}

fn external_request_send_timeout(
    route: &ExternalRouteRequest,
    config: &ExternalPoolsConfig,
) -> Option<Duration> {
    let configured = if route.is_stream() {
        (config.external_pool_stream_request_timeout_secs > 0)
            .then(|| Duration::from_secs(config.external_pool_stream_request_timeout_secs))
    } else {
        (config.external_pool_request_timeout_secs > 0)
            .then(|| Duration::from_secs(config.external_pool_request_timeout_secs))
    };
    match (
        configured,
        external_non_stream_request_remaining(route, config),
    ) {
        (Some(configured), Some(remaining)) => Some(configured.min(remaining)),
        (configured, remaining) => configured.or(remaining),
    }
}

fn external_response_body_timeout_secs(
    route: &ExternalRouteRequest,
    config: &ExternalPoolsConfig,
) -> u64 {
    let configured = if config.external_pool_request_timeout_secs == 0 {
        EXTERNAL_POOL_DEFAULT_RESPONSE_BODY_TIMEOUT_SECS
    } else {
        config.external_pool_request_timeout_secs
    };
    external_non_stream_request_remaining(route, config)
        .map(|remaining| configured.min(remaining.as_secs().max(1)))
        .unwrap_or(configured)
}

fn external_pool_reqwest_client(
    wire_profile: ExternalPoolWireProfile,
    tls_profile: ExternalPoolTlsProfile,
) -> reqwest::Client {
    let mut builder = reqwest::Client::builder();
    if matches!(wire_profile, ExternalPoolWireProfile::Http1TitleCase) {
        builder = builder.http1_only().http1_title_case_headers();
    }
    if matches!(tls_profile, ExternalPoolTlsProfile::NativeTls) {
        builder = apply_external_pool_native_tls_profile(builder);
    }
    builder.build().unwrap_or_else(|err| {
        tracing::warn!(
            error = %err,
            wire_profile = wire_profile.as_str(),
            tls_profile = tls_profile.as_str(),
            "external pool transport profile client build failed, falling back to default reqwest client"
        );
        reqwest::Client::new()
    })
}

#[cfg(feature = "native-tls")]
fn apply_external_pool_native_tls_profile(
    builder: reqwest::ClientBuilder,
) -> reqwest::ClientBuilder {
    builder.use_native_tls()
}

#[cfg(not(feature = "native-tls"))]
fn apply_external_pool_native_tls_profile(
    builder: reqwest::ClientBuilder,
) -> reqwest::ClientBuilder {
    tracing::warn!(
        "external pool tlsProfile=native_tls requested but binary was built without native-tls feature"
    );
    builder
}

struct ExternalForwardResponse {
    response: Response,
    outbound_model: Option<String>,
    outbound_body: Bytes,
    billing: Option<ExternalPoolBilling>,
    delivery: ExternalDeliverySummary,
    stream_usage_capture: Option<Arc<SyncMutex<ExternalUsageCapture>>>,
    stream_usage_projection: Option<ExternalUsageProjectionContext>,
}

#[derive(Default)]
struct ExternalDeliverySummary {
    empty: bool,
    stop_reason: Option<String>,
    review_reason: Option<&'static str>,
}

impl ExternalDeliverySummary {
    fn from_capture(capture: &ExternalUsageCapture) -> Self {
        Self {
            empty: !capture.delivery.has_answer(),
            stop_reason: capture.downstream_stop_reason.clone(),
            review_reason: capture.review_reason,
        }
    }
}

struct PreparedExternalForwardRequest {
    request: reqwest::RequestBuilder,
    outbound_model: Option<String>,
    outbound_body: Bytes,
    known_tool_names: Arc<Vec<String>>,
    response_body_timeout_secs: u64,
}

struct ExternalStreamUsageRecordContext {
    config: ExternalPoolsConfig,
    route: ExternalRouteRequest,
    pool: ExternalPool,
    attempts: Vec<ExternalPoolAttempt>,
    outbound_model: Option<String>,
    outbound_body: Bytes,
    usage_capture: Option<Arc<SyncMutex<ExternalUsageCapture>>>,
    usage_projection: Option<ExternalUsageProjectionContext>,
}

struct ExternalForwardError {
    err: ExternalPoolError,
    outbound_model: Option<String>,
    attempt_rejection: Option<InferenceAttemptRejection>,
}

impl ExternalForwardError {
    fn new(err: ExternalPoolError, outbound_model: Option<String>) -> Self {
        Self {
            err,
            outbound_model,
            attempt_rejection: None,
        }
    }

    fn dispatch_rejected(
        err: ExternalPoolError,
        outbound_model: Option<String>,
        rejection: InferenceAttemptRejection,
    ) -> Self {
        Self {
            err,
            outbound_model,
            attempt_rejection: Some(rejection),
        }
    }
}

impl From<ExternalPoolError> for ExternalForwardError {
    fn from(err: ExternalPoolError) -> Self {
        Self::new(err, None)
    }
}

/// 提前提交模式下下游客户端已断开：不再换池，也不计入池质量或冷却。
fn external_early_commit_downstream_gone_error(
    outbound_model: Option<String>,
) -> ExternalForwardError {
    ExternalForwardError::new(
        ExternalPoolError {
            status: None,
            message: EXTERNAL_EARLY_COMMIT_CLIENT_GONE_MESSAGE.to_string(),
            retryable: false,
            auto_disable_reason: None,
            cooldown: None,
            protocol_error: Some(EXTERNAL_EARLY_COMMIT_CLIENT_GONE_REASON),
            raw_upstream_error: None,
        },
        outbound_model,
    )
}

const EXTERNAL_EARLY_COMMIT_CLIENT_GONE_REASON: &str = "early_commit_client_gone";
const EXTERNAL_UPSTREAM_RETRY_VETO_REASON: &str = "upstream_retry_veto";
const EXTERNAL_EARLY_COMMIT_CLIENT_GONE_MESSAGE: &str =
    "downstream client disconnected before the external stream produced output";

fn external_pool_lease_lost_forward_error(outbound_model: Option<String>) -> ExternalForwardError {
    ExternalForwardError::new(
        ExternalPoolError {
            status: Some(StatusCode::SERVICE_UNAVAILABLE),
            message: "external pool lease coordination was lost".to_string(),
            retryable: false,
            auto_disable_reason: None,
            cooldown: None,
            protocol_error: None,
            raw_upstream_error: None,
        },
        outbound_model,
    )
}

fn external_response_body_read_error(
    err: HttpSendError,
    status: StatusCode,
    max_bytes: usize,
    outbound_model: Option<String>,
) -> ExternalForwardError {
    let (message, retryable, timed_out) = match err {
        HttpSendError::ResponseBodyTooLarge { .. } => (
            format!("model endpoint response body exceeds {max_bytes} bytes"),
            false,
            false,
        ),
        HttpSendError::ResponseBodyTimeout { timeout_secs } => (
            format!("model endpoint response body timeout after {timeout_secs} seconds"),
            true,
            true,
        ),
        HttpSendError::ResponseHeaderTimeout { timeout_secs } => (
            format!("model endpoint response header timeout after {timeout_secs} seconds"),
            true,
            true,
        ),
        HttpSendError::Request(err) => (
            sanitized_external_network_error("response read failed", &err),
            true,
            err.is_timeout(),
        ),
    };
    ExternalForwardError::new(
        ExternalPoolError {
            status: Some(if timed_out {
                StatusCode::GATEWAY_TIMEOUT
            } else {
                status
            }),
            message,
            retryable,
            auto_disable_reason: None,
            cooldown: None,
            protocol_error: timed_out.then_some("response_timeout"),
            raw_upstream_error: None,
        },
        outbound_model,
    )
}

fn inference_attempt_rejection_reason(rejection: InferenceAttemptRejection) -> &'static str {
    match rejection {
        InferenceAttemptRejection::PolicyBlocked => "request_screening_blocked",
        InferenceAttemptRejection::Exhausted => "inference_attempt_limit",
        InferenceAttemptRejection::ReservedForFallback => "inference_attempt_reserved_for_fallback",
        InferenceAttemptRejection::DownstreamCommitted => "downstream_committed",
    }
}

fn external_attempt_rejection_final_error(
    route: &ExternalRouteRequest,
    attempts: Vec<ExternalPoolAttempt>,
) -> ExternalPoolFinalError {
    ExternalPoolFinalError {
        gateway_retry_stop: None,
        retry_after_secs: None,
        status: StatusCode::SERVICE_UNAVAILABLE,
        response_error_type: "service_unavailable".to_string(),
        route_error_type: "inference_attempt_policy".to_string(),
        message: "The request could not be completed. Please try again shortly.".to_string(),
        error_id: route.error_id.clone(),
        retryable: false,
        attempts,
        pool_id: None,
        pool_name: None,
    }
}

#[derive(Debug, Clone)]
struct ExternalStreamErrorMask {
    request_id: String,
    error_id: String,
    pool_id: u64,
    pool_name: String,
    inference_budget: Option<Arc<InferenceAttemptBudget>>,
}

/// A structured request rejection, separate from optional account/session protection and fees.
/// Callers establish that the JSON came from an upstream error response or SSE error frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ExternalAuthoritativeRefusal;

impl ExternalAuthoritativeRefusal {
    const ROUTE_ERROR: &'static str = "upstream_session_cannot_continue";
    const MESSAGE: &'static str = "The upstream rejected this conversation due to content filtering. The conversation cannot continue (session_cannot_continue).";

    fn from_upstream_error_json(value: &serde_json::Value) -> Option<Self> {
        let error = external_error_fields(value)?;
        (error.get("type").and_then(serde_json::Value::as_str) == Some("content_filtered")
            && error.get("code").and_then(serde_json::Value::as_str)
                == Some("session_cannot_continue"))
        .then_some(Self)
    }

    fn public_error(self, error_id: &str) -> UsagePublicError {
        UsagePublicError {
            status_code: StatusCode::BAD_REQUEST.as_u16(),
            error_type: "invalid_request_error".to_string(),
            message: envelope::public_message_with_error_id(Self::MESSAGE, error_id),
        }
    }

    fn error_value(self, request_id: &str, error_id: &str) -> serde_json::Value {
        let public = self.public_error(error_id);
        json!({
            "type": "error",
            "request_id": request_id,
            "error": {
                "type": public.error_type,
                "code": "session_cannot_continue",
                "source": "upstream",
                "status": public.status_code,
                "message": public.message,
                "tags": ["upstream_error", "upstream:content_filtered", "upstream:session_cannot_continue"]
            }
        })
    }

    fn sse(self, request_id: &str, error_id: &str) -> Vec<u8> {
        let value = self.error_value(request_id, error_id);
        format!("event: error\ndata: {value}\n\n").into_bytes()
    }

    fn upstream_error(self, status: StatusCode, raw: RawUpstreamError) -> ExternalPoolError {
        ExternalPoolError {
            status: Some(status),
            message: Self::MESSAGE.to_string(),
            retryable: false,
            auto_disable_reason: None,
            cooldown: None,
            protocol_error: Some(Self::ROUTE_ERROR),
            raw_upstream_error: Some(raw),
        }
    }

    fn diagnostics(self, error_id: &str, upstream_status: u16) -> UsageErrorDiagnostics {
        UsageErrorDiagnostics {
            status_code: Some(upstream_status),
            source: Some("external_account_stream".to_string()),
            error_id: Some(error_id.to_string()),
            metadata: Some(json!({
                "streamErrorEvent": true,
                "upstreamRequestRefusal": {
                    "code": "session_cannot_continue",
                    "type": "content_filtered",
                    "source": "upstream"
                },
                "upstreamResponseStatus": upstream_status,
                "derivedPublicStatus": StatusCode::BAD_REQUEST.as_u16()
            })),
            public_error: Some(self.public_error(error_id)),
            raw_upstream_error: None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ExternalUpstreamSignal {
    ModelUnavailable,
    RateLimit,
}

impl ExternalUpstreamSignal {
    fn from_error_json(value: &serde_json::Value) -> Option<Self> {
        let error = external_error_fields(value)?;
        if external_review_reason(value).is_some() {
            return None;
        }

        let mut signal = None;
        for key in ["code", "type"] {
            let Some(field) = error.get(key).filter(|field| !field.is_null()) else {
                continue;
            };
            let current = match field.as_str()?.trim().to_ascii_lowercase().as_str() {
                "model_not_found"
                | "model_unavailable"
                | "model_not_available"
                | "unsupported_model" => Self::ModelUnavailable,
                "rate_limit_error"
                | "rate_limit_exceeded"
                | "rate_limit"
                | "service_request_rate_exceeded"
                | "too_many_requests" => Self::RateLimit,
                "api_error" if key == "type" => continue,
                "not_found_error" if key == "type" && anthropic_model_not_found(error) => {
                    Self::ModelUnavailable
                }
                "not_found_error" | "invalid_request_error"
                    if key == "type" && signal == Some(Self::ModelUnavailable) =>
                {
                    continue;
                }
                _ => return None,
            };
            if signal.is_some_and(|previous| previous != current) {
                return None;
            }
            signal = Some(current);
        }
        signal
    }

    fn into_pre_output_error(
        self,
        protocol_error: &'static str,
        retry_after: Option<Duration>,
        config: &ExternalPoolsConfig,
    ) -> ExternalPoolError {
        let mut error = self.into_error(StatusCode::OK, retry_after, config);
        error.protocol_error = Some(protocol_error);
        error
    }

    fn into_error(
        self,
        status: StatusCode,
        retry_after: Option<Duration>,
        config: &ExternalPoolsConfig,
    ) -> ExternalPoolError {
        let (message, cooldown) = match self {
            Self::ModelUnavailable => (
                "external upstream model is unavailable",
                (config.external_pool_model_unavailable_cooldown_mode
                    != ExternalPoolModelUnavailableCooldownMode::Disabled)
                    .then(|| {
                        (
                            external_pool_cooldown_duration(
                                retry_after,
                                config.external_pool_model_unavailable_cooldown_secs,
                            ),
                            "model_unavailable",
                        )
                    }),
            ),
            Self::RateLimit => (
                "external upstream rate limited the request",
                Some((
                    external_pool_cooldown_duration(
                        retry_after,
                        config.external_pool_rate_limit_cooldown_secs,
                    ),
                    "rate_limit",
                )),
            ),
        };
        classified_external_error(status, message, true, None, cooldown)
    }
}

fn external_error_event_before_output(
    event: &[u8],
    route: &ExternalRouteRequest,
    pool: &ExternalPool,
    config: &ExternalPoolsConfig,
    retry_after: Option<Duration>,
    outbound_model: Option<String>,
) -> ExternalForwardError {
    let text = std::str::from_utf8(event).unwrap_or_default();
    let explicit_error = external_sse_event_name(event).as_deref() == Some("error");
    let data_lines = text.lines().filter_map(|line| line.strip_prefix("data:"));
    // Never let one fragment of a multi-line SSE event drive scheduling.
    let single_payload = data_lines.clone().take(2).count() == 1;
    let mut signal = None;
    for data in data_lines {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(data.trim()) else {
            continue;
        };
        if !external_stream_payload_is_error(explicit_error, &value) {
            continue;
        }
        let Some(refusal) = ExternalAuthoritativeRefusal::from_upstream_error_json(&value) else {
            observe_external_review_only(
                &route.inference_attempt_budget,
                &value,
                pool.id,
                &pool.name,
            );
            if single_payload {
                signal = ExternalUpstreamSignal::from_error_json(&value);
            }
            continue;
        };
        // Observe the original upstream JSON once. Public projection never enters fee matching.
        observe_external_policy_fee(&route.inference_attempt_budget, &value, pool.id, &pool.name);
        let raw = RawUpstreamError::from_bytes(
            "external_pool_stream",
            Some(StatusCode::OK.as_u16()),
            Some("text/event-stream"),
            event,
        );
        return ExternalForwardError::new(
            refusal.upstream_error(StatusCode::OK, raw),
            outbound_model,
        );
    }
    tracing::warn!(
        request_id = %route.request_id,
        error_id = %route.error_id,
        pool_id = pool.id,
        pool_name = %pool.name,
        "external pool stream emitted error event before downstream semantic output"
    );
    if let Some(signal) = signal {
        return ExternalForwardError::new(
            signal.into_pre_output_error(
                EXTERNAL_STREAM_PRE_OUTPUT_ERROR_EVENT,
                retry_after,
                config,
            ),
            outbound_model,
        );
    }
    external_pre_output_stream_protocol_error(
        SAFE_EXTERNAL_STREAM_ERROR_EVENT,
        EXTERNAL_STREAM_PRE_OUTPUT_ERROR_EVENT,
        config,
        outbound_model,
    )
}

#[derive(Debug)]
struct ExternalStreamReadError(reqwest::Error);

impl std::fmt::Display for ExternalStreamReadError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "external stream read error: {}", self.0)
    }
}

impl std::error::Error for ExternalStreamReadError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.0)
    }
}

fn external_stream_read_error_detail(error: &(dyn std::error::Error + 'static)) -> Option<String> {
    let mut current = Some(error);
    for _ in 0..16 {
        let error = current?;
        if let Some(read_error) = error.downcast_ref::<ExternalStreamReadError>() {
            return Some(format!("external stream read error: {:?}", read_error.0));
        }
        current = match error.downcast_ref::<std::io::Error>() {
            Some(io_error) => io_error
                .get_ref()
                .map(|inner| inner as &(dyn std::error::Error + 'static)),
            None => error.source(),
        };
    }
    None
}

fn external_stream_read_public_error(request_id: &str) -> UsagePublicError {
    UsagePublicError {
        status_code: StatusCode::SERVICE_UNAVAILABLE.as_u16(),
        error_type: "api_error".to_string(),
        message: envelope::public_message_with_error_id(
            "The upstream connection closed before the response completed. The service is temporarily unavailable; please try again.",
            request_id,
        ),
    }
}

fn external_stream_read_error_value(request_id: &str) -> serde_json::Value {
    let public = external_stream_read_public_error(request_id);
    json!({
        "type": "error",
        "request_id": request_id,
        "error": {
            "type": public.error_type,
            "code": "upstream_stream_read_error",
            "source": "local",
            "status": public.status_code,
            "message": public.message,
            "tags": ["local_transport_error", "local:upstream_stream_read_error"]
        }
    })
}

fn external_stream_read_error_sse(request_id: &str) -> Bytes {
    let payload = external_stream_read_error_value(request_id);
    Bytes::from(format!("event: error\ndata: {payload}\n\n"))
}

fn external_error_fields(
    value: &serde_json::Value,
) -> Option<&serde_json::Map<String, serde_json::Value>> {
    let object = value.as_object()?;
    if object
        .get("type")
        .is_some_and(|kind| kind.as_str() != Some("error"))
        || [
            "content",
            "choices",
            "output",
            "messages",
            "role",
            "completion",
        ]
        .iter()
        .any(|key| object.contains_key(*key))
    {
        return None;
    }
    let error = object.get("error")?.as_object()?;
    if [object.get("source"), error.get("source")]
        .into_iter()
        .flatten()
        .filter_map(serde_json::Value::as_str)
        .any(|source| source.eq_ignore_ascii_case("local"))
    {
        return None;
    }
    Some(error)
}

fn external_review_reason(value: &serde_json::Value) -> Option<&'static str> {
    let error = external_error_fields(value)?;
    ["type", "code", "category"]
        .into_iter()
        .filter_map(|key| error.get(key).and_then(serde_json::Value::as_str))
        .find_map(crate::anthropic::session_protection::review_stop_reason)
}

fn observe_external_review_only(
    budget: &InferenceAttemptBudget,
    value: &serde_json::Value,
    pool_id: u64,
    pool_name: &str,
) {
    if external_error_fields(value).is_none()
        || budget.protection().is_none()
        || budget
            .content_policy(crate::anthropic::pool_screening::PoolSide::External)
            .is_none()
    {
        return;
    }
    let event = crate::kiro::model::events::Event::Exception {
        exception_type: "external_error".into(),
        message: value.to_string(),
    };
    if let Some(metadata) = budget.refusal_metadata(&event) {
        budget.record_external_refusal(&metadata, pool_id, pool_name);
    } else if let Some(reason) = external_review_reason(value) {
        record_external_review_reason(budget, pool_id, pool_name, reason);
    }
}

fn record_external_review_reason(
    budget: &InferenceAttemptBudget,
    pool_id: u64,
    pool_name: &str,
    reason: &'static str,
) {
    budget.record_external_refusal(
        &crate::kiro::model::events::MetadataEvent {
            stop_reason: Some(reason.into()),
            ..Default::default()
        },
        pool_id,
        pool_name,
    );
}

fn observe_external_policy_fee(
    budget: &InferenceAttemptBudget,
    value: &serde_json::Value,
    pool_id: u64,
    pool_name: &str,
) {
    // Fee observation and content policy are independent. Only trusted error
    // envelopes arrive here; assistant text is never a risk-marker source.
    if let Some(fee) = budget.handling_fee() {
        fee.observe_upstream_error_json(value);
    }
    let event = crate::kiro::model::events::Event::Exception {
        exception_type: "external_error".into(),
        message: value.to_string(),
    };
    let metadata = if ExternalAuthoritativeRefusal::from_upstream_error_json(value).is_some() {
        Some(std::borrow::Cow::Owned(
            crate::kiro::model::events::MetadataEvent {
                stop_reason: Some("CONTENT_FILTERED".into()),
                ..Default::default()
            },
        ))
    } else {
        budget.refusal_metadata(&event)
    };
    if let Some(metadata) = metadata {
        budget.observe_classified_external_refusal(&metadata, pool_id, pool_name);
    } else if let Some(reason) = external_review_reason(value) {
        record_external_review_reason(budget, pool_id, pool_name, reason);
    }
}

pub enum ExternalPoolForwardOutcome {
    Response(Response),
    FinalError(ExternalPoolFinalError),
    Control(crate::anthropic::pool_screening::PoolScreeningControl),
}

const NO_AVAILABLE_EXTERNAL_POOL_MESSAGE: &str = "No available external fallback pools";

#[derive(Debug, Clone)]
pub struct ExternalPoolFinalError {
    pub status: StatusCode,
    /// Safe, bounded target-channel wait hint; never contains upstream headers.
    pub retry_after_secs: Option<u64>,
    pub response_error_type: String,
    pub route_error_type: String,
    pub message: String,
    pub error_id: String,
    pub retryable: bool,
    pub(crate) gateway_retry_stop: Option<envelope::GatewayRetryStop>,
    pub attempts: Vec<ExternalPoolAttempt>,
    pub pool_id: Option<u64>,
    pub pool_name: Option<String>,
}

impl ExternalPoolFinalError {
    pub fn is_authoritative_request_refusal(&self) -> bool {
        self.route_error_type == ExternalAuthoritativeRefusal::ROUTE_ERROR
    }

    pub fn public_error(&self) -> UsagePublicError {
        UsagePublicError {
            status_code: self.public_status().as_u16(),
            error_type: self.public_error_type().to_string(),
            message: self.public_message(&self.error_id),
        }
    }

    pub fn into_response(self, request_id: &str) -> Response {
        let public_status = self.public_status();
        let public_error_type = self.public_error_type();
        let message = self.public_message(&self.error_id);
        tracing::warn!(
            request_id,
            error_id = %self.error_id,
            status = self.status.as_u16(),
            public_status = public_status.as_u16(),
            response_error_type = %self.response_error_type,
            public_error_type = public_error_type,
            route_error_type = %self.route_error_type,
            retryable = self.retryable,
            pool_id = ?self.pool_id,
            pool_name = ?self.pool_name,
            attempts = ?self.attempts,
            external_message = %self.message,
            "external pool final error"
        );
        if self.is_authoritative_request_refusal() {
            use axum::response::IntoResponse;
            let mut response = (
                StatusCode::BAD_REQUEST,
                axum::Json(ExternalAuthoritativeRefusal.error_value(request_id, &self.error_id)),
            )
                .into_response();
            envelope::insert_request_id_headers(response.headers_mut(), request_id);
            envelope::insert_should_retry_header(response.headers_mut(), StatusCode::BAD_REQUEST);
            if let Ok(value) = HeaderValue::from_str(&self.error_id) {
                response.headers_mut().insert("x-error-id", value);
            }
            return response;
        }
        if let Some(kind) = self.timeout_kind() {
            let mut response = kind.response(request_id);
            if let Ok(value) = HeaderValue::from_str(&self.error_id) {
                response.headers_mut().insert("x-error-id", value);
            }
            return response;
        }
        if self.route_error_type == "upstream_stream_read_error" {
            use axum::response::IntoResponse;
            let mut response = (
                StatusCode::SERVICE_UNAVAILABLE,
                axum::Json(external_stream_read_error_value(request_id)),
            )
                .into_response();
            envelope::insert_request_id_headers(response.headers_mut(), request_id);
            if let Ok(value) = HeaderValue::from_str(&self.error_id) {
                response.headers_mut().insert("x-error-id", value);
            }
            return response;
        }
        let mut response = envelope::error_response_with_id_and_headers(
            public_status,
            public_error_type,
            message,
            request_id,
            [("x-error-id", self.error_id)],
        );
        if public_status == StatusCode::SERVICE_UNAVAILABLE
            && let Some(scope) = self.gateway_retry_stop
        {
            scope.apply(response.headers_mut());
        }
        if (public_status == StatusCode::TOO_MANY_REQUESTS
            || (public_status == StatusCode::SERVICE_UNAVAILABLE
                && self.gateway_retry_stop == Some(envelope::GatewayRetryStop::Route)))
            && let Some(seconds) = self.retry_after_secs
            && let Ok(value) = HeaderValue::from_str(
                &seconds
                    .clamp(1, EXTERNAL_POOL_RETRY_AFTER_MAX_SECS)
                    .to_string(),
            )
        {
            response.headers_mut().insert(header::RETRY_AFTER, value);
        }
        response
    }

    fn public_status(&self) -> StatusCode {
        if self.is_authoritative_request_refusal() {
            return StatusCode::BAD_REQUEST;
        }
        // A known upstream timeout must remain a gateway timeout. Converting
        // it to 502 makes receiving gateways treat model latency as an ingress
        // transport failure and can quarantine every shared ingress account.
        if matches!(
            self.status,
            StatusCode::REQUEST_TIMEOUT | StatusCode::GATEWAY_TIMEOUT
        ) {
            return StatusCode::GATEWAY_TIMEOUT;
        }
        if self.is_rate_limit() {
            return StatusCode::TOO_MANY_REQUESTS;
        }
        if self.is_public_invalid_request() {
            return StatusCode::BAD_REQUEST;
        }
        if self.status == StatusCode::SERVICE_UNAVAILABLE || self.is_capacity_like() {
            return StatusCode::SERVICE_UNAVAILABLE;
        }
        StatusCode::BAD_GATEWAY
    }

    fn public_error_type(&self) -> &'static str {
        if self.is_authoritative_request_refusal() {
            return "invalid_request_error";
        }
        if self.is_rate_limit() {
            return "rate_limit_error";
        }
        if self.is_public_invalid_request() {
            return "invalid_request_error";
        }
        "api_error"
    }

    fn public_message(&self, external_error_id: &str) -> String {
        let message = if self.is_authoritative_request_refusal() {
            ExternalAuthoritativeRefusal::MESSAGE
        } else if self.route_error_type == "upstream_stream_read_error" {
            "The upstream connection closed before the response completed. The service is temporarily unavailable; please try again."
        } else if let Some(kind) = self.timeout_kind() {
            kind.message()
        } else if self.is_rate_limit() {
            envelope::PUBLIC_RATE_LIMIT_MESSAGE
        } else if self.is_external_image_too_large() {
            envelope::PUBLIC_IMAGE_TOO_LARGE_MESSAGE
        } else if self.is_external_payload_too_large() {
            "prompt is too long: Request input content length exceeded the external upstream threshold. This limit is separate from the model context window. Reduce oversized tools, system prompt, documents, images, tool results, or conversation history and retry."
        } else if self.is_external_context_window_full() {
            "prompt is too long: Context window is full for the external model. Reduce conversation history, system prompt, tools, documents, images, or tool results and retry."
        } else if self.is_public_invalid_request() {
            envelope::PUBLIC_INVALID_REQUEST_MESSAGE
        } else {
            envelope::PUBLIC_TEMPORARY_FAILURE_MESSAGE
        };
        envelope::public_message_with_error_id(message, external_error_id)
    }

    fn timeout_kind(&self) -> Option<UpstreamTimeoutKind> {
        match self.route_error_type.as_str() {
            "first_output_timeout" => Some(UpstreamTimeoutKind::FirstOutput),
            "idle_timeout" => Some(UpstreamTimeoutKind::Idle),
            "response_timeout" => Some(UpstreamTimeoutKind::Response),
            // A literal upstream HTTP 408/504 keeps its actual public status,
            // but must not be relabelled as a locally enforced timer. Only the
            // timer-selected route reason carries source=local.
            _ => None,
        }
    }

    pub fn is_public_invalid_request(&self) -> bool {
        self.status == StatusCode::BAD_REQUEST
            && !self.retryable
            && matches!(
                self.route_error_type.as_str(),
                "bad_request" | "client_error"
            )
    }

    pub fn is_rate_limit(&self) -> bool {
        self.status == StatusCode::TOO_MANY_REQUESTS
            || self.route_error_type == "rate_limit"
            || self
                .message
                .to_ascii_lowercase()
                .contains("too many requests")
            || self
                .message
                .to_ascii_lowercase()
                .contains("service_request_rate_exceeded")
    }

    pub fn is_timeout_like(&self) -> bool {
        let lower = self.message.to_ascii_lowercase();
        self.status == StatusCode::REQUEST_TIMEOUT
            || self.status == StatusCode::GATEWAY_TIMEOUT
            || lower.contains("timeout")
            || lower.contains("timed out")
            || lower.contains("deadline")
    }

    pub fn is_external_image_too_large(&self) -> bool {
        self.status == StatusCode::BAD_REQUEST && self.message == EXTERNAL_IMAGE_TOO_LARGE_MESSAGE
    }

    pub fn is_external_payload_too_large(&self) -> bool {
        if self.status != StatusCode::BAD_REQUEST {
            return false;
        }
        let lower = self.message.to_ascii_lowercase();
        lower.contains("request payload is too large")
            || lower.contains("content length exceeded")
            || lower.contains("content_length_exceeds_threshold")
    }

    pub fn is_external_context_window_full(&self) -> bool {
        if self.status != StatusCode::BAD_REQUEST {
            return false;
        }
        let lower = self.message.to_ascii_lowercase();
        lower.contains("context window is full")
            || lower.contains("prompt is too long")
            || lower.contains("input is too long")
    }

    pub fn is_capacity_like(&self) -> bool {
        matches!(
            self.route_error_type.as_str(),
            "external_pool_capacity_full"
                | "external_pool_queue_full"
                | "external_pool_wait_timeout"
                | "external_pool_cooldown"
                | "external_pool_coordinator_unavailable"
        )
    }
}

#[derive(Debug, Clone, Default)]
struct ExternalUsageCapture {
    delivery: crate::anthropic::response_delivery::Delivery,
    delivery_tracked: bool,
    enforce_delivery_billing: bool,
    upstream_start_usage: Option<serde_json::Value>,
    request_input_tokens: Option<i32>,
    estimated_output_tokens: i32,
    downstream_stop_reason: Option<String>,
    review_reason: Option<&'static str>,
    raw: Option<CacheUsage>,
    upstream_usage: UpstreamUsage,
    shaped: Option<CacheUsage>,
    reported: Option<CacheUsage>,
    projected: bool,
    usage_estimated: bool,
    usage_estimate_reason: Option<String>,
    usage_candidate_path: Option<String>,
    body_usage_projection_applied: bool,
    stream_error_message: Option<String>,
    authoritative_refusal: Option<ExternalAuthoritativeRefusal>,
    local_timeout_kind: Option<UpstreamTimeoutKind>,
    raw_upstream_error: Option<RawUpstreamError>,
    stream_response_mode: Option<ExternalPoolStreamResponseMode>,
    /// 上游 usage 输入或输出为 0 时的估算修复；外部池透传上游 usage 或路由关闭时为 `None`。
    zero_usage_repair: Option<zero_usage_repair::ZeroUsageRepairContext>,
    /// 上游实际返回的模型（改写成调用方模型之前）。
    upstream_response_model: Option<String>,
    debug_stream: ExternalUsageDebugStreamCapture,
    wire_debug: ExternalWireDebugCapture,
}

fn settle_external_non_stream_delivery(
    mut projected: ProjectedNonStreamBody,
) -> ProjectedNonStreamBody {
    let Ok(mut value) = serde_json::from_slice::<serde_json::Value>(&projected.body) else {
        projected.usage_capture.delivery_tracked = true;
        projected.usage_capture.reported = Some(crate::anthropic::response_delivery::zero_usage());
        projected
            .usage_capture
            .raw
            .get_or_insert_with(crate::anthropic::response_delivery::zero_usage);
        return projected;
    };
    let delivery = crate::anthropic::response_delivery::Delivery::from_body(&value);
    projected.usage_capture.delivery = delivery.clone();
    projected.usage_capture.delivery_tracked = true;
    projected
        .usage_capture
        .raw
        .get_or_insert_with(crate::anthropic::response_delivery::zero_usage);
    let abnormal = projected.usage_capture.downstream_stop_reason.as_deref() == Some("refusal");
    if !delivery.has_answer() || abnormal {
        let usage = delivery.settle(
            projected
                .usage_capture
                .reported
                .unwrap_or_else(crate::anthropic::response_delivery::zero_usage),
            abnormal,
        );
        projected.usage_capture.reported = Some(usage);
        for pointer in ["/usage", "/message/usage", "/data/usage", "/response/usage"] {
            if let Some(target) = value.pointer_mut(pointer) {
                *target = usage.to_anthropic_usage_json();
            }
        }
        if let Ok(body) = serde_json::to_vec(&value) {
            projected.body = Bytes::from(body);
        }
    }
    projected
}

fn settle_external_sse_delivery(
    output: &[u8],
    capture: Option<&Arc<SyncMutex<ExternalUsageCapture>>>,
) -> Vec<u8> {
    let Some(capture) = capture else {
        return output.to_vec();
    };
    if !capture.lock().enforce_delivery_billing {
        return output.to_vec();
    }
    let mut out = Vec::with_capacity(output.len());
    let mut offset = 0;
    while let Some((index, delimiter_len)) = find_sse_event_delimiter(&output[offset..]) {
        let end = offset + index + delimiter_len;
        let event = &output[offset..end];
        if let Some(mut value) = external_sse_data_value(event) {
            let mut state = capture.lock();
            state.delivery.observe_value(&value);
            // Some stream modes omit usage capture. Keep review-only hints separate
            // from the stop reason used to settle billing and route a retry.
            if state.review_reason.is_none() {
                state.review_reason = external_review_reason(&value).or_else(|| {
                    external_stop_reason_from_value(&value)
                        .as_deref()
                        .and_then(crate::anthropic::session_protection::review_stop_reason)
                });
            }
            state.delivery_tracked = true;
            if value["type"] == "message_start" {
                state.upstream_start_usage = value.pointer("/message/usage").cloned();
            }
            let abnormal = state.stream_error_message.is_some()
                || state.downstream_stop_reason.as_deref() == Some("refusal");
            if value["type"] == "error" && state.delivery.has_answer() {
                let usage = state.delivery.partial_usage();
                state.reported = Some(usage);
                let settlement = json!({"type":"message_delta","delta":{},"usage":usage.to_anthropic_usage_json()});
                out.extend(format!("event: message_delta\ndata: {settlement}\n\n").as_bytes());
            }
            let initial = value["type"] == "message_start";
            if initial || !state.delivery.has_answer() || abnormal {
                let usage = if initial {
                    crate::anthropic::response_delivery::zero_usage()
                } else {
                    state.delivery.partial_usage()
                };
                let mut changed = false;
                for pointer in [
                    "/usage",
                    "/message/usage",
                    "/delta/usage",
                    "/response/usage",
                ] {
                    if let Some(target) = value.pointer_mut(pointer) {
                        *target = usage.to_anthropic_usage_json();
                        changed = true;
                    }
                }
                if changed && !initial {
                    state.reported = Some(usage);
                }
                if changed {
                    out.extend(rewrite_external_sse_data_value(event, &value));
                } else {
                    out.extend(event);
                }
            } else {
                out.extend(event);
            }
        } else {
            out.extend(event);
        }
        offset = end;
    }
    out.extend(&output[offset..]);
    out
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct ExternalUsageDebugStreamCapture {
    events_seen: u64,
    data_lines_seen: u64,
    done_events_seen: u64,
    json_parse_errors: u64,
    usage_events_seen: u64,
    raw_stream_bytes_seen: u64,
    raw_stream_preview_base64: String,
    raw_stream_preview_utf8: String,
    raw_stream_preview_truncated: bool,
    event_types: BTreeMap<String, u64>,
    usage_paths: BTreeMap<String, u64>,
    raw_usage_event_samples: Vec<ExternalUsageDebugRawEventSample>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ExternalUsageDebugRawEventSample {
    event: Option<String>,
    payload_type: Option<String>,
    raw_event_utf8: String,
    raw_event_base64: String,
    raw_event_truncated: bool,
    usage_candidates: Vec<ExternalUsageDebugUsageCandidate>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ExternalUsageDebugUsageCandidate {
    path: String,
    raw_json: String,
    raw_json_truncated: bool,
    normalized_anthropic_usage: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct ExternalWireDebugCapture {
    raw_upstream_stream: ExternalWireDebugSseCapture,
    processed_downstream_stream: ExternalWireDebugSseCapture,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct ExternalWireDebugSseCapture {
    chunks_seen: u64,
    empty_outputs_seen: u64,
    events_seen: u64,
    data_lines_seen: u64,
    done_events_seen: u64,
    json_parse_errors: u64,
    usage_events_seen: u64,
    bytes_seen: u64,
    preview_base64: String,
    preview_utf8: String,
    preview_truncated: bool,
    event_types: BTreeMap<String, u64>,
    usage_paths: BTreeMap<String, u64>,
    usage_event_samples: Vec<ExternalUsageDebugRawEventSample>,
    semantic: ExternalWireDebugSseSemanticSummary,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct ExternalWireDebugSseSemanticSummary {
    message_start_events: u64,
    message_delta_events: u64,
    message_stop_events: u64,
    content_block_start_events: u64,
    content_block_delta_events: u64,
    content_block_stop_events: u64,
    text_block_start_events: u64,
    text_block_start_chars: u64,
    text_delta_events: u64,
    text_delta_chars: u64,
    thinking_block_start_events: u64,
    thinking_block_start_chars: u64,
    thinking_delta_events: u64,
    thinking_delta_chars: u64,
    redacted_thinking_block_start_events: u64,
    redacted_thinking_block_start_chars: u64,
    signature_delta_events: u64,
    tool_use_block_start_events: u64,
    server_tool_use_block_start_events: u64,
    input_json_delta_events: u64,
    input_json_delta_chars: u64,
    error_events: u64,
    ping_events: u64,
    first_visible_text_event_index: Option<u64>,
    first_semantic_output_event_index: Option<u64>,
    last_stop_reason: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ExternalStreamProcessingPlan {
    response_mode: ExternalPoolStreamResponseMode,
    mask_errors: bool,
    capture_usage: bool,
    usage_debug_enabled: bool,
    usage_debug_max_body_bytes: usize,
    wire_debug_enabled: bool,
    wire_debug_max_body_bytes: usize,
}

impl ExternalStreamProcessingPlan {
    fn from_mode(response_mode: ExternalPoolStreamResponseMode) -> Self {
        match response_mode {
            ExternalPoolStreamResponseMode::EventPassthrough => Self {
                response_mode,
                mask_errors: true,
                capture_usage: true,
                usage_debug_enabled: false,
                usage_debug_max_body_bytes: 0,
                wire_debug_enabled: false,
                wire_debug_max_body_bytes: 0,
            },
        }
    }

    fn for_pool(pool: &ExternalPool, config: &ExternalPoolsConfig) -> Self {
        let mut plan = Self::from_mode(effective_external_pool_stream_response_mode(pool, config));
        if external_pool_usage_debug_enabled(config) {
            plan.usage_debug_enabled = true;
            plan.usage_debug_max_body_bytes = external_pool_usage_debug_max_body_bytes(config);
        }
        if external_pool_wire_debug_enabled(config) {
            plan.wire_debug_enabled = true;
            plan.wire_debug_max_body_bytes = external_pool_wire_debug_max_body_bytes(config);
        }
        plan
    }
}

fn effective_external_pool_stream_response_mode(
    pool: &ExternalPool,
    config: &ExternalPoolsConfig,
) -> ExternalPoolStreamResponseMode {
    pool.stream_response_mode
        .unwrap_or(config.external_pool_stream_response_mode)
}

fn external_pool_usage_debug_enabled(config: &ExternalPoolsConfig) -> bool {
    config.external_pool_usage_debug_enabled && config.external_pool_usage_debug_max_files > 0
}

fn external_pool_usage_debug_dir(config: &ExternalPoolsConfig) -> PathBuf {
    let configured = config.external_pool_usage_debug_dir.trim();
    if configured.is_empty() {
        PathBuf::from(EXTERNAL_POOL_USAGE_DEBUG_DEFAULT_DIR)
    } else {
        PathBuf::from(configured)
    }
}

fn external_pool_usage_debug_max_body_bytes(config: &ExternalPoolsConfig) -> usize {
    let configured = config.external_pool_usage_debug_max_body_bytes as usize;
    if configured == 0 {
        EXTERNAL_POOL_USAGE_DEBUG_DEFAULT_MAX_BODY_BYTES
    } else {
        configured.min(EXTERNAL_POOL_USAGE_DEBUG_MAX_BODY_BYTES)
    }
}

fn external_pool_usage_debug_max_files(config: &ExternalPoolsConfig) -> u64 {
    let configured = config.external_pool_usage_debug_max_files as u64;
    if configured == 0 {
        EXTERNAL_POOL_USAGE_DEBUG_DEFAULT_MAX_FILES
    } else {
        configured
    }
}

fn external_pool_wire_debug_enabled(config: &ExternalPoolsConfig) -> bool {
    config.external_pool_wire_debug_enabled && config.external_pool_wire_debug_max_files > 0
}

fn external_pool_wire_debug_dir(config: &ExternalPoolsConfig) -> PathBuf {
    let configured = config.external_pool_wire_debug_dir.trim();
    if configured.is_empty() {
        PathBuf::from(EXTERNAL_POOL_WIRE_DEBUG_DEFAULT_DIR)
    } else {
        PathBuf::from(configured)
    }
}

fn external_pool_wire_debug_max_body_bytes(config: &ExternalPoolsConfig) -> usize {
    let configured = config.external_pool_wire_debug_max_body_bytes as usize;
    if configured == 0 {
        EXTERNAL_POOL_WIRE_DEBUG_DEFAULT_MAX_BODY_BYTES
    } else {
        configured.min(EXTERNAL_POOL_WIRE_DEBUG_MAX_BODY_BYTES)
    }
}

fn external_pool_wire_debug_max_files(config: &ExternalPoolsConfig) -> u64 {
    let configured = config.external_pool_wire_debug_max_files as u64;
    if configured == 0 {
        EXTERNAL_POOL_WIRE_DEBUG_DEFAULT_MAX_FILES
    } else {
        configured
    }
}

fn spawn_external_pool_usage_debug_write(
    config: &ExternalPoolsConfig,
    route: &ExternalRouteRequest,
    stage: &'static str,
    payload: serde_json::Value,
) {
    if !external_pool_usage_debug_enabled(config) {
        return;
    }
    let max_files = external_pool_usage_debug_max_files(config);
    let sequence = EXTERNAL_POOL_USAGE_DEBUG_WRITE_COUNT.fetch_add(1, Ordering::Relaxed);
    if sequence >= max_files {
        if sequence == max_files {
            tracing::warn!(
                request_id = %route.request_id,
                max_files,
                "external pool usage debug file limit reached"
            );
        }
        return;
    }
    let dir = external_pool_usage_debug_dir(config);
    let request_id = sanitize_usage_debug_filename_part(&route.request_id);
    let timestamp = Utc::now().format("%Y%m%dT%H%M%S%.3fZ").to_string();
    let file_name = format!("{timestamp}-{request_id}-{sequence:06}-{stage}.json");
    let path = dir.join(file_name);
    let request_id_for_log = route.request_id.clone();
    tokio::spawn(async move {
        let result = async {
            tokio::fs::create_dir_all(&dir).await?;
            let body = serde_json::to_vec_pretty(&payload)
                .map_err(|err| std::io::Error::other(err.to_string()))?;
            tokio::fs::write(&path, body).await
        }
        .await;
        if let Err(err) = result {
            tracing::warn!(
                request_id = %request_id_for_log,
                path = %path.display(),
                error = %err,
                "external pool usage debug write failed"
            );
        }
    });
}

fn spawn_external_pool_wire_debug_write(
    config: &ExternalPoolsConfig,
    route: &ExternalRouteRequest,
    stage: &'static str,
    payload: serde_json::Value,
) {
    spawn_external_pool_wire_debug_write_with_id(config, &route.request_id, stage, payload);
}

fn spawn_external_pool_wire_debug_write_with_id(
    config: &ExternalPoolsConfig,
    request_id: &str,
    stage: &'static str,
    payload: serde_json::Value,
) {
    if !external_pool_wire_debug_enabled(config) {
        return;
    }
    let max_files = external_pool_wire_debug_max_files(config);
    let sequence = EXTERNAL_POOL_WIRE_DEBUG_WRITE_COUNT.fetch_add(1, Ordering::Relaxed);
    if sequence >= max_files {
        if sequence == max_files {
            tracing::warn!(
                request_id = %request_id,
                max_files,
                "external pool wire debug file limit reached"
            );
        }
        return;
    }
    let dir = external_pool_wire_debug_dir(config);
    let request_id_part = sanitize_usage_debug_filename_part(request_id);
    let timestamp = Utc::now().format("%Y%m%dT%H%M%S%.3fZ").to_string();
    let file_name = format!("{timestamp}-{request_id_part}-{sequence:06}-{stage}.json");
    let path = dir.join(file_name);
    let request_id_for_log = request_id.to_string();
    tokio::spawn(async move {
        let result = async {
            tokio::fs::create_dir_all(&dir).await?;
            let body = serde_json::to_vec_pretty(&payload)
                .map_err(|err| std::io::Error::other(err.to_string()))?;
            tokio::fs::write(&path, body).await
        }
        .await;
        if let Err(err) = result {
            tracing::warn!(
                request_id = %request_id_for_log,
                path = %path.display(),
                error = %err,
                "external pool wire debug write failed"
            );
        }
    });
}

fn sanitize_usage_debug_filename_part(value: &str) -> String {
    let mut out = String::with_capacity(value.len().min(64));
    for ch in value.chars().take(80) {
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() {
        "request".to_string()
    } else {
        out
    }
}

fn external_pool_usage_debug_route_context(
    route: &ExternalRouteRequest,
    pool: &ExternalPool,
    outbound_model: Option<&str>,
) -> serde_json::Value {
    json!({
        "requestId": route.request_id.as_str(),
        "errorId": route.error_id.as_str(),
        "createdAt": Utc::now().to_rfc3339(),
        "endpoint": route.endpoint.as_str(),
        "stream": route.is_stream(),
        "requestedModel": route.requested_model(),
        "requestedMaxTokens": route.requested_max_tokens(),
        "upstreamModel": route.upstream_model.as_deref(),
        "externalOutboundModel": outbound_model,
        "conversationId": route.stable_conversation_id(),
        "requestApiKeyId": route.request_api_key_id.as_deref(),
        "routeSubtype": route.route_subtype,
        "fallbackReason": route.fallback_reason.as_deref(),
        "directPolicyReason": route.direct_policy_reason.as_deref(),
        "localAttempted": route.local_attempted,
        "requestInputTokens": route.request_input_tokens,
        "pool": {
            "id": pool.id,
            "name": pool.name.as_str(),
            "usageProjectionMode": pool.usage_projection_mode.as_str(),
        },
    })
}

fn external_pool_usage_debug_bytes(value: &[u8], max_bytes: usize) -> serde_json::Value {
    let capped = value.len().min(max_bytes);
    let preview = &value[..capped];
    let mut hasher = Sha256::new();
    hasher.update(value);
    json!({
        "bytes": value.len(),
        "sha256": hex::encode(hasher.finalize()),
        "previewBytes": capped,
        "previewTruncated": value.len() > capped,
        "previewUtf8": String::from_utf8_lossy(preview),
        "previewBase64": BASE64_STANDARD.encode(preview),
    })
}

fn truncate_usage_debug_text(value: &str, max_bytes: usize) -> (String, bool) {
    if value.len() <= max_bytes {
        return (value.to_string(), false);
    }
    let mut end = max_bytes;
    while end > 0 && !value.is_char_boundary(end) {
        end -= 1;
    }
    (value[..end].to_string(), true)
}

fn external_pool_usage_debug_cache_usage(value: Option<CacheUsage>) -> Option<serde_json::Value> {
    value.map(|usage| usage.to_anthropic_usage_json())
}

fn external_pool_usage_debug_capture(capture: &ExternalUsageCapture) -> serde_json::Value {
    json!({
        "requestInputTokens": capture.request_input_tokens,
        "estimatedOutputTokens": capture.estimated_output_tokens,
        "downstreamStopReason": capture.downstream_stop_reason.as_deref(),
        "rawUsage": external_pool_usage_debug_cache_usage(capture.raw),
        "shapedUsage": external_pool_usage_debug_cache_usage(capture.shaped),
        "reportedUsage": external_pool_usage_debug_cache_usage(capture.reported),
        "projected": capture.projected,
        "usageEstimated": capture.usage_estimated,
        "usageEstimateReason": capture.usage_estimate_reason.as_deref(),
        "usageCandidatePath": capture.usage_candidate_path.as_deref(),
        "bodyUsageProjectionApplied": capture.body_usage_projection_applied,
        "streamErrorMessage": capture.stream_error_message.as_deref(),
        "streamResponseMode": capture.stream_response_mode.map(|mode| mode.as_str()),
    })
}

fn external_pool_usage_debug_header_context(headers: &HeaderMap) -> serde_json::Value {
    json!({
        "contentType": headers
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default(),
        "anthropicRequestId": headers
            .get("request-id")
            .or_else(|| headers.get("x-request-id"))
            .or_else(|| headers.get("anthropic-request-id"))
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default(),
    })
}

fn external_pool_wire_debug_route_context(
    route: &ExternalRouteRequest,
    pool: &ExternalPool,
    config: &ExternalPoolsConfig,
    outbound_model: Option<&str>,
) -> serde_json::Value {
    let effective_stream_response_mode = effective_external_pool_stream_response_mode(pool, config);
    let stream_response_mode_source = if pool.stream_response_mode.is_some() {
        "pool"
    } else {
        "global"
    };
    json!({
        "requestId": route.request_id.as_str(),
        "errorId": route.error_id.as_str(),
        "createdAt": Utc::now().to_rfc3339(),
        "endpoint": route.endpoint.as_str(),
        "stream": route.is_stream(),
        "requestedModel": route.requested_model(),
        "requestedMaxTokens": route.requested_max_tokens(),
        "upstreamModel": route.upstream_model.as_deref(),
        "externalOutboundModel": outbound_model,
        "conversationId": route.stable_conversation_id(),
        "requestApiKeyId": route.request_api_key_id.as_deref(),
        "routeSubtype": route.route_subtype,
        "fallbackReason": route.fallback_reason.as_deref(),
        "directPolicyReason": route.direct_policy_reason.as_deref(),
        "localAttempted": route.local_attempted,
        "requestInputTokens": route.request_input_tokens,
        "pool": {
            "id": pool.id,
            "name": pool.name.as_str(),
            "usageProjectionMode": pool.usage_projection_mode.as_str(),
            "requestBodyMode": pool.request_body_mode.as_str(),
            "rawModelMode": pool.raw_model_mode.as_str(),
            "streamResponseMode": effective_stream_response_mode.as_str(),
            "streamResponseModeSource": stream_response_mode_source,
            "preOutputStreamRetryMode": pool.pre_output_stream_retry_mode.as_str(),
            "effectivePreOutputStreamRetryEnabled": effective_external_pool_pre_output_stream_retry_enabled(pool, config),
            "preservePath": pool.preserve_path,
            "normalizeModelVersionDots": pool.normalize_model_version_dots,
            "modelMappingMode": pool.model_mapping_mode.as_str(),
            "modelMappingRequireMatch": pool.model_mapping_require_match,
        },
    })
}

fn external_pool_wire_debug_request_snapshots(
    route: &ExternalRouteRequest,
    max_bytes: usize,
) -> serde_json::Value {
    json!({
        "effectiveRawBody": {
            "body": external_pool_wire_debug_bytes(&route.effective_raw_body, max_bytes),
            "summary": external_pool_wire_debug_request_summary(&route.effective_raw_body),
        },
        "workingRawBody": {
            "body": external_pool_wire_debug_bytes(&route.raw_body, max_bytes),
            "summary": external_pool_wire_debug_request_summary(&route.raw_body),
            "differsFromEffectiveRawBody": route.raw_body.as_ref() != route.effective_raw_body.as_ref(),
        },
    })
}

fn external_pool_wire_debug_bytes(value: &[u8], max_bytes: usize) -> serde_json::Value {
    let capped = value.len().min(max_bytes);
    let preview = &value[..capped];
    let mut hasher = Sha256::new();
    hasher.update(value);
    json!({
        "bytes": value.len(),
        "sha256": hex::encode(hasher.finalize()),
        "previewBytes": capped,
        "previewTruncated": value.len() > capped,
        "previewUtf8": String::from_utf8_lossy(preview),
        "previewBase64": BASE64_STANDARD.encode(preview),
    })
}

fn external_pool_wire_debug_request_summary(body: &[u8]) -> serde_json::Value {
    let mut body_hasher = Sha256::new();
    body_hasher.update(body);
    let body_sha256 = hex::encode(body_hasher.finalize());
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(body) else {
        return json!({
            "parseOk": false,
            "bodyBytes": body.len(),
            "bodySha256": body_sha256,
        });
    };

    let messages = value
        .get("messages")
        .and_then(serde_json::Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let system_items = match value.get("system") {
        Some(serde_json::Value::Array(items)) => items.len(),
        Some(_) => 1,
        None => 0,
    };
    let tool_count = value
        .get("tools")
        .and_then(serde_json::Value::as_array)
        .map(Vec::len)
        .unwrap_or(0);
    let user_message_count = external_pool_wire_debug_message_role_count(messages, "user");
    let assistant_message_count =
        external_pool_wire_debug_message_role_count(messages, "assistant");
    let last_messages_start = messages
        .len()
        .saturating_sub(EXTERNAL_POOL_WIRE_DEBUG_LAST_MESSAGE_LIMIT);
    let last_messages = messages[last_messages_start..]
        .iter()
        .enumerate()
        .map(|(offset, message)| {
            let index = last_messages_start + offset;
            let role = message
                .get("role")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default();
            json!({
                "index": index,
                "role": role,
                "content": external_pool_wire_debug_content_summary(message.get("content")),
            })
        })
        .collect::<Vec<_>>();
    let last_user_content = messages.iter().rev().find_map(|message| {
        (message.get("role").and_then(serde_json::Value::as_str) == Some("user"))
            .then(|| external_pool_wire_debug_content_summary(message.get("content")))
    });

    json!({
        "parseOk": true,
        "bodyBytes": body.len(),
        "bodySha256": body_sha256,
        "model": value.get("model").and_then(serde_json::Value::as_str),
        "stream": value.get("stream").and_then(serde_json::Value::as_bool),
        "maxTokens": value.get("max_tokens").and_then(serde_json::Value::as_i64),
        "systemItems": system_items,
        "toolCount": tool_count,
        "messageCount": messages.len(),
        "userMessageCount": user_message_count,
        "assistantMessageCount": assistant_message_count,
        "lastUserContent": last_user_content,
        "lastMessages": last_messages,
    })
}

fn external_pool_wire_debug_message_role_count(
    messages: &[serde_json::Value],
    role: &str,
) -> usize {
    messages
        .iter()
        .filter(|message| {
            message
                .get("role")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|candidate| candidate == role)
        })
        .count()
}

fn external_pool_wire_debug_response_summary(body: &[u8]) -> serde_json::Value {
    let mut body_hasher = Sha256::new();
    body_hasher.update(body);
    let body_sha256 = hex::encode(body_hasher.finalize());
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(body) else {
        return json!({
            "parseOk": false,
            "bodyBytes": body.len(),
            "bodySha256": body_sha256,
        });
    };
    let content = value
        .get("content")
        .or_else(|| value.pointer("/message/content"));
    json!({
        "parseOk": true,
        "bodyBytes": body.len(),
        "bodySha256": body_sha256,
        "type": value.get("type").and_then(serde_json::Value::as_str),
        "id": value.get("id").and_then(serde_json::Value::as_str),
        "model": value.get("model").and_then(serde_json::Value::as_str),
        "stopReason": external_stop_reason_from_value(&value),
        "content": external_pool_wire_debug_content_summary(content),
        "usageCandidates": collect_external_pool_usage_debug_candidates(&value),
    })
}

fn external_pool_wire_debug_content_summary(
    content: Option<&serde_json::Value>,
) -> serde_json::Value {
    let Some(content) = content else {
        return json!({ "kind": "missing" });
    };
    match content {
        serde_json::Value::String(text) => {
            json!({
                "kind": "string",
                "text": external_pool_wire_debug_text_summary(text),
            })
        }
        serde_json::Value::Array(items) => {
            let mut item_types: BTreeMap<String, u64> = BTreeMap::new();
            let mut text_part_count = 0u64;
            let mut text_chars = 0u64;
            let mut text_bytes = 0u64;
            let mut text_hasher = Sha256::new();
            let mut text_samples = Vec::new();
            let mut thinking_part_count = 0u64;
            let mut thinking_chars = 0u64;
            let mut tool_result_count = 0u64;
            let mut tool_use_count = 0u64;
            let mut server_tool_use_count = 0u64;
            for item in items {
                let item_type = item
                    .get("type")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("unknown");
                *item_types.entry(item_type.to_string()).or_default() += 1;
                match item_type {
                    "text" => {
                        if let Some(text) = item.get("text").and_then(serde_json::Value::as_str) {
                            let chars = text.chars().count() as u64;
                            text_part_count = text_part_count.saturating_add(1);
                            text_chars = text_chars.saturating_add(chars);
                            text_bytes = text_bytes.saturating_add(text.len() as u64);
                            text_hasher.update(text.as_bytes());
                            if text_samples.len() < EXTERNAL_POOL_WIRE_DEBUG_TEXT_SAMPLE_LIMIT {
                                text_samples.push(external_pool_wire_debug_text_summary(text));
                            }
                        }
                    }
                    "thinking" => {
                        if let Some(thinking) =
                            item.get("thinking").and_then(serde_json::Value::as_str)
                        {
                            thinking_part_count = thinking_part_count.saturating_add(1);
                            thinking_chars =
                                thinking_chars.saturating_add(thinking.chars().count() as u64);
                        }
                    }
                    "tool_result" => {
                        tool_result_count = tool_result_count.saturating_add(1);
                    }
                    "tool_use" => {
                        tool_use_count = tool_use_count.saturating_add(1);
                    }
                    "server_tool_use" => {
                        server_tool_use_count = server_tool_use_count.saturating_add(1);
                    }
                    _ => {}
                }
            }
            let text_sha256 = if text_part_count > 0 {
                Some(hex::encode(text_hasher.finalize()))
            } else {
                None
            };
            json!({
                "kind": "array",
                "items": items.len(),
                "itemTypes": item_types,
                "textPartCount": text_part_count,
                "textChars": text_chars,
                "textBytes": text_bytes,
                "textSha256": text_sha256,
                "textSamples": text_samples,
                "thinkingPartCount": thinking_part_count,
                "thinkingChars": thinking_chars,
                "toolUseCount": tool_use_count,
                "serverToolUseCount": server_tool_use_count,
                "toolResultCount": tool_result_count,
            })
        }
        other => json!({
            "kind": match other {
                serde_json::Value::Null => "null",
                serde_json::Value::Bool(_) => "bool",
                serde_json::Value::Number(_) => "number",
                serde_json::Value::Object(_) => "object",
                serde_json::Value::Array(_) => "array",
                serde_json::Value::String(_) => "string",
            },
        }),
    }
}

fn external_pool_wire_debug_text_summary(text: &str) -> serde_json::Value {
    let chars = text.chars().count();
    let mut hasher = Sha256::new();
    hasher.update(text.as_bytes());
    let preview = text
        .chars()
        .take(EXTERNAL_POOL_WIRE_DEBUG_TEXT_PREVIEW_CHARS)
        .collect::<String>();
    json!({
        "chars": chars,
        "bytes": text.len(),
        "sha256": hex::encode(hasher.finalize()),
        "preview": preview,
        "previewTruncated": chars > EXTERNAL_POOL_WIRE_DEBUG_TEXT_PREVIEW_CHARS,
    })
}

pub(crate) fn record_external_pool_wire_debug_handler_ingress(
    config: &ExternalPoolsConfig,
    endpoint: &str,
    effective_raw_body: &Bytes,
    raw_body: &Bytes,
    payload: &MessagesRequest,
    request_api_key_id: Option<&str>,
) {
    if !external_pool_wire_debug_enabled(config) {
        return;
    }
    let max_bytes = external_pool_wire_debug_max_body_bytes(config);
    let ingress_request_id = crate::anthropic::envelope::request_id();
    let typed_payload_body = serde_json::to_vec(payload).ok().map(Bytes::from);
    let payload_summary = typed_payload_body
        .as_ref()
        .map(|body| external_pool_wire_debug_request_summary(body))
        .unwrap_or_else(|| {
            json!({
                "parseOk": false,
                "serializeError": true,
            })
        });
    let payload = json!({
        "kind": "external_pool_wire_debug",
        "stage": "handler_ingress",
        "ingress": {
            "ingressRequestId": ingress_request_id.as_str(),
            "createdAt": Utc::now().to_rfc3339(),
            "endpoint": endpoint,
            "requestApiKeyId": request_api_key_id,
            "externalPoolsEnabled": config.external_pools_enabled,
            "routeAllowed": config.external_pool_route_allowed(endpoint),
        },
        "request": {
            "effectiveRawBody": {
                "body": external_pool_wire_debug_bytes(effective_raw_body, max_bytes),
                "summary": external_pool_wire_debug_request_summary(effective_raw_body),
            },
            "workingRawBody": {
                "body": external_pool_wire_debug_bytes(raw_body, max_bytes),
                "summary": external_pool_wire_debug_request_summary(raw_body),
                "differsFromEffectiveRawBody": raw_body.as_ref() != effective_raw_body.as_ref(),
            },
            "typedPayloadSummary": payload_summary,
        },
    });
    spawn_external_pool_wire_debug_write_with_id(
        config,
        &ingress_request_id,
        "handler-ingress",
        payload,
    );
}

struct ExternalUsageDebugNonStreamRecordContext<'a> {
    config: &'a ExternalPoolsConfig,
    route: &'a ExternalRouteRequest,
    pool: &'a ExternalPool,
    outbound_model: Option<&'a str>,
    status: StatusCode,
    response_headers: &'a HeaderMap,
    outbound_body: &'a Bytes,
    upstream_body: &'a Bytes,
    projected: &'a ProjectedNonStreamBody,
}

fn external_pool_usage_debug_non_stream_record(ctx: ExternalUsageDebugNonStreamRecordContext<'_>) {
    let ExternalUsageDebugNonStreamRecordContext {
        config,
        route,
        pool,
        outbound_model,
        status,
        response_headers,
        outbound_body,
        upstream_body,
        projected,
    } = ctx;
    if !external_pool_usage_debug_enabled(config) {
        return;
    }
    let max_bytes = external_pool_usage_debug_max_body_bytes(config);
    let raw_json = serde_json::from_slice::<serde_json::Value>(upstream_body).ok();
    let payload = json!({
        "kind": "external_pool_usage_debug",
        "stage": "non_stream_success",
        "route": external_pool_usage_debug_route_context(route, pool, outbound_model),
        "upstream": {
            "status": status.as_u16(),
            "headers": external_pool_usage_debug_header_context(response_headers),
            "body": external_pool_usage_debug_bytes(upstream_body, max_bytes),
            "rawUsageCandidates": raw_json
                .as_ref()
                .map(collect_external_pool_usage_debug_candidates)
                .unwrap_or_default(),
        },
        "outboundRequest": {
            "body": external_pool_usage_debug_bytes(outbound_body, max_bytes),
        },
        "kiroRsProcessing": {
            "usageCapture": external_pool_usage_debug_capture(&projected.usage_capture),
            "protocolContamination": projected.protocol_contamination,
            "downstreamBodyChanged": projected.body.as_ref() != upstream_body.as_ref(),
            "downstreamBody": external_pool_usage_debug_bytes(&projected.body, max_bytes),
        },
    });
    spawn_external_pool_usage_debug_write(config, route, "non-stream", payload);
}

fn external_pool_wire_debug_non_stream_record(ctx: ExternalUsageDebugNonStreamRecordContext<'_>) {
    let ExternalUsageDebugNonStreamRecordContext {
        config,
        route,
        pool,
        outbound_model,
        status,
        response_headers,
        outbound_body,
        upstream_body,
        projected,
    } = ctx;
    if !external_pool_wire_debug_enabled(config) {
        return;
    }
    let max_bytes = external_pool_wire_debug_max_body_bytes(config);
    let upstream_json = serde_json::from_slice::<serde_json::Value>(upstream_body).ok();
    let downstream_json = serde_json::from_slice::<serde_json::Value>(&projected.body).ok();
    let payload = json!({
        "kind": "external_pool_wire_debug",
        "stage": "non_stream_final",
        "route": external_pool_wire_debug_route_context(route, pool, config, outbound_model),
        "inboundRequest": external_pool_wire_debug_request_snapshots(route, max_bytes),
        "outboundRequest": {
            "body": external_pool_wire_debug_bytes(outbound_body, max_bytes),
            "summary": external_pool_wire_debug_request_summary(outbound_body),
            "differsFromEffectiveRawBody": outbound_body.as_ref() != route.effective_raw_body.as_ref(),
        },
        "upstream": {
            "status": status.as_u16(),
            "headers": external_pool_usage_debug_header_context(response_headers),
            "body": external_pool_wire_debug_bytes(upstream_body, max_bytes),
            "summary": external_pool_wire_debug_response_summary(upstream_body),
            "usageCandidates": upstream_json
                .as_ref()
                .map(collect_external_pool_usage_debug_candidates)
                .unwrap_or_default(),
        },
        "processing": {
            "usageCapture": external_pool_usage_debug_capture(&projected.usage_capture),
            "protocolContamination": projected.protocol_contamination,
            "downstreamBodyChanged": projected.body.as_ref() != upstream_body.as_ref(),
        },
        "downstream": {
            "body": external_pool_wire_debug_bytes(&projected.body, max_bytes),
            "summary": external_pool_wire_debug_response_summary(&projected.body),
            "usageCandidates": downstream_json
                .as_ref()
                .map(collect_external_pool_usage_debug_candidates)
                .unwrap_or_default(),
        },
    });
    spawn_external_pool_wire_debug_write(config, route, "non-stream", payload);
}

struct ExternalUsageDebugStreamRecordContext<'a> {
    config: &'a ExternalPoolsConfig,
    route: &'a ExternalRouteRequest,
    pool: &'a ExternalPool,
    outbound_model: Option<&'a str>,
    status: UsageRecordStatus,
    response_status: StatusCode,
    response_content_type: Option<&'a str>,
    outbound_body: &'a Bytes,
    capture: Option<&'a Arc<SyncMutex<ExternalUsageCapture>>>,
    billing: Option<&'a ExternalPoolBilling>,
    estimated_output_tokens: i32,
    terminal_message: Option<&'a str>,
}

fn external_pool_usage_debug_stream_record(ctx: ExternalUsageDebugStreamRecordContext<'_>) {
    let ExternalUsageDebugStreamRecordContext {
        config,
        route,
        pool,
        outbound_model,
        status,
        response_status,
        response_content_type,
        outbound_body,
        capture,
        billing,
        estimated_output_tokens,
        terminal_message,
    } = ctx;
    if !external_pool_usage_debug_enabled(config) {
        return;
    }
    let max_bytes = external_pool_usage_debug_max_body_bytes(config);
    let capture_snapshot = capture.map(|capture| capture.lock().clone());
    let payload = json!({
        "kind": "external_pool_usage_debug",
        "stage": "stream_final",
        "route": external_pool_usage_debug_route_context(route, pool, outbound_model),
        "upstream": {
            "status": response_status.as_u16(),
            "headers": {
                "contentType": response_content_type.unwrap_or_default(),
            },
            "rawStream": capture_snapshot
                .as_ref()
                .map(|capture| &capture.debug_stream),
        },
        "outboundRequest": {
            "body": external_pool_usage_debug_bytes(outbound_body, max_bytes),
        },
        "kiroRsProcessing": {
            "terminalStatus": status,
            "terminalMessage": terminal_message,
            "estimatedOutputTokensFromForwardedStream": estimated_output_tokens,
            "usageCapture": capture_snapshot
                .as_ref()
                .map(external_pool_usage_debug_capture),
            "billing": billing.map(|billing| {
                json!({
                    "rawUsage": billing.raw_usage,
                    "shapedUsage": billing.shaped_usage,
                    "reportedUsage": billing.reported_usage,
                    "usageEstimated": billing.usage_estimated,
                    "usageEstimateReason": billing.usage_estimate_reason.as_deref(),
                    "usageCandidatePath": billing.usage_candidate_path.as_deref(),
                    "usageProjectionApplied": billing.usage_projection_applied,
                    "bodyUsageProjectionApplied": billing.body_usage_projection_applied,
                })
            }),
        },
    });
    spawn_external_pool_usage_debug_write(config, route, "stream", payload);
}

fn external_pool_wire_debug_stream_record(ctx: ExternalUsageDebugStreamRecordContext<'_>) {
    let ExternalUsageDebugStreamRecordContext {
        config,
        route,
        pool,
        outbound_model,
        status,
        response_status,
        response_content_type,
        outbound_body,
        capture,
        billing,
        estimated_output_tokens,
        terminal_message,
    } = ctx;
    if !external_pool_wire_debug_enabled(config) {
        return;
    }
    let max_bytes = external_pool_wire_debug_max_body_bytes(config);
    let capture_snapshot = capture.map(|capture| capture.lock().clone());
    let payload = json!({
        "kind": "external_pool_wire_debug",
        "stage": "stream_final",
        "route": external_pool_wire_debug_route_context(route, pool, config, outbound_model),
        "inboundRequest": external_pool_wire_debug_request_snapshots(route, max_bytes),
        "outboundRequest": {
            "body": external_pool_wire_debug_bytes(outbound_body, max_bytes),
            "summary": external_pool_wire_debug_request_summary(outbound_body),
            "differsFromEffectiveRawBody": outbound_body.as_ref() != route.effective_raw_body.as_ref(),
        },
        "upstream": {
            "status": response_status.as_u16(),
            "headers": {
                "contentType": response_content_type.unwrap_or_default(),
            },
            "rawStream": capture_snapshot
                .as_ref()
                .map(|capture| &capture.wire_debug.raw_upstream_stream),
        },
        "processing": {
            "terminalStatus": status,
            "terminalMessage": terminal_message,
            "estimatedOutputTokensFromForwardedStream": estimated_output_tokens,
            "usageCapture": capture_snapshot
                .as_ref()
                .map(external_pool_usage_debug_capture),
            "billing": billing.map(|billing| {
                json!({
                    "rawUsage": billing.raw_usage,
                    "shapedUsage": billing.shaped_usage,
                    "reportedUsage": billing.reported_usage,
                    "usageEstimated": billing.usage_estimated,
                    "usageEstimateReason": billing.usage_estimate_reason.as_deref(),
                    "usageCandidatePath": billing.usage_candidate_path.as_deref(),
                    "usageProjectionApplied": billing.usage_projection_applied,
                    "bodyUsageProjectionApplied": billing.body_usage_projection_applied,
                })
            }),
        },
        "downstream": {
            "processedStream": capture_snapshot
                .as_ref()
                .map(|capture| &capture.wire_debug.processed_downstream_stream),
        },
    });
    spawn_external_pool_wire_debug_write(config, route, "stream", payload);
}

fn collect_external_pool_usage_debug_candidates(
    value: &serde_json::Value,
) -> Vec<ExternalUsageDebugUsageCandidate> {
    let mut out = Vec::new();
    collect_external_pool_usage_debug_candidates_inner(value, "$", false, &mut out);
    out
}

fn collect_external_pool_usage_debug_candidates_inner(
    value: &serde_json::Value,
    path: &str,
    key_is_usage: bool,
    out: &mut Vec<ExternalUsageDebugUsageCandidate>,
) {
    if out.len() >= EXTERNAL_POOL_USAGE_DEBUG_USAGE_SAMPLE_LIMIT {
        return;
    }
    if (key_is_usage || external_pool_usage_debug_value_has_usage_tokens(value))
        && value.is_object()
    {
        let normalized =
            cache_usage_from_any_value(value).map(|usage| usage.to_anthropic_usage_json());
        let raw_json = serde_json::to_string(value).unwrap_or_else(|_| "null".to_string());
        let (raw_json, raw_json_truncated) =
            truncate_usage_debug_text(&raw_json, EXTERNAL_POOL_USAGE_DEBUG_USAGE_JSON_BYTES);
        out.push(ExternalUsageDebugUsageCandidate {
            path: path.to_string(),
            raw_json,
            raw_json_truncated,
            normalized_anthropic_usage: normalized,
        });
    }
    if out.len() >= EXTERNAL_POOL_USAGE_DEBUG_USAGE_SAMPLE_LIMIT {
        return;
    }
    match value {
        serde_json::Value::Object(map) => {
            for (key, child) in map {
                if out.len() >= EXTERNAL_POOL_USAGE_DEBUG_USAGE_SAMPLE_LIMIT {
                    break;
                }
                let child_path = external_pool_usage_debug_object_path(path, key);
                collect_external_pool_usage_debug_candidates_inner(
                    child,
                    &child_path,
                    key.eq_ignore_ascii_case("usage"),
                    out,
                );
            }
        }
        serde_json::Value::Array(items) => {
            for (idx, child) in items.iter().enumerate() {
                if out.len() >= EXTERNAL_POOL_USAGE_DEBUG_USAGE_SAMPLE_LIMIT {
                    break;
                }
                let child_path = format!("{path}[{idx}]");
                collect_external_pool_usage_debug_candidates_inner(child, &child_path, false, out);
            }
        }
        _ => {}
    }
}

fn external_pool_usage_debug_object_path(parent: &str, key: &str) -> String {
    let needs_brackets = key
        .chars()
        .any(|ch| !(ch.is_ascii_alphanumeric() || ch == '_' || ch == '-'));
    if needs_brackets {
        format!(
            "{parent}[{}]",
            serde_json::to_string(key).unwrap_or_else(|_| "\"\"".to_string())
        )
    } else if parent == "$" {
        format!("$.{key}")
    } else {
        format!("{parent}.{key}")
    }
}

fn external_pool_usage_debug_value_has_usage_tokens(value: &serde_json::Value) -> bool {
    let Some(obj) = value.as_object() else {
        return false;
    };
    [
        "input_tokens",
        "output_tokens",
        "cache_creation_input_tokens",
        "cache_read_input_tokens",
        "prompt_tokens",
        "completion_tokens",
        "total_tokens",
    ]
    .into_iter()
    .any(|key| obj.get(key).is_some())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExternalPoolSelectionFailureKind {
    AdmissionSaturated,
    BreakerOpen,
    PostgresError,
    PostgresTimeout,
}

impl ExternalPoolSelectionFailureKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::AdmissionSaturated => "admission_saturated",
            Self::BreakerOpen => "breaker_open",
            Self::PostgresError => "postgres_error",
            Self::PostgresTimeout => "postgres_timeout",
        }
    }

    fn coordinator_kind(self) -> PoolCoordinatorUnavailableKind {
        match self {
            Self::AdmissionSaturated => PoolCoordinatorUnavailableKind::AdmissionSaturated,
            Self::BreakerOpen => PoolCoordinatorUnavailableKind::PostgresCircuitOpen,
            Self::PostgresError => PoolCoordinatorUnavailableKind::PostgresError,
            Self::PostgresTimeout => PoolCoordinatorUnavailableKind::PostgresTimeout,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ExternalPoolSelectionUnavailable {
    kind: ExternalPoolSelectionFailureKind,
    retry_after: Duration,
}

#[derive(Debug, Default)]
struct ExternalPoolSelectionBreakerState {
    generation: u64,
    consecutive_failures: usize,
    open_until: Option<Instant>,
    recovery_probe_in_flight: bool,
}

#[derive(Debug, Default)]
struct ExternalPoolSelectionBreakerStats {
    postgres_attempts: AtomicU64,
    saturated: AtomicU64,
    fail_fast: AtomicU64,
    recovery_probes: AtomicU64,
    failures: AtomicU64,
    transitions: AtomicU64,
    recoveries: AtomicU64,
    cancelled_probes: AtomicU64,
    suppressed: AtomicU64,
}

#[derive(Debug)]
struct ExternalPoolSelectionBreaker {
    state: SyncMutex<ExternalPoolSelectionBreakerState>,
    stats: ExternalPoolSelectionBreakerStats,
    operation_semaphore: Arc<Semaphore>,
    backoffs: Vec<Duration>,
    jitter_percent: u8,
    min_failure_backoff: Duration,
}

impl Default for ExternalPoolSelectionBreaker {
    fn default() -> Self {
        Self::new_with_min_backoff(
            EXTERNAL_POOL_SELECTION_MAX_IN_FLIGHT,
            EXTERNAL_POOL_SELECTION_BREAKER_BACKOFF_MILLIS
                .into_iter()
                .map(Duration::from_millis)
                .collect(),
            EXTERNAL_POOL_SELECTION_BREAKER_JITTER_PERCENT,
            EXTERNAL_POOL_SELECTION_RETRY_AFTER,
        )
    }
}

impl ExternalPoolSelectionBreaker {
    #[cfg(test)]
    fn new(max_in_flight: usize, backoffs: Vec<Duration>, jitter_percent: u8) -> Self {
        Self::new_with_min_backoff(max_in_flight, backoffs, jitter_percent, Duration::ZERO)
    }

    fn new_with_min_backoff(
        max_in_flight: usize,
        backoffs: Vec<Duration>,
        jitter_percent: u8,
        min_failure_backoff: Duration,
    ) -> Self {
        let backoffs = if backoffs.is_empty() {
            vec![Duration::from_millis(100)]
        } else {
            backoffs
                .into_iter()
                .map(|backoff| backoff.max(Duration::from_millis(1)))
                .collect()
        };
        Self {
            state: SyncMutex::new(ExternalPoolSelectionBreakerState::default()),
            stats: ExternalPoolSelectionBreakerStats::default(),
            operation_semaphore: Arc::new(Semaphore::new(max_in_flight.max(1))),
            backoffs,
            jitter_percent: jitter_percent.min(50),
            min_failure_backoff,
        }
    }

    fn base_backoff_for_failure(&self, consecutive_failures: usize) -> Duration {
        self.backoffs[consecutive_failures
            .saturating_sub(1)
            .min(self.backoffs.len().saturating_sub(1))]
    }

    fn backoff_for_failure(&self, consecutive_failures: usize, generation: u64) -> Duration {
        deterministic_duration_jitter(
            self.base_backoff_for_failure(consecutive_failures),
            self.jitter_percent,
            generation ^ (consecutive_failures as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15),
        )
        .max(self.min_failure_backoff)
    }

    fn try_begin(
        self: &Arc<Self>,
    ) -> Result<ExternalPoolSelectionPermit, ExternalPoolSelectionUnavailable> {
        let operation_permit = match self.operation_semaphore.clone().try_acquire_owned() {
            Ok(permit) => permit,
            Err(_) => {
                self.stats.saturated.fetch_add(1, Ordering::Relaxed);
                self.stats.fail_fast.fetch_add(1, Ordering::Relaxed);
                self.stats.suppressed.fetch_add(1, Ordering::Relaxed);
                return Err(ExternalPoolSelectionUnavailable {
                    kind: ExternalPoolSelectionFailureKind::AdmissionSaturated,
                    retry_after: Duration::from_millis(100),
                });
            }
        };
        let now = Instant::now();
        let mut state = self.state.lock();
        let recovery_probe = match state.open_until {
            Some(open_until) if open_until > now => {
                self.stats.fail_fast.fetch_add(1, Ordering::Relaxed);
                self.stats.suppressed.fetch_add(1, Ordering::Relaxed);
                return Err(ExternalPoolSelectionUnavailable {
                    kind: ExternalPoolSelectionFailureKind::BreakerOpen,
                    retry_after: open_until.saturating_duration_since(now),
                });
            }
            Some(_) => {
                if state.recovery_probe_in_flight {
                    self.stats.fail_fast.fetch_add(1, Ordering::Relaxed);
                    self.stats.suppressed.fetch_add(1, Ordering::Relaxed);
                    return Err(ExternalPoolSelectionUnavailable {
                        kind: ExternalPoolSelectionFailureKind::BreakerOpen,
                        retry_after: EXTERNAL_POOL_SELECTION_RETRY_AFTER,
                    });
                }
                state.recovery_probe_in_flight = true;
                self.stats.recovery_probes.fetch_add(1, Ordering::Relaxed);
                true
            }
            None => false,
        };
        self.stats.postgres_attempts.fetch_add(1, Ordering::Relaxed);
        Ok(ExternalPoolSelectionPermit {
            breaker: self.clone(),
            generation: state.generation,
            recovery_probe,
            completed: false,
            _operation_permit: operation_permit,
        })
    }

    fn complete_success(&self, generation: u64, recovery_probe: bool) {
        let mut state = self.state.lock();
        if generation != state.generation {
            return;
        }
        if recovery_probe {
            state.generation = state.generation.wrapping_add(1);
            state.consecutive_failures = 0;
            state.open_until = None;
            state.recovery_probe_in_flight = false;
            self.stats.recoveries.fetch_add(1, Ordering::Relaxed);
            let suppressed = self.stats.suppressed.swap(0, Ordering::Relaxed);
            tracing::info!(
                suppressed_requests = suppressed,
                "外部池 PostgreSQL selection 恢复，关闭准入熔断"
            );
        }
    }

    fn complete_failure(
        &self,
        generation: u64,
        recovery_probe: bool,
        kind: ExternalPoolSelectionFailureKind,
    ) {
        self.stats.failures.fetch_add(1, Ordering::Relaxed);
        let mut state = self.state.lock();
        if generation != state.generation {
            return;
        }
        state.recovery_probe_in_flight = false;
        state.consecutive_failures = state.consecutive_failures.saturating_add(1);
        let backoff = self.backoff_for_failure(state.consecutive_failures, state.generation);
        state.open_until = Some(Instant::now() + backoff);
        state.generation = state.generation.wrapping_add(1);
        self.stats.transitions.fetch_add(1, Ordering::Relaxed);
        let suppressed = self.stats.suppressed.swap(0, Ordering::Relaxed);
        tracing::warn!(
            failure_kind = kind.as_str(),
            recovery_probe,
            consecutive_failures = state.consecutive_failures,
            backoff_ms = backoff.as_millis(),
            suppressed_requests = suppressed,
            "外部池 PostgreSQL selection 不可用，短期暂停新的查询"
        );
    }

    fn cancel_probe(&self, generation: u64) {
        let mut state = self.state.lock();
        if generation != state.generation || !state.recovery_probe_in_flight {
            return;
        }
        state.recovery_probe_in_flight = false;
        let failure_count = state.consecutive_failures.max(1);
        let backoff = self.backoff_for_failure(failure_count, state.generation);
        state.open_until = Some(Instant::now() + backoff);
        state.generation = state.generation.wrapping_add(1);
        self.stats.cancelled_probes.fetch_add(1, Ordering::Relaxed);
    }
}

struct ExternalPoolSelectionPermit {
    breaker: Arc<ExternalPoolSelectionBreaker>,
    generation: u64,
    recovery_probe: bool,
    completed: bool,
    _operation_permit: OwnedSemaphorePermit,
}

impl ExternalPoolSelectionPermit {
    fn success(mut self) {
        self.completed = true;
        self.breaker
            .complete_success(self.generation, self.recovery_probe);
    }

    fn failure(mut self, kind: ExternalPoolSelectionFailureKind) {
        self.completed = true;
        self.breaker
            .complete_failure(self.generation, self.recovery_probe, kind);
    }
}

impl Drop for ExternalPoolSelectionPermit {
    fn drop(&mut self) {
        if !self.completed && self.recovery_probe {
            self.breaker.cancel_probe(self.generation);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExternalPoolCoordinatorFailureKind {
    RedisError,
    Timeout,
}

impl ExternalPoolCoordinatorFailureKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::RedisError => "redis_error",
            Self::Timeout => "timeout",
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct ExternalPoolCoordinatorOpen {
    retry_after: Duration,
}

#[derive(Debug)]
struct ExternalPoolCoordinatorBreakerState {
    generation: u64,
    consecutive_failures: usize,
    open_until: Option<Instant>,
    recovery_probe_in_flight: bool,
}

impl Default for ExternalPoolCoordinatorBreakerState {
    fn default() -> Self {
        Self {
            generation: 0,
            consecutive_failures: 0,
            open_until: None,
            recovery_probe_in_flight: false,
        }
    }
}

#[derive(Debug, Default)]
struct ExternalPoolCoordinatorBreakerStats {
    admitted: AtomicU64,
    saturated: AtomicU64,
    fail_fast: AtomicU64,
    recovery_probes: AtomicU64,
    failures: AtomicU64,
    recoveries: AtomicU64,
    cancelled_probes: AtomicU64,
    suppressed: AtomicU64,
}

#[derive(Debug)]
struct ExternalPoolCoordinatorBreaker {
    state: SyncMutex<ExternalPoolCoordinatorBreakerState>,
    stats: ExternalPoolCoordinatorBreakerStats,
    backoffs: Vec<Duration>,
    operation_semaphore: Arc<Semaphore>,
}

impl Default for ExternalPoolCoordinatorBreaker {
    fn default() -> Self {
        Self::new(
            EXTERNAL_POOL_COORDINATOR_BREAKER_BACKOFF_SECS
                .into_iter()
                .map(Duration::from_secs)
                .collect(),
        )
    }
}

impl ExternalPoolCoordinatorBreaker {
    fn new(backoffs: Vec<Duration>) -> Self {
        let backoffs = if backoffs.is_empty() {
            vec![Duration::from_secs(1)]
        } else {
            backoffs
                .into_iter()
                .map(|backoff| backoff.max(Duration::from_millis(1)))
                .collect()
        };
        Self {
            state: SyncMutex::new(ExternalPoolCoordinatorBreakerState::default()),
            stats: ExternalPoolCoordinatorBreakerStats::default(),
            backoffs,
            operation_semaphore: Arc::new(Semaphore::new(EXTERNAL_POOL_COORDINATOR_MAX_IN_FLIGHT)),
        }
    }

    fn backoff_for_failure(&self, consecutive_failures: usize) -> Duration {
        self.backoffs[consecutive_failures
            .saturating_sub(1)
            .min(self.backoffs.len().saturating_sub(1))]
    }

    fn try_begin(
        self: &Arc<Self>,
    ) -> Result<ExternalPoolCoordinatorPermit, ExternalPoolCoordinatorOpen> {
        let operation_permit = match self.operation_semaphore.clone().try_acquire_owned() {
            Ok(permit) => permit,
            Err(_) => {
                self.stats.saturated.fetch_add(1, Ordering::Relaxed);
                self.stats.fail_fast.fetch_add(1, Ordering::Relaxed);
                self.stats.suppressed.fetch_add(1, Ordering::Relaxed);
                return Err(ExternalPoolCoordinatorOpen {
                    retry_after: Duration::from_millis(100),
                });
            }
        };
        let now = Instant::now();
        let mut state = self.state.lock();
        let recovery_probe = match state.open_until {
            Some(open_until) if open_until > now => {
                self.stats.fail_fast.fetch_add(1, Ordering::Relaxed);
                self.stats.suppressed.fetch_add(1, Ordering::Relaxed);
                return Err(ExternalPoolCoordinatorOpen {
                    retry_after: open_until.saturating_duration_since(now),
                });
            }
            Some(_) => {
                if state.recovery_probe_in_flight {
                    self.stats.fail_fast.fetch_add(1, Ordering::Relaxed);
                    self.stats.suppressed.fetch_add(1, Ordering::Relaxed);
                    return Err(ExternalPoolCoordinatorOpen {
                        retry_after: Duration::from_millis(100),
                    });
                }
                state.recovery_probe_in_flight = true;
                self.stats.recovery_probes.fetch_add(1, Ordering::Relaxed);
                true
            }
            None => false,
        };
        self.stats.admitted.fetch_add(1, Ordering::Relaxed);
        Ok(ExternalPoolCoordinatorPermit {
            breaker: self.clone(),
            generation: state.generation,
            recovery_probe,
            completed: false,
            _operation_permit: operation_permit,
        })
    }

    fn complete_success(&self, generation: u64, recovery_probe: bool) {
        let mut state = self.state.lock();
        if generation != state.generation {
            return;
        }
        if recovery_probe {
            state.generation = state.generation.wrapping_add(1);
            state.consecutive_failures = 0;
            state.open_until = None;
            state.recovery_probe_in_flight = false;
            self.stats.recoveries.fetch_add(1, Ordering::Relaxed);
            let suppressed = self.stats.suppressed.swap(0, Ordering::Relaxed);
            tracing::info!(
                suppressed_requests = suppressed,
                "外部池 Redis coordinator 恢复，关闭准入熔断"
            );
        }
    }

    fn complete_failure(
        &self,
        generation: u64,
        recovery_probe: bool,
        kind: ExternalPoolCoordinatorFailureKind,
    ) {
        let mut state = self.state.lock();
        if generation != state.generation {
            return;
        }
        state.recovery_probe_in_flight = false;
        state.consecutive_failures = state.consecutive_failures.saturating_add(1);
        let backoff = self.backoff_for_failure(state.consecutive_failures);
        state.open_until = Some(Instant::now() + backoff);
        state.generation = state.generation.wrapping_add(1);
        self.stats.failures.fetch_add(1, Ordering::Relaxed);
        let suppressed = self.stats.suppressed.swap(0, Ordering::Relaxed);
        tracing::warn!(
            failure_kind = kind.as_str(),
            recovery_probe,
            consecutive_failures = state.consecutive_failures,
            backoff_ms = backoff.as_millis(),
            suppressed_requests = suppressed,
            "外部池 Redis coordinator 不可用，暂停新的外部池准入"
        );
    }

    fn cancel_probe(&self, generation: u64) {
        let mut state = self.state.lock();
        if generation != state.generation || !state.recovery_probe_in_flight {
            return;
        }
        state.recovery_probe_in_flight = false;
        let backoff = self.backoff_for_failure(state.consecutive_failures.max(1));
        state.open_until = Some(Instant::now() + backoff);
        state.generation = state.generation.wrapping_add(1);
        self.stats.cancelled_probes.fetch_add(1, Ordering::Relaxed);
    }
}

struct ExternalPoolCoordinatorPermit {
    breaker: Arc<ExternalPoolCoordinatorBreaker>,
    generation: u64,
    recovery_probe: bool,
    completed: bool,
    _operation_permit: OwnedSemaphorePermit,
}

impl ExternalPoolCoordinatorPermit {
    fn success(mut self) {
        self.completed = true;
        self.breaker
            .complete_success(self.generation, self.recovery_probe);
    }

    fn failure(mut self, kind: ExternalPoolCoordinatorFailureKind) {
        self.completed = true;
        self.breaker
            .complete_failure(self.generation, self.recovery_probe, kind);
    }
}

impl Drop for ExternalPoolCoordinatorPermit {
    fn drop(&mut self) {
        if !self.completed && self.recovery_probe {
            self.breaker.cancel_probe(self.generation);
        }
    }
}

#[derive(Clone)]
pub struct ExternalPoolManager {
    postgres: Arc<PostgresStore>,
    redis: Arc<RedisStore>,
    instance_id: String,
    client: reqwest::Client,
    http1_title_case_client: reqwest::Client,
    native_tls_client: reqwest::Client,
    native_tls_http1_title_case_client: reqwest::Client,
    capacity_signal: Arc<CapacitySignal>,
    #[cfg(test)]
    availability_cache: Arc<SyncMutex<Option<CachedPoolAvailabilitySnapshot>>>,
    static_pool_snapshot: Arc<SyncMutex<Option<CachedStaticPoolSnapshot>>>,
    static_pool_snapshot_generation: Arc<AtomicU64>,
    static_pool_snapshot_refresh_lock: Arc<AsyncMutex<()>>,
    authoritative_pool_snapshot: Arc<SyncMutex<Option<CachedAuthoritativePoolSnapshot>>>,
    authoritative_pool_snapshot_refresh_lock: Arc<AsyncMutex<()>>,
    authoritative_pool_snapshot_changed: Arc<Notify>,
    selection_runtime_snapshot: Arc<SyncMutex<Option<CachedSelectionRuntimeSnapshot>>>,
    selection_runtime_snapshot_refresh_lock: Arc<AsyncMutex<()>>,
    static_pool_snapshot_fresh_ttl: Duration,
    static_pool_snapshot_stale_ttl: Duration,
    static_pool_snapshot_failure_retry: Duration,
    static_pool_snapshot_refresh_timeout: Duration,
    /// PG query bound and caller wait bound for the authoritative snapshot. Production uses
    /// the constants; tests that hold a table lock raise them so the refresh cannot time out
    /// while the test is still releasing the lock.
    authoritative_pool_snapshot_query_timeout: Duration,
    authoritative_pool_snapshot_wait_timeout: Duration,
    #[cfg(test)]
    static_pool_snapshot_pg_loads: Arc<AtomicU64>,
    #[cfg(test)]
    static_pool_snapshot_background_refreshes: Arc<AtomicU64>,
    #[cfg(test)]
    static_pool_snapshot_background_in_flight: Arc<AtomicU64>,
    #[cfg(test)]
    authoritative_pool_snapshot_pg_loads: Arc<AtomicU64>,
    coordinator_breaker: Arc<ExternalPoolCoordinatorBreaker>,
    selection_breaker: Arc<ExternalPoolSelectionBreaker>,
    selection_saturated: Arc<AtomicU64>,
    dispatch_fence_flights: Arc<SyncMutex<HashMap<(u64, u64), Arc<PoolDispatchFenceFlight>>>>,
    #[cfg(test)]
    dispatch_fence_pg_loads: Arc<AtomicU64>,
    #[cfg(test)]
    dispatch_after_prepare_gate: Arc<SyncMutex<Option<Arc<TestDispatchAfterPrepareGate>>>>,
    #[cfg(test)]
    authoritative_refresh_end_gate: Arc<SyncMutex<Option<Arc<TestDispatchAfterPrepareGate>>>>,
    observed_pool_data_generation: Arc<AtomicU64>,
    success_reset_recent: Arc<SyncMutex<HashMap<u64, Instant>>>,
    automatic_failover: Arc<SyncMutex<retry_pipeline::AutomaticFailover>>,
    success_reset_semaphore: Arc<Semaphore>,
    quality_sample_semaphore: Arc<Semaphore>,
    #[cfg(test)]
    success_reset_tasks_started: Arc<AtomicU64>,
    #[cfg(test)]
    success_reset_tasks_in_flight: Arc<AtomicU64>,
    coordinator_reconcile_lock: Arc<AsyncMutex<()>>,
    coordinator_epoch: Arc<SyncMutex<Option<String>>>,
    coordinator_run_id: Arc<SyncMutex<Option<String>>>,
    coordinator_probe_required: Arc<AtomicBool>,
    coordinator_next_probe_ms: Arc<AtomicU64>,
    coordinator_recovery_grace: Duration,
    release_dispatcher: Arc<ExternalPoolReleaseDispatcher>,
    degraded_fallback_local_leases: Arc<SyncMutex<HashMap<(u64, u32), Arc<Semaphore>>>>,
    local_mutation_dispatch_trust: Arc<SyncMutex<HashMap<(u64, u64), Instant>>>,
}

struct ExternalPoolLease {
    manager: ExternalPoolManager,
    pool_id: u64,
    lease_id: String,
    coordination_epoch: String,
    state: ExternalPoolLeaseState,
    max_age: Duration,
    heartbeat: Option<ExternalPoolLeaseHeartbeat>,
    release_permit: Option<OwnedSemaphorePermit>,
}

struct ExternalPoolLeaseHeartbeat {
    state: Arc<ExternalPoolLeaseHeartbeatState>,
    task: tokio::task::JoinHandle<()>,
}

#[derive(Default)]
struct ExternalPoolLeaseHeartbeatState {
    lost: AtomicBool,
    attempts: AtomicU64,
    failures: AtomicU64,
    lost_notify: Notify,
}

impl ExternalPoolLeaseHeartbeatState {
    fn mark_lost(&self) {
        if !self.lost.swap(true, Ordering::AcqRel) {
            self.lost_notify.notify_waiters();
        }
    }

    async fn wait_until_lost(&self) {
        loop {
            if self.lost.load(Ordering::Acquire) {
                return;
            }
            let notified = self.lost_notify.notified();
            if self.lost.load(Ordering::Acquire) {
                return;
            }
            notified.await;
        }
    }
}

impl ExternalPoolLeaseHeartbeat {
    fn spawn(
        manager: ExternalPoolManager,
        pool_id: u64,
        lease_id: String,
        coordination_epoch: String,
        max_age: Duration,
    ) -> Self {
        let state = Arc::new(ExternalPoolLeaseHeartbeatState::default());
        let task_state = state.clone();
        let task = tokio::spawn(async move {
            run_external_pool_lease_heartbeat(
                manager,
                pool_id,
                lease_id,
                coordination_epoch,
                max_age,
                task_state,
            )
            .await;
        });
        Self { state, task }
    }

    async fn wait_until_lost(&self) {
        self.state.wait_until_lost().await;
    }

    fn stop(self) {
        self.task.abort();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExternalPoolLeaseState {
    Pending,
    Confirmed,
    DegradedFallbackLocal,
    Disarmed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum ExternalPoolLeaseReleaseKind {
    Pending,
    Confirmed,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct ExternalPoolReleaseIntent {
    pool_id: u64,
    lease_id: String,
    release_kind: ExternalPoolLeaseReleaseKind,
}

#[derive(Default)]
struct ExternalPoolReleaseDispatcherState {
    pending: HashMap<ExternalPoolReleaseIntent, ExternalPoolPendingRelease>,
    order: VecDeque<ExternalPoolReleaseIntent>,
    system_failures: u32,
    system_retry_at: Option<Instant>,
    worker_running: bool,
}

struct ExternalPoolPendingRelease {
    _permit: OwnedSemaphorePermit,
    failures: u32,
    next_attempt_at: Instant,
}

impl ExternalPoolReleaseDispatcherState {
    fn next_ready_batch(
        &mut self,
        now: Instant,
        limit: usize,
    ) -> (Vec<ExternalPoolReleaseIntent>, Option<Instant>) {
        if let Some(retry_at) = self.system_retry_at {
            if retry_at > now {
                return (Vec::new(), Some(retry_at));
            }
            self.system_retry_at = None;
        }
        let candidates = self.order.len();
        let mut batch = Vec::with_capacity(limit);
        let mut next_attempt_at: Option<Instant> = None;
        for _ in 0..candidates {
            if batch.len() >= limit {
                break;
            }
            let Some(intent) = self.order.pop_front() else {
                break;
            };
            if let Some(next_attempt) = self
                .pending
                .get(&intent)
                .map(|pending| pending.next_attempt_at)
            {
                self.order.push_back(intent.clone());
                if next_attempt <= now {
                    batch.push(intent);
                } else {
                    next_attempt_at = Some(
                        next_attempt_at
                            .map(|next| next.min(next_attempt))
                            .unwrap_or(next_attempt),
                    );
                }
            }
        }
        (batch, next_attempt_at)
    }
}

#[derive(Debug, Default)]
struct ExternalPoolReleaseDispatcherStats {
    enqueued: AtomicU64,
    deduplicated: AtomicU64,
    completed: AtomicU64,
    retries: AtomicU64,
    worker_starts: AtomicU64,
    spawn_failures: AtomicU64,
}

struct ExternalPoolReleaseDispatcher {
    redis: Arc<RedisStore>,
    capacity_signal: Arc<CapacitySignal>,
    selection_runtime_snapshot: Arc<SyncMutex<Option<CachedSelectionRuntimeSnapshot>>>,
    capacity: Arc<Semaphore>,
    drained_notify: Notify,
    work_notify: Notify,
    state: SyncMutex<ExternalPoolReleaseDispatcherState>,
    stats: ExternalPoolReleaseDispatcherStats,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExternalPoolReleaseDrainReport {
    pub drained: bool,
    pub pending: usize,
    pub enqueued: u64,
    pub completed: u64,
    pub retries: u64,
    pub worker_starts: u64,
    pub spawn_failures: u64,
}

impl ExternalPoolReleaseDispatcher {
    fn new(
        redis: Arc<RedisStore>,
        capacity_signal: Arc<CapacitySignal>,
        selection_runtime_snapshot: Arc<SyncMutex<Option<CachedSelectionRuntimeSnapshot>>>,
    ) -> Arc<Self> {
        Arc::new(Self {
            redis,
            capacity_signal,
            selection_runtime_snapshot,
            capacity: Arc::new(Semaphore::new(EXTERNAL_POOL_RELEASE_CAPACITY)),
            drained_notify: Notify::new(),
            work_notify: Notify::new(),
            state: SyncMutex::new(ExternalPoolReleaseDispatcherState::default()),
            stats: ExternalPoolReleaseDispatcherStats::default(),
        })
    }

    fn try_reserve(&self) -> Option<OwnedSemaphorePermit> {
        self.capacity.clone().try_acquire_owned().ok()
    }

    fn enqueue(self: &Arc<Self>, intent: ExternalPoolReleaseIntent, permit: OwnedSemaphorePermit) {
        let should_start = {
            let mut state = self.state.lock();
            if state.pending.contains_key(&intent) {
                self.stats.deduplicated.fetch_add(1, Ordering::Relaxed);
            } else {
                state.order.push_back(intent.clone());
                state.pending.insert(
                    intent,
                    ExternalPoolPendingRelease {
                        _permit: permit,
                        failures: 0,
                        next_attempt_at: Instant::now(),
                    },
                );
                self.stats.enqueued.fetch_add(1, Ordering::Relaxed);
            }
            if state.worker_running {
                false
            } else {
                state.worker_running = true;
                true
            }
        };
        if !should_start {
            self.work_notify.notify_one();
            return;
        }

        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            self.state.lock().worker_running = false;
            let failures = self.stats.spawn_failures.fetch_add(1, Ordering::Relaxed) + 1;
            tracing::warn!(
                failures,
                pending = self.pending_len(),
                "外部池 Redis release worker 无可用 Tokio runtime，lease 将保留到 TTL 回收"
            );
            return;
        };
        self.stats.worker_starts.fetch_add(1, Ordering::Relaxed);
        let dispatcher = self.clone();
        handle.spawn(async move {
            dispatcher.run().await;
        });
    }

    async fn run(self: Arc<Self>) {
        loop {
            let work_available = self.work_notify.notified();
            tokio::pin!(work_available);
            work_available.as_mut().enable();
            let (batch, next_attempt_at) = {
                let mut state = self.state.lock();
                if state.pending.is_empty() {
                    state.order.clear();
                    state.worker_running = false;
                    self.drained_notify.notify_waiters();
                    return;
                }
                state.next_ready_batch(Instant::now(), EXTERNAL_POOL_RELEASE_BATCH_SIZE)
            };
            if batch.is_empty() {
                match next_attempt_at {
                    Some(next_attempt_at) => {
                        tokio::select! {
                            _ = tokio::time::sleep_until(next_attempt_at) => {}
                            _ = work_available.as_mut() => {}
                        }
                    }
                    None => tokio::task::yield_now().await,
                }
                continue;
            }
            let requests = batch
                .iter()
                .map(|intent| ExternalPoolLeaseReleaseRequest {
                    pool_id: intent.pool_id,
                    lease_id: intent.lease_id.clone(),
                    pending: intent.release_kind == ExternalPoolLeaseReleaseKind::Pending,
                })
                .collect::<Vec<_>>();
            let result = timeout(
                EXTERNAL_POOL_QUEUE_REDIS_OPERATION_TIMEOUT,
                self.redis.release_external_pool_leases_batch(&requests),
            )
            .await;

            let mut completed = 0usize;
            let mut released_capacity = 0usize;
            let batch_response_valid = match result {
                Ok(Ok(results)) if results.len() == batch.len() => {
                    let mut state = self.state.lock();
                    for (intent, result) in batch.iter().zip(results) {
                        if result.completed && state.pending.remove(intent).is_some() {
                            completed += 1;
                            if result.removed {
                                released_capacity += 1;
                            }
                        }
                    }
                    state.system_failures = 0;
                    state.system_retry_at = None;
                    true
                }
                Ok(Ok(_)) | Ok(Err(_)) | Err(_) => false,
            };
            let mut failed = 0usize;
            {
                let mut state = self.state.lock();
                if batch_response_valid {
                    for intent in &batch {
                        if let Some(pending) = state.pending.get_mut(intent) {
                            failed += 1;
                            pending.failures = pending.failures.saturating_add(1);
                            pending.next_attempt_at = Instant::now()
                                + external_release_retry_delay(pending.failures, intent);
                        }
                    }
                } else {
                    failed = batch.len();
                    state.system_failures = state.system_failures.saturating_add(1);
                    state.system_retry_at = Some(
                        Instant::now() + external_release_system_retry_delay(state.system_failures),
                    );
                }
            }
            if completed > 0 {
                self.stats
                    .completed
                    .fetch_add(completed as u64, Ordering::Relaxed);
                self.selection_runtime_snapshot.lock().take();
            }
            self.capacity_signal.capacity_released(released_capacity);
            if failed == 0 {
                tokio::task::yield_now().await;
                continue;
            }

            let retries = self.stats.retries.fetch_add(1, Ordering::Relaxed) + 1;
            if retries == 1 || retries.is_power_of_two() {
                tracing::warn!(
                    retries,
                    pending = self.pending_len(),
                    batch_size = batch.len(),
                    completed,
                    failed,
                    "外部池 Redis release 批处理未完整完成，保留 intent 并重试"
                );
            }
        }
    }

    fn pending_len(&self) -> usize {
        self.state.lock().pending.len()
    }

    fn is_drained(&self) -> bool {
        let state = self.state.lock();
        state.pending.is_empty() && !state.worker_running
    }

    async fn drain(&self, drain_timeout: Duration) -> ExternalPoolReleaseDrainReport {
        let deadline = Instant::now() + drain_timeout;
        let drained = loop {
            if self.is_drained() {
                break true;
            }
            let notified = self.drained_notify.notified();
            if self.is_drained() {
                break true;
            }
            if tokio::time::timeout_at(deadline, notified).await.is_err() {
                break self.is_drained();
            }
        };
        ExternalPoolReleaseDrainReport {
            drained,
            pending: self.pending_len(),
            enqueued: self.stats.enqueued.load(Ordering::Relaxed),
            completed: self.stats.completed.load(Ordering::Relaxed),
            retries: self.stats.retries.load(Ordering::Relaxed),
            worker_starts: self.stats.worker_starts.load(Ordering::Relaxed),
            spawn_failures: self.stats.spawn_failures.load(Ordering::Relaxed),
        }
    }
}

impl ExternalPoolLease {
    fn pending(
        manager: ExternalPoolManager,
        pool_id: u64,
        lease_id: String,
        coordination_epoch: String,
        max_age: Duration,
        release_permit: OwnedSemaphorePermit,
    ) -> Self {
        Self {
            manager,
            pool_id,
            lease_id,
            coordination_epoch,
            state: ExternalPoolLeaseState::Pending,
            max_age,
            heartbeat: None,
            release_permit: Some(release_permit),
        }
    }

    fn degraded_fallback_local(
        manager: ExternalPoolManager,
        pool_id: u64,
        lease_id: String,
        release_permit: OwnedSemaphorePermit,
    ) -> Self {
        Self {
            manager,
            pool_id,
            lease_id,
            coordination_epoch: "degraded-fallback-local".to_string(),
            state: ExternalPoolLeaseState::DegradedFallbackLocal,
            max_age: Duration::from_secs(EXTERNAL_POOL_LEASE_MAX_AGE_SECS),
            heartbeat: None,
            release_permit: Some(release_permit),
        }
    }

    fn disarm(mut self) {
        self.state = ExternalPoolLeaseState::Disarmed;
    }

    fn confirm(&mut self) {
        debug_assert_eq!(self.state, ExternalPoolLeaseState::Pending);
        self.state = ExternalPoolLeaseState::Confirmed;
        self.manager
            .invalidate_external_pool_runtime_capacity_state();
        self.heartbeat = Some(ExternalPoolLeaseHeartbeat::spawn(
            self.manager.clone(),
            self.pool_id,
            self.lease_id.clone(),
            self.coordination_epoch.clone(),
            self.max_age,
        ));
    }

    async fn wait_until_lost(&self) {
        match self.heartbeat.as_ref() {
            Some(heartbeat) => heartbeat.wait_until_lost().await,
            None => std::future::pending().await,
        }
    }
}

impl Drop for ExternalPoolLease {
    fn drop(&mut self) {
        if let Some(heartbeat) = self.heartbeat.take() {
            heartbeat.stop();
        }
        let release_kind = match self.state {
            ExternalPoolLeaseState::Pending => ExternalPoolLeaseReleaseKind::Pending,
            ExternalPoolLeaseState::Confirmed => ExternalPoolLeaseReleaseKind::Confirmed,
            ExternalPoolLeaseState::DegradedFallbackLocal => {
                let _ = self.release_permit.take();
                return;
            }
            ExternalPoolLeaseState::Disarmed => return,
        };
        self.manager
            .invalidate_external_pool_runtime_capacity_state();
        let release_permit = self
            .release_permit
            .take()
            .expect("armed external pool lease must retain release capacity");
        release_external_pool_lease_reliably(
            self.manager.clone(),
            self.pool_id,
            self.lease_id.clone(),
            release_kind,
            release_permit,
        );
    }
}

async fn run_external_pool_lease_heartbeat(
    manager: ExternalPoolManager,
    pool_id: u64,
    lease_id: String,
    coordination_epoch: String,
    max_age: Duration,
    state: Arc<ExternalPoolLeaseHeartbeatState>,
) {
    let max_age_ms = max_age.as_millis().max(300) as u64;
    let interval = Duration::from_millis(
        (max_age_ms / 3)
            .clamp(100, EXTERNAL_POOL_LEASE_TOUCH_INTERVAL_SECS * 1_000)
            .min(max_age_ms / 2),
    );
    let operation_timeout = Duration::from_millis((max_age_ms / 4).clamp(
        50,
        EXTERNAL_POOL_COORDINATOR_REDIS_OPERATION_TIMEOUT.as_millis() as u64,
    ));
    let loss_after = max_age.saturating_sub(operation_timeout).max(interval);
    let retry_delay = Duration::from_millis(EXTERNAL_POOL_LEASE_HEARTBEAT_RETRY_MILLIS)
        .min(interval)
        .max(Duration::from_millis(50));
    let retry_cap = interval.min(Duration::from_secs(30)).max(retry_delay);
    let lease_ttl_secs = max_age.as_secs().saturating_mul(2).max(1) as usize;
    let mut last_success = Instant::now();
    let mut delay = interval;
    let mut consecutive_failures = 0u32;

    loop {
        let loss_deadline = last_success + loss_after;
        tokio::select! {
            _ = tokio::time::sleep(delay) => {}
            _ = tokio::time::sleep_until(loss_deadline) => {
                state.mark_lost();
                tracing::warn!(
                    pool_id,
                    heartbeat_attempts = state.attempts.load(Ordering::Relaxed),
                    heartbeat_failures = state.failures.load(Ordering::Relaxed),
                    "外部池 Redis lease heartbeat 到达 prune 安全截止时间，中止当前上游响应"
                );
                return;
            }
        }
        state.attempts.fetch_add(1, Ordering::Relaxed);
        let touch = tokio::select! {
            touch = timeout(
                operation_timeout,
                manager.touch_pool(
                    pool_id,
                    &lease_id,
                    lease_ttl_secs,
                    &coordination_epoch,
                ),
            ) => touch,
            _ = tokio::time::sleep_until(loss_deadline) => {
                state.mark_lost();
                tracing::warn!(
                    pool_id,
                    heartbeat_attempts = state.attempts.load(Ordering::Relaxed),
                    heartbeat_failures = state.failures.load(Ordering::Relaxed),
                    "外部池 Redis lease heartbeat 操作未在 prune 安全截止时间前完成，中止当前上游响应"
                );
                return;
            }
        };
        match touch {
            Ok(Ok(true)) => {
                last_success = Instant::now();
                delay = interval;
                consecutive_failures = 0;
            }
            Ok(Ok(false)) => {
                state.failures.fetch_add(1, Ordering::Relaxed);
                state.mark_lost();
                tracing::warn!(
                    pool_id,
                    "外部池 Redis lease heartbeat 发现 lease 已丢失，中止当前上游响应"
                );
                return;
            }
            Ok(Err(_)) | Err(_) => {
                state.failures.fetch_add(1, Ordering::Relaxed);
                if Instant::now() >= loss_deadline {
                    state.mark_lost();
                    tracing::warn!(
                        pool_id,
                        heartbeat_attempts = state.attempts.load(Ordering::Relaxed),
                        heartbeat_failures = state.failures.load(Ordering::Relaxed),
                        "外部池 Redis lease heartbeat 在 prune 安全期限前未恢复，中止当前上游响应"
                    );
                    return;
                }
                consecutive_failures = consecutive_failures.saturating_add(1);
                let multiplier = 1u32
                    .checked_shl(consecutive_failures.saturating_sub(1).min(16))
                    .unwrap_or(u32::MAX);
                delay = retry_delay.saturating_mul(multiplier).min(retry_cap);
            }
        }
    }
}

fn release_external_pool_lease_reliably(
    manager: ExternalPoolManager,
    pool_id: u64,
    lease_id: String,
    release_kind: ExternalPoolLeaseReleaseKind,
    release_permit: OwnedSemaphorePermit,
) {
    manager.release_dispatcher.enqueue(
        ExternalPoolReleaseIntent {
            pool_id,
            lease_id,
            release_kind,
        },
        release_permit,
    );
}

async fn release_external_pool_queue_lease_with_retry(
    manager: ExternalPoolManager,
    lease_id: String,
    attempts: usize,
) -> anyhow::Result<bool> {
    let attempts = attempts.max(1);
    let mut last_error = None;
    for attempt in 0..attempts {
        match timeout(
            EXTERNAL_POOL_QUEUE_REDIS_OPERATION_TIMEOUT,
            manager.redis.leave_external_pool_dispatch_queue(&lease_id),
        )
        .await
        {
            Ok(Ok(removed)) => return Ok(removed),
            Ok(Err(err)) => last_error = Some(err),
            Err(_) => {
                last_error = Some(anyhow::anyhow!(
                    "Redis external pool queue release timed out after {}ms",
                    EXTERNAL_POOL_QUEUE_REDIS_OPERATION_TIMEOUT.as_millis()
                ));
            }
        }
        if attempt + 1 < attempts {
            tokio::time::sleep(EXTERNAL_POOL_QUEUE_REDIS_RETRY_DELAY).await;
        }
    }
    Err(last_error.expect("at least one external pool queue release attempt must run"))
}

fn release_external_pool_queue_lease_reliably(manager: ExternalPoolManager, lease_id: String) {
    let fallback_manager = manager.clone();
    let fallback_lease_id = lease_id.clone();
    let admitted = spawn_critical_storage_task("释放外部池 Redis 调度排队 lease", async move {
        release_external_pool_queue_lease_with_retry(manager, lease_id, 2)
            .await
            .map(|_| ())
    });
    if admitted {
        return;
    }
    spawn_external_release_fallback(
        "关键队列拒绝后异步释放外部池 Redis 调度排队 lease",
        async move {
            release_external_pool_queue_lease_with_retry(fallback_manager, fallback_lease_id, 2)
                .await
                .map(|_| ())
        },
    );
}

static EXTERNAL_POOL_RELEASE_FALLBACK_SEMAPHORE: OnceLock<Arc<Semaphore>> = OnceLock::new();
static EXTERNAL_POOL_RELEASE_FALLBACK_ACCEPTED: AtomicU64 = AtomicU64::new(0);
static EXTERNAL_POOL_RELEASE_FALLBACK_REJECTED: AtomicU64 = AtomicU64::new(0);
static EXTERNAL_POOL_RELEASE_FALLBACK_FINISHED: AtomicU64 = AtomicU64::new(0);

fn external_pool_release_fallback_semaphore() -> Arc<Semaphore> {
    EXTERNAL_POOL_RELEASE_FALLBACK_SEMAPHORE
        .get_or_init(|| Arc::new(Semaphore::new(EXTERNAL_POOL_RELEASE_FALLBACK_MAX_IN_FLIGHT)))
        .clone()
}

fn record_external_release_fallback_rejection(description: &'static str, reason: &'static str) {
    let rejected = EXTERNAL_POOL_RELEASE_FALLBACK_REJECTED.fetch_add(1, Ordering::Relaxed) + 1;
    if rejected == 1 || rejected.is_power_of_two() {
        tracing::warn!(
            description,
            reason,
            rejected,
            max_in_flight = EXTERNAL_POOL_RELEASE_FALLBACK_MAX_IN_FLIGHT,
            "外部池 Redis release fallback 已饱和，剩余 lease 将由 TTL 回收"
        );
    }
}

fn spawn_external_release_fallback(
    description: &'static str,
    future: impl Future<Output = anyhow::Result<()>> + Send + 'static,
) -> bool {
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        record_external_release_fallback_rejection(description, "runtime_unavailable");
        return false;
    };
    let Ok(permit) = external_pool_release_fallback_semaphore().try_acquire_owned() else {
        record_external_release_fallback_rejection(description, "fallback_saturated");
        return false;
    };
    EXTERNAL_POOL_RELEASE_FALLBACK_ACCEPTED.fetch_add(1, Ordering::Relaxed);
    handle.spawn(async move {
        if let Err(err) = future.await {
            tracing::error!(description, error = %err, "外部池 Redis release 有界重试失败，将由 TTL 回收");
        }
        // Return the admission permit before publishing completion. Tests and
        // operational gauges use the completion counter as the point at which
        // the fallback slot is reusable; keeping the permit alive through the
        // counter update creates a one-tick race where `finished == accepted`
        // but one semaphore permit is still held.
        drop(permit);
        EXTERNAL_POOL_RELEASE_FALLBACK_FINISHED.fetch_add(1, Ordering::Release);
    });
    true
}

struct ExternalPoolQueueGuard {
    manager: ExternalPoolManager,
    lease_id: String,
    lease_ttl_secs: u64,
    next_renew_at: Option<Instant>,
    released: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ExternalPoolQueueLeasePolicy {
    ttl_secs: u64,
    renewal_required: bool,
}

fn external_pool_queue_lease_policy(max_wait: Option<Duration>) -> ExternalPoolQueueLeasePolicy {
    let Some(max_wait) = max_wait else {
        return ExternalPoolQueueLeasePolicy {
            ttl_secs: EXTERNAL_POOL_QUEUE_LEASE_SAFETY_MARGIN_SECS,
            renewal_required: true,
        };
    };
    let rounded_wait_secs = max_wait
        .as_secs()
        .saturating_add(u64::from(max_wait.subsec_nanos() > 0));
    ExternalPoolQueueLeasePolicy {
        ttl_secs: rounded_wait_secs
            .saturating_add(EXTERNAL_POOL_QUEUE_LEASE_SAFETY_MARGIN_SECS)
            .max(EXTERNAL_POOL_QUEUE_LEASE_SAFETY_MARGIN_SECS),
        renewal_required: false,
    }
}

impl ExternalPoolQueueGuard {
    fn new(
        manager: ExternalPoolManager,
        lease_id: String,
        policy: ExternalPoolQueueLeasePolicy,
    ) -> Self {
        Self {
            manager,
            lease_id,
            lease_ttl_secs: policy.ttl_secs,
            next_renew_at: policy.renewal_required.then(|| {
                let renew_interval_secs = (policy.ttl_secs / 3)
                    .clamp(1, EXTERNAL_POOL_QUEUE_LEASE_RENEW_INTERVAL_MAX_SECS);
                Instant::now() + Duration::from_secs(renew_interval_secs)
            }),
            released: false,
        }
    }

    fn disarm(mut self) {
        self.released = true;
    }

    async fn renew_if_needed(&mut self) -> anyhow::Result<()> {
        if self
            .next_renew_at
            .is_none_or(|renew_at| Instant::now() < renew_at)
        {
            return Ok(());
        }
        let renewed = timeout(
            EXTERNAL_POOL_QUEUE_REDIS_OPERATION_TIMEOUT,
            self.manager
                .redis
                .renew_external_pool_dispatch_queue(&self.lease_id, self.lease_ttl_secs),
        )
        .await
        .map_err(|_| {
            anyhow::anyhow!(
                "Redis external pool queue renewal timed out after {}ms",
                EXTERNAL_POOL_QUEUE_REDIS_OPERATION_TIMEOUT.as_millis()
            )
        })??;
        if !renewed {
            anyhow::bail!("Redis external pool queue lease expired before renewal");
        }
        let renew_interval_secs =
            (self.lease_ttl_secs / 3).clamp(1, EXTERNAL_POOL_QUEUE_LEASE_RENEW_INTERVAL_MAX_SECS);
        self.next_renew_at = Some(Instant::now() + Duration::from_secs(renew_interval_secs));
        Ok(())
    }

    fn release(&mut self) {
        if self.released {
            return;
        }
        self.released = true;
        release_external_pool_queue_lease_reliably(self.manager.clone(), self.lease_id.clone());
    }
}

impl Drop for ExternalPoolQueueGuard {
    fn drop(&mut self) {
        self.release();
    }
}

#[derive(Debug, Clone)]
struct ExternalPoolError {
    status: Option<StatusCode>,
    message: String,
    retryable: bool,
    auto_disable_reason: Option<String>,
    cooldown: Option<(Duration, String)>,
    protocol_error: Option<&'static str>,
    raw_upstream_error: Option<RawUpstreamError>,
}

impl ExternalPoolError {
    fn with_raw_upstream_error(mut self, raw_upstream_error: Option<RawUpstreamError>) -> Self {
        self.raw_upstream_error = raw_upstream_error;
        self
    }
}

#[derive(Debug, Clone, Default)]
struct UsageErrorDiagnostics {
    status_code: Option<u16>,
    source: Option<String>,
    error_id: Option<String>,
    metadata: Option<serde_json::Value>,
    public_error: Option<UsagePublicError>,
    raw_upstream_error: Option<RawUpstreamError>,
}

#[derive(Debug, Clone, Deserialize)]
struct ExternalPoolCooldownState {
    reason: Option<String>,
    #[serde(default)]
    #[allow(dead_code)]
    model: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PoolCapacityWaitReason {
    Full,
    Cooldown,
    ModelUnavailable,
    CoordinatorUnavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PoolCoordinatorUnavailableKind {
    AdmissionSaturated,
    PostgresCircuitOpen,
    PostgresError,
    PostgresTimeout,
    RedisError,
}

impl PoolCoordinatorUnavailableKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::AdmissionSaturated => "admission_saturated",
            Self::PostgresCircuitOpen => "postgres_circuit_open",
            Self::PostgresError => "postgres_error",
            Self::PostgresTimeout => "postgres_timeout",
            Self::RedisError => "redis_error",
        }
    }
}

impl PoolCapacityWaitReason {
    fn as_str(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Cooldown => "cooldown",
            Self::ModelUnavailable => "model_unavailable",
            Self::CoordinatorUnavailable => "coordinator_unavailable",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PoolCooldownScope {
    Pool,
    Model,
}

impl PoolCooldownScope {
    fn as_str(self) -> &'static str {
        match self {
            Self::Pool => "pool",
            Self::Model => "model",
        }
    }
}

#[derive(Debug, Clone)]
struct PoolAcquireUnavailable {
    reason: PoolCapacityWaitReason,
    wait_for: Option<Duration>,
    exclude_pool_for_reselect: bool,
    detail: &'static str,
}

enum PoolAcquireResult {
    Acquired(ExternalPoolLease),
    Unavailable(PoolAcquireUnavailable),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PoolDispatchFenceResult {
    Current,
    Changed,
    CoordinatorUnavailable(ExternalPoolSelectionUnavailable),
}

#[derive(Debug, Clone, Default)]
struct PoolAvailabilitySnapshot {
    model_cooldown_pools: usize,
    eligible_pools: usize,
    available_pools: usize,
    temporary_unavailable_pools: usize,
    coordinator_unavailable: bool,
    coordinator_unavailable_kind: Option<PoolCoordinatorUnavailableKind>,
    invalid_runtime_pools: usize,
    wait_reason: Option<PoolCapacityWaitReason>,
    wait_for: Option<Duration>,
    cooldown_reason: Option<String>,
    cooldown_scope: Option<PoolCooldownScope>,
    cooldown_remaining_secs: Option<u64>,
}

#[derive(Debug, Clone, Default)]
struct PoolSelectionSnapshot {
    selected_pool: Option<ExternalPool>,
    availability: PoolAvailabilitySnapshot,
    degraded_fallback_local_lease: bool,
}

#[derive(Debug, Clone, Default)]
struct PoolRuntimeSnapshot {
    in_flight: u32,
    global_in_flight: u32,
    pool_cooldown_remaining_secs: u64,
    pool_cooldown_reason: Option<String>,
    model_cooldown: Option<(u64, Option<String>)>,
    transient_failure_streak: u32,
    transient_failure_ttl: Option<Duration>,
    /// 被动质量采样状态；`None` 表示无数据，评分时按中性值处理。
    quality: Option<ExternalPoolQualityState>,
}

#[cfg(test)]
#[derive(Debug, Clone)]
struct CachedPoolAvailabilitySnapshot {
    cache_key: String,
    snapshot: PoolAvailabilitySnapshot,
    expires_at: Instant,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SelectionRuntimeSnapshotKey {
    pool_ids: Vec<u64>,
    models: Vec<String>,
}

#[derive(Debug, Clone)]
struct CachedSelectionRuntimeSnapshot {
    key: SelectionRuntimeSnapshotKey,
    snapshots: Vec<Result<PoolRuntimeSnapshot, String>>,
    expires_at: Instant,
}

fn materialize_selection_runtime_snapshots(
    snapshots: Vec<Result<PoolRuntimeSnapshot, String>>,
) -> Vec<anyhow::Result<PoolRuntimeSnapshot>> {
    snapshots
        .into_iter()
        .map(|snapshot| snapshot.map_err(anyhow::Error::msg))
        .collect()
}

#[derive(Debug, Clone)]
struct CachedStaticPoolSnapshot {
    generation: u64,
    pools: Arc<Vec<ExternalPoolEligibility>>,
    fresh_until: Instant,
    stale_until: Instant,
    load_succeeded: bool,
}

#[derive(Debug, Clone)]
struct CachedAuthoritativePoolSnapshot {
    generation: u64,
    result: Result<Arc<Vec<ExternalPool>>, ExternalPoolSelectionUnavailable>,
    fresh_until: Instant,
    stale_until: Instant,
    load_succeeded: bool,
}

struct PoolDispatchFenceFlight {
    result: SyncMutex<Option<PoolDispatchFenceResult>>,
    ready: Notify,
}

#[cfg(test)]
pub(crate) struct TestDispatchAfterPrepareGate {
    pub(crate) prepared: tokio::sync::Barrier,
    pub(crate) resume: tokio::sync::Barrier,
}

#[cfg(test)]
impl TestDispatchAfterPrepareGate {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            prepared: tokio::sync::Barrier::new(2),
            resume: tokio::sync::Barrier::new(2),
        })
    }
}

impl PoolDispatchFenceFlight {
    fn new() -> Self {
        Self {
            result: SyncMutex::new(None),
            ready: Notify::new(),
        }
    }

    fn complete(&self, result: PoolDispatchFenceResult) {
        *self.result.lock() = Some(result);
        self.ready.notify_waiters();
    }

    async fn wait(&self) -> PoolDispatchFenceResult {
        loop {
            if let Some(result) = *self.result.lock() {
                return result;
            }
            let notified = self.ready.notified();
            if let Some(result) = *self.result.lock() {
                return result;
            }
            notified.await;
        }
    }
}

#[derive(Debug, Clone)]
enum CachedStaticPoolSnapshotState {
    Fresh(Arc<Vec<ExternalPoolEligibility>>),
    Stale(Arc<Vec<ExternalPoolEligibility>>),
}

#[derive(Debug, Clone)]
enum CachedAuthoritativePoolSnapshotState {
    Fresh(Result<Arc<Vec<ExternalPool>>, ExternalPoolSelectionUnavailable>),
    Stale(Arc<Vec<ExternalPool>>),
}

#[cfg(test)]
struct StaticPoolBackgroundRefreshActivity {
    in_flight: Arc<AtomicU64>,
}

#[cfg(test)]
impl Drop for StaticPoolBackgroundRefreshActivity {
    fn drop(&mut self) {
        self.in_flight.fetch_sub(1, Ordering::AcqRel);
    }
}

impl PoolAvailabilitySnapshot {
    fn has_temporary_unavailable_pool(&self) -> bool {
        self.temporary_unavailable_pools > 0
    }

    fn default_retry_attempts(&self, payload_guard_retry_enabled: bool) -> usize {
        self.eligible_pools
            .max(1)
            .saturating_add(usize::from(payload_guard_retry_enabled))
    }

    fn mark_cooldown(
        &mut self,
        remaining_secs: u64,
        reason: Option<String>,
        scope: PoolCooldownScope,
    ) {
        let model_unavailable = reason.as_deref() == Some("model_unavailable");
        if scope == PoolCooldownScope::Model && model_unavailable && remaining_secs > 0 {
            self.model_cooldown_pools += 1;
        }
        let remaining_secs = remaining_secs.max(1);
        let wait_for = Duration::from_secs(remaining_secs);
        let should_replace = self
            .wait_for
            .map(|existing| wait_for < existing)
            .unwrap_or(true);
        if should_replace {
            self.wait_for = Some(wait_for);
            self.cooldown_remaining_secs = Some(remaining_secs);
            self.cooldown_reason = reason;
            self.cooldown_scope = Some(scope);
        }
        // The shortest cooldown determines the wakeup, but any waitable pool
        // takes precedence over a model-unavailable pool, in either scan order.
        if model_unavailable {
            self.wait_reason
                .get_or_insert(PoolCapacityWaitReason::ModelUnavailable);
        } else if self.wait_reason != Some(PoolCapacityWaitReason::Full) {
            self.wait_reason = Some(PoolCapacityWaitReason::Cooldown);
        }
    }

    fn capacity_context(&self) -> PoolCapacityWaitContext {
        PoolCapacityWaitContext {
            all_in_model_cooldown: self.eligible_pools > 0
                && self.model_cooldown_pools == self.eligible_pools,
            reason: self.wait_reason.unwrap_or(PoolCapacityWaitReason::Full),
            wait_for: self.wait_for,
            cooldown_reason: self.cooldown_reason.clone(),
            cooldown_scope: self.cooldown_scope,
            cooldown_remaining_secs: self.cooldown_remaining_secs,
            eligible_pools: self.eligible_pools,
            available_pools: self.available_pools,
            temporary_unavailable_pools: self.temporary_unavailable_pools,
            coordinator_unavailable_kind: self.coordinator_unavailable_kind,
        }
    }
}

fn selection_unavailable_snapshot(
    unavailable: ExternalPoolSelectionUnavailable,
) -> PoolSelectionSnapshot {
    PoolSelectionSnapshot {
        selected_pool: None,
        availability: PoolAvailabilitySnapshot {
            temporary_unavailable_pools: 1,
            coordinator_unavailable: true,
            coordinator_unavailable_kind: Some(unavailable.kind.coordinator_kind()),
            wait_reason: Some(PoolCapacityWaitReason::CoordinatorUnavailable),
            wait_for: Some(unavailable.retry_after),
            ..PoolAvailabilitySnapshot::default()
        },
        degraded_fallback_local_lease: false,
    }
}

#[derive(Debug, Clone)]
struct PoolCapacityWaitContext {
    all_in_model_cooldown: bool,
    reason: PoolCapacityWaitReason,
    wait_for: Option<Duration>,
    cooldown_reason: Option<String>,
    cooldown_scope: Option<PoolCooldownScope>,
    cooldown_remaining_secs: Option<u64>,
    eligible_pools: usize,
    available_pools: usize,
    temporary_unavailable_pools: usize,
    coordinator_unavailable_kind: Option<PoolCoordinatorUnavailableKind>,
}

impl PoolCapacityWaitContext {
    fn from_unavailable(unavailable: &PoolAcquireUnavailable) -> Self {
        Self {
            all_in_model_cooldown: false,
            reason: unavailable.reason,
            wait_for: unavailable.wait_for,
            cooldown_reason: None,
            cooldown_scope: None,
            cooldown_remaining_secs: unavailable.wait_for.map(|duration| duration.as_secs()),
            eligible_pools: 0,
            available_pools: 0,
            temporary_unavailable_pools: 0,
            coordinator_unavailable_kind: None,
        }
    }
}

enum ExternalCapacityDecision {
    Retry,
    FinalError(ExternalPoolFinalError),
}

fn default_true() -> bool {
    true
}

fn default_external_pool_revision() -> u64 {
    1
}

fn default_priority() -> i32 {
    100
}

fn default_external_pool_concurrency() -> u32 {
    10
}

pub fn mask_external_pool_key(value: &str) -> String {
    let trimmed = value.trim();
    if trimmed.len() <= 10 {
        return "***".to_string();
    }
    format!(
        "{}...{}",
        &trimmed[..6],
        &trimmed[trimmed.len().saturating_sub(4)..]
    )
}

const EXPLICIT_DIRECT_POLICY_REASON: &str = "explicit_direct";

fn direct_external_policy_static_reason(
    config: &ExternalPoolsConfig,
    endpoint: &str,
    model: &str,
) -> Option<String> {
    if !config.external_pools_enabled || !config.external_direct_policy_enabled {
        return None;
    }
    if !config.external_pool_route_allowed(endpoint) {
        return None;
    }
    if config
        .direct_external_model_rules
        .iter()
        .any(|rule| rule_matches(rule, model))
    {
        return Some(format!("model_rule:{}", model));
    }
    if config
        .direct_external_path_rules
        .iter()
        .any(|rule| rule_matches(rule, endpoint))
    {
        return Some(format!("path_rule:{}", endpoint));
    }
    Some(EXPLICIT_DIRECT_POLICY_REASON.to_string())
}

impl ExternalPoolManager {
    pub fn new(postgres: Arc<PostgresStore>, redis: Arc<RedisStore>) -> Self {
        let capacity_signal = Arc::new(CapacitySignal::default());
        let selection_runtime_snapshot = Arc::new(SyncMutex::new(None));
        let release_dispatcher = ExternalPoolReleaseDispatcher::new(
            redis.clone(),
            capacity_signal.clone(),
            selection_runtime_snapshot.clone(),
        );
        Self {
            postgres,
            redis,
            instance_id: uuid::Uuid::new_v4().to_string(),
            client: external_pool_reqwest_client(
                ExternalPoolWireProfile::Default,
                ExternalPoolTlsProfile::Default,
            ),
            http1_title_case_client: external_pool_reqwest_client(
                ExternalPoolWireProfile::Http1TitleCase,
                ExternalPoolTlsProfile::Default,
            ),
            native_tls_client: external_pool_reqwest_client(
                ExternalPoolWireProfile::Default,
                ExternalPoolTlsProfile::NativeTls,
            ),
            native_tls_http1_title_case_client: external_pool_reqwest_client(
                ExternalPoolWireProfile::Http1TitleCase,
                ExternalPoolTlsProfile::NativeTls,
            ),
            capacity_signal,
            #[cfg(test)]
            availability_cache: Arc::new(SyncMutex::new(None)),
            static_pool_snapshot: Arc::new(SyncMutex::new(None)),
            static_pool_snapshot_generation: Arc::new(AtomicU64::new(0)),
            static_pool_snapshot_refresh_lock: Arc::new(AsyncMutex::new(())),
            authoritative_pool_snapshot: Arc::new(SyncMutex::new(None)),
            authoritative_pool_snapshot_refresh_lock: Arc::new(AsyncMutex::new(())),
            authoritative_pool_snapshot_changed: Arc::new(Notify::new()),
            selection_runtime_snapshot,
            selection_runtime_snapshot_refresh_lock: Arc::new(AsyncMutex::new(())),
            static_pool_snapshot_fresh_ttl: EXTERNAL_POOL_STATIC_SNAPSHOT_FRESH_TTL,
            static_pool_snapshot_stale_ttl: EXTERNAL_POOL_STATIC_SNAPSHOT_STALE_TTL,
            static_pool_snapshot_failure_retry: EXTERNAL_POOL_STATIC_SNAPSHOT_FAILURE_RETRY,
            static_pool_snapshot_refresh_timeout: EXTERNAL_POOL_STATIC_SNAPSHOT_REFRESH_TIMEOUT,
            authoritative_pool_snapshot_query_timeout: EXTERNAL_POOL_SELECTION_POSTGRES_TIMEOUT,
            authoritative_pool_snapshot_wait_timeout:
                EXTERNAL_POOL_AUTHORITATIVE_SNAPSHOT_WAIT_TIMEOUT,
            #[cfg(test)]
            static_pool_snapshot_pg_loads: Arc::new(AtomicU64::new(0)),
            #[cfg(test)]
            static_pool_snapshot_background_refreshes: Arc::new(AtomicU64::new(0)),
            #[cfg(test)]
            static_pool_snapshot_background_in_flight: Arc::new(AtomicU64::new(0)),
            #[cfg(test)]
            authoritative_pool_snapshot_pg_loads: Arc::new(AtomicU64::new(0)),
            coordinator_breaker: Arc::new(ExternalPoolCoordinatorBreaker::default()),
            selection_breaker: Arc::new(ExternalPoolSelectionBreaker::default()),
            selection_saturated: Arc::new(AtomicU64::new(0)),
            dispatch_fence_flights: Arc::new(SyncMutex::new(HashMap::new())),
            #[cfg(test)]
            dispatch_fence_pg_loads: Arc::new(AtomicU64::new(0)),
            #[cfg(test)]
            dispatch_after_prepare_gate: Arc::new(SyncMutex::new(None)),
            #[cfg(test)]
            authoritative_refresh_end_gate: Arc::new(SyncMutex::new(None)),
            observed_pool_data_generation: Arc::new(AtomicU64::new(0)),
            success_reset_recent: Arc::new(SyncMutex::new(HashMap::new())),
            automatic_failover: Arc::default(),
            success_reset_semaphore: Arc::new(Semaphore::new(
                EXTERNAL_POOL_SUCCESS_RESET_MAX_TASKS,
            )),
            quality_sample_semaphore: Arc::new(Semaphore::new(
                EXTERNAL_POOL_QUALITY_SAMPLE_MAX_TASKS,
            )),
            #[cfg(test)]
            success_reset_tasks_started: Arc::new(AtomicU64::new(0)),
            #[cfg(test)]
            success_reset_tasks_in_flight: Arc::new(AtomicU64::new(0)),
            coordinator_reconcile_lock: Arc::new(AsyncMutex::new(())),
            coordinator_epoch: Arc::new(SyncMutex::new(None)),
            coordinator_run_id: Arc::new(SyncMutex::new(None)),
            coordinator_probe_required: Arc::new(AtomicBool::new(true)),
            coordinator_next_probe_ms: Arc::new(AtomicU64::new(0)),
            coordinator_recovery_grace: Duration::from_secs(
                EXTERNAL_POOL_COORDINATOR_RECOVERY_GRACE_SECS,
            ),
            release_dispatcher,
            degraded_fallback_local_leases: Arc::new(SyncMutex::new(HashMap::new())),
            local_mutation_dispatch_trust: Arc::new(SyncMutex::new(HashMap::new())),
        }
    }

    pub async fn drain_release_intents(
        &self,
        drain_timeout: Duration,
    ) -> ExternalPoolReleaseDrainReport {
        self.release_dispatcher.drain(drain_timeout).await
    }

    #[cfg(test)]
    fn with_coordinator_recovery_grace(mut self, recovery_grace: Duration) -> Self {
        self.coordinator_recovery_grace = recovery_grace.max(Duration::from_millis(1));
        self
    }

    #[cfg(test)]
    fn with_static_pool_snapshot_ttl(mut self, ttl: Duration) -> Self {
        self.static_pool_snapshot_fresh_ttl = ttl.max(Duration::from_millis(1));
        self.static_pool_snapshot_stale_ttl = self
            .static_pool_snapshot_stale_ttl
            .max(self.static_pool_snapshot_fresh_ttl);
        self
    }

    #[cfg(test)]
    fn with_static_pool_snapshot_timing(
        mut self,
        fresh_ttl: Duration,
        stale_ttl: Duration,
        failure_retry: Duration,
        refresh_timeout: Duration,
    ) -> Self {
        self.static_pool_snapshot_fresh_ttl = fresh_ttl.max(Duration::from_millis(1));
        self.static_pool_snapshot_stale_ttl = stale_ttl
            .max(self.static_pool_snapshot_fresh_ttl)
            .max(Duration::from_millis(1));
        self.static_pool_snapshot_failure_retry = failure_retry.max(Duration::from_millis(1));
        self.static_pool_snapshot_refresh_timeout = refresh_timeout.max(Duration::from_millis(1));
        self
    }

    #[cfg(test)]
    fn with_authoritative_pool_snapshot_timeouts(
        mut self,
        query_timeout: Duration,
        wait_timeout: Duration,
    ) -> Self {
        self.authoritative_pool_snapshot_query_timeout =
            query_timeout.max(Duration::from_millis(1));
        self.authoritative_pool_snapshot_wait_timeout = wait_timeout.max(Duration::from_millis(1));
        self
    }

    pub fn invalidate_static_pool_snapshot(&self) {
        self.static_pool_snapshot_generation
            .fetch_add(1, Ordering::AcqRel);
        self.static_pool_snapshot.lock().take();
        self.authoritative_pool_snapshot.lock().take();
        self.local_mutation_dispatch_trust.lock().clear();
        self.invalidate_external_pool_policy_state();
    }

    fn static_snapshot_ttls(&self, generation: u64) -> (Duration, Duration) {
        let fresh_ttl = deterministic_duration_jitter(
            self.static_pool_snapshot_fresh_ttl,
            EXTERNAL_POOL_STATIC_SNAPSHOT_JITTER_PERCENT,
            generation ^ 0x4652_4553_48,
        );
        let stale_ttl = deterministic_duration_jitter(
            self.static_pool_snapshot_stale_ttl,
            EXTERNAL_POOL_STATIC_SNAPSHOT_JITTER_PERCENT,
            generation ^ 0x5354_414c_45,
        )
        .max(fresh_ttl);
        (fresh_ttl, stale_ttl)
    }

    fn publish_static_pool_snapshot_arc(
        &self,
        generation: u64,
        pools: Arc<Vec<ExternalPoolEligibility>>,
        load_succeeded: bool,
        fresh_ttl: Duration,
        stale_ttl: Duration,
    ) -> Option<Arc<Vec<ExternalPoolEligibility>>> {
        let now = Instant::now();
        let mut snapshot = self.static_pool_snapshot.lock();
        if self.static_pool_snapshot_generation.load(Ordering::Acquire) != generation {
            return None;
        }
        *snapshot = Some(CachedStaticPoolSnapshot {
            generation,
            pools: pools.clone(),
            fresh_until: now + fresh_ttl,
            stale_until: now + stale_ttl.max(fresh_ttl),
            load_succeeded,
        });
        if self.static_pool_snapshot_generation.load(Ordering::Acquire) != generation {
            snapshot.take();
            return None;
        }
        Some(pools)
    }

    fn publish_authoritative_pool_snapshot_success_arc(
        &self,
        generation: u64,
        pools: Arc<Vec<ExternalPool>>,
        fresh_ttl: Duration,
        stale_ttl: Duration,
    ) -> bool {
        if self.static_pool_snapshot_generation.load(Ordering::Acquire) != generation {
            return false;
        }
        let now = Instant::now();
        let mut snapshot = self.authoritative_pool_snapshot.lock();
        if self.static_pool_snapshot_generation.load(Ordering::Acquire) != generation {
            return false;
        }
        *snapshot = Some(CachedAuthoritativePoolSnapshot {
            generation,
            result: Ok(pools),
            fresh_until: now + fresh_ttl,
            stale_until: now + stale_ttl.max(fresh_ttl),
            load_succeeded: true,
        });
        true
    }

    fn sort_authoritative_pools(pools: &mut [ExternalPool]) {
        pools.sort_by_key(|pool| (pool.priority, pool.id));
    }

    fn sort_static_pool_eligibility(pools: &mut [ExternalPoolEligibility]) {
        pools.sort_by_key(|pool| pool.id);
    }

    fn apply_local_external_pool_snapshot_mutation(
        &self,
        upsert_pool: Option<&ExternalPool>,
        delete_pool_id: Option<u64>,
    ) {
        let generation = self
            .static_pool_snapshot_generation
            .fetch_add(1, Ordering::AcqRel)
            .wrapping_add(1);
        let now = Instant::now();
        let delete_pool_id = delete_pool_id.or_else(|| upsert_pool.map(|pool| pool.id));
        let upsert_pool_id = upsert_pool.map(|pool| pool.id);

        let previous_static_pools = self
            .static_pool_snapshot
            .lock()
            .as_ref()
            .filter(|snapshot| {
                snapshot.generation.wrapping_add(1) == generation
                    && snapshot.load_succeeded
                    && snapshot.stale_until > now
            })
            .map(|snapshot| snapshot.pools.as_ref().clone());
        let had_previous_static_pools = previous_static_pools.is_some();
        let mut static_pools = previous_static_pools.unwrap_or_default();
        static_pools.retain(|pool| Some(pool.id) != delete_pool_id);
        if let Some(pool) = upsert_pool {
            static_pools.push(external_pool_eligibility_from_pool(pool));
        }
        Self::sort_static_pool_eligibility(&mut static_pools);
        // 只有手里有一份未过期的完整旧快照时才能就地合并本次变更；旧快照已过期时直接作废，
        // 让下一次读取从 PgSQL 读全量。否则"只含本次变更账号"的快照会被当成完整列表，
        // 其它账号在新快照过期前全部不可调度（低流量 30 秒无请求后编辑账号即触发）。
        if had_previous_static_pools {
            let (static_fresh_ttl, static_stale_ttl) = self.static_snapshot_ttls(generation);
            let _ = self.publish_static_pool_snapshot_arc(
                generation,
                Arc::new(static_pools),
                true,
                static_fresh_ttl,
                static_stale_ttl,
            );
        } else {
            self.static_pool_snapshot.lock().take();
        }

        let previous_authoritative_pools = self
            .authoritative_pool_snapshot
            .lock()
            .as_ref()
            .filter(|snapshot| {
                snapshot.generation.wrapping_add(1) == generation
                    && snapshot.load_succeeded
                    && snapshot.fresh_until > now
                    && snapshot
                        .result
                        .as_ref()
                        .is_ok_and(|pools| !pools.is_empty())
            })
            .and_then(|snapshot| {
                snapshot
                    .result
                    .as_ref()
                    .ok()
                    .map(|pools| pools.as_ref().clone())
            });
        let had_previous_authoritative_pools = previous_authoritative_pools.is_some();
        let mut authoritative_pools = previous_authoritative_pools.unwrap_or_default();
        authoritative_pools.retain(|pool| Some(pool.id) != delete_pool_id);
        if let Some(pool) = upsert_pool {
            authoritative_pools.push(pool.clone());
        }
        Self::sort_authoritative_pools(&mut authoritative_pools);
        // 同上：没有未过期的完整旧快照就不发布局部快照，交给下一次读取走 PgSQL 全量加载。
        if had_previous_authoritative_pools {
            let _ = self.publish_authoritative_pool_snapshot_success_arc(
                generation,
                Arc::new(authoritative_pools),
                EXTERNAL_POOL_LOCAL_MUTATION_AUTHORITATIVE_FRESH_TTL,
                EXTERNAL_POOL_AUTHORITATIVE_SNAPSHOT_STALE_TTL,
            );
        } else {
            self.authoritative_pool_snapshot.lock().take();
        }

        let mut trust = self.local_mutation_dispatch_trust.lock();
        if let Some(pool_id) = delete_pool_id {
            trust.retain(|(existing_pool_id, _), _| *existing_pool_id != pool_id);
        }
        if let Some(pool) = upsert_pool.filter(|pool| {
            pool.api_key
                .as_deref()
                .is_some_and(|key| !key.trim().is_empty())
        }) {
            trust.insert(
                (pool.id, pool.revision),
                now + EXTERNAL_POOL_LOCAL_MUTATION_DISPATCH_TRUST_TTL,
            );
        }
        match upsert_pool_id {
            Some(pool_id) if upsert_pool_id != delete_pool_id => {
                trust.retain(|(existing_pool_id, revision), _| {
                    *existing_pool_id != pool_id
                        || Some(*revision) == upsert_pool.map(|pool| pool.revision)
                });
            }
            _ => {}
        }
        self.invalidate_external_pool_policy_state();
    }

    pub fn notify_external_pool_data_changed_with_local_pool(
        &self,
        reason: &'static str,
        pool: &ExternalPool,
    ) {
        self.apply_local_external_pool_snapshot_mutation(Some(pool), None);
        self.publish_external_pool_data_changed_async(reason, Some(pool.id));
    }

    pub fn notify_external_pool_deleted(&self, reason: &'static str, pool_id: u64) {
        self.apply_local_external_pool_snapshot_mutation(None, Some(pool_id));
        self.publish_external_pool_data_changed_async(reason, Some(pool_id));
    }

    pub fn invalidate_external_pool_policy_state(&self) {
        self.selection_runtime_snapshot.lock().take();
        #[cfg(test)]
        self.availability_cache.lock().take();
    }

    fn invalidate_external_pool_runtime_capacity_state(&self) {
        self.selection_runtime_snapshot.lock().take();
        #[cfg(test)]
        self.availability_cache.lock().take();
    }

    fn observe_pool_data_generation(&self, generation: u64) -> bool {
        let mut observed = self.observed_pool_data_generation.load(Ordering::Acquire);
        loop {
            if generation <= observed {
                return false;
            }
            match self.observed_pool_data_generation.compare_exchange_weak(
                observed,
                generation,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    self.invalidate_static_pool_snapshot();
                    return true;
                }
                Err(current) => observed = current,
            }
        }
    }

    pub fn observe_external_pool_data_event(&self, payload: &str) -> bool {
        let value = match serde_json::from_str::<serde_json::Value>(payload) {
            Ok(value) => value,
            Err(_) => return false,
        };
        let generation = value.get("generation").and_then(serde_json::Value::as_u64);
        let origin = value.get("origin").and_then(serde_json::Value::as_str);
        if origin.is_some_and(|origin| origin == self.instance_id) {
            if let Some(generation) = generation {
                self.observed_pool_data_generation
                    .fetch_max(generation, Ordering::AcqRel);
            }
            return false;
        }
        generation.is_some_and(|generation| self.observe_pool_data_generation(generation))
    }

    pub async fn publish_external_pool_data_changed(
        &self,
        reason: &str,
        pool_id: Option<u64>,
    ) -> anyhow::Result<u64> {
        self.invalidate_static_pool_snapshot();
        let generation = self
            .redis
            .publish_external_pool_data_changed(reason, pool_id)
            .await?;
        self.observed_pool_data_generation
            .fetch_max(generation, Ordering::AcqRel);
        Ok(generation)
    }

    fn publish_external_pool_data_changed_async(&self, reason: &'static str, pool_id: Option<u64>) {
        let redis = self.redis.clone();
        let observed_generation = self.observed_pool_data_generation.clone();
        let origin = self.instance_id.clone();
        tokio::spawn(async move {
            match redis
                .publish_external_pool_data_changed_with_origin(
                    reason,
                    pool_id,
                    Some(origin.as_str()),
                )
                .await
            {
                Ok(generation) => {
                    observed_generation.fetch_max(generation, Ordering::AcqRel);
                }
                Err(err) => tracing::warn!(
                    reason,
                    pool_id = ?pool_id,
                    error = %err,
                    "发布外部池数据跨实例失效通知失败"
                ),
            }
        });
    }

    fn static_pool_snapshot_state(&self, generation: u64) -> Option<CachedStaticPoolSnapshotState> {
        let now = Instant::now();
        let snapshot = self.static_pool_snapshot.lock();
        let cached = snapshot
            .as_ref()
            .filter(|cached| cached.generation == generation && cached.stale_until > now)?;
        Some(if cached.fresh_until > now {
            CachedStaticPoolSnapshotState::Fresh(cached.pools.clone())
        } else {
            CachedStaticPoolSnapshotState::Stale(cached.pools.clone())
        })
    }

    fn spawn_static_pool_snapshot_refresh(
        &self,
        generation: u64,
        refresh_guard: OwnedMutexGuard<()>,
    ) {
        #[cfg(test)]
        let activity = {
            self.static_pool_snapshot_background_refreshes
                .fetch_add(1, Ordering::Relaxed);
            self.static_pool_snapshot_background_in_flight
                .fetch_add(1, Ordering::AcqRel);
            StaticPoolBackgroundRefreshActivity {
                in_flight: self.static_pool_snapshot_background_in_flight.clone(),
            }
        };
        let manager = self.clone();
        tokio::spawn(async move {
            #[cfg(test)]
            let _activity = activity;
            let deadline = Instant::now() + manager.static_pool_snapshot_refresh_timeout;
            let _ = manager
                .refresh_static_pool_snapshot(generation, refresh_guard, deadline)
                .await;
        });
    }

    fn maybe_spawn_static_pool_snapshot_refresh(&self, generation: u64) {
        let Ok(refresh_guard) = self
            .static_pool_snapshot_refresh_lock
            .clone()
            .try_lock_owned()
        else {
            return;
        };
        self.spawn_static_pool_snapshot_refresh(generation, refresh_guard);
    }

    fn publish_static_pool_snapshot_success(
        &self,
        generation: u64,
        pools: Vec<ExternalPoolEligibility>,
    ) -> Option<Arc<Vec<ExternalPoolEligibility>>> {
        let pools = Arc::new(pools);
        let (fresh_ttl, stale_ttl) = self.static_snapshot_ttls(generation);
        self.publish_static_pool_snapshot_arc(generation, pools, true, fresh_ttl, stale_ttl)
    }

    fn publish_static_pool_snapshot_failure(
        &self,
        generation: u64,
    ) -> Option<Arc<Vec<ExternalPoolEligibility>>> {
        let now = Instant::now();
        let failure_retry = deterministic_duration_jitter(
            self.static_pool_snapshot_failure_retry,
            EXTERNAL_POOL_STATIC_SNAPSHOT_JITTER_PERCENT,
            generation ^ 0x4641_494c,
        );
        let stale_ttl = deterministic_duration_jitter(
            self.static_pool_snapshot_stale_ttl,
            EXTERNAL_POOL_STATIC_SNAPSHOT_JITTER_PERCENT,
            generation ^ 0x5354_414c_45,
        );
        let mut snapshot = self.static_pool_snapshot.lock();
        if self.static_pool_snapshot_generation.load(Ordering::Acquire) != generation {
            return None;
        }
        let preserved = snapshot.as_ref().filter(|cached| {
            cached.generation == generation && cached.load_succeeded && cached.stale_until > now
        });
        let (pools, fresh_until, stale_until, load_succeeded) = match preserved {
            Some(cached) => (
                cached.pools.clone(),
                (now + failure_retry).min(cached.stale_until),
                cached.stale_until,
                true,
            ),
            None => (
                Arc::new(Vec::new()),
                now + failure_retry,
                now + stale_ttl,
                false,
            ),
        };
        *snapshot = Some(CachedStaticPoolSnapshot {
            generation,
            pools: pools.clone(),
            fresh_until,
            stale_until: stale_until.max(fresh_until),
            load_succeeded,
        });
        if self.static_pool_snapshot_generation.load(Ordering::Acquire) != generation {
            snapshot.take();
            return None;
        }
        Some(pools)
    }

    async fn refresh_static_pool_snapshot(
        &self,
        generation: u64,
        _refresh_guard: OwnedMutexGuard<()>,
        deadline: Instant,
    ) -> Option<Arc<Vec<ExternalPoolEligibility>>> {
        if self.static_pool_snapshot_generation.load(Ordering::Acquire) != generation {
            return None;
        }

        #[cfg(test)]
        self.static_pool_snapshot_pg_loads
            .fetch_add(1, Ordering::Relaxed);
        let started = Instant::now();
        let pools =
            match tokio::time::timeout_at(deadline, self.postgres.list_external_pool_eligibility())
                .await
            {
                Ok(Ok(pools)) => pools,
                Ok(Err(err)) => {
                    tracing::warn!(
                        error = %err,
                        snapshot_generation = generation,
                        refresh_ms = started.elapsed().as_millis(),
                        "加载外部池静态资格快照失败，短期负缓存后重试"
                    );
                    return self.publish_static_pool_snapshot_failure(generation);
                }
                Err(_) => {
                    tracing::warn!(
                        snapshot_generation = generation,
                        refresh_timeout_ms = self.static_pool_snapshot_refresh_timeout.as_millis(),
                        "加载外部池静态资格快照超时，短期负缓存后重试"
                    );
                    return self.publish_static_pool_snapshot_failure(generation);
                }
            };
        self.publish_static_pool_snapshot_success(generation, pools)
    }

    async fn load_static_pool_snapshot(&self) -> Arc<Vec<ExternalPoolEligibility>> {
        let generation = self.static_pool_snapshot_generation.load(Ordering::Acquire);
        match self.static_pool_snapshot_state(generation) {
            Some(CachedStaticPoolSnapshotState::Fresh(pools)) => return pools,
            Some(CachedStaticPoolSnapshotState::Stale(pools)) => {
                self.maybe_spawn_static_pool_snapshot_refresh(generation);
                return pools;
            }
            None => {}
        }

        let deadline = Instant::now() + self.static_pool_snapshot_refresh_timeout;
        let refresh_guard = match tokio::time::timeout_at(
            deadline,
            self.static_pool_snapshot_refresh_lock.clone().lock_owned(),
        )
        .await
        {
            Ok(refresh_guard) => refresh_guard,
            Err(_) => return Arc::new(Vec::new()),
        };
        let generation = self.static_pool_snapshot_generation.load(Ordering::Acquire);
        match self.static_pool_snapshot_state(generation) {
            Some(CachedStaticPoolSnapshotState::Fresh(pools)) => pools,
            Some(CachedStaticPoolSnapshotState::Stale(pools)) => {
                self.spawn_static_pool_snapshot_refresh(generation, refresh_guard);
                pools
            }
            None => self
                .refresh_static_pool_snapshot(generation, refresh_guard, deadline)
                .await
                .unwrap_or_else(|| Arc::new(Vec::new())),
        }
    }

    #[cfg(test)]
    fn static_pool_snapshot_pg_loads_for_test(&self) -> u64 {
        self.static_pool_snapshot_pg_loads.load(Ordering::Acquire)
    }

    #[cfg(test)]
    fn static_pool_snapshot_generation_for_test(&self) -> u64 {
        self.static_pool_snapshot_generation.load(Ordering::Acquire)
    }

    #[cfg(test)]
    fn static_pool_snapshot_cached_generation_for_test(&self) -> Option<u64> {
        self.static_pool_snapshot
            .lock()
            .as_ref()
            .map(|snapshot| snapshot.generation)
    }

    #[cfg(test)]
    fn static_pool_snapshot_background_refreshes_for_test(&self) -> u64 {
        self.static_pool_snapshot_background_refreshes
            .load(Ordering::Acquire)
    }

    #[cfg(test)]
    fn static_pool_snapshot_background_in_flight_for_test(&self) -> u64 {
        self.static_pool_snapshot_background_in_flight
            .load(Ordering::Acquire)
    }

    #[cfg(test)]
    fn static_pool_snapshot_pool_count_for_test(&self) -> Option<usize> {
        self.static_pool_snapshot
            .lock()
            .as_ref()
            .map(|snapshot| snapshot.pools.len())
    }

    fn cached_authoritative_pool_snapshot(
        &self,
        generation: u64,
    ) -> Option<CachedAuthoritativePoolSnapshotState> {
        let now = Instant::now();
        self.authoritative_pool_snapshot
            .lock()
            .as_ref()
            .filter(|snapshot| snapshot.generation == generation && snapshot.stale_until > now)
            .map(|snapshot| {
                if snapshot.fresh_until > now {
                    CachedAuthoritativePoolSnapshotState::Fresh(snapshot.result.clone())
                } else {
                    match &snapshot.result {
                        Ok(pools) => CachedAuthoritativePoolSnapshotState::Stale(pools.clone()),
                        Err(err) => CachedAuthoritativePoolSnapshotState::Fresh(Err(err.clone())),
                    }
                }
            })
    }

    fn publish_authoritative_pool_snapshot(
        &self,
        generation: u64,
        result: Result<Arc<Vec<ExternalPool>>, ExternalPoolSelectionUnavailable>,
    ) -> bool {
        if self.static_pool_snapshot_generation.load(Ordering::Acquire) != generation {
            return false;
        }
        let now = Instant::now();
        let mut snapshot = self.authoritative_pool_snapshot.lock();
        if self.static_pool_snapshot_generation.load(Ordering::Acquire) != generation {
            return false;
        }
        let result = match result {
            Ok(pools) => Ok(pools),
            Err(err) => {
                let existing_pools = snapshot
                    .as_ref()
                    .filter(|existing| {
                        existing.generation == generation
                            && existing.stale_until > now
                            && existing.result.is_ok()
                    })
                    .and_then(|existing| match &existing.result {
                        Ok(pools) => Some((existing.stale_until, pools.clone())),
                        Err(_) => None,
                    });
                if let Some((stale_until, pools)) = existing_pools {
                    *snapshot = Some(CachedAuthoritativePoolSnapshot {
                        generation,
                        result: Ok(pools),
                        fresh_until: now + EXTERNAL_POOL_AUTHORITATIVE_SNAPSHOT_FAILURE_RETRY,
                        stale_until,
                        load_succeeded: false,
                    });
                    return true;
                }
                Err(err)
            }
        };
        let load_succeeded = result.is_ok();
        let (fresh_until, stale_until) = if result.is_ok() {
            (
                now + EXTERNAL_POOL_AUTHORITATIVE_SNAPSHOT_TTL,
                now + EXTERNAL_POOL_AUTHORITATIVE_SNAPSHOT_STALE_TTL,
            )
        } else {
            let retry_until = now + EXTERNAL_POOL_AUTHORITATIVE_SNAPSHOT_FAILURE_RETRY;
            (retry_until, retry_until)
        };
        *snapshot = Some(CachedAuthoritativePoolSnapshot {
            generation,
            result,
            fresh_until,
            stale_until,
            load_succeeded,
        });
        true
    }

    fn spawn_authoritative_pool_snapshot_refresh(
        &self,
        generation: u64,
        refresh_guard: OwnedMutexGuard<()>,
    ) {
        let manager = self.clone();
        tokio::spawn(async move {
            manager
                .refresh_authoritative_pool_snapshot(generation, refresh_guard)
                .await;
        });
    }

    fn maybe_spawn_authoritative_pool_snapshot_refresh(&self, generation: u64) {
        let Ok(refresh_guard) = self
            .authoritative_pool_snapshot_refresh_lock
            .clone()
            .try_lock_owned()
        else {
            return;
        };
        self.spawn_authoritative_pool_snapshot_refresh(generation, refresh_guard);
    }

    fn cached_static_pool_snapshot_for_local_route(
        &self,
    ) -> Option<Arc<Vec<ExternalPoolEligibility>>> {
        let generation = self.static_pool_snapshot_generation.load(Ordering::Acquire);
        match self.static_pool_snapshot_state(generation) {
            Some(CachedStaticPoolSnapshotState::Fresh(pools)) => Some(pools),
            Some(CachedStaticPoolSnapshotState::Stale(pools)) => {
                self.maybe_spawn_static_pool_snapshot_refresh(generation);
                Some(pools)
            }
            None => {
                self.maybe_spawn_static_pool_snapshot_refresh(generation);
                None
            }
        }
    }

    fn cached_authoritative_pool_snapshot_for_local_route(&self) -> Option<Arc<Vec<ExternalPool>>> {
        let generation = self.static_pool_snapshot_generation.load(Ordering::Acquire);
        match self.cached_authoritative_pool_snapshot(generation) {
            Some(CachedAuthoritativePoolSnapshotState::Fresh(Ok(pools))) => Some(pools),
            Some(CachedAuthoritativePoolSnapshotState::Fresh(Err(err))) => {
                tracing::debug!(
                    unavailable_kind = err.kind.as_str(),
                    retry_after_ms = err.retry_after.as_millis() as u64,
                    "外部池权威快照当前不可用；本地主路径保持本地调度语义"
                );
                None
            }
            Some(CachedAuthoritativePoolSnapshotState::Stale(pools)) => {
                self.maybe_spawn_authoritative_pool_snapshot_refresh(generation);
                Some(pools)
            }
            None => {
                self.maybe_spawn_authoritative_pool_snapshot_refresh(generation);
                None
            }
        }
    }

    async fn refresh_authoritative_pool_snapshot(
        &self,
        generation: u64,
        refresh_guard: OwnedMutexGuard<()>,
    ) {
        let result = match self.selection_breaker.try_begin() {
            Ok(permit) => {
                #[cfg(test)]
                self.authoritative_pool_snapshot_pg_loads
                    .fetch_add(1, Ordering::Relaxed);
                match timeout(
                    self.authoritative_pool_snapshot_query_timeout,
                    self.postgres.list_dispatchable_external_pools(),
                )
                .await
                {
                    Ok(Ok(pools)) => {
                        permit.success();
                        Ok(Arc::new(pools))
                    }
                    Ok(Err(_)) => {
                        permit.failure(ExternalPoolSelectionFailureKind::PostgresError);
                        Err(ExternalPoolSelectionUnavailable {
                            kind: ExternalPoolSelectionFailureKind::PostgresError,
                            retry_after: EXTERNAL_POOL_SELECTION_RETRY_AFTER,
                        })
                    }
                    Err(_) => {
                        permit.failure(ExternalPoolSelectionFailureKind::PostgresTimeout);
                        Err(ExternalPoolSelectionUnavailable {
                            kind: ExternalPoolSelectionFailureKind::PostgresTimeout,
                            retry_after: EXTERNAL_POOL_SELECTION_RETRY_AFTER,
                        })
                    }
                }
            }
            Err(unavailable) => {
                if unavailable.kind == ExternalPoolSelectionFailureKind::AdmissionSaturated {
                    self.selection_saturated.fetch_add(1, Ordering::Relaxed);
                }
                Err(unavailable)
            }
        };
        self.publish_authoritative_pool_snapshot(generation, result);
        // Release the refresh lock before waking waiters. A caller that arrived after the snapshot
        // was invalidated could not take the lock and is waiting for this notification; woken
        // with the lock still held, it would find the lock taken again and wait for a
        // notification that never comes, until its wait timeout.
        drop(refresh_guard);
        self.authoritative_pool_snapshot_changed.notify_waiters();
        #[cfg(test)]
        self.wait_at_authoritative_refresh_end_gate().await;
    }

    #[cfg(test)]
    fn set_authoritative_refresh_end_gate(&self, gate: Arc<TestDispatchAfterPrepareGate>) {
        *self.authoritative_refresh_end_gate.lock() = Some(gate);
    }

    /// Holds a finished refresh before its task returns, as a busy runtime can after the
    /// refresh has woken its waiters. Callers must not depend on this task running again.
    #[cfg(test)]
    async fn wait_at_authoritative_refresh_end_gate(&self) {
        let gate = self.authoritative_refresh_end_gate.lock().take();
        if let Some(gate) = gate {
            gate.prepared.wait().await;
            gate.resume.wait().await;
        }
    }

    async fn load_authoritative_pool_snapshot(
        &self,
    ) -> Result<Arc<Vec<ExternalPool>>, ExternalPoolSelectionUnavailable> {
        self.load_authoritative_snapshot_with_staleness(true).await
    }

    async fn load_authoritative_snapshot_with_staleness(
        &self,
        allow_stale: bool,
    ) -> Result<Arc<Vec<ExternalPool>>, ExternalPoolSelectionUnavailable> {
        let deadline = Instant::now() + self.authoritative_pool_snapshot_wait_timeout;
        loop {
            let changed = self.authoritative_pool_snapshot_changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();

            let generation = self.static_pool_snapshot_generation.load(Ordering::Acquire);
            match self.cached_authoritative_pool_snapshot(generation) {
                Some(CachedAuthoritativePoolSnapshotState::Fresh(result)) => return result,
                Some(CachedAuthoritativePoolSnapshotState::Stale(pools)) if allow_stale => {
                    self.maybe_spawn_authoritative_pool_snapshot_refresh(generation);
                    return Ok(pools);
                }
                _ => {}
            }
            if let Ok(refresh_guard) = self
                .authoritative_pool_snapshot_refresh_lock
                .clone()
                .try_lock_owned()
            {
                let generation = self.static_pool_snapshot_generation.load(Ordering::Acquire);
                match self.cached_authoritative_pool_snapshot(generation) {
                    Some(CachedAuthoritativePoolSnapshotState::Fresh(result)) => return result,
                    Some(CachedAuthoritativePoolSnapshotState::Stale(pools)) => {
                        self.spawn_authoritative_pool_snapshot_refresh(generation, refresh_guard);
                        if allow_stale {
                            return Ok(pools);
                        }
                    }
                    None => {
                        self.spawn_authoritative_pool_snapshot_refresh(generation, refresh_guard)
                    }
                }
            }

            let generation = self.static_pool_snapshot_generation.load(Ordering::Acquire);
            match self.cached_authoritative_pool_snapshot(generation) {
                Some(CachedAuthoritativePoolSnapshotState::Fresh(result)) => return result,
                Some(CachedAuthoritativePoolSnapshotState::Stale(pools)) if allow_stale => {
                    return Ok(pools);
                }
                _ => {}
            }
            if tokio::time::timeout_at(deadline, changed.as_mut())
                .await
                .is_err()
            {
                return Err(ExternalPoolSelectionUnavailable {
                    kind: ExternalPoolSelectionFailureKind::PostgresTimeout,
                    retry_after: EXTERNAL_POOL_SELECTION_RETRY_AFTER,
                });
            }
        }
    }

    #[cfg(test)]
    fn authoritative_pool_snapshot_pg_loads_for_test(&self) -> u64 {
        self.authoritative_pool_snapshot_pg_loads
            .load(Ordering::Acquire)
    }

    fn mark_external_pool_coordinator_probe_required(&self) {
        self.coordinator_probe_required
            .store(true, Ordering::Release);
        self.coordinator_next_probe_ms.store(0, Ordering::Release);
    }

    fn local_mutation_dispatch_trusted(&self, pool: &ExternalPool) -> bool {
        let now = Instant::now();
        let mut trust = self.local_mutation_dispatch_trust.lock();
        trust.retain(|_, expires_at| *expires_at > now);
        trust
            .get(&(pool.id, pool.revision))
            .is_some_and(|expires_at| *expires_at > now)
    }

    async fn external_pool_coordination_epoch(&self) -> anyhow::Result<String> {
        let now_ms = external_pool_coordination_monotonic_ms();
        let cached_epoch = self.coordinator_epoch.lock().clone();
        if let Some(epoch) = cached_epoch.filter(|_| {
            !self.coordinator_probe_required.load(Ordering::Acquire)
                && now_ms < self.coordinator_next_probe_ms.load(Ordering::Acquire)
        }) {
            return Ok(epoch);
        }
        let _local_lock = self.coordinator_reconcile_lock.lock().await;
        let now_ms = external_pool_coordination_monotonic_ms();
        let probe_required = self.coordinator_probe_required.load(Ordering::Acquire);
        let cached_epoch = self.coordinator_epoch.lock().clone();
        let cached_run_id = self.coordinator_run_id.lock().clone();
        if let Some(epoch) = cached_epoch.clone().filter(|_| {
            !probe_required && now_ms < self.coordinator_next_probe_ms.load(Ordering::Acquire)
        }) {
            return Ok(epoch);
        }

        let current_run_id = self.redis.external_pool_redis_run_id().await?;
        match (cached_epoch.as_ref(), cached_run_id.as_ref()) {
            (Some(epoch), Some(run_id)) if *run_id == current_run_id => {
                if !probe_required {
                    self.record_external_pool_coordinator_probe(&current_run_id, epoch);
                    return Ok(epoch.clone());
                }
                match self
                    .redis
                    .external_pool_coordinator_guard_state_for_epoch(epoch)
                    .await?
                {
                    ExternalPoolCoordinatorGuardState::Ready { .. }
                    | ExternalPoolCoordinatorGuardState::Recovering { .. } => {
                        self.record_external_pool_coordinator_probe(&current_run_id, epoch);
                        return Ok(epoch.clone());
                    }
                    ExternalPoolCoordinatorGuardState::EpochMismatch { .. } => {}
                }
            }
            _ => {}
        }

        self.reconcile_external_pool_coordinator_guard(current_run_id)
            .await
    }

    fn record_external_pool_coordinator_probe(&self, run_id: &str, epoch: &str) {
        *self.coordinator_run_id.lock() = Some(run_id.to_string());
        *self.coordinator_epoch.lock() = Some(epoch.to_string());
        self.coordinator_probe_required
            .store(false, Ordering::Release);
        self.coordinator_next_probe_ms.store(
            external_pool_coordination_monotonic_ms().saturating_add(
                Duration::from_secs(EXTERNAL_POOL_COORDINATOR_RUN_ID_PROBE_INTERVAL_SECS)
                    .as_millis() as u64,
            ),
            Ordering::Release,
        );
    }

    async fn reconcile_external_pool_coordinator_guard(
        &self,
        mut current_run_id: String,
    ) -> anyhow::Result<String> {
        let mut postgres = self.postgres.pool().acquire().await?;
        sqlx::query("SELECT pg_advisory_lock($1)")
            .bind(EXTERNAL_POOL_COORDINATOR_POSTGRES_LOCK_ID)
            .execute(&mut *postgres)
            .await?;

        let result = async {
            current_run_id = self.redis.external_pool_redis_run_id().await?;
            let existing: Option<serde_json::Value> =
                sqlx::query_scalar("SELECT config FROM runtime_config WHERE id = $1")
                    .bind(EXTERNAL_POOL_COORDINATOR_RUNTIME_CONFIG_ID)
                    .fetch_optional(&mut *postgres)
                    .await?;
            let existing_run_id = existing
                .as_ref()
                .and_then(|value| value.get("redisRunId"))
                .and_then(serde_json::Value::as_str);
            let existing_epoch = existing
                .as_ref()
                .and_then(|value| value.get("coordinationEpoch"))
                .and_then(serde_json::Value::as_str)
                .filter(|value| !value.is_empty());

            let existing_epoch =
                existing_epoch.filter(|_| existing_run_id == Some(current_run_id.as_str()));
            if let Some(epoch) = existing_epoch {
                match self
                    .redis
                    .external_pool_coordinator_guard_state_for_epoch(epoch)
                    .await?
                {
                    ExternalPoolCoordinatorGuardState::Ready { .. }
                    | ExternalPoolCoordinatorGuardState::Recovering { .. } => {
                        return Ok(epoch.to_string());
                    }
                    ExternalPoolCoordinatorGuardState::EpochMismatch { .. } => {}
                }
            }

            let recovery_required = existing.is_some();
            let coordination_epoch = uuid::Uuid::new_v4().to_string();
            let coordination_record = json!({
                "redisRunId": current_run_id,
                "coordinationEpoch": coordination_epoch,
            });
            sqlx::query(
                r#"
                INSERT INTO runtime_config (id, config, updated_at)
                VALUES ($1, $2, now())
                ON CONFLICT (id) DO UPDATE
                SET config = EXCLUDED.config,
                    version = runtime_config.version + 1,
                    updated_at = now()
                "#,
            )
            .bind(EXTERNAL_POOL_COORDINATOR_RUNTIME_CONFIG_ID)
            .bind(coordination_record)
            .execute(&mut *postgres)
            .await?;
            self.redis
                .install_external_pool_coordinator_guard(
                    &coordination_epoch,
                    if recovery_required {
                        self.coordinator_recovery_grace
                    } else {
                        Duration::ZERO
                    },
                )
                .await?;
            let confirmed_run_id = self.redis.external_pool_redis_run_id().await?;
            if confirmed_run_id != current_run_id {
                anyhow::bail!(
                    "Redis restarted while external pool coordinator epoch was installed"
                );
            }
            Ok(coordination_epoch)
        }
        .await;
        let unlock = sqlx::query("SELECT pg_advisory_unlock($1)")
            .bind(EXTERNAL_POOL_COORDINATOR_POSTGRES_LOCK_ID)
            .execute(&mut *postgres)
            .await;
        match result {
            Ok(epoch) => {
                unlock?;
                self.record_external_pool_coordinator_probe(&current_run_id, &epoch);
                Ok(epoch)
            }
            Err(err) => {
                let _ = unlock;
                self.mark_external_pool_coordinator_probe_required();
                Err(err)
            }
        }
    }

    pub async fn status(
        &self,
        config: &ExternalPoolsConfig,
    ) -> anyhow::Result<Vec<ExternalPoolStatus>> {
        let pools = self.postgres.list_external_pools(true).await?;
        let pool_ids = pools.iter().map(|pool| pool.id).collect::<Vec<_>>();
        let runtimes = self.load_pool_runtime_snapshots(&pool_ids, &[]).await?;
        let mut statuses = Vec::with_capacity(pools.len());
        for (pool, runtime) in pools.into_iter().zip(runtimes) {
            let Ok(runtime) = runtime else {
                statuses.push(ExternalPoolStatus {
                    pool,
                    in_flight: 0,
                    cooldown_remaining_secs: 0,
                    cooldown_reason: None,
                    transient_failure_streak: 0,
                    transient_failure_ttl_secs: 0,
                    dispatchable: false,
                    skipped_reason: Some("coordinator_state_invalid".to_string()),
                    quality: None,
                });
                continue;
            };
            let in_flight = runtime.in_flight;
            let global_in_flight = runtime.global_in_flight;
            let cooldown_remaining_secs = runtime.pool_cooldown_remaining_secs;
            let cooldown_reason = runtime.pool_cooldown_reason;
            let transient_failure_streak = runtime.transient_failure_streak;
            let transient_failure_ttl_secs = runtime
                .transient_failure_ttl
                .map(|ttl| ttl.as_secs().max(1))
                .unwrap_or(0);
            let skipped_reason = Self::skip_reason(
                &pool,
                in_flight,
                global_in_flight,
                cooldown_remaining_secs,
                config,
            );
            // 主开关关闭时不展示质量数据：此时它既不参与调度，
            // 展示出来只会让运维误以为调度正在依据它决策。
            let quality = config
                .external_pool_quality_aware_scheduling_enabled
                .then_some(runtime.quality.as_ref())
                .flatten()
                .map(|quality| {
                    ExternalPoolQualityView::from_state(quality, config, external_pool_now_ms())
                });
            statuses.push(ExternalPoolStatus {
                dispatchable: skipped_reason.is_none(),
                pool,
                in_flight,
                cooldown_remaining_secs,
                cooldown_reason,
                transient_failure_streak,
                transient_failure_ttl_secs,
                skipped_reason,
                quality,
            });
        }
        Ok(statuses)
    }

    #[cfg(test)]
    pub async fn has_available_pool(&self, config: &ExternalPoolsConfig) -> bool {
        self.pool_availability_snapshot(&HashSet::new(), config)
            .await
            .available_pools
            > 0
    }

    #[cfg(test)]
    pub async fn has_eligible_pool(&self, config: &ExternalPoolsConfig) -> bool {
        self.has_eligible_pool_matching(config, None, None, None)
            .await
    }

    #[cfg(test)]
    pub async fn has_eligible_pool_for_model(
        &self,
        config: &ExternalPoolsConfig,
        model: &str,
    ) -> bool {
        let model_candidates = normalize_external_pool_support_candidates([model]);
        self.has_eligible_pool_matching(config, Some(model), Some(&model_candidates), None)
            .await
    }

    pub async fn has_eligible_pool_for_route_and_model(
        &self,
        config: &ExternalPoolsConfig,
        endpoint: &str,
        model: &str,
        processed: Option<&str>,
    ) -> bool {
        let model_candidates = normalize_external_pool_support_candidates([model]);
        self.has_eligible_pool_matching(config, processed, Some(&model_candidates), Some(endpoint))
            .await
    }

    #[cfg(test)]
    pub async fn has_eligible_pool_for_body_mode_and_model(
        &self,
        config: &ExternalPoolsConfig,
        _body_mode: ExternalPoolRequestBodyMode,
        model: Option<&str>,
    ) -> bool {
        let model_candidates = normalize_external_pool_support_candidates(model);
        self.has_eligible_pool_matching(config, model, Some(&model_candidates), None)
            .await
    }

    /// A stale snapshot can supply dispatch candidates, but cannot prove their absence.
    pub(crate) async fn confirm_external_retry_stop(
        &self,
        model: &str,
        endpoint: &str,
        wait_secs: Option<u64>,
    ) -> Option<(envelope::GatewayRetryStop, Option<u64>)> {
        self.load_authoritative_snapshot_with_staleness(false)
            .await
            .ok()?;
        let candidates = normalize_external_pool_support_candidates([model]);
        self.cached_external_retry_stop(&candidates, endpoint, None, wait_secs)
    }

    fn cached_external_retry_stop(
        &self,
        candidates: &[String],
        endpoint: &str,
        route: Option<&ExternalRouteRequest>,
        wait_secs: Option<u64>,
    ) -> Option<(envelope::GatewayRetryStop, Option<u64>)> {
        let generation = self.static_pool_snapshot_generation.load(Ordering::Acquire);
        let (pools, fresh_until) = {
            let snapshot = self.authoritative_pool_snapshot.lock();
            let cached = snapshot.as_ref().filter(|cached| {
                cached.generation == generation
                    && cached.load_succeeded
                    && cached.fresh_until > Instant::now()
            })?;
            (cached.result.as_ref().ok()?.clone(), cached.fresh_until)
        };
        let mut scope = envelope::GatewayRetryStop::Source;
        let mut earliest_recovery: Option<DateTime<Utc>> = None;
        for pool in pools.iter().filter(|pool| pool.enabled) {
            if !external_pool_matches_supported_models_normalized(pool, Some(candidates)) {
                continue;
            }
            let compatible = match route {
                Some(route) => external_pool_resolved_model_allowed(pool, route),
                None => pool.preflight_mapping_allowed(Some(candidates), None),
            };
            if !compatible || !external_pool_route_allowed(pool, Some(endpoint)) {
                scope = envelope::GatewayRetryStop::Route;
                continue;
            }
            // A recoverable pool rules out a permanent stop. A timed stop is
            // allowed only after local dispatch ruled out every other route.
            if wait_secs.is_none() || !pool.auto_disabled {
                return None;
            }
            let until = pool.auto_disabled_until?;
            earliest_recovery = Some(earliest_recovery.map_or(until, |prev| prev.min(until)));
        }
        let retry_after = if let Some(until) = earliest_recovery {
            let remaining = (until - Utc::now()).to_std().ok()?;
            if scope != envelope::GatewayRetryStop::Source
                || remaining <= Duration::from_secs(wait_secs?)
            {
                return None;
            }
            Some(remaining.as_secs() + u64::from(remaining.subsec_nanos() > 0))
        } else {
            None
        };
        (self.static_pool_snapshot_generation.load(Ordering::Acquire) == generation
            && fresh_until > Instant::now())
        .then_some((scope, retry_after))
    }

    pub fn has_cached_eligible_pool_for_route_and_model(
        &self,
        config: &ExternalPoolsConfig,
        endpoint: &str,
        model: &str,
        processed: Option<&str>,
    ) -> bool {
        let model_candidates = normalize_external_pool_support_candidates([model]);
        self.has_cached_eligible_pool_matching(
            config,
            processed,
            Some(&model_candidates),
            Some(endpoint),
        )
    }

    fn has_cached_eligible_pool_matching(
        &self,
        config: &ExternalPoolsConfig,
        processed: Option<&str>,
        model_candidates: Option<&[String]>,
        endpoint: Option<&str>,
    ) -> bool {
        if !config.external_pools_enabled {
            return false;
        }
        let Some(pools) = self.cached_static_pool_snapshot_for_local_route() else {
            return false;
        };
        let now = Utc::now();
        pools.iter().any(|pool| {
            pool.enabled
                && !pool.is_auto_disabled_at(now)
                && external_pool_eligibility_route_allowed(pool, endpoint)
                && external_pool_eligibility_matches_supported_models(
                    pool,
                    model_candidates,
                    processed,
                )
        })
    }

    #[cfg(test)]
    pub async fn has_immediately_available_pool_for_model(
        &self,
        config: &ExternalPoolsConfig,
        model: &str,
        max_wait: Duration,
    ) -> bool {
        let model_candidates = normalize_external_pool_support_candidates([model]);
        self.has_immediately_available_pool_matching(
            config,
            Some(model),
            Some(&model_candidates),
            None,
            max_wait,
        )
        .await
    }

    pub async fn has_immediately_available_pool_for_route_and_model(
        &self,
        config: &ExternalPoolsConfig,
        endpoint: &str,
        model: &str,
        processed: Option<&str>,
        max_wait: Duration,
    ) -> bool {
        let model_candidates = normalize_external_pool_support_candidates([model]);
        self.has_immediately_available_pool_matching(
            config,
            processed,
            Some(&model_candidates),
            Some(endpoint),
            max_wait,
        )
        .await
    }

    #[cfg(test)]
    pub fn has_cached_immediately_available_pool_for_model(
        &self,
        config: &ExternalPoolsConfig,
        model: &str,
    ) -> bool {
        let model_candidates = normalize_external_pool_support_candidates([model]);
        self.has_cached_immediately_available_pool_matching(
            config,
            Some(model),
            Some(&model_candidates),
            None,
        )
    }

    pub fn has_cached_immediately_available_pool_for_route_and_model(
        &self,
        config: &ExternalPoolsConfig,
        endpoint: &str,
        model: &str,
        processed: Option<&str>,
    ) -> bool {
        let model_candidates = normalize_external_pool_support_candidates([model]);
        self.has_cached_immediately_available_pool_matching(
            config,
            processed,
            Some(&model_candidates),
            Some(endpoint),
        )
    }

    async fn has_eligible_pool_matching(
        &self,
        config: &ExternalPoolsConfig,
        processed: Option<&str>,
        model_candidates: Option<&[String]>,
        endpoint: Option<&str>,
    ) -> bool {
        if !config.external_pools_enabled {
            return false;
        }
        let pools = self.load_static_pool_snapshot().await;
        let now = Utc::now();
        pools.iter().any(|pool| {
            pool.enabled
                && !pool.is_auto_disabled_at(now)
                && external_pool_eligibility_route_allowed(pool, endpoint)
                && external_pool_eligibility_matches_supported_models(
                    pool,
                    model_candidates,
                    processed,
                )
        })
    }

    fn has_cached_immediately_available_pool_matching(
        &self,
        config: &ExternalPoolsConfig,
        processed: Option<&str>,
        model_candidates: Option<&[String]>,
        endpoint: Option<&str>,
    ) -> bool {
        if !config.external_pools_enabled {
            return false;
        }
        let Some(authoritative_pools) = self.cached_authoritative_pool_snapshot_for_local_route()
        else {
            return false;
        };
        let pools = authoritative_pools
            .iter()
            .filter(|pool| {
                pool.enabled
                    && !pool.is_auto_disabled_now()
                    && external_pool_route_allowed(pool, endpoint)
                    && pool.preflight_mapping_allowed(model_candidates, processed)
                    && external_pool_matches_supported_models_normalized(pool, model_candidates)
            })
            .cloned()
            .collect::<Vec<_>>();
        if pools.is_empty() {
            return false;
        }

        let requested_model_cooldowns: &[String] = if config
            .external_pool_model_unavailable_cooldown_mode
            == ExternalPoolModelUnavailableCooldownMode::Model
        {
            model_candidates.unwrap_or(&[])
        } else {
            &[]
        };
        let pool_ids = pools.iter().map(|pool| pool.id).collect::<Vec<_>>();
        let key = SelectionRuntimeSnapshotKey {
            pool_ids,
            models: requested_model_cooldowns.to_vec(),
        };
        let Some(cached_runtimes) = self.cached_selection_runtime_snapshots(&key) else {
            self.maybe_spawn_selection_runtime_snapshot_refresh(key);
            return false;
        };
        let selection = self.scan_pool_availability_from_filtered_pools_and_runtimes(
            pools,
            materialize_selection_runtime_snapshots(cached_runtimes),
            config,
            true,
        );
        selection.selected_pool.is_some() || selection.availability.available_pools > 0
    }

    async fn has_immediately_available_pool_matching(
        &self,
        config: &ExternalPoolsConfig,
        processed: Option<&str>,
        model_candidates: Option<&[String]>,
        endpoint: Option<&str>,
        max_wait: Duration,
    ) -> bool {
        if !config.external_pools_enabled {
            return false;
        }
        let max_wait = max_wait.max(Duration::from_millis(1));
        let check = async {
            let authoritative_pools = match self.load_authoritative_pool_snapshot().await {
                Ok(pools) => pools,
                Err(err) => {
                    tracing::debug!(
                        unavailable_kind = err.kind.as_str(),
                        retry_after_ms = err.retry_after.as_millis() as u64,
                        "外部池当前可用性检查未能快速加载权威快照"
                    );
                    return false;
                }
            };
            let cooldown_candidates = model_candidates.unwrap_or(&[]);
            let mapping_misses = authoritative_pools
                .iter()
                .filter(|pool| !pool.preflight_mapping_allowed(model_candidates, processed))
                .map(|pool| pool.id)
                .collect();
            let selection = self
                .scan_pool_availability_from_snapshot(
                    &authoritative_pools,
                    &mapping_misses,
                    config,
                    true,
                    None,
                    model_candidates,
                    Some(cooldown_candidates),
                    endpoint,
                )
                .await;
            selection.selected_pool.is_some() || selection.availability.available_pools > 0
        };
        match timeout(max_wait, check).await {
            Ok(available) => available,
            Err(_) => {
                tracing::debug!(
                    max_wait_ms = max_wait.as_millis() as u64,
                    "外部池当前可用性检查超过本地调度保护预算，保持本地原始排队语义"
                );
                false
            }
        }
    }

    pub async fn direct_policy_reason(
        &self,
        config: &ExternalPoolsConfig,
        endpoint: &str,
        model: &str,
    ) -> Option<String> {
        direct_external_policy_static_reason(config, endpoint, model)
    }

    pub async fn forward_with_failover(
        &self,
        config: ExternalPoolsConfig,
        route: ExternalRouteRequest,
    ) -> Response {
        let request_id = route.request_id.clone();
        match self.forward_with_failover_result(config, route).await {
            ExternalPoolForwardOutcome::Response(response) => response,
            ExternalPoolForwardOutcome::FinalError(err) => err.into_response(&request_id),
            ExternalPoolForwardOutcome::Control(control) => control.response(&request_id),
        }
    }

    pub async fn forward_with_failover_result(
        &self,
        config: ExternalPoolsConfig,
        route: ExternalRouteRequest,
    ) -> ExternalPoolForwardOutcome {
        let cancellation_guard = ExternalPreResponseUsageGuard::new(self, &route, None);
        let outcome = async {
            route.inference_attempt_budget.begin_retry_dispatch();
            // 装箱：换池循环的 future 很大，直接内联会撑大所有调用方的栈帧。
            if route.early_commit.is_some() || !route.is_stream() || !config.external_pools_enabled
            {
                return Box::pin(self.forward_with_failover_inner(
                    config,
                    route,
                    None,
                    cancellation_guard.attribution.clone(),
                ))
                .await;
            }
            // 只加载一次权威快照并交给换池循环复用，不因判断模式多等一次。
            let snapshot = self.load_authoritative_pool_snapshot().await;
            let early_commit = snapshot
                .as_ref()
                .is_ok_and(|pools| route_prefers_early_commit(pools, &route));
            if early_commit {
                return Box::pin(self.forward_with_early_commit(
                    config,
                    route,
                    snapshot,
                    cancellation_guard.attribution.clone(),
                ))
                .await;
            }
            Box::pin(self.forward_with_failover_inner(
                config,
                route,
                Some(snapshot),
                cancellation_guard.attribution.clone(),
            ))
            .await
        }
        .await;
        cancellation_guard.disarm();
        outcome
    }

    /// 收到首个上游 message_start 后返回 SSE，之前的失败保持 HTTP 错误语义。
    /// 后台换池循环的后续内容接到同一个 body，下游断开后停止重试。
    async fn forward_with_early_commit(
        &self,
        config: ExternalPoolsConfig,
        mut route: ExternalRouteRequest,
        snapshot: Result<Arc<Vec<ExternalPool>>, ExternalPoolSelectionUnavailable>,
        cancellation_attribution: Arc<SyncMutex<ExternalCancellationAttribution>>,
    ) -> ExternalPoolForwardOutcome {
        let request_id = route.request_id.clone();
        let error_id = route.error_id.clone();
        let (ready_sender, ready_receiver) = tokio::sync::oneshot::channel();
        let (downstream, receiver) = early_commit::ExternalEarlyCommitDownstream::new(
            route.started_at,
            route.latency_trace.clone(),
            ready_sender,
        );
        downstream.set_pool_policy(route.inference_attempt_budget.pool_screening().cloned());
        route.early_commit = Some(downstream.clone());
        let manager = self.clone();
        let (tail_sender, tail_receiver) = tokio::sync::oneshot::channel::<EarlyCommitTail>();
        let task_downstream = downstream.clone();
        let task_request_id = request_id.clone();
        let task_error_id = error_id.clone();
        let task = tokio::spawn(async move {
            let idle_timeout = (config.external_pool_stream_idle_timeout_secs > 0)
                .then(|| Duration::from_secs(config.external_pool_stream_idle_timeout_secs));
            let mut keepalive =
                tokio::time::interval(external_pool_stream_keepalive_interval(idle_timeout));
            keepalive.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            let forward = manager.forward_with_failover_inner(
                config,
                route,
                Some(snapshot),
                cancellation_attribution,
            );
            tokio::pin!(forward);
            let outcome = loop {
                tokio::select! {
                    outcome = &mut forward => break outcome,
                    _ = keepalive.tick() => {
                        if task_downstream.message_start_sent() {
                            let _ = task_downstream.send_ping().await;
                        }
                    }
                }
            };
            let tail = match outcome {
                ExternalPoolForwardOutcome::Response(response) => {
                    if !task_downstream.response_committed() {
                        task_downstream.mark_response_committed();
                    }
                    EarlyCommitTail::Stream(response.into_body().into_data_stream().boxed())
                }
                ExternalPoolForwardOutcome::Control(control) => {
                    if !task_downstream.response_committed() {
                        task_downstream.control_before_response_commit(control);
                    } else {
                        let _=task_downstream.send(Bytes::from(format!("event: error\ndata: {}\n\n",json!({"type":"error","request_id":task_request_id,"error":control.public_risk().public_error()})))).await;
                    }
                    EarlyCommitTail::Done
                }
                ExternalPoolForwardOutcome::FinalError(err) => {
                    if task_downstream.response_committed() {
                        tracing::warn!(
                            request_id = %task_request_id,
                            error_id = %task_error_id,
                            route_error_type = %err.route_error_type,
                            attempts = err.attempts.len(),
                            "external pool early-commit request failed after committing the stream; ending with an SSE error event"
                        );
                        if let Some(kind) = err.timeout_kind() {
                            task_downstream
                                .send_timeout_error(kind, &task_request_id)
                                .await;
                        } else if err.is_authoritative_request_refusal() {
                            let _ = task_downstream
                                .send(Bytes::from(
                                    ExternalAuthoritativeRefusal
                                        .sse(&task_request_id, &task_error_id),
                                ))
                                .await;
                        } else if err.route_error_type == "upstream_stream_read_error" {
                            let _ = task_downstream
                                .send(external_stream_read_error_sse(&task_request_id))
                                .await;
                        } else {
                            let error_type = if err.is_rate_limit() {
                                "rate_limit_error"
                            } else {
                                "api_error"
                            };
                            task_downstream
                                .send_terminal_error(error_type, &task_error_id, &task_request_id)
                                .await;
                        }
                    } else {
                        let _ = task_downstream.fail_before_response_commit(err.clone());
                    }
                    EarlyCommitTail::Done
                }
            };
            let _ = tail_sender.send(tail);
        });
        drop(downstream);
        let mut task_guard = EarlyCommitTaskGuard::new(task);
        match ready_receiver.await {
            Ok(EarlyCommitResponseReady::Committed) => {
                task_guard.detach();
                ExternalPoolForwardOutcome::Response(early_commit_response(
                    &request_id,
                    receiver,
                    tail_receiver,
                ))
            }
            Ok(EarlyCommitResponseReady::Control(control)) => {
                ExternalPoolForwardOutcome::Control(control)
            }
            Ok(EarlyCommitResponseReady::Failed(error)) => {
                ExternalPoolForwardOutcome::FinalError(error)
            }
            Err(_) => ExternalPoolForwardOutcome::FinalError(ExternalPoolFinalError {
                gateway_retry_stop: None,
                retry_after_secs: None,
                status: StatusCode::BAD_GATEWAY,
                response_error_type: "bad_gateway".to_string(),
                route_error_type: "external_pool_early_commit_start_failed".to_string(),
                message: "external pool early-commit response failed before commitment".to_string(),
                error_id,
                retryable: false,
                attempts: Vec::new(),
                pool_id: None,
                pool_name: None,
            }),
        }
    }

    async fn forward_with_failover_inner(
        &self,
        config: ExternalPoolsConfig,
        route: ExternalRouteRequest,
        preloaded_snapshot: Option<
            Result<Arc<Vec<ExternalPool>>, ExternalPoolSelectionUnavailable>,
        >,
        cancellation_attribution: Arc<SyncMutex<ExternalCancellationAttribution>>,
    ) -> ExternalPoolForwardOutcome {
        let cancellation_guard =
            ExternalPreResponseUsageGuard::new(self, &route, Some(cancellation_attribution));
        let outcome = async {
        let mut route = route;
        if !config.external_pools_enabled {
            self.record_external_failure(
                &route,
                None,
                Vec::new(),
                "external_pool_disabled",
                "request route is disabled",
                synthetic_external_error_diagnostics(
                    &route,
                    StatusCode::SERVICE_UNAVAILABLE,
                    "external_dispatch",
                ),
            );
            return ExternalPoolForwardOutcome::FinalError(ExternalPoolFinalError {
                gateway_retry_stop: None,
                retry_after_secs: None,
                status: StatusCode::SERVICE_UNAVAILABLE,
                response_error_type: "service_unavailable".to_string(),
                route_error_type: "external_pool_unavailable".to_string(),
                message: "request route is disabled".to_string(),
                error_id: route.error_id.clone(),
                retryable: false,
                attempts: Vec::new(),
                pool_id: None,
                pool_name: None,
            });
        }

        if !config.external_pool_route_allowed(&route.endpoint) {
            self.record_external_failure(
                &route,
                None,
                Vec::new(),
                "external_pool_route_blocked",
                "request route is blocked by external pool route policy",
                synthetic_external_error_diagnostics(
                    &route,
                    StatusCode::SERVICE_UNAVAILABLE,
                    "external_dispatch",
                ),
            );
            return ExternalPoolForwardOutcome::FinalError(ExternalPoolFinalError {
                gateway_retry_stop: None,
                retry_after_secs: None,
                status: StatusCode::SERVICE_UNAVAILABLE,
                response_error_type: "service_unavailable".to_string(),
                route_error_type: "external_pool_route_blocked".to_string(),
                message: "request route is blocked by external pool route policy".to_string(),
                error_id: route.error_id.clone(),
                retryable: false,
                attempts: Vec::new(),
                pool_id: None,
                pool_name: None,
            });
        }

        let payload_guard_retry_enabled = route.payload_guard_retry_config.is_some();
        let mut max_pool_attempts = if config.external_pool_retry_max_attempts == 0 {
            None
        } else {
            Some(
                (config.external_pool_retry_max_attempts as usize)
                    .saturating_add(usize::from(payload_guard_retry_enabled)),
            )
        };

        let mut excluded = HashSet::new();
        // Lease races only exclude a pool during one selection pass. No send has occurred.
        let mut lease_races = HashSet::new();
        let mut waitable_race = None;
        let mut attempts: Vec<ExternalPoolAttempt> = Vec::new();
        let mut last_error: Option<(ExternalPool, ExternalPoolError)> = None;
        let mut queue_guard: Option<ExternalPoolQueueGuard> = None;
        let mut wait_started_at: Option<Instant> = None;
        let mut send_attempt_index = 0usize;
        let mut pool_attempt_index = 0usize;
        let mut same_pool_retry_counts: HashMap<u64, u32> = HashMap::new();
        let mut attempt_rejection = None;
        let mut preselected_pool: Option<ExternalPool> = None;
        let mut dispatch_deadline = external_dispatch_deadline(&route, &config);
        let authoritative_pools = match preloaded_snapshot {
            Some(snapshot) => snapshot,
            None => self.load_authoritative_pool_snapshot().await,
        };
        let authoritative_pools = match authoritative_pools {
            Ok(pools) => pools,
            Err(unavailable) => {
                let snapshot = selection_unavailable_snapshot(unavailable).availability;
                let context = snapshot.capacity_context();
                let (error_type, message) = external_capacity_error(context.reason);
                self.record_external_failure(
                    &route,
                    None,
                    Vec::new(),
                    error_type,
                    message,
                    synthetic_external_capacity_error_diagnostics(
                        &route,
                        StatusCode::SERVICE_UNAVAILABLE,
                        "external_dispatch",
                        &config,
                        Some(&context),
                    ),
                );
                return ExternalPoolForwardOutcome::FinalError(external_capacity_final_error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    error_type,
                    message,
                    &route.error_id,
                ));
            }
        };

        // The shared dispatch deadline bounds queueing and capacity waits (it is ~15 seconds from
        // request start). A pool that already failed *before any downstream output* has used that
        // time on the upstream, not in a queue; a bounded number of such pre-output failovers may
        // continue past the deadline so the request still lands on a working pool.
        let mut pre_output_failovers_left = EXTERNAL_POOL_PRE_OUTPUT_FAILOVERS_PAST_DEADLINE;
        let mut last_failure_was_pre_output = false;
        let local_handoff_request_timeout_secs = if route.is_stream() {
            config
                .external_pool_stream_request_timeout_secs
                .max(config.external_pool_request_timeout_secs)
        } else {
            config.external_pool_request_timeout_secs
        };
        let mut local_handoff_left = route.local_attempted
            && config.local_retry_handoff_enabled
            && matches!(
                route.fallback_reason.as_deref(),
                Some("local_transient_exhausted" | "local_attempt_reserved_for_fallback")
            )
            && !route.local_attempts.is_empty();
        loop {
            if route
                .early_commit
                .as_ref()
                .is_some_and(|downstream| downstream.downstream_closed())
            {
                self.record_external_client_dropped(&route, None, attempts.clone());
                let gone = external_early_commit_downstream_gone_error(None);
                return ExternalPoolForwardOutcome::FinalError(external_final_error_from_error(
                    None,
                    attempts,
                    &gone.err,
                    &route.error_id,
                ));
            }
            let past_dispatch_deadline =
                dispatch_deadline.is_some_and(|deadline| Instant::now() >= deadline);
            let local_handoff_allowed = past_dispatch_deadline
                && local_handoff_left
                && (local_handoff_request_timeout_secs == 0
                    || route.started_at.elapsed()
                        < Duration::from_secs(local_handoff_request_timeout_secs))
                && attempts.is_empty()
                && route.inference_attempt_budget.available_attempts(0) > 0
                && !route
                    .inference_attempt_budget
                    .snapshot()
                    .downstream_committed;
            local_handoff_left = false;
            let pre_output_failover_allowed = past_dispatch_deadline
                && last_failure_was_pre_output
                && pre_output_failovers_left > 0
                && !route
                    .inference_attempt_budget
                    .snapshot()
                    .downstream_committed;
            if past_dispatch_deadline && !pre_output_failover_allowed && !local_handoff_allowed {
                // 已经有具体池的失败时，用它作为最终错误；合成的 deadline 错误会丢掉
                // attempts 和上游错误详情（与 synthetic capacity error 的处理一致）。
                if last_error.is_some() {
                    break;
                }
                return self.external_dispatch_deadline_outcome(&route, attempts, &config);
            }
            if pre_output_failover_allowed {
                pre_output_failovers_left -= 1;
                tracing::info!(
                    request_id = %route.request_id,
                    remaining = pre_output_failovers_left,
                    "external pool failed before output; failing over past the dispatch deadline"
                );
            }
            last_failure_was_pre_output = false;
            let mut capacity_waiter = self.capacity_signal.register();
            if max_pool_attempts.is_some_and(|max_attempts| pool_attempt_index >= max_attempts) {
                break;
            }
            if route.inference_attempt_budget.available_attempts(0) == 0 {
                let snapshot = route.inference_attempt_budget.snapshot();
                attempt_rejection = Some(if route.inference_attempt_budget.policy_stopped() {
                    InferenceAttemptRejection::PolicyBlocked
                } else if snapshot.downstream_committed {
                    InferenceAttemptRejection::DownstreamCommitted
                } else {
                    InferenceAttemptRejection::Exhausted
                });
                break;
            }
            let mut selection_excluded = if config.external_pool_retry_max_attempts == 0
                && let Some((failed, err)) = &last_error
                && err.retryable
                && excluded.contains(&failed.id)
                && let Some(kind) = attempts.last().and_then(|attempt| attempt.error_type.as_deref())
            {
                self.automatic_failover.lock().retry_exclusions(
                    &route, failed, kind, &authoritative_pools, &excluded, Instant::now(),
                )
            } else {
                std::borrow::Cow::Borrowed(&excluded)
            };
            let mut selection = match preselected_pool.take() {
                Some(pool) => PoolSelectionSnapshot {
                    selected_pool: Some(pool),
                    availability: PoolAvailabilitySnapshot::default(),
                    degraded_fallback_local_lease: false,
                },
                None => {
                    self.select_pool_for_route_from_snapshot(
                        &authoritative_pools,
                        &selection_excluded,
                        &config,
                        &route,
                    )
                    .await
                }
            };
            let degraded_selection = (selection.selected_pool.is_none()
                && selection.availability.coordinator_unavailable
                && route_allows_degraded_fallback_local_lease(&route))
            .then(|| {
                self.select_degraded_fallback_local_pool_from_snapshot(
                    &authoritative_pools,
                    &selection_excluded,
                    &route,
                    &config,
                )
            })
            .flatten();
            if let Some(degraded_selection) = degraded_selection {
                tracing::warn!(
                    request_id = %route.request_id,
                    fallback_reason = ?route.fallback_reason,
                    "外部池 Redis coordinator 与本地 scheduler 同时不可用，使用进程内有界 emergency external lease"
                );
                selection = degraded_selection;
            }
            if max_pool_attempts.is_none() {
                max_pool_attempts = Some(
                    selection
                        .availability
                        .default_retry_attempts(payload_guard_retry_enabled),
                );
            }
            let Some(pool) = selection.selected_pool else {
                let snapshot = selection.availability;
                if snapshot.has_temporary_unavailable_pool() {
                    if local_handoff_allowed {
                        return self.external_dispatch_deadline_outcome(&route, attempts, &config);
                    }
                    match self
                        .handle_capacity_unavailable(
                            &route,
                            attempts.clone(),
                            &config,
                            snapshot.capacity_context(),
                            &mut queue_guard,
                            &mut wait_started_at,
                            &mut capacity_waiter,
                            dispatch_deadline,
                        )
                        .await
                    {
                        ExternalCapacityDecision::Retry => continue,
                        ExternalCapacityDecision::FinalError(err) => {
                            if last_error.is_some()
                                && should_defer_synthetic_capacity_error_to_last_pool_error(&err)
                            {
                                tracing::warn!(
                                    request_id = %route.request_id,
                                    error_id = %route.error_id,
                                    route_error_type = %err.route_error_type,
                                    "external dispatch produced a synthetic capacity error after concrete pool attempts; using the last concrete pool error for fallback"
                                );
                                break;
                            }
                            return ExternalPoolForwardOutcome::FinalError(err);
                        }
                    }
                }
                if snapshot.available_pools > 0 {
                    tracing::error!(
                        request_id = %route.request_id,
                        error_id = %route.error_id,
                        available_pools = snapshot.available_pools,
                        eligible_pools = snapshot.eligible_pools,
                        "external pool selector returned no pool despite available candidates"
                    );
                    let error_type = "external_pool_selection_invariant";
                    let message = "External pool selection was inconsistent with availability";
                    let context = snapshot.capacity_context();
                    self.record_external_failure(
                        &route,
                        None,
                        attempts.clone(),
                        error_type,
                        message,
                        synthetic_external_capacity_error_diagnostics(
                            &route,
                            StatusCode::SERVICE_UNAVAILABLE,
                            "external_dispatch",
                            &config,
                            Some(&context),
                        ),
                    );
                    return ExternalPoolForwardOutcome::FinalError(ExternalPoolFinalError {
                        gateway_retry_stop: None,
                        retry_after_secs: None,
                        status: StatusCode::SERVICE_UNAVAILABLE,
                        response_error_type: "service_unavailable".to_string(),
                        route_error_type: error_type.to_string(),
                        message: message.to_string(),
                        error_id: route.error_id.clone(),
                        retryable: false,
                        attempts,
                        pool_id: None,
                        pool_name: None,
                    });
                }
                break;
            };
            cancellation_guard.select(&pool, &attempts);
            let pool_id = pool.id;
            let acquire_result = if selection.degraded_fallback_local_lease {
                self.acquire_degraded_fallback_local_pool(&pool)
            } else {
                match self.acquire_pool_for_route(&pool, &config, &route).await {
                    PoolAcquireResult::Acquired(lease) => PoolAcquireResult::Acquired(lease),
                    PoolAcquireResult::Unavailable(unavailable)
                        if unavailable.reason == PoolCapacityWaitReason::CoordinatorUnavailable
                            && route_allows_degraded_fallback_local_lease(&route) =>
                    {
                        tracing::warn!(
                            request_id = %route.request_id,
                            pool_id,
                            detail = unavailable.detail,
                            "外部池 Redis lease 准入在 scheduler degraded fallback 中不可用，尝试进程内有界 emergency external lease"
                        );
                        self.acquire_degraded_fallback_local_pool(&pool)
                    }
                    PoolAcquireResult::Unavailable(unavailable) => {
                        PoolAcquireResult::Unavailable(unavailable)
                    }
                }
            };
            let lease = match acquire_result {
                PoolAcquireResult::Acquired(lease) => lease,
                PoolAcquireResult::Unavailable(unavailable) => {
                    tracing::debug!(
                        pool_id,
                        reason = ?unavailable.reason,
                        detail = unavailable.detail,
                        exclude_pool_for_reselect = unavailable.exclude_pool_for_reselect,
                        "外部池选中后并发 lease 未占用，本次请求尝试重选或按配置等待"
                    );
                    let mut context = PoolCapacityWaitContext::from_unavailable(&unavailable);
                    if unavailable.exclude_pool_for_reselect {
                        lease_races.insert(pool_id);
                        selection_excluded.to_mut().extend(lease_races.iter().copied());
                        let reselection = self
                            .select_pool_for_route_from_snapshot(
                                &authoritative_pools,
                                &selection_excluded,
                                &config,
                                &route,
                            )
                            .await;
                        if reselection.availability.coordinator_unavailable {
                            context = reselection.availability.capacity_context();
                        } else if let Some(next_pool) = reselection.selected_pool {
                            if matches!(context.reason, PoolCapacityWaitReason::Full | PoolCapacityWaitReason::Cooldown) {
                                waitable_race = Some(context);
                            }
                            local_handoff_left = local_handoff_allowed;
                            preselected_pool = Some(next_pool);
                            continue;
                        } else if unavailable.reason == PoolCapacityWaitReason::ModelUnavailable {
                            if matches!(
                                reselection.availability.wait_reason,
                                Some(PoolCapacityWaitReason::Full | PoolCapacityWaitReason::Cooldown)
                            ) {
                                context = reselection.availability.capacity_context();
                            } else if let Some(previous) = waitable_race.take() {
                                context = previous;
                            }
                        }
                    }
                    lease_races.clear();
                    waitable_race = None;
                    if local_handoff_allowed {
                        return self.external_dispatch_deadline_outcome(&route, attempts, &config);
                    }
                    match self
                        .handle_capacity_unavailable(
                            &route,
                            attempts.clone(),
                            &config,
                            context,
                            &mut queue_guard,
                            &mut wait_started_at,
                            &mut capacity_waiter,
                            dispatch_deadline,
                        )
                        .await
                    {
                        ExternalCapacityDecision::Retry => continue,
                        ExternalCapacityDecision::FinalError(err) => {
                            if last_error.is_some()
                                && should_defer_synthetic_capacity_error_to_last_pool_error(&err)
                            {
                                tracing::warn!(
                                    request_id = %route.request_id,
                                    error_id = %route.error_id,
                                    route_error_type = %err.route_error_type,
                                    pool_id,
                                    "external pool acquire produced a synthetic capacity error after concrete pool attempts; using the last concrete pool error for fallback"
                                );
                                break;
                            }
                            return ExternalPoolForwardOutcome::FinalError(err);
                        }
                    }
                }
            };
            lease_races.clear();
            waitable_race = None;
            capacity_waiter.finish_acquired();
            drop(queue_guard.take());
            if let Err(control) = route
                .inference_attempt_budget
                .gate_pool(crate::anthropic::pool_screening::PoolSide::External)
                .await
            {
                drop(lease);
                if control.to.is_none() {
                    self.record_external(
                        &route,
                        Some(&pool),
                        attempts.clone(),
                        UsageRecordStatus::Error,
                        Some(control.public_type().into()),
                        Some(control.public_risk().message.clone()),
                        Some(control.public_risk().detail()),
                        UsageErrorDiagnostics {
                            public_error: Some(UsagePublicError {
                                status_code: control.public_status().as_u16(),
                                error_type: control.public_type().into(),
                                message: control.public_risk().message.clone(),
                            }),
                            ..Default::default()
                        },
                        None,
                        None,
                        None,
                    );
                }
                return ExternalPoolForwardOutcome::Control(control);
            }
            // The gate may have completed moderation since the initial capacity check.
            dispatch_deadline = external_dispatch_deadline(&route, &config);
            if dispatch_deadline.is_some_and(|deadline| Instant::now() >= deadline)
                && !pre_output_failover_allowed
                && !local_handoff_allowed
            {
                drop(lease);
                if last_error.is_some() {
                    break;
                }
                return self.external_dispatch_deadline_outcome(&route, attempts, &config);
            }
            let started = std::time::Instant::now();
            let current_attempt = send_attempt_index.saturating_add(1) as u32;
            let prepared = self.prepare_forward_once(&pool, &route, &config);
            let result = match prepared {
                Ok(prepared) => {
                    #[cfg(test)]
                    self.wait_at_dispatch_after_prepare_gate().await;
                    match self.validate_pool_dispatch_fence(&pool).await {
                        PoolDispatchFenceResult::Current => {}
                        PoolDispatchFenceResult::Changed => {
                            drop(lease);
                            excluded.insert(pool_id);
                            tracing::debug!(
                                pool_id,
                                expected_revision = pool.revision,
                                "外部池在请求准备后、HTTP send 前发生配置变更，拒绝旧快照并重选"
                            );
                            continue;
                        }
                        PoolDispatchFenceResult::CoordinatorUnavailable(unavailable) => {
                            if route_allows_degraded_fallback_local_lease(&route)
                                && self.local_mutation_dispatch_trusted(&pool)
                            {
                                tracing::warn!(
                                    request_id = %route.request_id,
                                    pool_id = pool.id,
                                    pool_revision = pool.revision,
                                    fallback_reason = ?route.fallback_reason,
                                    unavailable_kind = unavailable.kind.as_str(),
                                    "本地 scheduler degraded 且外部池 dispatch fence 暂不可用，使用本进程刚提交的外部池 revision 有界兜底"
                                );
                            } else {
                                drop(lease);
                                let snapshot =
                                    selection_unavailable_snapshot(unavailable).availability;
                                match self
                                    .handle_capacity_unavailable(
                                        &route,
                                        attempts.clone(),
                                        &config,
                                        snapshot.capacity_context(),
                                        &mut queue_guard,
                                        &mut wait_started_at,
                                        &mut capacity_waiter,
                                        dispatch_deadline,
                                    )
                                    .await
                                {
                                    ExternalCapacityDecision::Retry => continue,
                                    ExternalCapacityDecision::FinalError(err) => {
                                        if last_error.is_some()
                                            && should_defer_synthetic_capacity_error_to_last_pool_error(&err)
                                        {
                                            tracing::warn!(
                                                request_id = %route.request_id,
                                                error_id = %route.error_id,
                                                route_error_type = %err.route_error_type,
                                                pool_id = pool.id,
                                                "external dispatch fence produced a synthetic capacity error after concrete pool attempts; using the last concrete pool error for fallback"
                                            );
                                            break;
                                        }
                                        return ExternalPoolForwardOutcome::FinalError(err);
                                    }
                                }
                            }
                        }
                    }
                    self.forward_prepared_once(&pool, &route, lease, &config, prepared)
                        .await
                }
                Err(err) => {
                    drop(lease);
                    Err(err)
                }
            };
            match result {
                Ok(forwarded) => {
                    self.automatic_failover.lock().success(&route, &pool);
                    attempts.push(ExternalPoolAttempt {
                        attempt: current_attempt,
                        pool_id,
                        pool_name: pool.name.clone(),
                        outbound_model: forwarded.outbound_model.clone(),
                        status: Some(forwarded.response.status().as_u16()),
                        action: "success".to_string(),
                        duration_ms: started.elapsed().as_millis() as u64,
                        error_type: None,
                        error_message: None,
                        raw_upstream_error: None,
                    });
                    cancellation_guard.complete_attempts(&attempts);
                    if route.is_stream() {
                        return ExternalPoolForwardOutcome::Response(
                            self.wrap_external_stream_usage_record(
                                forwarded.response,
                                ExternalStreamUsageRecordContext {
                                    config: config.clone(),
                                    route: route.clone(),
                                    pool,
                                    attempts: attempts.clone(),
                                    outbound_model: forwarded.outbound_model,
                                    outbound_body: forwarded.outbound_body,
                                    usage_capture: forwarded.stream_usage_capture,
                                    usage_projection: forwarded.stream_usage_projection,
                                },
                            ),
                        );
                    }
                    if let Some(projection) = forwarded.stream_usage_projection.as_ref() {
                        projection.record_success();
                    }
                    route.inference_attempt_budget.mark_downstream_committed();
                    self.record_external_success(
                        &config,
                        &route,
                        &pool,
                        attempts.clone(),
                        forwarded.billing,
                        forwarded.delivery,
                    );
                    return ExternalPoolForwardOutcome::Response(forwarded.response);
                }
                Err(forward_err) => {
                    if let Some(control) = route.inference_attempt_budget.pool_control() {
                        if control.from == crate::anthropic::pool_screening::PoolSide::External
                            && control.cause == "authoritative_upstream"
                            && forward_err.attempt_rejection.is_none()
                        {
                            if let Some(policy) = route.inference_attempt_budget.pool_screening() {
                                policy.record_source_evidence(crate::anthropic::pool_screening::PoolSide::External,json!({
                                    "attempt":current_attempt,"poolId":pool_id,"poolName":pool.name,
                                    "priorAttempts":attempts,"status":forward_err.err.status.map(|s|s.as_u16()),
                                    "errorType":error_type_for_external_error(&forward_err.err),"rawUpstreamError":forward_err.err.raw_upstream_error,
                                }));
                            }
                            let budget = &route.inference_attempt_budget;
                            if let Some(protection) = budget.protection()
                                && let Err(error) = protection.record(
                                    &route.request_id, None, "external_upstream_refusal",
                                    budget.external_policy_incident(pool_id, &pool.name, &control.risk, forward_err.err.raw_upstream_error.as_ref()),
                                    budget.pool_screening().is_some_and(|p|p.upstream_hold_requested()),
                                ).await
                            {
                                tracing::error!(%error, request_id=%route.request_id, "external refusal evidence persistence failed");
                            }
                        }
                        if control.to.is_none() {
                            self.record_external(
                                &route,
                                Some(&pool),
                                attempts.clone(),
                                UsageRecordStatus::Error,
                                Some(control.public_type().into()),
                                Some(control.public_risk().message.clone()),
                                Some(control.public_risk().detail()),
                                UsageErrorDiagnostics {
                                    status_code: forward_err.err.status.map(|s| s.as_u16()),
                                    source: Some("external_account".into()),
                                    raw_upstream_error: forward_err.err.raw_upstream_error.clone(),
                                    public_error: Some(UsagePublicError {
                                        status_code: control.public_status().as_u16(),
                                        error_type: control.public_type().into(),
                                        message: control.public_risk().message.clone(),
                                    }),
                                    ..Default::default()
                                },
                                None,
                                None,
                                None,
                            );
                        }
                        return ExternalPoolForwardOutcome::Control(control);
                    }
                    if let Some(rejection) = forward_err.attempt_rejection {
                        return self
                            .external_attempt_rejection_outcome(&route, attempts, rejection);
                    }
                    if forward_err.err.protocol_error
                        == Some(EXTERNAL_EARLY_COMMIT_CLIENT_GONE_REASON)
                    {
                        // 提前提交模式下客户端已断开：不换池、不计入池质量或冷却，按客户端断开记录。
                        attempts.push(ExternalPoolAttempt {
                            attempt: send_attempt_index.saturating_add(1) as u32,
                            pool_id,
                            pool_name: pool.name.clone(),
                            outbound_model: forward_err.outbound_model.clone(),
                            status: None,
                            action: "client_dropped".to_string(),
                            duration_ms: started.elapsed().as_millis() as u64,
                            error_type: Some("client_dropped".to_string()),
                            error_message: Some(forward_err.err.message.clone()),
                            raw_upstream_error: None,
                        });
                    cancellation_guard.complete_attempts(&attempts);
                        self.record_external_client_dropped(&route, Some(&pool), attempts.clone());
                        return ExternalPoolForwardOutcome::FinalError(
                            external_final_error_from_error(
                                Some(&pool),
                                attempts,
                                &forward_err.err,
                                &route.error_id,
                            ),
                        );
                    }
                    send_attempt_index = send_attempt_index.saturating_add(1);
                    let outbound_model = forward_err.outbound_model;
                    let err = forward_err.err;
                    let cross_pool_retry = !route.inference_attempt_budget.policy_stopped()
                        && should_retry_external_cross_pool(&config, &err);
                    let action = if cross_pool_retry {
                        "retry_next"
                    } else {
                        "fail"
                    };
                    let failure_kind = error_type_for_external_error(&err);
                    attempts.push(ExternalPoolAttempt {
                        attempt: current_attempt,
                        pool_id,
                        pool_name: pool.name.clone(),
                        outbound_model: outbound_model.clone(),
                        status: err.status.map(|status| status.as_u16()),
                        action: action.to_string(),
                        duration_ms: started.elapsed().as_millis() as u64,
                        error_type: Some(failure_kind.clone()),
                        error_message: Some(err.message.clone()),
                        raw_upstream_error: err.raw_upstream_error.clone(),
                    });
                    cancellation_guard.complete_attempts(&attempts);
                    if let Some(retry_route) = (pool.request_body_mode
                        == ExternalPoolRequestBodyMode::Normalized
                        && should_retry_external_payload_guard(&route, &err))
                    .then(|| external_payload_guard_retry_route(&route))
                    .flatten()
                    {
                        if let Some(last) = attempts.last_mut() {
                            last.action = "payload_guard_retry".to_string();
                        }
                        route = retry_route;
                        excluded.clear();
                        same_pool_retry_counts.clear();
                        last_error = None;
                        continue;
                    }
                    let cooldown_hint = err.cooldown.clone();
                    // 被动质量采样：只有"上游质量相关"的错误才计入健康度。
                    // 下游请求自身非法（请求体/schema/超长）与客户端断开不污染账号。
                    if external_error_affects_pool_quality(&err) {
                        self.record_pool_quality_sample(&config, pool_id, false, None, None);
                    }
                    if let Some((_, reason)) = &cooldown_hint {
                        if should_record_external_pool_soft_failure(reason) {
                            // Keep the short-lived failure streak as a ranking
                            // signal, but never turn an ordinary transient
                            // failure into a pool-level cooldown.
                            let _ = self
                                .record_external_pool_soft_failure(pool_id, reason)
                                .await;
                        }
                    }
                    let same_pool_retry_count = same_pool_retry_counts.entry(pool_id).or_insert(0);
                    let same_pool_retry_limit =
                        retry_pipeline::same_pool_retry_limit(&config, &err);
                    if !route.inference_attempt_budget.policy_stopped()
                        && *same_pool_retry_count < same_pool_retry_limit
                        && route.inference_attempt_budget.available_attempts(0) > 0
                        && !(config.external_pool_retry_max_attempts == 0
                            && self.automatic_failover.lock().skip_replay(
                                &route, &pool, &failure_kind, Instant::now(),
                            ))
                    {
                        *same_pool_retry_count = (*same_pool_retry_count).saturating_add(1);
                        if let Some(last) = attempts.last_mut() {
                            last.action = "retry_same_pool".to_string();
                        }
                        tracing::warn!(
                            request_id = %route.request_id,
                            error_id = %route.error_id,
                            pool_id,
                            pool_name = %pool.name,
                            status = err.status.map(|status| status.as_u16()),
                            same_pool_retry_count = *same_pool_retry_count,
                            same_pool_retry_max = same_pool_retry_limit,
                            "external pool retryable status will be retried on the same pool before cross-pool failover"
                        );
                        last_error = Some((pool.clone(), err));
                        if let Some(delay) = external_same_pool_retry_delay(&config) {
                            let delay = dispatch_deadline
                                .map(|deadline| {
                                    delay.min(deadline.saturating_duration_since(Instant::now()))
                                })
                                .unwrap_or(delay);
                            if !delay.is_zero() {
                                tokio::time::sleep(delay).await;
                            }
                        }
                        preselected_pool = Some(pool);
                        continue;
                    }
                    if let Some((duration, reason)) = &cooldown_hint {
                        if reason == "model_mapping_miss" {
                            // Request-scoped mismatch: skip this pool for the current request, but
                            // do not cool down the pool globally for other models.
                        } else if reason == "model_unavailable" {
                            match config.external_pool_model_unavailable_cooldown_mode {
                                ExternalPoolModelUnavailableCooldownMode::Disabled => {}
                                ExternalPoolModelUnavailableCooldownMode::Model => {
                                    let mut models = route.model_cooldown_candidates();
                                    if let Some(model) = outbound_model
                                        .as_deref()
                                        .and_then(normalize_external_pool_model_cooldown_key_model)
                                        .filter(|model| {
                                            !models.iter().any(|existing| existing == model)
                                        })
                                    {
                                        models.push(model);
                                    }
                                    self.mark_pool_model_cooldowns(
                                        pool_id,
                                        *duration,
                                        reason.clone(),
                                        &models,
                                    )
                                    .await;
                                }
                                ExternalPoolModelUnavailableCooldownMode::Pool => {
                                    self.mark_pool_cooldown(pool_id, *duration, reason.clone())
                                        .await;
                                }
                            }
                        } else if should_mark_external_pool_hard_cooldown(reason) {
                            self.mark_pool_cooldown(pool_id, *duration, reason.clone())
                                .await;
                        }
                    }
                    if let Some(reason) = &err.auto_disable_reason {
                        self.auto_disable_pool_if_configured(&pool, &config, reason, &err.message)
                            .await;
                    }
                    // Count the final result once per candidate, even if only replay is enabled.
                    if config.external_pool_retry_max_attempts == 0
                        && err.retryable
                        && (cross_pool_retry || same_pool_retry_limit > 0)
                    {
                        self.automatic_failover.lock().record_failure(
                            &route, &pool, &failure_kind, Instant::now(),
                        );
                    }
                    if cross_pool_retry {
                        last_failure_was_pre_output =
                            external_error_is_pre_output_stream_failure(&err);
                        excluded.insert(pool_id);
                        last_error = Some((pool, err));
                        pool_attempt_index = pool_attempt_index.saturating_add(1);
                        continue;
                    }
                    let response_error_type = anthropic_error_type_for_external_error(&err);
                    let (record_message, message_truncated) = external_error_record_message(&err);
                    let diagnostics = external_error_diagnostics(
                        &route,
                        &err,
                        response_error_type,
                        message_truncated,
                    );
                    self.record_external_failure(
                        &route,
                        Some(&pool),
                        attempts.clone(),
                        &failure_kind,
                        &record_message,
                        diagnostics,
                    );
                    return ExternalPoolForwardOutcome::FinalError(
                        external_final_error_from_error(
                            Some(&pool),
                            attempts,
                            &err,
                            &route.error_id,
                        ),
                    );
                }
            }
        }

        if let Some((pool, err)) = last_error {
            let error_type = error_type_for_external_error(&err);
            let response_error_type = anthropic_error_type_for_external_error(&err);
            let (record_message, message_truncated) = external_error_record_message(&err);
            let diagnostics =
                external_error_diagnostics(&route, &err, response_error_type, message_truncated);
            self.record_external_failure(
                &route,
                Some(&pool),
                attempts.clone(),
                &error_type,
                &record_message,
                diagnostics,
            );
            return ExternalPoolForwardOutcome::FinalError(external_final_error_from_error(
                Some(&pool),
                attempts,
                &err,
                &route.error_id,
            ));
        }

        if let Some(rejection) = attempt_rejection {
            return self.external_attempt_rejection_outcome(&route, attempts, rejection);
        }

        self.record_external_failure(
            &route,
            None,
            attempts.clone(),
            "external_pool_unavailable",
            NO_AVAILABLE_EXTERNAL_POOL_MESSAGE,
            synthetic_external_error_diagnostics(
                &route,
                StatusCode::SERVICE_UNAVAILABLE,
                "external_dispatch",
            ),
        );
        let gateway_retry_stop = self.empty_pool_retry_stop(&config, &route, &attempts, &excluded);
        ExternalPoolForwardOutcome::FinalError(ExternalPoolFinalError {
            gateway_retry_stop,
            retry_after_secs: None,
            status: StatusCode::SERVICE_UNAVAILABLE,
            response_error_type: "service_unavailable".to_string(),
            route_error_type: "external_pool_unavailable".to_string(),
            message: NO_AVAILABLE_EXTERNAL_POOL_MESSAGE.to_string(),
            error_id: route.error_id.clone(),
            retryable: false,
            attempts,
            pool_id: None,
            pool_name: None,
        })
        }.await;
        cancellation_guard.disarm();
        outcome
    }

    fn empty_pool_retry_stop(
        &self,
        config: &ExternalPoolsConfig,
        route: &ExternalRouteRequest,
        attempts: &[ExternalPoolAttempt],
        excluded: &HashSet<u64>,
    ) -> Option<envelope::GatewayRetryStop> {
        if !route.local_attempts.is_empty()
            || !attempts.is_empty()
            || !excluded.is_empty()
            || route.inference_attempt_budget.snapshot().consumed != 0
            || route.inference_attempt_budget.auxiliary_snapshot().consumed != 0
        {
            return None;
        }
        let scope = match route.route_subtype {
            // Only unrestricted direct mode rules out local service on other paths.
            UsageRouteSubtype::ExternalDirectPolicy
                if config.external_direct_policy_enabled
                    && config.external_pool_route_mode == ExternalPoolRouteMode::AllowAll =>
            {
                envelope::GatewayRetryStop::Source
            }
            UsageRouteSubtype::ExternalDirectPolicy | UsageRouteSubtype::ExternalRoutePolicy => {
                envelope::GatewayRetryStop::Route
            }
            UsageRouteSubtype::ExternalFallbackPreflight
                if matches!(
                    route.fallback_reason.as_deref(),
                    Some(
                        "local_no_credentials"
                            | "local_all_disabled"
                            | "local_no_model_compatible"
                            | "unsupported_model"
                    )
                ) =>
            {
                envelope::GatewayRetryStop::Route
            }
            _ => return None,
        };
        let candidates = normalize_external_pool_support_candidates(
            route.model_candidates_for_support().into_iter().flatten(),
        );
        let (stop, _) =
            self.cached_external_retry_stop(&candidates, &route.endpoint, Some(route), None)?;
        match stop {
            envelope::GatewayRetryStop::Source => Some(scope),
            envelope::GatewayRetryStop::Route => Some(envelope::GatewayRetryStop::Route),
        }
    }

    fn external_attempt_rejection_outcome(
        &self,
        route: &ExternalRouteRequest,
        attempts: Vec<ExternalPoolAttempt>,
        rejection: InferenceAttemptRejection,
    ) -> ExternalPoolForwardOutcome {
        let reason = inference_attempt_rejection_reason(rejection);
        let record_message =
            format!("external dispatch rejected by request attempt policy: {reason}");
        self.record_external_failure(
            route,
            None,
            attempts.clone(),
            "inference_attempt_policy",
            &record_message,
            synthetic_external_error_diagnostics(route, StatusCode::SERVICE_UNAVAILABLE, reason),
        );
        ExternalPoolForwardOutcome::FinalError(external_attempt_rejection_final_error(
            route, attempts,
        ))
    }

    fn external_dispatch_deadline_outcome(
        &self,
        route: &ExternalRouteRequest,
        attempts: Vec<ExternalPoolAttempt>,
        config: &ExternalPoolsConfig,
    ) -> ExternalPoolForwardOutcome {
        let message = "Request dispatch deadline exceeded";
        self.record_external_failure(
            route,
            None,
            attempts.clone(),
            "external_pool_deadline_exceeded",
            message,
            synthetic_external_capacity_error_diagnostics(
                route,
                StatusCode::SERVICE_UNAVAILABLE,
                "external_dispatch",
                config,
                None,
            ),
        );
        ExternalPoolForwardOutcome::FinalError(external_capacity_final_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "external_pool_deadline_exceeded",
            message,
            &route.error_id,
        ))
    }

    #[allow(clippy::result_large_err)]
    fn prepare_forward_once(
        &self,
        pool: &ExternalPool,
        route: &ExternalRouteRequest,
        config: &ExternalPoolsConfig,
    ) -> Result<PreparedExternalForwardRequest, ExternalForwardError> {
        let mut prepared = external_pool_prepare_request(route, pool)?;
        let url = external_pool_url(pool, &route.endpoint, config)?;
        let mut headers = forward_headers(&route.headers, pool, route.is_stream())?;
        if pool.header_profile.uses_anthropic_header_policy() {
            prepared.body = sanitize_anthropic_body_for_beta_header(&prepared.body, &headers);
            sync_claude_code_session_header(&mut headers, &prepared.body);
        }
        if !headers.contains_key(header::CONTENT_TYPE) {
            headers.insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/json"),
            );
        }
        let outbound_model = prepared.outbound_model.clone();
        let outbound_body = prepared.body.clone();
        let known_tool_names = external_route_known_tool_names(route);
        let client = self.client_for_pool(pool);
        let mut request = client.post(url).headers(headers).body(prepared.body);
        if let Some(timeout) = external_request_send_timeout(route, config) {
            request = request.timeout(timeout);
        }
        let response_body_timeout_secs = external_response_body_timeout_secs(route, config);
        Ok(PreparedExternalForwardRequest {
            request,
            outbound_model,
            outbound_body,
            known_tool_names,
            response_body_timeout_secs,
        })
    }

    fn client_for_pool(&self, pool: &ExternalPool) -> &reqwest::Client {
        match (pool.wire_profile, pool.tls_profile) {
            (ExternalPoolWireProfile::Default, ExternalPoolTlsProfile::Default) => &self.client,
            (ExternalPoolWireProfile::Http1TitleCase, ExternalPoolTlsProfile::Default) => {
                &self.http1_title_case_client
            }
            (ExternalPoolWireProfile::Default, ExternalPoolTlsProfile::NativeTls) => {
                &self.native_tls_client
            }
            (ExternalPoolWireProfile::Http1TitleCase, ExternalPoolTlsProfile::NativeTls) => {
                &self.native_tls_http1_title_case_client
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn set_dispatch_after_prepare_gate(&self, gate: Arc<TestDispatchAfterPrepareGate>) {
        *self.dispatch_after_prepare_gate.lock() = Some(gate);
    }

    #[cfg(test)]
    async fn wait_at_dispatch_after_prepare_gate(&self) {
        let gate = self.dispatch_after_prepare_gate.lock().take();
        if let Some(gate) = gate {
            gate.prepared.wait().await;
            gate.resume.wait().await;
        }
    }

    async fn forward_prepared_once(
        &self,
        pool: &ExternalPool,
        route: &ExternalRouteRequest,
        lease: ExternalPoolLease,
        config: &ExternalPoolsConfig,
        prepared: PreparedExternalForwardRequest,
    ) -> Result<ExternalForwardResponse, ExternalForwardError> {
        let PreparedExternalForwardRequest {
            request,
            outbound_model,
            outbound_body,
            known_tool_names,
            response_body_timeout_secs,
        } = prepared;
        if external_shared_first_output_expired(&route.inference_attempt_budget) {
            let mut error = external_output_timeout_error(
                UpstreamTimeoutKind::FirstOutput,
                "business-request first-output deadline expired before external send",
                config,
                outbound_model,
                true,
            );
            // No upstream send happened, so this cannot be a pool-health event.
            error.err.cooldown = None;
            return Err(error);
        }
        if let Err(rejection) = route
            .inference_attempt_budget
            .reserve(InferenceAttemptKind::ExternalPool, 0)
        {
            tracing::warn!(
                request_id = %route.request_id,
                error_id = %route.error_id,
                pool_id = pool.id,
                rejection = ?rejection,
                "shared inference attempt policy rejected external upstream send"
            );
            return Err(ExternalForwardError::dispatch_rejected(
                ExternalPoolError {
                    status: Some(StatusCode::SERVICE_UNAVAILABLE),
                    message: "inference request dispatch was not available".to_string(),
                    retryable: false,
                    auto_disable_reason: None,
                    cooldown: None,
                    protocol_error: None,
                    raw_upstream_error: None,
                },
                outbound_model,
                rejection,
            ));
        }
        if let Some(downstream) = route.early_commit.as_ref() {
            downstream.reset_attempt_usage();
        }
        if crate::diagnostics::capture::is_active() {
            if let Some(built) = request.try_clone().and_then(|builder| builder.build().ok()) {
                crate::diagnostics::capture::record(
                    "external_upstream_request",
                    Some(&route.request_id),
                    || {
                        serde_json::json!({
                            "poolId": pool.id,
                            "endpoint": route.endpoint,
                            "outboundModel": outbound_model,
                            "method": built.method().as_str(),
                            "url": built.url().as_str(),
                            "headers": crate::diagnostics::capture::http_headers_json(built.headers()),
                            "body": crate::diagnostics::capture::body_json(&outbound_body),
                        })
                    },
                );
            }
        }
        let upstream_header_started_at = Instant::now();
        let shared_output_deadline =
            external_shared_first_output_deadline(&route.inference_attempt_budget);
        let response = tokio::select! {
            biased;
            _ = external_pool_stream_pre_output_hold_deadline(shared_output_deadline) => {
                route.inference_attempt_budget.record_upstream_header_wait(upstream_header_started_at.elapsed());
                return Err(external_output_timeout_error(
                    UpstreamTimeoutKind::FirstOutput,
                    "business-request first-output deadline expired while waiting for external response headers",
                    config,
                    outbound_model.clone(),
                    true,
                ));
            }
            response = request.send() => {
                route.inference_attempt_budget.record_upstream_header_wait(
                    upstream_header_started_at.elapsed(),
                );
                response.map_err(|err| {
                    tracing::warn!(
                        request_id = %route.request_id,
                        error_id = %route.error_id,
                        pool_id = pool.id,
                        error_class = %sanitized_external_network_error("request send failed", &err),
                        "external pool request send failed"
                    );
                    ExternalForwardError::new(
                        ExternalPoolError {
                            status: err.is_timeout().then_some(StatusCode::GATEWAY_TIMEOUT),
                            message: sanitized_external_network_error("request send failed", &err),
                            retryable: true,
                            auto_disable_reason: None,
                            cooldown: Some((
                                Duration::from_secs(
                                    config.external_pool_network_error_cooldown_secs.max(1),
                                ),
                                "network_error".to_string(),
                            )),
                            protocol_error: err.is_timeout().then_some("response_timeout"),
                            raw_upstream_error: None,
                        },
                        outbound_model.clone(),
                    )
                })?
            },
            _ = lease.wait_until_lost() => {
                return Err(external_pool_lease_lost_forward_error(outbound_model.clone()));
            }
            _ = async {
                match route.early_commit.as_ref() {
                    Some(downstream) => downstream.wait_downstream_closed().await,
                    None => std::future::pending::<()>().await,
                }
            } => {
                return Err(external_early_commit_downstream_gone_error(outbound_model.clone()));
            }
        };

        let status = response.status();
        crate::diagnostics::capture::record(
            "external_upstream_response",
            Some(&route.request_id),
            || {
                serde_json::json!({
                    "poolId": pool.id,
                    "status": status.as_u16(),
                    "httpVersion": format!("{:?}", response.version()),
                    "headerWaitMs": upstream_header_started_at.elapsed().as_millis() as u64,
                    "headers": crate::diagnostics::capture::http_headers_json(response.headers()),
                })
            },
        );
        if !status.is_success() {
            let headers = response.headers().clone();
            let body = tokio::select! {
                biased;
                _ = external_pool_stream_pre_output_hold_deadline(external_shared_first_output_deadline(&route.inference_attempt_budget)) => {
                    return Err(external_output_timeout_error(
                        UpstreamTimeoutKind::FirstOutput,
                        "business-request first-output deadline expired while reading external error response",
                        config,
                        outbound_model.clone(),
                        true,
                    ));
                }
                body = response_bytes_with_limit_and_body_timeout(
                    response,
                    response_body_timeout_secs,
                    EXTERNAL_POOL_ERROR_RESPONSE_MAX_BYTES,
                ) => body.map_err(|err| external_response_body_read_error(
                    err,
                    status,
                    EXTERNAL_POOL_ERROR_RESPONSE_MAX_BYTES,
                    outbound_model.clone(),
                ))?,
                _ = lease.wait_until_lost() => {
                    return Err(external_pool_lease_lost_forward_error(outbound_model.clone()));
                }
            };
            crate::diagnostics::capture::record(
                "upstream_error_body",
                Some(&route.request_id),
                || {
                    serde_json::json!({
                        "phase": "external",
                        "poolId": pool.id,
                        "status": status.as_u16(),
                        "body": crate::diagnostics::capture::body_json(&body),
                    })
                },
            );
            if let Ok(value) = serde_json::from_slice::<serde_json::Value>(&body) {
                observe_external_policy_fee(
                    &route.inference_attempt_budget,
                    &value,
                    pool.id,
                    &pool.name,
                );
            }
            return Err(ExternalForwardError::new(
                classify_external_error(status, body, headers, config),
                outbound_model.clone(),
            ));
        }
        let response_headers = response.headers().clone();
        let status = response.status();
        let response_is_stream = route.is_stream();
        let mut response = response;
        let json_response = response_headers
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(';').next())
            .is_some_and(|value| {
                let mime = value.trim().to_ascii_lowercase();
                mime == "application/json" || mime.ends_with("+json")
            });
        if response_is_stream && json_response {
            // Some upstreams answer a streaming request with a JSON error and HTTP 200.
            // Inspect a bounded prefix; replay every original chunk for all other responses.
            let mut chunks = Vec::new();
            let mut prefix = Vec::new();
            let json_deadline = (response_body_timeout_secs > 0)
                .then(|| Instant::now() + Duration::from_secs(response_body_timeout_secs));
            loop {
                let chunk = tokio::select! {
                    biased;
                    _ = external_pool_stream_pre_output_hold_deadline(shared_output_deadline) => {
                        return Err(external_output_timeout_error(
                            UpstreamTimeoutKind::FirstOutput,
                            "business-request first-output deadline expired while inspecting external JSON response",
                            config,
                            outbound_model.clone(),
                            true,
                        ));
                    }
                    _ = external_pool_stream_pre_output_hold_deadline(json_deadline) => {
                        return Err(external_response_body_read_error(
                            HttpSendError::ResponseBodyTimeout { timeout_secs: response_body_timeout_secs },
                            status,
                            EXTERNAL_POOL_ERROR_RESPONSE_MAX_BYTES,
                            outbound_model.clone(),
                        ));
                    }
                    _ = lease.wait_until_lost() => {
                        return Err(external_pool_lease_lost_forward_error(outbound_model.clone()));
                    }
                    chunk = response.chunk() => chunk,
                };
                match chunk {
                    Ok(Some(chunk)) => {
                        prefix.extend_from_slice(&chunk);
                        chunks.push(Ok(chunk));
                    }
                    Ok(None) => break,
                    Err(error) => {
                        chunks.push(Err(error));
                        break;
                    }
                }
                if prefix.len() > EXTERNAL_POOL_ERROR_RESPONSE_MAX_BYTES {
                    break;
                }
                match serde_json::from_slice::<serde_json::Value>(&prefix) {
                    Ok(value) => {
                        if let Some(refusal) =
                            ExternalAuthoritativeRefusal::from_upstream_error_json(&value)
                        {
                            observe_external_policy_fee(
                                &route.inference_attempt_budget,
                                &value,
                                pool.id,
                                &pool.name,
                            );
                            return Err(ExternalForwardError::new(
                                refusal.upstream_error(
                                    status,
                                    RawUpstreamError::from_bytes(
                                        "external_pool",
                                        Some(status.as_u16()),
                                        response_headers
                                            .get(header::CONTENT_TYPE)
                                            .and_then(|value| value.to_str().ok()),
                                        &prefix,
                                    ),
                                ),
                                outbound_model.clone(),
                            ));
                        }
                        let signal = ExternalUpstreamSignal::from_error_json(&value);
                        if signal.is_some()
                            || external_stream_payload_is_error(false, &value)
                            || external_review_reason(&value).is_some()
                        {
                            observe_external_review_only(
                                &route.inference_attempt_budget,
                                &value,
                                pool.id,
                                &pool.name,
                            );
                        }
                        if status == StatusCode::OK
                            && let Some(signal) = signal
                        {
                            let mut error = signal.into_pre_output_error(
                                EXTERNAL_STREAM_PRE_OUTPUT_ERROR_EVENT,
                                external_retry_after_duration(&response_headers),
                                config,
                            );
                            error.retryable &=
                                effective_external_pool_pre_output_stream_retry_enabled(
                                    pool, config,
                                );
                            return Err(ExternalForwardError::new(error, outbound_model.clone()));
                        }
                        break;
                    }
                    Err(error) if error.is_eof() => {}
                    Err(_) => break,
                }
            }
            let replay = futures::stream::iter(chunks).chain(response.bytes_stream());
            let mut replay_response = axum::http::Response::new(reqwest::Body::wrap_stream(replay));
            *replay_response.status_mut() = status;
            *replay_response.headers_mut() = response_headers.clone();
            response = reqwest::Response::from(replay_response);
        }
        if response_is_stream {
            if success_response_headers_look_like_html(&response_headers) {
                return Err(ExternalForwardError::new(
                    success_protocol_error(
                        &response_headers,
                        None,
                        config,
                        "model endpoint returned an HTML response for a streaming request",
                    ),
                    outbound_model.clone(),
                ));
            }
            route.latency_trace.mark_upstream_header(route.started_at);
            // Legacy early-commit mode explicitly permits slow first content
            // while heartbeats are flowing. Preserve that default when the
            // new request-wide deadline is disabled; opt-in shared protection
            // bounds both clocks before a receiving gateway times out.
            let first_output_timeout_secs = if route.early_commit.is_some()
                && route
                    .inference_attempt_budget
                    .first_output_deadline()
                    .is_none()
            {
                0
            } else {
                config.external_pool_stream_first_output_timeout_secs
            };
            let first_output_clock = Arc::new(ExternalFirstOutputClock::new(
                route.inference_attempt_budget.clone(),
                first_output_timeout_secs,
            ));
            let mut body_stream = response.bytes_stream();
            let upstream_chunk_index =
                crate::diagnostics::capture::is_active().then(|| Arc::new(AtomicU64::new(0)));
            let stream_plan = ExternalStreamProcessingPlan::for_pool(pool, config);
            let client_model: Option<Arc<str>> = route.client_model.as_deref().map(Arc::from);
            let projection_context = build_external_usage_projection_context(
                route,
                pool,
                config.external_pool_usage_projection_uplift_percent,
                config.external_pool_usage_projection_cost_floor_enabled,
                config.external_pool_usage_projection_cost_floor_margin_percent,
                config.external_pool_usage_projection_output_uplift_min_tokens,
                config.external_pool_usage_projection_output_uplift_percent,
            );
            let stream_idle_timeout = (config.external_pool_stream_idle_timeout_secs > 0)
                .then(|| Duration::from_secs(config.external_pool_stream_idle_timeout_secs));
            let stream_usage_projection = projection_context.clone();
            let usage_capture = Arc::new(SyncMutex::new(ExternalUsageCapture {
                enforce_delivery_billing: true,
                stream_response_mode: Some(stream_plan.response_mode),
                zero_usage_repair: zero_usage_repair::ZeroUsageRepairContext::for_attempt(
                    route,
                    pool,
                    projection_context.as_ref(),
                ),
                ..ExternalUsageCapture::default()
            }));
            let stream_usage_capture = usage_capture.clone();
            let latency_trace = route.latency_trace.clone();
            let early_commit_downstream = route.early_commit.clone();
            let route_started_at = route.started_at;
            let stream_error_mask = Arc::new(ExternalStreamErrorMask {
                request_id: route.request_id.clone(),
                error_id: route.error_id.clone(),
                pool_id: pool.id,
                pool_name: pool.name.clone(),
                inference_budget: Some(route.inference_attempt_budget.clone()),
            });
            let transcript_state = Arc::new(SyncMutex::new(
                ExternalAnthropicTranscriptState::new_with_error_context(
                    known_tool_names.iter().cloned(),
                    Some(route.request_id.clone()),
                    Some(route.error_id.clone()),
                )
                .with_force_hide_thinking(route.force_hide_thinking),
            ));
            let mut prefix = Vec::<u8>::new();
            let mut buffer = Vec::<u8>::new();
            let mut last_chunk_at = Instant::now();
            let stream_keepalive_interval =
                external_pool_stream_keepalive_interval(stream_idle_timeout);
            let capture_request_id = upstream_chunk_index
                .as_ref()
                .map(|_| route.request_id.clone());
            let capture_pool_id = pool.id;
            if let Some(downstream) = route.early_commit.as_ref() {
                last_chunk_at = match Box::pin(early_commit::pre_read_early_commit(
                    downstream,
                    &mut body_stream,
                    &mut buffer,
                    &mut prefix,
                    &lease,
                    route,
                    pool,
                    config,
                    &response_headers,
                    projection_context.as_ref(),
                    &usage_capture,
                    stream_plan,
                    stream_error_mask.as_ref(),
                    &transcript_state,
                    stream_idle_timeout,
                    &first_output_clock,
                    &outbound_model,
                    upstream_chunk_index.as_deref(),
                ))
                .await
                {
                    Ok(early_commit::EarlyCommitPreRead::Committed(last_chunk_at)) => last_chunk_at,
                    Ok(early_commit::EarlyCommitPreRead::DownstreamGone) => {
                        drop(lease);
                        return Err(external_early_commit_downstream_gone_error(
                            outbound_model.clone(),
                        ));
                    }
                    Err(err) => {
                        drop(lease);
                        return Err(err);
                    }
                };
            } else if effective_external_pool_pre_output_stream_retry_enabled(pool, config) {
                last_chunk_at = match pre_read_external_stream_before_commit(
                    &mut body_stream,
                    &mut buffer,
                    &mut prefix,
                    &lease,
                    route,
                    pool,
                    config,
                    &response_headers,
                    projection_context.as_ref(),
                    &usage_capture,
                    stream_plan,
                    stream_error_mask.as_ref(),
                    &transcript_state,
                    stream_idle_timeout,
                    &first_output_clock,
                    &outbound_model,
                    upstream_chunk_index.as_deref(),
                )
                .await
                {
                    Ok(last_chunk_at) => last_chunk_at,
                    Err(err) => {
                        drop(lease);
                        return Err(err);
                    }
                };
            }
            let stream = futures::stream::unfold(
                (
                    body_stream,
                    (!prefix.is_empty()).then_some(prefix),
                    buffer,
                    Some(lease),
                    last_chunk_at,
                    Instant::now(),
                    false,
                ),
                move |(
                    mut body_stream,
                    mut prefix,
                    mut buffer,
                    lease,
                    mut last_chunk_at,
                    mut last_keepalive_at,
                    finished,
                )| {
                    let projection_context = projection_context.clone();
                    let usage_capture = usage_capture.clone();
                    let latency_trace = latency_trace.clone();
                    let stream_error_mask = stream_error_mask.clone();
                    let transcript_state = transcript_state.clone();
                    let client_model = client_model.clone();
                    let early_commit_downstream = early_commit_downstream.clone();
                    let upstream_chunk_index = upstream_chunk_index.clone();
                    let capture_request_id = capture_request_id.clone();
                    let first_output_clock = first_output_clock.clone();
                    async move {
                        if finished {
                            return None;
                        }
                        if let Some(prefix_chunk) = prefix.take().filter(|chunk| !chunk.is_empty())
                        {
                            first_output_clock.observe_output(&prefix_chunk);
                            last_keepalive_at = Instant::now();
                            return Some((
                                Ok(Bytes::from(prefix_chunk)),
                                (
                                    body_stream,
                                    None,
                                    buffer,
                                    lease,
                                    last_chunk_at,
                                    last_keepalive_at,
                                    false,
                                ),
                            ));
                        }
                        loop {
                            let projected = drain_sse_events_for_downstream(
                                early_commit_downstream.as_deref(),
                                &mut buffer,
                                projection_context.as_ref(),
                                Some(&usage_capture),
                                Some(stream_error_mask.as_ref()),
                                stream_plan,
                                Some(&mut transcript_state.lock()),
                                client_model.as_deref(),
                            );
                            if !projected.is_empty() {
                                first_output_clock.observe_output(&projected);
                                last_keepalive_at = Instant::now();
                                return Some((
                                    Ok(Bytes::from(projected)),
                                    (
                                        body_stream,
                                        None,
                                        buffer,
                                        lease,
                                        last_chunk_at,
                                        last_keepalive_at,
                                        false,
                                    ),
                                ));
                            }
                            tokio::select! {
                                biased;
                                _ = first_output_clock.wait() => {
                                    drop(lease);
                                    let error = external_timeout_sse_bytes(
                                        UpstreamTimeoutKind::FirstOutput,
                                        &usage_capture,
                                        &stream_error_mask.request_id,
                                    );
                                    return Some((
                                        Ok(error),
                                        (body_stream, None, Vec::new(), None, last_chunk_at, last_keepalive_at, true),
                                    ));
                                }
                                chunk = body_stream.next() => {
                                    match chunk {
                                        Some(Ok(chunk)) => {
                                            record_external_upstream_chunk(
                                                capture_request_id.as_deref(),
                                                capture_pool_id,
                                                upstream_chunk_index.as_deref(),
                                                &chunk,
                                            );
                                            latency_trace
                                                .mark_first_upstream_chunk(route_started_at);
                                            last_chunk_at = Instant::now();
                                            buffer.extend_from_slice(&chunk);
                                            let projected = drain_sse_events_for_downstream(
                                                early_commit_downstream.as_deref(),
                                                &mut buffer,
                                                projection_context.as_ref(),
                                                Some(&usage_capture),
                                                Some(stream_error_mask.as_ref()),
                                                stream_plan,
                                                Some(&mut transcript_state.lock()),
                                                client_model.as_deref(),
                                            );
                                            if !projected.is_empty() {
                                                first_output_clock.observe_output(&projected);
                                                last_keepalive_at = Instant::now();
                                                return Some((
                                                    Ok(Bytes::from(projected)),
                                                    (
                                                        body_stream,
                                                        None,
                                                        buffer,
                                                        lease,
                                                        last_chunk_at,
                                                        last_keepalive_at,
                                                        false,
                                                    ),
                                                ));
                                            }
                                            if buffer.len() > EXTERNAL_POOL_MAX_SSE_EVENT_BUFFER_BYTES {
                                                tracing::warn!(
                                                    request_id = %stream_error_mask.request_id,
                                                    error_id = %stream_error_mask.error_id,
                                                    pool_id = stream_error_mask.pool_id,
                                                    pool_name = %stream_error_mask.pool_name,
                                                    buffered_bytes = buffer.len(),
                                                    max_buffered_bytes = EXTERNAL_POOL_MAX_SSE_EVENT_BUFFER_BYTES,
                                                    "external pool stream event buffer exceeded limit"
                                                );
                                                drop(lease);
                                                return Some((
                                                    Err(std::io::Error::other(
                                                        "external stream event exceeded buffer limit".to_string(),
                                                    )),
                                                    (
                                                        body_stream,
                                                        None,
                                                        Vec::new(),
                                                        None,
                                                        last_chunk_at,
                                                        last_keepalive_at,
                                                        true,
                                                    ),
                                                ));
                                            }
                                        }
                                        Some(Err(err)) => {
                                            tracing::warn!(
                                                request_id = %stream_error_mask.request_id,
                                                error_id = %stream_error_mask.error_id,
                                                pool_id = stream_error_mask.pool_id,
                                                pool_name = %stream_error_mask.pool_name,
                                                error_class = "external_stream_read_error",
                                                "external pool stream read failed"
                                            );
                                            drop(lease);
                                            return Some((
                                                Err(std::io::Error::other(
                                                    ExternalStreamReadError(err.without_url()),
                                                )),
                                                (
                                                    body_stream,
                                                    None,
                                                    Vec::new(),
                                                    None,
                                                    last_chunk_at,
                                                    last_keepalive_at,
                                                    true,
                                                ),
                                            ));
                                        }
                                        None => {
                                            let mut tail = if buffer.is_empty() {
                                                Vec::new()
                                            } else {
                                                process_sse_event_with_plan_and_transcript(
                                                    &buffer,
                                                    projection_context.as_ref(),
                                                    Some(&usage_capture),
                                                    Some(stream_error_mask.as_ref()),
                                                    stream_plan,
                                                    Some(&mut transcript_state.lock()),
                                                    client_model.as_deref(),
                                                )
                                            };
                                            {
                                                let mut transcript_state = transcript_state.lock();
                                                let finished_tail = finish_external_transcript_state(
                                                    &mut transcript_state,
                                                    Some(&usage_capture),
                                                );
                                                record_external_wire_debug_sse_bytes(
                                                    &finished_tail,
                                                    Some(&usage_capture),
                                                    stream_plan,
                                                    ExternalWireDebugStreamSide::ProcessedDownstream,
                                                );
                                                tail.extend(finished_tail);
                                            }
                                            drop(lease);
                                            if tail.is_empty() {
                                                return None;
                                            }
                                            return Some((
                                                Ok(Bytes::from(tail)),
                                                (
                                                    body_stream,
                                                    None,
                                                    Vec::new(),
                                                    None,
                                                    last_chunk_at,
                                                    last_keepalive_at,
                                                    true,
                                                ),
                                            ));
                                        }
                                    }
                                }
                                _ = external_pool_lease_lost(lease.as_ref()) => {
                                    drop(lease);
                                    return Some((
                                        Err(std::io::Error::other(
                                            "external pool lease coordination was lost".to_string(),
                                        )),
                                        (
                                            body_stream,
                                            None,
                                            Vec::new(),
                                            None,
                                            last_chunk_at,
                                            last_keepalive_at,
                                            true,
                                        ),
                                    ));
                                }
                                _ = external_pool_stream_idle_deadline(last_chunk_at, stream_idle_timeout) => {
                                    drop(lease);
                                    let error = external_timeout_sse_bytes(
                                        UpstreamTimeoutKind::Idle,
                                        &usage_capture,
                                        &stream_error_mask.request_id,
                                    );
                                    return Some((
                                        Ok(error),
                                        (
                                            body_stream,
                                            None,
                                            Vec::new(),
                                            None,
                                            last_chunk_at,
                                            last_keepalive_at,
                                            true,
                                        ),
                                    ));
                                }
                                _ = external_pool_stream_keepalive_deadline(
                                    last_keepalive_at,
                                    stream_keepalive_interval,
                                ) => {
                                    last_keepalive_at = Instant::now();
                                    return Some((
                                        Ok(Bytes::from_static(
                                            b"event: ping\ndata: {\"type\": \"ping\"}\n\n",
                                        )),
                                        (
                                            body_stream,
                                            None,
                                            buffer,
                                            lease,
                                            last_chunk_at,
                                            last_keepalive_at,
                                            false,
                                        ),
                                    ));
                                }
                            }
                        }
                    }
                },
            );
            let stream = Body::from_stream(stream);
            let mut builder = Response::builder().status(status);
            apply_forwarded_response_headers(&mut builder, &response_headers, &route.request_id);
            disable_proxy_buffering_for_stream_response(&mut builder);
            let response = builder.body(stream).map_err(|err| {
                ExternalForwardError::new(
                    ExternalPoolError {
                        status: None,
                        message: format!("build external stream response failed: {}", err),
                        retryable: false,
                        auto_disable_reason: None,
                        cooldown: None,
                        protocol_error: None,
                        raw_upstream_error: None,
                    },
                    outbound_model.clone(),
                )
            })?;
            Ok(ExternalForwardResponse {
                response,
                outbound_model,
                outbound_body,
                billing: None,
                delivery: ExternalDeliverySummary::default(),
                stream_usage_capture: Some(stream_usage_capture),
                stream_usage_projection,
            })
        } else {
            let bytes = tokio::select! {
                biased;
                _ = external_pool_stream_pre_output_hold_deadline(external_shared_first_output_deadline(&route.inference_attempt_budget)) => {
                    return Err(external_output_timeout_error(
                        UpstreamTimeoutKind::FirstOutput,
                        "business-request first-output deadline expired while reading external response",
                        config,
                        outbound_model.clone(),
                        true,
                    ));
                }
                body = response_bytes_with_limit_and_body_timeout(
                    response,
                    response_body_timeout_secs,
                    EXTERNAL_POOL_NON_STREAM_RESPONSE_MAX_BYTES,
                ) => body.map_err(|err| external_response_body_read_error(
                    err,
                    status,
                    EXTERNAL_POOL_NON_STREAM_RESPONSE_MAX_BYTES,
                    outbound_model.clone(),
                ))?,
                _ = lease.wait_until_lost() => {
                    return Err(external_pool_lease_lost_forward_error(outbound_model.clone()));
                }
            };
            if response_headers_look_like_sse(&response_headers)
                && serde_json::from_slice::<serde_json::Value>(&bytes).is_err()
            {
                if bytes.iter().all(u8::is_ascii_whitespace) {
                    route.inference_attempt_budget.record_empty_response(
                        crate::anthropic::pool_screening::PoolSide::External,
                        None,
                        "empty_body",
                        Some((pool.id, &pool.name)),
                    );
                }
                return Err(ExternalForwardError::new(
                    success_protocol_error(
                        &response_headers,
                        Some(&bytes),
                        config,
                        "model endpoint returned an SSE response for a non-streaming request",
                    ),
                    outbound_model.clone(),
                ));
            }
            if success_response_looks_like_html(&response_headers, &bytes) {
                return Err(ExternalForwardError::new(
                    success_protocol_error(
                        &response_headers,
                        Some(&bytes),
                        config,
                        "model endpoint returned an HTML response for a non-streaming request",
                    ),
                    outbound_model.clone(),
                ));
            }
            if let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) {
                let signal = if status == StatusCode::OK && json_response {
                    ExternalUpstreamSignal::from_error_json(&value)
                } else {
                    None
                };
                if signal.is_some() || success_response_looks_like_error_body(&value) {
                    observe_external_policy_fee(
                        &route.inference_attempt_budget,
                        &value,
                        pool.id,
                        &pool.name,
                    );
                    if let Some(refusal) =
                        ExternalAuthoritativeRefusal::from_upstream_error_json(&value)
                    {
                        return Err(ExternalForwardError::new(
                            refusal.upstream_error(
                                status,
                                RawUpstreamError::from_bytes(
                                    "external_pool",
                                    Some(status.as_u16()),
                                    response_headers
                                        .get(header::CONTENT_TYPE)
                                        .and_then(|value| value.to_str().ok()),
                                    &bytes,
                                ),
                            ),
                            outbound_model.clone(),
                        ));
                    }
                    let error = match signal {
                        Some(signal) => signal.into_pre_output_error(
                            EXTERNAL_SUCCESS_ERROR_ENVELOPE,
                            external_retry_after_duration(&response_headers),
                            config,
                        ),
                        None => success_error_body_protocol_error(&bytes, config),
                    };
                    return Err(ExternalForwardError::new(error, outbound_model.clone()));
                }
            }
            route.latency_trace.mark_upstream_header(route.started_at);
            drop(lease);
            let projection_context = build_external_usage_projection_context(
                route,
                pool,
                config.external_pool_usage_projection_uplift_percent,
                config.external_pool_usage_projection_cost_floor_enabled,
                config.external_pool_usage_projection_cost_floor_margin_percent,
                config.external_pool_usage_projection_output_uplift_min_tokens,
                config.external_pool_usage_projection_output_uplift_percent,
            );
            let upstream_body = bytes.clone();
            crate::diagnostics::capture::record(
                "external_upstream_body",
                Some(&route.request_id),
                || {
                    serde_json::json!({
                        "poolId": pool.id,
                        "status": status.as_u16(),
                        "body": crate::diagnostics::capture::body_json(&upstream_body),
                    })
                },
            );
            let projected = process_non_stream_response_usage_with_repair(
                bytes,
                Some(route),
                projection_context.as_ref(),
                known_tool_names.iter().cloned(),
                zero_usage_repair::ZeroUsageRepairContext::for_attempt(
                    route,
                    pool,
                    projection_context.as_ref(),
                ),
            );
            external_pool_usage_debug_non_stream_record(ExternalUsageDebugNonStreamRecordContext {
                config,
                route,
                pool,
                outbound_model: outbound_model.as_deref(),
                status,
                response_headers: &response_headers,
                outbound_body: &outbound_body,
                upstream_body: &upstream_body,
                projected: &projected,
            });
            external_pool_wire_debug_non_stream_record(ExternalUsageDebugNonStreamRecordContext {
                config,
                route,
                pool,
                outbound_model: outbound_model.as_deref(),
                status,
                response_headers: &response_headers,
                outbound_body: &outbound_body,
                upstream_body: &upstream_body,
                projected: &projected,
            });
            if projected.protocol_contamination {
                return Err(ExternalForwardError::new(
                    external_protocol_contamination_error(config),
                    outbound_model.clone(),
                ));
            }
            let projected = settle_external_non_stream_delivery(projected);
            let delivery = ExternalDeliverySummary::from_capture(&projected.usage_capture);
            let billing = external_pool_billing_from_capture(route, pool, projected.usage_capture);
            let mut builder = Response::builder().status(status);
            apply_forwarded_response_headers(&mut builder, &response_headers, &route.request_id);
            let upstream_declared_sse = response_headers_look_like_sse(&response_headers);
            let downstream_body = match route.client_model.as_deref() {
                Some(model) => response_model::rewrite_body_model(projected.body, model),
                None => projected.body,
            };
            crate::diagnostics::capture::record("client_response", Some(&route.request_id), || {
                serde_json::json!({
                    "kind": "external",
                    "poolId": pool.id,
                    "status": status.as_u16(),
                    "headers": crate::diagnostics::capture::http_headers_json(&response_headers),
                    "body": crate::diagnostics::capture::body_json(&downstream_body),
                })
            });
            let mut response =
                builder
                    .body(Body::from(downstream_body.clone()))
                    .map_err(|err| {
                        ExternalForwardError::new(
                            ExternalPoolError {
                                status: None,
                                message: format!("build external response failed: {}", err),
                                retryable: false,
                                auto_disable_reason: None,
                                cooldown: None,
                                protocol_error: None,
                                raw_upstream_error: None,
                            },
                            outbound_model.clone(),
                        )
                    })?;
            if upstream_declared_sse
                && serde_json::from_slice::<serde_json::Value>(&downstream_body).is_ok()
            {
                response.headers_mut().insert(
                    header::CONTENT_TYPE,
                    HeaderValue::from_static("application/json"),
                );
            }
            Ok(ExternalForwardResponse {
                response,
                outbound_model,
                outbound_body,
                billing,
                delivery,
                stream_usage_capture: None,
                stream_usage_projection: projection_context,
            })
        }
    }

    #[cfg(test)]
    async fn select_pool(
        &self,
        excluded: &HashSet<u64>,
        config: &ExternalPoolsConfig,
    ) -> Option<ExternalPool> {
        self.scan_pool_availability_uncached(excluded, config, true, None, None, None)
            .await
            .selected_pool
    }

    async fn select_pool_for_route_from_snapshot(
        &self,
        authoritative_pools: &Arc<Vec<ExternalPool>>,
        excluded: &HashSet<u64>,
        config: &ExternalPoolsConfig,
        route: &ExternalRouteRequest,
    ) -> PoolSelectionSnapshot {
        let support_candidates = normalize_external_pool_support_candidates(
            route.model_candidates_for_support().into_iter().flatten(),
        );
        let cooldown_candidates = route.model_cooldown_candidates();
        let filtered = authoritative_pools
            .iter()
            .any(|pool| !external_pool_resolved_model_allowed(pool, route))
            .then(|| {
                Arc::new(
                    authoritative_pools
                        .iter()
                        .filter(|pool| external_pool_resolved_model_allowed(pool, route))
                        .cloned()
                        .collect::<Vec<_>>(),
                )
            });
        let authoritative_pools = filtered.as_ref().unwrap_or(authoritative_pools);
        self.scan_pool_availability_from_snapshot(
            authoritative_pools,
            excluded,
            config,
            true,
            None,
            Some(&support_candidates),
            Some(&cooldown_candidates),
            Some(&route.endpoint),
        )
        .await
    }

    fn select_degraded_fallback_local_pool_from_snapshot(
        &self,
        authoritative_pools: &Arc<Vec<ExternalPool>>,
        excluded: &HashSet<u64>,
        route: &ExternalRouteRequest,
        config: &ExternalPoolsConfig,
    ) -> Option<PoolSelectionSnapshot> {
        let support_candidates = normalize_external_pool_support_candidates(
            route.model_candidates_for_support().into_iter().flatten(),
        );
        let candidates = authoritative_pools
            .iter()
            .filter(|pool| {
                !excluded.contains(&pool.id)
                    && pool.enabled
                    && !pool.is_auto_disabled_now()
                    && external_pool_route_allowed(pool, Some(&route.endpoint))
                    && external_pool_resolved_model_allowed(pool, route)
                    && external_pool_matches_supported_models_normalized(
                        pool,
                        Some(&support_candidates),
                    )
            })
            .cloned()
            .map(|pool| ExternalPoolCandidate {
                pool,
                in_flight: 0,
                transient_failure_streak: 0,
                quality: None,
            })
            .collect::<Vec<_>>();
        if candidates.is_empty() {
            return None;
        }
        let eligible_pools = candidates.len();
        // 降级兜底路径**刻意只用优先级**：走到这里说明 Redis 不可用，
        // 而质量数据正是存在 Redis 里的——此时它要么读不到、要么已经陈旧，
        // 拿它做调度决策比不用更危险。
        let selected_pool = select_external_pool_candidate_legacy(candidates, config)?;
        Some(PoolSelectionSnapshot {
            selected_pool: Some(selected_pool),
            availability: PoolAvailabilitySnapshot {
                eligible_pools,
                available_pools: 1,
                ..PoolAvailabilitySnapshot::default()
            },
            degraded_fallback_local_lease: true,
        })
    }

    #[cfg(test)]
    async fn select_pool_for_route(
        &self,
        excluded: &HashSet<u64>,
        config: &ExternalPoolsConfig,
        route: &ExternalRouteRequest,
    ) -> PoolSelectionSnapshot {
        if !config.external_pools_enabled {
            return PoolSelectionSnapshot::default();
        }
        let authoritative_pools = match self.load_authoritative_pool_snapshot().await {
            Ok(pools) => pools,
            Err(unavailable) => return selection_unavailable_snapshot(unavailable),
        };
        self.select_pool_for_route_from_snapshot(&authoritative_pools, excluded, config, route)
            .await
    }

    #[cfg(test)]
    async fn scan_pool_availability_uncached(
        &self,
        excluded: &HashSet<u64>,
        config: &ExternalPoolsConfig,
        include_selection: bool,
        body_mode_filter: Option<ExternalPoolRequestBodyMode>,
        model_candidates: Option<&[Option<&str>]>,
        model_cooldown_candidates: Option<&[String]>,
    ) -> PoolSelectionSnapshot {
        if !config.external_pools_enabled {
            return PoolSelectionSnapshot::default();
        }
        let authoritative_pools = match self.load_authoritative_pool_snapshot().await {
            Ok(pools) => pools,
            Err(unavailable) => return selection_unavailable_snapshot(unavailable),
        };
        let normalized_candidates = model_candidates.map(|candidates| {
            normalize_external_pool_support_candidates(candidates.iter().flatten().copied())
        });
        self.scan_pool_availability_from_snapshot(
            &authoritative_pools,
            excluded,
            config,
            include_selection,
            body_mode_filter,
            normalized_candidates.as_deref(),
            model_cooldown_candidates,
            None,
        )
        .await
    }

    async fn scan_pool_availability_from_snapshot(
        &self,
        authoritative_pools: &Arc<Vec<ExternalPool>>,
        excluded: &HashSet<u64>,
        config: &ExternalPoolsConfig,
        include_selection: bool,
        body_mode_filter: Option<ExternalPoolRequestBodyMode>,
        model_candidates: Option<&[String]>,
        model_cooldown_candidates: Option<&[String]>,
        endpoint: Option<&str>,
    ) -> PoolSelectionSnapshot {
        let _ = body_mode_filter;
        if !config.external_pools_enabled {
            return PoolSelectionSnapshot::default();
        }
        let pools = authoritative_pools
            .iter()
            .filter(|pool| {
                !excluded.contains(&pool.id)
                    && pool.enabled
                    && !pool.is_auto_disabled_now()
                    && external_pool_route_allowed(pool, endpoint)
                    && external_pool_matches_supported_models_normalized(pool, model_candidates)
            })
            .cloned()
            .collect::<Vec<_>>();
        let mut availability = PoolAvailabilitySnapshot {
            eligible_pools: pools.len(),
            ..PoolAvailabilitySnapshot::default()
        };
        if pools.is_empty() {
            return PoolSelectionSnapshot {
                selected_pool: None,
                availability,
                degraded_fallback_local_lease: false,
            };
        }
        let requested_model_cooldowns: &[String] = if config
            .external_pool_model_unavailable_cooldown_mode
            == ExternalPoolModelUnavailableCooldownMode::Model
        {
            model_cooldown_candidates.unwrap_or(&[])
        } else {
            &[]
        };
        let pool_ids = pools.iter().map(|pool| pool.id).collect::<Vec<_>>();
        let runtimes = match self
            .load_selection_runtime_snapshots(&pool_ids, requested_model_cooldowns)
            .await
        {
            Ok(runtimes) => runtimes,
            Err(err) => {
                let recovery_wait = err
                    .downcast_ref::<ExternalPoolCoordinatorGuardError>()
                    .and_then(|guard| match &guard.state {
                        ExternalPoolCoordinatorGuardState::Recovering { remaining, .. } => {
                            Some(*remaining)
                        }
                        _ => None,
                    });
                tracing::debug!(
                    pool_count = pools.len(),
                    error = %err,
                    "批量读取外部池 Redis 调度协调状态失败，暂停外部池准入"
                );
                availability.temporary_unavailable_pools = pools.len();
                availability.coordinator_unavailable = true;
                availability.coordinator_unavailable_kind =
                    Some(PoolCoordinatorUnavailableKind::RedisError);
                availability.wait_reason = Some(PoolCapacityWaitReason::CoordinatorUnavailable);
                availability.wait_for = recovery_wait;
                return PoolSelectionSnapshot {
                    selected_pool: None,
                    availability,
                    degraded_fallback_local_lease: false,
                };
            }
        };
        self.scan_pool_availability_from_filtered_pools_and_runtimes(
            pools,
            runtimes,
            config,
            include_selection,
        )
    }

    fn scan_pool_availability_from_filtered_pools_and_runtimes(
        &self,
        pools: Vec<ExternalPool>,
        runtimes: Vec<anyhow::Result<PoolRuntimeSnapshot>>,
        config: &ExternalPoolsConfig,
        include_selection: bool,
    ) -> PoolSelectionSnapshot {
        let mut candidates = include_selection.then(Vec::new);
        let mut availability = PoolAvailabilitySnapshot {
            eligible_pools: pools.len(),
            ..PoolAvailabilitySnapshot::default()
        };
        for (pool, runtime) in pools.into_iter().zip(runtimes) {
            let runtime = match runtime {
                Ok(runtime) => runtime,
                Err(err) => {
                    tracing::debug!(
                        pool_id = pool.id,
                        error = %err,
                        "外部池 Redis cooldown 状态无效，仅隔离当前池"
                    );
                    availability.invalid_runtime_pools += 1;
                    availability.temporary_unavailable_pools += 1;
                    continue;
                }
            };
            let in_flight = runtime.in_flight;
            let global_in_flight = runtime.global_in_flight;
            let mut cooldown_remaining_secs = runtime.pool_cooldown_remaining_secs;
            let mut cooldown_reason = runtime.pool_cooldown_reason;
            let mut cooldown_scope =
                (cooldown_remaining_secs > 0).then_some(PoolCooldownScope::Pool);
            if let Some((model_remaining_secs, model_reason)) = (cooldown_remaining_secs == 0)
                .then_some(runtime.model_cooldown)
                .flatten()
            {
                cooldown_remaining_secs = model_remaining_secs;
                cooldown_reason = model_reason;
                cooldown_scope = Some(PoolCooldownScope::Model);
            }
            // Soft failures are a short-lived health signal, not a hard filter.
            // They must affect ranking even when no pool cooldown exists so a
            // healthy lower-priority pool can take over during upstream jitter.
            let transient_failure_streak = runtime.transient_failure_streak;
            match Self::skip_reason(
                &pool,
                in_flight,
                global_in_flight,
                cooldown_remaining_secs,
                config,
            )
            .as_deref()
            {
                None => {
                    availability.available_pools += 1;
                    if let Some(candidates) = candidates.as_mut() {
                        candidates.push(ExternalPoolCandidate {
                            pool,
                            in_flight,
                            transient_failure_streak,
                            quality: runtime.quality,
                        });
                    }
                }
                Some("pool_concurrency_full" | "global_concurrency_full") => {
                    availability.temporary_unavailable_pools += 1;
                    availability.wait_reason = Some(PoolCapacityWaitReason::Full);
                }
                Some("cooldown") => {
                    availability.temporary_unavailable_pools += 1;
                    availability.mark_cooldown(
                        cooldown_remaining_secs,
                        cooldown_reason,
                        cooldown_scope.unwrap_or(PoolCooldownScope::Pool),
                    );
                }
                _ => {}
            }
        }
        if availability.available_pools == 0 && availability.invalid_runtime_pools > 0 {
            availability.coordinator_unavailable = true;
            availability.coordinator_unavailable_kind =
                Some(PoolCoordinatorUnavailableKind::RedisError);
            availability.wait_reason = Some(PoolCapacityWaitReason::CoordinatorUnavailable);
        }
        if let Some(candidates) = candidates.as_ref() {
            self.schedule_relative_quality_probation(candidates, config);
        }
        let selected_pool = if availability.coordinator_unavailable {
            None
        } else {
            candidates.and_then(|candidates| {
                select_external_pool_candidate(candidates, config, external_pool_now_ms())
            })
        };
        PoolSelectionSnapshot {
            selected_pool,
            availability,
            degraded_fallback_local_lease: false,
        }
    }

    #[cfg(test)]
    async fn pool_availability_snapshot(
        &self,
        excluded: &HashSet<u64>,
        config: &ExternalPoolsConfig,
    ) -> PoolAvailabilitySnapshot {
        self.pool_availability_snapshot_inner(excluded, config, true)
            .await
    }

    #[cfg(test)]
    async fn pool_availability_snapshot_inner(
        &self,
        excluded: &HashSet<u64>,
        config: &ExternalPoolsConfig,
        allow_cache: bool,
    ) -> PoolAvailabilitySnapshot {
        if !config.external_pools_enabled {
            return PoolAvailabilitySnapshot::default();
        }
        let cacheable = allow_cache && excluded.is_empty();
        let cache_key = "all";
        let now = Instant::now();
        let cached_snapshot = cacheable
            .then(|| {
                self.availability_cache
                    .lock()
                    .as_ref()
                    .filter(|cached| cached.cache_key == cache_key && cached.expires_at > now)
                    .map(|cached| cached.snapshot.clone())
            })
            .flatten();
        if let Some(snapshot) = cached_snapshot {
            return snapshot;
        }

        let snapshot = self
            .scan_pool_availability_uncached(excluded, config, false, None, None, None)
            .await
            .availability;
        if cacheable {
            *self.availability_cache.lock() = Some(CachedPoolAvailabilitySnapshot {
                cache_key: cache_key.to_string(),
                snapshot: snapshot.clone(),
                expires_at: Instant::now() + EXTERNAL_POOL_AVAILABILITY_CACHE_TTL,
            });
        }
        snapshot
    }

    async fn handle_capacity_unavailable(
        &self,
        route: &ExternalRouteRequest,
        attempts: Vec<ExternalPoolAttempt>,
        config: &ExternalPoolsConfig,
        context: PoolCapacityWaitContext,
        queue_guard: &mut Option<ExternalPoolQueueGuard>,
        wait_started_at: &mut Option<Instant>,
        capacity_waiter: &mut CapacityWaiter,
        dispatch_deadline: Option<Instant>,
    ) -> ExternalCapacityDecision {
        let reason = context.reason;
        let wait_for = context.wait_for;
        if reason == PoolCapacityWaitReason::ModelUnavailable
            || config.external_pool_capacity_mode != ExternalPoolCapacityMode::Wait
        {
            let (error_type, message) = external_capacity_error(reason);
            let route_cooldown = context.all_in_model_cooldown
                && attempts.is_empty()
                && route.inference_attempt_budget.snapshot().consumed == 0
                && route.inference_attempt_budget.auxiliary_snapshot().consumed == 0;
            self.record_external_failure(
                route,
                None,
                attempts,
                error_type,
                message,
                synthetic_external_capacity_error_diagnostics(
                    route,
                    StatusCode::SERVICE_UNAVAILABLE,
                    "external_dispatch",
                    config,
                    Some(&context),
                ),
            );
            let mut error = external_capacity_final_error(
                StatusCode::SERVICE_UNAVAILABLE,
                error_type,
                message,
                &route.error_id,
            );
            if route_cooldown {
                error.gateway_retry_stop = Some(envelope::GatewayRetryStop::Route);
                error.retry_after_secs = context.cooldown_remaining_secs;
            }
            return ExternalCapacityDecision::FinalError(error);
        }

        // Measure the shared deadline from the first wait, so rechecks deduct elapsed time once.
        let started = *wait_started_at.get_or_insert_with(Instant::now);
        let configured_wait = Duration::from_secs(config.effective_dispatch_max_wait_secs());
        let dispatch_limit =
            dispatch_deadline.map(|deadline| deadline.saturating_duration_since(started));
        let max_wait = dispatch_limit.map_or(configured_wait, |limit| configured_wait.min(limit));
        let timeout_error = |attempts| {
            let (error_type, message) = if reason == PoolCapacityWaitReason::CoordinatorUnavailable
            {
                let (code, message) = external_capacity_error(reason);
                (code, message.to_string())
            } else if dispatch_limit == Some(max_wait) {
                (
                    "external_pool_deadline_exceeded",
                    "Request dispatch deadline exceeded".to_string(),
                )
            } else {
                (
                    "external_pool_wait_timeout",
                    format!(
                        "Request capacity wait timed out after {} seconds",
                        max_wait.as_secs()
                    ),
                )
            };
            self.record_external_failure(
                route,
                None,
                attempts,
                error_type,
                &message,
                synthetic_external_capacity_error_diagnostics(
                    route,
                    StatusCode::SERVICE_UNAVAILABLE,
                    "external_dispatch",
                    config,
                    Some(&context),
                ),
            );
            ExternalCapacityDecision::FinalError(external_capacity_final_error(
                StatusCode::SERVICE_UNAVAILABLE,
                error_type,
                message,
                &route.error_id,
            ))
        };
        let remaining = max_wait.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            return timeout_error(attempts);
        }
        // Redis coordinates the queue itself. Wait for recovery without trying to enter it.
        if reason == PoolCapacityWaitReason::CoordinatorUnavailable {
            let wakeup = wait_for
                .unwrap_or_else(|| Duration::from_millis(100))
                .min(Duration::from_secs(1))
                .min(remaining);
            if !wakeup.is_zero() {
                let _ = timeout(wakeup, capacity_waiter.wait_for_change()).await;
            }
            return ExternalCapacityDecision::Retry;
        }

        if queue_guard.is_none() {
            match self
                .enter_external_pool_queue(config.external_pool_max_queued_requests, remaining)
                .await
            {
                Ok(Some(guard)) => *queue_guard = Some(guard),
                Ok(None) => {
                    let message = "Request dispatch queue is full";
                    self.record_external_failure(
                        route,
                        None,
                        attempts,
                        "external_pool_queue_full",
                        message,
                        synthetic_external_capacity_error_diagnostics(
                            route,
                            StatusCode::SERVICE_UNAVAILABLE,
                            "external_dispatch",
                            config,
                            Some(&context),
                        ),
                    );
                    return ExternalCapacityDecision::FinalError(external_capacity_final_error(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "external_pool_queue_full",
                        message,
                        &route.error_id,
                    ));
                }
                Err(err) => {
                    tracing::warn!(error = %err, "占用外部池 Redis 调度排队 lease 失败");
                    let message =
                        "Request dispatch queue unavailable: Redis coordination unavailable";
                    self.record_external_failure(
                        route,
                        None,
                        attempts,
                        "external_pool_queue_error",
                        message,
                        synthetic_external_capacity_error_diagnostics(
                            route,
                            StatusCode::SERVICE_UNAVAILABLE,
                            "external_dispatch",
                            config,
                            Some(&context),
                        ),
                    );
                    return ExternalCapacityDecision::FinalError(external_capacity_final_error(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "external_pool_queue_error",
                        message,
                        &route.error_id,
                    ));
                }
            }
        }
        let queue_renew_error = match queue_guard.as_mut() {
            Some(guard) => guard.renew_if_needed().await.err(),
            None => None,
        };
        if let Some(err) = queue_renew_error {
            tracing::warn!(error = %err, "续期外部池 Redis 调度排队 lease 失败");
            let message = "Request dispatch queue unavailable: Redis coordination unavailable";
            self.record_external_failure(
                route,
                None,
                attempts,
                "external_pool_queue_error",
                message,
                synthetic_external_capacity_error_diagnostics(
                    route,
                    StatusCode::SERVICE_UNAVAILABLE,
                    "external_dispatch",
                    config,
                    Some(&context),
                ),
            );
            return ExternalCapacityDecision::FinalError(external_capacity_final_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "external_pool_queue_error",
                message,
                &route.error_id,
            ));
        }

        let mut wakeup = wait_for
            .unwrap_or_else(|| Duration::from_secs(1))
            .min(Duration::from_secs(1));
        let remaining = max_wait.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            return timeout_error(attempts);
        }
        wakeup = wakeup.min(remaining);
        if !wakeup.is_zero() {
            let _ = timeout(wakeup, capacity_waiter.wait_for_change()).await;
        }
        ExternalCapacityDecision::Retry
    }

    fn skip_reason(
        pool: &ExternalPool,
        in_flight: u32,
        global_in_flight: u32,
        cooldown_remaining_secs: u64,
        config: &ExternalPoolsConfig,
    ) -> Option<String> {
        if !config.external_pools_enabled {
            return Some("external_pools_disabled".to_string());
        }
        if !pool.enabled {
            return Some("disabled".to_string());
        }
        if pool.is_auto_disabled_now() {
            return Some("auto_disabled".to_string());
        }
        if cooldown_remaining_secs > 0 {
            return Some("cooldown".to_string());
        }
        let per_pool_max = pool.max_concurrent_requests.max(1);
        if in_flight >= per_pool_max {
            return Some("pool_concurrency_full".to_string());
        }
        let global_max = config.external_pool_global_max_concurrent_requests;
        if global_max > 0 && global_in_flight >= global_max {
            return Some("global_concurrency_full".to_string());
        }
        None
    }

    async fn acquire_pool_for_route(
        &self,
        pool: &ExternalPool,
        config: &ExternalPoolsConfig,
        route: &ExternalRouteRequest,
    ) -> PoolAcquireResult {
        let model_cooldown_candidates = route.model_cooldown_candidates();
        self.acquire_pool_with_model_cooldowns(pool, config, &model_cooldown_candidates)
            .await
    }

    fn acquire_degraded_fallback_local_pool(&self, pool: &ExternalPool) -> PoolAcquireResult {
        let max_concurrent = pool.max_concurrent_requests.max(1);
        let limiter = {
            let mut limiters = self.degraded_fallback_local_leases.lock();
            limiters
                .entry((pool.id, max_concurrent))
                .or_insert_with(|| Arc::new(Semaphore::new(max_concurrent as usize)))
                .clone()
        };
        match limiter.try_acquire_owned() {
            Ok(permit) => PoolAcquireResult::Acquired(ExternalPoolLease::degraded_fallback_local(
                self.clone(),
                pool.id,
                uuid::Uuid::new_v4().to_string(),
                permit,
            )),
            Err(_) => PoolAcquireResult::Unavailable(PoolAcquireUnavailable {
                reason: PoolCapacityWaitReason::Full,
                wait_for: None,
                exclude_pool_for_reselect: true,
                detail: "degraded_fallback_local_capacity_full",
            }),
        }
    }

    fn validate_pool_dispatch_fence(
        &self,
        pool: &ExternalPool,
    ) -> impl Future<Output = PoolDispatchFenceResult> + Send + 'static {
        let key = (pool.id, pool.revision);
        let (flight, start_query) = {
            let mut flights = self.dispatch_fence_flights.lock();
            match flights.get(&key) {
                Some(flight) => (flight.clone(), false),
                None => {
                    let flight = Arc::new(PoolDispatchFenceFlight::new());
                    flights.insert(key, flight.clone());
                    (flight, true)
                }
            }
        };
        if start_query {
            let manager = self.clone();
            let query_flight = flight.clone();
            tokio::spawn(async move {
                tokio::task::yield_now().await;
                let result = manager.query_pool_dispatch_fence(key.0, key.1).await;
                {
                    let mut flights = manager.dispatch_fence_flights.lock();
                    if flights
                        .get(&key)
                        .is_some_and(|current| Arc::ptr_eq(current, &query_flight))
                    {
                        flights.remove(&key);
                    }
                }
                query_flight.complete(result);
            });
        }
        async move {
            match timeout(
                EXTERNAL_POOL_DISPATCH_FENCE_SHARED_WAIT_TIMEOUT,
                flight.wait(),
            )
            .await
            {
                Ok(result) => result,
                Err(_) => PoolDispatchFenceResult::CoordinatorUnavailable(
                    ExternalPoolSelectionUnavailable {
                        kind: ExternalPoolSelectionFailureKind::PostgresTimeout,
                        retry_after: EXTERNAL_POOL_SELECTION_RETRY_AFTER,
                    },
                ),
            }
        }
    }

    async fn query_pool_dispatch_fence(
        &self,
        pool_id: u64,
        revision: u64,
    ) -> PoolDispatchFenceResult {
        let permit = match self.selection_breaker.try_begin() {
            Ok(permit) => permit,
            Err(unavailable) => {
                if unavailable.kind == ExternalPoolSelectionFailureKind::AdmissionSaturated {
                    self.selection_saturated.fetch_add(1, Ordering::Relaxed);
                }
                return PoolDispatchFenceResult::CoordinatorUnavailable(unavailable);
            }
        };
        #[cfg(test)]
        self.dispatch_fence_pg_loads.fetch_add(1, Ordering::Relaxed);
        match timeout(
            EXTERNAL_POOL_DISPATCH_FENCE_TIMEOUT,
            self.postgres
                .external_pool_dispatch_revision_matches(pool_id, revision),
        )
        .await
        {
            Ok(Ok(true)) => {
                permit.success();
                PoolDispatchFenceResult::Current
            }
            Ok(Ok(false)) => {
                permit.success();
                PoolDispatchFenceResult::Changed
            }
            Ok(Err(_)) => {
                permit.failure(ExternalPoolSelectionFailureKind::PostgresError);
                PoolDispatchFenceResult::CoordinatorUnavailable(ExternalPoolSelectionUnavailable {
                    kind: ExternalPoolSelectionFailureKind::PostgresError,
                    retry_after: EXTERNAL_POOL_SELECTION_RETRY_AFTER,
                })
            }
            Err(_) => {
                permit.failure(ExternalPoolSelectionFailureKind::PostgresTimeout);
                PoolDispatchFenceResult::CoordinatorUnavailable(ExternalPoolSelectionUnavailable {
                    kind: ExternalPoolSelectionFailureKind::PostgresTimeout,
                    retry_after: EXTERNAL_POOL_SELECTION_RETRY_AFTER,
                })
            }
        }
    }

    #[cfg(test)]
    fn dispatch_fence_pg_loads_for_test(&self) -> u64 {
        self.dispatch_fence_pg_loads.load(Ordering::Acquire)
    }

    #[cfg(test)]
    async fn acquire_pool(
        &self,
        pool: &ExternalPool,
        config: &ExternalPoolsConfig,
    ) -> PoolAcquireResult {
        self.acquire_pool_with_model_cooldowns(pool, config, &[])
            .await
    }

    async fn acquire_pool_with_model_cooldowns(
        &self,
        pool: &ExternalPool,
        config: &ExternalPoolsConfig,
        model_cooldown_candidates: &[String],
    ) -> PoolAcquireResult {
        self.acquire_pool_with_model_cooldowns_and_max_age(
            pool,
            config,
            model_cooldown_candidates,
            Duration::from_secs(EXTERNAL_POOL_LEASE_MAX_AGE_SECS),
        )
        .await
    }

    async fn acquire_pool_with_model_cooldowns_and_max_age(
        &self,
        pool: &ExternalPool,
        config: &ExternalPoolsConfig,
        model_cooldown_candidates: &[String],
        max_age: Duration,
    ) -> PoolAcquireResult {
        self.acquire_pool_with_model_cooldowns_and_max_age_inner(
            pool,
            config,
            model_cooldown_candidates,
            max_age,
            0,
        )
        .await
    }

    async fn acquire_pool_with_model_cooldowns_and_max_age_inner(
        &self,
        pool: &ExternalPool,
        config: &ExternalPoolsConfig,
        model_cooldown_candidates: &[String],
        max_age: Duration,
        epoch_reconciliations: usize,
    ) -> PoolAcquireResult {
        let Some(release_permit) = self.release_dispatcher.try_reserve() else {
            return PoolAcquireResult::Unavailable(PoolAcquireUnavailable {
                reason: PoolCapacityWaitReason::CoordinatorUnavailable,
                wait_for: Some(Duration::from_millis(50)),
                exclude_pool_for_reselect: false,
                detail: "release_backlog_saturated",
            });
        };
        let coordination_epoch = match self.external_pool_coordination_epoch().await {
            Ok(epoch) => epoch,
            Err(err) => {
                self.mark_external_pool_coordinator_probe_required();
                tracing::warn!(pool_id = pool.id, error = %err, "外部池 Redis 协调 epoch 暂不可用");
                return PoolAcquireResult::Unavailable(PoolAcquireUnavailable {
                    reason: PoolCapacityWaitReason::CoordinatorUnavailable,
                    wait_for: None,
                    exclude_pool_for_reselect: false,
                    detail: "coordinator_epoch_unavailable",
                });
            }
        };
        let mut cooldown_keys = vec![format!("external_pool:{}:cooldown", pool.id)];
        if config.external_pool_model_unavailable_cooldown_mode
            == ExternalPoolModelUnavailableCooldownMode::Model
        {
            cooldown_keys.extend(
                model_cooldown_candidates
                    .iter()
                    .map(|model| external_pool_model_cooldown_key(pool.id, model)),
            );
        }
        let coordinator_permit = match self.coordinator_breaker.try_begin() {
            Ok(permit) => permit,
            Err(open) => {
                return PoolAcquireResult::Unavailable(PoolAcquireUnavailable {
                    reason: PoolCapacityWaitReason::CoordinatorUnavailable,
                    wait_for: Some(open.retry_after),
                    exclude_pool_for_reselect: false,
                    detail: "coordinator_breaker_open",
                });
            }
        };
        let lease_id = uuid::Uuid::new_v4().to_string();
        let mut pending_lease = Some(ExternalPoolLease::pending(
            self.clone(),
            pool.id,
            lease_id.clone(),
            coordination_epoch.clone(),
            max_age,
            release_permit,
        ));
        let acquire_result = match timeout(
            EXTERNAL_POOL_COORDINATOR_REDIS_OPERATION_TIMEOUT,
            self.redis.acquire_external_pool_lease(
                pool.id,
                &lease_id,
                &coordination_epoch,
                pool.max_concurrent_requests.max(1),
                config.external_pool_global_max_concurrent_requests,
                Some(max_age),
                &cooldown_keys,
            ),
        )
        .await
        {
            Ok(Ok(result)) => {
                coordinator_permit.success();
                result
            }
            Ok(Err(err)) => {
                self.mark_external_pool_coordinator_probe_required();
                coordinator_permit.failure(ExternalPoolCoordinatorFailureKind::RedisError);
                tracing::debug!(
                    pool_id = pool.id,
                    error = %err,
                    "占用外部池 Redis 并发槽失败"
                );
                return PoolAcquireResult::Unavailable(PoolAcquireUnavailable {
                    reason: PoolCapacityWaitReason::CoordinatorUnavailable,
                    wait_for: None,
                    exclude_pool_for_reselect: false,
                    detail: "lease_acquire_error",
                });
            }
            Err(_) => {
                self.mark_external_pool_coordinator_probe_required();
                coordinator_permit.failure(ExternalPoolCoordinatorFailureKind::Timeout);
                return PoolAcquireResult::Unavailable(PoolAcquireUnavailable {
                    reason: PoolCapacityWaitReason::CoordinatorUnavailable,
                    wait_for: None,
                    exclude_pool_for_reselect: false,
                    detail: "lease_acquire_timeout",
                });
            }
        };
        match acquire_result {
            RedisExternalPoolLeaseAcquireResult::Acquired {
                lease_id: acquired_lease_id,
                ..
            } if acquired_lease_id == lease_id => {
                let mut lease = pending_lease.take().expect("pending external pool lease");
                lease.confirm();
                PoolAcquireResult::Acquired(lease)
            }
            RedisExternalPoolLeaseAcquireResult::Acquired { .. } => {
                PoolAcquireResult::Unavailable(PoolAcquireUnavailable {
                    reason: PoolCapacityWaitReason::CoordinatorUnavailable,
                    wait_for: None,
                    exclude_pool_for_reselect: false,
                    detail: "lease_acquire_id_mismatch",
                })
            }
            RedisExternalPoolLeaseAcquireResult::PoolCooldown { remaining } => {
                pending_lease
                    .take()
                    .expect("pending external pool lease")
                    .disarm();
                PoolAcquireResult::Unavailable(PoolAcquireUnavailable {
                    reason: PoolCapacityWaitReason::Cooldown,
                    wait_for: Some(remaining.unwrap_or_else(|| Duration::from_secs(1))),
                    exclude_pool_for_reselect: true,
                    detail: "cooldown_during_atomic_acquire",
                })
            }
            RedisExternalPoolLeaseAcquireResult::ModelCooldown { remaining } => {
                pending_lease
                    .take()
                    .expect("pending external pool lease")
                    .disarm();
                PoolAcquireResult::Unavailable(PoolAcquireUnavailable {
                    reason: PoolCapacityWaitReason::ModelUnavailable,
                    wait_for: Some(remaining.unwrap_or_else(|| Duration::from_secs(1))),
                    exclude_pool_for_reselect: true,
                    detail: "model_cooldown_during_atomic_acquire",
                })
            }
            RedisExternalPoolLeaseAcquireResult::PoolCapacityFull { .. } => {
                pending_lease
                    .take()
                    .expect("pending external pool lease")
                    .disarm();
                PoolAcquireResult::Unavailable(PoolAcquireUnavailable {
                    reason: PoolCapacityWaitReason::Full,
                    wait_for: None,
                    exclude_pool_for_reselect: true,
                    detail: "pool_concurrency_full_during_atomic_acquire",
                })
            }
            RedisExternalPoolLeaseAcquireResult::GlobalCapacityFull { .. } => {
                pending_lease
                    .take()
                    .expect("pending external pool lease")
                    .disarm();
                PoolAcquireResult::Unavailable(PoolAcquireUnavailable {
                    reason: PoolCapacityWaitReason::Full,
                    wait_for: None,
                    exclude_pool_for_reselect: false,
                    detail: "global_concurrency_full_during_atomic_acquire",
                })
            }
            RedisExternalPoolLeaseAcquireResult::Released => {
                pending_lease
                    .take()
                    .expect("pending external pool lease")
                    .disarm();
                PoolAcquireResult::Unavailable(PoolAcquireUnavailable {
                    reason: PoolCapacityWaitReason::CoordinatorUnavailable,
                    wait_for: None,
                    exclude_pool_for_reselect: false,
                    detail: "lease_released_before_acquire",
                })
            }
            RedisExternalPoolLeaseAcquireResult::CoordinatorEpochMismatch { .. } => {
                pending_lease
                    .take()
                    .expect("pending external pool lease")
                    .disarm();
                if epoch_reconciliations >= 3 {
                    return PoolAcquireResult::Unavailable(PoolAcquireUnavailable {
                        reason: PoolCapacityWaitReason::CoordinatorUnavailable,
                        wait_for: None,
                        exclude_pool_for_reselect: false,
                        detail: "coordinator_epoch_churn",
                    });
                }
                self.mark_external_pool_coordinator_probe_required();
                Box::pin(self.acquire_pool_with_model_cooldowns_and_max_age_inner(
                    pool,
                    config,
                    model_cooldown_candidates,
                    max_age,
                    epoch_reconciliations + 1,
                ))
                .await
            }
            RedisExternalPoolLeaseAcquireResult::CoordinatorRecovering { remaining, .. } => {
                pending_lease
                    .take()
                    .expect("pending external pool lease")
                    .disarm();
                PoolAcquireResult::Unavailable(PoolAcquireUnavailable {
                    reason: PoolCapacityWaitReason::CoordinatorUnavailable,
                    wait_for: Some(remaining),
                    exclude_pool_for_reselect: false,
                    detail: "coordinator_restart_recovery",
                })
            }
        }
    }

    async fn enter_external_pool_queue(
        &self,
        max_queued: u32,
        max_wait: Duration,
    ) -> anyhow::Result<Option<ExternalPoolQueueGuard>> {
        let lease_id = uuid::Uuid::new_v4().to_string();
        let lease_policy = external_pool_queue_lease_policy(Some(max_wait));
        // Arm cleanup before awaiting Redis so cancellation and commit-unknown both remove this ID.
        let guard = ExternalPoolQueueGuard::new(self.clone(), lease_id.clone(), lease_policy);
        let admitted = timeout(
            EXTERNAL_POOL_QUEUE_REDIS_OPERATION_TIMEOUT,
            self.redis.try_enter_external_pool_dispatch_queue(
                &lease_id,
                max_queued,
                lease_policy.ttl_secs,
            ),
        )
        .await
        .map_err(|_| {
            anyhow::anyhow!(
                "Redis external pool queue admission timed out after {}ms",
                EXTERNAL_POOL_QUEUE_REDIS_OPERATION_TIMEOUT.as_millis()
            )
        })??;
        if admitted {
            Ok(Some(guard))
        } else {
            guard.disarm();
            Ok(None)
        }
    }

    async fn touch_pool(
        &self,
        pool_id: u64,
        lease_id: &str,
        ttl_secs: usize,
        coordination_epoch: &str,
    ) -> anyhow::Result<bool> {
        let current_epoch = self.external_pool_coordination_epoch().await?;
        if current_epoch != coordination_epoch {
            return Ok(false);
        }
        match self
            .redis
            .touch_external_pool_lease(pool_id, lease_id, ttl_secs, coordination_epoch)
            .await
        {
            Ok(touched) => return Ok(touched),
            Err(err) => {
                self.mark_external_pool_coordinator_probe_required();
                return Err(err);
            }
        }
    }

    async fn record_external_pool_soft_failure(&self, pool_id: u64, reason: &str) -> Option<u64> {
        let key = external_pool_transient_failure_key(pool_id);
        match timeout(
            EXTERNAL_POOL_AUTO_DISABLE_REDIS_TIMEOUT,
            self.redis
                .incr_with_ttl(&key, EXTERNAL_POOL_TRANSIENT_FAILURE_WINDOW_SECS),
        )
        .await
        {
            Ok(Ok(streak)) => {
                tracing::debug!(
                    pool_id,
                    reason,
                    streak = streak.max(1),
                    window_secs = EXTERNAL_POOL_TRANSIENT_FAILURE_WINDOW_SECS,
                    "recorded external pool soft failure for health-aware selection"
                );
            }
            Ok(Err(err)) => {
                tracing::warn!(
                    pool_id,
                    reason,
                    error = %err,
                    "外部池软失败计数写入失败"
                );
            }
            Err(_) => {
                tracing::warn!(
                    pool_id,
                    reason,
                    timeout_ms = EXTERNAL_POOL_AUTO_DISABLE_REDIS_TIMEOUT.as_millis(),
                    "外部池软失败计数写入超时"
                );
            }
        }
        let reason_key = external_pool_transient_failure_reason_key(pool_id, reason);
        let reason_streak = match timeout(
            EXTERNAL_POOL_AUTO_DISABLE_REDIS_TIMEOUT,
            self.redis
                .incr_with_ttl(&reason_key, EXTERNAL_POOL_TRANSIENT_FAILURE_WINDOW_SECS),
        )
        .await
        {
            Ok(Ok(streak)) => Some(streak.max(1)),
            Ok(Err(err)) => {
                tracing::warn!(
                    pool_id,
                    reason,
                    error = %err,
                    "外部池按错误原因统计软失败计数写入失败"
                );
                None
            }
            Err(_) => {
                tracing::warn!(
                    pool_id,
                    reason,
                    timeout_ms = EXTERNAL_POOL_AUTO_DISABLE_REDIS_TIMEOUT.as_millis(),
                    "外部池按错误原因统计软失败计数写入超时"
                );
                None
            }
        };
        self.invalidate_external_pool_runtime_capacity_state();
        self.capacity_signal.notify_state_changed();
        reason_streak
    }

    async fn mark_pool_cooldown(&self, pool_id: u64, duration: Duration, reason: String) {
        let until = Utc::now() + chrono::Duration::from_std(duration).unwrap_or_default();
        if let Err(err) = self
            .redis
            .set_json(
                format!("external_pool:{}:cooldown", pool_id),
                &json!({ "until": until.to_rfc3339(), "reason": reason }),
                duration.as_secs().max(1) as usize,
            )
            .await
        {
            tracing::warn!(pool_id, "写入外部池 Redis cooldown 失败: {}", err);
        }
        self.invalidate_external_pool_runtime_capacity_state();
        self.capacity_signal.notify_state_changed();
    }

    async fn mark_pool_model_cooldowns(
        &self,
        pool_id: u64,
        duration: Duration,
        reason: String,
        models: &[String],
    ) {
        if models.is_empty() {
            return;
        }
        let until = Utc::now() + chrono::Duration::from_std(duration).unwrap_or_default();
        let ttl = duration.as_secs().max(1) as usize;
        for model in models {
            let key = external_pool_model_cooldown_key(pool_id, model);
            if let Err(err) = self
                .redis
                .set_json(
                    key,
                    &json!({
                        "until": until.to_rfc3339(),
                        "reason": reason,
                        "model": model,
                    }),
                    ttl,
                )
                .await
            {
                tracing::warn!(
                    pool_id,
                    model = %model,
                    "写入外部池模型级 Redis cooldown 失败: {}",
                    err
                );
            }
        }
        self.invalidate_external_pool_runtime_capacity_state();
        self.capacity_signal.notify_state_changed();
    }

    pub async fn clear_pool_cooldowns(&self, pool_id: u64) -> anyhow::Result<usize> {
        let pool_keys = [
            format!("external_pool:{pool_id}:cooldown"),
            external_pool_transient_failure_key(pool_id),
            external_pool_quality_key(pool_id),
        ];
        let pool_deleted = self.redis.del_many(&pool_keys).await?;
        let model_deleted = self
            .redis
            .del_pattern(format!("external_pool:{pool_id}:model_cooldown:*"))
            .await?;
        let reason_deleted = self
            .redis
            .del_pattern(format!("external_pool:{pool_id}:transient_failures:*"))
            .await?;
        self.automatic_failover.lock().clear_pool(pool_id);
        self.invalidate_external_pool_runtime_capacity_state();
        self.capacity_signal.notify_state_changed();
        Ok(pool_deleted
            .saturating_add(model_deleted)
            .saturating_add(reason_deleted))
    }

    #[cfg(test)]
    async fn load_pool_runtime_snapshot(
        &self,
        pool_id: u64,
        models: &[String],
    ) -> anyhow::Result<PoolRuntimeSnapshot> {
        self.load_pool_runtime_snapshots(&[pool_id], models)
            .await?
            .pop()
            .ok_or_else(|| anyhow::anyhow!("Redis returned no external pool runtime snapshot"))
            .and_then(|runtime| runtime)
    }

    async fn load_pool_runtime_snapshots(
        &self,
        pool_ids: &[u64],
        models: &[String],
    ) -> anyhow::Result<Vec<anyhow::Result<PoolRuntimeSnapshot>>> {
        if pool_ids.is_empty() {
            return Ok(Vec::new());
        }
        let requests = pool_ids
            .iter()
            .map(|pool_id| ExternalPoolCoordinatorSnapshotRequest {
                pool_id: *pool_id,
                cooldown_keys: external_pool_cooldown_keys(*pool_id, models),
                transient_failure_key: external_pool_transient_failure_key(*pool_id),
                // 质量状态始终随并发/冷却一起读取：它与既有键在同一次 Lua
                // 往返内完成，额外开销只有一个 GET。若改为按开关条件读取，
                // 选择运行态快照的缓存键就要带上开关状态，开关切换会让缓存
                // 失效并在热路径上造成抖动。读取与否和是否参与评分解耦，
                // 由 select_external_pool_candidate 按配置决定。
                quality_key: Some(external_pool_quality_key(*pool_id)),
            })
            .collect::<Vec<_>>();
        let mut epoch_reconciliations = 0usize;
        let coordinators = loop {
            let coordinator_permit = self.coordinator_breaker.try_begin().map_err(|open| {
                anyhow::anyhow!(
                    "external pool coordinator breaker is open; retry after {}ms",
                    open.retry_after.as_millis().max(1)
                )
            })?;
            let coordination_epoch = match self.external_pool_coordination_epoch().await {
                Ok(epoch) => epoch,
                Err(err) => {
                    self.mark_external_pool_coordinator_probe_required();
                    coordinator_permit.failure(ExternalPoolCoordinatorFailureKind::RedisError);
                    return Err(err);
                }
            };
            if coordination_epoch.is_empty() {
                coordinator_permit.failure(ExternalPoolCoordinatorFailureKind::RedisError);
                anyhow::bail!("external pool coordinator epoch is empty");
            }
            match timeout(
                EXTERNAL_POOL_COORDINATOR_REDIS_OPERATION_TIMEOUT,
                self.redis.external_pool_coordinator_snapshots(
                    &requests,
                    Some(Duration::from_secs(
                        DEFAULT_EXTERNAL_POOL_REQUEST_TIMEOUT_SECS.saturating_mul(2),
                    )),
                    &coordination_epoch,
                ),
            )
            .await
            {
                Ok(Ok(coordinators)) => {
                    coordinator_permit.success();
                    break coordinators;
                }
                Ok(Err(err)) => {
                    let guard_state = err
                        .downcast_ref::<ExternalPoolCoordinatorGuardError>()
                        .map(|guard| guard.state.clone());
                    if let Some(guard_state) = guard_state {
                        coordinator_permit.success();
                        match guard_state {
                            ExternalPoolCoordinatorGuardState::EpochMismatch { .. }
                                if epoch_reconciliations < 3 =>
                            {
                                epoch_reconciliations += 1;
                                self.mark_external_pool_coordinator_probe_required();
                                continue;
                            }
                            state => {
                                return Err(anyhow::Error::new(
                                    ExternalPoolCoordinatorGuardError { state },
                                ));
                            }
                        }
                    }
                    self.mark_external_pool_coordinator_probe_required();
                    coordinator_permit.failure(ExternalPoolCoordinatorFailureKind::RedisError);
                    return Err(err);
                }
                Err(_) => {
                    self.mark_external_pool_coordinator_probe_required();
                    coordinator_permit.failure(ExternalPoolCoordinatorFailureKind::Timeout);
                    return Err(anyhow::anyhow!(
                        "Redis external pool coordinator snapshot timed out after {}ms",
                        EXTERNAL_POOL_COORDINATOR_REDIS_OPERATION_TIMEOUT.as_millis()
                    ));
                }
            }
        };
        if coordinators.len() != requests.len() {
            anyhow::bail!("Redis returned an incomplete external pool coordinator snapshot batch");
        }
        Ok(requests
            .iter()
            .zip(coordinators)
            .map(|(request, coordinator)| {
                decode_pool_runtime_snapshot(
                    request.pool_id,
                    models,
                    &request.cooldown_keys,
                    coordinator,
                )
            })
            .collect())
    }

    async fn load_selection_runtime_snapshots(
        &self,
        pool_ids: &[u64],
        models: &[String],
    ) -> anyhow::Result<Vec<anyhow::Result<PoolRuntimeSnapshot>>> {
        let key = SelectionRuntimeSnapshotKey {
            pool_ids: pool_ids.to_vec(),
            models: models.to_vec(),
        };
        if let Some(snapshots) = self.cached_selection_runtime_snapshots(&key) {
            return Ok(materialize_selection_runtime_snapshots(snapshots));
        }

        let _refresh = self.selection_runtime_snapshot_refresh_lock.lock().await;
        if let Some(snapshots) = self.cached_selection_runtime_snapshots(&key) {
            return Ok(materialize_selection_runtime_snapshots(snapshots));
        }

        let snapshots = self.load_pool_runtime_snapshots(pool_ids, models).await?;
        let cacheable = snapshots
            .into_iter()
            .map(|snapshot| snapshot.map_err(|err| err.to_string()))
            .collect::<Vec<_>>();
        *self.selection_runtime_snapshot.lock() = Some(CachedSelectionRuntimeSnapshot {
            key,
            snapshots: cacheable.clone(),
            expires_at: Instant::now() + EXTERNAL_POOL_SELECTION_RUNTIME_SNAPSHOT_TTL,
        });
        Ok(materialize_selection_runtime_snapshots(cacheable))
    }

    fn maybe_spawn_selection_runtime_snapshot_refresh(&self, key: SelectionRuntimeSnapshotKey) {
        if self.cached_selection_runtime_snapshots(&key).is_some() {
            return;
        }
        let Ok(refresh_guard) = self
            .selection_runtime_snapshot_refresh_lock
            .clone()
            .try_lock_owned()
        else {
            return;
        };
        let manager = self.clone();
        tokio::spawn(async move {
            let _refresh_guard = refresh_guard;
            if manager.cached_selection_runtime_snapshots(&key).is_some() {
                return;
            }
            let snapshots = match manager
                .load_pool_runtime_snapshots(&key.pool_ids, &key.models)
                .await
            {
                Ok(snapshots) => snapshots,
                Err(err) => {
                    tracing::debug!(
                        pool_count = key.pool_ids.len(),
                        model_count = key.models.len(),
                        error = %err,
                        "外部池运行态后台刷新失败；本地主路径保持本地调度语义"
                    );
                    return;
                }
            };
            let cacheable = snapshots
                .into_iter()
                .map(|snapshot| snapshot.map_err(|err| err.to_string()))
                .collect::<Vec<_>>();
            *manager.selection_runtime_snapshot.lock() = Some(CachedSelectionRuntimeSnapshot {
                key,
                snapshots: cacheable,
                expires_at: Instant::now() + EXTERNAL_POOL_SELECTION_RUNTIME_SNAPSHOT_TTL,
            });
        });
    }

    fn cached_selection_runtime_snapshots(
        &self,
        key: &SelectionRuntimeSnapshotKey,
    ) -> Option<Vec<Result<PoolRuntimeSnapshot, String>>> {
        let now = Instant::now();
        self.selection_runtime_snapshot
            .lock()
            .as_ref()
            .filter(|cached| &cached.key == key && cached.expires_at > now)
            .map(|cached| cached.snapshots.clone())
    }

    #[cfg(test)]
    #[allow(dead_code)]
    pub(crate) async fn pool_soft_failure_snapshot(
        &self,
        pool_id: u64,
    ) -> anyhow::Result<(u32, Option<ExternalPoolQualityState>)> {
        let snapshot = self.load_pool_runtime_snapshot(pool_id, &[]).await?;
        Ok((snapshot.transient_failure_streak, snapshot.quality))
    }

    #[cfg(test)]
    pub(crate) async fn pool_runtime_snapshot(
        &self,
        pool_id: u64,
    ) -> anyhow::Result<(u32, u32, u64, Option<String>)> {
        let snapshot = self.load_pool_runtime_snapshot(pool_id, &[]).await?;
        Ok((
            snapshot.in_flight,
            snapshot.global_in_flight,
            snapshot.pool_cooldown_remaining_secs,
            snapshot.pool_cooldown_reason,
        ))
    }

    async fn auto_disable_pool_if_configured(
        &self,
        pool: &ExternalPool,
        config: &ExternalPoolsConfig,
        reason: &str,
        last_error: &str,
    ) {
        if !pool_auto_disable_policy_enabled(pool.auto_disable_policy, config) {
            return;
        }
        if !auto_disable_reason_enabled(config, reason) {
            return;
        }
        let threshold = config.external_pool_auto_disable_failure_threshold.max(1) as u64;
        let claim = timeout(
            EXTERNAL_POOL_AUTO_DISABLE_REDIS_TIMEOUT,
            self.redis.claim_external_pool_auto_disable_transition(
                pool.id,
                pool.revision,
                reason,
                threshold,
                config.external_pool_auto_disable_window_secs.max(1) as usize,
                EXTERNAL_POOL_AUTO_DISABLE_TRANSITION_CLAIM_TTL_SECS,
            ),
        )
        .await;
        let (count, claimed) = match claim {
            Ok(Ok(claim)) => claim,
            Ok(Err(err)) => {
                tracing::warn!(
                    pool_id = pool.id,
                    pool_revision = pool.revision,
                    reason,
                    error = %err,
                    "外部池自动禁用 Redis 计数/claim 失败，跳过 PostgreSQL 变更"
                );
                return;
            }
            Err(_) => {
                tracing::warn!(
                    pool_id = pool.id,
                    pool_revision = pool.revision,
                    reason,
                    timeout_ms = EXTERNAL_POOL_AUTO_DISABLE_REDIS_TIMEOUT.as_millis(),
                    "外部池自动禁用 Redis 计数/claim 超时，跳过 PostgreSQL 变更"
                );
                return;
            }
        };
        if count < threshold || !claimed {
            return;
        }

        let changed = timeout(
            EXTERNAL_POOL_AUTO_DISABLE_POSTGRES_TIMEOUT,
            self.postgres.auto_disable_external_pool_if_unchanged(
                pool.id,
                pool.revision,
                reason,
                last_error,
                config.external_pool_auto_disable_duration_secs,
            ),
        )
        .await;
        match changed {
            Ok(Ok(true)) => {
                let (kind, reason_label) = external_pool_disable_event(reason);
                record_account_event(
                    self.postgres.clone(),
                    "system-external-pool",
                    AccountEvent {
                        kind,
                        source: AccountSource::External,
                        account_id: pool.id,
                        account_label: pool.name.clone(),
                        reason: reason.to_string(),
                        reason_label: reason_label.to_string(),
                        detail: json!({
                            "baseUrl": pool.base_url,
                            "lastError": last_error.chars().take(500).collect::<String>(),
                            "failureCount": count,
                            "threshold": threshold,
                            "disabledForSecs": config.external_pool_auto_disable_duration_secs,
                        }),
                    },
                );
                if let Err(err) = self
                    .publish_external_pool_data_changed("auto_disable", Some(pool.id))
                    .await
                {
                    tracing::warn!(
                        pool_id = pool.id,
                        pool_revision = pool.revision,
                        error = %err,
                        "自动禁用外部池已提交，但跨实例失效通知发布失败"
                    );
                }
            }
            Ok(Ok(false)) => {
                tracing::debug!(
                    pool_id = pool.id,
                    pool_revision = pool.revision,
                    reason,
                    "外部池自动禁用条件更新未生效，pool revision 已变化或状态已转换"
                );
            }
            Ok(Err(err)) => {
                tracing::warn!(
                    pool_id = pool.id,
                    pool_revision = pool.revision,
                    error = %err,
                    "自动禁用外部池 PostgreSQL 条件更新失败"
                );
            }
            Err(_) => {
                tracing::warn!(
                    pool_id = pool.id,
                    pool_revision = pool.revision,
                    timeout_ms = EXTERNAL_POOL_AUTO_DISABLE_POSTGRES_TIMEOUT.as_millis(),
                    "自动禁用外部池 PostgreSQL 条件更新超时"
                );
            }
        }
    }

    fn reset_pool_auto_disable_failure_counts(&self, pool_id: u64) {
        let now = Instant::now();
        let mut recent = self.success_reset_recent.lock();
        recent.retain(|_, reset_at| {
            now.saturating_duration_since(*reset_at) < EXTERNAL_POOL_SUCCESS_RESET_COALESCE_WINDOW
        });
        if recent.contains_key(&pool_id) {
            return;
        }
        if recent.len() >= EXTERNAL_POOL_SUCCESS_RESET_MAX_TRACKED_POOLS {
            tracing::warn!(
                pool_id,
                tracked_pools = recent.len(),
                "外部池 success reset 合并索引已达硬上限，跳过本次清理"
            );
            return;
        }
        let Ok(task_permit) = self.success_reset_semaphore.clone().try_acquire_owned() else {
            tracing::warn!(
                pool_id,
                max_tasks = EXTERNAL_POOL_SUCCESS_RESET_MAX_TASKS,
                "外部池 success reset 后台任务已达硬上限，跳过本次清理"
            );
            return;
        };
        recent.insert(pool_id, now);
        drop(recent);

        let redis = self.redis.clone();
        let keys = EXTERNAL_POOL_AUTO_DISABLE_REASONS
            .iter()
            .map(|reason| format!("external_pool:{}:auto_disable_failures:{}", pool_id, reason))
            .collect::<Vec<_>>();
        #[cfg(test)]
        let tasks_in_flight = self.success_reset_tasks_in_flight.clone();
        #[cfg(test)]
        {
            self.success_reset_tasks_started
                .fetch_add(1, Ordering::Relaxed);
            tasks_in_flight.fetch_add(1, Ordering::Relaxed);
        }
        tokio::spawn(async move {
            let result = timeout(
                EXTERNAL_POOL_SUCCESS_RESET_REDIS_TIMEOUT,
                redis.del_many(&keys),
            )
            .await;
            match result {
                Ok(Ok(_)) => {}
                Ok(Err(err)) => tracing::warn!(
                    pool_id,
                    error = %err,
                    "单命令清理外部池 5 个自动禁用失败计数失败"
                ),
                Err(_) => tracing::warn!(
                    pool_id,
                    timeout_ms = EXTERNAL_POOL_SUCCESS_RESET_REDIS_TIMEOUT.as_millis(),
                    "单命令清理外部池 5 个自动禁用失败计数超时"
                ),
            }
            #[cfg(test)]
            tasks_in_flight.fetch_sub(1, Ordering::Relaxed);
            drop(task_permit);
        });
    }

    /// 记录一次外部池被动质量样本。
    ///
    /// 与 `reset_pool_auto_disable_failure_counts` 不同，这里**不做合并**：
    /// 每个请求都是一个独立数据点，合并会直接破坏 EWMA 的统计意义。
    /// 写入是 fire-and-forget 的后台任务，失败只记日志，绝不影响主请求。
    fn record_pool_quality_sample(
        &self,
        config: &ExternalPoolsConfig,
        pool_id: u64,
        success: bool,
        ttft_ms: Option<u64>,
        latency_ms: Option<u64>,
    ) {
        if !config.external_pool_quality_aware_scheduling_enabled {
            return;
        }
        let Ok(task_permit) = self.quality_sample_semaphore.clone().try_acquire_owned() else {
            tracing::debug!(
                pool_id,
                max_tasks = EXTERNAL_POOL_QUALITY_SAMPLE_MAX_TASKS,
                "外部池质量采样后台任务已达上限，丢弃本次样本"
            );
            return;
        };
        let redis = self.redis.clone();
        let alpha = config.external_pool_quality_ewma_alpha;
        let ttl = Duration::from_secs(config.external_pool_quality_sample_ttl_secs.max(1));
        let degrade_window = Duration::from_secs(config.external_pool_degrade_window_secs.max(1));
        tokio::spawn(async move {
            let _task_permit = task_permit;
            let result = timeout(
                EXTERNAL_POOL_QUALITY_SAMPLE_REDIS_TIMEOUT,
                redis.record_external_pool_quality_sample_with_window(
                    pool_id,
                    success,
                    ttft_ms,
                    latency_ms,
                    crate::storage::redis_cache::ExternalPoolQualitySampleTuning {
                        alpha,
                        ttl,
                        degrade_window,
                    },
                ),
            )
            .await;
            match result {
                Ok(Ok(_quality)) => {}
                Ok(Err(err)) => {
                    tracing::debug!(
                        pool_id,
                        error = %err,
                        "记录外部池质量样本失败"
                    );
                }
                Err(_) => {
                    tracing::debug!(pool_id, "记录外部池质量样本超时");
                }
            }
        });
    }

    /// 在当前请求已经通过路径和模型准入的整个候选池内计算相对劣化。
    ///
    /// 质量采样是被动的，不能在单个样本写入时拿一个绝对红线决定账号
    /// 是否降级。这里使用同一请求候选集合的中位数作为基线：全体一起慢/报错
    /// 时没有相对落差，不会把整个外部池一起打入 probation。
    fn schedule_relative_quality_probation(
        &self,
        candidates: &[ExternalPoolCandidate],
        config: &ExternalPoolsConfig,
    ) {
        if !config.external_pool_quality_aware_scheduling_enabled || candidates.len() < 2 {
            return;
        }
        let qualified_count = candidates
            .iter()
            .filter(|candidate| {
                candidate.quality.as_ref().is_some_and(|quality| {
                    quality.has_enough_samples(config.external_pool_quality_min_samples)
                })
            })
            .count();
        if qualified_count < 2 {
            return;
        }
        let baseline = ExternalPoolQualityBaseline::from_candidates(
            candidates,
            config.external_pool_quality_min_samples,
        );
        let now_ms = external_pool_now_ms();
        for candidate in candidates.iter().cloned() {
            let Some(decision) =
                evaluate_external_pool_degrade_relative(&candidate, &baseline, config, now_ms)
            else {
                continue;
            };
            let ExternalPoolDegradeDecision::Probation {
                until_ms,
                level,
                ttl_secs,
                reset_level,
            } = decision
            else {
                continue;
            };
            let Ok(task_permit) = self.quality_sample_semaphore.clone().try_acquire_owned() else {
                tracing::debug!(
                    pool_id = candidate.pool.id,
                    max_tasks = EXTERNAL_POOL_QUALITY_SAMPLE_MAX_TASKS,
                    "外部池质量 probation 写入任务已达上限，跳过本次标记"
                );
                continue;
            };
            let redis = self.redis.clone();
            let pool_id = candidate.pool.id;
            tokio::spawn(async move {
                let _task_permit = task_permit;
                let marked = timeout(
                    EXTERNAL_POOL_QUALITY_SAMPLE_REDIS_TIMEOUT,
                    redis.mark_external_pool_probation_with_reset(
                        pool_id,
                        until_ms,
                        level,
                        Duration::from_secs(ttl_secs.max(1)),
                        reset_level,
                    ),
                )
                .await;
                match marked {
                    Ok(Ok(())) => {}
                    Ok(Err(err)) => tracing::debug!(
                        pool_id,
                        error = %err,
                        "写入外部池相对质量 probation 失败"
                    ),
                    Err(_) => tracing::debug!(pool_id, "写入外部池相对质量 probation 超时"),
                }
            });
        }
    }

    fn record_external_success(
        &self,
        config: &ExternalPoolsConfig,
        route: &ExternalRouteRequest,
        pool: &ExternalPool,
        attempts: Vec<ExternalPoolAttempt>,
        billing: Option<ExternalPoolBilling>,
        delivery: ExternalDeliverySummary,
    ) {
        let empty_delivery = delivery.empty;
        let downstream_stop_reason = delivery.stop_reason;
        if let Some(reason) = delivery.review_reason.or_else(|| {
            downstream_stop_reason
                .as_deref()
                .and_then(crate::anthropic::session_protection::review_stop_reason)
        }) {
            record_external_review_reason(
                &route.inference_attempt_budget,
                pool.id,
                &pool.name,
                reason,
            );
        } else if empty_delivery {
            route.inference_attempt_budget.record_empty_response(
                crate::anthropic::pool_screening::PoolSide::External,
                None,
                "empty_delivery",
                Some((pool.id, &pool.name)),
            );
        }
        self.reset_pool_auto_disable_failure_counts(pool.id);
        // 成功回灌：此前外部池只有失败信号靠 TTL 过期，成功请求对调度零反馈，
        // 导致质量曲线只降不升。这里补上延迟 EWMA 与失败率衰减。
        let ttft_ms = match route.first_token_latency_ms.load(Ordering::Acquire) {
            0 => None,
            value => Some(value),
        };
        let latency_ms = route.started_at.elapsed().as_millis().min(u64::MAX as u128) as u64;
        self.record_pool_quality_sample(config, pool.id, true, ttft_ms, Some(latency_ms));
        self.record_external(
            route,
            Some(pool),
            attempts,
            if empty_delivery {
                UsageRecordStatus::Error
            } else {
                UsageRecordStatus::Success
            },
            empty_delivery.then(|| "empty_response".to_string()),
            empty_delivery.then(|| {
                "response completed without delivered text, thinking, or valid tool content"
                    .to_string()
            }),
            None,
            UsageErrorDiagnostics::default(),
            billing,
            downstream_stop_reason,
            None,
        );
    }

    fn record_external_client_dropped(
        &self,
        route: &ExternalRouteRequest,
        pool: Option<&ExternalPool>,
        attempts: Vec<ExternalPoolAttempt>,
    ) {
        self.record_external(
            route,
            pool,
            attempts,
            UsageRecordStatus::ClientDropped,
            Some("client_dropped".to_string()),
            Some(EXTERNAL_EARLY_COMMIT_CLIENT_GONE_MESSAGE.to_string()),
            Some(format!(
                "client_dropped: {}",
                EXTERNAL_EARLY_COMMIT_CLIENT_GONE_MESSAGE
            )),
            UsageErrorDiagnostics {
                status_code: None,
                source: Some("downstream_client".to_string()),
                error_id: Some(route.error_id.clone()),
                metadata: None,
                public_error: None,
                raw_upstream_error: None,
            },
            None,
            None,
            None,
        );
    }

    fn record_external_failure(
        &self,
        route: &ExternalRouteRequest,
        pool: Option<&ExternalPool>,
        attempts: Vec<ExternalPoolAttempt>,
        error_type: &str,
        error_message: &str,
        mut diagnostics: UsageErrorDiagnostics,
    ) {
        let error_detail = format!("{}: {}", error_type, error_message);
        if diagnostics.public_error.is_none() {
            let status = diagnostics
                .status_code
                .and_then(|status| StatusCode::from_u16(status).ok())
                .unwrap_or(StatusCode::BAD_GATEWAY);
            diagnostics.public_error = Some(external_public_error_from_parts(
                status,
                error_type,
                false,
                error_message,
                &route.error_id,
            ));
        }
        self.record_external(
            route,
            pool,
            attempts,
            UsageRecordStatus::Error,
            Some(error_type.to_string()),
            Some(error_message.to_string()),
            Some(error_detail),
            diagnostics,
            None,
            None,
            None,
        );
    }

    fn wrap_external_stream_usage_record(
        &self,
        response: Response,
        ctx: ExternalStreamUsageRecordContext,
    ) -> Response {
        let ExternalStreamUsageRecordContext {
            config,
            route,
            pool,
            attempts,
            outbound_model,
            outbound_body,
            usage_capture,
            usage_projection,
        } = ctx;
        let capture_request_id = route.request_id.clone();
        let (parts, body) = response.into_parts();
        let response_status = parts.status;
        let response_content_type = parts
            .headers
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .map(str::to_string);
        let can_emit_sse_transport_error = response_status.is_success()
            && response_content_type
                .as_deref()
                .is_some_and(|content_type| {
                    content_type
                        .split(';')
                        .next()
                        .is_some_and(|value| value.trim().eq_ignore_ascii_case("text/event-stream"))
                });
        let data_stream = body.into_data_stream();
        let guard = ExternalStreamUsageGuard {
            manager: self.clone(),
            config,
            route,
            pool,
            attempts,
            outbound_model,
            outbound_body,
            usage_capture,
            usage_projection,
            response_status,
            response_content_type,
            chunks_before_first_output: 0,
            events_before_first_output: 0,
            downstream_chunks_forwarded: 0,
            downstream_bytes_forwarded: 0,
            estimated_output_tokens: 0,
            terminal_event_forwarded: false,
            completed: false,
        };
        let stream = futures::stream::unfold(
            (data_stream, Some(guard)),
            move |(mut data_stream, mut guard)| async move {
                guard.as_ref()?;
                match data_stream.next().await {
                    Some(Ok(chunk)) => {
                        if let Some(guard_ref) = guard.as_mut() {
                            guard_ref.publish_terminal_refusal_usage();
                            guard_ref.persist_content_policy_incident().await;
                            guard_ref.record_downstream_chunk(&chunk);
                            if !chunk.is_empty() {
                                guard_ref
                                    .route
                                    .inference_attempt_budget
                                    .mark_downstream_committed();
                            }
                            guard_ref.mark_first_token_if_output(&chunk);
                        }
                        Some((Ok(chunk), (data_stream, guard)))
                    }
                    Some(Err(err)) => {
                        let read_error_detail = external_stream_read_error_detail(&err);
                        let local_transport_error =
                            can_emit_sse_transport_error && read_error_detail.is_some();
                        let message = read_error_detail
                            .unwrap_or_else(|| format!("external stream response failed: {err}"));
                        let mut terminal = None;
                        if let Some(mut guard) = guard.take() {
                            guard.persist_content_policy_incident().await;
                            let terminal_already_forwarded = guard.terminal_event_forwarded
                                || guard.usage_capture.as_ref().is_some_and(|capture| {
                                    capture.lock().stream_error_message.is_some()
                                });
                            tracing::warn!(
                                request_id = %guard.route.request_id,
                                error_id = %guard.route.error_id,
                                pool_id = guard.pool.id,
                                pool_name = %guard.pool.name,
                                error_class = "external_stream_response_error",
                                "external stream response failed"
                            );
                            // Record the original transport failure and partial delivery before
                            // projecting a clean SSE terminator for receiving gateways.
                            guard.record_stream_error(&message, local_transport_error);
                            if local_transport_error && terminal_already_forwarded {
                                return None;
                            }
                            if local_transport_error {
                                terminal =
                                    Some(external_stream_read_error_sse(&guard.route.request_id));
                            }
                        }
                        let terminal = match terminal {
                            Some(event) => Ok(event),
                            None => Err(std::io::Error::other(err)),
                        };
                        Some((terminal, (data_stream, None)))
                    }
                    None => {
                        if let Some(mut guard) = guard.take() {
                            guard.persist_content_policy_incident().await;
                            guard.record_success();
                        }
                        None
                    }
                }
            },
        );
        if crate::diagnostics::capture::is_active() {
            let stream = crate::diagnostics::capture::tap_client_stream(
                capture_request_id,
                "external",
                stream,
            );
            return Response::from_parts(parts, Body::from_stream(stream));
        }
        Response::from_parts(parts, Body::from_stream(stream))
    }

    fn record_external(
        &self,
        route: &ExternalRouteRequest,
        pool: Option<&ExternalPool>,
        attempts: Vec<ExternalPoolAttempt>,
        status: UsageRecordStatus,
        error_type: Option<String>,
        error_message: Option<String>,
        error_detail: Option<String>,
        error_diagnostics: UsageErrorDiagnostics,
        billing: Option<ExternalPoolBilling>,
        downstream_stop_reason: Option<String>,
        upstream_response_model: Option<String>,
    ) {
        if status != UsageRecordStatus::ClientDropped
            && let Some(policy) = route.inference_attempt_budget.pool_screening()
            && policy
                .suppress_intermediate_usage(crate::anthropic::pool_screening::PoolSide::External)
        {
            policy.record_source_evidence(crate::anthropic::pool_screening::PoolSide::External,json!({
                "status":status,"poolId":pool.map(|p|p.id),"attempts":attempts,"billing":billing,
                "errorType":error_type,"errorDetail":error_detail,
            }));
            return;
        }
        // A technical external failure may be followed by local rescue and a
        // later risk handoff back to External. Keep that earlier real failure
        // as bounded evidence even before a risk decision exists.
        if status != UsageRecordStatus::Success
            && let Some(policy) = route.inference_attempt_budget.pool_screening()
            && policy.target().is_none()
        {
            policy.record_source_evidence(
                crate::anthropic::pool_screening::PoolSide::External,
                json!({
                    "phase":"technical_before_risk", "status":status, "poolId":pool.map(|p|p.id),
                    "attempts":attempts, "billing":billing, "errorType":error_type,
                    "errorDetail":error_detail,
                }),
            );
        }
        // 失败或断开的流没有计费明细，上游模型由调用方从采集状态直接给出。
        let upstream_response_model = upstream_response_model.or_else(|| {
            billing
                .as_ref()
                .and_then(|billing| billing.upstream_response_model.clone())
        });
        let request_input_tokens = if route.request_input_tokens > 0 {
            route.request_input_tokens
        } else {
            billing
                .as_ref()
                .and_then(|billing| billing.request_input_tokens)
                .filter(|tokens| *tokens > 0)
                .unwrap_or_else(|| estimated_external_request_input_tokens(route, None))
        };
        let usage = billing.as_ref().map(|billing| billing.reported_usage);
        let mut raw_usage = billing.as_ref().map(|billing| billing.raw_usage);
        let final_content_refusal = downstream_stop_reason.as_deref() == Some("refusal");
        // A recorded upstream marker is only a candidate. A stream that later
        // fails with a transport/protocol error is a technical failure, so it
        // must not turn that earlier candidate into a billable refusal. The
        // structured content-filter refusal remains eligible because the
        // upstream error adapter validated its exact error envelope.
        let final_http_refusal = status == UsageRecordStatus::Error
            && error_type.as_deref() == Some(ExternalAuthoritativeRefusal::ROUTE_ERROR)
            && error_diagnostics
                .status_code
                .is_some_and(|status| matches!(status, 200 | 400 | 403))
            && error_diagnostics.metadata.as_ref().is_some_and(|metadata| {
                metadata
                    .pointer("/upstreamRequestRefusal/type")
                    .and_then(serde_json::Value::as_str)
                    == Some("content_filtered")
                    && metadata.get("streamTransportError") != Some(&serde_json::Value::Bool(true))
                    && metadata.get("terminalAlreadyForwarded")
                        != Some(&serde_json::Value::Bool(true))
            });
        let current_refusal_usage = route
            .inference_attempt_budget
            .handling_fee()
            .filter(|fee| {
                fee.terminal_public_refusal().is_some()
                    && (fee.finalized_charge().is_some()
                        || (status == UsageRecordStatus::Success && final_content_refusal)
                        || final_http_refusal)
            })
            .and_then(|fee| {
                raw_usage
                    .map(|raw| {
                        let mut raw = external_usage_cache_snapshot(raw);
                        // A start-only upstream snapshot has no final output
                        // count. Keep the delivered estimate in that case.
                        raw.output_tokens = raw
                            .output_tokens
                            .max(usage.map(|usage| usage.output_tokens).unwrap_or_default());
                        raw
                    })
                    .or_else(|| fee.observed_upstream_usage())
            });
        let input_tokens = request_input_tokens;
        let standard_usage = current_refusal_usage
            .map(external_usage_snapshot)
            .unwrap_or_else(|| {
                external_standard_usage_for_status(
                    if billing.is_some() {
                        UsageRecordStatus::Success
                    } else {
                        status
                    },
                    request_input_tokens,
                    usage,
                )
            });
        let compat_input_tokens = standard_usage.input_tokens;
        let billable_input_tokens = standard_usage.billable_input_tokens;
        let mut output_tokens = standard_usage.output_tokens;
        let cache_read_input_tokens = standard_usage.cache_read_input_tokens;
        let cache_creation_input_tokens = standard_usage.cache_creation_input_tokens;
        let cache_creation_5m_input_tokens = standard_usage.cache_creation_5m_input_tokens;
        let cache_creation_1h_input_tokens = standard_usage.cache_creation_1h_input_tokens;
        let mut pricing_available = billing
            .as_ref()
            .is_some_and(|billing| billing.pricing_available);
        let mut estimated_cost_usd = billing
            .as_ref()
            .filter(|billing| billing.pricing_available)
            .map(|billing| billing.billable_cost_usd)
            .unwrap_or(0.0);
        let mut original_cost_usd = billing
            .as_ref()
            .map(|billing| billing.raw_cost_usd)
            .unwrap_or(0.0);
        let mut pricing_model = billing
            .as_ref()
            .and_then(|billing| billing.pricing_model.clone());
        let mut usage_source = external_record_usage_source(billing.as_ref(), usage.is_some());
        if let Some(refusal_usage) = current_refusal_usage {
            let model = billing
                .as_ref()
                .and_then(|billing| billing.pricing_model.clone())
                .or_else(|| route.upstream_model.clone())
                .unwrap_or_else(|| route.requested_model());
            let estimate = route.pricing_catalog.estimate(&model, refusal_usage);
            estimated_cost_usd = estimate.cost_usd;
            pricing_available = estimate.available;
            pricing_model = Some(estimate.model);
            if billing.is_none() {
                raw_usage = Some(external_usage_snapshot(refusal_usage));
                original_cost_usd = estimated_cost_usd;
                usage_source = UsageSource::UpstreamMetadata;
            }
        }
        let duration_ms = route.started_at.elapsed().as_millis() as u64;
        let external_outbound_model = attempts
            .iter()
            .rev()
            .find_map(|attempt| attempt.outbound_model.clone());
        let latency_trace = external_usage_latency_trace(route);
        let mut error_metadata = error_diagnostics.metadata;
        let mut handling_fee_cost_applied = false;
        if let Some(fee) = route.inference_attempt_budget.handling_fee() {
            if fee.matched()
                && (status == UsageRecordStatus::Success
                    || final_http_refusal
                    || fee.observed_upstream_usage().is_none())
            {
                fee.set_observed_upstream_usage(external_usage_cache_snapshot(standard_usage));
            }
            if fee.chargeable()
                && ((status == UsageRecordStatus::Success && final_content_refusal)
                    || final_http_refusal)
                && (crate::anthropic::handling_fee::chargeable_http_status(
                    error_diagnostics.status_code,
                ) || final_http_refusal)
                && let Ok(Some(charge)) = fee.charge(
                    &route.pricing_catalog,
                    &route.requested_model(),
                    output_tokens,
                )
            {
                output_tokens = charge.billable_output_tokens;
                if let Some(price) = charge.output_cost_per_token {
                    estimated_cost_usd += f64::from(charge.added_output_tokens) * price;
                    pricing_available = true;
                    pricing_model = Some(charge.pricing_model.clone());
                    handling_fee_cost_applied = true;
                }
                error_metadata.get_or_insert_with(|| json!({}))["upstreamTokenSurcharge"] =
                    charge.audit_json();
            }
            if let Some(charge) = fee.finalized_charge() {
                // The public response adapter may have finalized before this
                // recorder runs. Consume its exact output decision and include
                // the additive cost once even when this code did not finalize it.
                output_tokens = charge.billable_output_tokens;
                if !handling_fee_cost_applied && let Some(price) = charge.output_cost_per_token {
                    estimated_cost_usd += f64::from(charge.added_output_tokens) * price;
                    pricing_available = true;
                    pricing_model = Some(charge.pricing_model.clone());
                }
                error_metadata.get_or_insert_with(|| json!({}))["upstreamTokenSurcharge"] =
                    charge.audit_json();
            }
        }
        let defer_intermediate = status != UsageRecordStatus::Success
            && status != UsageRecordStatus::ClientDropped
            && route
                .inference_attempt_budget
                .pool_screening()
                .is_some_and(|policy| {
                    policy.target().is_none() && !policy.public_committed.load(Ordering::Acquire)
                })
            && !route
                .inference_attempt_budget
                .snapshot()
                .downstream_committed;
        let mut record = UsageRecord {
            id: route.request_id.clone(),
            created_at: Utc::now().to_rfc3339(),
            endpoint: route.endpoint.to_string(),
            stream: route.is_stream(),
            model: route.requested_model(),
            requested_max_tokens: route.requested_max_tokens(),
            downstream_stop_reason,
            upstream_model: route.upstream_model.clone(),
            external_outbound_model,
            upstream_response_model,
            model_resolution_source: route.model_resolution_source.clone(),
            model_resolution_note: route.model_resolution_note.clone(),
            conversation_id: route.stable_conversation_id(),
            request_api_key_id: route.request_api_key_id.clone(),
            credential_id: None,
            credential_label: None,
            status,
            usage_source,
            raw_usage,
            total_input_tokens: input_tokens,
            compat_input_tokens,
            billable_input_tokens,
            output_tokens,
            cache_read_input_tokens,
            cache_creation_input_tokens,
            cache_creation_5m_input_tokens,
            cache_creation_1h_input_tokens,
            estimated_cost_usd,
            // External-pool raw cost is either priced from the upstream usage
            // or, when upstream omitted usage, from the explicit local
            // estimate captured in the billing object. Do not replace an
            // unavailable raw price with the shaped/billable estimate: that
            // would make the generic "original cost" field silently change
            // meaning.
            original_cost_usd,
            kiro_metering_usage: 0.0,
            pricing_available,
            pricing_model,
            duration_ms,
            first_token_latency_ms: {
                let value = route.first_token_latency_ms.load(Ordering::Acquire);
                (value > 0).then_some(value)
            },
            response_latency_ms: Some(duration_ms),
            latency_trace: Some(latency_trace),
            simulated: usage_source.is_simulated(),
            sticky_bound: false,
            fallback_from_sticky: false,
            credential_attempts: route.local_attempts.clone(),
            route_kind: Some(UsageRouteKind::ExternalPool),
            route_subtype: Some(route.route_subtype),
            fallback_reason: route.fallback_reason.clone(),
            direct_policy_reason: route.direct_policy_reason.clone(),
            local_attempted: Some(route.local_attempted),
            local_preflight: route.local_preflight.clone(),
            external_pool_id: pool.map(|pool| pool.id),
            external_pool_name: pool.map(|pool| pool.name.clone()),
            external_attempts: route
                .inference_attempt_budget
                .merge_deferred_external_attempts(attempts),
            usage_projection_applied: billing
                .as_ref()
                .map(|billing| billing.usage_projection_applied),
            external_pool_billing: billing,
            error_type,
            error_message,
            error_detail,
            error_status_code: error_diagnostics.status_code,
            error_source: error_diagnostics.source,
            error_id: error_diagnostics.error_id,
            error_metadata: route
                .inference_attempt_budget
                .merge_screening_metadata(error_metadata),
            raw_upstream_error: error_diagnostics.raw_upstream_error,
            public_error_status_code: error_diagnostics
                .public_error
                .as_ref()
                .map(|error| error.status_code),
            public_error_type: error_diagnostics
                .public_error
                .as_ref()
                .map(|error| error.error_type.clone()),
            public_error_message: error_diagnostics.public_error.map(|error| error.message),
            payload_breakdown: route
                .payload_breakdown
                .as_ref()
                .and_then(|breakdown| serde_json::to_value(breakdown).ok()),
            payload_guard_report: route
                .payload_guard_report
                .as_ref()
                .and_then(|report| serde_json::to_value(report).ok()),
        };
        if defer_intermediate {
            route
                .inference_attempt_budget
                .defer_usage(route.recorder.clone(), record);
        } else if route.inference_attempt_budget.claim_final_usage() {
            if let Some(fee) = route.inference_attempt_budget.handling_fee() {
                route
                    .inference_attempt_budget
                    .settle_screening_charge(&mut record, &route.pricing_catalog);
                fee.finalize_without_charge(
                    if route.inference_attempt_budget.policy_interrupted()
                        && status != UsageRecordStatus::Success
                    {
                        "policy_abort_unconfirmed_terminal"
                    } else if status == UsageRecordStatus::Success {
                        "success_without_billable_refusal"
                    } else {
                        "technical_or_non_billable_terminal"
                    },
                );
                if let Some(assessment) = fee.assessment() {
                    record.error_metadata.get_or_insert_with(|| json!({}))["handlingFeeAssessment"] =
                        assessment;
                }
            }
            route.recorder.record(record);
        }
    }
}

fn external_standard_usage_for_status(
    status: UsageRecordStatus,
    request_input_tokens: i32,
    usage: Option<ExternalPoolUsageSnapshot>,
) -> ExternalPoolUsageSnapshot {
    if status == UsageRecordStatus::Success {
        return usage.unwrap_or(ExternalPoolUsageSnapshot {
            total_input_tokens: request_input_tokens.max(0),
            input_tokens: request_input_tokens.max(0),
            billable_input_tokens: request_input_tokens.max(0),
            output_tokens: 0,
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: 0,
            cache_creation_5m_input_tokens: 0,
            cache_creation_1h_input_tokens: 0,
        });
    }

    ExternalPoolUsageSnapshot {
        total_input_tokens: request_input_tokens.max(0),
        input_tokens: 0,
        billable_input_tokens: 0,
        output_tokens: 0,
        cache_creation_input_tokens: 0,
        cache_read_input_tokens: 0,
        cache_creation_5m_input_tokens: 0,
        cache_creation_1h_input_tokens: 0,
    }
}

fn external_usage_cache_snapshot(
    usage: ExternalPoolUsageSnapshot,
) -> crate::anthropic::cache::CacheUsage {
    crate::anthropic::cache::CacheUsage {
        total_input_tokens: usage.total_input_tokens,
        input_tokens: usage.input_tokens,
        output_tokens: usage.output_tokens,
        cache_creation_input_tokens: usage.cache_creation_input_tokens,
        cache_read_input_tokens: usage.cache_read_input_tokens,
        cache_creation_5m_input_tokens: usage.cache_creation_5m_input_tokens,
        cache_creation_1h_input_tokens: usage.cache_creation_1h_input_tokens,
    }
}

fn external_record_usage_source(
    billing: Option<&ExternalPoolBilling>,
    usage_present: bool,
) -> UsageSource {
    if billing.is_some_and(|billing| billing.usage_estimated) {
        UsageSource::RequestEstimate
    } else if billing.is_some_and(|billing| billing.usage_projection_applied) {
        UsageSource::LocalPromptCache
    } else if usage_present {
        UsageSource::UpstreamMetadata
    } else {
        UsageSource::RequestEstimate
    }
}

fn external_usage_latency_trace(route: &ExternalRouteRequest) -> UsageLatencyTrace {
    let mut latency_trace = route.latency_trace.snapshot().unwrap_or_default();
    latency_trace.inference_attempts = Some(route.inference_attempt_budget.snapshot());
    latency_trace.auxiliary_attempts = Some(route.inference_attempt_budget.auxiliary_snapshot());
    latency_trace.credential_dispatch_elapsed_ms = route
        .inference_attempt_budget
        .credential_dispatch_elapsed_ms();
    latency_trace.upstream_header_wait_ms =
        route.inference_attempt_budget.upstream_header_wait_ms();
    latency_trace
}

struct ExternalStreamUsageGuard {
    manager: ExternalPoolManager,
    config: ExternalPoolsConfig,
    route: ExternalRouteRequest,
    pool: ExternalPool,
    attempts: Vec<ExternalPoolAttempt>,
    outbound_model: Option<String>,
    outbound_body: Bytes,
    usage_capture: Option<Arc<SyncMutex<ExternalUsageCapture>>>,
    usage_projection: Option<ExternalUsageProjectionContext>,
    response_status: StatusCode,
    response_content_type: Option<String>,
    chunks_before_first_output: u32,
    events_before_first_output: u32,
    downstream_chunks_forwarded: u64,
    downstream_bytes_forwarded: u64,
    estimated_output_tokens: i32,
    /// 已经把终止事件（`message_stop`、带 `stop_reason` 的 `message_delta`、`[DONE]`）
    /// 转发给下游。此后下游关连接是"读完即走"，不是中途断开。
    terminal_event_forwarded: bool,
    completed: bool,
}

fn record_external_stream_end(
    route: &ExternalRouteRequest,
    pool: &ExternalPool,
    attempts: &[ExternalPoolAttempt],
    reason: &str,
    detail: Option<&str>,
    chunks_forwarded: u64,
    bytes_forwarded: u64,
) {
    if !crate::diagnostics::capture::is_active() {
        return;
    }
    let downstream_committed = route
        .inference_attempt_budget
        .snapshot()
        .downstream_committed;
    crate::diagnostics::capture::record("upstream_stream_end", Some(&route.request_id), || {
        json!({
            "poolId": pool.id,
            "reason": reason,
            "detail": detail,
            "attempt": attempts.len(),
            "chunksForwarded": chunks_forwarded,
            "bytesForwarded": bytes_forwarded,
            "downstreamCommitted": downstream_committed,
        })
    });
}

impl ExternalStreamUsageGuard {
    fn publish_terminal_refusal_usage(&self) {
        let Some(fee) = self
            .route
            .inference_attempt_budget
            .handling_fee()
            .filter(|fee| fee.terminal_public_refusal().is_some())
        else {
            return;
        };
        // The outer fee adapter may finish and drop this stream as soon as it
        // sees the refusal. Publish this attempt's usage before yielding that
        // frame, rather than waiting for the guard's final usage record. Reuse
        // the recorder's snapshot so pool raw-source selection, cache TTLs and
        // the start-only delivered-output fallback use the same charge base.
        let Some(billing) = self.partial_billing() else {
            return;
        };
        let mut usage = external_usage_cache_snapshot(billing.raw_usage);
        usage.output_tokens = usage
            .output_tokens
            .max(billing.reported_usage.output_tokens);
        fee.set_observed_upstream_usage(usage);
    }

    async fn persist_content_policy_incident(&self) {
        let budget = &self.route.inference_attempt_budget;
        let Some(control) = budget.pool_control().filter(|control| {
            control.from == crate::anthropic::pool_screening::PoolSide::External
                && control.cause == "authoritative_upstream"
        }) else {
            return;
        };
        let Some(protection) = budget.protection() else {
            return;
        };
        let raw = self
            .usage_capture
            .as_ref()
            .and_then(|capture| capture.lock().raw_upstream_error.clone());
        if let Err(error) = protection
            .record(
                &self.route.request_id,
                None,
                "external_upstream_refusal",
                budget.external_policy_incident(
                    self.pool.id,
                    &self.pool.name,
                    &control.risk,
                    raw.as_ref(),
                ),
                budget
                    .pool_screening()
                    .is_some_and(|p| p.upstream_hold_requested()),
            )
            .await
        {
            tracing::error!(%error,request_id=%self.route.request_id,"external stream content incident persistence failed");
        }
    }

    fn partial_billing(&self) -> Option<ExternalPoolBilling> {
        let capture = self.usage_capture.as_ref()?;
        let mut snapshot = capture.lock().clone();
        if !snapshot.delivery_tracked {
            return None;
        }
        snapshot.reported = Some(snapshot.delivery.partial_usage());
        snapshot.raw = snapshot
            .raw
            .or(Some(crate::anthropic::response_delivery::zero_usage()));
        snapshot
            .stream_error_message
            .get_or_insert_with(|| "partial_delivery".to_string());
        external_pool_billing_from_capture(&self.route, &self.pool, snapshot)
    }

    fn upstream_response_model(&self) -> Option<String> {
        self.usage_capture
            .as_ref()
            .and_then(|capture| capture.lock().upstream_response_model.clone())
    }

    fn record_downstream_chunk(&mut self, chunk: &Bytes) {
        self.downstream_chunks_forwarded = self.downstream_chunks_forwarded.saturating_add(1);
        self.downstream_bytes_forwarded = self
            .downstream_bytes_forwarded
            .saturating_add(chunk.len() as u64);
        if !self.terminal_event_forwarded && external_stream_chunk_has_terminal_event(chunk) {
            self.terminal_event_forwarded = true;
        }
        // A receiving gateway normally closes immediately after an SSE error.
        // Keep the locally classified timeout rather than recording that normal
        // close as a separate client cancellation.
        if self
            .usage_capture
            .as_ref()
            .is_some_and(|capture| capture.lock().local_timeout_kind.is_some())
        {
            self.terminal_event_forwarded = true;
        }
    }

    fn mark_first_token_if_output(&mut self, chunk: &Bytes) {
        self.estimated_output_tokens = self
            .estimated_output_tokens
            .saturating_add(estimate_external_stream_output_tokens(chunk));
        if self.route.first_token_latency_ms.load(Ordering::Relaxed) > 0 {
            return;
        }
        if !external_stream_chunk_has_first_output(chunk) {
            self.chunks_before_first_output = self.chunks_before_first_output.saturating_add(1);
            self.events_before_first_output = self
                .events_before_first_output
                .saturating_add(count_external_stream_events(chunk));
            return;
        }
        let elapsed = self.route.started_at.elapsed().as_millis().max(1) as u64;
        if self
            .route
            .first_token_latency_ms
            .compare_exchange(0, elapsed, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            let events_before = self
                .events_before_first_output
                .saturating_add(count_external_stream_events_before_first_output(chunk));
            self.route.latency_trace.mark_first_output(
                elapsed,
                self.chunks_before_first_output,
                events_before,
            );
        }
    }

    fn record_success(&mut self) {
        if self.completed {
            return;
        }
        if let Some(capture) = &self.usage_capture {
            capture.lock().delivery_tracked = true;
        }

        let (stream_error_message, authoritative_refusal) = self
            .usage_capture
            .as_ref()
            .map(|capture| {
                let capture = capture.lock();
                (
                    capture.stream_error_message.clone(),
                    capture.authoritative_refusal,
                )
            })
            .unwrap_or_default();
        if let Some(message) = stream_error_message {
            let timeout_kind = self
                .usage_capture
                .as_ref()
                .and_then(|capture| capture.lock().local_timeout_kind)
                .filter(|_| authoritative_refusal.is_none());
            let failure_status = if timeout_kind.is_some() {
                UsageRecordStatus::UpstreamTimeout
            } else {
                UsageRecordStatus::StreamError
            };
            record_external_stream_end(
                &self.route,
                &self.pool,
                &self.attempts,
                timeout_kind.map_or("upstream_status_error", UpstreamTimeoutKind::code),
                Some(&message),
                self.downstream_chunks_forwarded,
                self.downstream_bytes_forwarded,
            );
            // SSE error events arrive with an HTTP 2xx response and therefore
            // bypass the outer request error path. They are still genuine
            // upstream failures and must feed passive pool quality.
            if authoritative_refusal.is_none() {
                self.manager.record_pool_quality_sample(
                    &self.config,
                    self.pool.id,
                    false,
                    None,
                    None,
                );
            }
            external_pool_usage_debug_stream_record(ExternalUsageDebugStreamRecordContext {
                config: &self.config,
                route: &self.route,
                pool: &self.pool,
                outbound_model: self.outbound_model.as_deref(),
                status: failure_status,
                response_status: self.response_status,
                response_content_type: self.response_content_type.as_deref(),
                outbound_body: &self.outbound_body,
                capture: self.usage_capture.as_ref(),
                billing: None,
                estimated_output_tokens: self.estimated_output_tokens,
                terminal_message: Some(&message),
            });
            external_pool_wire_debug_stream_record(ExternalUsageDebugStreamRecordContext {
                config: &self.config,
                route: &self.route,
                pool: &self.pool,
                outbound_model: self.outbound_model.as_deref(),
                status: failure_status,
                response_status: self.response_status,
                response_content_type: self.response_content_type.as_deref(),
                outbound_body: &self.outbound_body,
                capture: self.usage_capture.as_ref(),
                billing: None,
                estimated_output_tokens: self.estimated_output_tokens,
                terminal_message: Some(&message),
            });
            let raw_upstream_error = self
                .usage_capture
                .as_ref()
                .and_then(|capture| capture.lock().raw_upstream_error.clone());
            let mut diagnostics = UsageErrorDiagnostics {
                status_code: Some(if timeout_kind.is_some() {
                    504
                } else {
                    StatusCode::OK.as_u16()
                }),
                source: Some("external_account_stream".to_string()),
                error_id: Some(self.route.error_id.clone()),
                metadata: Some(
                    json!({ "streamErrorEvent": true, "localTimeout": timeout_kind.map(UpstreamTimeoutKind::code) }),
                ),
                public_error: Some(match timeout_kind {
                    Some(kind) => UsagePublicError {
                        status_code: 504,
                        error_type: "overloaded_error".into(),
                        message: envelope::public_message_with_error_id(
                            kind.message(),
                            &self.route.request_id,
                        ),
                    },
                    None => external_stream_public_error("api_error", &self.route.error_id),
                }),
                raw_upstream_error: raw_upstream_error.clone(),
            };
            if let Some(refusal) = authoritative_refusal {
                diagnostics =
                    refusal.diagnostics(&self.route.error_id, self.response_status.as_u16());
                diagnostics.raw_upstream_error = raw_upstream_error;
            }
            self.manager.record_external(
                &self.route,
                Some(&self.pool),
                self.attempts.clone(),
                failure_status,
                Some(if authoritative_refusal.is_some() {
                    ExternalAuthoritativeRefusal::ROUTE_ERROR.to_string()
                } else {
                    timeout_kind
                        .map_or("stream_error", UpstreamTimeoutKind::code)
                        .to_string()
                }),
                Some(message.clone()),
                Some(format!("stream_error: {}", message)),
                diagnostics,
                self.partial_billing(),
                None,
                self.upstream_response_model(),
            );
            self.completed = true;
            return;
        }
        let delivery = self
            .usage_capture
            .as_ref()
            .map(|capture| ExternalDeliverySummary::from_capture(&capture.lock()))
            .unwrap_or_default();
        let billing = self
            .usage_capture
            .as_ref()
            .and_then(|capture| {
                external_pool_billing_from_capture_ref(&self.route, &self.pool, capture)
            })
            .or_else(|| {
                self.usage_capture.as_ref().and_then(|capture| {
                    external_pool_billing_from_stream_estimate(
                        &self.route,
                        &self.pool,
                        capture,
                        self.usage_projection.as_ref(),
                        self.estimated_output_tokens,
                    )
                })
            });
        if let Some(projection) = self.usage_projection.as_ref() {
            projection.record_success();
        }
        external_pool_usage_debug_stream_record(ExternalUsageDebugStreamRecordContext {
            config: &self.config,
            route: &self.route,
            pool: &self.pool,
            outbound_model: self.outbound_model.as_deref(),
            status: UsageRecordStatus::Success,
            response_status: self.response_status,
            response_content_type: self.response_content_type.as_deref(),
            outbound_body: &self.outbound_body,
            capture: self.usage_capture.as_ref(),
            billing: billing.as_ref(),
            estimated_output_tokens: self.estimated_output_tokens,
            terminal_message: None,
        });
        external_pool_wire_debug_stream_record(ExternalUsageDebugStreamRecordContext {
            config: &self.config,
            route: &self.route,
            pool: &self.pool,
            outbound_model: self.outbound_model.as_deref(),
            status: UsageRecordStatus::Success,
            response_status: self.response_status,
            response_content_type: self.response_content_type.as_deref(),
            outbound_body: &self.outbound_body,
            capture: self.usage_capture.as_ref(),
            billing: billing.as_ref(),
            estimated_output_tokens: self.estimated_output_tokens,
            terminal_message: None,
        });
        record_external_stream_end(
            &self.route,
            &self.pool,
            &self.attempts,
            "completed",
            None,
            self.downstream_chunks_forwarded,
            self.downstream_bytes_forwarded,
        );
        self.manager.record_external_success(
            &self.config,
            &self.route,
            &self.pool,
            self.attempts.clone(),
            billing,
            delivery,
        );
        self.completed = true;
    }

    fn record_stream_error(&mut self, transport_detail: &str, local_transport_error: bool) {
        if self.completed {
            return;
        }
        let (prior_stream_error, timeout_kind, raw_upstream_error, authoritative_refusal) = self
            .usage_capture
            .as_ref()
            .map(|capture| {
                let capture = capture.lock();
                (
                    capture.stream_error_message.clone(),
                    capture.local_timeout_kind,
                    capture.raw_upstream_error.clone(),
                    capture.authoritative_refusal,
                )
            })
            .unwrap_or_default();
        let timeout_kind = timeout_kind.filter(|_| authoritative_refusal.is_none());
        let message = prior_stream_error.as_deref().unwrap_or(transport_detail);
        let status = if timeout_kind.is_some() {
            UsageRecordStatus::UpstreamTimeout
        } else {
            UsageRecordStatus::StreamError
        };
        record_external_stream_end(
            &self.route,
            &self.pool,
            &self.attempts,
            "internal_error",
            Some(transport_detail),
            self.downstream_chunks_forwarded,
            self.downstream_bytes_forwarded,
        );
        // A body/read failure happens after response headers were returned, so
        // the outer dispatch loop cannot record it. Count it here instead.
        if authoritative_refusal.is_none() {
            self.manager
                .record_pool_quality_sample(&self.config, self.pool.id, false, None, None);
        }
        external_pool_usage_debug_stream_record(ExternalUsageDebugStreamRecordContext {
            config: &self.config,
            route: &self.route,
            pool: &self.pool,
            outbound_model: self.outbound_model.as_deref(),
            status,
            response_status: self.response_status,
            response_content_type: self.response_content_type.as_deref(),
            outbound_body: &self.outbound_body,
            capture: self.usage_capture.as_ref(),
            billing: None,
            estimated_output_tokens: self.estimated_output_tokens,
            terminal_message: Some(message),
        });
        external_pool_wire_debug_stream_record(ExternalUsageDebugStreamRecordContext {
            config: &self.config,
            route: &self.route,
            pool: &self.pool,
            outbound_model: self.outbound_model.as_deref(),
            status,
            response_status: self.response_status,
            response_content_type: self.response_content_type.as_deref(),
            outbound_body: &self.outbound_body,
            capture: self.usage_capture.as_ref(),
            billing: None,
            estimated_output_tokens: self.estimated_output_tokens,
            terminal_message: Some(message),
        });
        let mut diagnostics = UsageErrorDiagnostics {
            status_code: if timeout_kind.is_some() {
                Some(StatusCode::GATEWAY_TIMEOUT.as_u16())
            } else if prior_stream_error.is_some() {
                Some(self.response_status.as_u16())
            } else {
                local_transport_error.then_some(StatusCode::SERVICE_UNAVAILABLE.as_u16())
            },
            source: Some("external_stream".to_string()),
            error_id: Some(self.route.error_id.clone()),
            metadata: Some(json!({
                "streamTransportError": true,
                "localStreamTransportError": local_transport_error,
                "transportErrorDetail": transport_detail,
                "terminalAlreadyForwarded": self.terminal_event_forwarded || prior_stream_error.is_some(),
                "streamErrorEvent": prior_stream_error.is_some(),
                "localTimeout": timeout_kind.map(UpstreamTimeoutKind::code),
            })),
            public_error: Some(match timeout_kind {
                Some(kind) => UsagePublicError {
                    status_code: StatusCode::GATEWAY_TIMEOUT.as_u16(),
                    error_type: "overloaded_error".into(),
                    message: envelope::public_message_with_error_id(
                        kind.message(),
                        &self.route.request_id,
                    ),
                },
                None if local_transport_error && prior_stream_error.is_none() => {
                    external_stream_read_public_error(&self.route.request_id)
                }
                None => external_stream_public_error("api_error", &self.route.error_id),
            }),
            raw_upstream_error,
        };
        if let Some(refusal) = authoritative_refusal {
            let typed = refusal.diagnostics(&self.route.error_id, self.response_status.as_u16());
            diagnostics.status_code = typed.status_code;
            diagnostics.source = typed.source;
            diagnostics.public_error = typed.public_error;
            if let Some(serde_json::Value::Object(typed_metadata)) = typed.metadata {
                if let Some(serde_json::Value::Object(metadata)) = diagnostics.metadata.as_mut() {
                    metadata.extend(typed_metadata);
                }
            }
        }
        self.manager.record_external(
            &self.route,
            Some(&self.pool),
            self.attempts.clone(),
            status,
            Some(if authoritative_refusal.is_some() {
                ExternalAuthoritativeRefusal::ROUTE_ERROR.to_string()
            } else {
                timeout_kind
                    .map_or("stream_error", UpstreamTimeoutKind::code)
                    .to_string()
            }),
            Some(message.to_string()),
            Some(format!(
                "stream_error: {message}; transport: {transport_detail}"
            )),
            diagnostics,
            self.partial_billing(),
            None,
            self.upstream_response_model(),
        );
        self.completed = true;
    }

    fn record_client_dropped(&mut self) {
        if self.completed {
            return;
        }
        if self
            .usage_capture
            .as_ref()
            .is_some_and(|capture| capture.lock().authoritative_refusal.is_some())
        {
            self.record_success();
            return;
        }
        let message = "external stream body dropped before completion";
        record_external_stream_end(
            &self.route,
            &self.pool,
            &self.attempts,
            "client_dropped",
            Some(message),
            self.downstream_chunks_forwarded,
            self.downstream_bytes_forwarded,
        );
        external_pool_usage_debug_stream_record(ExternalUsageDebugStreamRecordContext {
            config: &self.config,
            route: &self.route,
            pool: &self.pool,
            outbound_model: self.outbound_model.as_deref(),
            status: UsageRecordStatus::ClientDropped,
            response_status: self.response_status,
            response_content_type: self.response_content_type.as_deref(),
            outbound_body: &self.outbound_body,
            capture: self.usage_capture.as_ref(),
            billing: None,
            estimated_output_tokens: self.estimated_output_tokens,
            terminal_message: Some(message),
        });
        external_pool_wire_debug_stream_record(ExternalUsageDebugStreamRecordContext {
            config: &self.config,
            route: &self.route,
            pool: &self.pool,
            outbound_model: self.outbound_model.as_deref(),
            status: UsageRecordStatus::ClientDropped,
            response_status: self.response_status,
            response_content_type: self.response_content_type.as_deref(),
            outbound_body: &self.outbound_body,
            capture: self.usage_capture.as_ref(),
            billing: None,
            estimated_output_tokens: self.estimated_output_tokens,
            terminal_message: Some(message),
        });
        self.manager.record_external(
            &self.route,
            Some(&self.pool),
            self.attempts.clone(),
            UsageRecordStatus::ClientDropped,
            Some("client_dropped".to_string()),
            Some(message.to_string()),
            Some(format!("client_dropped: {}", message)),
            UsageErrorDiagnostics {
                status_code: None,
                source: Some("downstream_client".to_string()),
                error_id: Some(self.route.error_id.clone()),
                metadata: None,
                public_error: None,
                raw_upstream_error: None,
            },
            self.partial_billing(),
            None,
            self.upstream_response_model(),
        );
        self.completed = true;
    }
}

fn external_stream_chunk_has_first_output(chunk: &Bytes) -> bool {
    external_stream_first_output_index(chunk).is_some()
}

fn external_stream_first_output_index(chunk: &Bytes) -> Option<usize> {
    let bytes = chunk.as_ref();
    let mut offset = 0usize;
    while let Some((idx, delimiter_len)) = find_sse_event_delimiter(&bytes[offset..]) {
        let event_end = offset + idx + delimiter_len;
        if std::str::from_utf8(&bytes[offset..event_end])
            .ok()
            .is_some_and(external_sse_event_has_first_output)
        {
            return Some(offset);
        }
        offset = event_end;
    }
    None
}

fn count_external_stream_events(chunk: &Bytes) -> u32 {
    count_complete_sse_events(chunk.as_ref())
}

fn count_external_stream_events_before_first_output(chunk: &Bytes) -> u32 {
    let Some(index) = external_stream_first_output_index(chunk) else {
        return count_external_stream_events(chunk);
    };
    count_complete_sse_events(&chunk.as_ref()[..index])
}

fn estimate_external_stream_output_tokens(chunk: &Bytes) -> i32 {
    let bytes = chunk.as_ref();
    let mut tokens = 0i32;
    let mut offset = 0usize;
    while let Some((idx, delimiter_len)) = find_sse_event_delimiter(&bytes[offset..]) {
        let event_end = offset + idx + delimiter_len;
        if let Ok(event) = std::str::from_utf8(&bytes[offset..event_end]) {
            tokens = tokens.saturating_add(estimate_external_stream_event_output_tokens(event));
        }
        offset = event_end;
    }
    tokens.max(0)
}

fn estimate_external_stream_event_output_tokens(event: &str) -> i32 {
    let mut tokens = 0i32;
    for line in event.lines() {
        let Some(data) = line.trim_end_matches('\r').strip_prefix("data:") else {
            continue;
        };
        let data = data.trim();
        if data.is_empty() || data == "[DONE]" {
            continue;
        }
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(data) {
            tokens = tokens.saturating_add(estimate_external_stream_data_output_tokens(&value));
        }
    }
    tokens.max(0)
}

fn estimate_external_stream_data_output_tokens(value: &serde_json::Value) -> i32 {
    let mut tokens = estimate_openai_choices_output_tokens(value).unwrap_or(0);
    match value.get("type").and_then(|value| value.as_str()) {
        Some("content_block_start") => {
            if let Some(block) = value.get("content_block") {
                tokens =
                    tokens.saturating_add(estimate_external_content_block_output_tokens(block));
            }
        }
        Some("content_block_delta") => {
            if let Some(delta) = value.get("delta") {
                tokens = tokens.saturating_add(estimate_external_delta_output_tokens(delta));
            }
        }
        _ => {}
    }
    tokens.max(0)
}

fn estimate_external_content_block_output_tokens(block: &serde_json::Value) -> i32 {
    match block.get("type").and_then(|value| value.as_str()) {
        Some("text") => string_output_tokens(block.get("text")).unwrap_or(0),
        Some("thinking") => string_output_tokens(block.get("thinking")).unwrap_or(0),
        Some("redacted_thinking") => string_output_tokens(block.get("data")).unwrap_or(0),
        Some("tool_use" | "server_tool_use") => 1,
        _ => 0,
    }
}

fn estimate_external_delta_output_tokens(delta: &serde_json::Value) -> i32 {
    match delta.get("type").and_then(|value| value.as_str()) {
        Some("text_delta") => string_output_tokens(delta.get("text")).unwrap_or(0),
        Some("thinking_delta") => string_output_tokens(delta.get("thinking")).unwrap_or(0),
        Some("input_json_delta") => string_output_tokens(delta.get("partial_json")).unwrap_or(0),
        _ => 0,
    }
}

fn count_complete_sse_events(bytes: &[u8]) -> u32 {
    let mut count = 0u32;
    let mut offset = 0usize;
    while let Some((idx, delimiter_len)) = find_sse_event_delimiter(&bytes[offset..]) {
        count = count.saturating_add(1);
        offset = offset.saturating_add(idx).saturating_add(delimiter_len);
    }
    count
}

fn external_sse_event_has_first_output(event: &str) -> bool {
    for line in event.lines() {
        let Some(data) = line.trim_end_matches('\r').strip_prefix("data:") else {
            continue;
        };
        let data = data.trim();
        if data.is_empty() || data == "[DONE]" {
            continue;
        }
        if serde_json::from_str::<serde_json::Value>(data)
            .ok()
            .is_some_and(|value| external_sse_data_has_first_output(&value))
        {
            return true;
        }
    }
    false
}

fn external_sse_data_has_first_output(value: &serde_json::Value) -> bool {
    match value.get("type").and_then(|value| value.as_str()) {
        Some("content_block_delta") => {
            let Some(delta) = value.get("delta").and_then(|value| value.as_object()) else {
                return false;
            };
            match delta.get("type").and_then(|value| value.as_str()) {
                Some("text_delta") => delta
                    .get("text")
                    .and_then(|value| value.as_str())
                    .is_some_and(|text| !text.is_empty()),
                Some("thinking_delta") => delta
                    .get("thinking")
                    .and_then(|value| value.as_str())
                    .is_some_and(|thinking| !thinking.is_empty()),
                Some("input_json_delta") => delta
                    .get("partial_json")
                    .and_then(|value| value.as_str())
                    .is_some_and(|partial_json| !partial_json.is_empty()),
                _ => false,
            }
        }
        Some("content_block_start") => value.get("content_block").is_some_and(|block| match block
            .get("type")
            .and_then(serde_json::Value::as_str)
        {
            Some("tool_use" | "server_tool_use") => true,
            Some("text") => block
                .get("text")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|text| !text.is_empty()),
            Some("thinking") => block
                .get("thinking")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|thinking| !thinking.is_empty()),
            Some("redacted_thinking") => block
                .get("data")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|data| !data.is_empty()),
            _ => false,
        }),
        _ => openai_stream_data_has_semantic_output(value),
    }
}

fn openai_stream_data_has_semantic_output(value: &serde_json::Value) -> bool {
    value
        .get("choices")
        .and_then(serde_json::Value::as_array)
        .is_some_and(|choices| {
            choices.iter().any(|choice| {
                [
                    "/message/content",
                    "/delta/content",
                    "/text",
                    "/delta/reasoning_content",
                    "/delta/reasoning",
                ]
                .iter()
                .filter_map(|pointer| choice.pointer(pointer))
                .any(|value| match value {
                    serde_json::Value::String(text) => !text.is_empty(),
                    serde_json::Value::Array(items) => content_items_have_external_output(items),
                    _ => false,
                }) || ["/delta/tool_calls", "/message/tool_calls"]
                    .iter()
                    .filter_map(|pointer| {
                        choice
                            .pointer(pointer)
                            .and_then(serde_json::Value::as_array)
                    })
                    .flatten()
                    .any(|tool| {
                        ["/id", "/function/name", "/function/arguments"]
                            .iter()
                            .filter_map(|pointer| {
                                tool.pointer(pointer).and_then(serde_json::Value::as_str)
                            })
                            .any(|text| !text.is_empty())
                    })
            })
        })
}

impl Drop for ExternalStreamUsageGuard {
    fn drop(&mut self) {
        // Cancellation may drop the awaited persistence future. Keep only the
        // small evidence/context snapshot alive; no scheduler lease is retained.
        if let Some(control) = self
            .route
            .inference_attempt_budget
            .pool_control()
            .filter(|c| {
                c.from == crate::anthropic::pool_screening::PoolSide::External
                    && c.cause == "authoritative_upstream"
            })
            && let Some(protection) = self.route.inference_attempt_budget.protection().cloned()
        {
            let request = self.route.request_id.clone();
            let pool_id = self.pool.id;
            let pool_name = self.pool.name.clone();
            let hold = self
                .route
                .inference_attempt_budget
                .pool_screening()
                .is_some_and(|p| p.upstream_hold_requested());
            let raw = self
                .usage_capture
                .as_ref()
                .and_then(|capture| capture.lock().raw_upstream_error.clone());
            let evidence = self
                .route
                .inference_attempt_budget
                .external_policy_incident(pool_id, &pool_name, &control.risk, raw.as_ref());
            crate::kiro::token_manager::storage_task::spawn_best_effort_storage_task(
                "external stream content incident cancellation",
                async move {
                    protection
                        .record(&request, None, "external_upstream_refusal", evidence, hold)
                        .await?;
                    Ok(())
                },
            );
        }

        // A caller may close as soon as it receives an explicit upstream error
        // (including the billable-refusal adapter). Keep that known failure and
        // its original evidence rather than relabelling it as a client drop.
        let known_upstream_error = self
            .usage_capture
            .as_ref()
            .is_some_and(|capture| capture.lock().stream_error_message.is_some());
        // 下游已经收到终止事件后才关连接（例如 sub2api 读到 message_stop 就 Close，不等上游 EOF），
        // 这次响应是完整的：按成功落账并保留 usage，只是比上游 EOF 早了一步。
        if !self.completed && (self.terminal_event_forwarded || known_upstream_error) {
            self.record_success();
            return;
        }
        self.record_client_dropped();
    }
}

/// 这段下游 chunk 里是否含有流的终止事件。按完整 SSE 事件切分后逐个判断，
/// 识别 Anthropic 的 `message_stop`、带 `stop_reason` 的 `message_delta`，以及
/// OpenAI 风格的 `data: [DONE]` / 非空 `finish_reason`。
fn external_stream_chunk_has_terminal_event(chunk: &Bytes) -> bool {
    let bytes = chunk.as_ref();
    let mut offset = 0usize;
    while let Some((idx, delimiter_len)) = find_sse_event_delimiter(&bytes[offset..]) {
        let event_end = offset + idx + delimiter_len;
        if external_sse_event_is_terminal(&bytes[offset..event_end]) {
            return true;
        }
        offset = event_end;
    }
    false
}

fn external_sse_event_is_terminal(event: &[u8]) -> bool {
    if external_sse_event_name(event).as_deref() == Some("message_stop") {
        return true;
    }
    let Ok(text) = std::str::from_utf8(event) else {
        return false;
    };
    for line in text.split_inclusive('\n') {
        let Some(data) = line.trim_end_matches(['\r', '\n']).strip_prefix("data:") else {
            continue;
        };
        let data_json = data.trim();
        if data_json.is_empty() {
            continue;
        }
        if data_json == "[DONE]" {
            return true;
        }
        let Ok(value) = serde_json::from_str::<serde_json::Value>(data_json) else {
            continue;
        };
        match value.get("type").and_then(|value| value.as_str()) {
            Some("message_stop") => return true,
            Some("message_delta")
                if external_sse_stop_reason_is_set(value.pointer("/delta/stop_reason")) =>
            {
                return true;
            }
            _ => {}
        }
        if value
            .get("choices")
            .and_then(|value| value.as_array())
            .is_some_and(|choices| {
                choices
                    .iter()
                    .any(|choice| external_sse_stop_reason_is_set(choice.get("finish_reason")))
            })
        {
            return true;
        }
    }
    false
}

/// A stop reason ends the stream only when it is a non-empty string, as
/// `normalize_external_stop_reason` reads it: OpenAI-compatible upstreams that send
/// `"finish_reason": ""` on every chunk must not turn a drop mid-stream into a success.
fn external_sse_stop_reason_is_set(reason: Option<&serde_json::Value>) -> bool {
    reason
        .and_then(serde_json::Value::as_str)
        .is_some_and(|reason| !reason.trim().is_empty())
}

fn pool_auto_disable_policy_enabled(
    policy: ExternalPoolAutoDisablePolicy,
    config: &ExternalPoolsConfig,
) -> bool {
    match policy {
        ExternalPoolAutoDisablePolicy::Disabled => false,
        ExternalPoolAutoDisablePolicy::Enabled => true,
        ExternalPoolAutoDisablePolicy::Inherit => config.external_pool_auto_disable_enabled,
    }
}

fn rule_matches(rule: &str, value: &str) -> bool {
    let rule = rule.trim();
    if rule.is_empty() {
        return false;
    }
    if rule == "*" {
        return true;
    }
    value.eq_ignore_ascii_case(rule)
        || value
            .to_ascii_lowercase()
            .contains(&rule.to_ascii_lowercase())
}

fn load_score(in_flight: u32, max: u32) -> u64 {
    let max = max.max(1) as u64;
    ((in_flight as u64) * 1_000_000) / max
}

/// 一个参与调度选择的外部池候选。
///
/// 携带调度所需的全部运行态信号，使 [`select_external_pool_candidate`] 保持
/// **纯函数**——这是高并发分布测试可行的前提（见测试维度设计文档）。
#[derive(Debug, Clone)]
struct ExternalPoolCandidate {
    pool: ExternalPool,
    in_flight: u32,
    transient_failure_streak: u32,
    /// 被动质量采样状态；`None` 表示无数据，按中性值处理。
    quality: Option<ExternalPoolQualityState>,
}

/// 质量感知评分所需的、跨候选集共享的归一化基准。
///
/// 首字与耗时必须**相对于同批候选的中位数**归一化，而不是用绝对毫秒阈值：
/// 不同账号跑的模型不同，绝对延迟没有可比性——用绝对阈值会系统性地偏袒
/// 跑小模型的账号。同时这也是"全体劣化时不降级任何人"的实现基础。
#[derive(Debug, Clone, Copy, Default)]
struct ExternalPoolQualityBaseline {
    median_ttft_ms: Option<f64>,
    median_latency_ms: Option<f64>,
    median_error_rate: f64,
    median_window_error_rate: f64,
}

impl ExternalPoolQualityBaseline {
    fn from_candidates(candidates: &[ExternalPoolCandidate], min_samples: u64) -> Self {
        fn qualified(
            candidate: &ExternalPoolCandidate,
            min_samples: u64,
        ) -> Option<&ExternalPoolQualityState> {
            candidate
                .quality
                .as_ref()
                .filter(|quality| quality.has_enough_samples(min_samples))
        }
        Self {
            median_ttft_ms: median_of(
                candidates
                    .iter()
                    .filter_map(|candidate| qualified(candidate, min_samples))
                    .filter_map(|quality| quality.ttft_ewma_ms),
            ),
            median_latency_ms: median_of(
                candidates
                    .iter()
                    .filter_map(|candidate| qualified(candidate, min_samples))
                    .filter_map(|quality| quality.latency_ewma_ms),
            ),
            median_error_rate: median_of(
                candidates
                    .iter()
                    .filter_map(|candidate| qualified(candidate, min_samples))
                    .map(|quality| quality.recent_error_rate),
            )
            .unwrap_or(0.0),
            median_window_error_rate: median_of(
                candidates
                    .iter()
                    .filter_map(|candidate| qualified(candidate, min_samples))
                    .filter(|quality| {
                        quality_degrade_window_sample_count(quality) >= min_samples.max(1)
                    })
                    .map(quality_degrade_window_error_rate),
            )
            .unwrap_or(0.0),
        }
    }
}

fn quality_degrade_window_sample_count(quality: &ExternalPoolQualityState) -> u64 {
    if quality.degrade_window_sample_count > 0 {
        quality.degrade_window_sample_count
    } else {
        quality.sample_count
    }
}

fn quality_degrade_window_error_rate(quality: &ExternalPoolQualityState) -> f64 {
    if quality.degrade_window_sample_count > 0 {
        (quality.degrade_window_failure_count as f64 / quality.degrade_window_sample_count as f64)
            .clamp(0.0, 1.0)
    } else {
        quality.recent_error_rate.clamp(0.0, 1.0)
    }
}

fn median_of(values: impl Iterator<Item = f64>) -> Option<f64> {
    let mut values: Vec<f64> = values.filter(|value| value.is_finite()).collect();
    if values.is_empty() {
        return None;
    }
    values.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let middle = values.len() / 2;
    Some(if values.len().is_multiple_of(2) {
        (values[middle - 1] + values[middle]) / 2.0
    } else {
        values[middle]
    })
}

/// 相对劣化倍率：`value` 比中位数差多少倍。
///
/// 返回 `0.0` 表示不差于中位数（不罚分）。刻意只惩罚"比同伴差"，
/// 不奖励"比同伴好"——否则全体一起变慢时会有人被无端降权。
fn relative_penalty(value: Option<f64>, median: Option<f64>) -> f64 {
    let (Some(value), Some(median)) = (value, median) else {
        return 0.0;
    };
    if !value.is_finite() || !median.is_finite() || median <= 0.0 {
        return 0.0;
    }
    ((value - median) / median).max(0.0)
}

/// 外部池调度评分。**分数越低越优先**，与既有 `scheduler_score_with_config` 一致。
///
/// 权重量级设计（见设计文档 §3）：错误率权重远大于延迟权重，
/// 保证"重试/报错多"的判断优先级**高于**首字等延迟曲线——这是用户的明确要求。
///
/// 注意：调用方已按最优先级层过滤，因此层内所有候选的 `effective_priority`
/// 相同，优先级项在比较中是常数。保留该项是为了让分数可直接用于
/// 可观测性展示（管理端要能看出"这个池因为优先级低所以分高"）。
fn external_pool_quality_score(
    candidate: &ExternalPoolCandidate,
    baseline: &ExternalPoolQualityBaseline,
    config: &ExternalPoolsConfig,
    now_ms: i64,
) -> f64 {
    let transient_failure_penalty = config.external_pool_transient_failure_priority_penalty as f64;
    let effective_priority = candidate.pool.priority.max(0) as f64
        + candidate.transient_failure_streak as f64 * transient_failure_penalty;
    let load = load_score(candidate.in_flight, candidate.pool.max_concurrent_requests) as f64
        / 1_000_000.0;

    let mut score = effective_priority * config.external_pool_quality_priority_weight.max(0.0)
        + load * config.external_pool_quality_load_weight.max(0.0);

    // 样本不足的池按中性值处理：不加分也不减分。冷启动时不能因为"没数据"
    // 就把一个池判成差的，否则新加入的账号永远起不来。
    let Some(quality) = candidate
        .quality
        .as_ref()
        .filter(|quality| quality.has_enough_samples(config.external_pool_quality_min_samples))
    else {
        return score;
    };

    // 失败率：相对中位数惩罚。全体一起坏时中位数同样高，无人被额外降权，
    // 候选集因此不会被清空——这是"降级时保证可用"的核心机制。
    let relative_error =
        (quality.recent_error_rate.clamp(0.0, 1.0) - baseline.median_error_rate).max(0.0);
    score += relative_error * config.external_pool_quality_error_weight.max(0.0);

    // 首字与总耗时分别归一化后再加权，两者独立生效。
    let ttft_penalty = relative_penalty(quality.ttft_ewma_ms, baseline.median_ttft_ms);
    let latency_penalty = relative_penalty(quality.latency_ewma_ms, baseline.median_latency_ms);
    score +=
        (ttft_penalty + latency_penalty) * config.external_pool_quality_latency_weight.max(0.0);

    // 临时避让：加一个大额罚分使其排到末尾，但**不从候选集移除**，
    // 保证探测流量仍能到达、账号有机会自证恢复。
    if quality.is_in_probation(now_ms) {
        score += config.external_pool_quality_probation_weight.max(0.0);
    } else {
        // 恢复爬坡：避让刚结束时仍保留部分罚分并线性衰减，
        // 避免高优先级账号恢复瞬间被重新打满。
        let ramp_ms = (config.external_pool_recovery_ramp_secs as i64).saturating_mul(1_000);
        let progress = quality.recovery_progress(now_ms, ramp_ms);
        if progress < 1.0 {
            score += (1.0 - progress) * config.external_pool_quality_probation_weight.max(0.0);
        }
    }

    score
}

/// 一次质量采样后得出的劣化判定结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExternalPoolDegradeDecision {
    /// 不需要改变避让状态。
    #[allow(dead_code)]
    Keep,
    /// 进入（或延长）临时避让。
    Probation {
        until_ms: i64,
        level: u32,
        ttl_secs: u64,
        reset_level: bool,
    },
}

/// Evaluate degradation relative to the current eligible candidate set.
///
/// The candidate set has already passed pool enabled/route/model admission,
/// cooldown, concurrency and runtime-coordinator checks. A single account is
/// therefore compared only with peers that could actually serve this request.
/// If every eligible account degrades together, the median moves with them and
/// no account is probationed solely because of an absolute red line.
fn evaluate_external_pool_degrade_relative(
    candidate: &ExternalPoolCandidate,
    baseline: &ExternalPoolQualityBaseline,
    config: &ExternalPoolsConfig,
    now_ms: i64,
) -> Option<ExternalPoolDegradeDecision> {
    if !config.external_pool_quality_aware_scheduling_enabled {
        return None;
    }
    let quality = candidate
        .quality
        .as_ref()
        .filter(|quality| quality.has_enough_samples(config.external_pool_quality_min_samples))?;
    if quality.is_in_probation(now_ms) {
        return None;
    }
    let window_sample_count = quality_degrade_window_sample_count(quality);
    if window_sample_count < config.external_pool_quality_min_samples.max(1) {
        return None;
    }
    let window_error_rate = quality_degrade_window_error_rate(quality);
    let relative_error_gap = (window_error_rate - baseline.median_window_error_rate).max(0.0);
    let threshold = config
        .external_pool_degrade_error_rate_threshold
        .clamp(0.0, 1.0);
    if relative_error_gap < threshold {
        return None;
    }

    let base_secs = config.external_pool_degrade_probation_secs.max(1);
    let max_secs = config.external_pool_max_probation_secs.max(base_secs);
    let ramp_ms = (config.external_pool_recovery_ramp_secs as i64).saturating_mul(1_000);
    let fully_recovered = quality.probation_level > 0
        && quality.probation_cleared_at_ms.is_some()
        && quality.recovery_progress(now_ms, ramp_ms) >= 1.0;
    let previous_level = if fully_recovered {
        0
    } else {
        quality.probation_level
    };
    let level = previous_level.saturating_add(1);
    let shift = (level - 1).min(32);
    let backoff_secs = base_secs.saturating_mul(1u64 << shift).min(max_secs);
    let until_ms = now_ms.saturating_add((backoff_secs as i64).saturating_mul(1_000));
    let ttl_secs = backoff_secs
        .saturating_add(config.external_pool_recovery_ramp_secs)
        .max(config.external_pool_quality_sample_ttl_secs);

    Some(ExternalPoolDegradeDecision::Probation {
        until_ms,
        level,
        ttl_secs,
        reset_level: fully_recovered,
    })
}

/// 判定一次采样后是否需要把池临时降级。**纯函数**，时间由入参注入。
///
/// 这里刻意只看单个池的绝对失败率，不看候选集中位数——采样回调发生在请求
/// 结束时，此时拿不到全局视图。安全性由评分层保证：避让在评分中是一个
/// **常数罚分**，全体一起被避让时相对顺序不变、候选集也不会被清空，
/// 因此"上游整体故障"不会退化成"无池可用"。
///
/// 指数退避：连续第 n 次进入避让，时长为 `probation_secs * 2^(n-1)`，
/// 并被 `max_probation_secs` 封顶。恢复爬坡完整结束后层级显式归零；
/// 质量键在持续有流量时会刷新 TTL，不能依赖自然过期。
#[cfg(test)]
fn evaluate_external_pool_degrade(
    quality: &ExternalPoolQualityState,
    config: &ExternalPoolsConfig,
    now_ms: i64,
) -> ExternalPoolDegradeDecision {
    if !config.external_pool_quality_aware_scheduling_enabled {
        return ExternalPoolDegradeDecision::Keep;
    }
    // 样本不足不判定：冷启动时几个失败样本不足以定性一个池。新状态使用
    // 独立的劣化窗口；读取旧格式（没有窗口字段）时回退到总样本数，保持
    // Redis 中已有状态与纯逻辑调用方的向后兼容。
    let window_sample_count = if quality.degrade_window_sample_count > 0 {
        quality.degrade_window_sample_count
    } else {
        quality.sample_count
    };
    if window_sample_count < config.external_pool_quality_min_samples.max(1) {
        return ExternalPoolDegradeDecision::Keep;
    }
    // 已在避让中则不重复延长，否则持续失败会让避让无限续期，
    // 池永远等不到到期后的恢复爬坡窗口。
    if quality.is_in_probation(now_ms) {
        return ExternalPoolDegradeDecision::Keep;
    }
    let window_error_rate = if quality.degrade_window_sample_count > 0 {
        (quality.degrade_window_failure_count as f64 / quality.degrade_window_sample_count as f64)
            .clamp(0.0, 1.0)
    } else {
        quality.recent_error_rate
    };
    let threshold = config
        .external_pool_degrade_error_rate_threshold
        .clamp(0.0, 1.0);
    if window_error_rate < threshold {
        return ExternalPoolDegradeDecision::Keep;
    }

    // 质量键在持续有流量时会被每次采样刷新 TTL，因此不能只依赖
    // Redis 自然过期来清零避让层级。恢复爬坡完整结束后，下一轮独立
    // 劣化应从第一层重新开始，而不是继承很久以前的指数退避。
    let ramp_ms = (config.external_pool_recovery_ramp_secs as i64).saturating_mul(1_000);
    let fully_recovered = quality.probation_level > 0
        && quality.probation_cleared_at_ms.is_some()
        && quality.recovery_progress(now_ms, ramp_ms) >= 1.0;
    let previous_level = if fully_recovered {
        0
    } else {
        quality.probation_level
    };
    let level = previous_level.saturating_add(1);
    let base_secs = config.external_pool_degrade_probation_secs.max(1);
    let max_secs = config.external_pool_max_probation_secs.max(base_secs);
    // 指数退避，用移位前先夹紧指数避免溢出。
    let shift = (level - 1).min(32);
    let backoff_secs = base_secs.saturating_mul(1u64 << shift).min(max_secs);
    let until_ms = now_ms.saturating_add((backoff_secs as i64).saturating_mul(1_000));
    // 状态 TTL 必须覆盖整个避让窗口加恢复爬坡，否则避让会随状态过期被抹掉。
    let ttl_secs = backoff_secs
        .saturating_add(config.external_pool_recovery_ramp_secs)
        .max(config.external_pool_quality_sample_ttl_secs);

    ExternalPoolDegradeDecision::Probation {
        until_ms,
        level,
        ttl_secs,
        reset_level: fully_recovered,
    }
}

/// 旧版（纯优先级 + 负载）选择逻辑。
///
/// 主开关关闭时**必须**走这里，保证与变更前行为完全等价。
fn select_external_pool_candidate_legacy(
    mut candidates: Vec<ExternalPoolCandidate>,
    config: &ExternalPoolsConfig,
) -> Option<ExternalPool> {
    let transient_failure_penalty = config.external_pool_transient_failure_priority_penalty as u64;
    let effective_priority_of = |candidate: &ExternalPoolCandidate| -> u64 {
        candidate.pool.priority.max(0) as u64
            + (candidate.transient_failure_streak as u64).saturating_mul(transient_failure_penalty)
    };
    candidates.sort_by(|a, b| {
        let a_load = load_score(a.in_flight, a.pool.max_concurrent_requests);
        let b_load = load_score(b.in_flight, b.pool.max_concurrent_requests);
        effective_priority_of(a)
            .cmp(&effective_priority_of(b))
            .then_with(|| a_load.cmp(&b_load))
            .then_with(|| a.pool.id.cmp(&b.pool.id))
    });
    let (best_priority, best_load) = candidates.first().map(|candidate| {
        (
            effective_priority_of(candidate),
            load_score(candidate.in_flight, candidate.pool.max_concurrent_requests),
        )
    })?;
    let best: Vec<_> = candidates
        .into_iter()
        .filter(|candidate| {
            effective_priority_of(candidate) == best_priority
                && load_score(candidate.in_flight, candidate.pool.max_concurrent_requests)
                    == best_load
        })
        .collect();
    if best.is_empty() {
        return None;
    }
    let idx = fastrand::usize(..best.len());
    best.into_iter().nth(idx).map(|candidate| candidate.pool)
}

fn select_external_pool_candidate(
    candidates: Vec<ExternalPoolCandidate>,
    config: &ExternalPoolsConfig,
    now_ms: i64,
) -> Option<ExternalPool> {
    if !config.external_pool_quality_aware_scheduling_enabled {
        return select_external_pool_candidate_legacy(candidates, config);
    }
    if candidates.is_empty() {
        return None;
    }
    // Quality is passively learned from real requests. During cold start, or
    // after the sample TTL has expired for every candidate, there is no
    // meaningful peer baseline yet. Preserve the pre-quality selector exactly
    // instead of letting Top-K weighted randomness change load balancing.
    let qualified_candidates = candidates
        .iter()
        .filter(|candidate| {
            candidate.quality.as_ref().is_some_and(|quality| {
                quality.has_enough_samples(config.external_pool_quality_min_samples)
            })
        })
        .count();
    if qualified_candidates == 0 {
        return select_external_pool_candidate_legacy(candidates, config);
    }

    // 优先级是**硬分层**，不是可被质量分抵消的一项权重。
    // 先取出最优先级层，质量评分只在层内重排——否则 Top-K 加权随机会把
    // 低优先级池提拔到高优先级池之上，破坏用户配置优先级的原意。
    let transient_failure_penalty = config.external_pool_transient_failure_priority_penalty as u64;
    let effective_priority_of = |candidate: &ExternalPoolCandidate| -> u64 {
        candidate.pool.priority.max(0) as u64
            + (candidate.transient_failure_streak as u64).saturating_mul(transient_failure_penalty)
    };
    let best_priority = candidates.iter().map(effective_priority_of).min()?;

    // 探测候选必须在**分层过滤之前**取。
    //
    // 被降级的池通常同时背着既有的瞬态失败连击（`transient_failure_streak`），
    // 而连击会抬高有效优先级、把它挤出最优层——于是它在分层后根本不在候选里，
    // 层内的探测抽样永远抽不到它。这两套降权机制是独立的：
    // 探测流量要救的恰恰是"两者都踩中"的池，否则它拿不到任何样本自证恢复。
    //
    // 只有**真实处于避让期**的池才有探测资格：避让是质量系统主动打的标记，
    // 代表"我降了它，但我想要它回来"；仅有连击而无避让的池不在此列，
    // 那是既有逻辑的判断，不该被这里放行。
    // 关键区分：**用户配置的**低优先级 vs **被失败连击降下去的**低优先级。
    // 前者是用户的明确意图（备用池就该在主池可用时闲着），绝不放行探测流量；
    // 后者是系统自己打的惩罚，正是探测要解救的对象。
    // 判据：把连击惩罚去掉后，它本来是否属于最优层。
    let base_priority_of =
        |candidate: &ExternalPoolCandidate| -> u64 { candidate.pool.priority.max(0) as u64 };
    let best_base_priority = candidates.iter().map(base_priority_of).min()?;

    let probe_candidates: Vec<ExternalPoolCandidate> = candidates
        .iter()
        .filter(|candidate| {
            effective_priority_of(candidate) != best_priority
                && base_priority_of(candidate) == best_base_priority
                && candidate
                    .quality
                    .as_ref()
                    .is_some_and(|quality| quality.is_in_probation(now_ms))
        })
        .cloned()
        .collect();

    let candidates: Vec<ExternalPoolCandidate> = candidates
        .into_iter()
        .filter(|candidate| effective_priority_of(candidate) == best_priority)
        .collect();
    // 质量只在最终的最优有效优先级层内比较。低优先级备用池不能改变
    // 主层候选的中位数基准，否则会稀释或扭曲同层内质量排序。
    let baseline = ExternalPoolQualityBaseline::from_candidates(
        &candidates,
        config.external_pool_quality_min_samples,
    );

    let mut scored: Vec<(ExternalPoolCandidate, f64)> = candidates
        .into_iter()
        .map(|candidate| {
            let score = external_pool_quality_score(&candidate, &baseline, config, now_ms);
            (candidate, score)
        })
        .collect();
    // 分数升序；同分时按 id 排序保证确定性。
    scored.sort_by(|(a, a_score), (b, b_score)| {
        a_score
            .partial_cmp(b_score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.pool.id.cmp(&b.pool.id))
    });

    // 避让期探测流量：这是"不是真冷却，只是临时降低优先级"的落地。
    //
    // 仅靠罚分不够——被避让的池会排到 Top-K 之外拿到**零**流量，
    // 于是永远产生不了新样本来自证恢复，临时避让会变成永久放逐。
    // 因此按 `probe_share_percent` 的概率，直接从避让池中抽一个放行。
    let probe_share = f64::from(config.external_pool_probe_share_percent.min(100)) / 100.0;
    if probe_share > 0.0 {
        // 层内的避让池 + 被连击挤出最优层的避让池，共同构成探测候选。
        let mut probationary: Vec<&ExternalPoolCandidate> = scored
            .iter()
            .map(|(candidate, _)| candidate)
            .filter(|candidate| {
                candidate
                    .quality
                    .as_ref()
                    .is_some_and(|quality| quality.is_in_probation(now_ms))
            })
            .collect();
        let in_tier_probationary = probationary.len();
        probationary.extend(probe_candidates.iter());

        // 全员避让时不走探测分支：此时避让罚分对所有池是常数，
        // 正常评分路径本身就是公平的，再抽一次反而丢掉了质量信号。
        // 注意只在"层内全是避让池且没有层外探测候选"时才算全员避让。
        let everyone_in_tier_is_probationary =
            in_tier_probationary == scored.len() && probe_candidates.is_empty();

        if !probationary.is_empty()
            && !everyone_in_tier_is_probationary
            && fastrand::f64() < probe_share
        {
            let picked = fastrand::usize(..probationary.len());
            return Some(probationary[picked].pool.clone());
        }
    }

    // Top-K 加权随机：只在最优的 K 个里按分差加权抽取。
    // 纯取最优会让所有实例同时扑向同一个池（羊群效应），
    // 而完全随机又会浪费质量信号——Top-K 是两者的平衡。
    let top_k = (config.external_pool_quality_top_k.max(1) as usize).min(scored.len());
    let top = &scored[..top_k];
    let worst_score = top.last()?.1;
    let weight_of = |score: f64| (worst_score - score + 1.0).max(0.01);
    let total_weight: f64 = top.iter().map(|(_, score)| weight_of(*score)).sum();
    if !total_weight.is_finite() || total_weight <= 0.0 {
        return top.first().map(|(candidate, _)| candidate.pool.clone());
    }
    let mut roll = fastrand::f64() * total_weight;
    for (candidate, score) in top {
        roll -= weight_of(*score);
        if roll <= 0.0 {
            return Some(candidate.pool.clone());
        }
    }
    top.last().map(|(candidate, _)| candidate.pool.clone())
}

/// 调度使用的当前时间（epoch 毫秒）。
fn external_pool_now_ms() -> i64 {
    Utc::now().timestamp_millis()
}

async fn external_pool_lease_lost(lease: Option<&ExternalPoolLease>) {
    match lease {
        Some(lease) => lease.wait_until_lost().await,
        None => std::future::pending().await,
    }
}

async fn external_pool_stream_idle_deadline(
    last_chunk_at: Instant,
    idle_timeout: Option<Duration>,
) {
    if let Some(idle_timeout) = idle_timeout {
        tokio::time::sleep_until(last_chunk_at + idle_timeout).await;
    } else {
        std::future::pending::<()>().await;
    }
}

async fn external_pool_stream_pre_output_hold_deadline(deadline: Option<Instant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(deadline).await,
        None => std::future::pending::<()>().await,
    }
}

async fn external_pool_stream_keepalive_deadline(
    last_keepalive_at: Instant,
    keepalive_interval: Duration,
) {
    tokio::time::sleep_until(last_keepalive_at + keepalive_interval).await;
}

fn external_pool_stream_keepalive_interval(idle_timeout: Option<Duration>) -> Duration {
    match idle_timeout {
        Some(idle_timeout) => {
            let secs =
                (idle_timeout.as_secs() / 2).clamp(1, EXTERNAL_POOL_STREAM_KEEPALIVE_INTERVAL_SECS);
            Duration::from_secs(secs)
        }
        None => Duration::from_secs(EXTERNAL_POOL_STREAM_KEEPALIVE_INTERVAL_SECS),
    }
}

fn effective_external_pool_pre_output_stream_retry_enabled(
    pool: &ExternalPool,
    config: &ExternalPoolsConfig,
) -> bool {
    match pool.pre_output_stream_retry_mode {
        ExternalPoolStreamRetryMode::Enabled | ExternalPoolStreamRetryMode::EarlyCommit => true,
        ExternalPoolStreamRetryMode::Disabled => false,
        ExternalPoolStreamRetryMode::Inherit => {
            config.external_pool_stream_pre_output_retry_enabled
        }
    }
}

/// 只有流式请求、且本次请求所有可选池都设置了“提前提交首包”时才启用。
/// 混合时不启用：普通池的首输出前语义（缓冲、首个输出超时）保持不变。
fn route_prefers_early_commit(pools: &[ExternalPool], route: &ExternalRouteRequest) -> bool {
    let support_candidates = normalize_external_pool_support_candidates(
        route.model_candidates_for_support().into_iter().flatten(),
    );
    let eligible = pools
        .iter()
        .filter(|pool| {
            pool.enabled
                && !pool.is_auto_disabled_now()
                && external_pool_route_allowed(pool, Some(&route.endpoint))
                && external_pool_resolved_model_allowed(pool, route)
                && external_pool_matches_supported_models_normalized(
                    pool,
                    Some(&support_candidates),
                )
        })
        .collect::<Vec<_>>();
    !eligible.is_empty()
        && eligible
            .iter()
            .all(|pool| external_pool_stream_early_commit_enabled(pool))
}

fn external_pool_stream_early_commit_enabled(pool: &ExternalPool) -> bool {
    pool.pre_output_stream_retry_mode == ExternalPoolStreamRetryMode::EarlyCommit
}

fn external_pre_output_stream_protocol_error(
    message: impl Into<String>,
    protocol_error: &'static str,
    config: &ExternalPoolsConfig,
    outbound_model: Option<String>,
) -> ExternalForwardError {
    ExternalForwardError::new(
        ExternalPoolError {
            status: Some(StatusCode::OK),
            message: message.into(),
            retryable: true,
            auto_disable_reason: None,
            cooldown: Some((
                Duration::from_secs(config.external_pool_protocol_error_cooldown_secs.max(1)),
                "protocol_error".to_string(),
            )),
            protocol_error: Some(protocol_error),
            raw_upstream_error: None,
        },
        outbound_model,
    )
}

/// Whether a pool failure happened on a stream before any downstream output: a stream error
/// event, read error, EOF, idle or first-output timeout before semantic output.
fn external_error_is_pre_output_stream_failure(err: &ExternalPoolError) -> bool {
    err.protocol_error
        .is_some_and(|reason| reason.starts_with("stream_pre_output_"))
        || err.message.contains("before semantic output")
        || err.message.contains("produced no semantic output")
        || err.message.contains("stream pre-output read failed")
}

fn external_pre_output_stream_network_error(
    message: impl Into<String>,
    config: &ExternalPoolsConfig,
    outbound_model: Option<String>,
) -> ExternalForwardError {
    ExternalForwardError::new(
        ExternalPoolError {
            status: Some(StatusCode::SERVICE_UNAVAILABLE),
            message: message.into(),
            retryable: true,
            auto_disable_reason: None,
            cooldown: Some((
                Duration::from_secs(config.external_pool_network_error_cooldown_secs.max(1)),
                "network_error".to_string(),
            )),
            protocol_error: Some("stream_pre_output_read_error"),
            raw_upstream_error: None,
        },
        outbound_model,
    )
}

/// A typed timer failure. A shared business-request deadline never permits
/// another pool send; a shorter per-pool timer may still use the existing retry
/// budget. Neither path changes the configured account cooldown policy.
fn external_output_timeout_error(
    kind: UpstreamTimeoutKind,
    message: impl Into<String>,
    config: &ExternalPoolsConfig,
    outbound_model: Option<String>,
    shared_deadline_expired: bool,
) -> ExternalForwardError {
    ExternalForwardError::new(
        ExternalPoolError {
            status: Some(StatusCode::GATEWAY_TIMEOUT),
            message: message.into(),
            retryable: !shared_deadline_expired,
            auto_disable_reason: None,
            cooldown: Some((
                Duration::from_secs(config.external_pool_network_error_cooldown_secs.max(1)),
                "network_error".to_string(),
            )),
            protocol_error: Some(match kind {
                UpstreamTimeoutKind::FirstOutput => "stream_pre_output_first_output_timeout",
                UpstreamTimeoutKind::Idle => "stream_pre_output_idle_timeout",
                UpstreamTimeoutKind::Response => "response_timeout",
            }),
            raw_upstream_error: None,
        },
        outbound_model,
    )
}

fn external_shared_first_output_deadline(budget: &InferenceAttemptBudget) -> Option<Instant> {
    budget.first_output_deadline().map(Instant::from_std)
}

fn external_shared_first_output_expired(budget: &InferenceAttemptBudget) -> bool {
    budget
        .remaining_first_output_timeout()
        .is_some_and(|remaining| remaining.is_zero())
}

/// Per-pool and request clocks share a semantic-output latch. Releasing
/// message_start, empty text blocks and pings does not satisfy either clock.
struct ExternalFirstOutputClock {
    budget: Arc<InferenceAttemptBudget>,
    attempt_deadline: Option<Instant>,
    semantic_output_seen: AtomicBool,
}

impl ExternalFirstOutputClock {
    fn new(budget: Arc<InferenceAttemptBudget>, timeout_secs: u64) -> Self {
        Self {
            budget,
            attempt_deadline: (timeout_secs > 0)
                .then(|| Instant::now() + Duration::from_secs(timeout_secs)),
            semantic_output_seen: AtomicBool::new(false),
        }
    }

    fn deadline(&self) -> Option<Instant> {
        if self.semantic_output_seen.load(Ordering::Acquire) {
            return None;
        }
        match (
            self.attempt_deadline,
            external_shared_first_output_deadline(&self.budget),
        ) {
            (Some(attempt), Some(shared)) => Some(attempt.min(shared)),
            (attempt, shared) => attempt.or(shared),
        }
    }

    fn observe_output(&self, bytes: &[u8]) {
        if self.semantic_output_seen.load(Ordering::Acquire) {
            return;
        }
        let mut offset = 0;
        while let Some((index, delimiter_len)) = find_sse_event_delimiter(&bytes[offset..]) {
            let end = offset + index + delimiter_len;
            if std::str::from_utf8(&bytes[offset..end])
                .ok()
                .is_some_and(external_sse_event_has_first_output)
            {
                self.semantic_output_seen.store(true, Ordering::Release);
                self.budget.mark_semantic_output();
                return;
            }
            offset = end;
        }
    }

    async fn wait(&self) {
        external_pool_stream_pre_output_hold_deadline(self.deadline()).await;
    }
}

fn external_timeout_sse_bytes(
    kind: UpstreamTimeoutKind,
    usage_capture: &Arc<SyncMutex<ExternalUsageCapture>>,
    request_id: &str,
) -> Bytes {
    let mut capture = usage_capture.lock();
    capture.local_timeout_kind = Some(kind);
    capture.stream_error_message = Some(kind.code().to_string());
    drop(capture);
    Bytes::from(kind.sse_event(Some(request_id)).to_sse_string())
}

fn external_sse_event_name(event: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(event).ok()?;
    text.lines().find_map(|line| {
        line.trim_end_matches('\r')
            .strip_prefix("event:")
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(|value| value.to_ascii_lowercase())
    })
}

fn external_sse_event_is_error_event(event: &[u8]) -> bool {
    let text = match std::str::from_utf8(event) {
        Ok(text) => text,
        Err(_) => return false,
    };
    let explicit_error_event = text.lines().any(|line| {
        line.trim_end_matches('\r')
            .strip_prefix("event:")
            .is_some_and(|value| value.trim().eq_ignore_ascii_case("error"))
    });
    if explicit_error_event {
        return true;
    }
    for line in text.split_inclusive('\n') {
        let trimmed_line_end = line.trim_end_matches(['\r', '\n']);
        let Some(data) = trimmed_line_end.strip_prefix("data:") else {
            continue;
        };
        let data_json = data.trim();
        if data_json.is_empty() || data_json == "[DONE]" {
            continue;
        }
        if serde_json::from_str::<serde_json::Value>(data_json)
            .ok()
            .is_some_and(|value| external_stream_payload_is_error(false, &value))
        {
            return true;
        }
    }
    false
}

fn external_sse_event_commits_pre_output_stream(event: &[u8]) -> bool {
    if let Some("content_block_start" | "message_stop") = external_sse_event_name(event).as_deref()
    {
        return true;
    }
    let text = match std::str::from_utf8(event) {
        Ok(text) => text,
        Err(_) => return false,
    };
    for line in text.split_inclusive('\n') {
        let trimmed_line_end = line.trim_end_matches(['\r', '\n']);
        let Some(data) = trimmed_line_end.strip_prefix("data:") else {
            continue;
        };
        let data_json = data.trim();
        if data_json.is_empty() {
            continue;
        }
        if data_json == "[DONE]" {
            return true;
        }
        if serde_json::from_str::<serde_json::Value>(data_json)
            .ok()
            .is_some_and(|value| external_sse_data_commits_pre_output_stream(&value))
        {
            return true;
        }
    }
    false
}

fn external_sse_data_commits_pre_output_stream(value: &serde_json::Value) -> bool {
    match value.get("type").and_then(|value| value.as_str()) {
        Some("content_block_start" | "message_stop") => return true,
        Some("content_block_delta") if external_sse_data_has_first_output(value) => return true,
        _ => {}
    }
    external_sse_data_has_first_output(value) || openai_stream_data_commits_pre_output(value)
}

fn openai_stream_data_commits_pre_output(value: &serde_json::Value) -> bool {
    let Some(choices) = value.get("choices").and_then(|value| value.as_array()) else {
        return false;
    };
    choices.iter().any(|choice| {
        choice
            .get("finish_reason")
            .is_some_and(|value| !value.is_null())
            || ["/message/content", "/delta/content", "/text"]
                .iter()
                .filter_map(|pointer| choice.pointer(pointer))
                .any(|candidate| {
                    estimate_json_output_fragment_tokens(candidate).is_some_and(|tokens| tokens > 0)
                })
    })
}

fn record_external_upstream_chunk(
    request_id: Option<&str>,
    pool_id: u64,
    index: Option<&AtomicU64>,
    chunk: &Bytes,
) {
    if !crate::diagnostics::capture::is_active() {
        return;
    }
    let (Some(request_id), Some(index)) = (request_id, index) else {
        return;
    };
    let index = index.fetch_add(1, Ordering::Relaxed) + 1;
    crate::diagnostics::capture::record("external_upstream_chunk", Some(request_id), || {
        match std::str::from_utf8(chunk) {
            Ok(text) => json!({
                "poolId": pool_id,
                "index": index,
                "text": text,
            }),
            Err(_) => json!({
                "poolId": pool_id,
                "index": index,
                "base64": crate::diagnostics::capture::base64_encode(chunk),
                "bytes": chunk.len(),
            }),
        }
    });
}

#[allow(clippy::too_many_arguments)]
async fn pre_read_external_stream_before_commit<S>(
    body_stream: &mut S,
    buffer: &mut Vec<u8>,
    prefix: &mut Vec<u8>,
    lease: &ExternalPoolLease,
    route: &ExternalRouteRequest,
    pool: &ExternalPool,
    config: &ExternalPoolsConfig,
    response_headers: &HeaderMap,
    projection_context: Option<&ExternalUsageProjectionContext>,
    usage_capture: &Arc<SyncMutex<ExternalUsageCapture>>,
    stream_plan: ExternalStreamProcessingPlan,
    stream_error_mask: &ExternalStreamErrorMask,
    transcript_state: &Arc<SyncMutex<ExternalAnthropicTranscriptState>>,
    stream_idle_timeout: Option<Duration>,
    first_output_clock: &ExternalFirstOutputClock,
    outbound_model: &Option<String>,
    upstream_chunk_index: Option<&AtomicU64>,
) -> Result<Instant, ExternalForwardError>
where
    S: Stream<Item = Result<Bytes, reqwest::Error>> + Unpin,
{
    let mut last_chunk_at = Instant::now();
    let hold_deadline = route
        .stream_pre_output_hold
        .map(|hold| route.started_at + hold);
    // With a first-output timeout the stream stays uncommitted until semantic output, so a pool
    // that only sends message_start/ping and then stalls is still replaced by another pool or
    // the local rescue path. Without it the hold window commits the buffered prefix and the
    // request can no longer fail over (production 2026-10-21: 451 external requests ended with
    // no output after 144–261 seconds).
    // The per-pool clock may restart on failover. The shared request clock does
    // not; it also remains active after an empty start or heartbeat is released.
    let hold_deadline = hold_deadline.filter(|_| first_output_clock.deadline().is_none());
    loop {
        while let Some((idx, delimiter_len)) = find_sse_event_delimiter(buffer) {
            let end = idx + delimiter_len;
            let event = buffer.drain(..end).collect::<Vec<u8>>();
            if external_sse_event_is_error_event(&event) {
                return Err(external_error_event_before_output(
                    &event,
                    route,
                    pool,
                    config,
                    external_retry_after_duration(response_headers),
                    outbound_model.clone(),
                ));
            }

            let commits_downstream = external_sse_event_commits_pre_output_stream(&event);
            prefix.extend(process_sse_event_with_plan_and_transcript(
                &event,
                projection_context,
                Some(usage_capture),
                Some(stream_error_mask),
                stream_plan,
                Some(&mut transcript_state.lock()),
                route.client_model.as_deref(),
            ));
            if prefix.len() > EXTERNAL_POOL_MAX_SSE_EVENT_BUFFER_BYTES {
                tracing::warn!(
                    request_id = %route.request_id,
                    error_id = %route.error_id,
                    pool_id = pool.id,
                    pool_name = %pool.name,
                    buffered_bytes = prefix.len(),
                    max_buffered_bytes = EXTERNAL_POOL_MAX_SSE_EVENT_BUFFER_BYTES,
                    "external pool pre-output stream prefix exceeded limit before commit"
                );
                return Err(external_pre_output_stream_protocol_error(
                    "external pre-output stream buffer exceeded limit",
                    "stream_pre_output_buffer_limit",
                    config,
                    outbound_model.clone(),
                ));
            }
            if commits_downstream {
                first_output_clock.observe_output(prefix);
                return Ok(last_chunk_at);
            }
        }

        if buffer.len() > EXTERNAL_POOL_MAX_SSE_EVENT_BUFFER_BYTES {
            tracing::warn!(
                request_id = %route.request_id,
                error_id = %route.error_id,
                pool_id = pool.id,
                pool_name = %pool.name,
                buffered_bytes = buffer.len(),
                max_buffered_bytes = EXTERNAL_POOL_MAX_SSE_EVENT_BUFFER_BYTES,
                "external pool pre-output stream event buffer exceeded limit"
            );
            return Err(external_pre_output_stream_protocol_error(
                "external pre-output stream event exceeded buffer limit",
                "stream_pre_output_buffer_limit",
                config,
                outbound_model.clone(),
            ));
        }

        tokio::select! {
            biased;
            _ = first_output_clock.wait() => {
                return Err(external_output_timeout_error(
                    UpstreamTimeoutKind::FirstOutput,
                    "external model produced no semantic output before the first-output deadline",
                    config,
                    outbound_model.clone(),
                    external_shared_first_output_expired(&route.inference_attempt_budget),
                ));
            }
            chunk = body_stream.next() => {
                match chunk {
                    Some(Ok(chunk)) => {
                        record_external_upstream_chunk(
                            Some(&route.request_id),
                            pool.id,
                            upstream_chunk_index,
                            &chunk,
                        );
                        route.latency_trace.mark_first_upstream_chunk(route.started_at);
                        last_chunk_at = Instant::now();
                        buffer.extend_from_slice(&chunk);
                    }
                    Some(Err(err)) => {
                        tracing::warn!(
                            request_id = %route.request_id,
                            error_id = %route.error_id,
                            pool_id = pool.id,
                            pool_name = %pool.name,
                            error_class = %sanitized_external_network_error("stream pre-output read failed", &err),
                            "external pool stream read failed before downstream semantic output"
                        );
                        return Err(external_pre_output_stream_network_error(
                            format!("stream pre-output read failed: {:?}", err.without_url()),
                            config,
                            outbound_model.clone(),
                        ));
                    }
                    None => {
                        route.inference_attempt_budget.record_empty_response(
                            crate::anthropic::pool_screening::PoolSide::External,
                            None,
                            "stream_pre_output_eof",
                            Some((pool.id, &pool.name)),
                        );
                        tracing::warn!(
                            request_id = %route.request_id,
                            error_id = %route.error_id,
                            pool_id = pool.id,
                            pool_name = %pool.name,
                            buffered_bytes = buffer.len(),
                            prefix_bytes = prefix.len(),
                            "external pool stream ended before downstream semantic output or terminal event"
                        );
                        return Err(external_pre_output_stream_protocol_error(
                            "external upstream ended stream before semantic output",
                            "stream_pre_output_eof",
                            config,
                            outbound_model.clone(),
                        ));
                    }
                }
            }
            _ = lease.wait_until_lost() => {
                return Err(external_pool_lease_lost_forward_error(outbound_model.clone()));
            }
            // 与本地路径一致：保留窗口到期后不再静默等待首个语义输出。已缓冲的
            // message_start 先发给客户端，之后由提交后的流按间隔发送 ping，代价是放弃
            // 之后的首输出前换池。还没收到任何事件时没有可提交的内容，继续等待。
            _ = external_pool_stream_pre_output_hold_deadline(hold_deadline), if !prefix.is_empty() => {
                tracing::info!(
                    request_id = %route.request_id,
                    pool_id = pool.id,
                    pool_name = %pool.name,
                    "external pool pre-output hold window elapsed; committing buffered events and starting keepalive"
                );
                return Ok(last_chunk_at);
            }
            _ = external_pool_stream_idle_deadline(last_chunk_at, stream_idle_timeout) => {
                let seconds = stream_idle_timeout
                    .map(|timeout| timeout.as_secs())
                    .unwrap_or_default();
                tracing::warn!(
                    request_id = %route.request_id,
                    error_id = %route.error_id,
                    pool_id = pool.id,
                    pool_name = %pool.name,
                    idle_timeout_secs = seconds,
                    "external pool stream idled before downstream semantic output"
                );
                return Err(external_output_timeout_error(
                    UpstreamTimeoutKind::Idle,
                    format!(
                        "model endpoint stream idle timeout before semantic output after {} seconds",
                        seconds
                    ),
                    config,
                    outbound_model.clone(),
                    external_shared_first_output_expired(&route.inference_attempt_budget),
                ));
            }
        }
    }
}

pub(crate) fn external_pool_models_url(base_url: &str) -> Result<Url, url::ParseError> {
    let mut base = base_url.trim().trim_end_matches('/').to_string();
    if base_url_ends_with_v1(&base) {
        base.push_str("/models");
    } else {
        base.push_str("/v1/models");
    }
    Url::parse(&base)
}

pub(crate) fn external_pool_messages_url(base_url: &str) -> Result<Url, url::ParseError> {
    let mut base = base_url.trim().trim_end_matches('/').to_string();
    if base_url_ends_with_v1(&base) {
        base.push_str("/messages");
    } else {
        base.push_str("/v1/messages");
    }
    Url::parse(&base)
}

#[allow(clippy::result_large_err)]
fn external_pool_url(
    pool: &ExternalPool,
    _endpoint: &str,
    config: &ExternalPoolsConfig,
) -> Result<Url, ExternalPoolError> {
    let mut url = external_pool_messages_url(&pool.base_url).map_err(|err| ExternalPoolError {
        status: None,
        message: format!("model endpoint URL is invalid: {}", err),
        retryable: true,
        auto_disable_reason: Some("misconfigured_endpoint".to_string()),
        cooldown: Some((
            Duration::from_secs(config.external_pool_protocol_error_cooldown_secs.max(1)),
            "misconfigured_endpoint".to_string(),
        )),
        protocol_error: None,
        raw_upstream_error: None,
    })?;
    if pool.append_beta_query || pool.header_profile.uses_anthropic_header_policy() {
        append_or_replace_query_pair(&mut url, "beta", "true");
    }
    Ok(url)
}

fn base_url_ends_with_v1(base: &str) -> bool {
    Url::parse(base)
        .ok()
        .map(|url| {
            url.path()
                .trim_end_matches('/')
                .rsplit('/')
                .next()
                .is_some_and(|segment| segment.eq_ignore_ascii_case("v1"))
        })
        .unwrap_or_else(|| {
            base.trim_end_matches('/')
                .rsplit('/')
                .next()
                .is_some_and(|segment| segment.eq_ignore_ascii_case("v1"))
        })
}

fn append_or_replace_query_pair(url: &mut Url, name: &str, value: &str) {
    let pairs = url
        .query_pairs()
        .filter(|(key, _)| key != name)
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect::<Vec<_>>();
    url.set_query(None);
    {
        let mut query = url.query_pairs_mut();
        for (key, value) in pairs {
            query.append_pair(&key, &value);
        }
        query.append_pair(name, value);
    }
}

#[allow(clippy::result_large_err)]
fn forward_headers(
    headers: &HeaderMap,
    pool: &ExternalPool,
    request_is_stream: bool,
) -> Result<HeaderMap, ExternalPoolError> {
    let mut out = match pool.header_profile {
        ExternalPoolHeaderProfile::Generic => forward_generic_headers(headers),
        ExternalPoolHeaderProfile::AnthropicPassthrough => {
            forward_anthropic_passthrough_headers(headers, request_is_stream)
        }
        ExternalPoolHeaderProfile::ClaudeCodeMimic => claude_code_mimic_headers(request_is_stream),
    };
    if !out.contains_key(HeaderName::from_static("anthropic-version")) {
        out.insert(
            HeaderName::from_static("anthropic-version"),
            HeaderValue::from_static("2023-06-01"),
        );
    }
    match pool.auth_type {
        ExternalPoolAuthType::Bearer => {
            let key = pool.api_key.as_deref().unwrap_or_default();
            let value = HeaderValue::from_str(&format!("Bearer {}", key)).map_err(|err| {
                ExternalPoolError {
                    status: None,
                    message: format!("model endpoint auth header invalid: {}", err),
                    retryable: true,
                    auto_disable_reason: Some("auth_error".to_string()),
                    cooldown: Some((Duration::from_secs(10), "auth_error".to_string())),
                    protocol_error: None,
                    raw_upstream_error: None,
                }
            })?;
            out.insert(header::AUTHORIZATION, value);
        }
        ExternalPoolAuthType::XApiKey => {
            let key = pool.api_key.as_deref().unwrap_or_default();
            let value = HeaderValue::from_str(key).map_err(|err| ExternalPoolError {
                status: None,
                message: format!("model endpoint x-api-key invalid: {}", err),
                retryable: true,
                auto_disable_reason: Some("auth_error".to_string()),
                cooldown: Some((Duration::from_secs(10), "auth_error".to_string())),
                protocol_error: None,
                raw_upstream_error: None,
            })?;
            out.insert(HeaderName::from_static("x-api-key"), value);
        }
    }
    apply_external_pool_header_overrides(&mut out, &pool.header_overrides);
    Ok(out)
}

fn forward_generic_headers(headers: &HeaderMap) -> HeaderMap {
    let mut out = HeaderMap::new();
    for (name, value) in headers {
        if should_forward_header(name) {
            out.insert(name.clone(), value.clone());
        }
    }
    out
}

fn forward_anthropic_passthrough_headers(
    headers: &HeaderMap,
    request_is_stream: bool,
) -> HeaderMap {
    let mut out = HeaderMap::new();
    for (name, value) in headers {
        if should_forward_anthropic_header(name) {
            out.insert(resolve_anthropic_wire_header_name(name), value.clone());
        }
    }
    for &(name, value) in CLAUDE_CODE_MIMIC_HEADERS {
        if name == "user-agent" {
            continue;
        }
        out.insert(
            HeaderName::from_static(name),
            HeaderValue::from_static(value),
        );
    }
    out.remove(HeaderName::from_static("x-stainless-helper-method"));
    if request_is_stream {
        out.insert(
            HeaderName::from_static("x-stainless-helper-method"),
            HeaderValue::from_static("stream"),
        );
    }
    let user_agent = out
        .get(header::USER_AGENT)
        .and_then(|value| value.to_str().ok())
        .and_then(normalize_official_claude_cli_user_agent);
    match user_agent {
        Some(value) => {
            out.insert(header::USER_AGENT, value);
        }
        None => {
            out.insert(
                header::USER_AGENT,
                HeaderValue::from_static(CLAUDE_CODE_MIMIC_USER_AGENT),
            );
        }
    }
    out
}

fn normalize_official_claude_cli_user_agent(value: &str) -> Option<HeaderValue> {
    let trimmed = value.trim();
    let rest = trimmed.strip_prefix("claude-cli/")?;
    let (version, suffix) = match rest.split_once(' ') {
        Some((version, suffix)) => (version, suffix.trim()),
        None => (rest, ""),
    };
    if version.is_empty()
        || version.len() > 32
        || !version.as_bytes()[0].is_ascii_digit()
        || !version
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
        || (!suffix.is_empty() && suffix != "(external, cli)")
    {
        return None;
    }
    HeaderValue::from_str(trimmed).ok()
}

fn claude_code_mimic_headers(request_is_stream: bool) -> HeaderMap {
    let mut out = HeaderMap::new();
    for &(name, value) in CLAUDE_CODE_MIMIC_HEADERS {
        out.insert(
            HeaderName::from_static(name),
            HeaderValue::from_static(value),
        );
    }
    out.insert(header::ACCEPT, HeaderValue::from_static("application/json"));
    if request_is_stream {
        out.insert(
            HeaderName::from_static("x-stainless-helper-method"),
            HeaderValue::from_static("stream"),
        );
    }
    out.insert(
        HeaderName::from_static("x-client-request-id"),
        HeaderValue::from_str(&uuid::Uuid::new_v4().to_string())
            .unwrap_or_else(|_| HeaderValue::from_static("00000000-0000-4000-8000-000000000000")),
    );
    out.insert(
        HeaderName::from_static("anthropic-beta"),
        HeaderValue::from_static(CLAUDE_CODE_MIMIC_BETA_HEADER),
    );
    out
}

const CLAUDE_CODE_MIMIC_BETA_HEADER: &str = "claude-code-20250219,oauth-2025-04-20,interleaved-thinking-2025-05-14,prompt-caching-scope-2026-01-05,effort-2025-11-24,context-management-2025-06-27,extended-cache-ttl-2025-04-11";
const CLAUDE_CODE_MIMIC_USER_AGENT: &str = "claude-cli/2.1.161 (external, cli)";
const CLAUDE_CODE_MIMIC_HEADERS: &[(&str, &str)] = &[
    ("user-agent", CLAUDE_CODE_MIMIC_USER_AGENT),
    ("x-stainless-lang", "js"),
    ("x-stainless-package-version", "0.94.0"),
    ("x-stainless-os", "Linux"),
    ("x-stainless-arch", "arm64"),
    ("x-stainless-runtime", "node"),
    ("x-stainless-runtime-version", "v24.3.0"),
    ("x-stainless-retry-count", "0"),
    ("x-stainless-timeout", "600"),
    ("x-app", "cli"),
    ("anthropic-dangerous-direct-browser-access", "true"),
];

#[cfg(test)]
#[allow(clippy::result_large_err)]
fn external_pool_outbound_body(
    route: &ExternalRouteRequest,
    pool: &ExternalPool,
) -> Result<Bytes, ExternalPoolError> {
    external_pool_prepare_request(route, pool).map(|prepared| prepared.body)
}

#[cfg(test)]
fn external_pool_matches_body_mode_filter(
    pool: &ExternalPool,
    filter: Option<ExternalPoolRequestBodyMode>,
) -> bool {
    filter.is_none_or(|mode| pool.request_body_mode == mode)
}

fn normalize_external_pool_support_candidates<'a>(
    candidates: impl IntoIterator<Item = &'a str>,
) -> Vec<String> {
    normalize_external_pool_models(candidates, false)
}

fn normalize_external_pool_allowlist_models<'a>(
    models: impl IntoIterator<Item = &'a str>,
) -> Vec<String> {
    normalize_external_pool_models(models, true)
}

fn normalize_external_pool_models<'a>(
    models: impl IntoIterator<Item = &'a str>,
    add_family_alias: bool,
) -> Vec<String> {
    let mut normalized = Vec::new();
    for model in models {
        let Some(model) = normalize_model_id(model) else {
            continue;
        };
        let variants = if add_family_alias {
            external_pool_model_allowlist_variants(&model)
        } else {
            external_pool_model_request_variants(&model)
        };
        for variant in variants {
            if !normalized.iter().any(|existing| existing == &variant) {
                normalized.push(variant);
            }
        }
    }
    normalized
}

/// External pool allowlists are expressed in Claude Code model names, while a
/// resolved route may carry a Kiro model id. Keep this expansion local to
/// external-pool matching so the local credential model-support contract stays
/// exact-only.
fn external_pool_model_request_variants(model: &str) -> Vec<String> {
    external_pool_model_variants(model, false)
}

fn external_pool_model_allowlist_variants(model: &str) -> Vec<String> {
    external_pool_model_variants(model, true)
}

fn external_pool_model_variants(model: &str, add_family_alias: bool) -> Vec<String> {
    let (base, thinking, one_m) = split_external_pool_model_suffix(model);
    let mut variants = vec![model.to_string()];

    let mut add_base_variants = |value: &str| {
        let value = value.trim();
        if value.is_empty() {
            return;
        }
        let official_model = official_claude_model_reference(value);
        let seeds = if let Some(official_model) = official_model.as_deref() {
            expand_claude_supported_model_variants(vec![official_model.to_string()])
        } else {
            Vec::new()
        };
        if seeds.is_empty() {
            push_external_pool_model_variant(
                &mut variants,
                apply_external_pool_model_suffix(value, thinking, one_m),
            );
        } else {
            for seed in seeds {
                push_external_pool_model_variant(
                    &mut variants,
                    apply_external_pool_model_suffix(&seed, thinking, one_m),
                );
                if let Some(short) = seed.strip_prefix("claude-") {
                    push_external_pool_model_variant(
                        &mut variants,
                        apply_external_pool_model_suffix(short, thinking, one_m),
                    );
                }
            }
        }

        // These are compatibility identifiers, not concrete version choices.
        // They let an allowlist expressed as a concrete Claude family accept
        // a Claude Code alias without changing the outbound model id.
        if add_family_alias
            && let Some(family) = official_claude_family(value)
            && is_external_pool_official_claude_model(value)
        {
            push_external_pool_model_variant(
                &mut variants,
                apply_external_pool_model_suffix(family, thinking, one_m),
            );
            let without_claude = value.strip_prefix("claude-").unwrap_or(value);
            push_external_pool_model_variant(
                &mut variants,
                apply_external_pool_model_suffix(without_claude, thinking, one_m),
            );
        }
    };

    // External pools use their own Claude Code mapping rules. This helper only
    // expands protocol spellings (dot/dash, dated/base, thinking and [1m]);
    // it must never select a local Kiro model version.
    add_base_variants(&base);

    variants
}

/// Returns true only for the Claude model shapes that are safe to family-map.
///
/// External-pool allowlists may contain arbitrary provider-specific names. A
/// substring such as `tenant-haiku-model` must therefore remain exact-only;
/// accepting every `claude-*` value here would make a custom name match a
/// different model family through `map_model`.
fn is_external_pool_official_claude_model(model: &str) -> bool {
    let Some(rest) = model.strip_prefix("claude-") else {
        return false;
    };
    let parts = rest.split('-').collect::<Vec<_>>();
    let is_family = |value: &str| matches!(value, "opus" | "sonnet" | "haiku");
    let all_digits = |value: &str| !value.is_empty() && value.chars().all(|ch| ch.is_ascii_digit());
    let valid_version = |value: &str| {
        if let Some((major, minor)) = value.split_once('.') {
            all_digits(major) && all_digits(minor)
        } else {
            all_digits(value)
        }
    };
    let valid_date = |value: &str| is_yyyymmdd(value);

    match parts.as_slice() {
        ["3.5", family] => is_family(family),
        ["3", "5", family] => is_family(family),
        ["3", "5", family, date] => is_family(family) && valid_date(date),
        [family, version] => is_family(family) && valid_version(version),
        [family, major, third] => {
            is_family(family) && all_digits(major) && (all_digits(third) || valid_date(third))
        }
        [family, major, minor, date] => {
            is_family(family) && all_digits(major) && all_digits(minor) && valid_date(date)
        }
        _ => false,
    }
}

fn official_claude_family(model: &str) -> Option<&'static str> {
    let normalized = model.trim().to_ascii_lowercase();
    if !matches!(
        normalized.as_str(),
        "opus" | "opusplan" | "sonnet" | "haiku"
    ) && !is_external_pool_official_claude_model(&normalized)
    {
        return None;
    }
    match normalized.as_str() {
        "opus" | "opusplan" => Some("opus"),
        "sonnet" => Some("sonnet"),
        "haiku" => Some("haiku"),
        _ if normalized.starts_with("claude-opus-") => Some("opus"),
        _ if normalized.starts_with("claude-sonnet-") => Some("sonnet"),
        _ if normalized.starts_with("claude-haiku-") => Some("haiku"),
        _ => None,
    }
}

/// Return a canonical `claude-*` spelling for an official Claude Code model
/// reference, including the short family forms used by pool allowlists.
fn official_claude_model_reference(model: &str) -> Option<String> {
    let normalized = model.trim().to_ascii_lowercase();
    if matches!(
        normalized.as_str(),
        "opus" | "opusplan" | "sonnet" | "haiku"
    ) {
        return Some(format!("claude-{normalized}"));
    }
    if is_external_pool_official_claude_model(&normalized) {
        return Some(normalized);
    }
    let short = normalized
        .strip_prefix("opus-")
        .or_else(|| normalized.strip_prefix("sonnet-"))
        .or_else(|| normalized.strip_prefix("haiku-"))?;
    let family = normalized.split('-').next()?;
    let candidate = format!("claude-{family}-{short}");
    is_external_pool_official_claude_model(&candidate).then_some(candidate)
}

fn is_yyyymmdd(value: &str) -> bool {
    value.len() == 8 && value.chars().all(|ch| ch.is_ascii_digit())
}

fn split_external_pool_model_suffix(model: &str) -> (String, bool, bool) {
    let mut base = model;
    let one_m = base.strip_suffix("[1m]").is_some();
    if one_m {
        base = base.strip_suffix("[1m]").unwrap_or(base);
    }
    let thinking = base.strip_suffix("-thinking").is_some();
    if thinking {
        base = base.strip_suffix("-thinking").unwrap_or(base);
    }
    (base.to_string(), thinking, one_m)
}

fn apply_external_pool_model_suffix(base: &str, thinking: bool, one_m: bool) -> String {
    let mut model = base.to_string();
    if thinking {
        model.push_str("-thinking");
    }
    if one_m {
        model.push_str("[1m]");
    }
    model
}

fn push_external_pool_model_variant(variants: &mut Vec<String>, model: String) {
    if model.is_empty() || variants.iter().any(|existing| existing == &model) {
        return;
    }
    variants.push(model);
}

thread_local! {
    static MODEL_FILTER_LIST_CACHE: std::cell::RefCell<ModelFilterListCache> =
        std::cell::RefCell::new(ModelFilterListCache::default());
}

/// 每线程最多缓存多少份不同的 `supportedModels` 列表；超过就整体重建（列表种类通常个位数）。
const MODEL_FILTER_LIST_CACHE_MAX_LISTS: usize = 128;

#[derive(Default)]
struct ModelFilterListCache {
    /// 上一次命中的列表：连续扫描的账号大多共用同一份，先比它省去哈希。
    last: Option<std::rc::Rc<ExpandedModelFilterList>>,
    lists: HashMap<u64, Vec<std::rc::Rc<ExpandedModelFilterList>>>,
}

struct ExpandedModelFilterList {
    models: Vec<String>,
    variants: HashSet<String>,
}

impl ModelFilterListCache {
    fn expanded(&mut self, models: &[String]) -> std::rc::Rc<ExpandedModelFilterList> {
        if let Some(last) = self.last.as_ref().filter(|last| last.models == models) {
            return last.clone();
        }
        let key = {
            use std::hash::{Hash, Hasher};
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            models.hash(&mut hasher);
            hasher.finish()
        };
        let cached = self
            .lists
            .get(&key)
            .and_then(|bucket| bucket.iter().find(|list| list.models == models))
            .cloned();
        let list = cached.unwrap_or_else(|| {
            if self.lists.len() >= MODEL_FILTER_LIST_CACHE_MAX_LISTS {
                self.lists.clear();
            }
            let list = std::rc::Rc::new(ExpandedModelFilterList {
                models: models.to_vec(),
                variants: normalize_external_pool_allowlist_models(
                    models.iter().map(String::as_str),
                )
                .into_iter()
                .collect(),
            });
            self.lists.entry(key).or_default().push(list.clone());
            list
        });
        self.last = Some(list.clone());
        list
    }
}

fn external_pool_model_filter_allows(
    mode: crate::model::model_support::ModelFilterMode,
    models: &[String],
    candidates: Option<&[String]>,
    mapping_mode: ExternalPoolModelMappingMode,
    mapping_rules: &[ModelMappingRule],
    normalize_dots: bool,
) -> bool {
    use crate::model::model_support::ModelFilterMode;
    let listed = MODEL_FILTER_LIST_CACHE.with(|cache| cache.borrow_mut().expanded(models));
    if listed.variants.is_empty() {
        return true;
    }
    let Some(candidates) = candidates else {
        return mode == ModelFilterMode::Denylist;
    };
    let matches = |values: &[String]| {
        values
            .iter()
            .any(|candidate| listed.variants.contains(candidate))
    };
    let matched = matches(candidates);
    if mode == ModelFilterMode::Allowlist {
        return matched;
    }
    if matched {
        return false;
    }
    // 仅黑名单检查映射目标，保留旧白名单对请求模型的解释。
    !candidates.iter().any(|candidate| {
        process_model(
            ModelProcessingInput {
                original_model: Some(candidate),
                processed_model: Some(candidate),
            },
            ModelProcessingConfig {
                mode: mapping_mode.processing_mode(),
                rules: mapping_rules,
                require_mapping_match: false,
                fallback_transform: normalize_dots
                    .then_some(model_pipeline::normalize_outbound_model as fn(&str) -> String),
            },
        )
        .is_ok_and(|result| {
            matches(&normalize_external_pool_support_candidates([result
                .model
                .as_str()]))
        })
    })
}

fn external_pool_resolved_model_allowed(pool: &ExternalPool, route: &ExternalRouteRequest) -> bool {
    if model_pipeline::required_mapping_misses(route, pool) {
        return false;
    }
    if pool.model_filter_mode != crate::model::model_support::ModelFilterMode::Denylist {
        return true;
    }
    let candidates = normalize_external_pool_support_candidates(route.upstream_model.as_deref());
    external_pool_matches_supported_models_normalized(pool, Some(&candidates))
}

fn external_pool_matches_supported_models_normalized(
    pool: &ExternalPool,
    model_candidates: Option<&[String]>,
) -> bool {
    external_pool_model_filter_allows(
        pool.model_filter_mode,
        &pool.supported_models,
        model_candidates,
        pool.model_mapping_mode,
        &pool.model_mapping_rules,
        pool.normalize_model_version_dots,
    )
}

fn external_pool_route_policy_allows(
    mode: ExternalPoolRouteMode,
    rules: &[String],
    endpoint: Option<&str>,
) -> bool {
    let Some(endpoint) = endpoint else {
        return true;
    };
    match mode {
        ExternalPoolRouteMode::AllowAll => true,
        ExternalPoolRouteMode::AllowList => {
            rules.iter().any(|rule| route_rule_matches(rule, endpoint))
        }
        ExternalPoolRouteMode::DenyList => {
            !rules.iter().any(|rule| route_rule_matches(rule, endpoint))
        }
    }
}

fn external_pool_route_allowed(pool: &ExternalPool, endpoint: Option<&str>) -> bool {
    external_pool_route_policy_allows(pool.route_mode, &pool.route_rules, endpoint)
}

fn external_pool_eligibility_route_allowed(
    pool: &ExternalPoolEligibility,
    endpoint: Option<&str>,
) -> bool {
    external_pool_route_policy_allows(pool.route_mode, &pool.route_rules, endpoint)
}

fn preflight_mapping_matches(
    mode: ExternalPoolModelMappingMode,
    rules: &[ModelMappingRule],
    candidates: Option<&[String]>,
    processed: Option<&str>,
) -> bool {
    // Before parsing, the processed model may still change. Only rule out
    // the pool if no active rule could match. Dispatch checks the actual model.
    let source = if mode == ExternalPoolModelMappingMode::ProcessedMapping {
        let Some(processed) = processed.map(str::trim).filter(|model| !model.is_empty()) else {
            return rules.iter().any(|rule| {
                rule.enabled && !rule.source.trim().is_empty() && !rule.target.trim().is_empty()
            });
        };
        processed
    } else {
        let Some(original) = candidates.and_then(|values| values.first()) else {
            return true;
        };
        original
    };
    crate::model::model_processing::model_mapping_target(rules, source).is_some()
}

fn external_pool_eligibility_matches_supported_models(
    pool: &ExternalPoolEligibility,
    model_candidates: Option<&[String]>,
    processed: Option<&str>,
) -> bool {
    if pool.requires_mapping
        && !preflight_mapping_matches(
            pool.model_mapping_mode,
            &pool.model_mapping_rules,
            model_candidates,
            processed,
        )
    {
        return false;
    }
    external_pool_model_filter_allows(
        pool.model_filter_mode,
        &pool.supported_models,
        model_candidates,
        pool.model_mapping_mode,
        &pool.model_mapping_rules,
        pool.normalize_model_version_dots,
    )
}

fn deterministic_duration_jitter(base: Duration, percent: u8, seed: u64) -> Duration {
    let percent = percent.min(50) as u128;
    if percent == 0 {
        return base.max(Duration::from_millis(1));
    }
    let base_millis = base.as_millis().max(1);
    let spread = (base_millis.saturating_mul(percent) / 100).max(1);
    let slots = spread.saturating_mul(2).saturating_add(1);
    let mixed = seed
        .wrapping_add(0x9e37_79b9_7f4a_7c15)
        .wrapping_mul(0xbf58_476d_1ce4_e5b9)
        ^ seed.rotate_left(27);
    let offset = (mixed as u128 % slots) as i128 - spread as i128;
    let jittered = (base_millis as i128 + offset).max(1) as u128;
    Duration::from_millis(jittered.min(u64::MAX as u128) as u64)
}

fn external_release_retry_delay(failures: u32, intent: &ExternalPoolReleaseIntent) -> Duration {
    let multiplier = 1u32
        .checked_shl(failures.saturating_sub(1).min(16))
        .unwrap_or(u32::MAX);
    let base = EXTERNAL_POOL_QUEUE_REDIS_RETRY_DELAY
        .saturating_mul(multiplier)
        .min(EXTERNAL_POOL_RELEASE_RETRY_MAX_DELAY);
    let seed = intent.pool_id
        ^ ((intent.lease_id.len() as u64) << 32)
        ^ u64::from(failures)
        ^ match intent.release_kind {
            ExternalPoolLeaseReleaseKind::Pending => 0x5045_4e44_494e_47,
            ExternalPoolLeaseReleaseKind::Confirmed => 0x434f_4e46_4952_4d,
        };
    deterministic_duration_jitter(base, 10, seed)
}

fn external_release_system_retry_delay(failures: u32) -> Duration {
    let multiplier = 1u32
        .checked_shl(failures.saturating_sub(1).min(16))
        .unwrap_or(u32::MAX);
    EXTERNAL_POOL_QUEUE_REDIS_RETRY_DELAY
        .saturating_mul(multiplier)
        .min(EXTERNAL_POOL_RELEASE_RETRY_MAX_DELAY)
}

#[cfg(test)]
fn external_pool_matches_supported_models(
    pool: &ExternalPool,
    model_candidates: Option<&[Option<&str>]>,
) -> bool {
    if pool.supported_models.is_empty() {
        return true;
    }
    let Some(model_candidates) = model_candidates else {
        return external_pool_matches_supported_models_normalized(pool, None);
    };
    let normalized =
        normalize_external_pool_support_candidates(model_candidates.iter().flatten().copied());
    external_pool_matches_supported_models_normalized(pool, Some(&normalized))
}

fn normalize_external_pool_model_cooldown_key_model(model: &str) -> Option<String> {
    let normalized = model.trim().to_ascii_lowercase();
    (!normalized.is_empty()).then_some(normalized)
}

fn external_pool_model_cooldown_key(pool_id: u64, normalized_model: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(normalized_model.as_bytes());
    let digest = hasher.finalize();
    format!("external_pool:{}:model_cooldown:{:x}", pool_id, digest)
}

fn external_pool_cooldown_keys(pool_id: u64, models: &[String]) -> Vec<String> {
    let mut keys = Vec::with_capacity(models.len().saturating_add(1));
    keys.push(format!("external_pool:{}:cooldown", pool_id));
    keys.extend(
        models
            .iter()
            .map(|model| external_pool_model_cooldown_key(pool_id, model)),
    );
    keys
}

fn external_pool_transient_failure_key(pool_id: u64) -> String {
    format!("external_pool:{}:transient_failures", pool_id)
}

fn external_pool_transient_failure_reason_key(pool_id: u64, reason: &str) -> String {
    let normalized = reason
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
                ch
            } else {
                '_'
            }
        })
        .take(64)
        .collect::<String>();
    let reason = if normalized.is_empty() {
        "unknown"
    } else {
        normalized.as_str()
    };
    format!("external_pool:{pool_id}:transient_failures:{reason}")
}

fn decode_pool_runtime_snapshot(
    pool_id: u64,
    models: &[String],
    cooldown_keys: &[String],
    coordinator: ExternalPoolCoordinatorSnapshot,
) -> anyhow::Result<PoolRuntimeSnapshot> {
    if coordinator.cooldown_values.len() != cooldown_keys.len()
        || coordinator.cooldown_ttls.len() != cooldown_keys.len()
    {
        anyhow::bail!("Redis returned an incomplete external pool coordinator snapshot");
    }

    let mut snapshot = PoolRuntimeSnapshot {
        in_flight: coordinator.capacity.pool_in_flight_requests,
        global_in_flight: coordinator.capacity.global_in_flight_requests,
        transient_failure_streak: coordinator.transient_failure_streak,
        transient_failure_ttl: coordinator.transient_failure_ttl,
        quality: coordinator.quality,
        ..PoolRuntimeSnapshot::default()
    };
    if let Some(raw) = coordinator
        .cooldown_values
        .first()
        .and_then(Option::as_deref)
    {
        let cooldown = serde_json::from_str::<ExternalPoolCooldownState>(raw).map_err(|err| {
            anyhow::anyhow!("invalid external pool cooldown for pool {pool_id}: {err}")
        })?;
        let remaining = coordinator
            .cooldown_ttls
            .first()
            .and_then(|remaining| *remaining)
            .ok_or_else(|| {
                anyhow::anyhow!("external pool cooldown for pool {pool_id} is missing a Redis TTL")
            })?;
        snapshot.pool_cooldown_remaining_secs =
            remaining.as_millis().saturating_add(999) as u64 / 1_000;
        snapshot.pool_cooldown_remaining_secs = snapshot.pool_cooldown_remaining_secs.max(1);
        snapshot.pool_cooldown_reason = cooldown.reason;
    }

    if snapshot.pool_cooldown_remaining_secs == 0 {
        for (((model, _key), raw), remaining) in models
            .iter()
            .zip(cooldown_keys.iter().skip(1))
            .zip(coordinator.cooldown_values.iter().skip(1))
            .zip(coordinator.cooldown_ttls.iter().skip(1))
        {
            let Some(raw) = raw.as_deref() else {
                continue;
            };
            let cooldown =
                serde_json::from_str::<ExternalPoolCooldownState>(raw).map_err(|err| {
                anyhow::anyhow!(
                    "invalid external pool model cooldown for pool {pool_id}, model {model}: {err}"
                )
                })?;
            let remaining = remaining.ok_or_else(|| {
                anyhow::anyhow!(
                    "external pool model cooldown for pool {pool_id}, model {model} is missing a Redis TTL"
                )
            })?;
            let remaining_secs = (remaining.as_millis().saturating_add(999) / 1_000).max(1) as u64;
            if snapshot
                .model_cooldown
                .as_ref()
                .map(|(selected_secs, _)| remaining_secs < *selected_secs)
                .unwrap_or(true)
            {
                snapshot.model_cooldown = Some((remaining_secs, cooldown.reason));
            }
        }
    }
    Ok(snapshot)
}

#[allow(clippy::result_large_err)]
fn external_pool_prepare_request(
    route: &ExternalRouteRequest,
    pool: &ExternalPool,
) -> Result<body_pipeline::PreparedExternalRequest, ExternalPoolError> {
    body_pipeline::prepare_request(route, pool)
}

pub fn normalize_external_pool_model_mapping_rules(
    rules: Vec<ModelMappingRule>,
) -> Vec<ModelMappingRule> {
    model_pipeline::normalize_mapping_rules(rules)
}

#[cfg(test)]
fn normalize_external_pool_outbound_model(model: &str) -> String {
    model_pipeline::normalize_outbound_model(model)
}

fn normalize_external_pool_thinking_value(value: &mut serde_json::Value) -> bool {
    let Some(thinking) = value
        .get_mut("thinking")
        .and_then(|value| value.as_object_mut())
    else {
        return false;
    };
    let thinking_type = thinking
        .get("type")
        .and_then(|value| value.as_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if !matches!(thinking_type.as_str(), "adaptive" | "disabled") {
        return false;
    }
    thinking.remove("budget_tokens").is_some()
}

const EXTERNAL_POOL_HEADER_OVERRIDE_MAX_ENTRIES: usize = 64;
const EXTERNAL_POOL_HEADER_OVERRIDE_MAX_NAME_LEN: usize = 200;
const EXTERNAL_POOL_HEADER_OVERRIDE_MAX_VALUE_LEN: usize = 8192;

pub fn normalize_external_pool_header_overrides(
    raw: HashMap<String, String>,
) -> anyhow::Result<HashMap<String, String>> {
    if raw.len() > EXTERNAL_POOL_HEADER_OVERRIDE_MAX_ENTRIES {
        anyhow::bail!(
            "header_overrides cannot contain more than {} entries",
            EXTERNAL_POOL_HEADER_OVERRIDE_MAX_ENTRIES
        );
    }
    let mut out = HashMap::new();
    for (name, value) in raw {
        let name = name.trim().to_ascii_lowercase();
        let value = value.trim().to_string();
        if name.is_empty() && value.is_empty() {
            continue;
        }
        if name.is_empty() {
            anyhow::bail!("header override name cannot be empty");
        }
        if value.is_empty() {
            continue;
        }
        if name.len() > EXTERNAL_POOL_HEADER_OVERRIDE_MAX_NAME_LEN {
            anyhow::bail!("header override name is too long: {}", name);
        }
        if value.len() > EXTERNAL_POOL_HEADER_OVERRIDE_MAX_VALUE_LEN {
            anyhow::bail!("header override value is too long: {}", name);
        }
        if external_pool_header_override_blocked(&name) {
            anyhow::bail!(
                "header override is not allowed for sensitive header: {}",
                name
            );
        }
        HeaderName::from_bytes(name.as_bytes())
            .map_err(|err| anyhow::anyhow!("header override name is invalid: {err}"))?;
        HeaderValue::from_str(&value)
            .map_err(|err| anyhow::anyhow!("header override value is invalid for {name}: {err}"))?;
        out.insert(name, value);
    }
    Ok(out)
}

fn apply_external_pool_header_overrides(
    headers: &mut HeaderMap,
    overrides: &HashMap<String, String>,
) {
    for (name, value) in overrides {
        if external_pool_header_override_blocked(name) {
            continue;
        }
        let Ok(header_name) = HeaderName::from_bytes(name.as_bytes()) else {
            continue;
        };
        let Ok(header_value) = HeaderValue::from_str(value) else {
            continue;
        };
        headers.remove(&header_name);
        headers.insert(header_name, header_value);
    }
}

fn is_sensitive_forward_header(lower: &str) -> bool {
    matches!(
        lower,
        "forwarded"
            | "via"
            | "x-real-ip"
            | "x-client-ip"
            | "true-client-ip"
            | "cf-connecting-ip"
            | "cf-ray"
            | "x-original-forwarded-for"
            | "x-proxyuser-ip"
            | "origin"
            | "referer"
            | "accept-language"
            | "dnt"
            | "upgrade-insecure-requests"
            | "priority"
    ) || lower.starts_with("x-forwarded-")
        || lower.starts_with("proxy-")
        || lower.starts_with("x-envoy-")
        || lower.starts_with("cf-")
        || lower.starts_with("sec-")
        || lower.starts_with("x-kiro-")
        || lower.starts_with("x-slot-")
        || lower.starts_with("x-internal-")
        || lower.starts_with("x-stainless-")
        || lower.starts_with("x-amz-")
        || lower.starts_with("x-goog-")
}

fn external_pool_header_override_blocked(lower: &str) -> bool {
    matches!(
        lower,
        "host"
            | "content-length"
            | "content-type"
            | "transfer-encoding"
            | "connection"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "proxy-connection"
            | "te"
            | "trailer"
            | "upgrade"
            | "authorization"
            | "x-api-key"
            | "x-goog-api-key"
            | "cookie"
            | "accept-encoding"
            | "sec-websocket-key"
            | "sec-websocket-version"
            | "sec-websocket-extensions"
            | "sec-websocket-protocol"
            | "sec-websocket-accept"
            | "session_id"
            | "conversation_id"
            | "x-kiro-user-id"
            | "x-kiro-group-id"
            | "x-kiro-session-id"
            | "x-codex-turn-state"
            | "x-codex-turn-metadata"
            | "chatgpt-account-id"
            | "x-claude-code-session-id"
            | "x-client-request-id"
            | "x-grok-conv-id"
    ) || is_sensitive_forward_header(lower)
}

fn should_forward_header(name: &HeaderName) -> bool {
    let lower = name.as_str().to_ascii_lowercase();
    lower != "user-agent"
        && !is_sensitive_forward_header(&lower)
        && !matches!(
            lower.as_str(),
            "host"
                | "connection"
                | "content-length"
                | "transfer-encoding"
                | "keep-alive"
                | "proxy-authenticate"
                | "proxy-authorization"
                | "te"
                | "trailer"
                | "upgrade"
                | "authorization"
                | "x-api-key"
                | "x-kiro-user-id"
                | "x-kiro-group-id"
                | "x-kiro-session-id"
                | "x-goog-api-key"
                | "cookie"
                | "accept-encoding"
        )
}

fn should_forward_anthropic_header(name: &HeaderName) -> bool {
    let lower = name.as_str().to_ascii_lowercase();
    !is_sensitive_forward_header(&lower)
        && matches!(
            lower.as_str(),
            "accept"
                | "anthropic-version"
                | "anthropic-beta"
                | "user-agent"
                | "content-type"
                | "x-claude-code-session-id"
                | "x-client-request-id"
        )
}

fn resolve_anthropic_wire_header_name(name: &HeaderName) -> HeaderName {
    match name.as_str().to_ascii_lowercase().as_str() {
        "x-stainless-retry-count" => HeaderName::from_static("x-stainless-retry-count"),
        "x-stainless-timeout" => HeaderName::from_static("x-stainless-timeout"),
        "x-stainless-lang" => HeaderName::from_static("x-stainless-lang"),
        "x-stainless-package-version" => HeaderName::from_static("x-stainless-package-version"),
        "x-stainless-os" => HeaderName::from_static("x-stainless-os"),
        "x-stainless-arch" => HeaderName::from_static("x-stainless-arch"),
        "x-stainless-runtime" => HeaderName::from_static("x-stainless-runtime"),
        "x-stainless-runtime-version" => HeaderName::from_static("x-stainless-runtime-version"),
        "x-stainless-helper-method" => HeaderName::from_static("x-stainless-helper-method"),
        "anthropic-dangerous-direct-browser-access" => {
            HeaderName::from_static("anthropic-dangerous-direct-browser-access")
        }
        "anthropic-version" => HeaderName::from_static("anthropic-version"),
        "anthropic-beta" => HeaderName::from_static("anthropic-beta"),
        "x-app" => HeaderName::from_static("x-app"),
        "x-claude-code-session-id" => HeaderName::from_static("x-claude-code-session-id"),
        "x-client-request-id" => HeaderName::from_static("x-client-request-id"),
        "content-type" => header::CONTENT_TYPE,
        "user-agent" => header::USER_AGENT,
        "accept" => header::ACCEPT,
        "accept-language" => HeaderName::from_static("accept-language"),
        "sec-fetch-mode" => HeaderName::from_static("sec-fetch-mode"),
        _ => name.clone(),
    }
}

fn sanitize_anthropic_body_for_beta_header(body: &Bytes, headers: &HeaderMap) -> Bytes {
    const CONTEXT_MANAGEMENT_BETA: &str = "context-management-2025-06-27";
    let beta = headers
        .get(HeaderName::from_static("anthropic-beta"))
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    if beta
        .split(',')
        .any(|token| token.trim() == CONTEXT_MANAGEMENT_BETA)
    {
        return body.clone();
    }
    let Ok(mut value) = serde_json::from_slice::<serde_json::Value>(body) else {
        return body.clone();
    };
    let Some(object) = value.as_object_mut() else {
        return body.clone();
    };
    if object.remove("context_management").is_none() {
        return body.clone();
    }
    serde_json::to_vec(&value)
        .map(Bytes::from)
        .unwrap_or_else(|_| body.clone())
}

fn sync_claude_code_session_header(headers: &mut HeaderMap, body: &[u8]) {
    let session_header = HeaderName::from_static("x-claude-code-session-id");
    if !headers.contains_key(&session_header) {
        return;
    }
    let Some(session_id) = extract_metadata_session_id_from_body(body) else {
        return;
    };
    let Ok(value) = HeaderValue::from_str(&session_id) else {
        return;
    };
    headers.insert(session_header, value);
}

fn extract_metadata_session_id_from_body(body: &[u8]) -> Option<String> {
    let value = serde_json::from_slice::<serde_json::Value>(body).ok()?;
    let user_id = value
        .get("metadata")
        .and_then(|metadata| metadata.get("user_id"))
        .and_then(|user_id| user_id.as_str())?;
    extract_session_id_from_metadata_user_id(user_id)
}

fn extract_session_id_from_metadata_user_id(user_id: &str) -> Option<String> {
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(user_id) {
        if let Some(session_id) = value.get("session_id").and_then(|value| value.as_str()) {
            if uuid::Uuid::parse_str(session_id).is_ok() {
                return Some(session_id.to_string());
            }
        }
    }
    let pos = user_id.find("session_")?;
    let session = user_id.get(pos + "session_".len()..)?;
    let uuid = session.get(..36)?;
    uuid::Uuid::parse_str(uuid).ok()?;
    Some(uuid.to_string())
}

/// Response headers relayed from an external pool upstream.
///
/// This is an allowlist: provider-specific headers (`server`, `cf-ray`, `x-amzn-*`, upstream
/// request ids, organization ids, ...) would fingerprint the serving channel, so only the content
/// headers needed to read the body and the standard Anthropic retry / rate-limit headers pass.
/// Request ids are always replaced with this proxy's own ids afterwards.
fn should_forward_response_header(name: &HeaderName) -> bool {
    let lower = name.as_str().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "content-type" | "content-encoding" | "cache-control" | "retry-after" | "x-should-retry"
    ) || lower.starts_with("anthropic-ratelimit-")
}

fn success_response_headers_look_like_html(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(|value| value.to_ascii_lowercase().contains("text/html"))
        .unwrap_or(false)
}

fn response_headers_look_like_sse(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(|value| {
            value
                .to_ascii_lowercase()
                .split(';')
                .next()
                .is_some_and(|content_type| content_type.trim() == "text/event-stream")
        })
        .unwrap_or(false)
}

fn success_response_looks_like_html(headers: &HeaderMap, body: &[u8]) -> bool {
    if success_response_headers_look_like_html(headers) {
        return true;
    }
    let trimmed = body
        .iter()
        .copied()
        .skip_while(|byte| byte.is_ascii_whitespace())
        .take(64)
        .collect::<Vec<_>>();
    let prefix = String::from_utf8_lossy(&trimmed).to_ascii_lowercase();
    prefix.starts_with("<!doctype html") || prefix.starts_with("<html")
}

fn success_response_looks_like_error_body(value: &serde_json::Value) -> bool {
    value
        .get("type")
        .and_then(|value| value.as_str())
        .is_some_and(|value| value == "error")
        || value.get("error").is_some_and(|error| {
            error.is_object()
                && (error.get("message").is_some()
                    || error
                        .get("type")
                        .and_then(|value| value.as_str())
                        .is_some_and(|value| value.ends_with("_error")))
        })
}

fn sanitized_external_network_error(context: &str, err: &reqwest::Error) -> String {
    let kind = if err.is_timeout() {
        "timeout"
    } else if err.is_connect() {
        "connection error"
    } else if err.is_body() {
        "body error"
    } else if err.is_decode() {
        "decode error"
    } else if err.is_request() {
        "request error"
    } else {
        "network error"
    };
    format!("{context}: {kind}")
}

fn success_error_body_protocol_error(
    _body: &Bytes,
    config: &ExternalPoolsConfig,
) -> ExternalPoolError {
    ExternalPoolError {
        status: Some(StatusCode::OK),
        message: "model endpoint returned an error envelope with a success status".to_string(),
        retryable: true,
        auto_disable_reason: None,
        cooldown: Some((
            Duration::from_secs(config.external_pool_server_error_cooldown_secs.max(1)),
            "server_error".to_string(),
        )),
        protocol_error: Some(EXTERNAL_SUCCESS_ERROR_ENVELOPE),
        raw_upstream_error: None,
    }
}

fn external_protocol_contamination_error(config: &ExternalPoolsConfig) -> ExternalPoolError {
    ExternalPoolError {
        status: Some(StatusCode::OK),
        message: RESPONSE_PROTOCOL_CONTAMINATION_DETAIL.to_string(),
        retryable: true,
        auto_disable_reason: None,
        cooldown: Some((
            Duration::from_secs(config.external_pool_protocol_error_cooldown_secs.max(1)),
            "protocol_contamination".to_string(),
        )),
        protocol_error: None,
        raw_upstream_error: None,
    }
}

fn success_protocol_error(
    headers: &HeaderMap,
    _body: Option<&Bytes>,
    config: &ExternalPoolsConfig,
    context: &str,
) -> ExternalPoolError {
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(str::to_ascii_lowercase);
    let content_type_class = match content_type.as_deref() {
        Some(value) if value.contains("application/json") => "json",
        Some(value) if value.contains("text/event-stream") => "event_stream",
        Some(value) if value.contains("text/html") => "html",
        Some(_) => "other",
        None => "missing_or_invalid",
    };
    let message = format!("{context}; content_type_class={content_type_class}");
    ExternalPoolError {
        status: Some(StatusCode::OK),
        message,
        retryable: true,
        auto_disable_reason: Some("misconfigured_endpoint".to_string()),
        cooldown: Some((
            Duration::from_secs(config.external_pool_protocol_error_cooldown_secs.max(1)),
            "misconfigured_endpoint".to_string(),
        )),
        protocol_error: Some("unexpected_response_shape"),
        raw_upstream_error: None,
    }
}

fn apply_forwarded_response_headers(
    builder: &mut axum::http::response::Builder,
    headers: &HeaderMap,
    request_id: &str,
) {
    let Some(out) = builder.headers_mut() else {
        return;
    };
    for (name, value) in headers {
        if should_forward_response_header(name) {
            out.insert(name.clone(), value.clone());
        }
    }
    envelope::insert_request_id_headers(out, request_id);
}

fn disable_proxy_buffering_for_stream_response(builder: &mut axum::http::response::Builder) {
    let Some(out) = builder.headers_mut() else {
        return;
    };
    out.insert(
        HeaderName::from_static("x-accel-buffering"),
        HeaderValue::from_static("no"),
    );
}

fn external_final_error_from_error(
    pool: Option<&ExternalPool>,
    attempts: Vec<ExternalPoolAttempt>,
    err: &ExternalPoolError,
    error_id: &str,
) -> ExternalPoolFinalError {
    ExternalPoolFinalError {
        gateway_retry_stop: (err.status == Some(StatusCode::SERVICE_UNAVAILABLE)
            && err.protocol_error == Some(EXTERNAL_UPSTREAM_RETRY_VETO_REASON))
        .then_some(envelope::GatewayRetryStop::Route),
        retry_after_secs: err.cooldown.as_ref().and_then(|(duration, reason)| {
            (*reason == "rate_limit" || err.status == Some(StatusCode::TOO_MANY_REQUESTS))
                .then_some(
                    duration
                        .as_secs()
                        .clamp(1, EXTERNAL_POOL_RETRY_AFTER_MAX_SECS),
                )
        }),
        status: err.status.unwrap_or(StatusCode::BAD_GATEWAY),
        response_error_type: anthropic_error_type_for_external_error(err).to_string(),
        route_error_type: error_type_for_external_error(err),
        message: err.message.clone(),
        error_id: error_id.to_string(),
        retryable: err.retryable,
        attempts,
        pool_id: pool.map(|pool| pool.id),
        pool_name: pool.map(|pool| pool.name.clone()),
    }
}

fn external_public_error_from_parts(
    status: StatusCode,
    route_error_type: &str,
    retryable: bool,
    message: &str,
    error_id: &str,
) -> UsagePublicError {
    let final_error = ExternalPoolFinalError {
        gateway_retry_stop: None,
        retry_after_secs: None,
        status,
        response_error_type: "api_error".to_string(),
        route_error_type: route_error_type.to_string(),
        message: message.to_string(),
        error_id: error_id.to_string(),
        retryable,
        attempts: Vec::new(),
        pool_id: None,
        pool_name: None,
    };
    final_error.public_error()
}

fn external_stream_public_error(error_type: &str, error_id: &str) -> UsagePublicError {
    let message = match error_type {
        "invalid_request_error" => envelope::PUBLIC_INVALID_REQUEST_MESSAGE,
        "rate_limit_error" => envelope::PUBLIC_RATE_LIMIT_MESSAGE,
        _ => envelope::PUBLIC_TEMPORARY_FAILURE_MESSAGE,
    };
    UsagePublicError {
        status_code: StatusCode::OK.as_u16(),
        error_type: error_type.to_string(),
        message: envelope::public_message_with_error_id(message, error_id),
    }
}

fn external_capacity_error(reason: PoolCapacityWaitReason) -> (&'static str, &'static str) {
    match reason {
        PoolCapacityWaitReason::Full => ("external_pool_capacity_full", "Request capacity is full"),
        PoolCapacityWaitReason::Cooldown => (
            "external_pool_cooldown",
            "Request capacity is temporarily cooling down",
        ),
        PoolCapacityWaitReason::ModelUnavailable => (
            "model_unavailable",
            "External fallback model is temporarily unavailable",
        ),
        PoolCapacityWaitReason::CoordinatorUnavailable => (
            "external_pool_coordinator_unavailable",
            "Request capacity coordinator is temporarily unavailable",
        ),
    }
}

fn external_capacity_final_error(
    status: StatusCode,
    code: &str,
    message: impl Into<String>,
    error_id: &str,
) -> ExternalPoolFinalError {
    let retryable = code != "external_pool_deadline_exceeded";
    ExternalPoolFinalError {
        gateway_retry_stop: None,
        retry_after_secs: None,
        status,
        response_error_type: code.to_string(),
        route_error_type: code.to_string(),
        message: message.into(),
        error_id: error_id.to_string(),
        retryable,
        attempts: Vec::new(),
        pool_id: None,
        pool_name: None,
    }
}

fn should_defer_synthetic_capacity_error_to_last_pool_error(err: &ExternalPoolFinalError) -> bool {
    err.pool_id.is_none()
        && matches!(
            err.route_error_type.as_str(),
            "external_pool_capacity_full"
                | "external_pool_queue_full"
                | "external_pool_wait_timeout"
                | "external_pool_cooldown"
                | "external_pool_coordinator_unavailable"
                | "model_unavailable"
        )
}

fn compact_usage_error_message(message: &str) -> (String, bool) {
    if message.len() <= MAX_RECORDED_EXTERNAL_ERROR_MESSAGE_BYTES {
        return (message.to_string(), false);
    }
    let mut out = String::with_capacity(MAX_RECORDED_EXTERNAL_ERROR_MESSAGE_BYTES + 3);
    for ch in message.chars() {
        if out.len() + ch.len_utf8() > MAX_RECORDED_EXTERNAL_ERROR_MESSAGE_BYTES {
            out.push_str("...");
            return (out, true);
        }
        out.push(ch);
    }
    (out, false)
}

fn external_error_record_message(err: &ExternalPoolError) -> (String, bool) {
    compact_usage_error_message(&err.message)
}

fn metadata_insert(
    map: &mut serde_json::Map<String, serde_json::Value>,
    key: &'static str,
    value: impl Into<serde_json::Value>,
) {
    map.insert(key.to_string(), value.into());
}

fn external_error_diagnostics(
    route: &ExternalRouteRequest,
    err: &ExternalPoolError,
    response_error_type: &str,
    message_truncated: bool,
) -> UsageErrorDiagnostics {
    let mut metadata = serde_json::Map::new();
    metadata_insert(&mut metadata, "responseErrorType", response_error_type);
    metadata_insert(&mut metadata, "retryable", err.retryable);
    if let Some(reason) = err.auto_disable_reason.as_deref() {
        metadata_insert(&mut metadata, "autoDisableReason", reason);
    }
    if let Some((duration, reason)) = err.cooldown.as_ref() {
        if reason == "model_unavailable" || should_mark_external_pool_hard_cooldown(reason) {
            metadata_insert(&mut metadata, "cooldownReason", reason.as_str());
            if !duration.is_zero() {
                metadata_insert(
                    &mut metadata,
                    "cooldownMs",
                    serde_json::Value::from(duration.as_millis() as u64),
                );
            }
        } else if should_record_external_pool_soft_failure(reason) {
            metadata_insert(&mut metadata, "softFailureReason", reason.as_str());
            metadata_insert(
                &mut metadata,
                "softFailureWindowSecs",
                EXTERNAL_POOL_TRANSIENT_FAILURE_WINDOW_SECS as u64,
            );
        }
    }
    if message_truncated {
        metadata_insert(&mut metadata, "messageTruncated", true);
    }
    if let Some(protocol_error) = err.protocol_error {
        metadata_insert(&mut metadata, "protocolError", protocol_error);
    }
    if err.protocol_error == Some("stream_pre_output_read_error") {
        metadata_insert(
            &mut metadata,
            "upstreamResponseStatus",
            StatusCode::OK.as_u16(),
        );
        metadata_insert(&mut metadata, "localStreamTransportError", true);
        metadata_insert(&mut metadata, "transportErrorDetail", err.message.clone());
        metadata_insert(
            &mut metadata,
            "derivedPublicStatus",
            StatusCode::SERVICE_UNAVAILABLE.as_u16(),
        );
    }
    if err.protocol_error == Some(ExternalAuthoritativeRefusal::ROUTE_ERROR) {
        metadata_insert(
            &mut metadata,
            "upstreamRequestRefusal",
            json!({"code":"session_cannot_continue","type":"content_filtered","source":"upstream"}),
        );
        metadata_insert(
            &mut metadata,
            "upstreamResponseStatus",
            err.status.map(|status| status.as_u16()),
        );
        metadata_insert(
            &mut metadata,
            "derivedPublicStatus",
            StatusCode::BAD_REQUEST.as_u16(),
        );
    }

    let route_error_type = error_type_for_external_error(err);
    let public_error = if route_error_type == "rate_limit"
        && route
            .early_commit
            .as_ref()
            .is_some_and(|downstream| downstream.response_committed())
    {
        Some(external_stream_public_error(
            "rate_limit_error",
            &route.error_id,
        ))
    } else {
        Some(external_public_error_from_parts(
            err.status.unwrap_or(StatusCode::BAD_GATEWAY),
            &route_error_type,
            err.retryable,
            &err.message,
            &route.error_id,
        ))
    };

    UsageErrorDiagnostics {
        status_code: if err.protocol_error == Some("stream_pre_output_read_error") {
            Some(StatusCode::OK.as_u16())
        } else {
            err.status.map(|status| status.as_u16())
        },
        source: Some("external_account".to_string()),
        error_id: Some(route.error_id.clone()),
        metadata: (!metadata.is_empty()).then_some(serde_json::Value::Object(metadata)),
        public_error,
        raw_upstream_error: err.raw_upstream_error.clone(),
    }
}

fn synthetic_external_error_diagnostics(
    route: &ExternalRouteRequest,
    status: StatusCode,
    source: &'static str,
) -> UsageErrorDiagnostics {
    UsageErrorDiagnostics {
        status_code: Some(status.as_u16()),
        source: Some(source.to_string()),
        error_id: Some(route.error_id.clone()),
        metadata: Some(json!({ "syntheticStatus": true })),
        public_error: None,
        raw_upstream_error: None,
    }
}

fn synthetic_external_capacity_error_diagnostics(
    route: &ExternalRouteRequest,
    status: StatusCode,
    source: &'static str,
    config: &ExternalPoolsConfig,
    context: Option<&PoolCapacityWaitContext>,
) -> UsageErrorDiagnostics {
    let mut metadata = serde_json::Map::new();
    metadata_insert(&mut metadata, "syntheticStatus", true);
    metadata_insert(
        &mut metadata,
        "externalPoolCapacityMode",
        match config.external_pool_capacity_mode {
            ExternalPoolCapacityMode::FailFast => "fail_fast",
            ExternalPoolCapacityMode::Wait => "wait",
        },
    );
    metadata_insert(
        &mut metadata,
        "externalPoolMaxQueuedRequests",
        config.external_pool_max_queued_requests,
    );
    if let Some(context) = context {
        metadata_insert(&mut metadata, "capacityWaitReason", context.reason.as_str());
        metadata_insert(
            &mut metadata,
            "eligiblePools",
            context.eligible_pools as u64,
        );
        metadata_insert(
            &mut metadata,
            "availablePools",
            context.available_pools as u64,
        );
        metadata_insert(
            &mut metadata,
            "temporaryUnavailablePools",
            context.temporary_unavailable_pools as u64,
        );
        if let Some(kind) = context.coordinator_unavailable_kind {
            metadata_insert(&mut metadata, "coordinatorUnavailableKind", kind.as_str());
        }
        if let Some(reason) = context.cooldown_reason.as_deref() {
            metadata_insert(&mut metadata, "cooldownReason", reason);
        }
        if let Some(scope) = context.cooldown_scope {
            metadata_insert(&mut metadata, "cooldownScope", scope.as_str());
        }
        if let Some(remaining_secs) = context.cooldown_remaining_secs {
            metadata_insert(&mut metadata, "cooldownRemainingSecs", remaining_secs);
        }
    }
    UsageErrorDiagnostics {
        status_code: Some(status.as_u16()),
        source: Some(source.to_string()),
        error_id: Some(route.error_id.clone()),
        metadata: Some(serde_json::Value::Object(metadata)),
        public_error: None,
        raw_upstream_error: None,
    }
}

fn external_error_message_indicates_model_unavailable(lower_message: &str) -> bool {
    lower_message.contains("model_not_found")
        || lower_message.contains("failed to get available channel for model")
        || lower_message.contains("no available channel")
        || lower_message.contains("model is unavailable")
        || lower_message.contains("requested model is not available")
        || lower_message.contains("model is not available")
        || lower_message.contains("model is not supported in this region")
        || lower_message.contains("model is not available for this account")
        || lower_message.contains("model is not available for this endpoint")
}

fn external_error_message_indicates_invalid_model(lower_message: &str) -> bool {
    lower_message.contains("invalid model")
        || lower_message.contains("invalid_model_id")
        || lower_message.contains("invalid_model")
        || lower_message.contains("model not found")
        || lower_message.contains("model_not_found")
        || lower_message.contains("unsupported model")
        || lower_message.contains("unknown model")
        || lower_message.contains("not available for this endpoint")
}

const EXTERNAL_IMAGE_TOO_LARGE_MESSAGE: &str =
    "external upstream rejected the request because an image exceeds the size limit";

fn external_error_message_indicates_image_too_large(lower_message: &str) -> bool {
    lower_message.contains("image_size_exceeded") || lower_message.contains("image exceeds")
}

fn external_error_message_indicates_payload_too_large(lower_message: &str) -> bool {
    lower_message.contains("content_length_exceeds_threshold")
        || lower_message.contains("request payload is too large")
        || lower_message.contains("payload is too large")
        || lower_message.contains("request body is too large")
        || lower_message.contains("content length exceeded")
}

fn external_error_message_indicates_context_window_full(lower_message: &str) -> bool {
    lower_message.contains("context window is full")
        || lower_message.contains("input is too long")
        || lower_message.contains("prompt is too long")
}

/// 上游错误没有命中任何已知分支时的统一文案。404 + 该文案即"裸 404"。
const EXTERNAL_UNEXPECTED_ERROR_MESSAGE: &str = "external upstream returned an unexpected error";

/// Anthropic 官方对不存在的模型返回 404 `not_found_error`，message 形如 `model: claude-xxx`
/// （本服务对无效模型也这样回）。正文里没有 "model not found" 之类关键词，只能按结构识别，
/// 否则会被当成裸 404。
fn external_error_body_indicates_anthropic_model_not_found(body: &[u8]) -> bool {
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(body) else {
        return false;
    };
    value
        .get("error")
        .and_then(serde_json::Value::as_object)
        .is_some_and(anthropic_model_not_found)
}

fn anthropic_model_not_found(error: &serde_json::Map<String, serde_json::Value>) -> bool {
    error.get("type").and_then(serde_json::Value::as_str) == Some("not_found_error")
        && error
            .get("message")
            .and_then(serde_json::Value::as_str)
            .and_then(|message| message.trim_start().get(..6))
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("model:"))
}

fn classified_external_error(
    status: StatusCode,
    message: &'static str,
    retryable: bool,
    auto_disable_reason: Option<&'static str>,
    cooldown: Option<(Duration, &'static str)>,
) -> ExternalPoolError {
    ExternalPoolError {
        status: Some(status),
        message: message.to_string(),
        retryable,
        auto_disable_reason: auto_disable_reason.map(str::to_string),
        cooldown: cooldown.map(|(duration, reason)| (duration, reason.to_string())),
        protocol_error: None,
        raw_upstream_error: None,
    }
}

fn external_retry_after_duration(headers: &HeaderMap) -> Option<Duration> {
    let value = headers.get(header::RETRY_AFTER)?.to_str().ok()?.trim();
    if value.is_empty() {
        return None;
    }

    let duration = if let Ok(seconds) = value.parse::<u64>() {
        Duration::from_secs(seconds.max(1))
    } else {
        let retry_at = DateTime::parse_from_rfc2822(value)
            .ok()?
            .with_timezone(&Utc);
        let seconds = retry_at
            .signed_duration_since(Utc::now())
            .num_seconds()
            .max(1) as u64;
        Duration::from_secs(seconds)
    };

    Some(
        duration
            .max(Duration::from_secs(1))
            .min(Duration::from_secs(EXTERNAL_POOL_RETRY_AFTER_MAX_SECS)),
    )
}

fn external_pool_cooldown_duration(
    retry_after: Option<Duration>,
    default_cooldown_secs: u64,
) -> Duration {
    retry_after.unwrap_or_else(|| Duration::from_secs(default_cooldown_secs.max(1)))
}

fn should_record_external_pool_soft_failure(reason: &str) -> bool {
    !matches!(reason, "model_mapping_miss" | "model_unavailable")
}

/// 判断一次外部池错误是否应计入该池的被动质量健康度。
///
/// 只有"上游质量相关"的失败才计入。以下两类明确排除：
///
/// 1. **下游请求自身的问题**：请求体非法、工具 schema 非法、输入超长。
///    这类错误换任何账号都会失败，计入健康度会凭空冤枉一个健康账号，
///    并在客户端反复发送坏请求时把整个池打成"不健康"。
/// 2. **模型不支持/映射未命中**：属于路由维度问题，已由模型级冷却处理，
///    不应污染账号的整体质量曲线。
///
/// 慢成功不走这里——它是成功样本，只影响延迟 EWMA，永远不触发错误降权。
fn external_error_affects_pool_quality(err: &ExternalPoolError) -> bool {
    if err.protocol_error == Some(ExternalAuthoritativeRefusal::ROUTE_ERROR) {
        return false;
    }
    let lower_message = err.message.to_ascii_lowercase();
    // 模型不可用是路由/模型支持问题，不是账号质量问题。这个判定不能只
    // 依赖 cooldown reason：管理员可以关闭模型级 cooldown，此时错误仍然
    // 必须保持质量中性。
    if external_error_message_indicates_model_unavailable(&lower_message)
        || (err.status == Some(StatusCode::NOT_FOUND)
            && external_error_message_indicates_invalid_model(&lower_message))
    {
        return false;
    }
    // 裸 404 多半是账号服务地址/路径配错，也可能是请求本身引用了不存在的资源；
    // 前者靠换号消化，后者换任何账号都一样，都不能把账号拉进观察期。
    if err.status == Some(StatusCode::NOT_FOUND) && err.message == EXTERNAL_UNEXPECTED_ERROR_MESSAGE
    {
        return false;
    }
    if let Some(status) = err.status {
        // 400 且可判定为下游请求问题时不计入。
        if status == StatusCode::BAD_REQUEST
            && retry_pipeline::payload_too_long_message(&err.message)
        {
            return false;
        }
    }
    if let Some((_, reason)) = &err.cooldown {
        if !should_record_external_pool_soft_failure(reason) {
            return false;
        }
    }
    true
}

fn should_mark_external_pool_hard_cooldown(reason: &str) -> bool {
    matches!(reason, "misconfigured_endpoint")
}

fn classify_external_error(
    status: StatusCode,
    body: Bytes,
    headers: HeaderMap,
    config: &ExternalPoolsConfig,
) -> ExternalPoolError {
    // The marker is a gateway-level terminal signal emitted for a 503 account
    // exhaustion response. Do not let unrelated 401/403/429/502 headers alter
    // account failover inside K1, and reject ambiguous duplicate values.
    let retry_was_explicitly_disabled = if status == StatusCode::SERVICE_UNAVAILABLE {
        let mut values = headers.get_all("x-should-retry").iter();
        match (values.next(), values.next()) {
            (Some(value), None) => value
                .to_str()
                .ok()
                .is_some_and(|value| value.trim().eq_ignore_ascii_case("false")),
            _ => false,
        }
    } else {
        false
    };
    let mut error = classify_external_error_without_retry_override(status, body, headers, config);
    if retry_was_explicitly_disabled {
        error.retryable = false;
        if error.protocol_error.is_none() {
            // A gateway's explicit 503 must not turn into a replayable 429 via a body keyword.
            if error
                .cooldown
                .as_ref()
                .is_some_and(|(_, reason)| reason == "rate_limit")
            {
                error.message = "external upstream is unavailable".into();
                error.cooldown = None;
            }
            error.protocol_error = Some(EXTERNAL_UPSTREAM_RETRY_VETO_REASON);
        }
    }
    error
}

fn classify_external_error_without_retry_override(
    status: StatusCode,
    body: Bytes,
    headers: HeaderMap,
    config: &ExternalPoolsConfig,
) -> ExternalPoolError {
    let retry_after = external_retry_after_duration(&headers);
    let raw_upstream_error = RawUpstreamError::from_bytes(
        "external_pool",
        Some(status.as_u16()),
        headers
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok()),
        &body,
    );
    if let Some(refusal) = serde_json::from_slice::<serde_json::Value>(&body)
        .ok()
        .as_ref()
        .and_then(ExternalAuthoritativeRefusal::from_upstream_error_json)
    {
        return refusal.upstream_error(status, raw_upstream_error);
    }
    let lower = String::from_utf8_lossy(&body).to_ascii_lowercase();
    if lower.contains("too many requests")
        || lower.contains("service_request_rate_exceeded")
        || lower.contains("rate limit")
        || lower.contains("ratelimit")
    {
        return ExternalUpstreamSignal::RateLimit
            .into_error(status, retry_after, config)
            .with_raw_upstream_error(Some(raw_upstream_error));
    }
    if lower.contains("database is locked") || lower.contains("sqlite_busy") {
        return classified_external_error(
            status,
            "external upstream database was busy",
            true,
            None,
            Some((
                external_pool_cooldown_duration(
                    retry_after,
                    config.external_pool_server_error_cooldown_secs,
                ),
                "database_busy",
            )),
        )
        .with_raw_upstream_error(Some(raw_upstream_error));
    }
    if lower.contains("invalid token") {
        return classified_external_error(
            status,
            "external upstream rejected authentication",
            true,
            Some("auth_error"),
            Some((
                external_pool_cooldown_duration(
                    retry_after,
                    config.external_pool_protocol_error_cooldown_secs,
                ),
                "auth_error",
            )),
        )
        .with_raw_upstream_error(Some(raw_upstream_error));
    }
    if lower.contains("channel affinity") && lower.contains("disabled") {
        return classified_external_error(
            status,
            "external upstream channel is disabled",
            true,
            Some("channel_disabled"),
            Some((
                external_pool_cooldown_duration(
                    retry_after,
                    config.external_pool_protocol_error_cooldown_secs,
                ),
                "channel_disabled",
            )),
        )
        .with_raw_upstream_error(Some(raw_upstream_error));
    }
    if external_error_message_indicates_model_unavailable(&lower)
        || (status == StatusCode::NOT_FOUND
            && (external_error_message_indicates_invalid_model(&lower)
                || external_error_body_indicates_anthropic_model_not_found(&body)))
    {
        return ExternalUpstreamSignal::ModelUnavailable
            .into_error(status, retry_after, config)
            .with_raw_upstream_error(Some(raw_upstream_error));
    }
    if status == StatusCode::BAD_REQUEST {
        let message = if external_error_message_indicates_image_too_large(&lower) {
            EXTERNAL_IMAGE_TOO_LARGE_MESSAGE
        } else if external_error_message_indicates_payload_too_large(&lower) {
            "external upstream rejected the request because the request payload is too large"
        } else if external_error_message_indicates_context_window_full(&lower) {
            "external upstream rejected the request because the prompt is too long"
        } else {
            "external upstream rejected the request"
        };
        return classified_external_error(status, message, false, None, None)
            .with_raw_upstream_error(Some(raw_upstream_error));
    }
    if status == StatusCode::TOO_MANY_REQUESTS {
        return ExternalUpstreamSignal::RateLimit
            .into_error(status, retry_after, config)
            .with_raw_upstream_error(Some(raw_upstream_error));
    }
    if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
        let reason = if lower.contains("suspended")
            || lower.contains("risk")
            || lower.contains("locked")
            || lower.contains("security precaution")
        {
            "security_lock"
        } else {
            "auth_error"
        };
        return classified_external_error(
            status,
            "external upstream rejected account authorization",
            true,
            Some(reason),
            Some((
                external_pool_cooldown_duration(
                    retry_after,
                    config.external_pool_protocol_error_cooldown_secs,
                ),
                reason,
            )),
        )
        .with_raw_upstream_error(Some(raw_upstream_error));
    }
    if status.as_u16() == 402
        || lower.contains("quota")
        || lower.contains("insufficient credit")
        || lower.contains("insufficient balance")
        || lower.contains("billing")
        || lower.contains("payment required")
        || lower.contains("no credit")
        || lower.contains("not enough credit")
    {
        return classified_external_error(
            status,
            "external upstream quota is unavailable",
            true,
            Some("quota_exhausted"),
            Some((
                external_pool_cooldown_duration(
                    retry_after,
                    config.external_pool_rate_limit_cooldown_secs,
                ),
                "quota_exhausted",
            )),
        )
        .with_raw_upstream_error(Some(raw_upstream_error));
    }
    if status.is_server_error() || status == StatusCode::REQUEST_TIMEOUT {
        return classified_external_error(
            status,
            "external upstream server was temporarily unavailable",
            true,
            None,
            Some((
                external_pool_cooldown_duration(
                    retry_after,
                    config.external_pool_server_error_cooldown_secs,
                ),
                "server_error",
            )),
        )
        .with_raw_upstream_error(Some(raw_upstream_error));
    }
    // 正文没指明模型问题的裸 404，多半是该账号的服务地址或路径配错，换个账号就能成功。
    // 标为可重试只是把是否换号交还给 retryStatusCodes（默认含 404，同池重试码默认不含）；
    // 不写冷却、不自动禁用，也不计入被动质量，避免请求本身引用了不存在的资源时误伤账号。
    let retryable = status == StatusCode::NOT_FOUND;
    classified_external_error(
        status,
        EXTERNAL_UNEXPECTED_ERROR_MESSAGE,
        retryable,
        None,
        None,
    )
    .with_raw_upstream_error(Some(raw_upstream_error))
}

fn should_retry_external_payload_guard(
    route: &ExternalRouteRequest,
    err: &ExternalPoolError,
) -> bool {
    retry_pipeline::should_retry_payload_guard(route, err)
}

fn external_payload_guard_retry_route(
    route: &ExternalRouteRequest,
) -> Option<ExternalRouteRequest> {
    retry_pipeline::payload_guard_retry_route(route)
}

fn should_retry_external_cross_pool(config: &ExternalPoolsConfig, err: &ExternalPoolError) -> bool {
    retry_pipeline::should_retry_cross_pool(config, err)
}

fn external_same_pool_retry_delay(config: &ExternalPoolsConfig) -> Option<Duration> {
    retry_pipeline::same_pool_retry_delay(config)
}

fn auto_disable_reason_enabled(config: &ExternalPoolsConfig, reason: &str) -> bool {
    match reason {
        "auth_error" => config.external_pool_auto_disable_on_auth_error,
        "security_lock" => config.external_pool_auto_disable_on_security_lock,
        "quota_exhausted" => config.external_pool_auto_disable_on_quota_exhausted,
        "misconfigured_endpoint" => config.external_pool_auto_disable_on_misconfigured_endpoint,
        "channel_disabled" => config.external_pool_auto_disable_on_channel_disabled,
        _ => false,
    }
}

fn error_type_for_external_error(err: &ExternalPoolError) -> String {
    match err.protocol_error {
        Some(ExternalAuthoritativeRefusal::ROUTE_ERROR) => {
            return ExternalAuthoritativeRefusal::ROUTE_ERROR.into();
        }
        Some("stream_pre_output_read_error") => return "upstream_stream_read_error".into(),
        Some("stream_pre_output_first_output_timeout") => return "first_output_timeout".into(),
        Some("stream_pre_output_idle_timeout") => return "idle_timeout".into(),
        Some("response_timeout") => return "response_timeout".into(),
        _ => {}
    }
    if let Some(reason) = err.auto_disable_reason.as_deref() {
        return reason.to_string();
    }
    let lower_message = err.message.to_ascii_lowercase();
    if external_error_message_indicates_model_unavailable(&lower_message)
        || (err.status == Some(StatusCode::NOT_FOUND)
            && external_error_message_indicates_invalid_model(&lower_message))
    {
        return "model_unavailable".to_string();
    }
    if let Some((_, reason)) = err.cooldown.as_ref().filter(|(_, reason)| {
        reason == "rate_limit"
            || reason == "database_busy"
            || reason == "model_unavailable"
            || reason == "model_mapping_miss"
            || reason == "server_error"
            || reason == "protocol_error"
            || reason.starts_with("network_error")
            || reason == "inference_attempt_limit"
            || reason == "inference_attempt_reserved_for_fallback"
            || reason == "downstream_committed"
    }) {
        return reason
            .split_whitespace()
            .next()
            .unwrap_or("external_pool_error")
            .to_string();
    }
    match err.status {
        Some(StatusCode::TOO_MANY_REQUESTS) => "rate_limit",
        Some(status) if status.is_server_error() => "server_error",
        Some(StatusCode::BAD_REQUEST) => "bad_request",
        _ => "external_pool_error",
    }
    .to_string()
}

fn anthropic_error_type_for_external_error(err: &ExternalPoolError) -> &'static str {
    if err.protocol_error == Some(ExternalAuthoritativeRefusal::ROUTE_ERROR) {
        return "invalid_request_error";
    }
    match err.status {
        Some(StatusCode::BAD_REQUEST) => "invalid_request_error",
        Some(StatusCode::UNAUTHORIZED) => "authentication_error",
        Some(StatusCode::FORBIDDEN) => "permission_error",
        Some(StatusCode::TOO_MANY_REQUESTS) => "rate_limit_error",
        Some(status) if status.is_server_error() || status == StatusCode::REQUEST_TIMEOUT => {
            "api_error"
        }
        _ => match error_type_for_external_error(err).as_str() {
            "rate_limit" => "rate_limit_error",
            "bad_request" => "invalid_request_error",
            "auth_error" => "authentication_error",
            "security_lock" => "permission_error",
            _ => "api_error",
        },
    }
}

fn external_route_known_tool_names(route: &ExternalRouteRequest) -> Arc<Vec<String>> {
    route
        .preparation_cache
        .known_tool_names
        .get_or_init(|| {
            route.preparation_cache.record_known_tool_name_build();
            let names = route
                .payload
                .as_ref()
                .map(collect_known_tool_names_from_request)
                .or_else(|| {
                    external_route_raw_projection_payload(route)
                        .as_deref()
                        .map(collect_known_tool_names_from_request)
                })
                .unwrap_or_default();
            Arc::new(names)
        })
        .clone()
}

struct ProjectedNonStreamBody {
    body: Bytes,
    usage_capture: ExternalUsageCapture,
    protocol_contamination: bool,
}

impl ProjectedNonStreamBody {
    fn without_protocol_contamination(body: Bytes, usage_capture: ExternalUsageCapture) -> Self {
        Self {
            body,
            usage_capture,
            protocol_contamination: false,
        }
    }
}

#[cfg(test)]
fn maybe_project_non_stream_usage(
    bytes: Bytes,
    projection: Option<&ExternalUsageProjectionContext>,
) -> ProjectedNonStreamBody {
    maybe_project_non_stream_usage_with_tools(bytes, projection, std::iter::empty())
}

#[cfg(test)]
fn maybe_project_non_stream_usage_with_tools(
    bytes: Bytes,
    projection: Option<&ExternalUsageProjectionContext>,
    known_tool_names: impl IntoIterator<Item = String>,
) -> ProjectedNonStreamBody {
    process_non_stream_response_usage(bytes, None, projection, known_tool_names)
}

#[cfg(test)]
fn process_non_stream_response_usage(
    bytes: Bytes,
    route: Option<&ExternalRouteRequest>,
    projection: Option<&ExternalUsageProjectionContext>,
    known_tool_names: impl IntoIterator<Item = String>,
) -> ProjectedNonStreamBody {
    process_non_stream_response_usage_with_repair(bytes, route, projection, known_tool_names, None)
}

fn process_non_stream_response_usage_with_repair(
    bytes: Bytes,
    route: Option<&ExternalRouteRequest>,
    projection: Option<&ExternalUsageProjectionContext>,
    known_tool_names: impl IntoIterator<Item = String>,
    zero_repair: Option<zero_usage_repair::ZeroUsageRepairContext>,
) -> ProjectedNonStreamBody {
    let mut result = process_non_stream_response_usage_inner(
        bytes,
        route,
        projection,
        known_tool_names,
        zero_repair,
    );
    if route.is_some_and(|route| route.force_hide_thinking)
        && let Ok(mut value) = serde_json::from_slice::<serde_json::Value>(&result.body)
        && let Some(content) = value
            .get_mut("content")
            .and_then(serde_json::Value::as_array_mut)
    {
        crate::anthropic::thinking_display::force_hide_thinking_in_content(content);
        result.body = Bytes::from(serde_json::to_vec(&value).expect("JSON response serialization"));
    }
    result
}

fn process_non_stream_response_usage_inner(
    bytes: Bytes,
    route: Option<&ExternalRouteRequest>,
    projection: Option<&ExternalUsageProjectionContext>,
    known_tool_names: impl IntoIterator<Item = String>,
    zero_repair: Option<zero_usage_repair::ZeroUsageRepairContext>,
) -> ProjectedNonStreamBody {
    let mut usage_capture = ExternalUsageCapture::default();
    usage_capture.request_input_tokens =
        route.map(|route| estimated_external_request_input_tokens(route, projection));
    let Ok(mut value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        if let Some(estimated) =
            estimate_unrecognized_non_stream_response_usage(route, projection, None)
        {
            apply_estimated_usage_capture(
                &mut usage_capture,
                estimated,
                "unrecognized_success_body",
            );
        }
        return ProjectedNonStreamBody::without_protocol_contamination(bytes, usage_capture);
    };
    usage_capture.upstream_usage.observe_response(&value);
    usage_capture.downstream_stop_reason = external_stop_reason_from_value(&value);
    usage_capture.review_reason = external_review_reason(&value);
    usage_capture.upstream_response_model = response_model::body_declared_model(&value);
    let sanitization = sanitize_response_content(&mut value, known_tool_names);
    let sanitized = sanitization.blocks > 0;

    if let Some((candidate_path, pointer)) = select_non_stream_usage_candidate(&value) {
        usage_capture.usage_candidate_path = Some(candidate_path.to_string());
        let response_output_estimate = estimate_non_stream_output_tokens(&value);
        usage_capture.estimated_output_tokens = response_output_estimate.unwrap_or(0).max(0);
        let mut changed = false;
        {
            let Some(usage) = value.pointer_mut(pointer) else {
                return ProjectedNonStreamBody {
                    body: bytes,
                    usage_capture,
                    protocol_contamination: sanitized,
                };
            };
            let normalized = normalize_external_usage_value(usage);
            let repaired = zero_repair
                .map(|ctx| {
                    zero_usage_repair::repair_usage_value(
                        usage,
                        None,
                        response_output_estimate.unwrap_or(0),
                        &ctx.with_known_request_input_tokens(usage_capture.request_input_tokens),
                    )
                })
                .unwrap_or_default();
            let raw_usage = if repaired.any() {
                zero_usage_repair::mark_estimated(&mut usage_capture, repaired);
                cache_usage_from_any_value(usage)
            } else {
                normalized.usage
            };
            usage_capture.raw = raw_usage;
            usage_capture.reported = raw_usage;
            changed |= normalized.changed || repaired.any();

            if let Some(projected) =
                project_usage_value(usage, projection, true, response_output_estimate)
            {
                usage_capture.request_input_tokens = Some(projected.request_input_tokens);
                usage_capture.shaped = Some(projected.shaped);
                usage_capture.reported = cache_usage_from_value(usage)
                    .or(Some(projected.reported))
                    .or(normalized.usage);
                usage_capture.projected = true;
                changed = true;
            }
        }

        if let Some(reported) = usage_capture
            .reported
            .or(usage_capture.raw)
            .filter(|_| pointer != "/usage")
        {
            changed |= set_top_level_usage_value(
                &mut value,
                anthropic_usage_value_for_body(reported, usage_capture.projected),
            );
        }

        let body = if sanitized || changed {
            serde_json::to_vec(&value)
                .map(Bytes::from)
                .unwrap_or_else(|_| bytes.clone())
        } else {
            bytes
        };
        return ProjectedNonStreamBody {
            body,
            usage_capture,
            protocol_contamination: sanitized,
        };
    }

    if let Some(estimated) = normal_non_stream_model_response(&value)
        .then(|| estimate_non_stream_response_usage(route, projection, &value))
        .flatten()
    {
        apply_estimated_usage_capture(&mut usage_capture, estimated, "missing_upstream_usage");
        set_top_level_usage_value(
            &mut value,
            anthropic_usage_value_for_body(estimated.reported, estimated.projected),
        );
        if let Some(ctx) = zero_repair.as_ref() {
            zero_usage_repair::apply_fallback_to_estimated_body(
                &mut value,
                &mut usage_capture,
                ctx,
            );
        }
        let body = serde_json::to_vec(&value)
            .map(Bytes::from)
            .unwrap_or_else(|_| bytes.clone());
        return ProjectedNonStreamBody {
            body,
            usage_capture,
            protocol_contamination: sanitized,
        };
    }

    if let Some(estimated) =
        estimate_unrecognized_non_stream_response_usage(route, projection, Some(&value))
    {
        apply_estimated_usage_capture(&mut usage_capture, estimated, "unrecognized_success_body");
        if value.is_object() {
            set_top_level_usage_value(
                &mut value,
                anthropic_usage_value_for_body(estimated.reported, estimated.projected),
            );
            let body = serde_json::to_vec(&value)
                .map(Bytes::from)
                .unwrap_or_else(|_| bytes.clone());
            return ProjectedNonStreamBody {
                body,
                usage_capture,
                protocol_contamination: sanitized,
            };
        }
    }

    ProjectedNonStreamBody {
        body: if sanitized {
            serde_json::to_vec(&value).map(Bytes::from).unwrap_or(bytes)
        } else {
            bytes
        },
        usage_capture,
        protocol_contamination: sanitized,
    }
}

#[derive(Debug, Clone, Copy)]
struct NormalizedUsageValue {
    usage: Option<CacheUsage>,
    changed: bool,
}

#[derive(Debug, Clone, Copy)]
struct EstimatedExternalUsage {
    request_input_tokens: i32,
    raw: CacheUsage,
    shaped: CacheUsage,
    reported: CacheUsage,
    projected: bool,
}

fn apply_estimated_usage_capture(
    usage_capture: &mut ExternalUsageCapture,
    estimated: EstimatedExternalUsage,
    reason: &'static str,
) {
    usage_capture.raw = Some(estimated.raw);
    usage_capture.shaped = Some(estimated.shaped);
    usage_capture.reported = Some(estimated.reported);
    usage_capture.projected = estimated.projected;
    usage_capture.usage_estimated = true;
    usage_capture.usage_estimate_reason = Some(reason.to_string());
    usage_capture.request_input_tokens = Some(estimated.request_input_tokens);
    usage_capture.estimated_output_tokens = estimated.raw.output_tokens.max(0);
}

fn select_non_stream_usage_candidate(
    value: &serde_json::Value,
) -> Option<(&'static str, &'static str)> {
    const CANDIDATES: [(&str, &str); 5] = [
        ("$.usage", "/usage"),
        ("$.message.usage", "/message/usage"),
        ("$.delta.usage", "/delta/usage"),
        ("$.data.usage", "/data/usage"),
        ("$.response.usage", "/response/usage"),
    ];
    CANDIDATES.into_iter().find(|(_, pointer)| {
        value
            .pointer(pointer)
            .and_then(cache_usage_from_any_value)
            .is_some()
    })
}

fn normalize_external_usage_value(usage: &mut serde_json::Value) -> NormalizedUsageValue {
    if let Some(usage) = cache_usage_from_value(usage) {
        return NormalizedUsageValue {
            usage: Some(usage),
            changed: false,
        };
    }

    let Some(openai_usage) = openai_usage_from_value(usage) else {
        return NormalizedUsageValue {
            usage: None,
            changed: false,
        };
    };
    let Some(obj) = usage.as_object_mut() else {
        return NormalizedUsageValue {
            usage: Some(openai_usage),
            changed: false,
        };
    };
    obj.insert("input_tokens".to_string(), json!(openai_usage.input_tokens));
    obj.insert(
        "output_tokens".to_string(),
        json!(openai_usage.output_tokens),
    );
    obj.entry("cache_creation_input_tokens".to_string())
        .or_insert_with(|| json!(0));
    obj.entry("cache_read_input_tokens".to_string())
        .or_insert_with(|| json!(0));
    NormalizedUsageValue {
        usage: Some(openai_usage),
        changed: true,
    }
}

fn cache_usage_from_any_value(value: &serde_json::Value) -> Option<CacheUsage> {
    cache_usage_from_value(value).or_else(|| openai_usage_from_value(value))
}

fn openai_usage_from_value(value: &serde_json::Value) -> Option<CacheUsage> {
    let input_tokens = usage_i32(value, "prompt_tokens");
    let output_tokens = usage_i32(value, "completion_tokens");
    if input_tokens == 0 && output_tokens == 0 {
        return None;
    }
    Some(CacheUsage {
        total_input_tokens: input_tokens,
        input_tokens,
        output_tokens,
        cache_creation_input_tokens: 0,
        cache_read_input_tokens: 0,
        cache_creation_5m_input_tokens: 0,
        cache_creation_1h_input_tokens: 0,
    })
}

fn set_top_level_usage_value(value: &mut serde_json::Value, usage: serde_json::Value) -> bool {
    let Some(obj) = value.as_object_mut() else {
        return false;
    };
    if obj.get("usage") == Some(&usage) {
        return false;
    }
    obj.insert("usage".to_string(), usage);
    true
}

fn anthropic_usage_value_for_body(
    usage: CacheUsage,
    include_cache_creation_breakdown: bool,
) -> serde_json::Value {
    let mut value = usage.to_anthropic_usage_json();
    if let Some(obj) = value
        .as_object_mut()
        .filter(|_| include_cache_creation_breakdown)
    {
        apply_projected_cache_creation_breakdown(obj, usage);
    }
    value
}

fn normal_non_stream_model_response(value: &serde_json::Value) -> bool {
    value
        .get("type")
        .and_then(|value| value.as_str())
        .is_some_and(|value| value == "message")
        || value.get("content").is_some()
        || value.pointer("/message/content").is_some()
        || value.pointer("/data/content").is_some()
        || value.pointer("/response/content").is_some()
}

fn estimate_non_stream_response_usage(
    route: Option<&ExternalRouteRequest>,
    projection: Option<&ExternalUsageProjectionContext>,
    value: &serde_json::Value,
) -> Option<EstimatedExternalUsage> {
    let route = route?;
    let request_input_tokens = estimated_external_request_input_tokens(route, projection);
    let output_tokens = estimate_non_stream_output_tokens(value).unwrap_or(0);
    Some(estimated_external_usage_from_parts(
        request_input_tokens,
        output_tokens,
        projection,
        true,
    ))
}

fn estimate_unrecognized_non_stream_response_usage(
    route: Option<&ExternalRouteRequest>,
    projection: Option<&ExternalUsageProjectionContext>,
    value: Option<&serde_json::Value>,
) -> Option<EstimatedExternalUsage> {
    let route = route?;
    let request_input_tokens = estimated_external_request_input_tokens(route, projection);
    let output_tokens = value
        .and_then(estimate_unrecognized_non_stream_output_tokens)
        .unwrap_or(0);
    Some(estimated_external_usage_from_parts(
        request_input_tokens,
        output_tokens,
        projection,
        true,
    ))
}

fn estimated_external_request_input_tokens(
    route: &ExternalRouteRequest,
    projection: Option<&ExternalUsageProjectionContext>,
) -> i32 {
    projection
        .map(|projection| projection.raw_input_tokens)
        .filter(|tokens| *tokens > 0)
        .or_else(|| (route.request_input_tokens > 0).then_some(route.request_input_tokens))
        .or_else(|| {
            route
                .payload
                .as_ref()
                .map(count_external_route_input_tokens)
        })
        .or_else(|| {
            external_route_raw_projection_payload(route)
                .as_deref()
                .map(count_external_route_input_tokens)
        })
        .unwrap_or(0)
        .max(0)
}

fn estimate_unrecognized_non_stream_output_tokens(value: &serde_json::Value) -> Option<i32> {
    estimate_openai_choices_output_tokens(value).or_else(|| {
        const STRING_POINTERS: [&str; 7] = [
            "/output_text",
            "/text",
            "/result",
            "/data/output_text",
            "/data/text",
            "/data/result",
            "/response/output_text",
        ];
        STRING_POINTERS
            .iter()
            .find_map(|pointer| string_output_tokens(value.pointer(pointer)))
    })
}

fn estimate_openai_choices_output_tokens(value: &serde_json::Value) -> Option<i32> {
    let choices = value.get("choices")?.as_array()?;
    let mut tokens = 0i32;
    let mut observed = false;
    for choice in choices {
        for pointer in ["/message/content", "/delta/content", "/text"] {
            let Some(candidate) = choice.pointer(pointer) else {
                continue;
            };
            if let Some(candidate_tokens) = estimate_json_output_fragment_tokens(candidate) {
                tokens = tokens.saturating_add(candidate_tokens);
                observed = true;
            }
        }
    }
    Some(if observed { tokens.max(1) } else { 0 })
}

fn estimate_json_output_fragment_tokens(value: &serde_json::Value) -> Option<i32> {
    match value {
        serde_json::Value::String(text) => {
            (!text.trim().is_empty()).then(|| (token::count_tokens(text) as i32).max(1))
        }
        serde_json::Value::Array(items) if content_items_have_external_output(items) => {
            Some(token::estimate_output_tokens(items).max(0))
        }
        serde_json::Value::Array(_) => Some(0),
        _ => None,
    }
}

fn string_output_tokens(value: Option<&serde_json::Value>) -> Option<i32> {
    let text = value?.as_str()?;
    (!text.trim().is_empty()).then(|| (token::count_tokens(text) as i32).max(1))
}

fn estimate_non_stream_output_tokens(value: &serde_json::Value) -> Option<i32> {
    const CONTENT_POINTERS: [&str; 4] = [
        "/content",
        "/message/content",
        "/data/content",
        "/response/content",
    ];
    for pointer in CONTENT_POINTERS {
        let Some(content) = value.pointer(pointer) else {
            continue;
        };
        match content {
            serde_json::Value::Array(items) if content_items_have_external_output(items) => {
                return Some(token::estimate_output_tokens(items).max(0));
            }
            serde_json::Value::Array(_) => {
                return Some(0);
            }
            serde_json::Value::String(text) => {
                let output_tokens = if text.trim().is_empty() {
                    0
                } else {
                    (token::count_tokens(text) as i32).max(1)
                };
                return Some(output_tokens);
            }
            _ => {}
        }
    }
    if non_stream_response_has_stop_reason(value) {
        return Some(0);
    }
    None
}

fn content_items_have_external_output(items: &[serde_json::Value]) -> bool {
    items.iter().any(|item| {
        item.get("text")
            .and_then(|value| value.as_str())
            .is_some_and(|text| !text.trim().is_empty())
            || item
                .get("thinking")
                .and_then(|value| value.as_str())
                .is_some_and(|text| !text.trim().is_empty())
            || item
                .get("type")
                .and_then(|value| value.as_str())
                .is_some_and(|value| value == "tool_use")
    })
}

fn non_stream_response_has_stop_reason(value: &serde_json::Value) -> bool {
    value.get("stop_reason").is_some()
        || value.pointer("/message/stop_reason").is_some()
        || value.pointer("/data/stop_reason").is_some()
        || value.pointer("/response/stop_reason").is_some()
}

fn estimated_external_usage_from_parts(
    request_input_tokens: i32,
    output_tokens: i32,
    projection: Option<&ExternalUsageProjectionContext>,
    commit_cache_state: bool,
) -> EstimatedExternalUsage {
    let raw = CacheUsage {
        total_input_tokens: request_input_tokens.max(0),
        input_tokens: request_input_tokens.max(0),
        output_tokens: output_tokens.max(0),
        cache_creation_input_tokens: 0,
        cache_read_input_tokens: 0,
        cache_creation_5m_input_tokens: 0,
        cache_creation_1h_input_tokens: 0,
    };
    let mut usage_value = raw.to_anthropic_usage_json();
    if let Some(projected) =
        project_usage_value(&mut usage_value, projection, commit_cache_state, None)
    {
        return EstimatedExternalUsage {
            request_input_tokens: projected.request_input_tokens,
            raw,
            shaped: projected.shaped,
            reported: projected.reported,
            projected: true,
        };
    }
    EstimatedExternalUsage {
        request_input_tokens: request_input_tokens.max(0),
        raw,
        shaped: raw,
        reported: raw,
        projected: false,
    }
}

fn rewrite_sse_event_usage(
    event: &[u8],
    projection: Option<&ExternalUsageProjectionContext>,
    capture: Option<&Arc<SyncMutex<ExternalUsageCapture>>>,
) -> Vec<u8> {
    let Ok(text) = std::str::from_utf8(event) else {
        return event.to_vec();
    };
    let mut changed = false;
    let mut out = Vec::with_capacity(event.len());
    for line in text.split_inclusive('\n') {
        let trimmed_line_end = line.trim_end_matches(['\r', '\n']);
        let line_ending = &line[trimmed_line_end.len()..];
        let Some(data) = trimmed_line_end.strip_prefix("data:") else {
            out.extend_from_slice(line.as_bytes());
            continue;
        };
        let leading_ws_len = data.len().saturating_sub(data.trim_start().len());
        let (leading_ws, data_json) = data.split_at(leading_ws_len);
        let data_json = data_json.trim_end();
        if data_json == "[DONE]" {
            out.extend_from_slice(line.as_bytes());
            continue;
        }
        let Ok(mut value) = serde_json::from_str::<serde_json::Value>(data_json) else {
            out.extend_from_slice(line.as_bytes());
            continue;
        };
        let projected = process_usage_slots_in_sse_value(&mut value, projection, capture, true);
        if !projected.changed {
            out.extend_from_slice(line.as_bytes());
            continue;
        }
        changed = true;
        out.extend_from_slice(b"data:");
        out.extend_from_slice(leading_ws.as_bytes());
        out.extend_from_slice(
            serde_json::to_string(&value)
                .unwrap_or_else(|_| data_json.to_string())
                .as_bytes(),
        );
        out.extend_from_slice(line_ending.as_bytes());
    }
    if changed { out } else { event.to_vec() }
}

fn capture_sse_event_usage(
    event: &[u8],
    projection: Option<&ExternalUsageProjectionContext>,
    capture: Option<&Arc<SyncMutex<ExternalUsageCapture>>>,
) {
    let Ok(text) = std::str::from_utf8(event) else {
        return;
    };
    for line in text.split_inclusive('\n') {
        let trimmed_line_end = line.trim_end_matches(['\r', '\n']);
        let Some(data) = trimmed_line_end.strip_prefix("data:") else {
            continue;
        };
        let data_json = data.trim();
        if data_json.is_empty() || data_json == "[DONE]" {
            continue;
        }
        let Ok(mut value) = serde_json::from_str::<serde_json::Value>(data_json) else {
            continue;
        };
        let _ = process_usage_slots_in_sse_value(&mut value, projection, capture, false);
    }
}

fn record_external_usage_debug_sse_event(
    event: &[u8],
    capture: Option<&Arc<SyncMutex<ExternalUsageCapture>>>,
    plan: ExternalStreamProcessingPlan,
) {
    if !plan.usage_debug_enabled {
        return;
    }
    let Some(capture) = capture else {
        return;
    };
    let text = String::from_utf8_lossy(event);
    let mut event_name: Option<String> = None;
    let mut payload_type: Option<String> = None;
    let mut usage_candidates = Vec::new();
    let mut saw_usage = false;
    let mut data_lines_seen = 0u64;
    let mut done_events_seen = 0u64;
    let mut json_parse_errors = 0u64;

    for line in text.split_inclusive('\n') {
        let trimmed_line_end = line.trim_end_matches(['\r', '\n']);
        if let Some(value) = trimmed_line_end.strip_prefix("event:") {
            let value = value.trim();
            if !value.is_empty() {
                event_name = Some(value.to_string());
            }
            continue;
        }
        let Some(data) = trimmed_line_end.strip_prefix("data:") else {
            continue;
        };
        data_lines_seen = data_lines_seen.saturating_add(1);
        let data_json = data.trim();
        if data_json.is_empty() {
            continue;
        }
        if data_json == "[DONE]" {
            done_events_seen = done_events_seen.saturating_add(1);
            continue;
        }
        match serde_json::from_str::<serde_json::Value>(data_json) {
            Ok(value) => {
                payload_type = payload_type.or_else(|| {
                    value
                        .get("type")
                        .and_then(|value| value.as_str())
                        .map(str::to_string)
                });
                let candidates = collect_external_pool_usage_debug_candidates(&value);
                if !candidates.is_empty() {
                    saw_usage = true;
                    usage_candidates.extend(candidates);
                    if usage_candidates.len() > EXTERNAL_POOL_USAGE_DEBUG_USAGE_SAMPLE_LIMIT {
                        usage_candidates.truncate(EXTERNAL_POOL_USAGE_DEBUG_USAGE_SAMPLE_LIMIT);
                    }
                }
            }
            Err(_) => {
                json_parse_errors = json_parse_errors.saturating_add(1);
            }
        }
    }

    let mut capture = capture.lock();
    let debug = &mut capture.debug_stream;
    debug.events_seen = debug.events_seen.saturating_add(1);
    debug.data_lines_seen = debug.data_lines_seen.saturating_add(data_lines_seen);
    debug.done_events_seen = debug.done_events_seen.saturating_add(done_events_seen);
    debug.json_parse_errors = debug.json_parse_errors.saturating_add(json_parse_errors);
    debug.raw_stream_bytes_seen = debug
        .raw_stream_bytes_seen
        .saturating_add(event.len() as u64);
    if let Some(event_name) = event_name.as_deref().or(payload_type.as_deref()) {
        *debug.event_types.entry(event_name.to_string()).or_default() += 1;
    }
    if saw_usage {
        debug.usage_events_seen = debug.usage_events_seen.saturating_add(1);
        for candidate in &usage_candidates {
            *debug.usage_paths.entry(candidate.path.clone()).or_default() += 1;
        }
        if debug.raw_usage_event_samples.len() < EXTERNAL_POOL_USAGE_DEBUG_USAGE_SAMPLE_LIMIT {
            let raw_event_cap = event
                .len()
                .min(EXTERNAL_POOL_USAGE_DEBUG_EVENT_SAMPLE_BYTES);
            let raw_event_preview = &event[..raw_event_cap];
            debug
                .raw_usage_event_samples
                .push(ExternalUsageDebugRawEventSample {
                    event: event_name,
                    payload_type,
                    raw_event_utf8: String::from_utf8_lossy(raw_event_preview).to_string(),
                    raw_event_base64: BASE64_STANDARD.encode(raw_event_preview),
                    raw_event_truncated: event.len() > raw_event_cap,
                    usage_candidates,
                });
        }
    }
    let max_preview = plan.usage_debug_max_body_bytes;
    if max_preview > 0 && debug.raw_stream_preview_base64.len() < max_preview.saturating_mul(2) {
        let existing = BASE64_STANDARD
            .decode(debug.raw_stream_preview_base64.as_bytes())
            .unwrap_or_default();
        if existing.len() < max_preview {
            let remaining = max_preview - existing.len();
            let append = &event[..event.len().min(remaining)];
            let mut combined = existing;
            combined.extend_from_slice(append);
            debug.raw_stream_preview_base64 = BASE64_STANDARD.encode(&combined);
            debug.raw_stream_preview_utf8 = String::from_utf8_lossy(&combined).to_string();
            if event.len() > append.len() {
                debug.raw_stream_preview_truncated = true;
            }
        } else {
            debug.raw_stream_preview_truncated = true;
        }
    }
    if max_preview > 0 && debug.raw_stream_bytes_seen as usize > max_preview {
        debug.raw_stream_preview_truncated = true;
    }
}

#[derive(Debug, Clone, Copy)]
enum ExternalWireDebugStreamSide {
    RawUpstream,
    ProcessedDownstream,
}

impl ExternalWireDebugSseCapture {
    fn append_preview(&mut self, bytes: &[u8], max_preview: usize) {
        self.bytes_seen = self.bytes_seen.saturating_add(bytes.len() as u64);
        if max_preview == 0 {
            return;
        }
        let existing = BASE64_STANDARD
            .decode(self.preview_base64.as_bytes())
            .unwrap_or_default();
        if existing.len() >= max_preview {
            self.preview_truncated = true;
            return;
        }
        let remaining = max_preview - existing.len();
        let append = &bytes[..bytes.len().min(remaining)];
        let mut combined = existing;
        combined.extend_from_slice(append);
        self.preview_base64 = BASE64_STANDARD.encode(&combined);
        self.preview_utf8 = String::from_utf8_lossy(&combined).to_string();
        if append.len() < bytes.len() || self.bytes_seen as usize > max_preview {
            self.preview_truncated = true;
        }
    }
}

fn record_external_wire_debug_sse_bytes(
    bytes: &[u8],
    capture: Option<&Arc<SyncMutex<ExternalUsageCapture>>>,
    plan: ExternalStreamProcessingPlan,
    side: ExternalWireDebugStreamSide,
) {
    if !plan.wire_debug_enabled {
        return;
    }
    let Some(capture) = capture else {
        return;
    };
    let mut capture = capture.lock();
    let target = match side {
        ExternalWireDebugStreamSide::RawUpstream => &mut capture.wire_debug.raw_upstream_stream,
        ExternalWireDebugStreamSide::ProcessedDownstream => {
            &mut capture.wire_debug.processed_downstream_stream
        }
    };
    if matches!(side, ExternalWireDebugStreamSide::ProcessedDownstream) {
        target.chunks_seen = target.chunks_seen.saturating_add(1);
        if bytes.is_empty() {
            target.empty_outputs_seen = target.empty_outputs_seen.saturating_add(1);
            return;
        }
    }
    target.append_preview(bytes, plan.wire_debug_max_body_bytes);
    let mut offset = 0usize;
    while let Some((idx, delimiter_len)) = find_sse_event_delimiter(&bytes[offset..]) {
        let event_end = offset + idx + delimiter_len;
        external_pool_wire_debug_observe_sse_event(&bytes[offset..event_end], target);
        offset = event_end;
    }
    if offset < bytes.len() {
        target.json_parse_errors = target.json_parse_errors.saturating_add(1);
    }
}

fn external_pool_wire_debug_observe_sse_event(
    event: &[u8],
    target: &mut ExternalWireDebugSseCapture,
) {
    let event_index = target.events_seen.saturating_add(1);
    target.events_seen = target.events_seen.saturating_add(1);
    let text = String::from_utf8_lossy(event);
    let mut event_name: Option<String> = None;
    let mut payload_type: Option<String> = None;
    let mut usage_candidates = Vec::new();
    let mut saw_usage = false;

    for line in text.split_inclusive('\n') {
        let trimmed_line_end = line.trim_end_matches(['\r', '\n']);
        if let Some(value) = trimmed_line_end.strip_prefix("event:") {
            let value = value.trim();
            if !value.is_empty() {
                event_name = Some(value.to_string());
            }
            continue;
        }
        let Some(data) = trimmed_line_end.strip_prefix("data:") else {
            continue;
        };
        target.data_lines_seen = target.data_lines_seen.saturating_add(1);
        let data_json = data.trim();
        if data_json.is_empty() {
            continue;
        }
        if data_json == "[DONE]" {
            target.done_events_seen = target.done_events_seen.saturating_add(1);
            continue;
        }
        match serde_json::from_str::<serde_json::Value>(data_json) {
            Ok(value) => {
                payload_type = payload_type.or_else(|| {
                    value
                        .get("type")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_string)
                });
                external_pool_wire_debug_record_sse_semantic(
                    &mut target.semantic,
                    event_index,
                    &value,
                );
                let candidates = collect_external_pool_usage_debug_candidates(&value);
                if !candidates.is_empty() {
                    saw_usage = true;
                    usage_candidates.extend(candidates);
                    if usage_candidates.len() > EXTERNAL_POOL_WIRE_DEBUG_USAGE_SAMPLE_LIMIT {
                        usage_candidates.truncate(EXTERNAL_POOL_WIRE_DEBUG_USAGE_SAMPLE_LIMIT);
                    }
                }
            }
            Err(_) => {
                target.json_parse_errors = target.json_parse_errors.saturating_add(1);
            }
        }
    }

    if let Some(event_name) = event_name.as_deref().or(payload_type.as_deref()) {
        *target
            .event_types
            .entry(event_name.to_string())
            .or_default() += 1;
    }
    if saw_usage {
        target.usage_events_seen = target.usage_events_seen.saturating_add(1);
        for candidate in &usage_candidates {
            *target
                .usage_paths
                .entry(candidate.path.clone())
                .or_default() += 1;
        }
        if target.usage_event_samples.len() < EXTERNAL_POOL_WIRE_DEBUG_USAGE_SAMPLE_LIMIT {
            let raw_event_cap = event.len().min(EXTERNAL_POOL_WIRE_DEBUG_EVENT_SAMPLE_BYTES);
            let raw_event_preview = &event[..raw_event_cap];
            target
                .usage_event_samples
                .push(ExternalUsageDebugRawEventSample {
                    event: event_name,
                    payload_type,
                    raw_event_utf8: String::from_utf8_lossy(raw_event_preview).to_string(),
                    raw_event_base64: BASE64_STANDARD.encode(raw_event_preview),
                    raw_event_truncated: event.len() > raw_event_cap,
                    usage_candidates,
                });
        }
    }
}

fn external_pool_wire_debug_record_sse_semantic(
    summary: &mut ExternalWireDebugSseSemanticSummary,
    event_index: u64,
    value: &serde_json::Value,
) {
    if let Some(stop_reason) = external_stop_reason_from_value(value) {
        summary.last_stop_reason = Some(stop_reason);
    }
    match value.get("type").and_then(serde_json::Value::as_str) {
        Some("message_start") => {
            summary.message_start_events = summary.message_start_events.saturating_add(1);
        }
        Some("message_delta") => {
            summary.message_delta_events = summary.message_delta_events.saturating_add(1);
        }
        Some("message_stop") => {
            summary.message_stop_events = summary.message_stop_events.saturating_add(1);
        }
        Some("content_block_start") => {
            summary.content_block_start_events =
                summary.content_block_start_events.saturating_add(1);
            let block = value.get("content_block");
            match block
                .and_then(|block| block.get("type"))
                .and_then(serde_json::Value::as_str)
            {
                Some("text") => {
                    summary.text_block_start_events =
                        summary.text_block_start_events.saturating_add(1);
                    if let Some(text) = block
                        .and_then(|block| block.get("text"))
                        .and_then(serde_json::Value::as_str)
                    {
                        let chars = text.chars().count() as u64;
                        summary.text_block_start_chars =
                            summary.text_block_start_chars.saturating_add(chars);
                        if chars > 0 {
                            external_pool_wire_debug_mark_visible_text(summary, event_index);
                            external_pool_wire_debug_mark_semantic_output(summary, event_index);
                        }
                    }
                }
                Some("thinking") => {
                    summary.thinking_block_start_events =
                        summary.thinking_block_start_events.saturating_add(1);
                    if let Some(thinking) = block
                        .and_then(|block| block.get("thinking"))
                        .and_then(serde_json::Value::as_str)
                    {
                        let chars = thinking.chars().count() as u64;
                        summary.thinking_block_start_chars =
                            summary.thinking_block_start_chars.saturating_add(chars);
                        if chars > 0 {
                            external_pool_wire_debug_mark_semantic_output(summary, event_index);
                        }
                    }
                }
                Some("redacted_thinking") => {
                    summary.redacted_thinking_block_start_events = summary
                        .redacted_thinking_block_start_events
                        .saturating_add(1);
                    if let Some(data) = block
                        .and_then(|block| block.get("data"))
                        .and_then(serde_json::Value::as_str)
                    {
                        let chars = data.chars().count() as u64;
                        summary.redacted_thinking_block_start_chars = summary
                            .redacted_thinking_block_start_chars
                            .saturating_add(chars);
                        if chars > 0 {
                            external_pool_wire_debug_mark_semantic_output(summary, event_index);
                        }
                    }
                }
                Some("tool_use") => {
                    summary.tool_use_block_start_events =
                        summary.tool_use_block_start_events.saturating_add(1);
                    external_pool_wire_debug_mark_semantic_output(summary, event_index);
                }
                Some("server_tool_use") => {
                    summary.server_tool_use_block_start_events =
                        summary.server_tool_use_block_start_events.saturating_add(1);
                    external_pool_wire_debug_mark_semantic_output(summary, event_index);
                }
                _ => {}
            }
        }
        Some("content_block_delta") => {
            summary.content_block_delta_events =
                summary.content_block_delta_events.saturating_add(1);
            match value
                .get("delta")
                .and_then(|delta| delta.get("type"))
                .and_then(serde_json::Value::as_str)
            {
                Some("text_delta") => {
                    summary.text_delta_events = summary.text_delta_events.saturating_add(1);
                    if let Some(text) = value
                        .pointer("/delta/text")
                        .and_then(serde_json::Value::as_str)
                    {
                        let chars = text.chars().count() as u64;
                        summary.text_delta_chars = summary.text_delta_chars.saturating_add(chars);
                        if chars > 0 {
                            external_pool_wire_debug_mark_visible_text(summary, event_index);
                            external_pool_wire_debug_mark_semantic_output(summary, event_index);
                        }
                    }
                }
                Some("thinking_delta") => {
                    summary.thinking_delta_events = summary.thinking_delta_events.saturating_add(1);
                    if let Some(thinking) = value
                        .pointer("/delta/thinking")
                        .and_then(serde_json::Value::as_str)
                    {
                        let chars = thinking.chars().count() as u64;
                        summary.thinking_delta_chars =
                            summary.thinking_delta_chars.saturating_add(chars);
                        if chars > 0 {
                            external_pool_wire_debug_mark_semantic_output(summary, event_index);
                        }
                    }
                }
                Some("signature_delta") => {
                    summary.signature_delta_events =
                        summary.signature_delta_events.saturating_add(1);
                }
                Some("input_json_delta") => {
                    summary.input_json_delta_events =
                        summary.input_json_delta_events.saturating_add(1);
                    if let Some(partial_json) = value
                        .pointer("/delta/partial_json")
                        .and_then(serde_json::Value::as_str)
                    {
                        let chars = partial_json.chars().count() as u64;
                        summary.input_json_delta_chars =
                            summary.input_json_delta_chars.saturating_add(chars);
                        if chars > 0 {
                            external_pool_wire_debug_mark_semantic_output(summary, event_index);
                        }
                    }
                }
                _ => {}
            }
        }
        Some("content_block_stop") => {
            summary.content_block_stop_events = summary.content_block_stop_events.saturating_add(1);
        }
        Some("error") => {
            summary.error_events = summary.error_events.saturating_add(1);
        }
        Some("ping") => {
            summary.ping_events = summary.ping_events.saturating_add(1);
        }
        _ => {}
    }
}

fn external_pool_wire_debug_mark_visible_text(
    summary: &mut ExternalWireDebugSseSemanticSummary,
    event_index: u64,
) {
    if summary.first_visible_text_event_index.is_none() {
        summary.first_visible_text_event_index = Some(event_index);
    }
}

fn external_pool_wire_debug_mark_semantic_output(
    summary: &mut ExternalWireDebugSseSemanticSummary,
    event_index: u64,
) {
    if summary.first_semantic_output_event_index.is_none() {
        summary.first_semantic_output_event_index = Some(event_index);
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct SseUsageProcessingResult {
    changed: bool,
}

fn process_usage_slots_in_sse_value(
    value: &mut serde_json::Value,
    projection: Option<&ExternalUsageProjectionContext>,
    capture: Option<&Arc<SyncMutex<ExternalUsageCapture>>>,
    rewrite: bool,
) -> SseUsageProcessingResult {
    let mut result = SseUsageProcessingResult::default();
    update_external_usage_capture_stop_reason(capture, external_stop_reason_from_value(value));
    let mut handled_top_level = false;
    if let Some(usage) = value.get_mut("usage") {
        handled_top_level = true;
        result.changed |= process_single_usage_value(usage, projection, capture, rewrite, true);
    }
    if let Some(usage) = value
        .get_mut("message")
        .and_then(|message| message.get_mut("usage"))
    {
        result.changed |= process_single_usage_value(usage, projection, capture, rewrite, false);
    }
    let delta_usage = (!handled_top_level)
        .then(|| {
            value
                .get_mut("delta")
                .and_then(|delta| delta.get_mut("usage"))
        })
        .flatten();
    if let Some(usage) = delta_usage {
        result.changed |= process_single_usage_value(usage, projection, capture, rewrite, true);
    }
    result
}

fn process_single_usage_value(
    usage: &mut serde_json::Value,
    projection: Option<&ExternalUsageProjectionContext>,
    capture: Option<&Arc<SyncMutex<ExternalUsageCapture>>>,
    rewrite: bool,
    commit_cache_state: bool,
) -> bool {
    // Normalize OpenAI-compatible usage before projection/capture. External pools
    // may return either Anthropic usage fields or prompt/completion token fields.
    // When rewriting is disabled this only changes the parsed event copy, not
    // the bytes forwarded to the downstream client.
    let normalized = normalize_external_usage_value(usage);
    let raw_usage = normalized.usage;
    let response_output_estimate = external_usage_capture_output_estimate(capture);
    let Some(projected_usage) = project_usage_value(
        usage,
        projection,
        commit_cache_state,
        response_output_estimate,
    ) else {
        update_external_usage_capture(capture, raw_usage, raw_usage, raw_usage, false);
        return normalized.changed && rewrite;
    };
    update_external_usage_capture_request_input(
        capture,
        Some(projected_usage.request_input_tokens),
    );
    update_external_usage_capture(
        capture,
        raw_usage,
        Some(projected_usage.shaped),
        Some(projected_usage.reported),
        true,
    );
    rewrite
}

struct ExternalAnthropicTranscriptState {
    force_hide_thinking: bool,
    hidden_text: HiddenExternalThinkingText,
    sanitizer: ToolTranscriptSanitizer,
    thinking_sanitizer: ToolTranscriptSanitizer,
    current_text_index: Option<u64>,
    current_text_visible: bool,
    current_text_suppressed: bool,
    buffered_thinking: Option<ExternalBufferedThinkingBlock>,
    fatal: bool,
    pending_fatal_error: Option<String>,
    request_id: Option<String>,
    error_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExternalBufferedThinkingKind {
    Thinking,
    Redacted,
}

struct ExternalBufferedThinkingBlock {
    kind: ExternalBufferedThinkingKind,
    events: Vec<Vec<u8>>,
    content: String,
    integrity_values: Vec<String>,
    buffered_bytes: usize,
    overflow: bool,
}

impl ExternalBufferedThinkingBlock {
    fn new(kind: ExternalBufferedThinkingKind, event: &[u8], content: Option<&str>) -> Self {
        let mut block = Self {
            kind,
            events: Vec::new(),
            content: String::new(),
            integrity_values: Vec::new(),
            buffered_bytes: 0,
            overflow: false,
        };
        block.push_event(event);
        if let Some(content) = content {
            block.push_content(content);
        }
        block
    }

    fn reserve(&mut self, bytes: usize) -> bool {
        if self.overflow
            || self.buffered_bytes.saturating_add(bytes) > EXTERNAL_POOL_MAX_SSE_EVENT_BUFFER_BYTES
        {
            if !self.overflow {
                tracing::warn!(
                    buffered_bytes = self.buffered_bytes.saturating_add(bytes),
                    max_buffered_bytes = EXTERNAL_POOL_MAX_SSE_EVENT_BUFFER_BYTES,
                    "external thinking block exceeded bounded atomic buffer and was suppressed"
                );
            }
            self.overflow = true;
            self.events.clear();
            self.content.clear();
            self.integrity_values.clear();
            return false;
        }
        self.buffered_bytes = self.buffered_bytes.saturating_add(bytes);
        true
    }

    fn push_event(&mut self, event: &[u8]) {
        if self.reserve(event.len()) {
            self.events.push(event.to_vec());
        }
    }

    fn push_content(&mut self, content: &str) {
        if self.reserve(content.len()) {
            self.content.push_str(content);
        }
    }

    fn push_integrity_value(&mut self, value: &str) {
        if self.reserve(value.len()) {
            self.integrity_values.push(value.to_string());
        }
    }
}

impl ExternalAnthropicTranscriptState {
    #[cfg(test)]
    fn new(known_tool_names: impl IntoIterator<Item = String>) -> Self {
        Self::new_with_error_context(known_tool_names, None, None)
    }

    fn new_with_error_context(
        known_tool_names: impl IntoIterator<Item = String>,
        request_id: Option<String>,
        error_id: Option<String>,
    ) -> Self {
        let known_tool_names = known_tool_names.into_iter().collect::<Vec<_>>();
        Self {
            force_hide_thinking: false,
            hidden_text: HiddenExternalThinkingText::default(),
            sanitizer: ToolTranscriptSanitizer::new(known_tool_names.iter().cloned()),
            thinking_sanitizer: ToolTranscriptSanitizer::new(known_tool_names),
            current_text_index: None,
            current_text_visible: false,
            current_text_suppressed: false,
            buffered_thinking: None,
            fatal: false,
            pending_fatal_error: None,
            request_id,
            error_id,
        }
    }

    fn with_force_hide_thinking(mut self, enabled: bool) -> Self {
        self.force_hide_thinking = enabled;
        self
    }

    fn process(&mut self, event: &[u8]) -> Vec<u8> {
        if self.fatal {
            return Vec::new();
        }
        let Some(mut value) = external_sse_data_value(event) else {
            return event.to_vec();
        };
        let event_type = value
            .get("type")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default();

        if self.buffered_thinking.is_some() {
            match event_type {
                "content_block_delta" => {
                    let delta_type = value
                        .pointer("/delta/type")
                        .and_then(serde_json::Value::as_str);
                    let content = (delta_type == Some("thinking_delta"))
                        .then(|| {
                            value
                                .pointer("/delta/thinking")
                                .and_then(serde_json::Value::as_str)
                        })
                        .flatten();
                    let integrity = (delta_type == Some("signature_delta"))
                        .then(|| {
                            value
                                .pointer("/delta/signature")
                                .and_then(serde_json::Value::as_str)
                        })
                        .flatten();
                    let overflow = {
                        let block = self
                            .buffered_thinking
                            .as_mut()
                            .expect("buffered thinking exists");
                        block.push_event(event);
                        if let Some(content) = content {
                            block.push_content(content);
                        }
                        if let Some(integrity) = integrity {
                            block.push_integrity_value(integrity);
                        }
                        block.overflow
                    };
                    if overflow {
                        self.buffered_thinking = None;
                        return self.fail_atomic_thinking_buffer();
                    }
                    return Vec::new();
                }
                "content_block_stop" => {
                    if let Some(block) = self.buffered_thinking.as_mut() {
                        block.push_event(event);
                    }
                    return self.finish_buffered_thinking(true);
                }
                "content_block_start" | "message_delta" | "message_stop" | "error" => {
                    let mut out = self.finish_buffered_thinking(false);
                    out.extend(self.process(event));
                    return out;
                }
                "ping" => return event.to_vec(),
                _ => {
                    let overflow = if let Some(block) = self.buffered_thinking.as_mut() {
                        block.push_event(event);
                        block.overflow
                    } else {
                        false
                    };
                    if overflow {
                        self.buffered_thinking = None;
                        return self.fail_atomic_thinking_buffer();
                    }
                    return Vec::new();
                }
            }
        }

        match event_type {
            "content_block_start" => {
                let mut out = self.flush_segment(false);
                if self.fatal {
                    return out;
                }
                let block_type = value
                    .pointer("/content_block/type")
                    .and_then(serde_json::Value::as_str);
                self.reset_text_block();
                if block_type == Some("text") {
                    self.current_text_index =
                        value.get("index").and_then(serde_json::Value::as_u64);
                    if let Some(text) = value
                        .pointer("/content_block/text")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_string)
                    {
                        let suppressed_before = self.sanitizer.suppressed_blocks();
                        let safe = self.sanitizer.push(&text);
                        if self.sanitizer.suppressed_blocks() > suppressed_before {
                            out.extend(self.fail_protocol_contamination());
                            return out;
                        }
                        self.current_text_visible = !safe.is_empty();
                        if safe != text {
                            value["content_block"]["text"] = serde_json::Value::String(safe);
                            out.extend(rewrite_external_sse_data_value(event, &value));
                            return out;
                        }
                    }
                } else if matches!(block_type, Some("thinking" | "redacted_thinking")) {
                    let kind = if block_type == Some("thinking") {
                        ExternalBufferedThinkingKind::Thinking
                    } else {
                        ExternalBufferedThinkingKind::Redacted
                    };
                    let content = match kind {
                        ExternalBufferedThinkingKind::Thinking => value
                            .pointer("/content_block/thinking")
                            .and_then(serde_json::Value::as_str),
                        ExternalBufferedThinkingKind::Redacted => value
                            .pointer("/content_block/data")
                            .and_then(serde_json::Value::as_str),
                    };
                    let mut buffered = ExternalBufferedThinkingBlock::new(kind, event, content);
                    if let Some(signature) = value
                        .pointer("/content_block/signature")
                        .and_then(serde_json::Value::as_str)
                        .filter(|signature| !signature.is_empty())
                    {
                        buffered.push_integrity_value(signature);
                    }
                    if buffered.overflow {
                        return self.fail_atomic_thinking_buffer();
                    }
                    self.buffered_thinking = Some(buffered);
                    return out;
                }
                out.extend_from_slice(event);
                out
            }
            "content_block_delta"
                if value
                    .pointer("/delta/type")
                    .and_then(serde_json::Value::as_str)
                    == Some("text_delta") =>
            {
                if let Some(index) = value.get("index").and_then(serde_json::Value::as_u64) {
                    self.current_text_index = Some(index);
                }
                let Some(text) = value
                    .pointer("/delta/text")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_string)
                else {
                    return event.to_vec();
                };
                let before = self.sanitizer.suppressed_blocks();
                let safe = self.sanitizer.push(&text);
                let suppressed = self.sanitizer.suppressed_blocks() > before;
                self.current_text_suppressed |= suppressed;
                if suppressed {
                    return self.fail_protocol_contamination();
                }
                if safe.is_empty() {
                    return Vec::new();
                }
                self.current_text_visible = true;
                if safe == text {
                    return event.to_vec();
                }
                value["delta"]["text"] = serde_json::Value::String(safe);
                rewrite_external_sse_data_value(event, &value)
            }
            "content_block_delta" => {
                let mut out = self.flush_segment(false);
                if self.fatal {
                    return out;
                }
                match value
                    .pointer("/delta/type")
                    .and_then(serde_json::Value::as_str)
                {
                    Some("thinking_delta") => {
                        let Some(thinking) = value
                            .pointer("/delta/thinking")
                            .and_then(serde_json::Value::as_str)
                            .map(str::to_string)
                        else {
                            return out;
                        };
                        let suppressed_before = self.thinking_sanitizer.suppressed_blocks();
                        let mut safe = self.thinking_sanitizer.push(&thinking);
                        safe.push_str(&self.thinking_sanitizer.finish());
                        if self.thinking_sanitizer.suppressed_blocks() > suppressed_before {
                            out.extend(self.fail_protocol_contamination());
                            return out;
                        }
                        if !safe.is_empty() {
                            value["delta"]["thinking"] = serde_json::Value::String(safe);
                            out.extend(rewrite_external_sse_data_value(event, &value));
                        }
                    }
                    Some("signature_delta") => {
                        if let Some(signature) = value
                            .pointer("/delta/signature")
                            .and_then(serde_json::Value::as_str)
                        {
                            let suppressed_before = self.thinking_sanitizer.suppressed_blocks();
                            let _ = self.thinking_sanitizer.push(signature);
                            let _ = self.thinking_sanitizer.finish();
                            if self.thinking_sanitizer.suppressed_blocks() > suppressed_before {
                                out.extend(self.fail_protocol_contamination());
                                return out;
                            }
                        }
                        tracing::warn!("suppressed orphan external signature delta");
                    }
                    _ => out.extend_from_slice(event),
                }
                out
            }
            "content_block_stop" => {
                let mut out = self.flush_segment(false);
                if self.fatal {
                    return out;
                }
                self.reset_text_block();
                out.extend_from_slice(event);
                out
            }
            "message_delta" | "message_stop" | "error" => {
                let mut out = self.flush_segment(true);
                if self.fatal {
                    return out;
                }
                self.reset_text_block();
                out.extend_from_slice(event);
                out
            }
            _ => event.to_vec(),
        }
    }

    fn finish(&mut self) -> Vec<u8> {
        if self.fatal {
            return Vec::new();
        }
        let mut out = self.finish_buffered_thinking(false);
        out.extend(self.flush_segment(true));
        self.reset_text_block();
        out
    }

    fn finish_buffered_thinking(&mut self, complete: bool) -> Vec<u8> {
        let Some(block) = self.buffered_thinking.take() else {
            return Vec::new();
        };
        if block.overflow {
            return self.fail_atomic_thinking_buffer();
        }

        let suppressed_before = self.thinking_sanitizer.suppressed_blocks();
        let _ = self.thinking_sanitizer.push(&block.content);
        let _ = self.thinking_sanitizer.finish();
        for integrity in &block.integrity_values {
            let _ = self.thinking_sanitizer.push(integrity);
            let _ = self.thinking_sanitizer.finish();
        }
        let polluted = self.thinking_sanitizer.suppressed_blocks() > suppressed_before;
        let signed = !block.integrity_values.is_empty();
        if polluted {
            tracing::warn!(
                thinking_block_kind = ?block.kind,
                signed,
                buffered_bytes = block.buffered_bytes,
                "suppressed polluted external thinking block atomically"
            );
            return self.fail_protocol_contamination();
        }
        if !complete || block.events.len() < 2 {
            return Vec::new();
        }
        block.events.concat()
    }

    fn fail_atomic_thinking_buffer(&mut self) -> Vec<u8> {
        const DETAIL: &str = "external thinking block exceeded bounded atomic buffer";
        self.fail_with_processing_error(DETAIL)
    }

    fn fail_protocol_contamination(&mut self) -> Vec<u8> {
        self.fail_with_processing_error(RESPONSE_PROTOCOL_CONTAMINATION_DETAIL)
    }

    fn fail_with_processing_error(&mut self, detail: &str) -> Vec<u8> {
        self.buffered_thinking = None;
        self.fatal = true;
        self.pending_fatal_error = Some(detail.to_string());
        external_safe_processing_error_event(self.request_id.as_deref(), self.error_id.as_deref())
    }

    fn take_pending_fatal_error(&mut self) -> Option<String> {
        self.pending_fatal_error.take()
    }

    fn flush_segment(&mut self, finish: bool) -> Vec<u8> {
        let before = self.sanitizer.suppressed_blocks();
        let pending = if finish {
            self.sanitizer.finish()
        } else {
            self.sanitizer.structured_tool_boundary()
        };
        let suppressed = self.sanitizer.suppressed_blocks() > before;
        self.current_text_suppressed |= suppressed;

        if suppressed {
            return self.fail_protocol_contamination();
        }

        let mut out = Vec::new();
        if let Some(index) = self.current_text_index.filter(|_| !pending.is_empty()) {
            out.extend(external_text_delta_event(index, &pending));
            self.current_text_visible = true;
        }
        out
    }

    fn reset_text_block(&mut self) {
        self.current_text_index = None;
        self.current_text_visible = false;
        self.current_text_suppressed = false;
    }
}

fn external_sse_data_value(event: &[u8]) -> Option<serde_json::Value> {
    let text = std::str::from_utf8(event).ok()?;
    let mut data = String::new();
    let mut saw_data = false;
    for line in text.lines() {
        let Some(value) = line.trim_end_matches('\r').strip_prefix("data:") else {
            continue;
        };
        if saw_data {
            data.push('\n');
        }
        saw_data = true;
        data.push_str(value.strip_prefix(' ').unwrap_or(value));
    }
    let data = data.trim();
    (!data.is_empty() && data != "[DONE]")
        .then(|| serde_json::from_str::<serde_json::Value>(data).ok())
        .flatten()
}

fn rewrite_external_sse_data_value(event: &[u8], value: &serde_json::Value) -> Vec<u8> {
    let Ok(text) = std::str::from_utf8(event) else {
        return event.to_vec();
    };
    let Ok(serialized) = serde_json::to_string(value) else {
        return event.to_vec();
    };
    let mut replaced = false;
    let mut out = Vec::with_capacity(event.len());
    for line in text.split_inclusive('\n') {
        let trimmed_line_end = line.trim_end_matches(['\r', '\n']);
        let line_ending = &line[trimmed_line_end.len()..];
        let Some(data) = trimmed_line_end.strip_prefix("data:") else {
            out.extend_from_slice(line.as_bytes());
            continue;
        };
        if replaced {
            continue;
        }
        if data.trim().is_empty() || data.trim() == "[DONE]" {
            out.extend_from_slice(line.as_bytes());
            continue;
        }
        let leading_ws_len = data.len().saturating_sub(data.trim_start().len());
        out.extend_from_slice(b"data:");
        out.extend_from_slice(&data.as_bytes()[..leading_ws_len]);
        out.extend_from_slice(serialized.as_bytes());
        out.extend_from_slice(line_ending.as_bytes());
        replaced = true;
    }
    if replaced { out } else { event.to_vec() }
}

#[derive(Default)]
struct HiddenExternalThinkingText {
    filter: crate::anthropic::thinking_display::HiddenThinkingTextFilter,
    index: Option<u64>,
}

fn hide_external_sse_thinking(bytes: &[u8], text: &mut HiddenExternalThinkingText) -> Vec<u8> {
    let mut output = Vec::with_capacity(bytes.len());
    let mut offset = 0;
    while offset < bytes.len() {
        let end = find_sse_event_delimiter(&bytes[offset..])
            .map(|(index, len)| offset + index + len)
            .unwrap_or(bytes.len());
        let event = &bytes[offset..end];
        let mut rewritten = None;
        if let Some(mut value) = external_sse_data_value(event) {
            match value["type"].as_str() {
                Some("content_block_start") if value["content_block"]["type"] == "text" => {
                    text.filter = Default::default();
                    text.index = value["index"].as_u64();
                    if let Some(content) = value["content_block"]["text"].as_str() {
                        value["content_block"]["text"] =
                            serde_json::json!(text.filter.push(content));
                        rewritten = Some(rewrite_external_sse_data_value(event, &value));
                    }
                }
                Some("content_block_delta") if value["delta"]["type"] == "text_delta" => {
                    if let Some(content) = value["delta"]["text"].as_str() {
                        value["delta"]["text"] = serde_json::json!(text.filter.push(content));
                        rewritten = Some(rewrite_external_sse_data_value(event, &value));
                    }
                }
                Some("content_block_stop" | "message_stop" | "message_delta" | "error") => {
                    if let Some(index) = text.index.take() {
                        let pending = text.filter.finish();
                        if !pending.is_empty() {
                            output.extend(external_text_delta_event(index, &pending));
                        }
                    }
                }
                _ => {}
            }
            let target = match value["type"].as_str() {
                Some("content_block_start") if value["content_block"]["type"] == "thinking" => {
                    Some(&mut value["content_block"])
                }
                Some("content_block_delta") if value["delta"]["type"] == "thinking_delta" => {
                    Some(&mut value["delta"])
                }
                _ => None,
            };
            if let Some(target) = target {
                target["thinking"] = serde_json::json!("");
                rewritten = Some(rewrite_external_sse_data_value(event, &value));
            }
        }
        output.extend_from_slice(rewritten.as_deref().unwrap_or(event));
        offset = end;
    }
    output
}

fn external_text_delta_event(index: u64, text: &str) -> Vec<u8> {
    let value = serde_json::json!({
        "type": "content_block_delta",
        "index": index,
        "delta": {"type": "text_delta", "text": text},
    });
    format!("event: content_block_delta\ndata: {value}\n\n").into_bytes()
}

fn external_safe_processing_error_event(
    request_id: Option<&str>,
    error_id: Option<&str>,
) -> Vec<u8> {
    let message = error_id
        .map(|error_id| {
            envelope::public_message_with_error_id(
                envelope::PUBLIC_PROCESSING_FAILED_MESSAGE,
                error_id,
            )
        })
        .unwrap_or_else(|| envelope::PUBLIC_PROCESSING_FAILED_MESSAGE.to_string());
    let mut value = serde_json::json!({
        "type": "error",
        "error": {"type": "api_error", "message": message},
    });
    if let Some(request_id) = request_id {
        value["request_id"] = serde_json::Value::String(request_id.to_string());
    }
    format!("event: error\ndata: {value}\n\n").into_bytes()
}

#[cfg(test)]
fn process_sse_event_with_plan(
    event: &[u8],
    projection: Option<&ExternalUsageProjectionContext>,
    capture: Option<&Arc<SyncMutex<ExternalUsageCapture>>>,
    stream_error_mask: Option<&ExternalStreamErrorMask>,
    plan: ExternalStreamProcessingPlan,
) -> Vec<u8> {
    process_sse_event_with_plan_and_transcript(
        event,
        projection,
        capture,
        stream_error_mask,
        plan,
        None,
        None,
    )
}

fn process_sse_event_with_plan_and_transcript(
    event: &[u8],
    projection: Option<&ExternalUsageProjectionContext>,
    capture: Option<&Arc<SyncMutex<ExternalUsageCapture>>>,
    stream_error_mask: Option<&ExternalStreamErrorMask>,
    plan: ExternalStreamProcessingPlan,
    transcript_state: Option<&mut ExternalAnthropicTranscriptState>,
    client_model: Option<&str>,
) -> Vec<u8> {
    if let Some(capture) = capture {
        capture.lock().upstream_usage.observe_sse(event);
    }
    record_external_usage_debug_sse_event(event, capture, plan);
    record_external_wire_debug_sse_bytes(
        event,
        capture,
        plan,
        ExternalWireDebugStreamSide::RawUpstream,
    );
    let repaired = capture.and_then(|capture| zero_usage_repair::repair_sse_event(event, capture));
    let event: &[u8] = repaired.as_deref().unwrap_or(event);
    let masked = plan
        .mask_errors
        .then(|| maybe_mask_external_stream_error_event(event, capture, stream_error_mask))
        .flatten();
    let output = if let Some(masked) = masked {
        transcript_state
            .map(|state| process_external_transcript_state(state, &masked, capture))
            .unwrap_or(masked)
    } else {
        let processed = if projection.is_some() {
            rewrite_sse_event_usage(event, projection, capture)
        } else {
            if plan.capture_usage {
                capture_sse_event_usage(event, projection, capture);
            }
            event.to_vec()
        };
        if let Some(state) = transcript_state {
            process_external_transcript_state(state, &processed, capture)
        } else {
            processed
        }
    };
    let model_rewrite = response_model::process_sse_event_model(&output, client_model);
    if let (Some(model), Some(capture)) = (model_rewrite.upstream_model, capture) {
        capture.lock().upstream_response_model.get_or_insert(model);
    }
    let output = model_rewrite.rewritten.unwrap_or(output);
    let output = settle_external_sse_delivery(&output, capture);
    record_external_wire_debug_sse_bytes(
        &output,
        capture,
        plan,
        ExternalWireDebugStreamSide::ProcessedDownstream,
    );
    update_external_usage_capture_output_estimate(
        capture,
        estimate_external_stream_output_tokens(&Bytes::from(output.clone())),
    );
    output
}

fn process_external_transcript_state(
    state: &mut ExternalAnthropicTranscriptState,
    event: &[u8],
    capture: Option<&Arc<SyncMutex<ExternalUsageCapture>>>,
) -> Vec<u8> {
    let output = state.process(event);
    capture_external_transcript_fatal_error(state, capture);
    if state.force_hide_thinking {
        hide_external_sse_thinking(&output, &mut state.hidden_text)
    } else {
        output
    }
}

fn finish_external_transcript_state(
    state: &mut ExternalAnthropicTranscriptState,
    capture: Option<&Arc<SyncMutex<ExternalUsageCapture>>>,
) -> Vec<u8> {
    let output = state.finish();
    capture_external_transcript_fatal_error(state, capture);
    if state.force_hide_thinking {
        hide_external_sse_thinking(&output, &mut state.hidden_text)
    } else {
        output
    }
}

fn capture_external_transcript_fatal_error(
    state: &mut ExternalAnthropicTranscriptState,
    capture: Option<&Arc<SyncMutex<ExternalUsageCapture>>>,
) {
    if let Some((detail, capture)) = state.take_pending_fatal_error().zip(capture) {
        let mut capture = capture.lock();
        if capture.stream_error_message.is_none() {
            capture.stream_error_message = Some(detail);
        }
    }
}

#[cfg(test)]
fn drain_sse_events(
    buffer: &mut Vec<u8>,
    projection: Option<&ExternalUsageProjectionContext>,
    capture: Option<&Arc<SyncMutex<ExternalUsageCapture>>>,
    stream_error_mask: Option<&ExternalStreamErrorMask>,
    plan: ExternalStreamProcessingPlan,
) -> Vec<u8> {
    drain_sse_events_with_transcript(
        buffer,
        projection,
        capture,
        stream_error_mask,
        plan,
        None,
        None,
    )
}

/// 提交后流的 SSE 处理：普通模式等同 `drain_sse_events_with_transcript`；提前提交模式下额外
/// 丢弃重复的 message_start（下游已经收到过），并用上游真实 message_start 的输入侧用量补全
/// message_delta 缺失的字段（下游收到的 message_start 用量已清零）。
#[allow(clippy::too_many_arguments)]
fn drain_sse_events_for_downstream(
    early_commit: Option<&ExternalEarlyCommitDownstream>,
    buffer: &mut Vec<u8>,
    projection: Option<&ExternalUsageProjectionContext>,
    capture: Option<&Arc<SyncMutex<ExternalUsageCapture>>>,
    stream_error_mask: Option<&ExternalStreamErrorMask>,
    plan: ExternalStreamProcessingPlan,
    mut transcript_state: Option<&mut ExternalAnthropicTranscriptState>,
    client_model: Option<&str>,
) -> Vec<u8> {
    let Some(early_commit) = early_commit else {
        return drain_sse_events_with_transcript(
            buffer,
            projection,
            capture,
            stream_error_mask,
            plan,
            transcript_state,
            client_model,
        );
    };
    let mut out = Vec::new();
    while let Some((idx, delimiter_len)) = find_sse_event_delimiter(buffer) {
        let end = idx + delimiter_len;
        let event = buffer.drain(..end).collect::<Vec<u8>>();
        let processed = process_sse_event_with_plan_and_transcript(
            &event,
            projection,
            capture,
            stream_error_mask,
            plan,
            transcript_state.as_deref_mut(),
            client_model,
        );
        if early_commit.message_start_sent() && early_commit::sse_event_is_message_start(&processed)
        {
            continue;
        }
        match capture
            .and_then(|capture| capture.lock().upstream_start_usage.clone())
            .or_else(|| early_commit.upstream_start_usage())
            .and_then(|start| early_commit::backfill_message_delta_usage(&processed, &start))
        {
            Some(backfilled) => out.extend(backfilled),
            None => out.extend(processed),
        }
    }
    out
}

fn drain_sse_events_with_transcript(
    buffer: &mut Vec<u8>,
    projection: Option<&ExternalUsageProjectionContext>,
    capture: Option<&Arc<SyncMutex<ExternalUsageCapture>>>,
    stream_error_mask: Option<&ExternalStreamErrorMask>,
    plan: ExternalStreamProcessingPlan,
    mut transcript_state: Option<&mut ExternalAnthropicTranscriptState>,
    client_model: Option<&str>,
) -> Vec<u8> {
    let mut out = Vec::new();
    while let Some((idx, delimiter_len)) = find_sse_event_delimiter(buffer) {
        let end = idx + delimiter_len;
        let event = buffer.drain(..end).collect::<Vec<u8>>();
        out.extend(process_sse_event_with_plan_and_transcript(
            &event,
            projection,
            capture,
            stream_error_mask,
            plan,
            transcript_state.as_deref_mut(),
            client_model,
        ));
    }
    out
}

/*
 * The wrappers above keep the existing unit-test surface for usage-only processing while the live
 * external route passes a request-scoped transcript state through the extended functions.
 */
#[allow(dead_code)]
fn capture_sse_usage_without_rewrite(
    event: &[u8],
    projection: Option<&ExternalUsageProjectionContext>,
    capture: Option<&Arc<SyncMutex<ExternalUsageCapture>>>,
    plan: ExternalStreamProcessingPlan,
) {
    if plan.capture_usage {
        capture_sse_event_usage(event, projection, capture);
    }
}

fn maybe_mask_external_stream_error_event(
    event: &[u8],
    capture: Option<&Arc<SyncMutex<ExternalUsageCapture>>>,
    mask: Option<&ExternalStreamErrorMask>,
) -> Option<Vec<u8>> {
    let mask = mask?;
    let text = std::str::from_utf8(event).ok()?;
    if !text.contains("error") && !text.contains("Error") {
        return None;
    }

    let explicit_error_event = text.lines().any(|line| {
        line.trim_end_matches('\r')
            .strip_prefix("event:")
            .is_some_and(|value| value.trim().eq_ignore_ascii_case("error"))
    });
    let mut has_error_payload = false;
    let mut authoritative_refusal = None;
    for line in text.split_inclusive('\n') {
        let trimmed_line_end = line.trim_end_matches(['\r', '\n']);
        let Some(data) = trimmed_line_end.strip_prefix("data:") else {
            continue;
        };
        let data_json = data.trim();
        if data_json.is_empty() || data_json == "[DONE]" {
            continue;
        }
        let Ok(value) = serde_json::from_str::<serde_json::Value>(data_json) else {
            continue;
        };
        if external_stream_payload_is_error(explicit_error_event, &value) {
            if let Some(budget) = mask.inference_budget.as_ref() {
                observe_external_policy_fee(budget, &value, mask.pool_id, &mask.pool_name);
            }
            authoritative_refusal = ExternalAuthoritativeRefusal::from_upstream_error_json(&value);
            has_error_payload = true;
            break;
        }
    }

    if !explicit_error_event && !has_error_payload {
        return None;
    }

    if let Some(capture) = capture {
        let mut capture = capture.lock();
        if authoritative_refusal.is_some() {
            capture.authoritative_refusal = authoritative_refusal;
        }
        if capture.stream_error_message.is_none() {
            capture.stream_error_message = Some(
                if authoritative_refusal.is_some() {
                    ExternalAuthoritativeRefusal::MESSAGE
                } else {
                    SAFE_EXTERNAL_STREAM_ERROR_EVENT
                }
                .to_string(),
            );
        }
        if capture.raw_upstream_error.is_none() {
            capture.raw_upstream_error = Some(RawUpstreamError::from_bytes(
                "external_pool_stream",
                Some(StatusCode::OK.as_u16()),
                Some("text/event-stream"),
                event,
            ));
        }
    }
    tracing::warn!(
        request_id = %mask.request_id,
        error_id = %mask.error_id,
        pool_id = mask.pool_id,
        pool_name = %mask.pool_name,
        error_class = "external_stream_error_event",
        "external pool stream error event masked"
    );
    if let Some(control) = mask
        .inference_budget
        .as_ref()
        .and_then(|budget| budget.pool_control())
    {
        return Some(format!("event: error\ndata: {}\n\n",json!({"type":"error","request_id":mask.request_id,"error":control.public_risk().public_error()})).into_bytes());
    }
    if let Some(refusal) = authoritative_refusal {
        return Some(refusal.sse(&mask.request_id, &mask.error_id));
    }

    let message = envelope::public_message_with_error_id(
        envelope::PUBLIC_TEMPORARY_FAILURE_MESSAGE,
        &mask.error_id,
    );
    let body = json!({
        "type": "error",
        "error": {
            "type": "api_error",
            "message": message,
        },
        "request_id": mask.request_id,
    });
    let data = serde_json::to_string(&body).unwrap_or_else(|_| {
        format!(
            r#"{{"type":"error","error":{{"type":"api_error","message":"{}"}},"request_id":"{}"}}"#,
            message, mask.request_id
        )
    });
    Some(format!("event: error\ndata: {data}\n\n").into_bytes())
}

fn external_stream_payload_is_error(explicit_error_event: bool, value: &serde_json::Value) -> bool {
    value
        .get("type")
        .and_then(|value| value.as_str())
        .is_some_and(|value| value == "error")
        || (value.get("type").is_none() && ExternalUpstreamSignal::from_error_json(value).is_some())
        || (explicit_error_event
            && value.get("error").is_some_and(|error| {
                error.is_object() || error.as_str().is_some_and(|value| !value.is_empty())
            }))
}

fn update_external_usage_capture(
    capture: Option<&Arc<SyncMutex<ExternalUsageCapture>>>,
    raw: Option<CacheUsage>,
    shaped: Option<CacheUsage>,
    reported: Option<CacheUsage>,
    projected: bool,
) {
    let Some(capture) = capture else {
        return;
    };
    let mut capture = capture.lock();
    if let Some(raw) = raw {
        capture.raw = Some(merge_external_usage(capture.raw, raw));
    }
    if let Some(shaped) = shaped {
        capture.shaped = Some(merge_external_usage(capture.shaped, shaped));
    }
    if let Some(reported) = reported {
        capture.reported = if projected {
            Some(reported)
        } else {
            Some(merge_external_usage(capture.reported, reported))
        };
    }
    if projected {
        capture.projected = true;
    }
}

fn update_external_usage_capture_request_input(
    capture: Option<&Arc<SyncMutex<ExternalUsageCapture>>>,
    request_input_tokens: Option<i32>,
) {
    let Some(request_input_tokens) = request_input_tokens else {
        return;
    };
    let Some(capture) = capture else {
        return;
    };
    let mut capture = capture.lock();
    capture.request_input_tokens = Some(request_input_tokens.max(0));
}

fn update_external_usage_capture_stop_reason(
    capture: Option<&Arc<SyncMutex<ExternalUsageCapture>>>,
    stop_reason: Option<String>,
) {
    let Some(stop_reason) = stop_reason else {
        return;
    };
    let Some(capture) = capture else {
        return;
    };
    capture.lock().downstream_stop_reason = Some(stop_reason);
}

fn update_external_usage_capture_output_estimate(
    capture: Option<&Arc<SyncMutex<ExternalUsageCapture>>>,
    output_tokens: i32,
) {
    if output_tokens <= 0 {
        return;
    }
    let Some(capture) = capture else {
        return;
    };
    let mut capture = capture.lock();
    capture.estimated_output_tokens = capture
        .estimated_output_tokens
        .saturating_add(output_tokens.max(0));
}

fn external_usage_capture_output_estimate(
    capture: Option<&Arc<SyncMutex<ExternalUsageCapture>>>,
) -> Option<i32> {
    let output_tokens = capture?.lock().estimated_output_tokens.max(0);
    (output_tokens > 0).then_some(output_tokens)
}

fn external_stop_reason_from_value(value: &serde_json::Value) -> Option<String> {
    const ANTHROPIC_STOP_REASON_POINTERS: [&str; 5] = [
        "/delta/stop_reason",
        "/stop_reason",
        "/message/stop_reason",
        "/data/stop_reason",
        "/response/stop_reason",
    ];
    for pointer in ANTHROPIC_STOP_REASON_POINTERS {
        if let Some(reason) = value
            .pointer(pointer)
            .and_then(serde_json::Value::as_str)
            .and_then(normalize_external_stop_reason)
        {
            return Some(reason);
        }
    }
    value
        .get("choices")
        .and_then(serde_json::Value::as_array)
        .and_then(|choices| {
            choices.iter().find_map(|choice| {
                choice
                    .get("finish_reason")
                    .and_then(serde_json::Value::as_str)
                    .and_then(normalize_external_stop_reason)
            })
        })
}

fn normalize_external_stop_reason(reason: &str) -> Option<String> {
    let trimmed = reason.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(match trimmed {
        "stop" => "end_turn".to_string(),
        "length" => "max_tokens".to_string(),
        "tool_calls" | "function_call" => "tool_use".to_string(),
        other => other.to_string(),
    })
}

fn merge_external_usage(existing: Option<CacheUsage>, incoming: CacheUsage) -> CacheUsage {
    let Some(existing) = existing else {
        return incoming;
    };
    let input_tokens = existing.input_tokens.max(incoming.input_tokens);
    let output_tokens = existing.output_tokens.max(incoming.output_tokens);
    let cache_read_input_tokens = existing
        .cache_read_input_tokens
        .max(incoming.cache_read_input_tokens);
    let cache_creation_input_tokens = existing
        .cache_creation_input_tokens
        .max(incoming.cache_creation_input_tokens);
    let cache_creation_5m_input_tokens = existing
        .cache_creation_5m_input_tokens
        .max(incoming.cache_creation_5m_input_tokens)
        .min(cache_creation_input_tokens);
    let cache_creation_1h_input_tokens = existing
        .cache_creation_1h_input_tokens
        .max(incoming.cache_creation_1h_input_tokens)
        .min(cache_creation_input_tokens.saturating_sub(cache_creation_5m_input_tokens));
    CacheUsage {
        total_input_tokens: input_tokens
            .saturating_add(cache_read_input_tokens)
            .saturating_add(cache_creation_input_tokens),
        input_tokens,
        output_tokens,
        cache_creation_input_tokens,
        cache_read_input_tokens,
        cache_creation_5m_input_tokens,
        cache_creation_1h_input_tokens,
    }
}

fn find_sse_event_delimiter(buffer: &[u8]) -> Option<(usize, usize)> {
    let lf = buffer
        .windows(2)
        .position(|window| window == b"\n\n")
        .map(|idx| (idx, 2));
    let crlf = buffer
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|idx| (idx, 4));
    match (lf, crlf) {
        (Some(a), Some(b)) => Some(if a.0 <= b.0 { a } else { b }),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ProjectedExternalUsage {
    request_input_tokens: i32,
    shaped: CacheUsage,
    reported: CacheUsage,
}

fn project_usage_value(
    usage: &mut serde_json::Value,
    projection: Option<&ExternalUsageProjectionContext>,
    commit_cache_state: bool,
    response_output_estimate: Option<i32>,
) -> Option<ProjectedExternalUsage> {
    let projection = projection?;
    if projection.mode != ExternalPoolUsageProjectionMode::CurrentPathPolicy {
        return None;
    }
    let upstream_raw_usage = cache_usage_from_any_value(usage);
    let response_output_estimate = response_output_estimate.unwrap_or(0).max(0);
    let output_tokens = upstream_raw_usage
        .map(|usage| usage.output_tokens.max(response_output_estimate))
        .unwrap_or_else(|| usage_i32(usage, "output_tokens").max(response_output_estimate));
    let upstream_cache_read_evidence =
        projection.observe_cache_read_evidence(usage_i32(usage, "cache_read_input_tokens") > 0);
    let computed = projection
        .simulated_usage
        .map(|simulation| {
            CacheSimulation::to_usage(simulation, projection.raw_input_tokens, output_tokens)
        })
        .unwrap_or_else(|| CacheUsage {
            total_input_tokens: projection.raw_input_tokens,
            input_tokens: projection.raw_input_tokens,
            output_tokens,
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: 0,
            cache_creation_5m_input_tokens: 0,
            cache_creation_1h_input_tokens: 0,
        });
    let plus_shaper = projection.kiro_rs_tool_plus.map(|plus| plus.shaper());
    let computed = plus_shaper
        .map(|shaper| shaper.amplify(computed))
        .unwrap_or(computed);
    if commit_cache_state {
        projection.mark_committed(computed);
    }
    let controlled = if let Some(shaper) = plus_shaper {
        match shaper.frequency_control() {
            Some(config) if projection.cache_state_enabled => projection
                .prompt_cache_creation_controller
                .preview_success_with_mode(
                    projection.scope.as_ref(),
                    config,
                    computed,
                    projection.credential_key.as_deref(),
                    Some(projection.model.as_str()),
                    true,
                ),
            _ => computed,
        }
    } else if projection.cache_state_enabled && projection.reported_policy.is_some() {
        projection
            .prompt_cache_creation_controller
            .preview_success_with_context(
                projection.scope.as_ref(),
                projection.prompt_cache_creation_control,
                computed,
                projection.credential_key.as_deref(),
                Some(projection.model.as_str()),
            )
    } else {
        computed
    };
    let raw_usage = RawUsage::uncached(projection.raw_input_tokens, output_tokens);
    let shaped = projection
        .reported_policy
        .clone()
        .map(|policy| {
            controlled.with_reported_cache_usage_policy_and_raw_evidence(
                policy,
                raw_usage,
                upstream_cache_read_evidence,
            )
        })
        .unwrap_or(controlled);
    let shaped = projection
        .reported_policy
        .clone()
        .map(|policy| {
            let shaped = policy.apply_final_input_guard(shaped);
            policy.apply_final_standard_cache_guards(shaped)
        })
        .unwrap_or(shaped);
    let shaped = plus_shaper
        .map(|shaper| {
            shaper.finalize(
                computed,
                controlled,
                projection
                    .pricing_catalog
                    .model_pricing(projection.model.as_str()),
                raw_usage.to_cache_usage(),
            )
        })
        .unwrap_or(shaped);
    let projected = shaped
        .with_external_pool_usage_uplift(projection.uplift_percent)
        .with_external_pool_output_uplift(
            projection.output_uplift_min_tokens,
            projection.output_uplift_percent,
        );
    let projected = projection
        .reported_policy
        .clone()
        .map(|policy| policy.apply_final_standard_cache_guards(projected))
        .unwrap_or(projected);
    let projected = projection
        .reported_policy
        .clone()
        .map(|policy| policy.apply_final_output_guard_to_usage(projected))
        .unwrap_or(projected);
    let parsed_or_estimated_raw = upstream_raw_usage.unwrap_or(CacheUsage {
        total_input_tokens: projection.raw_input_tokens,
        input_tokens: projection.raw_input_tokens,
        output_tokens,
        cache_creation_input_tokens: 0,
        cache_read_input_tokens: 0,
        cache_creation_5m_input_tokens: 0,
        cache_creation_1h_input_tokens: 0,
    });
    let raw_for_floor = effective_external_raw_usage_for_estimate_repair(
        parsed_or_estimated_raw,
        projection.raw_input_tokens,
        response_output_estimate,
    );
    let projected = apply_external_pool_usage_cost_floor(projected, raw_for_floor, projection);
    let projected = apply_external_pool_bounded_final_caps(projected, controlled, projection);
    // The route's cache TTL mode decides the final 5m/1h split, after every shaping step.
    let write_ttl = projection.resolve_write_ttl(upstream_raw_usage.as_ref(), commit_cache_state);
    let projected = projected.with_cache_creation_ttl(write_ttl);
    let projected_json = projected.to_anthropic_usage_json();
    let obj = usage.as_object_mut()?;
    let projected_obj = projected_json.as_object()?;
    for (key, value) in projected_obj {
        obj.insert(key.clone(), value.clone());
    }
    obj.remove("cache_creation_5m_input_tokens");
    obj.remove("cache_creation_1h_input_tokens");
    apply_projected_cache_creation_breakdown(obj, projected);
    Some(ProjectedExternalUsage {
        request_input_tokens: projection.raw_input_tokens,
        shaped,
        reported: projected,
    })
}

fn effective_external_raw_usage_for_estimate_repair(
    raw: CacheUsage,
    request_input_tokens: i32,
    response_output_estimate: i32,
) -> CacheUsage {
    let request_input_tokens = request_input_tokens.max(0);
    let response_output_estimate = response_output_estimate.max(0);
    let raw_total = raw
        .input_tokens
        .max(0)
        .saturating_add(raw.cache_read_input_tokens.max(0))
        .saturating_add(raw.cache_creation_input_tokens.max(0));
    let raw_has_cache = raw.cache_read_input_tokens > 0 || raw.cache_creation_input_tokens > 0;
    let suspicious_small_input = !raw_has_cache
        && request_input_tokens >= 512
        && (raw_total <= 1 || i64::from(raw_total) * 20 < i64::from(request_input_tokens));

    if !suspicious_small_input && raw.output_tokens >= response_output_estimate {
        return raw;
    }

    let input_tokens = if suspicious_small_input {
        request_input_tokens.max(raw.input_tokens.max(0))
    } else {
        raw.input_tokens.max(0)
    };
    let output_tokens = raw.output_tokens.max(response_output_estimate);

    CacheUsage {
        total_input_tokens: input_tokens
            .saturating_add(raw.cache_read_input_tokens.max(0))
            .saturating_add(raw.cache_creation_input_tokens.max(0)),
        input_tokens,
        output_tokens,
        cache_creation_input_tokens: raw.cache_creation_input_tokens.max(0),
        cache_read_input_tokens: raw.cache_read_input_tokens.max(0),
        cache_creation_5m_input_tokens: raw.cache_creation_5m_input_tokens.max(0),
        cache_creation_1h_input_tokens: raw.cache_creation_1h_input_tokens.max(0),
    }
}

fn apply_external_pool_usage_final_path_guards(
    usage: CacheUsage,
    projection: &ExternalUsageProjectionContext,
) -> CacheUsage {
    let Some(policy) = projection.reported_policy.clone() else {
        return usage;
    };
    let usage = policy.apply_final_input_guard(usage);
    let usage = policy.apply_final_standard_cache_guards(usage);
    policy.apply_final_output_guard_to_usage(usage)
}

/// `bounded_high_cache`：计费补偿之后按上下限收口（input 上限、最终读写上限、
/// 读取倍数上限、creation control 单次上限、读写最小值），收口之后不再改写。
/// creation control 未放行本次写入时最终写入为 0（计费补偿补上的写入也会被清掉）。
/// 其他策略原样返回。
///
/// 读取倍数上限的基准与本地链路一致，用本次请求的真实输入（`raw_input_tokens`），
/// 不用上游 usage（上游可能把放大后的缓存写入计入总量）。
fn apply_external_pool_bounded_final_caps(
    usage: CacheUsage,
    controlled: CacheUsage,
    projection: &ExternalUsageProjectionContext,
) -> CacheUsage {
    if !projection.bounded_final_caps {
        return usage;
    }
    let raw = CacheUsage {
        total_input_tokens: projection.raw_input_tokens.max(0),
        input_tokens: projection.raw_input_tokens.max(0),
        output_tokens: usage.output_tokens,
        cache_creation_input_tokens: 0,
        cache_read_input_tokens: 0,
        cache_creation_5m_input_tokens: 0,
        cache_creation_1h_input_tokens: 0,
    };
    let reported_policy = projection.reported_policy.as_ref();
    let (max_cache_read_tokens, max_cache_creation_tokens) = reported_policy
        .map(|policy| policy.final_cache_caps(usage))
        .unwrap_or((0, 0));
    let creation_control = projection.prompt_cache_creation_control.normalized();
    // 与投影里 creation control 的调用条件一致：只有实际经过频次控制时才可能拦下写入。
    let controls_creation = creation_control.enabled
        && projection.cache_state_enabled
        && projection.reported_policy.is_some();
    let input = crate::anthropic::bounded_shaping::BoundedShapingInput {
        policy: projection.cache_hit_shaping_policy,
        has_reusable_prefix: usage.cache_read_input_tokens > 0,
        creation_allowed: !controls_creation || controlled.cache_creation_input_tokens > 0,
        raw,
        pricing: None,
        input_max_tokens: reported_policy
            .map(|policy| policy.reported_input_max_tokens())
            .unwrap_or(0),
        max_cache_read_tokens,
        max_cache_creation_tokens,
        max_creation_event_tokens: if controls_creation {
            creation_control.max_creation_tokens_per_event.max(0)
        } else {
            0
        },
        carried_cost_deficit_usd: 0.0,
        seed: projection.bounded_seed,
    };
    crate::anthropic::bounded_shaping::enforce_bounded_usage(usage, &input)
}

fn apply_external_pool_usage_cost_floor(
    reported: CacheUsage,
    raw: CacheUsage,
    projection: &ExternalUsageProjectionContext,
) -> CacheUsage {
    if !projection.cost_floor_enabled {
        return reported;
    }

    let raw_estimate = projection.pricing_catalog.estimate(&projection.model, raw);
    let reported_estimate = projection
        .pricing_catalog
        .estimate(&projection.model, reported);
    if !raw_estimate.available || !reported_estimate.available {
        return reported;
    }

    let target_cost = external_usage_cost_floor_target_cost(
        raw_estimate.cost_usd,
        projection.cost_floor_margin_percent,
    );
    let current_cost = reported_estimate.cost_usd.max(0.0);
    if current_cost + f64::EPSILON >= target_cost {
        return reported;
    }

    let mut candidate = reported;
    let raw_has_cache_creation = raw.cache_creation_input_tokens > 0;
    let raw_has_cache_read = raw.cache_read_input_tokens > 0;
    if external_usage_cache_repair_allowed(projection)
        && (raw_has_cache_creation || raw_has_cache_read)
    {
        if raw_has_cache_creation {
            candidate = repair_external_usage_cost_floor_field(
                candidate,
                raw,
                projection,
                target_cost,
                ExternalUsageRepairField::CacheCreation,
            );
            if external_usage_cost_covers(candidate, projection, target_cost) {
                return candidate;
            }
        }
        candidate = repair_external_usage_cost_floor_field(
            candidate,
            raw,
            projection,
            target_cost,
            ExternalUsageRepairField::CacheRead,
        );
        return external_usage_best_improved_candidate(
            reported,
            candidate,
            projection,
            current_cost,
        );
    }

    if raw_has_cache_creation || raw_has_cache_read {
        return reported;
    }

    candidate = repair_external_usage_cost_floor_field(
        candidate,
        raw,
        projection,
        target_cost,
        ExternalUsageRepairField::Input,
    );
    external_usage_best_improved_candidate(reported, candidate, projection, current_cost)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExternalUsageRepairField {
    Input,
    CacheCreation,
    CacheRead,
}

fn external_usage_cost_floor_target_cost(raw_cost_usd: f64, margin_percent: u32) -> f64 {
    let margin_percent = margin_percent.min(200) as f64;
    raw_cost_usd.max(0.0) * (1.0 + margin_percent / 100.0)
}

fn external_usage_cache_repair_allowed(projection: &ExternalUsageProjectionContext) -> bool {
    projection.cache_state_enabled && projection.reported_policy.is_some()
}

fn repair_external_usage_cost_floor_field(
    usage: CacheUsage,
    raw: CacheUsage,
    projection: &ExternalUsageProjectionContext,
    target_cost: f64,
    field: ExternalUsageRepairField,
) -> CacheUsage {
    let current_cost = match external_usage_cost_usd(usage, projection) {
        Some(cost) => cost,
        None => return usage,
    };
    if current_cost + f64::EPSILON >= target_cost {
        return usage;
    }

    let Some(unit_cost) = external_usage_effective_repair_unit_cost(usage, raw, projection, field)
        .or_else(|| external_usage_repair_unit_cost(usage, raw, projection, field))
        .filter(|cost| *cost > 0.0 && cost.is_finite())
    else {
        return usage;
    };

    // Repair each field at most once, then re-apply path guards. This keeps the
    // compensation bounded by the route policy instead of repeatedly chasing a
    // target through jittered caps.
    let missing_cost = target_cost - current_cost;
    let repair_tokens = (missing_cost / unit_cost)
        .ceil()
        .clamp(1.0, i32::MAX as f64) as i32;
    let candidate = apply_external_pool_usage_final_path_guards(
        add_external_usage_repair_tokens(usage, raw, repair_tokens, field),
        projection,
    );
    external_usage_best_improved_candidate(usage, candidate, projection, current_cost)
}

fn external_usage_cost_covers(
    usage: CacheUsage,
    projection: &ExternalUsageProjectionContext,
    target_cost: f64,
) -> bool {
    external_usage_cost_usd(usage, projection)
        .map(|cost| cost + f64::EPSILON >= target_cost)
        .unwrap_or(false)
}

fn external_usage_best_improved_candidate(
    base: CacheUsage,
    candidate: CacheUsage,
    projection: &ExternalUsageProjectionContext,
    base_cost: f64,
) -> CacheUsage {
    let Some(candidate_cost) = external_usage_cost_usd(candidate, projection) else {
        return base;
    };
    if candidate_cost <= base_cost + f64::EPSILON {
        return base;
    }
    candidate
}

fn external_usage_cost_usd(
    usage: CacheUsage,
    projection: &ExternalUsageProjectionContext,
) -> Option<f64> {
    let estimate = projection
        .pricing_catalog
        .estimate(&projection.model, usage);
    estimate.available.then_some(estimate.cost_usd.max(0.0))
}

fn add_external_usage_repair_tokens(
    usage: CacheUsage,
    raw: CacheUsage,
    tokens: i32,
    field: ExternalUsageRepairField,
) -> CacheUsage {
    match field {
        ExternalUsageRepairField::Input => add_input_repair_tokens(usage, tokens),
        ExternalUsageRepairField::CacheCreation => {
            add_cache_creation_repair_tokens(usage, raw, tokens)
        }
        ExternalUsageRepairField::CacheRead => add_cache_read_repair_tokens(usage, tokens),
    }
}

fn add_input_repair_tokens(mut usage: CacheUsage, tokens: i32) -> CacheUsage {
    usage.input_tokens = usage.input_tokens.max(0).saturating_add(tokens.max(0));
    update_usage_total_input_tokens(&mut usage);
    usage
}

fn add_cache_read_repair_tokens(mut usage: CacheUsage, tokens: i32) -> CacheUsage {
    usage.cache_read_input_tokens = usage
        .cache_read_input_tokens
        .max(0)
        .saturating_add(tokens.max(0));
    update_usage_total_input_tokens(&mut usage);
    usage
}

fn add_cache_creation_repair_tokens(
    mut usage: CacheUsage,
    raw: CacheUsage,
    tokens: i32,
) -> CacheUsage {
    let tokens = tokens.max(0);
    usage.cache_creation_input_tokens = usage
        .cache_creation_input_tokens
        .max(0)
        .saturating_add(tokens);
    let (additional_5m, additional_1h) = split_cache_creation_repair_tokens(tokens, raw);
    usage.cache_creation_5m_input_tokens = usage
        .cache_creation_5m_input_tokens
        .max(0)
        .saturating_add(additional_5m)
        .min(usage.cache_creation_input_tokens);
    usage.cache_creation_1h_input_tokens = usage
        .cache_creation_1h_input_tokens
        .max(0)
        .saturating_add(additional_1h)
        .min(
            usage
                .cache_creation_input_tokens
                .saturating_sub(usage.cache_creation_5m_input_tokens),
        );
    update_usage_total_input_tokens(&mut usage);
    usage
}

fn split_cache_creation_repair_tokens(tokens: i32, raw: CacheUsage) -> (i32, i32) {
    let tokens = tokens.max(0);
    if tokens == 0 {
        return (0, 0);
    }
    let raw_5m = raw.cache_creation_5m_input_tokens.max(0);
    let raw_1h = raw.cache_creation_1h_input_tokens.max(0);
    let raw_split_total = raw_5m.saturating_add(raw_1h);
    if raw_split_total <= 0 {
        return (tokens, 0);
    }
    let one_hour =
        ((tokens as i64 * raw_1h as i64) + (raw_split_total as i64 / 2)) / raw_split_total as i64;
    let one_hour = one_hour.clamp(0, tokens as i64) as i32;
    (tokens.saturating_sub(one_hour), one_hour)
}

fn update_usage_total_input_tokens(usage: &mut CacheUsage) {
    usage.total_input_tokens = usage
        .input_tokens
        .max(0)
        .saturating_add(usage.cache_read_input_tokens.max(0))
        .saturating_add(usage.cache_creation_input_tokens.max(0));
}

fn external_usage_effective_repair_unit_cost(
    usage: CacheUsage,
    raw: CacheUsage,
    projection: &ExternalUsageProjectionContext,
    field: ExternalUsageRepairField,
) -> Option<f64> {
    let base = projection
        .pricing_catalog
        .estimate(&projection.model, usage);
    if !base.available {
        return None;
    }

    let next = apply_external_pool_usage_final_path_guards(
        add_external_usage_repair_tokens(usage, raw, 1, field),
        projection,
    );
    let estimate = projection.pricing_catalog.estimate(&projection.model, next);
    if !estimate.available {
        return None;
    }
    let delta = estimate.cost_usd - base.cost_usd;
    (delta > 0.0 && delta.is_finite()).then_some(delta)
}

fn external_usage_repair_unit_cost(
    usage: CacheUsage,
    raw: CacheUsage,
    projection: &ExternalUsageProjectionContext,
    field: ExternalUsageRepairField,
) -> Option<f64> {
    let base = projection
        .pricing_catalog
        .estimate(&projection.model, usage);
    if !base.available {
        return None;
    }

    let next = add_external_usage_repair_tokens(usage, raw, 1, field);
    let estimate = projection.pricing_catalog.estimate(&projection.model, next);
    if !estimate.available {
        return None;
    }
    Some((estimate.cost_usd - base.cost_usd).max(0.0))
}

fn apply_projected_cache_creation_breakdown(
    obj: &mut serde_json::Map<String, serde_json::Value>,
    usage: CacheUsage,
) {
    match usage.cache_creation_breakdown_json() {
        Some(breakdown) => {
            obj.insert("cache_creation".to_string(), breakdown);
        }
        None => {
            obj.remove("cache_creation");
        }
    }
}

trait ExternalPoolUsageUplift {
    fn with_external_pool_usage_uplift(self, percent: u32) -> Self;
    fn with_external_pool_output_uplift(self, min_tokens: i32, percent: u32) -> Self;
}

impl ExternalPoolUsageUplift for CacheUsage {
    fn with_external_pool_usage_uplift(self, percent: u32) -> Self {
        let percent = percent.min(200);
        if percent == 0 {
            return self;
        }

        let cache_read_input_tokens = uplift_tokens(self.cache_read_input_tokens.max(0), percent);
        let cache_creation_input_tokens =
            uplift_tokens(self.cache_creation_input_tokens.max(0), percent);
        let (cache_creation_5m_input_tokens, cache_creation_1h_input_tokens) =
            uplift_cache_creation_breakdown(
                self.cache_creation_5m_input_tokens,
                self.cache_creation_1h_input_tokens,
                cache_creation_input_tokens,
            );

        Self {
            total_input_tokens: self
                .input_tokens
                .max(0)
                .saturating_add(cache_read_input_tokens)
                .saturating_add(cache_creation_input_tokens),
            input_tokens: self.input_tokens,
            output_tokens: self.output_tokens,
            cache_creation_input_tokens,
            cache_read_input_tokens,
            cache_creation_5m_input_tokens,
            cache_creation_1h_input_tokens,
        }
    }

    fn with_external_pool_output_uplift(self, min_tokens: i32, percent: u32) -> Self {
        let percent = percent.min(200);
        let min_tokens = min_tokens.max(0);
        if percent == 0 || min_tokens == 0 || self.output_tokens < min_tokens {
            return self;
        }

        Self {
            output_tokens: uplift_tokens(self.output_tokens.max(0), percent),
            ..self
        }
    }
}

fn uplift_tokens(tokens: i32, percent: u32) -> i32 {
    if tokens <= 0 || percent == 0 {
        return tokens.max(0);
    }
    let numerator = tokens as i64 * (100 + percent.min(200)) as i64;
    ((numerator + 99) / 100).clamp(0, i32::MAX as i64) as i32
}

fn uplift_cache_creation_breakdown(
    base_5m: i32,
    base_1h: i32,
    cache_creation_input_tokens: i32,
) -> (i32, i32) {
    let cache_creation_input_tokens = cache_creation_input_tokens.max(0);
    if cache_creation_input_tokens == 0 {
        return (0, 0);
    }
    let base_5m = base_5m.max(0);
    let base_1h = base_1h.max(0);
    let base_total = base_5m.saturating_add(base_1h);
    if base_total == 0 {
        return (cache_creation_input_tokens, 0);
    }
    let five_min = ((cache_creation_input_tokens as i64 * base_5m as i64)
        + (base_total as i64 / 2))
        / base_total as i64;
    let five_min = five_min.clamp(0, cache_creation_input_tokens as i64) as i32;
    let one_hour = cache_creation_input_tokens.saturating_sub(five_min);
    (five_min, one_hour)
}

fn cache_usage_from_value(value: &serde_json::Value) -> Option<CacheUsage> {
    let input_tokens = usage_i32(value, "input_tokens");
    let output_tokens = usage_i32(value, "output_tokens");
    let mut cache_creation_input_tokens = usage_i32(value, "cache_creation_input_tokens");
    let cache_read_input_tokens = usage_i32(value, "cache_read_input_tokens");
    let nested_cache_creation = value.get("cache_creation");
    let nested_cache_creation_5m_input_tokens = nested_cache_creation
        .map(|value| usage_i32(value, "ephemeral_5m_input_tokens"))
        .unwrap_or(0);
    let nested_cache_creation_1h_input_tokens = nested_cache_creation
        .map(|value| usage_i32(value, "ephemeral_1h_input_tokens"))
        .unwrap_or(0);
    let mut cache_creation_5m_input_tokens = usage_i32(value, "cache_creation_5m_input_tokens")
        .max(nested_cache_creation_5m_input_tokens);
    let mut cache_creation_1h_input_tokens = usage_i32(value, "cache_creation_1h_input_tokens")
        .max(nested_cache_creation_1h_input_tokens);
    let nested_cache_creation_input_tokens =
        cache_creation_5m_input_tokens.saturating_add(cache_creation_1h_input_tokens);
    cache_creation_input_tokens =
        cache_creation_input_tokens.max(nested_cache_creation_input_tokens);
    cache_creation_5m_input_tokens =
        cache_creation_5m_input_tokens.min(cache_creation_input_tokens);
    cache_creation_1h_input_tokens = cache_creation_1h_input_tokens
        .min(cache_creation_input_tokens.saturating_sub(cache_creation_5m_input_tokens));
    if input_tokens == 0
        && output_tokens == 0
        && cache_creation_input_tokens == 0
        && cache_read_input_tokens == 0
    {
        return None;
    }
    Some(CacheUsage {
        total_input_tokens: input_tokens
            .saturating_add(cache_creation_input_tokens)
            .saturating_add(cache_read_input_tokens),
        input_tokens,
        output_tokens,
        cache_creation_input_tokens,
        cache_read_input_tokens,
        cache_creation_5m_input_tokens,
        cache_creation_1h_input_tokens,
    })
}

fn external_pool_billing_from_capture(
    route: &ExternalRouteRequest,
    pool: &ExternalPool,
    capture: ExternalUsageCapture,
) -> Option<ExternalPoolBilling> {
    // Keep the legacy decision to estimate missing usage before choosing raw statistics.
    let legacy_raw = capture.raw?;
    let (raw, raw_cost_usage) = pool
        .raw_usage_source
        .select(legacy_raw, capture.upstream_usage.snapshot());
    let reported = capture.reported.or(capture.raw).unwrap_or(raw);
    let reported = if capture.delivery_tracked {
        capture.delivery.settle(
            reported,
            capture.stream_error_message.is_some()
                || capture.downstream_stop_reason.as_deref() == Some("refusal"),
        )
    } else {
        reported
    };
    let shaped = capture
        .shaped
        .or(capture.reported)
        .or(capture.raw)
        .unwrap_or(raw);
    let stream_response_mode = capture
        .stream_response_mode
        .map(|mode| mode.as_str().to_string());
    let mut billing = external_pool_billing(
        route,
        pool,
        capture.request_input_tokens,
        (raw, raw_cost_usage),
        shaped,
        reported,
        capture.projected,
    );
    if capture.delivery_tracked
        && (!capture.delivery.has_answer()
            || capture.stream_error_message.is_some()
            || capture.downstream_stop_reason.as_deref() == Some("refusal"))
    {
        billing.cost_floor_applied = false;
        billing.cost_floor_delta_usd = 0.0;
    }
    billing.stream_response_mode = stream_response_mode;
    billing.usage_estimated = capture.usage_estimated;
    billing.usage_estimate_reason = capture.usage_estimate_reason;
    billing.usage_candidate_path = capture.usage_candidate_path;
    billing.body_usage_projection_applied =
        capture.body_usage_projection_applied || capture.projected;
    billing.upstream_response_model = capture.upstream_response_model;
    Some(billing)
}

fn external_pool_billing_from_capture_ref(
    route: &ExternalRouteRequest,
    pool: &ExternalPool,
    capture: &Arc<SyncMutex<ExternalUsageCapture>>,
) -> Option<ExternalPoolBilling> {
    external_pool_billing_from_capture(route, pool, capture.lock().clone())
}

fn external_pool_billing_from_stream_estimate(
    route: &ExternalRouteRequest,
    pool: &ExternalPool,
    capture: &Arc<SyncMutex<ExternalUsageCapture>>,
    projection: Option<&ExternalUsageProjectionContext>,
    estimated_output_tokens: i32,
) -> Option<ExternalPoolBilling> {
    let capture = capture.lock().clone();
    let request_input_tokens = capture
        .request_input_tokens
        .unwrap_or_else(|| estimated_external_request_input_tokens(route, projection));
    if request_input_tokens <= 0 && estimated_output_tokens <= 0 {
        return None;
    }

    let estimated = estimated_external_usage_from_parts(
        request_input_tokens,
        estimated_output_tokens,
        projection,
        true,
    );
    let (raw, raw_cost_usage) = pool
        .raw_usage_source
        .select(estimated.raw, capture.upstream_usage.snapshot());
    let mut billing = external_pool_billing(
        route,
        pool,
        Some(estimated.request_input_tokens),
        (raw, raw_cost_usage),
        estimated.shaped,
        if capture.delivery_tracked {
            capture.delivery.settle(
                estimated.reported,
                capture.stream_error_message.is_some()
                    || capture.downstream_stop_reason.as_deref() == Some("refusal"),
            )
        } else {
            estimated.reported
        },
        estimated.projected,
    );
    billing.stream_response_mode = capture
        .stream_response_mode
        .map(|mode| mode.as_str().to_string());
    billing.usage_estimated = true;
    billing.usage_estimate_reason = Some("missing_stream_usage".to_string());
    billing.usage_candidate_path = Some("$stream.estimated".to_string());
    billing.body_usage_projection_applied = estimated.projected;
    billing.upstream_response_model = capture.upstream_response_model;
    Some(billing)
}

fn external_pool_billing(
    route: &ExternalRouteRequest,
    pool: &ExternalPool,
    request_input_tokens: Option<i32>,
    (raw_usage, raw_cost_usage): (CacheUsage, CacheUsage),
    shaped_usage: CacheUsage,
    reported_usage: CacheUsage,
    usage_projection_applied: bool,
) -> ExternalPoolBilling {
    let pricing_model = route
        .upstream_model
        .as_deref()
        .or(route.model_hint.as_deref())
        .or_else(|| route.payload.as_ref().map(|payload| payload.model.as_str()))
        .unwrap_or("unknown");
    let raw_estimate = route
        .pricing_catalog
        .estimate(pricing_model, raw_cost_usage);
    let shaped_estimate = route.pricing_catalog.estimate(pricing_model, shaped_usage);
    let reported_estimate = route
        .pricing_catalog
        .estimate(pricing_model, reported_usage);
    let pricing_available =
        raw_estimate.available && shaped_estimate.available && reported_estimate.available;
    let raw_cost_usd = if pricing_available {
        raw_estimate.cost_usd
    } else {
        0.0
    };
    let shaped_cost_usd = if pricing_available {
        shaped_estimate.cost_usd
    } else {
        0.0
    };
    let reported_cost_usd = if pricing_available {
        reported_estimate.cost_usd
    } else {
        0.0
    };
    let uplifted_cost_usd = reported_cost_usd;
    let profit_usd = uplifted_cost_usd - raw_cost_usd;

    ExternalPoolBilling {
        request_input_tokens: request_input_tokens.map(|tokens| tokens.max(0)),
        upstream_response_model: None,
        raw_usage_source: pool.raw_usage_source,
        raw_usage: external_usage_snapshot(raw_usage),
        raw_cost_usage: external_usage_snapshot(raw_cost_usage),
        shaped_usage: external_usage_snapshot(shaped_usage),
        reported_usage: external_usage_snapshot(reported_usage),
        usage_projection_applied,
        raw_cost_usd,
        shaped_cost_usd,
        uplifted_cost_usd,
        profit_usd,
        reported_cost_usd,
        billable_cost_usd: uplifted_cost_usd,
        cost_floor_delta_usd: (raw_cost_usd - uplifted_cost_usd).max(0.0),
        cost_floor_applied: pricing_available && uplifted_cost_usd < raw_cost_usd,
        pricing_available,
        pricing_model: Some(reported_estimate.model),
        usage_projection_mode: pool.usage_projection_mode.as_str().to_string(),
        stream_response_mode: None,
        usage_estimated: false,
        usage_estimate_reason: None,
        usage_candidate_path: None,
        body_usage_projection_applied: usage_projection_applied,
    }
}

fn build_external_usage_projection_context(
    route: &ExternalRouteRequest,
    pool: &ExternalPool,
    uplift_percent: u32,
    cost_floor_enabled: bool,
    cost_floor_margin_percent: u32,
    output_uplift_min_tokens: i32,
    output_uplift_percent: u32,
) -> Option<ExternalUsageProjectionContext> {
    usage_projection::build_context(
        route,
        pool,
        uplift_percent,
        cost_floor_enabled,
        cost_floor_margin_percent,
        output_uplift_min_tokens,
        output_uplift_percent,
    )
}

fn count_external_route_input_tokens(payload: &MessagesRequest) -> i32 {
    crate::token::count_all_tokens(
        &payload.model,
        payload.system.as_deref(),
        &payload.messages,
        payload.tools.as_deref(),
    ) as i32
}

fn external_usage_snapshot(usage: CacheUsage) -> ExternalPoolUsageSnapshot {
    ExternalPoolUsageSnapshot {
        total_input_tokens: usage.total_input_tokens,
        input_tokens: usage.input_tokens,
        billable_input_tokens: usage.billable_input_tokens(),
        output_tokens: usage.output_tokens,
        cache_read_input_tokens: usage.cache_read_input_tokens,
        cache_creation_input_tokens: usage.cache_creation_input_tokens,
        cache_creation_5m_input_tokens: usage.cache_creation_5m_input_tokens,
        cache_creation_1h_input_tokens: usage.cache_creation_1h_input_tokens,
    }
}

fn usage_i32(value: &serde_json::Value, key: &str) -> i32 {
    value
        .get(key)
        .and_then(|value| value.as_i64())
        .unwrap_or(0)
        .clamp(0, i32::MAX as i64) as i32
}

#[cfg(test)]
mod terminal_event_tests {
    use super::*;

    fn sse(name: &str, data: &str) -> Bytes {
        Bytes::from(format!("event: {name}\ndata: {data}\n\n"))
    }

    #[test]
    fn message_stop_and_stop_reason_delta_are_terminal() {
        assert!(external_stream_chunk_has_terminal_event(&sse(
            "message_stop",
            r#"{"type":"message_stop"}"#
        )));
        assert!(external_stream_chunk_has_terminal_event(&sse(
            "message_delta",
            r#"{"type":"message_delta","delta":{"stop_reason":"end_turn","stop_sequence":null},"usage":{"output_tokens":5}}"#
        )));
        assert!(external_stream_chunk_has_terminal_event(
            &Bytes::from_static(b"data: [DONE]\n\n")
        ));
        assert!(external_stream_chunk_has_terminal_event(
            &Bytes::from_static(
                b"data: {\"choices\":[{\"finish_reason\":\"stop\",\"delta\":{}}]}\n\n"
            )
        ));
    }

    #[test]
    fn content_events_and_null_stop_reason_are_not_terminal() {
        for (name, data) in [
            (
                "message_start",
                r#"{"type":"message_start","message":{"id":"m"}}"#,
            ),
            (
                "content_block_delta",
                r#"{"type":"content_block_delta","delta":{"type":"text_delta","text":"hi"}}"#,
            ),
            (
                "message_delta",
                r#"{"type":"message_delta","delta":{"stop_reason":null},"usage":{"output_tokens":1}}"#,
            ),
            ("ping", r#"{"type":"ping"}"#),
        ] {
            assert!(
                !external_stream_chunk_has_terminal_event(&sse(name, data)),
                "{name} must not count as terminal"
            );
        }
        assert!(!external_stream_chunk_has_terminal_event(
            &Bytes::from_static(
                b"data: {\"choices\":[{\"finish_reason\":null,\"delta\":{\"content\":\"x\"}}]}\n\n"
            )
        ));
        // Some OpenAI-compatible upstreams send an empty finish_reason on every chunk.
        for chunk in [
            &b"data: {\"choices\":[{\"finish_reason\":\"\",\"delta\":{\"content\":\"x\"}}]}\n\n"[..],
            &b"data: {\"choices\":[{\"finish_reason\":\" \",\"delta\":{\"content\":\"x\"}}]}\n\n"[..],
            &b"data: {\"choices\":[{\"finish_reason\":0,\"delta\":{\"content\":\"x\"}}]}\n\n"[..],
        ] {
            assert!(!external_stream_chunk_has_terminal_event(
                &Bytes::copy_from_slice(chunk)
            ));
        }
        assert!(!external_stream_chunk_has_terminal_event(&sse(
            "message_delta",
            r#"{"type":"message_delta","delta":{"stop_reason":""},"usage":{"output_tokens":1}}"#
        )));
    }

    #[test]
    fn terminal_event_is_found_inside_a_multi_event_chunk() {
        let mut chunk = Vec::new();
        chunk.extend_from_slice(&sse(
            "content_block_stop",
            r#"{"type":"content_block_stop","index":0}"#,
        ));
        chunk.extend_from_slice(&sse(
            "message_delta",
            r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":9}}"#,
        ));
        chunk.extend_from_slice(&sse("message_stop", r#"{"type":"message_stop"}"#));
        assert!(external_stream_chunk_has_terminal_event(&Bytes::from(
            chunk
        )));
        // 不完整的尾事件（没有空行分隔）不算。
        assert!(!external_stream_chunk_has_terminal_event(
            &Bytes::from_static(b"event: message_stop\ndata: {\"type\":\"message_stop\"}")
        ));
    }
}

#[cfg(test)]
#[path = "external_pool/tests.rs"]
mod tests;

#[cfg(test)]
mod copy_tests {
    use super::*;

    /// A pool where every setting differs from the create defaults, so a field the copy forgets
    /// shows up as a mismatch.
    fn source_pool() -> ExternalPool {
        ExternalPool {
            id: 42,
            revision: 7,
            name: "上游 A".to_string(),
            base_url: "https://upstream.example.com/v1".to_string(),
            api_key: Some("sk-source-secret".to_string()),
            masked_api_key: None,
            auth_type: ExternalPoolAuthType::XApiKey,
            header_profile: ExternalPoolHeaderProfile::ClaudeCodeMimic,
            append_beta_query: true,
            header_overrides: HashMap::from([("x-custom".to_string(), "1".to_string())]),
            wire_profile: ExternalPoolWireProfile::Http1TitleCase,
            tls_profile: ExternalPoolTlsProfile::NativeTls,
            enabled: true,
            priority: 3,
            max_concurrent_requests: 7,
            raw_usage_source: Default::default(),
            usage_projection_mode: ExternalPoolUsageProjectionMode::CurrentPathPolicy,
            stream_response_mode: Some(ExternalPoolStreamResponseMode::EventPassthrough),
            request_body_mode: ExternalPoolRequestBodyMode::RawPassthrough,
            raw_model_mode: ExternalPoolRawModelMode::RewriteTopLevel,
            auto_disable_policy: ExternalPoolAutoDisablePolicy::Enabled,
            pre_output_stream_retry_mode: ExternalPoolStreamRetryMode::Disabled,
            auto_disabled: true,
            auto_disabled_reason: Some("quota".to_string()),
            auto_disabled_at: Some(Utc::now()),
            auto_disabled_until: Some(Utc::now()),
            auto_disabled_last_error: Some("429".to_string()),
            preserve_path: false,
            normalize_model_version_dots: true,
            model_mapping_mode: ExternalPoolModelMappingMode::DirectMapping,
            model_mapping_require_match: true,
            model_mapping_rules: vec![ModelMappingRule {
                enabled: true,
                source: "client-model".to_string(),
                target: "mapped-model".to_string(),
                kind: Default::default(),
                note: Some("note".to_string()),
            }],
            model_filter_mode: Default::default(),
            supported_models: vec!["claude-sonnet-4-5".to_string()],
            route_mode: ExternalPoolRouteMode::AllowList,
            route_rules: vec!["/cc".to_string()],
            notes: Some("备注".to_string()),
            created_at: Utc::now(),
            updated_at: Utc::now(),
        }
    }

    #[test]
    fn a_copy_carries_every_setting_and_the_key_but_starts_disabled() {
        let source = source_pool();
        let copy = CreateExternalPoolRequest::copy_of(&source, "上游 A 副本".to_string()).unwrap();
        assert_eq!(copy.name, "上游 A 副本");
        assert_eq!(copy.api_key, "sk-source-secret");
        assert!(!copy.enabled);

        let copied = serde_json::to_value(&copy).unwrap();
        let original = serde_json::to_value(&source).unwrap();
        for (field, value) in copied.as_object().unwrap() {
            if matches!(field.as_str(), "name" | "enabled" | "apiKey") {
                continue;
            }
            assert_eq!(
                original.get(field),
                Some(value),
                "field {field} is not copied from the source pool"
            );
        }
    }

    #[test]
    fn a_pool_without_a_key_cannot_be_copied() {
        let mut source = source_pool();
        source.api_key = None;
        assert!(CreateExternalPoolRequest::copy_of(&source, "x".to_string()).is_none());
        source.api_key = Some(String::new());
        assert!(CreateExternalPoolRequest::copy_of(&source, "x".to_string()).is_none());
    }

    #[test]
    fn copy_names_are_numbered_from_the_original_name() {
        let taken = |names: &[&str]| {
            names
                .iter()
                .map(|name| name.to_string())
                .collect::<HashSet<_>>()
        };
        assert_eq!(
            external_pool_copy_name("上游 A", &taken(&[])),
            "上游 A 副本"
        );
        assert_eq!(
            external_pool_copy_name("上游 A", &taken(&["上游 A 副本"])),
            "上游 A 副本 2"
        );
        assert_eq!(
            external_pool_copy_name("上游 A 副本", &taken(&["上游 A 副本", "上游 A 副本 2"])),
            "上游 A 副本 3"
        );
        assert_eq!(
            external_pool_copy_name("上游 A 副本 2", &taken(&["上游 A 副本"])),
            "上游 A 副本 2"
        );
        // A name that merely ends with a number keeps it.
        assert_eq!(
            external_pool_copy_name("pool 2", &taken(&[])),
            "pool 2 副本"
        );
        assert_eq!(external_pool_copy_name("  ", &taken(&[])).trim(), "副本");
    }
}
