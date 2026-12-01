//! 账号领域类型（原 `account/mod.rs` 的账号模型、请求与状态类型，docs/platform-refactor/03-模块设计.md 第 4 节）。

#![allow(unused_imports)]
use crate::common::serde_defaults::default_true;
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
            PayloadByteBreakdown, PayloadGuardConfig, PayloadGuardReport,
            breakdown_anthropic_messages_request,
        },
        pricing::PricingCatalog,
        prompt_cache::{
            PrefixToolPromptCachePlan, PromptCacheBounds, PromptCacheProfile, PromptCacheScope,
            PromptCacheTracker, StableSegmentPromptCachePlan,
        },
        prompt_cache_creation_control::PromptCacheCreationController,
        request_facts::{
            RawMessagesBodyProbe, deserialize_messages_request_with_probe, probe_raw_messages_body,
        },
        transcript_sanitizer::{
            RESPONSE_PROTOCOL_CONTAMINATION_DETAIL, ToolTranscriptSanitizer,
            collect_known_tool_names_from_request, sanitize_response_content,
        },
        types::MessagesRequest,
        usage::{
            AccountAttempt, AccountBilling, AccountUsageSnapshot, UsageLatencyTrace,
            UsagePublicError, UsageRecord, UsageRecordStatus, UsageRouteKind, UsageRouteSubtype,
            UsageSource,
        },
    },
    common::storage_task::{spawn_best_effort_storage_task, spawn_critical_storage_task},
    common::{
        capacity_signal::{CapacitySignal, CapacityWaiter},
        upstream_error::RawUpstreamError,
    },
    http_client::{HttpSendError, response_bytes_with_limit_and_body_timeout},
    model::config::{
        AccountsConfig, CapacityMode, ModelMappingRule, ModelUnavailableCooldownMode,
        PrefixToolCachePolicy, PromptCacheCreationControlConfig, PromptCacheSimulationMode,
        PromptCacheStrategyType, ReportedUsageConfig, RouteRuleMode, StableSegmentCachePolicy,
        StreamResponseMode, normalize_route_rules, route_rule_matches,
    },
    model::model_processing::{
        ModelProcessingConfig, ModelProcessingError, ModelProcessingInput, ModelProcessingMode,
        process_model,
    },
    model::model_support::{expand_claude_supported_model_variants, normalize_model_id},
    storage::{
        account_events::{
            AccountEvent, AccountEventKind, AccountEventThrottle, AccountSource,
            account_disable_event, record_account_event,
        },
        postgres::{AccountQualitySampleRow, PostgresStore},
        redis_cache::{
            AccountCoordinatorGuardError, AccountCoordinatorGuardState, AccountCoordinatorSnapshot,
            AccountCoordinatorSnapshotRequest,
            AccountLeaseAcquireResult as RedisAccountLeaseAcquireResult,
            AccountLeaseReleaseRequest, AccountQualityState, RedisStore, account_quality_key,
        },
    },
    token,
};

mod requests;
mod status;

pub use requests::*;
pub use status::*;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AccountAuthType {
    Bearer,
    XApiKey,
}

impl Default for AccountAuthType {
    fn default() -> Self {
        Self::Bearer
    }
}

impl AccountAuthType {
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
pub enum AccountHeaderProfile {
    #[default]
    Generic,
    AnthropicPassthrough,
    ClaudeCodeMimic,
}

impl AccountHeaderProfile {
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

    pub(crate) fn uses_anthropic_header_policy(self) -> bool {
        matches!(self, Self::AnthropicPassthrough | Self::ClaudeCodeMimic)
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum AccountWireProfile {
    #[default]
    Default,
    Http1TitleCase,
}

impl AccountWireProfile {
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
pub enum AccountTlsProfile {
    #[default]
    Default,
    NativeTls,
}

impl AccountTlsProfile {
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
pub enum UsageProjectionMode {
    PassThrough,
    CurrentPathPolicy,
}

impl Default for UsageProjectionMode {
    fn default() -> Self {
        Self::CurrentPathPolicy
    }
}

impl UsageProjectionMode {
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
pub enum AutoDisablePolicy {
    Inherit,
    Disabled,
    Enabled,
}

impl Default for AutoDisablePolicy {
    fn default() -> Self {
        Self::Inherit
    }
}

impl AutoDisablePolicy {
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
pub enum StreamRetryMode {
    #[default]
    Inherit,
    Enabled,
    Disabled,
    /// 立即把上游 message_start（usage 清零）和 ping 发给下游；首个内容前出错仍换池重放，
    /// 重放成功时丢弃新一次的 message_start，全部失败时以 SSE error 事件收尾。
    EarlyCommit,
}

impl StreamRetryMode {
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
pub enum ModelMappingMode {
    Passthrough,
    PassthroughMapping,
    DirectMapping,
    ProcessedMapping,
}

impl Default for ModelMappingMode {
    fn default() -> Self {
        Self::PassthroughMapping
    }
}

impl ModelMappingMode {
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

    pub(crate) fn processing_mode(self) -> ModelProcessingMode {
        match self {
            Self::Passthrough => ModelProcessingMode::Passthrough,
            Self::PassthroughMapping => ModelProcessingMode::PassthroughMapping,
            Self::DirectMapping => ModelProcessingMode::MappingThenProcessed,
            Self::ProcessedMapping => ModelProcessingMode::ProcessedThenMapping,
        }
    }
}

#[derive(Default, Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AccountOverrides {
    pub request_timeout_secs: Option<u64>,
    pub stream_request_timeout_secs: Option<u64>,
    pub stream_idle_timeout_secs: Option<u64>,
    pub stream_first_output_timeout_secs: Option<u64>,
    pub usage_projection_uplift_percent: Option<u32>,
    pub usage_projection_cost_floor_enabled: Option<bool>,
    pub usage_projection_cost_floor_margin_percent: Option<u32>,
    pub usage_projection_output_uplift_min_tokens: Option<i32>,
    pub usage_projection_output_uplift_percent: Option<u32>,
}
impl AccountOverrides {
    pub fn merge(&self, config: &AccountsConfig) -> AccountsConfig {
        let mut effective = config.clone();
        effective.request_timeout_secs = self
            .request_timeout_secs
            .unwrap_or(config.request_timeout_secs);
        effective.stream_request_timeout_secs = self
            .stream_request_timeout_secs
            .unwrap_or(config.stream_request_timeout_secs);
        effective.stream_idle_timeout_secs = self
            .stream_idle_timeout_secs
            .unwrap_or(config.stream_idle_timeout_secs);
        effective.stream_first_output_timeout_secs = self
            .stream_first_output_timeout_secs
            .unwrap_or(config.stream_first_output_timeout_secs);
        effective.usage_projection_uplift_percent = self
            .usage_projection_uplift_percent
            .unwrap_or(config.usage_projection_uplift_percent);
        effective.usage_projection_cost_floor_enabled = self
            .usage_projection_cost_floor_enabled
            .unwrap_or(config.usage_projection_cost_floor_enabled);
        effective.usage_projection_cost_floor_margin_percent = self
            .usage_projection_cost_floor_margin_percent
            .unwrap_or(config.usage_projection_cost_floor_margin_percent);
        effective.usage_projection_output_uplift_min_tokens = self
            .usage_projection_output_uplift_min_tokens
            .unwrap_or(config.usage_projection_output_uplift_min_tokens);
        effective.usage_projection_output_uplift_percent = self
            .usage_projection_output_uplift_percent
            .unwrap_or(config.usage_projection_output_uplift_percent);
        effective
    }
    pub fn validate(&self) -> Result<(), String> {
        crate::admin::service::validate_accounts_config(&self.merge(&AccountsConfig::default()))
    }
}
pub(crate) fn default_cost_multiplier() -> f64 {
    1.0
}
pub(crate) fn validate_account_fields(
    proxy_url: Option<&str>,
    multiplier: f64,
    overrides: &AccountOverrides,
) -> anyhow::Result<()> {
    if !multiplier.is_finite() || multiplier <= 0.0 {
        anyhow::bail!("costMultiplier 必须大于 0");
    }
    if let Some(proxy) = proxy_url.filter(|url| !url.trim().is_empty()) {
        let url = reqwest::Url::parse(proxy)?;
        if !matches!(url.scheme(), "http" | "https" | "socks5" | "socks5h")
            || url.host_str().is_none()
        {
            anyhow::bail!("proxyUrl 必须使用 http/https/socks5/socks5h");
        }
        reqwest::Proxy::all(proxy)?;
    }
    overrides.validate().map_err(anyhow::Error::msg)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Account {
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub proxy_url: Option<String>,
    #[serde(default = "default_cost_multiplier")]
    pub cost_multiplier: f64,
    #[serde(default)]
    pub overrides: AccountOverrides,
    pub id: u64,
    /// Monotonic PostgreSQL row revision used to fence selection-to-send races.
    #[serde(default = "default_account_revision")]
    pub revision: u64,
    pub name: String,
    pub base_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub masked_api_key: Option<String>,
    pub auth_type: AccountAuthType,
    #[serde(default)]
    pub header_profile: AccountHeaderProfile,
    #[serde(default)]
    pub append_beta_query: bool,
    #[serde(default)]
    pub header_overrides: HashMap<String, String>,
    #[serde(default)]
    pub wire_profile: AccountWireProfile,
    #[serde(default)]
    pub tls_profile: AccountTlsProfile,
    pub enabled: bool,
    pub priority: i32,
    pub max_concurrent_requests: u32,
    pub usage_projection_mode: UsageProjectionMode,
    #[serde(default)]
    pub raw_usage_source: RawUsageSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream_response_mode: Option<StreamResponseMode>,
    pub auto_disable_policy: AutoDisablePolicy,
    #[serde(default)]
    pub pre_output_stream_retry_mode: StreamRetryMode,
    pub auto_disabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_disabled_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_disabled_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_disabled_until: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_disabled_last_error: Option<String>,
    #[serde(default)]
    pub model_mapping_mode: ModelMappingMode,
    #[serde(default)]
    pub model_mapping_require_match: bool,
    #[serde(default)]
    pub model_mapping_rules: Vec<ModelMappingRule>,
    #[serde(default)]
    pub supported_models: Vec<String>,
    #[serde(default)]
    pub model_filter_mode: crate::model::model_support::ModelFilterMode,
    #[serde(default)]
    pub route_mode: RouteRuleMode,
    #[serde(default)]
    pub route_rules: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Secret-free, pre-normalized projection used only for cheap routing eligibility checks.
/// Dispatch always reloads an authoritative request-scoped `Account` from PostgreSQL.
#[derive(Debug, Clone)]
pub(crate) struct AccountEligibility {
    pub(crate) id: u64,
    pub(crate) enabled: bool,
    pub(crate) auto_disabled: bool,
    pub(crate) auto_disabled_until: Option<DateTime<Utc>>,
    /// 原始 `supportedModels` 列表；匹配时经 [`supported_models_match`] 的线程局部缓存展开，
    /// 与权威 `Account` 路径同一套 allowlist 规则（含家族别名），避免快照与权威判定不一致。
    pub(crate) supported_models: Arc<Vec<String>>,
    pub(crate) model_filter_mode: crate::model::model_support::ModelFilterMode,
    pub(crate) model_mapping_mode: ModelMappingMode,
    pub(crate) model_mapping_rules: Arc<Vec<ModelMappingRule>>,
    pub(crate) route_mode: RouteRuleMode,
    pub(crate) route_rules: Arc<Vec<String>>,
}

impl AccountEligibility {
    pub(crate) fn is_auto_disabled_at(&self, now: DateTime<Utc>) -> bool {
        self.auto_disabled
            && self
                .auto_disabled_until
                .map(|until| until > now)
                .unwrap_or(true)
    }
}

pub(crate) fn account_eligibility_from_pool(pool: &Account) -> AccountEligibility {
    AccountEligibility {
        id: pool.id,
        enabled: pool.enabled,
        auto_disabled: pool.auto_disabled,
        auto_disabled_until: pool.auto_disabled_until,
        supported_models: Arc::new(pool.supported_models.clone()),
        model_filter_mode: pool.model_filter_mode,
        model_mapping_mode: pool.model_mapping_mode,
        model_mapping_rules: Arc::new(pool.model_mapping_rules.clone()),
        route_mode: pool.route_mode,
        route_rules: Arc::new(normalize_route_rules(&pool.route_rules)),
    }
}

impl Account {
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
                .map(mask_account_key)
                .or_else(|| self.masked_api_key.clone());
        }
        masked.api_key = None;
        masked
    }
}

pub(crate) fn default_account_revision() -> u64 {
    1
}

pub(crate) fn default_priority() -> i32 {
    100
}

pub(crate) fn default_account_concurrency() -> u32 {
    10
}

pub fn mask_account_key(value: &str) -> String {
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

pub(crate) const ACCOUNT_HEADER_OVERRIDE_MAX_ENTRIES: usize = 64;
pub(crate) const ACCOUNT_HEADER_OVERRIDE_MAX_NAME_LEN: usize = 200;
pub(crate) const ACCOUNT_HEADER_OVERRIDE_MAX_VALUE_LEN: usize = 8192;

pub fn normalize_account_header_overrides(
    raw: HashMap<String, String>,
) -> anyhow::Result<HashMap<String, String>> {
    if raw.len() > ACCOUNT_HEADER_OVERRIDE_MAX_ENTRIES {
        anyhow::bail!(
            "header_overrides cannot contain more than {} entries",
            ACCOUNT_HEADER_OVERRIDE_MAX_ENTRIES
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
        if name.len() > ACCOUNT_HEADER_OVERRIDE_MAX_NAME_LEN {
            anyhow::bail!("header override name is too long: {}", name);
        }
        if value.len() > ACCOUNT_HEADER_OVERRIDE_MAX_VALUE_LEN {
            anyhow::bail!("header override value is too long: {}", name);
        }
        if account_header_override_blocked(&name) {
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

pub(crate) fn account_header_override_blocked(lower: &str) -> bool {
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
            | "x-codex-turn-state"
            | "x-codex-turn-metadata"
            | "chatgpt-account-id"
            | "x-claude-code-session-id"
            | "x-client-request-id"
            | "x-grok-conv-id"
    )
}
