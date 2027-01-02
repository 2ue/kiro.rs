//! Kiro API Provider
//!
//! 核心组件，负责与 Kiro API 通信
//! 支持流式和非流式请求
//! 支持多凭据故障转移和重试
//! 支持按凭据级 endpoint 切换不同 Kiro API 端点

use chrono::Utc;
use once_cell::sync::OnceCell;
use reqwest::header::{CONTENT_TYPE, HeaderMap, HeaderValue};
use reqwest::{Client, Method};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU64, Ordering},
};
use std::time::{Duration, Instant};
use tokio::time::sleep;

use crate::anthropic::inference_attempt_budget::{
    AuxiliaryAttemptBudget, AuxiliaryAttemptBudgetExhausted, AuxiliaryAttemptKind,
    InferenceAttemptBudget, InferenceAttemptKind, InferenceAttemptRejection,
};
use crate::anthropic::model_capabilities::{
    KiroReasoningCapabilityState, intersect_authoritative_reasoning_schemas,
};
use crate::anthropic::payload_guard::kiro_payload_weight;
use crate::http_client::{
    HttpSendError, ProxyConfig, build_client, execute_with_response_header_timeout,
    response_bytes_with_limit_and_body_timeout, response_text_with_limit_and_body_timeout,
    send_with_response_header_timeout,
};
use crate::kiro::call_trace::{
    KiroCallError, KiroCallFailureKind, KiroCredentialAttempt, McpCallAttributionSink,
    SelectionFailureSummary, summarize_attempts,
};
use crate::kiro::endpoint::cli::{
    CLI_ENDPOINT_NAME, CliEndpoint, is_user_request_rate_exceeded,
    parse_feature_config_create_response,
};
use crate::kiro::endpoint::responses::{CLI_RESPONSES_ENDPOINT_NAME, RESPONSES_ENDPOINT_NAME};
use crate::kiro::endpoint::{
    EndpointOperation, EndpointRoutingPlan, KiroEndpoint, RequestContext, configured_upstream_url,
    endpoint_auth_kind, protocol_for_endpoint_name, resolve_endpoint_candidates_for_primary,
};
use crate::kiro::machine_id;
use crate::kiro::model::available_models::{
    KiroAvailableModel, KiroAvailableModelCatalog, KiroAvailableModelsResponse,
};
use crate::kiro::model::credentials::{KiroCredentials, profile_arn_region};
use crate::kiro::protocol::{
    KIRO_BUILDER_ID_PLACEHOLDER_ARN, extract_preferred_profile_arn, is_external_idp_credentials,
    is_real_profile_arn, profile_arn_discovery_applies, profile_listing_denied_for_builder_id,
    resolve_mcp_profile_arn, resolve_models_profile_arn, resolve_streaming_profile_arn,
};
use crate::kiro::retry_pipeline::{
    BerserkPlan, RotationCursor, RotationStep, auxiliary_region_candidates,
};
use crate::kiro::token_manager::{
    AcquireMode, AutomaticTokenRecoveryOutcome, AuxiliaryConcurrencyKind,
    AuxiliaryConcurrencySaturated, CallContext, CredentialRiskControlReason, DispatchAdmission,
    EXTERNAL_CREDENTIAL_CONTEXT_ID, InFlightKind, InFlightLeaseGuard, LocalPoolRouteState,
    LocalSchedulerErrorKind, MultiTokenManager, RefreshFailure, TokenRefreshAdmissionRejected,
    TransientFailureKind, local_scheduler_error_kind,
};
use crate::model::config::{Config, TlsBackend};
use crate::model::model_support::normalize_supported_models;
use parking_lot::Mutex;

/// 自动模式下单个下游请求共享的 provider 尝试预算，避免随凭据池规模放大上游 RPM。
const DEFAULT_AUTO_RETRY_ATTEMPTS: usize = 3;

/// Kiro 上游模型容量不足时返回的 `reason`。
const MODEL_TEMPORARILY_UNAVAILABLE_REASON: &str = "MODEL_TEMPORARILY_UNAVAILABLE";
const INSUFFICIENT_MODEL_CAPACITY_REASON: &str = "INSUFFICIENT_MODEL_CAPACITY";

/// Global model discovery is an auxiliary operation, not an inference request. Keep its
/// credential fan-out independent from the size of the configured account pool.
const MODEL_DISCOVERY_MAX_CREDENTIAL_ATTEMPTS: usize = 4;
const MODEL_DISCOVERY_MAX_HTTP_SENDS: usize = 20;
const TIER_MODEL_LIST_FETCH_FAILURE_COOLDOWN: Duration = Duration::from_secs(60);

mod api_keys;
pub mod model_diagnostics;
mod rejected_reasoning;

#[derive(Debug)]
struct ModelDiscoverySendBudget {
    consumed: usize,
    limit: usize,
}

impl ModelDiscoverySendBudget {
    fn new() -> Self {
        Self {
            consumed: 0,
            limit: MODEL_DISCOVERY_MAX_HTTP_SENDS,
        }
    }

    fn reserve(&mut self) -> anyhow::Result<()> {
        if self.consumed >= self.limit {
            anyhow::bail!(
                "model discovery HTTP send budget exhausted ({}/{})",
                self.consumed,
                self.limit
            );
        }
        self.consumed += 1;
        Ok(())
    }
}

fn merge_model_discovery_catalogs(
    catalogs: Vec<Vec<KiroAvailableModel>>,
    cohort_complete: bool,
) -> Vec<KiroAvailableModel> {
    let mut per_credential = Vec::with_capacity(catalogs.len());
    let mut merged = BTreeMap::<String, KiroAvailableModel>::new();
    for catalog in catalogs {
        let mut by_model = BTreeMap::<String, KiroAvailableModel>::new();
        for mut model in catalog {
            let model_id = model.model_id.trim().to_string();
            if model_id.is_empty() {
                continue;
            }
            model.model_id = model_id.clone();
            if by_model.insert(model_id.clone(), model.clone()).is_some() {
                // Conflicting duplicate entries inside one authoritative catalog cannot establish
                // a safe native-reasoning contract.
                model.additional_model_request_fields_schema = Some(serde_json::Value::Null);
                by_model.insert(model_id.clone(), model.clone());
            }
            merged.entry(model_id).or_insert(model);
        }
        per_credential.push(by_model);
    }

    for (model_id, model) in &mut merged {
        let state = if !cohort_complete {
            KiroReasoningCapabilityState::Unknown
        } else {
            let present: Vec<&BTreeMap<String, KiroAvailableModel>> = per_credential
                .iter()
                .filter(|catalog| catalog.contains_key(model_id))
                .collect();
            if present.is_empty() {
                KiroReasoningCapabilityState::AuthoritativeAbsent
            } else {
                intersect_authoritative_reasoning_schemas(present.iter().map(|catalog| {
                    catalog
                        .get(model_id)
                        .and_then(|model| model.additional_model_request_fields_schema.as_ref())
                }))
            }
        };
        model.additional_model_request_fields_schema = match state {
            KiroReasoningCapabilityState::Supported(capability) => Some(capability.to_schema()),
            KiroReasoningCapabilityState::AuthoritativeAbsent => None,
            KiroReasoningCapabilityState::LegacyFallback
            | KiroReasoningCapabilityState::Unknown
            | KiroReasoningCapabilityState::AuthoritativeInvalid => Some(serde_json::Value::Null),
        };
    }
    merged.into_values().collect()
}

/// Failed enterprise profile discovery is best-effort. Keep deterministic upstream failures out
/// of the inference retry loop while still allowing bounded recovery without an operator restart.
const PROFILE_ARN_DISCOVERY_NEGATIVE_BACKOFF_BASE: Duration = Duration::from_secs(5);
const PROFILE_ARN_DISCOVERY_NEGATIVE_BACKOFF_MAX: Duration = Duration::from_secs(60);

/// A short success handoff lets callers that acquired stale contexts before persistence completed
/// observe the leader's result. Normal calls subsequently read the persisted ARN and never touch
/// this state.
const PROFILE_ARN_DISCOVERY_SUCCESS_HANDOFF_TTL: Duration = Duration::from_secs(30);

/// This is process-local coordination state, not a credential registry. Bound it independently
/// from malformed imports or repeated credential replacement.
const PROFILE_ARN_DISCOVERY_MAX_ENTRIES: usize = 2_048;

/// `GetFeatureConfiguration` 旗标缓存 TTL。对齐 cli2api 的 15 分钟会话级缓存：
/// 上游把账号分批迁移到 CreateResponse，旗标在分钟级变化，但没必要每个请求都握手。
const FEATURE_CONFIG_CACHE_TTL: Duration = Duration::from_secs(15 * 60);

/// 探测失败后的负缓存退避（指数增长，读失败保持 legacy 且不阻断请求）。
const FEATURE_CONFIG_NEGATIVE_BACKOFF_BASE: Duration = Duration::from_secs(30);
const FEATURE_CONFIG_NEGATIVE_BACKOFF_MAX: Duration = Duration::from_secs(15 * 60);

/// 旗标缓存条目上限：进程内 per-credential 协调状态，独立于凭据池规模收敛。
const FEATURE_CONFIG_MAX_ENTRIES: usize = 2_048;

/// Kiro provider 不设置 reqwest 整请求总超时：流式正文由 Anthropic SSE idle timeout 管控，
/// 请求头和非流式 body 分别由专门的 timeout helper 管控。
const KIRO_CLIENT_TOTAL_TIMEOUT_SECS: u64 = 0;
const KIRO_CLIENT_CACHE_MAX_ENTRIES: usize = 256;
const PROVIDER_DIAGNOSTIC_BODY_MAX_BYTES: usize = 1024 * 1024;
const PROVIDER_AUXILIARY_BODY_MAX_BYTES: usize = 4 * 1024 * 1024;

type ThinkingSignatureRetryBodyBuilder<'a> =
    Box<dyn FnOnce() -> anyhow::Result<String> + Send + 'a>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ApiUpstreamFailureKind {
    InvalidRequest,
    Auth,
    RateLimit,
    Quota,
    RiskControl,
    Server,
    Timeout,
    ResponseTooLarge,
    BodyRead,
    Protocol,
    Unknown,
}

impl ApiUpstreamFailureKind {
    fn as_error_type(self) -> &'static str {
        match self {
            Self::InvalidRequest => "invalid_request",
            Self::Auth => "auth_error",
            Self::RateLimit => "rate_limit",
            Self::Quota => "quota_exhausted",
            Self::RiskControl => "risk_control",
            Self::Server => "server_error",
            Self::Timeout => "upstream_timeout",
            Self::ResponseTooLarge => "response_too_large",
            Self::BodyRead => "body_read_error",
            Self::Protocol => "protocol_error",
            Self::Unknown => "unknown_upstream_error",
        }
    }

    fn scheduler_reason(self) -> &'static str {
        match self {
            Self::InvalidRequest => "api_invalid_request",
            Self::Auth => "api_auth_error",
            Self::RateLimit => "api_rate_limit",
            Self::Quota => "api_quota_exhausted",
            Self::RiskControl => "api_risk_control",
            Self::Server => "api_server_error",
            Self::Timeout => "api_timeout",
            Self::ResponseTooLarge => "api_response_too_large",
            Self::BodyRead => "api_body_read_error",
            Self::Protocol => "api_protocol_error",
            Self::Unknown => "api_unknown_upstream_error",
        }
    }

    fn transient_failure_kind(self) -> Option<TransientFailureKind> {
        match self {
            Self::RateLimit => Some(TransientFailureKind::RateLimit),
            Self::Server => Some(TransientFailureKind::Server),
            Self::Timeout | Self::BodyRead => Some(TransientFailureKind::Network),
            Self::ResponseTooLarge | Self::Protocol => Some(TransientFailureKind::Protocol),
            Self::InvalidRequest | Self::Auth | Self::Quota | Self::RiskControl | Self::Unknown => {
                None
            }
        }
    }

    fn is_retryable(self) -> bool {
        self.transient_failure_kind().is_some()
    }

    /// 换任何账号都可能遇到、与账号本身无关的上游故障（5xx、超时、读取/协议错误）。
    /// 限流、鉴权、额度、风控是账号问题，不在其中。
    fn is_upstream_fault(self) -> bool {
        matches!(
            self,
            Self::Server | Self::Timeout | Self::BodyRead | Self::ResponseTooLarge | Self::Protocol
        )
    }

    fn effective_public_status(self, upstream_status: reqwest::StatusCode) -> u16 {
        match self {
            Self::RateLimit => 429,
            Self::InvalidRequest => 400,
            _ => upstream_status.as_u16(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UpstreamContentKind {
    EventStream,
    Sse,
    Json,
    Other,
    Missing,
}

impl UpstreamContentKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::EventStream => "eventstream",
            Self::Sse => "sse",
            Self::Json => "json",
            Self::Other => "other",
            Self::Missing => "missing",
        }
    }
}

struct ApiUpstreamBody {
    text: String,
    bytes: usize,
}

/// LLM 明文采集：记录即将发出的上游请求（URL、最终请求头、完整请求体）。
// 采集记录与调用点一一对应：phase、attempt、账号、endpoint、Region 都是该次发送的独立维度。
#[allow(clippy::too_many_arguments)]
fn capture_upstream_request<A>(
    request_id: Option<&str>,
    phase: &'static str,
    attempt: A,
    credential_id: u64,
    endpoint: &str,
    region: &str,
    config: &Config,
    request: &reqwest::RequestBuilder,
) where
    A: TryInto<u64>,
{
    if !crate::diagnostics::capture::is_active() {
        return;
    }
    // 克隆后构建以读取 decorate 之后的最终头部；字符串请求体可无损克隆。
    let Some(built) = request.try_clone().and_then(|builder| builder.build().ok()) else {
        return;
    };
    let attempt = attempt.try_into().unwrap_or(u64::MAX);
    let client_version = client_version_from_headers(built.headers())
        .unwrap_or_else(|| config.effective_kiro_version());
    crate::diagnostics::capture::record("upstream_request", request_id, || {
        serde_json::json!({
            "phase": phase,
            "attempt": attempt + 1,
            "credentialId": credential_id,
            "route": upstream_capture_route(endpoint, region, &client_version),
            "method": built.method().as_str(),
            "url": crate::diagnostics::capture::redacted_url(built.url()),
            "headers": crate::diagnostics::capture::http_headers_json(built.headers()),
            "body": built
                .body()
                .and_then(reqwest::Body::as_bytes)
                .map(crate::diagnostics::capture::body_json),
        })
    });
}

/// LLM 明文采集：记录上游响应状态与响应头。
// 采集记录与调用点一一对应：phase、attempt、账号、endpoint、Region 都是该次发送的独立维度。
#[allow(clippy::too_many_arguments)]
fn capture_upstream_response<A>(
    request_id: Option<&str>,
    phase: &'static str,
    attempt: A,
    credential_id: u64,
    endpoint: &str,
    region: &str,
    config: &Config,
    response: &reqwest::Response,
    header_wait: Duration,
) where
    A: TryInto<u64>,
{
    let attempt = attempt.try_into().unwrap_or(u64::MAX);
    let client_version = config.effective_kiro_version();
    crate::diagnostics::capture::record("upstream_response", request_id, || {
        serde_json::json!({
            "phase": phase,
            "attempt": attempt + 1,
            "credentialId": credential_id,
            "route": upstream_capture_route(endpoint, region, &client_version),
            "status": response.status().as_u16(),
            "httpVersion": format!("{:?}", response.version()),
            "headerWaitMs": header_wait.as_millis() as u64,
            "headers": crate::diagnostics::capture::http_headers_json(response.headers()),
        })
    });
}

/// LLM 明文采集：记录上游非成功响应体。
// 采集记录与调用点一一对应：phase、attempt、账号、endpoint、Region 都是该次发送的独立维度。
#[allow(clippy::too_many_arguments)]
fn capture_upstream_error_body<A>(
    request_id: Option<&str>,
    phase: &'static str,
    attempt: A,
    credential_id: u64,
    endpoint: &str,
    region: &str,
    config: &Config,
    status: reqwest::StatusCode,
    body: &ApiUpstreamBody,
) where
    A: TryInto<u64>,
{
    let attempt = attempt.try_into().unwrap_or(u64::MAX);
    let client_version = config.effective_kiro_version();
    crate::diagnostics::capture::record("upstream_error_body", request_id, || {
        serde_json::json!({
            "phase": phase,
            "attempt": attempt + 1,
            "credentialId": credential_id,
            "route": upstream_capture_route(endpoint, region, &client_version),
            "status": status.as_u16(),
            "bytes": body.bytes,
            "body": crate::diagnostics::capture::body_json(body.text.as_bytes()),
        })
    });
}

fn upstream_capture_route(endpoint: &str, region: &str, client_version: &str) -> serde_json::Value {
    serde_json::json!({
        "endpoint": endpoint,
        "region": region,
        "clientVersion": client_version,
    })
}

fn client_version_from_headers(headers: &HeaderMap) -> Option<String> {
    ["x-amz-user-agent", "user-agent"]
        .into_iter()
        .filter_map(|header| headers.get(header).and_then(|value| value.to_str().ok()))
        .flat_map(|value| {
            ["KiroIDE-", "appVersion-"]
                .into_iter()
                .filter_map(move |marker| {
                    value.split_once(marker).map(|(_, version)| {
                        version
                            .chars()
                            .take_while(|character| character.is_ascii_digit() || *character == '.')
                            .collect::<String>()
                    })
                })
        })
        .find_map(|version| crate::kiro::kiro_version::sanitize_version(&version))
}

#[derive(Debug, Clone, Copy)]
struct ApiUpstreamBodyReadFailure {
    kind: ApiUpstreamFailureKind,
    body_bytes: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpCallFailureKind {
    Scheduler,
    InvalidRequest,
    RateLimit,
    Timeout,
    ResponseTooLarge,
    BodyRead,
    Protocol,
    Upstream,
    AttemptLimit,
    AuxiliaryAttemptLimit,
    AuxiliaryConcurrency,
}

impl McpCallFailureKind {
    fn as_error_type(self) -> &'static str {
        match self {
            Self::Scheduler => "mcp_scheduler_unavailable",
            Self::InvalidRequest => "mcp_invalid_request",
            Self::RateLimit => "mcp_rate_limit",
            Self::Timeout => "mcp_timeout",
            Self::ResponseTooLarge => "mcp_response_too_large",
            Self::BodyRead => "mcp_body_read",
            Self::Protocol => "mcp_protocol",
            Self::Upstream => "mcp_upstream",
            Self::AttemptLimit => "mcp_attempt_limit",
            Self::AuxiliaryAttemptLimit => "mcp_auxiliary_attempt_limit",
            Self::AuxiliaryConcurrency => "mcp_auxiliary_concurrency",
        }
    }

    fn scheduler_reason(self) -> &'static str {
        match self {
            Self::Scheduler => "scheduler_unavailable",
            Self::InvalidRequest => "invalid_request",
            Self::RateLimit => "rate_limit",
            Self::Timeout => "body_timeout",
            Self::ResponseTooLarge => "response_too_large",
            Self::BodyRead => "body_read",
            Self::Protocol => "protocol_failure",
            Self::Upstream => "upstream_error",
            Self::AttemptLimit => "attempt_limit",
            Self::AuxiliaryAttemptLimit => "auxiliary_attempt_limit",
            Self::AuxiliaryConcurrency => "auxiliary_concurrency",
        }
    }

    fn should_retry_mcp_with_alternate_credential(self) -> bool {
        matches!(
            self,
            Self::RateLimit | Self::Timeout | Self::BodyRead | Self::Upstream
        )
    }
}

#[derive(Debug, Clone, Default)]
pub struct McpCallAttribution {
    pub credential_id: Option<u64>,
    pub credential_label: Option<String>,
    pub attempts: Vec<KiroCredentialAttempt>,
    pub selection_failure: Option<SelectionFailureSummary>,
}

#[derive(Debug)]
struct McpCallError {
    kind: McpCallFailureKind,
    message: String,
    attribution: McpCallAttribution,
}

impl std::fmt::Display for McpCallError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for McpCallError {}

fn should_log_upstream_body_size_at_info(body_weight: usize, config: &Config) -> bool {
    let payload_guard_limit = if config.payload_guard_max_bytes > 0 {
        config.payload_guard_kiro_max_weight
    } else {
        0
    };
    let near_payload_guard_limit =
        payload_guard_limit > 0 && body_weight > payload_guard_limit.saturating_mul(70) / 100;
    let compression_enabled =
        config.compression.enabled && config.compression.whitespace_compression;

    near_payload_guard_limit || compression_enabled
}

/// 账号防封：上游发送前的请求节拍抖动。
///
/// 关闭防封总开关或抖动开关时立即返回；开启后在 `min..max` 毫秒之间随机等待，
/// 打散固定请求节拍。配置颠倒时自动交换，`max=0` 时视为关闭。
async fn apply_account_protection_request_jitter(config: &Config) {
    if !config.account_protection_enabled || !config.account_protection_request_jitter_enabled {
        return;
    }
    let min_ms = config
        .account_protection_request_jitter_min_ms
        .min(config.account_protection_request_jitter_max_ms);
    let max_ms = config
        .account_protection_request_jitter_min_ms
        .max(config.account_protection_request_jitter_max_ms);
    if max_ms == 0 {
        return;
    }
    let wait_ms = if max_ms <= min_ms {
        max_ms
    } else {
        min_ms + fastrand::u64(min_ms..max_ms)
    };
    if wait_ms > 0 {
        tokio::time::sleep(std::time::Duration::from_millis(wait_ms)).await;
    }
}

#[derive(Debug, Clone, Copy)]
struct ProfileArnDiscoveryPolicy {
    negative_backoff_base: Duration,
    negative_backoff_max: Duration,
    success_handoff_ttl: Duration,
    max_entries: usize,
}

impl Default for ProfileArnDiscoveryPolicy {
    fn default() -> Self {
        Self {
            negative_backoff_base: PROFILE_ARN_DISCOVERY_NEGATIVE_BACKOFF_BASE,
            negative_backoff_max: PROFILE_ARN_DISCOVERY_NEGATIVE_BACKOFF_MAX,
            success_handoff_ttl: PROFILE_ARN_DISCOVERY_SUCCESS_HANDOFF_TTL,
            max_entries: PROFILE_ARN_DISCOVERY_MAX_ENTRIES,
        }
    }
}

impl ProfileArnDiscoveryPolicy {
    fn negative_backoff(self, failures: u32) -> Duration {
        let exponent = failures.saturating_sub(1).min(10);
        self.negative_backoff_base
            .saturating_mul(1_u32 << exponent)
            .min(self.negative_backoff_max)
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct ProfileArnDiscoveryKey {
    credential_id: u64,
    identity: [u8; 32],
}

enum ProfileArnDiscoveryEntryState {
    Idle {
        previous_failures: u32,
    },
    InFlight {
        previous_failures: u32,
    },
    Negative {
        failures: u32,
        retry_at: Instant,
    },
    Resolved {
        profile_arn: String,
        expires_at: Instant,
    },
}

struct ProfileArnDiscoveryEntry {
    gate: tokio::sync::Mutex<()>,
    state: Mutex<ProfileArnDiscoveryEntryState>,
    last_used: AtomicU64,
}

impl ProfileArnDiscoveryEntry {
    fn new(last_used: u64) -> Self {
        Self {
            gate: tokio::sync::Mutex::new(()),
            state: Mutex::new(ProfileArnDiscoveryEntryState::Idle {
                previous_failures: 0,
            }),
            last_used: AtomicU64::new(last_used),
        }
    }
}

/// `GetFeatureConfiguration` 握手解析出的 `create_response_api` 旗标状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FeatureConfigState {
    /// 上游命中 `create_response` 旗标：该账号已迁移，推理必须走 `cli-responses`。
    CreateResponseEnabled,
    /// 旗标缺失或未启用：账号仍在旧 wire 上，保持现有路由。
    Legacy,
}

impl FeatureConfigState {
    fn from_parsed(enabled: bool) -> Self {
        if enabled {
            Self::CreateResponseEnabled
        } else {
            Self::Legacy
        }
    }
}

enum FeatureConfigEntryState {
    Idle {
        previous_failures: u32,
    },
    InFlight {
        previous_failures: u32,
    },
    Negative {
        failures: u32,
        retry_at: Instant,
    },
    Resolved {
        state: FeatureConfigState,
        expires_at: Instant,
    },
}

/// 每凭据的特性旗标探测协调状态：tokio gate 做单飞，state 做缓存。
struct FeatureConfigEntry {
    gate: tokio::sync::Mutex<()>,
    state: Mutex<FeatureConfigEntryState>,
    last_used: AtomicU64,
}

impl FeatureConfigEntry {
    fn new(last_used: u64) -> Self {
        Self {
            gate: tokio::sync::Mutex::new(()),
            state: Mutex::new(FeatureConfigEntryState::Idle {
                previous_failures: 0,
            }),
            last_used: AtomicU64::new(last_used),
        }
    }
}

/// 缓存键：credential_id + 身份摘要，避免凭据被替换后继承旧旗标。
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct FeatureConfigKey {
    credential_id: u64,
    identity: [u8; 32],
}

#[derive(Default)]
struct ProfileArnDiscoveryMetrics {
    upstream_attempts: AtomicU64,
    successes: AtomicU64,
    negative_results: AtomicU64,
    coalesced_waiters: AtomicU64,
    negative_cache_suppressions: AtomicU64,
    state_capacity_suppressions: AtomicU64,
    request_budget_suppressions: AtomicU64,
    concurrency_suppressions: AtomicU64,
}

/// Process-local accounting for the `ListAvailableProfiles` auxiliary channel. These counters are
/// intentionally separate from request-scoped inference attempts.
#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct ProfileArnDiscoveryMetricsSnapshot {
    pub upstream_attempts: u64,
    pub successes: u64,
    pub negative_results: u64,
    pub coalesced_waiters: u64,
    pub negative_cache_suppressions: u64,
    pub state_capacity_suppressions: u64,
    pub request_budget_suppressions: u64,
    pub concurrency_suppressions: u64,
}

#[cfg(test)]
impl ProfileArnDiscoveryMetrics {
    fn snapshot(&self) -> ProfileArnDiscoveryMetricsSnapshot {
        ProfileArnDiscoveryMetricsSnapshot {
            upstream_attempts: self.upstream_attempts.load(Ordering::Relaxed),
            successes: self.successes.load(Ordering::Relaxed),
            negative_results: self.negative_results.load(Ordering::Relaxed),
            coalesced_waiters: self.coalesced_waiters.load(Ordering::Relaxed),
            negative_cache_suppressions: self.negative_cache_suppressions.load(Ordering::Relaxed),
            state_capacity_suppressions: self.state_capacity_suppressions.load(Ordering::Relaxed),
            request_budget_suppressions: self.request_budget_suppressions.load(Ordering::Relaxed),
            concurrency_suppressions: self.concurrency_suppressions.load(Ordering::Relaxed),
        }
    }
}

/// Kiro API Provider
///
/// 核心组件，负责与 Kiro API 通信
/// 支持多凭据故障转移和重试机制
/// 按凭据 `endpoint` 字段选择 [`KiroEndpoint`] 实现
pub struct KiroProvider {
    token_manager: Arc<MultiTokenManager>,
    /// 全局代理配置（用于凭据无自定义代理时的回退）
    global_proxy: Option<ProxyConfig>,
    /// Client 缓存：key = effective proxy config, value = single-flight client cell
    /// 不同代理配置的凭据使用不同的 Client，共享相同代理的凭据复用 Client
    client_cache: Mutex<ProviderClientCache>,
    client_cache_builds: AtomicU64,
    /// TLS 后端配置
    tls_backend: TlsBackend,
    /// 端点实现注册表（key: endpoint 名称）
    endpoints: HashMap<String, Arc<dyn KiroEndpoint>>,
    /// 默认端点名称（凭据未指定 endpoint 时使用）
    default_endpoint: String,
    /// Prevent startup and Admin model discovery from scanning the account pool concurrently.
    model_discovery_in_progress: AtomicBool,
    /// Rotates representative accounts within a stable capability cohort across bounded syncs.
    model_discovery_round: AtomicU64,
    /// Per-credential auxiliary profile discovery coordination. The map is bounded and stores
    /// only SHA-256 identities, never raw credential secrets.
    profile_arn_discovery_entries:
        Mutex<HashMap<ProfileArnDiscoveryKey, Arc<ProfileArnDiscoveryEntry>>>,
    profile_arn_discovery_clock: AtomicU64,
    profile_arn_discovery_policy: ProfileArnDiscoveryPolicy,
    profile_arn_discovery_metrics: ProfileArnDiscoveryMetrics,
    /// Per-credential `GetFeatureConfiguration` feature-flag coordination state. Process-local
    /// and bounded; keys store only SHA-256 identities, never raw credential secrets.
    feature_config_entries: Mutex<HashMap<FeatureConfigKey, Arc<FeatureConfigEntry>>>,
    feature_config_clock: AtomicU64,
    /// P1-3：同账号端点轮换的每凭据请求计数（进程内、按凭据 id 共享游标）。
    endpoint_rotation_counters: Mutex<HashMap<u64, u64>>,
    /// P1-6：出站请求节奏平滑槽位（进程内全局匀速整形，默认关闭零开销）。
    upstream_request_pacer: crate::kiro::pacing::UpstreamRequestPacer,
    /// Weak handle to this provider for background work started from `&self` paths.
    self_handle: std::sync::OnceLock<std::sync::Weak<KiroProvider>>,
    /// Per-tier model-list fetch state, including a failure cooldown.
    tier_list_fetches: Mutex<HashMap<&'static str, TierModelListFetchState>>,
    model_access_reviews: Mutex<HashMap<u64, Instant>>,
    model_access_review_slots: Arc<tokio::sync::Semaphore>,
    /// Historical thinking signatures the upstream rejected, per conversation.
    rejected_reasoning_signatures: rejected_reasoning::RejectedReasoningSignatures,
}

struct ProviderClientCacheEntry {
    client: Arc<OnceCell<Client>>,
    last_used: u64,
}

struct ProviderClientCache {
    entries: HashMap<Option<ProxyConfig>, ProviderClientCacheEntry>,
    clock: u64,
}

struct ModelDiscoveryRunGuard<'a> {
    flag: &'a AtomicBool,
}

#[derive(Default)]
struct TierModelListFetchState {
    in_flight: bool,
    retry_after: Option<Instant>,
}

impl<'a> ModelDiscoveryRunGuard<'a> {
    fn acquire(flag: &'a AtomicBool) -> anyhow::Result<Self> {
        flag.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| anyhow::anyhow!("Kiro model discovery is already in progress"))?;
        Ok(Self { flag })
    }
}

impl Drop for ModelDiscoveryRunGuard<'_> {
    fn drop(&mut self) {
        self.flag.store(false, Ordering::Release);
    }
}

pub struct KiroApiResponse {
    response: reqwest::Response,
    completion: KiroApiCompletion,
}

pub struct McpCallResponse {
    response: reqwest::Response,
    completion: McpCallCompletion,
}

enum McpEndpointSendOutcome {
    Response {
        response: Option<reqwest::Response>,
        status: reqwest::StatusCode,
        body: Option<Result<String, HttpSendError>>,
        endpoint: Arc<dyn KiroEndpoint>,
        region: String,
        physical_attempt: usize,
    },
    TransportFailure {
        error: HttpSendError,
        physical_attempt: usize,
    },
    BudgetRejected(InferenceAttemptRejection),
    SchedulerRevoked(crate::kiro::token_manager::LocalSchedulerError),
}

impl std::fmt::Debug for McpCallResponse {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("McpCallResponse")
            .field("status", &self.response.status())
            .field("credential_id", &self.completion.credential_id)
            .field("attempts", &self.completion.attempts())
            .finish()
    }
}

pub struct McpCallCompletion {
    token_manager: Arc<MultiTokenManager>,
    credential_id: u64,
    credential_label: String,
    in_flight_lease: Mutex<Option<InFlightLeaseGuard>>,
    attempts: Mutex<Vec<KiroCredentialAttempt>>,
    attempt: usize,
    status: reqwest::StatusCode,
    reported: AtomicBool,
    started_at: Instant,
    attribution_sink: Arc<McpCallAttributionSink>,
}

impl McpCallCompletion {
    #[cfg(test)]
    fn new(
        token_manager: Arc<MultiTokenManager>,
        credential_id: u64,
        credential_label: String,
        in_flight_lease: Option<InFlightLeaseGuard>,
        attempts: Vec<KiroCredentialAttempt>,
        attempt: usize,
        status: reqwest::StatusCode,
        started_at: Instant,
    ) -> Self {
        Self::new_with_attribution_sink(
            token_manager,
            credential_id,
            credential_label,
            in_flight_lease,
            attempts,
            attempt,
            status,
            started_at,
            Arc::new(McpCallAttributionSink::default()),
        )
    }

    fn new_with_attribution_sink(
        token_manager: Arc<MultiTokenManager>,
        credential_id: u64,
        credential_label: String,
        in_flight_lease: Option<InFlightLeaseGuard>,
        attempts: Vec<KiroCredentialAttempt>,
        attempt: usize,
        status: reqwest::StatusCode,
        started_at: Instant,
        attribution_sink: Arc<McpCallAttributionSink>,
    ) -> Self {
        Self {
            token_manager,
            credential_id,
            credential_label,
            in_flight_lease: Mutex::new(in_flight_lease),
            attempts: Mutex::new(attempts),
            attempt,
            status,
            reported: AtomicBool::new(false),
            started_at,
            attribution_sink,
        }
    }

    pub fn report_success(&self) {
        if self.reported.swap(true, Ordering::AcqRel) {
            return;
        }
        let attempts = {
            let mut attempts = self.attempts.lock();
            KiroProvider::push_attempt(
                &mut attempts,
                self.attempt,
                self.credential_id,
                &self.credential_label,
                Some(self.status),
                "success",
                None,
                None,
                self.started_at,
                None,
            );
            attempts.clone()
        };
        self.attribution_sink.replace(
            Some(self.credential_id),
            Some(self.credential_label.clone()),
            attempts,
        );
        if self.in_flight_lease.lock().take().is_some() {
            self.token_manager.report_success_with_latency_deferred(
                self.credential_id,
                None,
                Some(self.started_at.elapsed()),
            );
        }
    }

    pub fn report_failure(&self, kind: McpCallFailureKind) {
        if self.reported.swap(true, Ordering::AcqRel) {
            return;
        }
        let attempts = {
            let mut attempts = self.attempts.lock();
            KiroProvider::push_attempt(
                &mut attempts,
                self.attempt,
                self.credential_id,
                &self.credential_label,
                Some(self.status),
                "fail",
                Some(kind.as_error_type()),
                Some(kind.scheduler_reason().to_string()),
                self.started_at,
                None,
            );
            attempts.clone()
        };
        self.attribution_sink.replace(
            Some(self.credential_id),
            Some(self.credential_label.clone()),
            attempts,
        );

        // MCP/WebSearch is an auxiliary path. Its failures often come from the MCP/search
        // service, response-shape compatibility, or client cancellation after the model request
        // has already been admitted. Applying a global credential cooldown here can incorrectly
        // remove otherwise healthy model credentials from the main scheduler and produce
        // local_all_disabled/local_error_no_fallback waves. The usage record and attribution
        // still keep the MCP failure visible; request admission and auxiliary attempt budgets
        // bound retry pressure without poisoning core model account health.
        self.in_flight_lease.lock().take();
    }

    pub fn attribution(&self) -> McpCallAttribution {
        McpCallAttribution {
            credential_id: Some(self.credential_id),
            credential_label: Some(self.credential_label.clone()),
            attempts: self.attempts.lock().clone(),
            selection_failure: None,
        }
    }

    pub fn attempts(&self) -> Vec<KiroCredentialAttempt> {
        self.attempts.lock().clone()
    }
}

impl Drop for McpCallCompletion {
    fn drop(&mut self) {
        if !self.reported.load(Ordering::Acquire) {
            self.attribution_sink.snapshot_for_client_drop();
            self.in_flight_lease.lock().take();
        }
    }
}

impl McpCallResponse {
    pub fn into_parts(self) -> (reqwest::Response, McpCallCompletion) {
        (self.response, self.completion)
    }
}

struct ApiCallResponse {
    response: reqwest::Response,
    credential_id: u64,
    in_flight_lease: Option<InFlightLeaseGuard>,
    session_id: Option<String>,
    model: Option<String>,
    sticky_bound: bool,
    fallback_from_sticky: bool,
    attempts: Vec<KiroCredentialAttempt>,
    started_at: Instant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CredentialAuthFailureDecision {
    TokenRecoveryRetry,
    Retry { excluded_current: bool },
    Exhausted,
}

/// 非流式调用完成上报器。
///
/// 非流式响应头返回后，body 读取和事件解析仍可能失败或被取消。
/// 这个 guard 用 Drop 兜底释放并发槽，避免调用链中途退出导致凭据长期不可调度。
pub struct KiroApiCompletion {
    token_manager: Arc<MultiTokenManager>,
    credential_id: u64,
    in_flight_lease: Mutex<Option<InFlightLeaseGuard>>,
    session_id: Option<String>,
    model: Option<String>,
    sticky_bound: bool,
    fallback_from_sticky: bool,
    attempts: Vec<KiroCredentialAttempt>,
    reported: AtomicBool,
    started_at: Instant,
}

impl KiroApiCompletion {
    fn new(
        token_manager: Arc<MultiTokenManager>,
        credential_id: u64,
        in_flight_lease: Option<InFlightLeaseGuard>,
        session_id: Option<String>,
        model: Option<String>,
        sticky_bound: bool,
        fallback_from_sticky: bool,
        attempts: Vec<KiroCredentialAttempt>,
        started_at: Instant,
    ) -> Self {
        Self {
            token_manager,
            credential_id,
            in_flight_lease: Mutex::new(in_flight_lease),
            session_id,
            model,
            sticky_bound,
            fallback_from_sticky,
            attempts,
            reported: AtomicBool::new(false),
            started_at,
        }
    }

    pub fn report_success(&self) {
        if self.reported.swap(true, Ordering::AcqRel) {
            return;
        }
        if self.in_flight_lease.lock().take().is_some() {
            self.token_manager
                .report_success_for_session_with_latency_deferred(
                    self.credential_id,
                    self.model.as_deref(),
                    self.session_id.as_deref(),
                    Some(self.started_at.elapsed()),
                );
        }
    }

    pub fn release(&self) {
        if self.reported.swap(true, Ordering::AcqRel) {
            return;
        }
        self.in_flight_lease.lock().take();
    }

    /// 上游空回（只有 usage/metadata、零帧或空响应体）。默认只释放占用、不冷却、不记会话软失败，
    /// 由调用方在本请求内排除该账号；全局开关 `credentialEmptyTurnCooldownEnabled` 打开时
    /// 按流式错误冷却。
    /// 会话保护未配置时的拒答上报：与带内容策略的版本同义，只是不传策略。
    pub fn report_refusal(
        &self,
        request_id: &str,
        raw: serde_json::Value,
        model_access_restricted: bool,
    ) {
        self.report_refusal_with_content_policy(request_id, raw, model_access_restricted, None);
    }

    pub(crate) fn report_refusal_with_content_policy(
        &self,
        request_id: &str,
        raw: serde_json::Value,
        model_access_restricted: bool,
        content_policy: Option<crate::model::request_screening::SessionProtectionConfig>,
    ) {
        if self.reported.swap(true, Ordering::AcqRel) {
            return;
        }
        self.in_flight_lease.lock().take();
        self.token_manager.report_refusal_with_content_policy(
            self.credential_id,
            request_id,
            raw,
            model_access_restricted,
            content_policy,
        );
    }

    pub fn report_empty_turn(&self, reason: impl Into<String>) {
        if self.token_manager.empty_turn_cooldown_enabled() {
            self.report_body_status_failure(reason.into(), true);
            return;
        }
        // 不冷却，但要留下劣化信号：一个账号如果反复空回，它会在调度里被暂时摘除，
        // 流量自然溢出到同档位或其他档位的健康账号。只记账，不阻塞请求路径。
        if !self.reported.swap(true, Ordering::AcqRel) {
            self.in_flight_lease.lock().take();
            let weight = self
                .token_manager
                .runtime_config_snapshot()
                .credential_degrade_empty_turn_weight;
            self.token_manager.record_degrade_failure(
                self.credential_id,
                self.model.as_deref(),
                weight,
            );
        }
    }

    /// Upstream returned successful headers, but the complete EventStream body
    /// contained a retryable Kiro status event before any downstream response
    /// was committed.
    ///
    /// 这是上游故障，不是账号故障：默认不冷却账号（调用方在本请求内排除它），只记会话软失败；
    /// `credentialUpstreamFailureCooldownEnabled` 打开时同时冷却。
    pub fn report_upstream_body_status_failure(&self, reason: impl Into<String>) {
        let cool_down = self.token_manager.upstream_failure_cooldown_enabled()
            || self.token_manager.note_upstream_fault(self.credential_id);
        self.report_body_status_failure(reason.into(), cool_down);
    }

    fn report_body_status_failure(&self, reason: String, cool_down: bool) {
        if self.reported.swap(true, Ordering::AcqRel) {
            return;
        }
        self.in_flight_lease.lock().take();
        if cool_down {
            if let Err(err) = self.token_manager.report_transient_failure_kind(
                self.credential_id,
                self.model.as_deref(),
                TransientFailureKind::Stream,
                None,
                format!("non_stream_status_error {}", reason),
            ) {
                tracing::warn!(
                    credential_id = self.credential_id,
                    "记录上游非流式状态事件失败冷却失败: {}",
                    err
                );
            }
        } else {
            tracing::info!(
                credential_id = self.credential_id,
                reason = %reason,
                "上游故障与账号无关，不冷却账号"
            );
        }
        if let Some(session_id) = self.session_id.as_deref() {
            self.token_manager
                .record_session_soft_failure_deferred(session_id, self.credential_id);
        }
    }

    /// Marks the slot as still in use while the body is being read, like a stream chunk does:
    /// a lease without activity for `credentialInFlightLeaseMaxSecs` is reclaimed.
    pub fn touch(&self) {
        if let Some(lease) = self.in_flight_lease.lock().as_ref() {
            lease.touch();
        }
    }

    pub fn credential_id(&self) -> u64 {
        self.credential_id
    }

    pub fn sticky_bound(&self) -> bool {
        self.sticky_bound
    }

    pub fn fallback_from_sticky(&self) -> bool {
        self.fallback_from_sticky
    }

    pub fn attempts(&self) -> &[KiroCredentialAttempt] {
        &self.attempts
    }
}

impl Drop for KiroApiCompletion {
    fn drop(&mut self) {
        if self.reported.load(Ordering::Acquire) {
            return;
        }
        self.release();
    }
}

impl KiroApiResponse {
    pub fn credential_id(&self) -> u64 {
        self.completion.credential_id()
    }

    pub fn sticky_bound(&self) -> bool {
        self.completion.sticky_bound()
    }

    pub fn fallback_from_sticky(&self) -> bool {
        self.completion.fallback_from_sticky()
    }

    pub fn attempts(&self) -> &[KiroCredentialAttempt] {
        self.completion.attempts()
    }

    pub fn into_parts(self) -> (reqwest::Response, KiroApiCompletion) {
        (self.response, self.completion)
    }
}

/// 流式调用完成上报器。
///
/// Provider 只能确认上游返回了成功响应头；流式 body 是否完整消费需要
/// SSE 处理链路在 EOF、读错误或 idle timeout 时回报。
pub struct KiroStreamCompletion {
    token_manager: Arc<MultiTokenManager>,
    credential_id: u64,
    in_flight_lease: Mutex<Option<InFlightLeaseGuard>>,
    session_id: Option<String>,
    model: Option<String>,
    sticky_bound: bool,
    fallback_from_sticky: bool,
    attempts: Vec<KiroCredentialAttempt>,
    reported: AtomicBool,
    started_at: Instant,
}

impl KiroStreamCompletion {
    fn new(
        token_manager: Arc<MultiTokenManager>,
        credential_id: u64,
        in_flight_lease: Option<InFlightLeaseGuard>,
        session_id: Option<String>,
        model: Option<String>,
        sticky_bound: bool,
        fallback_from_sticky: bool,
        attempts: Vec<KiroCredentialAttempt>,
        started_at: Instant,
    ) -> Self {
        Self {
            token_manager,
            credential_id,
            in_flight_lease: Mutex::new(in_flight_lease),
            session_id,
            model,
            sticky_bound,
            fallback_from_sticky,
            attempts,
            reported: AtomicBool::new(false),
            started_at,
        }
    }

    /// 上游流正常 EOF 后调用，计入成功并清理 sticky 软失败计数。
    pub fn report_success(&self) {
        if self.reported.swap(true, Ordering::AcqRel) {
            return;
        }
        self.in_flight_lease.lock().take();
        self.token_manager
            .report_success_for_session_with_latency_deferred(
                self.credential_id,
                self.model.as_deref(),
                self.session_id.as_deref(),
                Some(self.started_at.elapsed()),
            );
    }

    /// 上游流中断、idle timeout 或上游错误事件时调用。
    ///
    /// 这里不调用 `report_failure`，避免瞬态流读取问题直接禁用账号。
    /// 本轮输出内容有问题（例如工具参数截断、格式错误），与账号无关：只释放占用，不冷却账号、
    /// 不记会话软失败。
    pub fn report_content_failure(&self) {
        if self.reported.swap(true, Ordering::AcqRel) {
            return;
        }
        self.in_flight_lease.lock().take();
    }

    pub fn report_soft_failure(&self) {
        if self.reported.swap(true, Ordering::AcqRel) {
            return;
        }
        self.in_flight_lease.lock().take();
        if let Some(session_id) = self.session_id.as_deref() {
            self.token_manager
                .record_session_soft_failure_deferred(session_id, self.credential_id);
        }
    }

    /// 上游空回（只有 usage/metadata、零帧或空响应体）。默认只释放占用、不冷却、不记会话软失败，
    /// 由调用方在本请求内排除该账号；全局开关 `credentialEmptyTurnCooldownEnabled` 打开时
    /// 按流式错误冷却。
    pub(crate) fn report_refusal_with_content_policy(
        &self,
        request_id: &str,
        raw: serde_json::Value,
        model_access_restricted: bool,
        content_policy: Option<crate::model::request_screening::SessionProtectionConfig>,
    ) {
        if self.reported.swap(true, Ordering::AcqRel) {
            return;
        }
        self.in_flight_lease.lock().take();
        self.token_manager.report_refusal_with_content_policy(
            self.credential_id,
            request_id,
            raw,
            model_access_restricted,
            content_policy,
        );
    }

    pub fn report_empty_turn(&self, reason: impl Into<String>) {
        if self.token_manager.empty_turn_cooldown_enabled() {
            self.report_stream_failure(reason.into(), true);
            return;
        }
        if self.reported.swap(true, Ordering::AcqRel) {
            return;
        }
        self.in_flight_lease.lock().take();
        // 不冷却，但留下劣化信号：反复空回的账号会在调度里被暂时摘除。
        let weight = self
            .token_manager
            .runtime_config_snapshot()
            .credential_degrade_empty_turn_weight;
        self.token_manager.record_degrade_failure(
            self.credential_id,
            self.model.as_deref(),
            weight,
        );
    }

    /// 上游流读取错误、idle timeout 或上游错误事件时调用。
    ///
    /// 这是上游故障，不是账号故障：默认不冷却账号（调用方在本请求内排除它），只记会话软失败；
    /// `credentialUpstreamFailureCooldownEnabled` 打开时同时冷却。
    pub fn report_upstream_stream_failure(&self, reason: impl Into<String>) {
        let cool_down = self.token_manager.upstream_failure_cooldown_enabled()
            || self.token_manager.note_upstream_fault(self.credential_id);
        self.report_stream_failure_inner(reason.into(), cool_down, true);
    }

    fn report_stream_failure(&self, reason: String, cool_down: bool) {
        self.report_stream_failure_inner(reason, cool_down, false);
    }

    fn report_stream_failure_inner(&self, reason: String, cool_down: bool, degrade: bool) {
        if self.reported.swap(true, Ordering::AcqRel) {
            return;
        }
        self.in_flight_lease.lock().take();
        if degrade && !cool_down {
            // 不冷却时仍记劣化分（权重低于空轮次：流截断更偏上游）。放在去重之后，
            // 同一个请求重复上报不会被放大成多次失败。
            let weight = self
                .token_manager
                .runtime_config_snapshot()
                .credential_degrade_stream_weight;
            self.token_manager.record_degrade_failure(
                self.credential_id,
                self.model.as_deref(),
                weight,
            );
        }
        if cool_down {
            if let Err(err) = self.token_manager.report_transient_failure_kind(
                self.credential_id,
                self.model.as_deref(),
                TransientFailureKind::Stream,
                None,
                format!("stream_error {}", reason),
            ) {
                tracing::warn!(
                    credential_id = self.credential_id,
                    "记录上游流式失败冷却失败: {}",
                    err
                );
            }
        } else {
            tracing::info!(
                credential_id = self.credential_id,
                reason = %reason,
                "上游故障与账号无关，不冷却账号"
            );
        }
        if let Some(session_id) = self.session_id.as_deref() {
            self.token_manager
                .record_session_soft_failure_deferred(session_id, self.credential_id);
        }
    }

    pub fn touch(&self) {
        if let Some(lease) = self.in_flight_lease.lock().as_ref() {
            lease.touch();
        }
    }

    pub fn credential_id(&self) -> u64 {
        self.credential_id
    }

    pub fn sticky_bound(&self) -> bool {
        self.sticky_bound
    }

    pub fn fallback_from_sticky(&self) -> bool {
        self.fallback_from_sticky
    }

    pub fn attempts(&self) -> &[KiroCredentialAttempt] {
        &self.attempts
    }
}

impl Drop for KiroStreamCompletion {
    fn drop(&mut self) {
        if self.reported.load(Ordering::Acquire) {
            return;
        }
        self.report_soft_failure();
    }
}

pub struct KiroStreamResponse {
    response: reqwest::Response,
    completion: KiroStreamCompletion,
}

impl KiroStreamResponse {
    pub fn into_parts(self) -> (reqwest::Response, KiroStreamCompletion) {
        (self.response, self.completion)
    }
}

/// Swaps `conversationState.conversationId` and, when present, `agentContinuationId` for
/// fresh UUIDs. The ids are replaced in place so the rest of the serialized body (field
/// order, formatting) stays byte-identical. Returns `None` when the ids cannot be located.
/// 上游已经开始处理过这一轮之后的重发：换掉 `conversationId` 和 `agentContinuationId`。
/// 线上 2026-09-30 统计，5xx 之后用原标识重发 137 次全部返回 400 Improperly formed request。
pub(crate) fn refresh_kiro_request_identity(body: &str) -> Option<String> {
    // 只读出两个标识，不把整个请求体解析成 DOM；重试时请求体常有几 MB。
    let head = crate::kiro::request_head::KiroRequestHead::parse(body)?;
    head.conversation_id.as_ref()?;
    let mut replacements: Vec<(usize, usize, String)> = Vec::with_capacity(2);
    for (key, old) in [
        ("conversationId", &head.conversation_id),
        ("agentContinuationId", &head.agent_continuation_id),
    ] {
        let Some(old) = old.as_deref() else {
            continue;
        };
        let old_pair = format!("\"{key}\":{}", serde_json::to_string(old).ok()?);
        let mut matches = body.match_indices(old_pair.as_str());
        let (start, _) = matches.next()?;
        if matches.next().is_some() {
            return None;
        }
        let new_pair = format!("\"{key}\":\"{}\"", uuid::Uuid::new_v4());
        replacements.push((start, start + old_pair.len(), new_pair));
    }
    replacements.sort_unstable_by_key(|(start, _, _)| *start);
    let mut refreshed = String::with_capacity(body.len() + 64);
    let mut copied = 0;
    for (start, end, new_pair) in &replacements {
        refreshed.push_str(&body[copied..*start]);
        refreshed.push_str(new_pair);
        copied = *end;
    }
    refreshed.push_str(&body[copied..]);
    Some(refreshed)
}

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, HashSet};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex as StdMutex};
    use std::time::Instant;

    use axum::body::Bytes;
    use axum::extract::{Query, State};
    use axum::http::{HeaderMap as AxumHeaderMap, StatusCode};
    use axum::response::IntoResponse;
    use axum::routing::{get, post};
    use axum::{Json, Router};
    use chrono::{Duration, Utc};
    use futures::StreamExt;
    use once_cell::sync::OnceCell;
    use reqwest::Client;
    use sha2::{Digest, Sha256};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tracing::instrument::WithSubscriber;

    use super::{
        AuxiliaryConcurrencySaturated, CredentialAuthFailureDecision, CredentialRiskControlReason,
        FeatureConfigState, KIRO_CLIENT_CACHE_MAX_ENTRIES, KiroAvailableModel, KiroProvider,
        KiroStreamCompletion, MODEL_DISCOVERY_MAX_CREDENTIAL_ATTEMPTS,
        MODEL_DISCOVERY_MAX_HTTP_SENDS, McpCallCompletion, McpCallFailureKind,
        PROVIDER_DIAGNOSTIC_BODY_MAX_BYTES, ProfileArnDiscoveryPolicy, ProviderClientCacheEntry,
        client_version_from_headers, is_claude_model_request,
        preserve_explicit_default_claude_model, upstream_capture_route,
    };
    use crate::anthropic::inference_attempt_budget::{
        AuxiliaryAttemptBudget, AuxiliaryAttemptKind, InferenceAttemptBudget, InferenceAttemptKind,
        InferenceAttemptRejection,
    };
    use crate::http_client::ProxyConfig;
    use crate::kiro::call_trace::{
        AccountRejectReason, KiroCallFailureKind, SelectionFailureStage,
    };
    use crate::kiro::endpoint::{CliEndpoint, IdeEndpoint, KiroEndpoint};
    use crate::kiro::model::credentials::KiroCredentials;
    use crate::kiro::retry_pipeline::{KIRO_ROTATION_REGIONS, auxiliary_region_candidates};
    use crate::kiro::token_manager::{
        AcquireMode, AuxiliaryConcurrencyKind, DispatchAdmission, MultiTokenManager,
    };
    use crate::model::config::Config;

    /// 本地 mock 上游必须直连：Windows 系统代理（如抓包工具）会按目标地址
    /// 重写 `host` 头，让 mock 无法还原「哪个账号走了哪个端点/Region」。
    fn direct_proxy() -> Option<ProxyConfig> {
        Some(ProxyConfig::new(ProxyConfig::DIRECT))
    }

    #[tokio::test]
    async fn adaptive_handoff_requires_transient_failures_and_remaining_uncommitted_send() {
        use crate::kiro::call_trace::KiroCredentialAttempt;
        let budget = InferenceAttemptBudget::new(4);
        budget.set_local_retry_handoff_after_failures(2);
        let attempt = |id, kind: &str| {
            KiroCredentialAttempt::new(
                id,
                id as u64,
                None,
                None,
                "retry",
                Some(kind),
                None::<String>,
                1,
            )
        };
        let attempts = vec![attempt(0, "rate_limit"), attempt(1, "server_error")];
        assert!(
            KiroProvider::retry_handoff_error(Some(&budget), &attempts[..1])
                .await
                .is_none()
        );
        assert!(
            KiroProvider::retry_handoff_error(Some(&budget), &attempts)
                .await
                .is_some()
        );
        let invalid = vec![attempt(0, "rate_limit"), attempt(1, "invalid_request")];
        assert!(
            KiroProvider::retry_handoff_error(Some(&budget), &invalid)
                .await
                .is_none()
        );
        budget.set_local_retry_handoff_after_failures(0);
        assert!(
            KiroProvider::retry_handoff_error(Some(&budget), &attempts)
                .await
                .is_none()
        );
        budget.set_local_retry_handoff_after_failures(2);
        budget.mark_downstream_committed();
        assert!(
            KiroProvider::retry_handoff_error(Some(&budget), &attempts)
                .await
                .is_none()
        );
    }

    #[tokio::test]
    async fn adaptive_handoff_only_checks_capacity_after_failure_and_keeps_full_pool_local() {
        use crate::kiro::call_trace::KiroCredentialAttempt;
        let checks = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let budget = InferenceAttemptBudget::new(10);
        let calls = checks.clone();
        budget.configure_local_retry_handoff(
            2,
            Arc::new(move || {
                calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                Box::pin(async { false })
            }),
        );
        let attempts = vec![
            KiroCredentialAttempt::new(
                0,
                1,
                None,
                None,
                "retry",
                Some("rate_limit"),
                None::<String>,
                1
            );
            2
        ];
        assert!(
            KiroProvider::retry_handoff_error(Some(&budget), &[])
                .await
                .is_none()
        );
        assert!(
            KiroProvider::retry_handoff_error(Some(&budget), &attempts[..1])
                .await
                .is_none()
        );
        assert_eq!(checks.load(std::sync::atomic::Ordering::Relaxed), 0);
        assert!(
            KiroProvider::retry_handoff_error(Some(&budget), &attempts)
                .await
                .is_none()
        );
        assert_eq!(checks.load(std::sync::atomic::Ordering::Relaxed), 1);
    }

    #[test]
    fn upstream_capture_route_keeps_selected_route_and_effective_version() {
        let mut config = Config::default();
        config.kiro_version = "1.2.3-test".to_string();
        let expected_version = config.effective_kiro_version();
        let route = upstream_capture_route(
            "codewhisperer",
            "eu-central-1",
            &config.effective_kiro_version(),
        );
        assert_eq!(route["endpoint"], "codewhisperer");
        assert_eq!(route["region"], "eu-central-1");
        assert_eq!(route["clientVersion"], expected_version);
    }

    #[test]
    fn captured_client_version_prefers_final_kiro_user_agent() {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            "x-amz-user-agent",
            "aws-sdk-js/1.0.34 KiroIDE-1.4.121-machine".parse().unwrap(),
        );
        assert_eq!(
            client_version_from_headers(&headers).as_deref(),
            Some("1.4.121")
        );

        headers.clear();
        headers.insert(
            "user-agent",
            "aws-sdk-rust/1.3.15 md/appVersion-1.4.122 app/AmazonQ-For-CLI"
                .parse()
                .unwrap(),
        );
        assert_eq!(
            client_version_from_headers(&headers).as_deref(),
            Some("1.4.122")
        );
    }

    // ==================== 狂暴/端点轮换的 mock 上游调度测试 ====================
    //
    // 观察通道：即便 `kiro_upstream_base_url` 把请求重定向到本地 mock，
    // `host` 头依然是 `q.{region}.amazonaws.com`（`ide.rs:112`），
    // `Authorization` 依然是 `Bearer fake-token-{id}`。两者合起来让 mock
    // 能完整还原「第 N 次尝试用了哪个账号的哪个端点」这一调度序列。

    /// 一次上游尝试的落点。
    #[derive(Clone, Debug, PartialEq, Eq)]
    struct RotationAttempt {
        account: u64,
        region: String,
        endpoint: String,
    }

    /// mock 上游对某次尝试的应答。
    #[derive(Clone, Copy, Debug)]
    enum RotationReply {
        TooManyRequests,
        TooManyRequestsWithRetryAfter,
        RiskControl,
        ServerError,
        HeaderTimeout,
        GatewayError,
        ModelTemporarilyUnavailable,
        ModelTemporarilyUnavailable503,
        InsufficientModelCapacity,
        BadRequest,
        /// cli 端点 api_key 账号额度用尽的真实形态：400 而不是 402。
        QuotaExhausted400,
        ResponsesQuota402,
        Forbidden,
        Success,
    }

    type RotationRule = Arc<dyn Fn(&RotationAttempt) -> RotationReply + Send + Sync>;

    #[derive(Clone)]
    struct RotationState {
        attempts: Arc<StdMutex<Vec<RotationAttempt>>>,
        bodies: Arc<StdMutex<Vec<String>>>,
        rule: RotationRule,
    }

    impl RotationState {
        fn new(rule: RotationRule) -> Self {
            Self {
                attempts: Arc::new(StdMutex::new(Vec::new())),
                bodies: Arc::new(StdMutex::new(Vec::new())),
                rule,
            }
        }

        /// `conversationState` 标识序列，按尝试顺序排列。
        fn conversation_identities(&self) -> Vec<(String, Option<String>)> {
            self.bodies
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .iter()
                .map(|body| {
                    let value: serde_json::Value =
                        serde_json::from_str(body).expect("upstream body is JSON");
                    let state = &value["conversationState"];
                    (
                        state["conversationId"]
                            .as_str()
                            .unwrap_or_default()
                            .to_string(),
                        state["agentContinuationId"].as_str().map(str::to_string),
                    )
                })
                .collect()
        }

        fn attempts(&self) -> Vec<RotationAttempt> {
            self.attempts
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone()
        }

        /// 调度序列去掉账号身份，只保留端点，便于断言「换端点」的时机。
        fn regions(&self) -> Vec<String> {
            self.attempts()
                .into_iter()
                .map(|attempt| attempt.region)
                .collect()
        }
    }

    struct RotationServer {
        base_url: String,
        state: RotationState,
        task: tokio::task::JoinHandle<()>,
    }

    impl RotationServer {
        async fn start(rule: RotationRule) -> Self {
            let state = RotationState::new(rule);
            let app = Router::new()
                .route("/generateAssistantResponse", post(rotation_response))
                .with_state(state.clone());
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind rotation upstream");
            let address = listener.local_addr().expect("rotation upstream address");
            let task = tokio::spawn(async move {
                axum::serve(listener, app)
                    .await
                    .expect("serve rotation upstream");
            });
            Self {
                base_url: format!("http://{address}"),
                state,
                task,
            }
        }
    }

    impl Drop for RotationServer {
        fn drop(&mut self) {
            // 测试结束立刻回收监听任务，避免并发用例堆出大量常驻端口。
            self.task.abort();
        }
    }

    async fn rotation_response(
        State(state): State<RotationState>,
        headers: AxumHeaderMap,
        body: Bytes,
    ) -> axum::response::Response {
        state
            .bodies
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(String::from_utf8_lossy(&body).into_owned());
        let account = headers
            .get(axum::http::header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.strip_prefix("Bearer fake-token-"))
            .and_then(|id| id.parse::<u64>().ok())
            .expect("rotation upstream expects fake-token-{id} bearer");
        // host 形如 q.us-east-1.amazonaws.com / runtime.us-east-1.kiro.dev。
        let host = headers
            .get(axum::http::header::HOST)
            .and_then(|value| value.to_str().ok())
            .expect("rotation upstream expects a Kiro host")
            .to_string();
        let (endpoint, region) = if let Some(rest) = host.strip_prefix("q.") {
            (
                "ide".to_string(),
                rest.trim_end_matches(".amazonaws.com").to_string(),
            )
        } else if let Some(rest) = host.strip_prefix("runtime.") {
            (
                "runtime".to_string(),
                rest.trim_end_matches(".kiro.dev").to_string(),
            )
        } else if let Some(rest) = host.strip_prefix("codewhisperer.") {
            (
                "codewhisperer".to_string(),
                rest.trim_end_matches(".amazonaws.com").to_string(),
            )
        } else {
            (host.clone(), host)
        };

        let attempt = RotationAttempt {
            account,
            region,
            endpoint,
        };
        let reply = (state.rule)(&attempt);
        state
            .attempts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(attempt);

        match reply {
            RotationReply::TooManyRequests => (
                StatusCode::TOO_MANY_REQUESTS,
                Json(serde_json::json!({"message": "rate limited"})),
            )
                .into_response(),
            RotationReply::TooManyRequestsWithRetryAfter => axum::response::Response::builder()
                .status(StatusCode::TOO_MANY_REQUESTS)
                .header(axum::http::header::RETRY_AFTER, "7")
                .header(axum::http::header::CONTENT_TYPE, "application/json")
                .body(axum::body::Body::from(r#"{"message":"slow down"}"#))
                .expect("retry-after response"),
            // 风控判定要求同时出现 suspicious activity 与 temporary limits
            // （`detect_risk_control_error`），缺一就会被当成普通 429。
            RotationReply::RiskControl => (
                StatusCode::TOO_MANY_REQUESTS,
                Json(serde_json::json!({
                    "message": "Due to suspicious activity, we are imposing temporary limits on your account."
                })),
            )
                .into_response(),
            RotationReply::ServerError => (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"message": "boom"})),
            )
                .into_response(),
            RotationReply::HeaderTimeout => {
                tokio::time::sleep(std::time::Duration::from_millis(1_500)).await;
                StatusCode::BAD_GATEWAY.into_response()
            }
            RotationReply::GatewayError => (
                StatusCode::BAD_GATEWAY,
                Json(serde_json::json!({"message": "gateway failure"})),
            )
                .into_response(),
            // 现网 Kiro 上游原文：模型容量不足。
            RotationReply::ModelTemporarilyUnavailable => (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({
                    "message": "Encountered unexpectedly high load when processing the request, please try again.",
                    "reason": "MODEL_TEMPORARILY_UNAVAILABLE"
                })),
            )
                .into_response(),
            RotationReply::ModelTemporarilyUnavailable503 => (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(serde_json::json!({
                    "message": "Encountered unexpectedly high load when processing the request, please try again.",
                    "reason": "MODEL_TEMPORARILY_UNAVAILABLE"
                })),
            )
                .into_response(),
            RotationReply::InsufficientModelCapacity => (
                StatusCode::TOO_MANY_REQUESTS,
                Json(serde_json::json!({
                    "message": "I am experiencing high traffic, please try again shortly.",
                    "reason": "INSUFFICIENT_MODEL_CAPACITY"
                })),
            )
                .into_response(),
            RotationReply::BadRequest => (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"message": "malformed"})),
            )
                .into_response(),
            RotationReply::ResponsesQuota402 => (
                StatusCode::PAYMENT_REQUIRED,
                Json(serde_json::json!({"error":{
                    "message":"You have reached the limit.",
                    "type":"insufficient_quota","code":"kiro:monthly_request_count","param":null
                }})),
            ).into_response(),
            RotationReply::QuotaExhausted400 => (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({
                    "__type": "com.amazon.kiro.runtimeservice#ServiceQuotaExceededException",
                    "message": "You have reached the limit.",
                    "reason": "MONTHLY_REQUEST_COUNT"
                })),
            )
                .into_response(),
            RotationReply::Forbidden => (
                StatusCode::FORBIDDEN,
                Json(serde_json::json!({"message": "forbidden"})),
            )
                .into_response(),
            // 空 eventstream 体即视为成功，沿用既有 fake 上游的做法。
            RotationReply::Success => (
                StatusCode::OK,
                [(
                    axum::http::header::CONTENT_TYPE,
                    "application/vnd.amazon.eventstream",
                )],
                Vec::<u8>::new(),
            )
                .into_response(),
        }
    }

    #[derive(Clone, Copy)]
    struct RotationConfig {
        pool_size: usize,
        berserk: bool,
        region_rotation: bool,
        rounds: u32,
    }

    impl RotationConfig {
        fn new(pool_size: usize) -> Self {
            Self {
                pool_size,
                berserk: false,
                region_rotation: false,
                rounds: 1,
            }
        }

        fn berserk(mut self, rounds: u32) -> Self {
            self.berserk = true;
            self.rounds = rounds;
            self
        }

        fn with_region_rotation(mut self) -> Self {
            self.region_rotation = true;
            self
        }
    }

    /// 在阻塞线程池里构建 provider。`KiroProvider::with_proxy` 会同步构建 reqwest Client，
    /// 仅加载系统根证书就要 150-250 ms CPU，机器繁忙时更久。并发用例若在异步任务里直接构建，
    /// 会占住同一运行时上跑 fake 上游和在途请求超时计时器的线程：上游早已应答，计时器却先到期。
    async fn ide_provider_off_runtime(manager: Arc<MultiTokenManager>) -> KiroProvider {
        tokio::task::spawn_blocking(move || {
            let mut endpoints: HashMap<String, Arc<dyn KiroEndpoint>> = HashMap::new();
            endpoints.insert("ide".to_string(), Arc::new(IdeEndpoint));
            KiroProvider::with_proxy(manager, direct_proxy(), endpoints, "ide".to_string())
        })
        .await
        .expect("build test provider on the blocking pool")
    }

    async fn call_rotation_provider(
        server: &RotationServer,
        settings: RotationConfig,
        conversation: &str,
    ) -> Result<(), anyhow::Error> {
        let mut config = Config::default();
        config.kiro_upstream_base_url = Some(server.base_url.clone());
        config.kiro_upstream_response_timeout_secs = 5;
        // 重试次数给足，让「何时停止」完全由轮换游标决定而非被预算截断。
        config.credential_retry_max_attempts = 10_000;
        config.kiro_upstream_region_rotation_enabled = settings.region_rotation;
        config.kiro_region_profile_arn_mismatch_allowed = settings.region_rotation;
        config.local_berserk_mode_enabled = settings.berserk;
        config.local_berserk_max_rounds = settings.rounds;
        // 轮次间隔置 0，避免测试为等待退避而空转。
        config.local_berserk_round_delay_ms = 0;

        let manager = Arc::new(
            MultiTokenManager::new(
                config,
                fake_bad_request_credentials(settings.pool_size),
                None,
                None,
                false,
            )
            .expect("rotation token manager"),
        );
        let provider = ide_provider_off_runtime(manager).await;
        let request_body = serde_json::json!({
            "conversationState": {
                "conversationId": conversation,
                "agentContinuationId": format!("{conversation}-continuation"),
                "currentMessage": {
                    "userInputMessage": {
                        "content": "test",
                        "modelId": "claude-sonnet-4"
                    }
                }
            }
        })
        .to_string();

        // 预算给到远大于 账号×端点×轮数 的上限，确认停止来自轮换逻辑本身。
        let budget = Arc::new(InferenceAttemptBudget::new(100_000));
        tokio::time::timeout(
            std::time::Duration::from_secs(30),
            provider.call_api_with_context_with_request_id_and_attempt_budget(
                &request_body,
                Some("req-rotation"),
                AcquireMode::WaitForCapacity,
                1,
                Some("claude-sonnet-4"),
                budget,
                false,
            ),
        )
        .await
        .expect("rotation provider call timed out")
        .map(|_| ())
    }

    fn rule_always(reply: RotationReply) -> RotationRule {
        Arc::new(move |_| reply)
    }

    async fn dispatch_deadline_fixture(
        pool_size: usize,
        rule: RotationRule,
    ) -> (RotationServer, Arc<MultiTokenManager>, KiroProvider) {
        let server = RotationServer::start(rule).await;
        let mut config = Config::default();
        config.kiro_upstream_base_url = Some(server.base_url.clone());
        config.kiro_upstream_response_timeout_secs = 1;
        config.credential_retry_max_attempts = 4;
        config.credential_warmup_requests = 0;
        config.credential_max_concurrent_requests = 1;
        config.credential_dispatch_max_wait_secs = 10;
        let manager = Arc::new(
            MultiTokenManager::new(
                config,
                fake_bad_request_credentials(pool_size),
                None,
                None,
                false,
            )
            .expect("dispatch deadline test manager"),
        );
        let provider = ide_provider_off_runtime(manager.clone()).await;
        (server, manager, provider)
    }

    async fn dispatch_deadline_test_call(
        provider: &KiroProvider,
        budget: Arc<InferenceAttemptBudget>,
        stream: bool,
    ) -> anyhow::Result<()> {
        let body = serde_json::json!({"conversationState": {
            "conversationId": "dispatch-deadline-test",
            "currentMessage": {"userInputMessage": {
                "content": "test", "modelId": "claude-sonnet-4"
            }}
        }})
        .to_string();
        if stream {
            provider
                .call_api_stream_with_request_id_and_attempt_budget(
                    &body,
                    Some("req-dispatch-deadline-test"),
                    AcquireMode::WaitForCapacity,
                    1,
                    Some("claude-sonnet-4"),
                    budget,
                    false,
                )
                .await
                .map(|_| ())
        } else {
            provider
                .call_api_with_context_with_request_id_and_attempt_budget(
                    &body,
                    Some("req-dispatch-deadline-test"),
                    AcquireMode::WaitForCapacity,
                    1,
                    Some("claude-sonnet-4"),
                    budget,
                    false,
                )
                .await
                .map(|_| ())
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn dispatch_deadline_timeout_uses_different_ready_accounts_until_handoff_threshold() {
        for stream in [false, true] {
            let (server, manager, provider) =
                dispatch_deadline_fixture(3, rule_always(RotationReply::HeaderTimeout)).await;
            let budget = Arc::new(InferenceAttemptBudget::new(4));
            budget.set_dispatch_deadline_after(std::time::Duration::from_millis(20));
            budget.set_local_retry_handoff_after_failures(2);
            let error = tokio::time::timeout(
                std::time::Duration::from_secs(5),
                dispatch_deadline_test_call(&provider, budget.clone(), stream),
            )
            .await
            .expect("two local header timeouts must finish")
            .expect_err("handoff follows exactly two local failures");
            assert!(error.to_string().contains("local transient retry handoff"));
            let attempts = KiroProvider::attempts_from_error(&error);
            assert_eq!(attempts.len(), 2, "stream={stream}: {attempts:?}");
            assert!(
                attempts
                    .iter()
                    .all(|a| a.error_type.as_deref() == Some("upstream_timeout"))
            );
            let accounts = server.state.attempts();
            assert_eq!(accounts.len(), 2);
            assert_ne!(accounts[0].account, accounts[1].account);
            assert_eq!(budget.snapshot().consumed, 2);
            assert_eq!(
                manager
                    .dispatch_is_progressing(std::time::Duration::from_secs(3600))
                    .queued_requests,
                0
            );
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn dispatch_deadline_expiry_keeps_ready_local_retry_when_handoff_is_unavailable() {
        for stream in [false, true] {
            let rule = Arc::new(|attempt: &RotationAttempt| {
                if attempt.account <= 2 {
                    RotationReply::HeaderTimeout
                } else {
                    RotationReply::Success
                }
            });
            let (server, _, provider) = dispatch_deadline_fixture(3, rule).await;
            let budget = Arc::new(InferenceAttemptBudget::new(4));
            budget.set_dispatch_deadline_after(std::time::Duration::from_millis(20));
            budget.configure_local_retry_handoff(2, Arc::new(|| Box::pin(async { false })));
            tokio::time::timeout(
                std::time::Duration::from_secs(5),
                dispatch_deadline_test_call(&provider, budget.clone(), stream),
            )
            .await
            .expect("ready local retry must not queue")
            .expect("third local account returns successful response headers");
            let accounts: HashSet<_> = server
                .state
                .attempts()
                .iter()
                .map(|attempt| attempt.account)
                .collect();
            assert_eq!(accounts, HashSet::from([1, 2, 3]));
            assert_eq!(budget.snapshot().consumed, 3);
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn dispatch_deadline_expiry_does_not_queue_behind_a_busy_alternate() {
        for stream in [false, true] {
            let (server, manager, provider) =
                dispatch_deadline_fixture(2, rule_always(RotationReply::HeaderTimeout)).await;
            let mut busy = manager
                .acquire_context_for_dispatch(
                    None,
                    None,
                    &HashSet::from([1]),
                    AcquireMode::WaitForCapacity,
                    DispatchAdmission::New,
                    1,
                    None,
                )
                .await
                .expect("hold the alternate account");
            assert_eq!(busy.id, 2);
            let budget = Arc::new(InferenceAttemptBudget::new(4));
            budget.set_dispatch_deadline_after(std::time::Duration::from_millis(20));
            tokio::time::timeout(
                std::time::Duration::from_secs(3),
                dispatch_deadline_test_call(&provider, budget.clone(), stream),
            )
            .await
            .expect("expired dispatch must fail instead of queueing for ten more seconds")
            .expect_err("the alternate is not immediately available");
            assert_eq!(server.state.attempts().len(), 1);
            assert_eq!(budget.snapshot().consumed, 1);
            assert_eq!(
                manager
                    .dispatch_is_progressing(std::time::Duration::from_secs(3600))
                    .queued_requests,
                0
            );
            busy.release_in_flight();
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn dispatch_deadline_change_keeps_single_send_and_first_output_limits() {
        for stream in [false, true] {
            let (server, _, provider) =
                dispatch_deadline_fixture(2, rule_always(RotationReply::HeaderTimeout)).await;
            let budget = Arc::new(InferenceAttemptBudget::new(1));
            budget.set_dispatch_deadline_after(std::time::Duration::from_millis(20));
            budget.set_local_retry_handoff_after_failures(2);
            dispatch_deadline_test_call(&provider, budget.clone(), stream)
                .await
                .expect_err("max attempts one must stop after the first timeout");
            assert_eq!(server.state.attempts().len(), 1);
            assert_eq!(budget.snapshot().consumed, 1);

            let (server, manager, provider) =
                dispatch_deadline_fixture(2, rule_always(RotationReply::HeaderTimeout)).await;
            manager
                .update_runtime_config(|config| config.kiro_upstream_response_timeout_secs = 3)
                .expect("header timeout longer than the first-output deadline");
            let budget = Arc::new(InferenceAttemptBudget::new(4));
            budget.set_dispatch_deadline_after(std::time::Duration::from_millis(20));
            budget.set_first_output_deadline_after(1);
            let error = crate::anthropic::upstream_timeout::within_first_output_deadline(
                budget.as_ref(),
                dispatch_deadline_test_call(&provider, budget.clone(), stream),
            )
            .await
            .expect_err("the independent first-output deadline still stops upstream work");
            assert_eq!(
                error.downcast_ref::<crate::anthropic::upstream_timeout::UpstreamTimeoutKind>(),
                Some(&crate::anthropic::upstream_timeout::UpstreamTimeoutKind::FirstOutput)
            );
            assert_eq!(server.state.attempts().len(), 1);
            assert_eq!(budget.snapshot().consumed, 1);
        }
    }

    /// 现网参数：`credentialRetryMaxAttempts = 0`（默认 3 次）+ 请求级推理预算。
    async fn call_prod_like_rotation_provider(
        server: &RotationServer,
        pool_size: usize,
        budget: Arc<InferenceAttemptBudget>,
    ) -> Result<(), anyhow::Error> {
        call_prod_like_rotation_provider_with_manager(server, pool_size, budget)
            .await
            .0
    }

    async fn call_prod_like_rotation_provider_with_manager(
        server: &RotationServer,
        pool_size: usize,
        budget: Arc<InferenceAttemptBudget>,
    ) -> (Result<(), anyhow::Error>, Arc<MultiTokenManager>) {
        let mut config = Config::default();
        config.kiro_upstream_base_url = Some(server.base_url.clone());
        config.kiro_upstream_response_timeout_secs = 5;
        config.credential_retry_max_attempts = 0;
        let manager = Arc::new(
            MultiTokenManager::new(
                config,
                fake_bad_request_credentials(pool_size),
                None,
                None,
                false,
            )
            .expect("prod-like rotation token manager"),
        );
        let mut endpoints: HashMap<String, Arc<dyn KiroEndpoint>> = HashMap::new();
        endpoints.insert("ide".to_string(), Arc::new(IdeEndpoint));
        let provider = KiroProvider::with_proxy(
            manager.clone(),
            direct_proxy(),
            endpoints,
            "ide".to_string(),
        );
        let request_body = serde_json::json!({
            "conversationState": {
                "conversationId": "conv-model-unavailable",
                "currentMessage": {
                    "userInputMessage": {"content": "test", "modelId": "claude-sonnet-4"}
                }
            }
        })
        .to_string();
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(30),
            provider.call_api_with_context_with_request_id_and_attempt_budget(
                &request_body,
                Some("req-model-unavailable"),
                AcquireMode::WaitForCapacity,
                1,
                Some("claude-sonnet-4"),
                budget,
                false,
            ),
        )
        .await
        .expect("prod-like rotation provider call timed out")
        .map(|_| ());
        (result, manager)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn same_credential_endpoint_fallback_consumes_shared_budget_and_recovers() {
        let server = RotationServer::start(Arc::new(|attempt: &RotationAttempt| {
            if attempt.endpoint == "ide" {
                RotationReply::GatewayError
            } else {
                RotationReply::Success
            }
        }))
        .await;
        let mut config = Config::default();
        config.kiro_upstream_base_url = Some(server.base_url.clone());
        config.kiro_upstream_response_timeout_secs = 5;
        config.kiro_endpoint_fallback_enabled = true;
        config.kiro_endpoint_fallback_order = vec!["runtime".to_string()];
        config.credential_retry_max_attempts = 1;
        let credentials = vec![KiroCredentials {
            id: Some(1),
            access_token: Some("fake-token-1".to_string()),
            expires_at: Some((Utc::now() + Duration::hours(1)).to_rfc3339()),
            auth_method: Some("social".to_string()),
            endpoint: Some("ide".to_string()),
            ..Default::default()
        }];
        let manager = Arc::new(
            MultiTokenManager::new(config, credentials, None, None, false)
                .expect("endpoint fallback token manager"),
        );
        let mut endpoints: HashMap<String, Arc<dyn KiroEndpoint>> = HashMap::new();
        endpoints.insert("ide".to_string(), Arc::new(IdeEndpoint));
        endpoints.insert(
            "runtime".to_string(),
            Arc::new(crate::kiro::endpoint::RuntimeEndpoint::new()),
        );
        let provider =
            KiroProvider::with_proxy(manager, direct_proxy(), endpoints, "ide".to_string());
        let request_body = serde_json::json!({
            "conversationState": {
                "conversationId": "endpoint-fallback",
                "currentMessage": {
                    "userInputMessage": {"content": "test", "modelId": "claude-sonnet-4"}
                }
            }
        })
        .to_string();
        let budget = Arc::new(InferenceAttemptBudget::new(2));
        let response = provider
            .call_api_with_context_with_request_id_and_attempt_budget(
                &request_body,
                Some("req-endpoint-fallback"),
                AcquireMode::WaitForCapacity,
                1,
                Some("claude-sonnet-4"),
                budget.clone(),
                false,
            )
            .await
            .expect("same credential fallback should recover");
        let (_response, completion) = response.into_parts();
        completion.release();

        let attempts = server.state.attempts();
        assert_eq!(attempts.len(), 2);
        assert_eq!(attempts[0].account, 1);
        assert_eq!(attempts[1].account, 1);
        assert_eq!(attempts[0].endpoint, "ide");
        assert_eq!(attempts[1].endpoint, "runtime");
        assert_eq!(budget.snapshot().consumed, 2);
        let identities = server.state.conversation_identities();
        assert_eq!(identities.len(), 2);
        assert_eq!(identities[0].0, "endpoint-fallback");
        assert_ne!(identities[0].0, identities[1].0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn endpoint_and_account_fallback_share_explicit_physical_send_cap() {
        let server = RotationServer::start(rule_always(RotationReply::GatewayError)).await;
        let mut config = Config::default();
        config.kiro_upstream_base_url = Some(server.base_url.clone());
        config.kiro_upstream_response_timeout_secs = 5;
        config.kiro_endpoint_fallback_enabled = true;
        config.kiro_endpoint_fallback_order = vec!["runtime".to_string()];
        config.credential_retry_max_attempts = 2;
        let manager = Arc::new(
            MultiTokenManager::new(config, fake_bad_request_credentials(2), None, None, false)
                .expect("send cap token manager"),
        );
        let mut endpoints: HashMap<String, Arc<dyn KiroEndpoint>> = HashMap::new();
        endpoints.insert("ide".to_string(), Arc::new(IdeEndpoint));
        endpoints.insert(
            "runtime".to_string(),
            Arc::new(crate::kiro::endpoint::RuntimeEndpoint::new()),
        );
        let provider =
            KiroProvider::with_proxy(manager, direct_proxy(), endpoints, "ide".to_string());
        let request_body = serde_json::json!({
            "conversationState": {
                "conversationId": "single-send-cap",
                "currentMessage": {
                    "userInputMessage": {"content": "test", "modelId": "claude-sonnet-4"}
                }
            }
        })
        .to_string();
        let budget = Arc::new(InferenceAttemptBudget::new(4));
        let result = provider
            .call_api_with_context_with_request_id_and_attempt_budget_max_sends(
                &request_body,
                Some("req-single-send-cap"),
                AcquireMode::WaitForCapacity,
                1,
                Some("claude-sonnet-4"),
                budget.clone(),
                false,
                Some(2),
            )
            .await;
        assert!(result.is_err());
        let attempts = server.state.attempts();
        assert_eq!(attempts.len(), 2);
        assert!(attempts.iter().all(|attempt| attempt.account == 1));
        assert_eq!(attempts[0].endpoint, "ide");
        assert_eq!(attempts[1].endpoint, "runtime");
        assert_eq!(budget.snapshot().consumed, 2);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn missing_conversation_identity_blocks_outer_replay() {
        let server = RotationServer::start(rule_always(RotationReply::GatewayError)).await;
        let mut config = Config::default();
        config.kiro_upstream_base_url = Some(server.base_url.clone());
        config.kiro_upstream_response_timeout_secs = 5;
        config.credential_retry_max_attempts = 3;
        let manager = Arc::new(
            MultiTokenManager::new(config, fake_bad_request_credentials(2), None, None, false)
                .expect("identity guard token manager"),
        );
        let provider = ide_provider_off_runtime(manager).await;
        let request_body = serde_json::json!({
            "conversationState": {
                "currentMessage": {
                    "userInputMessage": {"content": "test", "modelId": "claude-sonnet-4"}
                }
            }
        })
        .to_string();
        let result = provider
            .call_api_with_context_with_request_id_and_attempt_budget(
                &request_body,
                Some("req-missing-conversation-identity"),
                AcquireMode::WaitForCapacity,
                1,
                Some("claude-sonnet-4"),
                Arc::new(InferenceAttemptBudget::new(4)),
                false,
            )
            .await;
        assert!(result.is_err());
        assert_eq!(
            server.state.attempts().len(),
            1,
            "the unchanged request must not be replayed to another credential"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn profile_arn_region_mismatch_blocks_cross_region_request() {
        let server = RotationServer::start(Arc::new(|attempt: &RotationAttempt| {
            if attempt.region == "us-east-1" {
                RotationReply::GatewayError
            } else {
                RotationReply::Success
            }
        }))
        .await;
        let mut config = Config::default();
        config.kiro_upstream_base_url = Some(server.base_url.clone());
        config.kiro_upstream_response_timeout_secs = 5;
        config.kiro_upstream_region_rotation_enabled = true;
        config.kiro_region_profile_arn_mismatch_allowed = false;
        config.credential_retry_max_attempts = 1;
        let credentials = vec![KiroCredentials {
            id: Some(1),
            access_token: Some("fake-token-1".to_string()),
            expires_at: Some((Utc::now() + Duration::hours(1)).to_rfc3339()),
            auth_method: Some("social".to_string()),
            profile_arn: Some(
                "arn:aws:codewhisperer:us-east-1:123456789012:profile/REGION_GUARD".to_string(),
            ),
            ..Default::default()
        }];
        let manager = Arc::new(
            MultiTokenManager::new(config, credentials, None, None, false)
                .expect("profile region guard token manager"),
        );
        let provider = ide_provider_off_runtime(manager).await;
        let request_body = serde_json::json!({
            "conversationState": {
                "conversationId": "profile-region-guard",
                "currentMessage": {
                    "userInputMessage": {"content": "test", "modelId": "claude-sonnet-4"}
                }
            }
        })
        .to_string();
        let result = provider
            .call_api_with_context_with_request_id_and_attempt_budget(
                &request_body,
                Some("req-profile-region-guard"),
                AcquireMode::WaitForCapacity,
                1,
                Some("claude-sonnet-4"),
                Arc::new(InferenceAttemptBudget::new(2)),
                false,
            )
            .await;
        assert!(
            result.is_err(),
            "the only legal Region returns a gateway failure"
        );
        let attempts = server.state.attempts();
        assert_eq!(attempts.len(), 1, "eu-central-1 must not be requested");
        assert_eq!(attempts[0].region, "us-east-1");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn account_without_profile_arn_can_recover_on_alternate_region() {
        let server = RotationServer::start(Arc::new(|attempt: &RotationAttempt| {
            if attempt.region == "us-east-1" {
                RotationReply::GatewayError
            } else {
                RotationReply::Success
            }
        }))
        .await;
        let mut config = Config::default();
        config.kiro_upstream_base_url = Some(server.base_url.clone());
        config.kiro_upstream_response_timeout_secs = 5;
        config.kiro_upstream_region_rotation_enabled = true;
        config.kiro_region_profile_arn_mismatch_allowed = true;
        config.credential_retry_max_attempts = 1;
        let manager = Arc::new(
            MultiTokenManager::new(config, fake_bad_request_credentials(1), None, None, false)
                .expect("region fallback token manager"),
        );
        let provider = ide_provider_off_runtime(manager).await;
        let request_body = serde_json::json!({
            "conversationState": {
                "conversationId": "alternate-region",
                "currentMessage": {
                    "userInputMessage": {"content": "test", "modelId": "claude-sonnet-4"}
                }
            }
        })
        .to_string();
        let response = provider
            .call_api_with_context_with_request_id_and_attempt_budget(
                &request_body,
                Some("req-alternate-region"),
                AcquireMode::WaitForCapacity,
                1,
                Some("claude-sonnet-4"),
                Arc::new(InferenceAttemptBudget::new(2)),
                false,
            )
            .await
            .expect("alternate Region should recover the same account");
        let (_response, completion) = response.into_parts();
        completion.release();
        let attempts = server.state.attempts();
        assert_eq!(attempts.len(), 2);
        assert_eq!(attempts[0].account, attempts[1].account);
        assert_eq!(attempts[0].region, "us-east-1");
        assert_eq!(attempts[1].region, "eu-central-1");
    }

    #[test]
    fn responses_endpoint_gets_implicit_legacy_fallback_chain() {
        let mut credentials = degrade_test_credential();
        credentials.endpoint =
            Some(crate::kiro::endpoint::responses::RESPONSES_ENDPOINT_NAME.to_string());
        let plan = KiroProvider::inference_routing_plan(&credentials, &Config::default(), None);
        assert!(plan.enabled());
        assert_eq!(
            plan.preferred_endpoint(),
            crate::kiro::endpoint::responses::RESPONSES_ENDPOINT_NAME
        );
        assert_eq!(plan.fallback_order(), ["ide".to_string()]);
    }

    #[test]
    fn responses_wire_fallbacks_stay_inside_the_same_protocol_family() {
        let mut cli_credentials = degrade_test_credential();
        cli_credentials.endpoint = Some("cli-responses".to_string());
        let plan = KiroProvider::inference_routing_plan(&cli_credentials, &Config::default(), None);
        assert_eq!(plan.preferred_endpoint(), "cli-responses");
        assert_eq!(plan.fallback_order(), ["cli".to_string()]);

        let mut ide_credentials = degrade_test_credential();
        ide_credentials.endpoint = Some("ide-responses".to_string());
        let plan = KiroProvider::inference_routing_plan(&ide_credentials, &Config::default(), None);
        assert_eq!(plan.preferred_endpoint(), "ide-responses");
        assert_eq!(plan.fallback_order(), ["ide".to_string()]);

        let mut api_key_responses = degrade_test_credential();
        api_key_responses.auth_method = Some("api_key".to_string());
        api_key_responses.kiro_api_key = Some("ksk_test".to_string());
        api_key_responses.endpoint = Some("responses".to_string());
        let plan =
            KiroProvider::inference_routing_plan(&api_key_responses, &Config::default(), None);
        assert_eq!(plan.preferred_endpoint(), "responses");
        assert_eq!(plan.fallback_order(), ["cli".to_string()]);
    }

    #[test]
    fn global_protocol_version_resolves_default_credentials_protocol() {
        let credentials = degrade_test_credential();
        let mut config = Config::default();
        assert_eq!(
            config.resolve_endpoint_for_credentials(&credentials),
            "cli-responses"
        );
        assert_eq!(
            config
                .resolve_protocol_for_credentials(&credentials)
                .ua_profile(),
            "kiro-cli-3.14.0-responses"
        );

        config.default_endpoint = "ide".to_string();
        config.ide_protocol_version = "responses".to_string();
        assert_eq!(
            config.resolve_endpoint_for_credentials(&credentials),
            "ide-responses"
        );
        assert_eq!(
            config
                .resolve_protocol_for_credentials(&credentials)
                .ua_profile(),
            "kiro-ide-1.6.8-responses"
        );
    }

    #[test]
    fn vm_mode_forces_cli_protocol_even_when_ide_selected() {
        let mut config = Config::default();
        config.slots.enabled = true;
        config.default_endpoint = "ide".to_string();
        config.ide_protocol_version = "responses".to_string();

        let vm_credential = KiroCredentials {
            id: Some(7),
            refresh_token: Some("refresh".to_string()),
            auth_method: Some("social".to_string()),
            endpoint: Some("ide-responses".to_string()),
            vm_enabled: Some(true),
            ..Default::default()
        };
        assert!(config.uses_vm_cli_protocol(&vm_credential));
        assert_eq!(
            config.resolve_endpoint_for_credentials(&vm_credential),
            "cli-responses"
        );
        assert_eq!(
            config
                .resolve_protocol_for_credentials(&vm_credential)
                .ua_profile(),
            "kiro-cli-3.14.0-responses"
        );
        let plan = KiroProvider::inference_routing_plan(&vm_credential, &config, None);
        assert_eq!(plan.preferred_endpoint(), "cli-responses");
        assert_eq!(plan.fallback_order(), ["cli".to_string()]);

        let explicit_cli_legacy = KiroCredentials {
            endpoint: Some("cli".to_string()),
            vm_enabled: Some(true),
            ..Default::default()
        };
        assert_eq!(
            config.resolve_endpoint_for_credentials(&explicit_cli_legacy),
            "cli"
        );

        let non_vm_credential = KiroCredentials {
            id: Some(8),
            refresh_token: Some("refresh".to_string()),
            auth_method: Some("social".to_string()),
            endpoint: Some("ide-responses".to_string()),
            vm_enabled: Some(false),
            ..Default::default()
        };
        assert!(!config.uses_vm_cli_protocol(&non_vm_credential));
        assert_eq!(
            config.resolve_endpoint_for_credentials(&non_vm_credential),
            "ide-responses"
        );
        assert_eq!(
            config
                .resolve_protocol_for_credentials(&non_vm_credential)
                .ua_profile(),
            "kiro-ide-1.6.8-responses"
        );

        let mut disabled_slots = config.clone();
        disabled_slots.slots.enabled = false;
        assert_eq!(
            disabled_slots.resolve_endpoint_for_credentials(&vm_credential),
            "ide-responses"
        );
    }

    #[test]
    fn legacy_endpoints_keep_the_configured_routing_plan() {
        let mut credentials = degrade_test_credential();
        // 协议改造后全局默认是 cli-responses（自带旧端点降级链）；显式指定
        // legacy 端点的凭据仍不能被附加 fallback 链。
        credentials.endpoint = Some(crate::kiro::endpoint::ide::IDE_ENDPOINT_NAME.to_string());
        let plan = KiroProvider::inference_routing_plan(&credentials, &Config::default(), None);
        assert!(
            !plan.enabled(),
            "legacy default must not gain a fallback chain"
        );
    }

    /// P1：旧 wire cli 端点只在开关开启时获得 cli-responses 隐式降级候选。
    #[test]
    fn cli_endpoint_gains_cli_responses_fallback_only_when_probing_enabled() {
        let mut credentials = degrade_test_credential();
        credentials.endpoint = Some(crate::kiro::endpoint::cli::CLI_ENDPOINT_NAME.to_string());

        let mut off = Config::default();
        off.kiro_cli_feature_config_probing_enabled = false;
        assert!(
            !KiroProvider::inference_routing_plan(&credentials, &off, None).enabled(),
            "开关关闭时旧端点保持零降级链"
        );

        let mut on = Config::default();
        on.kiro_cli_feature_config_probing_enabled = true;
        let plan = KiroProvider::inference_routing_plan(&credentials, &on, None);
        assert!(plan.enabled());
        assert_eq!(plan.preferred_endpoint(), "cli");
        assert_eq!(plan.fallback_order(), ["cli-responses".to_string()]);
    }

    /// P1：旗标命中 create_response 时请求级换序——cli-responses 提前、旧 wire 退为
    /// 协议级 fallback；开关关闭或旗标未知时保持既有候选顺序。
    #[test]
    fn inference_candidates_reorder_by_feature_flag_state() {
        let mut credentials = degrade_test_credential();
        credentials.endpoint = Some(crate::kiro::endpoint::cli::CLI_ENDPOINT_NAME.to_string());
        let mut config = Config::default();
        config.kiro_cli_feature_config_probing_enabled = true;
        let manager = Arc::new(
            MultiTokenManager::new(
                Config::default(),
                vec![degrade_test_credential()],
                None,
                None,
                false,
            )
            .unwrap(),
        );
        let mut endpoints: HashMap<String, Arc<dyn KiroEndpoint>> = HashMap::new();
        endpoints.insert("ide".to_string(), Arc::new(IdeEndpoint));
        endpoints.insert(
            crate::kiro::endpoint::cli::CLI_ENDPOINT_NAME.to_string(),
            Arc::new(CliEndpoint::new()),
        );
        endpoints.insert(
            crate::kiro::endpoint::responses::CLI_RESPONSES_ENDPOINT_NAME.to_string(),
            Arc::new(crate::kiro::endpoint::ResponsesEndpoint::cli()),
        );
        let provider =
            KiroProvider::with_proxy(manager, direct_proxy(), endpoints, "ide".to_string());

        assert_eq!(
            provider.resolve_inference_endpoint_candidates(&credentials, &config, None),
            vec!["cli".to_string(), "cli-responses".to_string()],
            "旗标未知时保持 cli 主端点 + cli-responses 降级候选"
        );
        assert_eq!(
            provider.resolve_inference_endpoint_candidates(
                &credentials,
                &config,
                Some(FeatureConfigState::Legacy)
            ),
            vec!["cli".to_string(), "cli-responses".to_string()],
        );
        assert_eq!(
            provider.resolve_inference_endpoint_candidates(
                &credentials,
                &config,
                Some(FeatureConfigState::CreateResponseEnabled)
            ),
            vec!["cli-responses".to_string(), "cli".to_string()],
            "旗标命中时推理直接走 cli-responses"
        );

        // 开关关闭时即便缓存说已迁移也不换序（默认零影响）。
        let mut off = config;
        off.kiro_cli_feature_config_probing_enabled = false;
        assert_eq!(
            provider.resolve_inference_endpoint_candidates(
                &credentials,
                &off,
                Some(FeatureConfigState::CreateResponseEnabled)
            ),
            vec!["cli".to_string()],
        );
    }

    /// P1-3 测试注册表：与 main.rs 启动时注册的八个端点保持一致。
    fn rotation_registry() -> HashMap<String, Arc<dyn KiroEndpoint>> {
        use crate::kiro::endpoint::{
            AmazonqEndpoint, CodewhispererEndpoint, ResponsesEndpoint, RuntimeEndpoint,
        };
        let mut endpoints: HashMap<String, Arc<dyn KiroEndpoint>> = HashMap::new();
        endpoints.insert("ide".to_string(), Arc::new(IdeEndpoint));
        endpoints.insert(
            crate::kiro::endpoint::cli::CLI_ENDPOINT_NAME.to_string(),
            Arc::new(CliEndpoint::new()),
        );
        endpoints.insert(
            crate::kiro::endpoint::responses::RESPONSES_ENDPOINT_NAME.to_string(),
            Arc::new(ResponsesEndpoint::new()),
        );
        endpoints.insert(
            crate::kiro::endpoint::responses::CLI_RESPONSES_ENDPOINT_NAME.to_string(),
            Arc::new(ResponsesEndpoint::cli()),
        );
        endpoints.insert(
            crate::kiro::endpoint::responses::IDE_RESPONSES_ENDPOINT_NAME.to_string(),
            Arc::new(ResponsesEndpoint::ide()),
        );
        endpoints.insert(
            crate::kiro::endpoint::codewhisperer::CODEWHISPERER_ENDPOINT_NAME.to_string(),
            Arc::new(CodewhispererEndpoint::new()),
        );
        endpoints.insert(
            crate::kiro::endpoint::amazonq::AMAZONQ_ENDPOINT_NAME.to_string(),
            Arc::new(AmazonqEndpoint::new()),
        );
        endpoints.insert(
            crate::kiro::endpoint::runtime::RUNTIME_ENDPOINT_NAME.to_string(),
            Arc::new(RuntimeEndpoint::new()),
        );
        endpoints
    }

    fn rotation_provider() -> KiroProvider {
        let manager = Arc::new(
            MultiTokenManager::new(Config::default(), Vec::new(), None, None, false).unwrap(),
        );
        KiroProvider::with_proxy(
            manager,
            direct_proxy(),
            rotation_registry(),
            "cli".to_string(),
        )
    }

    fn rotation_oauth_credential(id: u64, complete_profile: bool) -> KiroCredentials {
        KiroCredentials {
            id: Some(id),
            access_token: Some("token".to_string()),
            kiro_version: complete_profile.then(|| "1.4.154".to_string()),
            system_version: complete_profile.then(|| "darwin#24.6.0".to_string()),
            node_version: complete_profile.then(|| "22.22.0".to_string()),
            ..Default::default()
        }
    }

    fn rotation_enabled_config() -> Config {
        let mut config = Config::default();
        config.same_account_endpoint_rotation_enabled = true;
        config
    }

    fn primary_candidate(
        provider: &KiroProvider,
        credentials: &KiroCredentials,
        config: &Config,
    ) -> String {
        provider
            .resolve_inference_endpoint_candidates(credentials, config, None)
            .first()
            .cloned()
            .unwrap()
    }

    /// P1-3：默认关闭 + 画像不全时保持现状解析链，不轮换。
    #[test]
    fn endpoint_rotation_off_or_incomplete_profile_keeps_pinned_resolution() {
        let provider = rotation_provider();
        let credential = rotation_oauth_credential(1, false);

        assert_eq!(
            primary_candidate(&provider, &credential, &Config::default()),
            "cli-responses",
            "开关默认关闭：仍走全局默认端点解析"
        );
        assert_eq!(
            primary_candidate(&provider, &credential, &rotation_enabled_config()),
            "cli-responses",
            "开关开启但画像三项版本字段不全：不轮换"
        );
    }

    /// P1-3：显式端点的凭据钉死端点，不参与轮换。
    #[test]
    fn endpoint_rotation_skips_credentials_with_explicit_endpoint() {
        let provider = rotation_provider();
        let mut credential = rotation_oauth_credential(2, true);
        credential.endpoint = Some("ide-responses".to_string());

        assert_eq!(
            primary_candidate(&provider, &credential, &rotation_enabled_config()),
            "ide-responses"
        );
        assert_eq!(
            primary_candidate(&provider, &credential, &rotation_enabled_config()),
            "ide-responses",
            "重复请求也不轮换"
        );
    }

    /// P1-3：轮换不得跨越协议族。默认 cli-responses 的 OAuth 凭据在 CLI 族内只有
    /// cli-responses 可用，因此保持固定端点，不会漂移到 IDE 身份。
    #[test]
    fn endpoint_rotation_keeps_oauth_on_selected_protocol_family() {
        let provider = rotation_provider();
        let credential = rotation_oauth_credential(3, true);
        let config = rotation_enabled_config();

        for _ in 0..4 {
            assert_eq!(
                primary_candidate(&provider, &credential, &config),
                "cli-responses"
            );
        }

        let mut ide_config = config;
        ide_config.default_endpoint = "ide".to_string();
        ide_config.ide_protocol_version = "responses".to_string();
        let ide_credential = rotation_oauth_credential(33, true);
        let cycle = [
            "ide-responses",
            "amazonq",
            "codewhisperer",
            "ide",
            "responses",
            "runtime",
        ];
        for expected in cycle {
            assert_eq!(
                primary_candidate(&provider, &ide_credential, &ide_config),
                expected
            );
        }
        assert_eq!(
            primary_candidate(&provider, &ide_credential, &ide_config),
            "ide-responses"
        );
    }

    /// P1-3：API Key 凭据只能在 `cli-responses`/`cli` 两个端点间轮换。
    #[test]
    fn endpoint_rotation_api_key_stays_inside_cli_matrix() {
        let provider = rotation_provider();
        let mut credential = rotation_oauth_credential(4, true);
        credential.kiro_api_key = Some("ksk_test".to_string());
        credential.access_token = None;
        let config = rotation_enabled_config();

        assert_eq!(
            primary_candidate(&provider, &credential, &config),
            "cli-responses"
        );
        assert_eq!(primary_candidate(&provider, &credential, &config), "cli");
        assert_eq!(
            primary_candidate(&provider, &credential, &config),
            "cli-responses",
            "两元素候选循环"
        );
    }

    /// P1-3：轮换游标按凭据隔离，互不推进。
    #[test]
    fn endpoint_rotation_cursor_is_per_credential() {
        let provider = rotation_provider();
        let first = rotation_oauth_credential(5, true);
        let second = rotation_oauth_credential(6, true);
        let mut config = rotation_enabled_config();
        config.default_endpoint = "ide".to_string();
        config.ide_protocol_version = "responses".to_string();

        assert_eq!(
            primary_candidate(&provider, &first, &config),
            "ide-responses"
        );
        assert_eq!(
            primary_candidate(&provider, &second, &config),
            "ide-responses"
        );
        assert_eq!(
            primary_candidate(&provider, &first, &config),
            "amazonq",
            "第二个凭据的请求不推进第一个凭据的游标"
        );
        assert_eq!(primary_candidate(&provider, &second, &config), "amazonq");
    }

    /// P1 专用 mock 上游：runtime 根路径按 x-amz-target 分流（GetFeatureConfiguration /
    /// 旧 wire GenerateAssistantResponse），/v1/responses 恒返回成功 eventstream。
    struct FeatureFlagDowngradeServer {
        base_url: String,
        task: tokio::task::JoinHandle<()>,
        feature_config_hits: Arc<AtomicUsize>,
        legacy_hits: Arc<AtomicUsize>,
        responses_hits: Arc<AtomicUsize>,
    }

    #[derive(Clone)]
    struct FeatureFlagDowngradeState {
        feature_config_hits: Arc<AtomicUsize>,
        feature_config_failures_before_success: Arc<AtomicUsize>,
        legacy_hits: Arc<AtomicUsize>,
    }

    impl FeatureFlagDowngradeServer {
        async fn start(failures_before_success: usize) -> Self {
            let state = FeatureFlagDowngradeState {
                feature_config_hits: Arc::new(AtomicUsize::new(0)),
                feature_config_failures_before_success: Arc::new(AtomicUsize::new(
                    failures_before_success,
                )),
                legacy_hits: Arc::new(AtomicUsize::new(0)),
            };
            let responses_hits = Arc::new(AtomicUsize::new(0));
            let responses_counter = responses_hits.clone();
            let app =
                Router::new()
                    .route(
                        "/",
                        post(
                            |State(state): State<FeatureFlagDowngradeState>,
                             headers: AxumHeaderMap| async move {
                                let target = headers
                                    .get("x-amz-target")
                                    .and_then(|value| value.to_str().ok())
                                    .unwrap_or_default();
                                if target == "KiroRuntimeService.GetFeatureConfiguration" {
                                    let hits =
                                        state.feature_config_hits.fetch_add(1, Ordering::SeqCst);
                                    if hits
                                        < state
                                            .feature_config_failures_before_success
                                            .load(Ordering::SeqCst)
                                    {
                                        return (
                                        StatusCode::INTERNAL_SERVER_ERROR,
                                        Json(serde_json::json!({"message": "probe upstream boom"})),
                                    )
                                        .into_response();
                                    }
                                    let flag_key =
                                        crate::kiro::endpoint::cli::feature_config_flag_key(
                                            "create_response_api",
                                        );
                                    return (
                                        StatusCode::OK,
                                        Json(serde_json::json!({
                                            "configuration": {flag_key: "create_response"}
                                        })),
                                    )
                                        .into_response();
                                }
                                state.legacy_hits.fetch_add(1, Ordering::SeqCst);
                                (
                                    StatusCode::TOO_MANY_REQUESTS,
                                    Json(serde_json::json!({
                                        "message": "Too many requests",
                                        "reason": "USER_REQUEST_RATE_EXCEEDED"
                                    })),
                                )
                                    .into_response()
                            },
                        ),
                    )
                    .route(
                        "/v1/responses",
                        post(move || {
                            let state = responses_counter.clone();
                            async move {
                                state.fetch_add(1, Ordering::SeqCst);
                                (
                                    StatusCode::OK,
                                    [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
                                    "event: response.completed\r\ndata: {}\r\n\r\n",
                                )
                                    .into_response()
                            }
                        }),
                    )
                    .with_state(state.clone());
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind feature flag downgrade upstream");
            let address = listener
                .local_addr()
                .expect("feature flag upstream address");
            let task = tokio::spawn(async move {
                axum::serve(listener, app)
                    .await
                    .expect("serve feature flag downgrade upstream");
            });
            Self {
                base_url: format!("http://{address}"),
                task,
                feature_config_hits: state.feature_config_hits.clone(),
                legacy_hits: state.legacy_hits.clone(),
                responses_hits,
            }
        }

        fn cli_api_key_credential(&self) -> KiroCredentials {
            KiroCredentials {
                id: Some(1),
                auth_method: Some("api_key".to_string()),
                kiro_api_key: Some("ksk_feature_flag".to_string()),
                expires_at: Some((Utc::now() + Duration::hours(1)).to_rfc3339()),
                endpoint: Some(crate::kiro::endpoint::cli::CLI_ENDPOINT_NAME.to_string()),
                ..Default::default()
            }
        }

        fn provider(&self, probing_enabled: bool) -> KiroProvider {
            let mut config = Config::default();
            config.kiro_upstream_base_url = Some(self.base_url.clone());
            config.kiro_upstream_response_timeout_secs = 5;
            config.credential_retry_max_attempts = 3;
            config.kiro_cli_feature_config_probing_enabled = probing_enabled;
            let manager = Arc::new(
                MultiTokenManager::new(
                    config,
                    vec![self.cli_api_key_credential()],
                    None,
                    None,
                    false,
                )
                .expect("feature flag downgrade token manager"),
            );
            let mut endpoints: HashMap<String, Arc<dyn KiroEndpoint>> = HashMap::new();
            endpoints.insert(
                crate::kiro::endpoint::cli::CLI_ENDPOINT_NAME.to_string(),
                Arc::new(CliEndpoint::new()),
            );
            endpoints.insert(
                crate::kiro::endpoint::responses::CLI_RESPONSES_ENDPOINT_NAME.to_string(),
                Arc::new(crate::kiro::endpoint::ResponsesEndpoint::cli()),
            );
            endpoints.insert("ide".to_string(), Arc::new(IdeEndpoint));
            KiroProvider::with_proxy(
                manager,
                direct_proxy(),
                endpoints,
                crate::kiro::endpoint::cli::CLI_ENDPOINT_NAME.to_string(),
            )
        }
    }

    impl Drop for FeatureFlagDowngradeServer {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    fn feature_flag_downgrade_request_body() -> String {
        serde_json::json!({
            "conversationState": {
                "conversationId": "feature-flag-downgrade",
                "currentMessage": {
                    "userInputMessage": {"content": "test", "modelId": "claude-sonnet-4"}
                }
            }
        })
        .to_string()
    }

    /// P1：旗标命中 create_response 时，首个推理请求直接路由到 cli-responses，
    /// 不再触碰旧 wire（抓包 §1.2 / cli2api route.go 同语义）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn feature_config_probe_routes_migrated_account_to_cli_responses() {
        let server = FeatureFlagDowngradeServer::start(0).await;
        let provider = server.provider(true);
        let response = provider
            .call_api_with_context_with_request_id(
                &feature_flag_downgrade_request_body(),
                Some("feature-flag-proactive"),
            )
            .await
            .expect("probing must not break a migrated account");
        let (_response, completion) = response.into_parts();
        completion.release();

        assert_eq!(server.feature_config_hits.load(Ordering::SeqCst), 1);
        assert_eq!(server.legacy_hits.load(Ordering::SeqCst), 0);
        assert_eq!(server.responses_hits.load(Ordering::SeqCst), 1);
        let snapshot = provider.token_manager.snapshot();
        assert!(
            snapshot.entries.iter().all(|entry| !entry.cooled_down),
            "successful downgrade flow must not cool the account down"
        );
    }

    /// P1：探测失败时保持 legacy；旧 wire 收到 USER_REQUEST_RATE_EXCEEDED 429 后
    /// 触发旗标复查并降级到 cli-responses（同账号重发，不换号、不冷却）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn legacy_429_downgrades_to_cli_responses_after_flag_recheck() {
        let server = FeatureFlagDowngradeServer::start(1).await;
        let provider = server.provider(true);
        let response = provider
            .call_api_with_context_with_request_id(
                &feature_flag_downgrade_request_body(),
                Some("feature-flag-downgrade"),
            )
            .await
            .expect("downgrade must rescue a migrated account");
        let (_response, completion) = response.into_parts();
        completion.release();

        assert_eq!(
            server.feature_config_hits.load(Ordering::SeqCst),
            2,
            "首个探测失败一次，429 触发的复查必须再握手一次"
        );
        assert_eq!(server.legacy_hits.load(Ordering::SeqCst), 1);
        assert_eq!(server.responses_hits.load(Ordering::SeqCst), 1);
        let snapshot = provider.token_manager.snapshot();
        assert!(
            snapshot.entries.iter().all(|entry| !entry.cooled_down),
            "migration 429 must not enter account cooldown"
        );
    }

    /// P1：复查仍然失败时按普通限流处理，不降级（读失败保持 legacy）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn failed_flag_recheck_falls_back_to_normal_rate_limit_handling() {
        let server = FeatureFlagDowngradeServer::start(usize::MAX).await;
        let provider = server.provider(true);
        let result = provider
            .call_api_with_context_with_request_id(
                &feature_flag_downgrade_request_body(),
                Some("feature-flag-recheck-failure"),
            )
            .await;
        assert!(
            result.is_err(),
            "recheck failure keeps the legacy 429 error"
        );
        assert_eq!(server.legacy_hits.load(Ordering::SeqCst), 1);
        assert_eq!(
            server.responses_hits.load(Ordering::SeqCst),
            0,
            "unconfirmed migration must not downgrade"
        );
    }

    /// P1：开关关闭（默认）时完全不探测，429 维持既有普通限流处理。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn probing_disabled_keeps_legacy_rate_limit_handling() {
        let server = FeatureFlagDowngradeServer::start(0).await;
        let provider = server.provider(false);
        let result = provider
            .call_api_with_context_with_request_id(
                &feature_flag_downgrade_request_body(),
                Some("feature-flag-off"),
            )
            .await;
        assert!(result.is_err(), "legacy 429 without probing stays an error");
        assert_eq!(
            server.feature_config_hits.load(Ordering::SeqCst),
            0,
            "the switch off must not send GetFeatureConfiguration"
        );
        assert_eq!(server.legacy_hits.load(Ordering::SeqCst), 1);
        assert_eq!(server.responses_hits.load(Ordering::SeqCst), 0);
        let snapshot = provider.token_manager.snapshot();
        assert!(
            snapshot
                .entries
                .iter()
                .any(|entry| entry.cooled_down || !entry.cooldowns.is_empty()),
            "普通限流路径保持既有冷却语义"
        );
    }

    #[test]
    fn endpoint_fallback_eligibility_matrix() {
        let json = super::UpstreamContentKind::Json;
        let eligible = KiroProvider::endpoint_route_fallback_eligible;
        let responses = crate::kiro::endpoint::responses::RESPONSES_ENDPOINT_NAME;
        let unsupported = r#"{"error":{"code":"unsupported_parameter","param":"tool_choice"}}"#;
        assert!(eligible(
            responses,
            StatusCode::BAD_REQUEST,
            unsupported,
            json
        ));
        assert!(eligible(responses, StatusCode::NOT_FOUND, "{}", json));
        assert!(eligible(
            responses,
            StatusCode::INTERNAL_SERVER_ERROR,
            "{\"message\":\"Bedrock error message: bad tool\"}",
            json
        ));
        assert!(!eligible(
            responses,
            StatusCode::PAYMENT_REQUIRED,
            r#"{"error":{"code":"insufficient_quota"}}"#,
            json
        ));
        assert!(!eligible(
            responses,
            StatusCode::TOO_MANY_REQUESTS,
            "{}",
            json
        ));
        assert!(!eligible(
            responses,
            StatusCode::BAD_REQUEST,
            r#"{"error":{"type":"invalid_request","code":"insufficient_quota"}}"#,
            json
        ));
        assert!(!eligible("ide", StatusCode::BAD_REQUEST, unsupported, json));
        assert!(!eligible("cli", StatusCode::TOO_MANY_REQUESTS, "{}", json));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn http_500_does_not_trigger_protocol_endpoint_fallback() {
        let server = RotationServer::start(Arc::new(|attempt: &RotationAttempt| {
            if attempt.endpoint == "ide" {
                RotationReply::ServerError
            } else {
                RotationReply::Success
            }
        }))
        .await;
        let mut config = Config::default();
        config.default_endpoint = "ide".to_string();
        config.kiro_upstream_base_url = Some(server.base_url.clone());
        config.kiro_upstream_response_timeout_secs = 5;
        config.kiro_endpoint_fallback_enabled = true;
        config.kiro_endpoint_fallback_order = vec!["runtime".to_string()];
        config.credential_retry_max_attempts = 1;
        let manager = Arc::new(
            MultiTokenManager::new(config, fake_bad_request_credentials(1), None, None, false)
                .expect("500 fallback guard token manager"),
        );
        let mut endpoints: HashMap<String, Arc<dyn KiroEndpoint>> = HashMap::new();
        endpoints.insert("ide".to_string(), Arc::new(IdeEndpoint));
        endpoints.insert(
            "runtime".to_string(),
            Arc::new(crate::kiro::endpoint::RuntimeEndpoint::new()),
        );
        let provider =
            KiroProvider::with_proxy(manager, direct_proxy(), endpoints, "ide".to_string());
        let request_body = serde_json::json!({
            "conversationState": {
                "conversationId": "server-error-no-fallback",
                "currentMessage": {
                    "userInputMessage": {"content": "test", "modelId": "claude-sonnet-4"}
                }
            }
        })
        .to_string();
        let result = provider
            .call_api_with_context_with_request_id_and_attempt_budget(
                &request_body,
                Some("req-server-error-no-fallback"),
                AcquireMode::WaitForCapacity,
                1,
                Some("claude-sonnet-4"),
                Arc::new(InferenceAttemptBudget::new(2)),
                false,
            )
            .await;
        assert!(result.is_err());
        let attempts = server.state.attempts();
        assert_eq!(
            attempts.len(),
            1,
            "HTTP 500 must stay with the primary route"
        );
        assert_eq!(attempts[0].endpoint, "ide");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn http_503_is_classified_before_protocol_endpoint_fallback() {
        let server =
            RotationServer::start(rule_always(RotationReply::ModelTemporarilyUnavailable503)).await;
        let mut config = Config::default();
        config.default_endpoint = "ide".to_string();
        config.kiro_upstream_base_url = Some(server.base_url.clone());
        config.kiro_upstream_response_timeout_secs = 5;
        config.kiro_endpoint_fallback_enabled = true;
        config.kiro_endpoint_fallback_order = vec!["runtime".to_string()];
        config.credential_retry_max_attempts = 1;
        let manager = Arc::new(
            MultiTokenManager::new(config, fake_bad_request_credentials(1), None, None, false)
                .expect("503 classification token manager"),
        );
        let mut endpoints: HashMap<String, Arc<dyn KiroEndpoint>> = HashMap::new();
        endpoints.insert("ide".to_string(), Arc::new(IdeEndpoint));
        endpoints.insert(
            "runtime".to_string(),
            Arc::new(crate::kiro::endpoint::RuntimeEndpoint::new()),
        );
        let provider =
            KiroProvider::with_proxy(manager, direct_proxy(), endpoints, "ide".to_string());
        let request_body = serde_json::json!({
            "conversationState": {
                "conversationId": "model-unavailable-503",
                "currentMessage": {
                    "userInputMessage": {"content": "test", "modelId": "claude-sonnet-4"}
                }
            }
        })
        .to_string();
        let result = provider
            .call_api_with_context_with_request_id_and_attempt_budget(
                &request_body,
                Some("req-model-unavailable-503"),
                AcquireMode::WaitForCapacity,
                1,
                Some("claude-sonnet-4"),
                Arc::new(InferenceAttemptBudget::new(2)),
                false,
            )
            .await;
        assert!(result.is_err());
        let attempts = server.state.attempts();
        assert_eq!(
            attempts.len(),
            1,
            "structured 503 must not be hidden by route fallback"
        );
        assert_eq!(attempts[0].endpoint, "ide");
    }

    fn distinct_accounts(attempts: &[RotationAttempt]) -> usize {
        attempts
            .iter()
            .map(|attempt| attempt.account)
            .collect::<HashSet<_>>()
            .len()
    }

    /// 59138 2026-11-08 17:40～18:47：fast 5 的 cli/api_key 账号额度用尽后上游返回
    /// 400 ServiceQuotaExceededException（不是 402），旧代码按普通请求错误 fail-fast，
    /// 账号不禁用，fast 档继续独占流量，约 70 分钟几乎全部失败。
    /// 现在 400 额度用尽要和 402 一样禁用账号并换号；fast 值本身不被改写。
    #[tokio::test]
    async fn quota_exhausted_400_disables_fast_tier_account_and_fails_over() {
        verify_quota_failover(RotationReply::QuotaExhausted400).await;
    }

    #[tokio::test]
    async fn responses_quota_402_disables_once_and_fails_over() {
        verify_quota_failover(RotationReply::ResponsesQuota402).await;
    }

    async fn verify_quota_failover(reply: RotationReply) {
        let rule: RotationRule = Arc::new(move |attempt: &RotationAttempt| {
            if attempt.account <= 2 {
                reply
            } else {
                RotationReply::Success
            }
        });
        let server = RotationServer::start(rule).await;
        let mut config = Config::default();
        config.kiro_upstream_base_url = Some(server.base_url.clone());
        config.kiro_upstream_response_timeout_secs = 5;
        config.credential_retry_max_attempts = 0;
        let credentials = fake_bad_request_credentials(3)
            .into_iter()
            .map(|mut credential| {
                if credential.id.unwrap_or(0) <= 2 {
                    credential.fast = 5;
                }
                credential
            })
            .collect();
        let manager = Arc::new(
            MultiTokenManager::new(config, credentials, None, None, false)
                .expect("quota 400 token manager"),
        );
        let mut endpoints: HashMap<String, Arc<dyn KiroEndpoint>> = HashMap::new();
        endpoints.insert("ide".to_string(), Arc::new(IdeEndpoint));
        let provider = KiroProvider::with_proxy(
            manager.clone(),
            direct_proxy(),
            endpoints,
            "ide".to_string(),
        );

        for round in 0..3 {
            let request_body = serde_json::json!({
                "conversationState": {
                    "conversationId": format!("conv-quota-400-{round}"),
                    "currentMessage": {
                        "userInputMessage": {"content": "test", "modelId": "claude-sonnet-4"}
                    }
                }
            })
            .to_string();
            let result = tokio::time::timeout(
                std::time::Duration::from_secs(30),
                provider.call_api_with_context_with_request_id_and_attempt_budget(
                    &request_body,
                    Some("req-quota-400"),
                    AcquireMode::WaitForCapacity,
                    1,
                    Some("claude-sonnet-4"),
                    Arc::new(InferenceAttemptBudget::new(4)),
                    false,
                ),
            )
            .await
            .expect("quota 400 provider call timed out");
            assert!(
                result.is_ok(),
                "round {round}: must fail over to the healthy account: {:?}",
                server.state.attempts()
            );
        }

        let attempts = server.state.attempts();
        // 第 1 轮把两个 fast 账号各打一次后禁用；之后的轮次直接落到账号 3。
        assert_eq!(
            attempts.iter().filter(|a| a.account <= 2).count(),
            2,
            "each exhausted fast account is hit exactly once: {attempts:?}"
        );
        assert_eq!(attempts.iter().filter(|a| a.account == 3).count(), 3);
        let snapshot = manager.snapshot();
        for entry in &snapshot.entries {
            if entry.id <= 2 {
                assert!(entry.disabled, "account {} must be disabled", entry.id);
                assert_eq!(entry.disabled_reason.as_deref(), Some("QuotaExceeded"));
                assert_eq!(entry.fast, 5, "fast value must not be rewritten");
            } else {
                assert!(!entry.disabled);
            }
        }
    }

    /// 普通 400（请求本身有问题）依旧 fail-fast，不禁用账号。
    #[tokio::test]
    async fn plain_400_does_not_disable_the_account() {
        let server = RotationServer::start(rule_always(RotationReply::BadRequest)).await;
        let (result, manager) = call_prod_like_rotation_provider_with_manager(
            &server,
            3,
            Arc::new(InferenceAttemptBudget::new(4)),
        )
        .await;
        assert!(result.is_err());
        assert_eq!(server.state.attempts().len(), 1);
        assert!(
            manager
                .snapshot()
                .entries
                .iter()
                .all(|entry| !entry.disabled),
            "a malformed-request 400 says nothing about the account"
        );
    }

    /// 模型容量不足：换号次数放宽到请求级预算（5），而不是默认的 3 次；每次都换新账号。
    #[tokio::test]
    async fn model_temporarily_unavailable_rotates_accounts_up_to_inference_budget() {
        // 前 4 个账号都容量不足，第 5 个成功：默认 3 次会失败，放宽后应成功。
        let rule: RotationRule = Arc::new(|attempt: &RotationAttempt| {
            if attempt.account <= 4 {
                RotationReply::ModelTemporarilyUnavailable
            } else {
                RotationReply::Success
            }
        });
        let server = RotationServer::start(rule).await;
        let budget = Arc::new(InferenceAttemptBudget::new(5));
        // 账号按优先级依次选取；只有第 5 个能成功。
        let result = call_prod_like_rotation_provider(&server, 5, budget.clone()).await;
        let attempts = server.state.attempts();
        assert!(result.is_ok(), "fifth account should succeed: {attempts:?}");
        assert_eq!(attempts.len(), 5, "{attempts:?}");
        assert_eq!(
            distinct_accounts(&attempts),
            5,
            "each retry must switch account"
        );
        assert_eq!(budget.snapshot().consumed, 5);

        // 全部容量不足：用满预算 5 次后失败，不超发。
        let server =
            RotationServer::start(rule_always(RotationReply::ModelTemporarilyUnavailable)).await;
        let budget = Arc::new(InferenceAttemptBudget::new(5));
        let error = call_prod_like_rotation_provider(&server, 8, budget.clone())
            .await
            .expect_err("all accounts unavailable");
        let attempts = server.state.attempts();
        assert_eq!(attempts.len(), 5, "{attempts:?}");
        assert_eq!(distinct_accounts(&attempts), 5);
        assert_eq!(budget.snapshot().consumed, 5);
        let traced = KiroProvider::attempts_from_error(&error);
        assert_eq!(traced.len(), 5);
        assert_eq!(traced.last().unwrap().action, "fail");
        assert!(traced[..4].iter().all(|a| a.action == "transient_retry"));

        // 账号不够多时，账号耗尽即停止，不在同一账号上重复。
        let server =
            RotationServer::start(rule_always(RotationReply::ModelTemporarilyUnavailable)).await;
        let budget = Arc::new(InferenceAttemptBudget::new(5));
        call_prod_like_rotation_provider(&server, 2, budget)
            .await
            .expect_err("only two accounts");
        let attempts = server.state.attempts();
        assert_eq!(attempts.len(), 2, "{attempts:?}");
        assert_eq!(distinct_accounts(&attempts), 2);
    }

    /// F2：容量类 429（`INSUFFICIENT_MODEL_CAPACITY`）与账号无关：像模型不可用一样按预算换号，
    /// 但不给任何账号写冷却，否则一次上游容量抖动会把可用账号全部踢出调度。
    #[tokio::test]
    async fn insufficient_model_capacity_429_fails_over_without_account_cooldown() {
        let rule: RotationRule = Arc::new(|attempt: &RotationAttempt| {
            if attempt.account <= 4 {
                RotationReply::InsufficientModelCapacity
            } else {
                RotationReply::Success
            }
        });
        let server = RotationServer::start(rule).await;
        let budget = Arc::new(InferenceAttemptBudget::new(5));
        let (result, manager) =
            call_prod_like_rotation_provider_with_manager(&server, 5, budget.clone()).await;
        let attempts = server.state.attempts();
        assert!(result.is_ok(), "fifth account should succeed: {attempts:?}");
        assert_eq!(attempts.len(), 5, "{attempts:?}");
        assert_eq!(distinct_accounts(&attempts), 5);
        let snapshot = manager.snapshot();
        for entry in &snapshot.entries {
            assert!(
                !entry.cooled_down && entry.cooldowns.is_empty(),
                "capacity 429 must not cool account {} down: {:?}",
                entry.id,
                entry.cooldowns
            );
        }

        // Account-level 429 keeps the existing behaviour: the failing account is cooled down.
        let server = RotationServer::start(rule_always(RotationReply::TooManyRequests)).await;
        let budget = Arc::new(InferenceAttemptBudget::new(5));
        let (result, manager) =
            call_prod_like_rotation_provider_with_manager(&server, 2, budget).await;
        assert!(result.is_err());
        assert!(
            manager
                .snapshot()
                .entries
                .iter()
                .any(|entry| entry.cooled_down || !entry.cooldowns.is_empty()),
            "account 429 still cools the account down"
        );
    }

    #[test]
    fn model_capacity_rate_limit_detection_uses_structured_reason() {
        assert!(KiroProvider::is_model_capacity_rate_limit(
            r#"{"message":"high traffic","reason":"INSUFFICIENT_MODEL_CAPACITY"}"#
        ));
        assert!(KiroProvider::is_model_capacity_rate_limit(
            r#"{"error":{"reason":"MODEL_TEMPORARILY_UNAVAILABLE"}}"#
        ));
        assert!(!KiroProvider::is_model_capacity_rate_limit(
            r#"{"message":"INSUFFICIENT_MODEL_CAPACITY"}"#
        ));
        assert!(!KiroProvider::is_model_capacity_rate_limit(
            r#"{"message":"Too many requests","reason":"USER_REQUEST_RATE_EXCEEDED"}"#
        ));
    }

    /// 普通 5xx 不受影响：仍是默认 3 次。
    #[tokio::test]
    async fn plain_server_error_keeps_default_retry_limit() {
        let server = RotationServer::start(rule_always(RotationReply::ServerError)).await;
        let budget = Arc::new(InferenceAttemptBudget::new(5));
        call_prod_like_rotation_provider(&server, 8, budget.clone())
            .await
            .expect_err("plain 5xx exhausts default retries");
        let attempts = server.state.attempts();
        assert_eq!(
            attempts.len(),
            super::DEFAULT_AUTO_RETRY_ATTEMPTS,
            "{attempts:?}"
        );
        assert_eq!(
            budget.snapshot().consumed as usize,
            super::DEFAULT_AUTO_RETRY_ATTEMPTS
        );
    }

    #[test]
    fn model_temporarily_unavailable_detection_uses_structured_reason() {
        assert!(KiroProvider::is_model_temporarily_unavailable(
            r#"{"message":"Encountered unexpectedly high load","reason":"MODEL_TEMPORARILY_UNAVAILABLE"}"#
        ));
        assert!(KiroProvider::is_model_temporarily_unavailable(
            r#"{"error":{"reason":"model_temporarily_unavailable"}}"#
        ));
        // 只在消息文本里出现、或不是结构化字段时不算。
        assert!(!KiroProvider::is_model_temporarily_unavailable(
            r#"{"message":"MODEL_TEMPORARILY_UNAVAILABLE"}"#
        ));
        assert!(!KiroProvider::is_model_temporarily_unavailable(
            "MODEL_TEMPORARILY_UNAVAILABLE"
        ));
        assert!(!KiroProvider::is_model_temporarily_unavailable(
            r#"{"message":"boom"}"#
        ));
    }

    #[test]
    fn model_unavailable_retry_limit_respects_budget_and_send_cap() {
        let budget = InferenceAttemptBudget::new(5);
        budget
            .reserve(InferenceAttemptKind::LocalCredential, 0)
            .expect("first send");
        // 第 1 次发送后：已完成 1，剩余 4 → 上限 5。
        assert_eq!(
            KiroProvider::model_unavailable_retry_limit(3, 0, 0, Some(&budget), false, None),
            5
        );
        // 为外部池预留 1 次 → 上限 4。
        assert_eq!(
            KiroProvider::model_unavailable_retry_limit(3, 0, 0, Some(&budget), true, None),
            4
        );
        // 显式发送上限（扣除已发生的原地重试）优先。
        assert_eq!(
            KiroProvider::model_unavailable_retry_limit(3, 0, 1, Some(&budget), false, Some(4)),
            3
        );
        // 只升不降，没有预算时保持原值。
        assert_eq!(
            KiroProvider::model_unavailable_retry_limit(7, 0, 0, Some(&budget), false, None),
            7
        );
        assert_eq!(
            KiroProvider::model_unavailable_retry_limit(3, 0, 0, None, false, None),
            3
        );
    }

    #[derive(Clone, Default)]
    struct FakeBadRequestState {
        hits: Arc<StdMutex<HashMap<String, usize>>>,
        profile_route_hits: Arc<StdMutex<HashMap<String, usize>>>,
        signature_requests: Arc<StdMutex<HashMap<String, Vec<CapturedSignatureRequest>>>>,
        total_hits: Arc<AtomicUsize>,
        mcp_hits: Arc<AtomicUsize>,
        mcp_requests: Arc<StdMutex<Vec<CapturedMcpRequest>>>,
        oauth_refresh_hits: Arc<AtomicUsize>,
        profile_active: Arc<AtomicUsize>,
        profile_max_active: Arc<AtomicUsize>,
        auxiliary_marker: Arc<StdMutex<Option<String>>>,
    }

    #[derive(Clone, Debug)]
    struct CapturedSignatureRequest {
        authorization: Option<String>,
        body: serde_json::Value,
    }

    #[derive(Clone, Debug)]
    struct CapturedMcpRequest {
        authorization: Option<String>,
        profile_arn: Option<String>,
        content_type: Option<String>,
        body: serde_json::Value,
    }

    impl FakeBadRequestState {
        fn scenario_hits(&self, scenario: &str) -> usize {
            self.hits
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .get(scenario)
                .copied()
                .unwrap_or(0)
        }

        fn profile_hits(&self, token: &str) -> usize {
            self.scenario_hits(&format!("profile_token:{token}"))
        }

        fn profile_route_hits(&self, token: &str, host: &str) -> usize {
            self.profile_route_hits
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .get(&format!("{token}|{host}"))
                .copied()
                .unwrap_or(0)
        }

        fn oauth_refresh_hits(&self) -> usize {
            self.oauth_refresh_hits.load(Ordering::Relaxed)
        }

        fn signature_requests(&self, scenario: &str) -> Vec<CapturedSignatureRequest> {
            self.signature_requests
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .get(scenario)
                .cloned()
                .unwrap_or_default()
        }

        fn reset_profile_concurrency(&self) {
            assert_eq!(self.profile_active.load(Ordering::SeqCst), 0);
            self.profile_max_active.store(0, Ordering::SeqCst);
        }

        fn profile_max_active(&self) -> usize {
            self.profile_max_active.load(Ordering::SeqCst)
        }

        fn set_auxiliary_marker(&self, marker: impl Into<String>) {
            *self
                .auxiliary_marker
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(marker.into());
        }

        fn auxiliary_marker(&self) -> Option<String> {
            self.auxiliary_marker
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone()
        }
    }

    struct FakeProfileActiveGuard(Arc<AtomicUsize>);

    impl Drop for FakeProfileActiveGuard {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }

    struct FakeBadRequestServer {
        base_url: String,
        state: FakeBadRequestState,
        task: tokio::task::JoinHandle<()>,
    }

    #[derive(Clone, Debug)]
    struct CapturedProviderBody {
        path: String,
        content_type: String,
        len: usize,
        sha256: String,
        bytes: Vec<u8>,
    }

    struct FakeProviderBodyCaptureServer {
        base_url: String,
        captures: Arc<StdMutex<Vec<CapturedProviderBody>>>,
        task: tokio::task::JoinHandle<()>,
    }

    impl FakeProviderBodyCaptureServer {
        async fn start() -> Self {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind fake provider body capture upstream");
            let address = listener.local_addr().expect("body capture address");
            let captures = Arc::new(StdMutex::new(Vec::new()));
            let server_captures = captures.clone();
            let task = tokio::spawn(async move {
                loop {
                    let (mut socket, _) = listener
                        .accept()
                        .await
                        .expect("accept fake provider body capture request");
                    let captures = server_captures.clone();
                    tokio::spawn(async move {
                        let mut received = Vec::with_capacity(16 * 1024);
                        let mut buffer = [0_u8; 64 * 1024];
                        let header_end = loop {
                            let count = socket
                                .read(&mut buffer)
                                .await
                                .expect("read fake provider request headers");
                            assert!(count > 0, "provider closed before request headers");
                            received.extend_from_slice(&buffer[..count]);
                            assert!(
                                received.len() <= 128 * 1024,
                                "provider request headers exceeded test bound"
                            );
                            if let Some(index) =
                                received.windows(4).position(|window| window == b"\r\n\r\n")
                            {
                                break index + 4;
                            }
                        };

                        let header_text = std::str::from_utf8(&received[..header_end])
                            .expect("provider request headers are UTF-8");
                        let mut lines = header_text.split("\r\n");
                        let request_line = lines.next().expect("provider request line");
                        let path = request_line
                            .split_ascii_whitespace()
                            .nth(1)
                            .expect("provider request path")
                            .to_string();
                        let mut content_length = None;
                        let mut content_type = String::new();
                        for line in lines {
                            let Some((name, value)) = line.split_once(':') else {
                                continue;
                            };
                            if name.eq_ignore_ascii_case("content-length") {
                                content_length = Some(
                                    value
                                        .trim()
                                        .parse::<usize>()
                                        .expect("numeric provider content length"),
                                );
                            } else if name.eq_ignore_ascii_case("content-type") {
                                content_type = value.trim().to_string();
                            }
                        }
                        let content_length =
                            content_length.expect("owned String request must have Content-Length");
                        let mut hasher = Sha256::new();
                        let mut body_prefix = received.split_off(header_end);
                        assert!(body_prefix.len() <= content_length);
                        hasher.update(&body_prefix);
                        let mut remaining = content_length - body_prefix.len();
                        let retain_bytes = content_length <= 256 * 1024;
                        if !retain_bytes {
                            body_prefix.clear();
                        }
                        while remaining > 0 {
                            let read_limit = remaining.min(buffer.len());
                            let count = socket
                                .read(&mut buffer[..read_limit])
                                .await
                                .expect("read fake provider request body");
                            assert!(count > 0, "provider closed before Content-Length bytes");
                            hasher.update(&buffer[..count]);
                            if retain_bytes {
                                body_prefix.extend_from_slice(&buffer[..count]);
                            }
                            remaining -= count;
                        }
                        captures
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner())
                            .push(CapturedProviderBody {
                                path,
                                content_type,
                                len: content_length,
                                sha256: hex::encode(hasher.finalize()),
                                bytes: body_prefix,
                            });
                        socket
                            .write_all(
                                b"HTTP/1.1 200 OK\r\nContent-Type: application/vnd.amazon.eventstream\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                            )
                            .await
                            .expect("write fake provider response");
                    });
                }
            });
            Self {
                base_url: format!("http://{address}"),
                captures,
                task,
            }
        }

        fn capture(&self, index: usize) -> CapturedProviderBody {
            self.captures
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .get(index)
                .cloned()
                .unwrap_or_else(|| panic!("missing provider body capture {index}"))
        }
    }

    impl Drop for FakeProviderBodyCaptureServer {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    #[derive(Clone, Default)]
    struct CapturedProviderLogs(Arc<StdMutex<Vec<u8>>>);

    struct CapturedProviderLogWriter(Arc<StdMutex<Vec<u8>>>);

    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for CapturedProviderLogs {
        type Writer = CapturedProviderLogWriter;

        fn make_writer(&'a self) -> Self::Writer {
            CapturedProviderLogWriter(self.0.clone())
        }
    }

    impl std::io::Write for CapturedProviderLogWriter {
        fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
            self.0
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .extend_from_slice(buffer);
            Ok(buffer.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl CapturedProviderLogs {
        fn snapshot(&self) -> String {
            String::from_utf8_lossy(
                &self
                    .0
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()),
            )
            .into_owned()
        }
    }

    impl FakeBadRequestServer {
        async fn start() -> Self {
            let state = FakeBadRequestState::default();
            let app = Router::new()
                .route(
                    "/generateAssistantResponse",
                    post(fake_bad_request_response),
                )
                .route("/ListAvailableModels", get(fake_model_discovery_failure))
                .route(
                    "/ListAvailableProfiles",
                    post(fake_profile_discovery_success),
                )
                .route("/mcp", post(fake_mcp_server_error))
                .route("/oauth-refresh", post(fake_oauth_refresh))
                .with_state(state.clone());
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind fake bad-request upstream");
            let address = listener.local_addr().expect("fake upstream address");
            let task = tokio::spawn(async move {
                axum::serve(listener, app)
                    .await
                    .expect("serve fake bad-request upstream");
            });
            Self {
                base_url: format!("http://{address}"),
                state,
                task,
            }
        }
    }

    impl Drop for FakeBadRequestServer {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    struct FakeSignatureTransportServer {
        base_url: String,
        task: tokio::task::JoinHandle<()>,
    }

    impl FakeSignatureTransportServer {
        async fn start() -> Self {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind thinking signature transport server");
            let address = listener
                .local_addr()
                .expect("thinking signature transport server address");
            let task = tokio::spawn(async move {
                for request_index in 0..2 {
                    let (mut socket, _) = listener
                        .accept()
                        .await
                        .expect("accept thinking signature transport request");
                    let mut received = Vec::with_capacity(8 * 1024);
                    let mut buffer = [0_u8; 16 * 1024];
                    let header_end = loop {
                        let count = socket
                            .read(&mut buffer)
                            .await
                            .expect("read thinking signature transport headers");
                        assert!(count > 0, "request closed before transport headers");
                        received.extend_from_slice(&buffer[..count]);
                        if let Some(index) =
                            received.windows(4).position(|window| window == b"\r\n\r\n")
                        {
                            break index + 4;
                        }
                    };
                    let headers = std::str::from_utf8(&received[..header_end])
                        .expect("thinking signature transport headers are UTF-8");
                    let content_length = headers
                        .lines()
                        .find_map(|line| {
                            let (name, value) = line.split_once(':')?;
                            name.eq_ignore_ascii_case("content-length")
                                .then(|| value.trim().parse::<usize>().ok())
                                .flatten()
                        })
                        .unwrap_or(0);
                    let mut remaining = content_length.saturating_sub(received.len() - header_end);
                    while remaining > 0 {
                        let read_len = remaining.min(buffer.len());
                        let count = socket
                            .read(&mut buffer[..read_len])
                            .await
                            .expect("read thinking signature transport body");
                        assert!(count > 0, "request closed before transport body");
                        remaining -= count;
                    }

                    if request_index == 0 {
                        let response_body = r#"{"reason":"THINKING_SIGNATURE_INVALID"}"#;
                        let response = format!(
                            "HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            response_body.len(),
                            response_body
                        );
                        socket
                            .write_all(response.as_bytes())
                            .await
                            .expect("write thinking signature invalid response");
                    }
                    // The second connection is intentionally closed without response headers.
                }
            });
            Self {
                base_url: format!("http://{address}"),
                task,
            }
        }
    }

    impl Drop for FakeSignatureTransportServer {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    async fn fake_bad_request_response(
        State(state): State<FakeBadRequestState>,
        headers: AxumHeaderMap,
        body: Bytes,
    ) -> axum::response::Response {
        let request = serde_json::from_slice::<serde_json::Value>(&body).ok();
        let scenario = request
            .as_ref()
            .and_then(|value| value.get("testScenario"))
            .and_then(|scenario| scenario.as_str())
            .map(str::to_string)
            .unwrap_or_else(|| "unknown".to_string());
        let secret_marker = request
            .as_ref()
            .and_then(|value| value.get("secretMarker"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or("PRIVATE_PROVIDER_RESPONSE_MARKER")
            .to_string();
        let has_history_reasoning_content = request
            .as_ref()
            .and_then(|value| value.pointer("/conversationState/history"))
            .and_then(serde_json::Value::as_array)
            .is_some_and(|history| {
                history.iter().any(|message| {
                    message
                        .pointer("/assistantResponseMessage/reasoningContent")
                        .is_some()
                })
            });
        state.total_hits.fetch_add(1, Ordering::Relaxed);
        {
            let mut hits = state
                .hits
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let hit = hits.entry(scenario.clone()).or_insert(0);
            *hit += 1;
        }
        if scenario.starts_with("thinking_signature_") {
            let authorization = headers
                .get(axum::http::header::AUTHORIZATION)
                .and_then(|value| value.to_str().ok())
                .map(str::to_string);
            state
                .signature_requests
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .entry(scenario.clone())
                .or_default()
                .push(CapturedSignatureRequest {
                    authorization,
                    body: request.clone().unwrap_or(serde_json::Value::Null),
                });
        }

        match scenario.as_str() {
            "provider_header_timeout" => {
                tokio::time::sleep(std::time::Duration::from_millis(1_500)).await;
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({"message": secret_marker})),
                )
                    .into_response();
            }
            "provider_error_content_length_over_limit" => {
                let mut response_body = secret_marker.into_bytes();
                response_body.resize(PROVIDER_DIAGNOSTIC_BODY_MAX_BYTES + 1, b'x');
                return axum::response::Response::builder()
                    .status(StatusCode::INTERNAL_SERVER_ERROR)
                    .header(axum::http::header::CONTENT_TYPE, "application/json")
                    .header(
                        axum::http::header::CONTENT_LENGTH,
                        response_body.len().to_string(),
                    )
                    .body(axum::body::Body::from(response_body))
                    .expect("declared over-limit provider response");
            }
            "provider_error_chunked_over_limit" => {
                let first = Bytes::from(secret_marker.into_bytes());
                let chunks = futures::stream::once(async move { Ok::<_, std::io::Error>(first) })
                    .chain(futures::stream::iter((0..129).map(|_| {
                        Ok::<_, std::io::Error>(Bytes::from(vec![b'x'; 8 * 1024]))
                    })))
                    .chain(futures::stream::pending());
                return axum::response::Response::builder()
                    .status(StatusCode::INTERNAL_SERVER_ERROR)
                    .header(axum::http::header::CONTENT_TYPE, "application/json")
                    .body(axum::body::Body::from_stream(chunks))
                    .expect("chunked over-limit provider response");
            }
            "provider_body_timeout" => {
                let chunks = futures::stream::once(async move {
                    Ok::<_, std::io::Error>(Bytes::from(secret_marker.into_bytes()))
                })
                .chain(futures::stream::pending());
                return axum::response::Response::builder()
                    .status(StatusCode::INTERNAL_SERVER_ERROR)
                    .header(axum::http::header::CONTENT_TYPE, "application/json")
                    .body(axum::body::Body::from_stream(chunks))
                    .expect("stalled provider response");
            }
            "provider_body_disconnect" => {
                let first = Bytes::from(secret_marker.into_bytes());
                let chunks = futures::stream::once(async move { Ok::<_, std::io::Error>(first) })
                    .chain(futures::stream::once(async {
                        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                        Err(std::io::Error::new(
                            std::io::ErrorKind::ConnectionReset,
                            "controlled provider disconnect",
                        ))
                    }));
                return axum::response::Response::builder()
                    .status(StatusCode::INTERNAL_SERVER_ERROR)
                    .header(axum::http::header::CONTENT_TYPE, "application/json")
                    .body(axum::body::Body::from_stream(chunks))
                    .expect("disconnecting provider response");
            }
            "provider_malformed_utf8" => {
                let mut response_body = secret_marker.into_bytes();
                response_body.push(0xff);
                return axum::response::Response::builder()
                    .status(StatusCode::INTERNAL_SERVER_ERROR)
                    .header(axum::http::header::CONTENT_TYPE, "application/json")
                    .body(axum::body::Body::from(response_body))
                    .expect("malformed UTF-8 provider response");
            }
            "provider_200_invalid_json_error" => {
                return (
                    StatusCode::OK,
                    Json(serde_json::json!({
                        "type": "invalid_request_error",
                        "message": secret_marker
                    })),
                )
                    .into_response();
            }
            "provider_200_throttle_json_error" => {
                return (
                    StatusCode::OK,
                    Json(serde_json::json!({
                        "__type": "ThrottlingException",
                        "message": secret_marker
                    })),
                )
                    .into_response();
            }
            "provider_200_server_json_error" => {
                return (
                    StatusCode::OK,
                    Json(serde_json::json!({
                        "__type": "ServiceUnavailableException",
                        "message": secret_marker
                    })),
                )
                    .into_response();
            }
            "provider_200_timeout_json_error" => {
                return (
                    StatusCode::OK,
                    Json(serde_json::json!({
                        "code": "RequestTimeoutException",
                        "message": secret_marker
                    })),
                )
                    .into_response();
            }
            "provider_200_unknown_json_error" => {
                return (
                    StatusCode::OK,
                    Json(serde_json::json!({
                        "type": "NovelPrivateException",
                        "message": secret_marker
                    })),
                )
                    .into_response();
            }
            "provider_200_non_eventstream" => {
                return (
                    StatusCode::OK,
                    [(axum::http::header::CONTENT_TYPE, "text/plain")],
                    secret_marker,
                )
                    .into_response();
            }
            "provider_eventstream_headers" => {
                return (
                    StatusCode::OK,
                    [(
                        axum::http::header::CONTENT_TYPE,
                        "application/vnd.amazon.eventstream",
                    )],
                    Vec::<u8>::new(),
                )
                    .into_response();
            }
            "provider_json_headers" => {
                return (
                    StatusCode::OK,
                    [(axum::http::header::CONTENT_TYPE, "application/json")],
                    Vec::<u8>::new(),
                )
                    .into_response();
            }
            "provider_eventstream_json_exception" => {
                return (
                    StatusCode::OK,
                    [(
                        axum::http::header::CONTENT_TYPE,
                        "application/vnd.amazon.eventstream",
                    )],
                    serde_json::json!({
                        "__type": "ThrottlingException",
                        "message": secret_marker
                    })
                    .to_string(),
                )
                    .into_response();
            }
            "thinking_signature_root_success" | "thinking_signature_nested_success"
                if !has_history_reasoning_content =>
            {
                return (
                    StatusCode::OK,
                    [(
                        axum::http::header::CONTENT_TYPE,
                        "application/vnd.amazon.eventstream",
                    )],
                    Vec::<u8>::new(),
                )
                    .into_response();
            }
            "thinking_signature_json_header_stream_success" if !has_history_reasoning_content => {
                let first = Bytes::from_static(b"\0\0\0\x10json-labeled-eventstream");
                let chunks = futures::stream::once(async move { Ok::<_, std::io::Error>(first) })
                    .chain(futures::stream::pending());
                return axum::response::Response::builder()
                    .status(StatusCode::OK)
                    .header(axum::http::header::CONTENT_TYPE, "application/json")
                    .body(axum::body::Body::from_stream(chunks))
                    .expect("json-labeled signature retry eventstream response");
            }
            "thinking_signature_malformed_success" if !has_history_reasoning_content => {
                return (
                    StatusCode::OK,
                    [(
                        axum::http::header::CONTENT_TYPE,
                        "application/vnd.amazon.eventstream",
                    )],
                    Vec::<u8>::new(),
                )
                    .into_response();
            }
            "thinking_signature_unexpected_second" if !has_history_reasoning_content => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({"message": secret_marker})),
                )
                    .into_response();
            }
            "thinking_signature_rate_limited_second" if !has_history_reasoning_content => {
                return (
                    StatusCode::TOO_MANY_REQUESTS,
                    Json(serde_json::json!({"message": secret_marker})),
                )
                    .into_response();
            }
            // 每轮 3 次请求：带 reasoning → 签名错误；同账号去 reasoning 重试 → 容量不足；
            // 换号后（仍是去 reasoning 的请求体）→ 成功。
            "thinking_signature_quota_then_switch"
                if !has_history_reasoning_content && state.scenario_hits(&scenario) % 3 == 2 =>
            {
                return (StatusCode::PAYMENT_REQUIRED,
                    Json(serde_json::json!({"error":{"code":"kiro:monthly_request_count","type":"insufficient_quota"}}))
                ).into_response();
            }
            "thinking_signature_model_unavailable_then_switch"
                if !has_history_reasoning_content && state.scenario_hits(&scenario) % 3 == 2 =>
            {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({
                        "message": "Encountered unexpectedly high load when processing the request, please try again.",
                        "reason": "MODEL_TEMPORARILY_UNAVAILABLE"
                    })),
                )
                    .into_response();
            }
            "thinking_signature_model_unavailable_then_switch"
            | "thinking_signature_quota_then_switch"
                if !has_history_reasoning_content =>
            {
                return (
                    StatusCode::OK,
                    [(
                        axum::http::header::CONTENT_TYPE,
                        "application/vnd.amazon.eventstream",
                    )],
                    Vec::<u8>::new(),
                )
                    .into_response();
            }
            "thinking_signature_too_long_second"
                if !has_history_reasoning_content && state.scenario_hits(&scenario) == 2 =>
            {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({
                        "message": "Input is too long.",
                        "reason": "CONTENT_LENGTH_EXCEEDS_THRESHOLD"
                    })),
                )
                    .into_response();
            }
            "thinking_signature_too_long_second" if !has_history_reasoning_content => {
                return (
                    StatusCode::OK,
                    [(
                        axum::http::header::CONTENT_TYPE,
                        "application/vnd.amazon.eventstream",
                    )],
                    Vec::<u8>::new(),
                )
                    .into_response();
            }
            "thinking_signature_read_failure" if !has_history_reasoning_content => {
                let first = Bytes::from_static(b"{\"message\":\"");
                let chunks = futures::stream::once(async move { Ok::<_, std::io::Error>(first) })
                    .chain(futures::stream::once(async {
                        Err(std::io::Error::new(
                            std::io::ErrorKind::ConnectionReset,
                            "controlled thinking signature retry body disconnect",
                        ))
                    }));
                return axum::response::Response::builder()
                    .status(StatusCode::INTERNAL_SERVER_ERROR)
                    .header(axum::http::header::CONTENT_TYPE, "application/json")
                    .body(axum::body::Body::from_stream(chunks))
                    .expect("disconnecting signature retry response");
            }
            _ => {}
        }

        let response = match scenario.as_str() {
            "model_unavailable" | "model_unavailable_404" => serde_json::json!({
                "message": "The requested model is not available for this endpoint.",
                "reason": "MODEL_UNAVAILABLE"
            }),
            "invalid_model" => serde_json::json!({
                "message": "Invalid model ID. Please select a different model to continue.",
                "reason": "INVALID_MODEL_ID"
            }),
            "invalid_model_404" => serde_json::json!({
                "message": "Invalid model ID. Please select a different model to continue.",
                "reason": "INVALID_MODEL_ID"
            }),
            "image_empty" => serde_json::json!({
                "message": "Image data cannot be empty.",
                "reason": "REQUEST_BODY_INVALID"
            }),
            "image_format_unsupported" => serde_json::json!({
                "message": "Bedrock could not process image.",
                "reason": "IMAGE_FORMAT_UNSUPPORTED"
            }),
            "generic_body_invalid" => serde_json::json!({
                "message": "A required request field is missing.",
                "reason": "REQUEST_BODY_INVALID"
            }),
            "malformed" => serde_json::json!({
                "message": "The request body is improperly formed"
            }),
            "invalid_tool" => serde_json::json!({
                "message": "Invalid tool use format.",
                "reason": "REQUEST_BODY_INVALID"
            }),
            "invalid_tool_schema" => serde_json::json!({
                "message": "tools.26.custom.input_schema is invalid.",
                "reason": "TOOL_SCHEMA_INVALID"
            }),
            "invalid_tool_prompt_retry_disabled" => serde_json::json!({
                "message": "Invalid tool use format.",
                "reason": "REQUEST_BODY_INVALID"
            }),
            "thinking_signature_malformed_success" => serde_json::json!({
                "message": "Improperly formed request.",
                "reason": null
            }),
            "thinking_signature_root_success"
            | "thinking_signature_json_header_stream_success"
            | "thinking_signature_repeat"
            | "thinking_signature_unexpected_second"
            | "thinking_signature_rate_limited_second"
            | "thinking_signature_model_unavailable_then_switch"
            | "thinking_signature_quota_then_switch"
            | "thinking_signature_too_long_second"
            | "thinking_signature_read_failure"
            | "thinking_signature_root_without_builder" => serde_json::json!({
                "message": "Historical reasoning signature is no longer valid.",
                "reason": "THINKING_SIGNATURE_INVALID"
            }),
            "thinking_signature_nested_success" | "thinking_signature_nested_repeat" => {
                serde_json::json!({
                    "error": {"reason": "THINKING_SIGNATURE_INVALID"}
                })
            }
            "thinking_signature_message_only" => serde_json::json!({
                "message": "THINKING_SIGNATURE_INVALID",
                "reason": "REQUEST_BODY_INVALID"
            }),
            "thinking_signature_code_only" => serde_json::json!({
                "code": "THINKING_SIGNATURE_INVALID"
            }),
            "thinking_signature_lowercase" => serde_json::json!({
                "reason": "thinking_signature_invalid"
            }),
            "thinking_signature_substring" => serde_json::json!({
                "reason": "PREFIX_THINKING_SIGNATURE_INVALID_SUFFIX"
            }),
            "thinking_signature_wrong_status" => serde_json::json!({
                "reason": "THINKING_SIGNATURE_INVALID"
            }),
            "non_model_endpoint_unavailable" => serde_json::json!({
                "message": "The requested feature is not available for this endpoint."
            }),
            "provider_status_400"
            | "provider_status_401"
            | "provider_status_403"
            | "provider_status_408"
            | "provider_status_429"
            | "provider_status_500"
            | "provider_status_503" => serde_json::json!({
                "message": secret_marker,
                "private": secret_marker
            }),
            _ => serde_json::json!({"message": "Bad request"}),
        };
        let response = match scenario.as_str() {
            "tool_mismatch_500" => serde_json::json!({
                "message": "Tool use and tool result do not match",
                "reason": "TOOL_USE_RESULT_MISMATCH"
            }),
            "tool_schema_invalid_nested_500" => serde_json::json!({
                "error": {
                    "message": "tools.3.custom.input_schema is invalid",
                    "reason": "TOOL_SCHEMA_INVALID"
                }
            }),
            "expected_tool_result_text_500" => serde_json::json!({
                "message": "Expected toolResult blocks at messages.3.content for the following Ids: tooluse_abc"
            }),
            // Mentions the reason only inside free text: must stay a retryable 5xx.
            "tool_reason_in_free_text_500" => serde_json::json!({
                "message": "internal error while checking TOOL_USE_RESULT_MISMATCH rules"
            }),
            "gateway_timeout_524" => serde_json::json!({
                "message": "error code: 524"
            }),
            "gateway_timeout_page_502" => serde_json::json!({
                "message": "A timeout occurred. Error code 524."
            }),
            "image_count_exceeded" => serde_json::json!({
                "message": "too many inline media segments: 123 exceeds limit 100",
                "reason": "IMAGE_COUNT_EXCEEDED"
            }),
            _ => response,
        };
        let status = match scenario.as_str() {
            "rescue_server_error"
            | "provider_status_500"
            | "tool_mismatch_500"
            | "tool_schema_invalid_nested_500"
            | "expected_tool_result_text_500"
            | "tool_reason_in_free_text_500" => StatusCode::INTERNAL_SERVER_ERROR,
            "provider_status_503" => StatusCode::SERVICE_UNAVAILABLE,
            "gateway_timeout_524" => StatusCode::from_u16(524).expect("524 is a valid status"),
            "gateway_timeout_page_502" => StatusCode::BAD_GATEWAY,
            "invalid_model_404" | "model_unavailable_404" => StatusCode::NOT_FOUND,
            "provider_status_401" => StatusCode::UNAUTHORIZED,
            "provider_status_403" => StatusCode::FORBIDDEN,
            "provider_status_408" => StatusCode::REQUEST_TIMEOUT,
            "provider_status_429" => StatusCode::TOO_MANY_REQUESTS,
            "thinking_signature_wrong_status" => StatusCode::UNPROCESSABLE_ENTITY,
            _ => StatusCode::BAD_REQUEST,
        };
        (status, Json(response)).into_response()
    }

    async fn fake_mcp_server_error(
        State(state): State<FakeBadRequestState>,
        headers: AxumHeaderMap,
        body: Bytes,
    ) -> axum::response::Response {
        state.mcp_hits.fetch_add(1, Ordering::Relaxed);
        let request_body = serde_json::from_slice::<serde_json::Value>(&body).ok();
        let scenario = request_body
            .as_ref()
            .and_then(|value| value.get("testScenario"))
            .and_then(serde_json::Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| {
                if request_body
                    .as_ref()
                    .and_then(|value| value.pointer("/params/arguments/query"))
                    .and_then(serde_json::Value::as_str)
                    == Some("builder-profile-required")
                {
                    "mcp_builder_profile_required".to_string()
                } else {
                    "default".to_string()
                }
            });
        state
            .mcp_requests
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(CapturedMcpRequest {
                authorization: headers
                    .get("authorization")
                    .and_then(|value| value.to_str().ok())
                    .map(str::to_string),
                profile_arn: headers
                    .get("x-amzn-kiro-profile-arn")
                    .and_then(|value| value.to_str().ok())
                    .map(str::to_string),
                content_type: headers
                    .get("content-type")
                    .and_then(|value| value.to_str().ok())
                    .map(str::to_string),
                body: request_body.clone().unwrap_or(serde_json::Value::Null),
            });
        let host = headers
            .get("host")
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default();
        match scenario.as_str() {
            "mcp_region_fallback" if host.contains("eu-central-1") => (
                StatusCode::OK,
                Json(serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": "x",
                    "result": {"content": [], "isError": false}
                })),
            )
                .into_response(),
            "mcp_region_fallback" => (
                StatusCode::BAD_GATEWAY,
                Json(serde_json::json!({"message": "upstream gateway failure"})),
            )
                .into_response(),
            "mcp_endpoint_gateway" if host.starts_with("runtime.") => (
                StatusCode::OK,
                Json(serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": "x",
                    "result": {"content": [], "isError": false}
                })),
            )
                .into_response(),
            "mcp_endpoint_gateway" => (
                StatusCode::BAD_GATEWAY,
                Json(serde_json::json!({"message": "upstream gateway failure"})),
            )
                .into_response(),
            "mcp_success_header" => (
                StatusCode::OK,
                Json(serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": "x",
                    "result": {
                        "content": [{
                            "type": "text",
                            "text": "{\"results\":[],\"totalResults\":0}"
                        }],
                        "isError": false
                    }
                })),
            )
                .into_response(),
            "mcp_builder_profile_required"
                if headers
                    .get("x-amzn-kiro-profile-arn")
                    .and_then(|value| value.to_str().ok())
                    == Some(crate::kiro::protocol::KIRO_BUILDER_ID_PLACEHOLDER_ARN) =>
            {
                (
                    StatusCode::OK,
                    Json(serde_json::json!({
                        "jsonrpc": "2.0",
                        "id": request_body
                            .as_ref()
                            .and_then(|value| value.get("id"))
                            .cloned()
                            .unwrap_or(serde_json::Value::Null),
                        "result": {
                            "content": [{
                                "type": "text",
                                "text": "{\"results\":[],\"totalResults\":0}"
                            }],
                            "isError": false
                        }
                    })),
                )
                    .into_response()
            }
            "mcp_builder_profile_required" => (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"message": "profileArn is required for this request."})),
            )
                .into_response(),
            "mcp_invalid_request_400" => (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({
                    "error": {
                        "code": "invalid_tool_input",
                        "message": "query format is rejected",
                        "reason": "invalid_query"
                    }
                })),
            )
                .into_response(),
            "mcp_error_content_length_over_limit" => axum::response::Response::builder()
                .status(StatusCode::INTERNAL_SERVER_ERROR)
                .header(
                    axum::http::header::CONTENT_LENGTH,
                    (PROVIDER_DIAGNOSTIC_BODY_MAX_BYTES + 1).to_string(),
                )
                .body(axum::body::Body::from(vec![
                    b'x';
                    PROVIDER_DIAGNOSTIC_BODY_MAX_BYTES
                        + 1
                ]))
                .expect("declared over-limit MCP error response"),
            "mcp_error_chunked_over_limit" => {
                let chunks =
                    futures::stream::iter((0..129).map(|_| {
                        Ok::<_, std::convert::Infallible>(Bytes::from(vec![b'x'; 8 * 1024]))
                    }))
                    .chain(futures::stream::pending());
                axum::response::Response::builder()
                    .status(StatusCode::INTERNAL_SERVER_ERROR)
                    .body(axum::body::Body::from_stream(chunks))
                    .expect("chunked over-limit MCP error response")
            }
            "mcp_misleading_500" => (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({
                    "message": "misleading private body says 429 timeout 400"
                })),
            )
                .into_response(),
            "mcp_auth_failure" => (
                StatusCode::FORBIDDEN,
                Json(serde_json::json!({
                    "message": "The bearer token included in the request is invalid"
                })),
            )
                .into_response(),
            _ => (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"message": "controlled MCP failure"})),
            )
                .into_response(),
        }
    }

    async fn fake_oauth_refresh(
        State(state): State<FakeBadRequestState>,
        _body: Bytes,
    ) -> (StatusCode, Json<serde_json::Value>) {
        state.oauth_refresh_hits.fetch_add(1, Ordering::Relaxed);
        (
            StatusCode::OK,
            Json(serde_json::json!({
                "access_token": "unexpected-refreshed-access-token",
                "expires_in": 3600
            })),
        )
    }

    async fn fake_model_discovery_failure(
        State(state): State<FakeBadRequestState>,
        Query(query): Query<HashMap<String, String>>,
        headers: AxumHeaderMap,
    ) -> axum::response::Response {
        let token = headers
            .get("Authorization")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.strip_prefix("Bearer "))
            .unwrap_or_default();
        let scenario = if token.starts_with("pagination-success") {
            "model_discovery_pagination_success"
        } else if token.starts_with("pagination-cycle") {
            "model_discovery_pagination_cycle"
        } else if token.starts_with("pagination-endless") {
            "model_discovery_pagination_endless"
        } else if token.starts_with("models-region-fallback") {
            "model_discovery_region_fallback"
        } else {
            "model_discovery_failure"
        };
        state.total_hits.fetch_add(1, Ordering::Relaxed);
        *state
            .hits
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .entry(scenario.to_string())
            .or_insert(0) += 1;

        if token.starts_with("models-endpoint-fallback") {
            *state
                .hits
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .entry("model_discovery_endpoint_fallback".to_string())
                .or_insert(0) += 1;
            if headers
                .get("host")
                .and_then(|value| value.to_str().ok())
                .is_some_and(|host| host.starts_with("codewhisperer."))
            {
                return Json(serde_json::json!({
                "models": [{"modelId": "fallback-model"}],
                    "nextToken": null
                }))
                .into_response();
            }
            return (
                StatusCode::BAD_GATEWAY,
                [(axum::http::header::CONTENT_TYPE, "text/plain")],
                "upstream gateway failure",
            )
                .into_response();
        }

        if token.starts_with("models-region-fallback") {
            if headers
                .get("host")
                .and_then(|value| value.to_str().ok())
                .is_some_and(|host| host.contains("eu-central-1"))
            {
                *state
                    .hits
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .entry("model_discovery_region_success".to_string())
                    .or_insert(0) += 1;
                return Json(serde_json::json!({
                    "models": [{"modelId": "region-fallback-model"}],
                    "nextToken": null
                }))
                .into_response();
            }
            return (
                StatusCode::BAD_GATEWAY,
                [(axum::http::header::CONTENT_TYPE, "text/plain")],
                "upstream gateway failure",
            )
                .into_response();
        }

        if scenario == "model_discovery_pagination_success" {
            let page = query
                .get("nextToken")
                .and_then(|token| token.strip_prefix("success-page-"))
                .and_then(|page| page.parse::<usize>().ok())
                .unwrap_or(0);
            let next_token = (page < 2).then(|| format!("success-page-{}", page + 1));
            return Json(serde_json::json!({
                "models": [{"modelId": format!("success-model-{page}")}],
                "nextToken": next_token,
            }))
            .into_response();
        }
        if scenario == "model_discovery_pagination_cycle" {
            return Json(serde_json::json!({
                "models": [{"modelId": "cycle-model"}],
                "nextToken": "cycle-token",
            }))
            .into_response();
        }
        if scenario == "model_discovery_pagination_endless" {
            let page = query
                .get("nextToken")
                .and_then(|token| token.strip_prefix("endless-page-"))
                .and_then(|page| page.parse::<usize>().ok())
                .unwrap_or(0);
            return Json(serde_json::json!({
                "models": [{"modelId": format!("endless-model-{page}")}],
                "nextToken": format!("endless-page-{}", page + 1),
            }))
            .into_response();
        }

        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({
                "message": state
                    .auxiliary_marker()
                    .unwrap_or_else(|| "controlled model discovery failure".to_string())
            })),
        )
            .into_response()
    }

    async fn fake_profile_discovery_success(
        State(state): State<FakeBadRequestState>,
        headers: AxumHeaderMap,
    ) -> (StatusCode, Json<serde_json::Value>) {
        const SCENARIO: &str = "profile_discovery_success";
        let token = headers
            .get("Authorization")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.strip_prefix("Bearer "))
            .unwrap_or("missing-token")
            .to_string();
        let host = headers
            .get("host")
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_string();
        state.total_hits.fetch_add(1, Ordering::Relaxed);
        *state
            .profile_route_hits
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .entry(format!("{token}|{host}"))
            .or_insert(0) += 1;
        let token_hit = {
            let mut hits = state
                .hits
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *hits.entry(SCENARIO.to_string()).or_insert(0) += 1;
            let token_hits = hits.entry(format!("profile_token:{token}")).or_insert(0);
            *token_hits += 1;
            *token_hits
        };
        let active = state.profile_active.fetch_add(1, Ordering::SeqCst) + 1;
        state.profile_max_active.fetch_max(active, Ordering::SeqCst);
        let _active_guard = FakeProfileActiveGuard(state.profile_active.clone());
        let delay_ms = if token.contains("very-slow") {
            100
        } else if token.contains("slow") {
            20
        } else {
            2
        };
        tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;

        if token.starts_with("builder-id-") {
            return (
                StatusCode::FORBIDDEN,
                Json(serde_json::json!({
                "message": "User is not authorized to access this feature."
                   })),
            );
        }
        if token.starts_with("forbidden-") {
            return (
                StatusCode::FORBIDDEN,
                Json(serde_json::json!({
                    "message": state
                        .auxiliary_marker()
                        .unwrap_or_else(|| "controlled 403".to_string())
                })),
            );
        }
        if token.starts_with("server-error-") || (token.starts_with("recover-") && token_hit == 1) {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"message": "controlled 500"})),
            );
        }
        if token.starts_with("empty-") {
            return (StatusCode::OK, Json(serde_json::json!({"profiles": []})));
        }
        if token.starts_with("region-profile-") {
            if host == "codewhisperer.eu-central-1.amazonaws.com" {
                return (
                    StatusCode::OK,
                    Json(serde_json::json!({
                        "profiles": [{
                            "arn": "arn:aws:codewhisperer:eu-central-1:123456789012:profile/REGION_FALLBACK"
                        }]
                    })),
                );
            }
            return (
                StatusCode::BAD_GATEWAY,
                Json(serde_json::json!({"message": "controlled regional gateway failure"})),
            );
        }
        let profile_region = if token.starts_with("region-shift-") {
            "eu-central-1"
        } else {
            "us-east-1"
        };
        (
            StatusCode::OK,
            Json(serde_json::json!({
                "profiles": [{
                    "arn": format!("arn:aws:codewhisperer:{profile_region}:123456789012:profile/FAKE")
                }]
            })),
        )
    }

    fn fake_bad_request_credentials(pool_size: usize) -> Vec<KiroCredentials> {
        (1..=pool_size)
            .map(|id| KiroCredentials {
                id: Some(id as u64),
                access_token: Some(format!("fake-token-{id}")),
                expires_at: Some((Utc::now() + Duration::hours(1)).to_rfc3339()),
                auth_method: Some("social".to_string()),
                ..Default::default()
            })
            .collect()
    }

    fn fake_external_idp_credential(id: u64, token: &str) -> KiroCredentials {
        KiroCredentials {
            id: Some(id),
            access_token: Some(token.to_string()),
            refresh_token: Some(format!("refresh-{token}-{}", "x".repeat(256))),
            expires_at: Some((Utc::now() + Duration::hours(1)).to_rfc3339()),
            auth_method: Some("external_idp".to_string()),
            client_id: Some("fake-client".to_string()),
            token_endpoint: Some("http://127.0.0.1/unused".to_string()),
            ..Default::default()
        }
    }

    fn fake_final_attempt_provider(base_url: &str, token: &str) -> KiroProvider {
        let mut credential = fake_external_idp_credential(1, token);
        credential.profile_arn =
            Some("arn:aws:codewhisperer:us-east-1:123456789012:profile/FINAL_ATTEMPT".to_string());
        credential.token_endpoint = Some(format!("{base_url}/oauth-refresh"));

        let mut config = Config::default();
        config.kiro_upstream_base_url = Some(base_url.to_string());
        config.kiro_upstream_response_timeout_secs = 2;
        config.credential_retry_max_attempts = 1;
        let manager = Arc::new(
            MultiTokenManager::new(config, vec![credential], None, None, false)
                .expect("final-attempt fixture token manager"),
        );
        let mut endpoints: HashMap<String, Arc<dyn KiroEndpoint>> = HashMap::new();
        endpoints.insert("ide".to_string(), Arc::new(IdeEndpoint));
        KiroProvider::with_proxy(manager, direct_proxy(), endpoints, "ide".to_string())
    }

    #[tokio::test(flavor = "current_thread")]
    async fn automatic_auth_recovery_auxiliary_admission_is_provider_health_neutral_for_five_rounds()
     {
        for round in 1..=5 {
            let marker = format!("provider-auto-recovery-private-{round}");
            let (provider, manager) = fake_profile_provider(
                "http://127.0.0.1:1",
                vec![fake_external_idp_credential(1, &marker)],
                None,
            );
            let ctx = manager
                .acquire_context_for_credential(1)
                .await
                .expect("non-expired provider recovery context");
            let budget = Arc::new(AuxiliaryAttemptBudget::new(1));
            budget
                .reserve(AuxiliaryAttemptKind::ProfileDiscovery)
                .expect("consume provider request auxiliary budget");
            let mut excluded_ids = HashSet::new();
            let mut recovered_ids = HashSet::new();
            let mut automatic_recovery_allowed = true;

            let decision = provider
                .handle_credential_auth_failure(
                    "provider-test",
                    reqwest::StatusCode::FORBIDDEN,
                    r#"{"message":"The bearer token included in the request is invalid"}"#,
                    "provider_test_auth_error",
                    &ctx,
                    &IdeEndpoint,
                    "#1",
                    None,
                    None,
                    "1.4.121",
                    budget.clone(),
                    &mut excluded_ids,
                    &mut recovered_ids,
                    &mut automatic_recovery_allowed,
                    true,
                )
                .await
                .expect("auxiliary admission failure remains a routing decision");

            assert_eq!(
                decision,
                CredentialAuthFailureDecision::Retry {
                    excluded_current: true
                },
                "round {round}"
            );
            assert_eq!(excluded_ids, HashSet::from([1]), "round {round}");
            assert_eq!(recovered_ids, HashSet::from([1]), "round {round}");
            assert!(!automatic_recovery_allowed, "round {round}");
            assert_eq!(budget.snapshot().token_refresh_attempts, 0, "round {round}");
            let snapshot = manager.snapshot();
            assert_eq!(snapshot.entries[0].failure_count, 0, "round {round}");
            assert_eq!(
                snapshot.entries[0].refresh_failure_count, 0,
                "round {round}"
            );
            assert!(!snapshot.entries[0].cooled_down, "round {round}");
            assert!(!snapshot.entries[0].disabled, "round {round}");
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn api_and_mcp_final_attempt_fixtures_do_not_start_oauth_refresh_for_five_rounds() {
        const API_SCENARIO: &str = "provider_status_403";
        let server = FakeBadRequestServer::start().await;
        for round in 1..=5 {
            let api_provider = fake_final_attempt_provider(
                &server.base_url,
                &format!("api-final-attempt-{round}"),
            );
            let api_budget = Arc::new(InferenceAttemptBudget::with_auxiliary_max_attempts(4, 4));
            let api_hits_before = server.state.scenario_hits(API_SCENARIO);
            let oauth_hits_before = server.state.oauth_refresh_hits();
            api_provider
                .call_api_with_context_with_request_id_and_attempt_budget(
                    &serde_json::json!({
                        "testScenario": API_SCENARIO,
                        "secretMarker": "The bearer token included in the request is invalid",
                        "conversationState": {
                            "conversationId": format!("api-final-attempt-{round}"),
                            "currentMessage": {
                                "userInputMessage": {
                                    "content": "test",
                                    "modelId": "claude-sonnet-4"
                                }
                            }
                        }
                    })
                    .to_string(),
                    Some("req-api-final-attempt"),
                    AcquireMode::WaitForCapacity,
                    1,
                    Some("claude-sonnet-4"),
                    api_budget.clone(),
                    false,
                )
                .await
                .err()
                .expect("controlled API final attempt must return 403");
            assert_eq!(
                server.state.scenario_hits(API_SCENARIO) - api_hits_before,
                1,
                "API round {round}: exactly one inference send"
            );
            assert_eq!(api_budget.snapshot().consumed, 1, "API round {round}");
            let api_auxiliary = api_budget.auxiliary_snapshot();
            assert_eq!(api_auxiliary.max_attempts, 4, "API round {round}");
            assert_eq!(api_auxiliary.consumed, 0, "API round {round}");
            assert_eq!(
                api_auxiliary.token_refresh_attempts, 0,
                "API round {round}: final attempt cannot spend refresh budget"
            );
            assert_eq!(
                server.state.oauth_refresh_hits(),
                oauth_hits_before,
                "API round {round}: final attempt cannot send OAuth refresh"
            );

            let mcp_provider = fake_final_attempt_provider(
                &server.base_url,
                &format!("mcp-final-attempt-{round}"),
            );
            let mcp_budget = Arc::new(InferenceAttemptBudget::with_auxiliary_max_attempts(4, 4));
            let mcp_hits_before = server.state.mcp_hits.load(Ordering::Relaxed);
            let oauth_hits_before = server.state.oauth_refresh_hits();
            mcp_provider
                .call_mcp(
                    &serde_json::json!({
                        "testScenario": "mcp_auth_failure",
                        "jsonrpc": "2.0",
                        "id": format!("mcp-final-attempt-{round}")
                    })
                    .to_string(),
                    mcp_budget.clone(),
                )
                .await
                .err()
                .expect("controlled MCP final attempt must return 403");
            assert_eq!(
                server.state.mcp_hits.load(Ordering::Relaxed) - mcp_hits_before,
                1,
                "MCP round {round}: exactly one inference send"
            );
            assert_eq!(mcp_budget.snapshot().consumed, 1, "MCP round {round}");
            let mcp_auxiliary = mcp_budget.auxiliary_snapshot();
            assert_eq!(mcp_auxiliary.max_attempts, 4, "MCP round {round}");
            assert_eq!(mcp_auxiliary.consumed, 0, "MCP round {round}");
            assert_eq!(
                mcp_auxiliary.token_refresh_attempts, 0,
                "MCP round {round}: final attempt cannot spend refresh budget"
            );
            assert_eq!(
                server.state.oauth_refresh_hits(),
                oauth_hits_before,
                "MCP round {round}: final attempt cannot send OAuth refresh"
            );
        }
        assert_eq!(server.state.oauth_refresh_hits(), 0);
    }

    fn fake_profile_provider(
        base_url: &str,
        credentials: Vec<KiroCredentials>,
        policy: Option<ProfileArnDiscoveryPolicy>,
    ) -> (Arc<KiroProvider>, Arc<MultiTokenManager>) {
        fake_profile_provider_with_auxiliary_limit(base_url, credentials, policy, None)
    }

    fn fake_profile_provider_with_auxiliary_limit(
        base_url: &str,
        credentials: Vec<KiroCredentials>,
        policy: Option<ProfileArnDiscoveryPolicy>,
        auxiliary_limit: Option<u32>,
    ) -> (Arc<KiroProvider>, Arc<MultiTokenManager>) {
        let mut config = Config::default();
        config.kiro_upstream_base_url = Some(base_url.to_string());
        config.kiro_upstream_response_timeout_secs = 2;
        if let Some(auxiliary_limit) = auxiliary_limit {
            config.auxiliary_upstream_max_concurrent_requests = auxiliary_limit;
        }
        let manager = Arc::new(
            MultiTokenManager::new(config, credentials, None, None, false)
                .expect("fake profile discovery token manager"),
        );
        let mut endpoints: HashMap<String, Arc<dyn KiroEndpoint>> = HashMap::new();
        endpoints.insert("ide".to_string(), Arc::new(IdeEndpoint));
        let mut provider = KiroProvider::with_proxy(
            manager.clone(),
            direct_proxy(),
            endpoints,
            "ide".to_string(),
        );
        if let Some(policy) = policy {
            provider.profile_arn_discovery_policy = policy;
        }
        (Arc::new(provider), manager)
    }

    pub(super) fn fake_model_discovery_provider(
        base_url: &str,
        tokens: impl IntoIterator<Item = String>,
    ) -> Arc<KiroProvider> {
        let credentials = tokens
            .into_iter()
            .enumerate()
            .map(|(index, token)| KiroCredentials {
                id: Some(index as u64 + 1),
                access_token: Some(token),
                expires_at: Some((Utc::now() + Duration::hours(1)).to_rfc3339()),
                auth_method: Some("social".to_string()),
                profile_arn: Some(
                    "arn:aws:codewhisperer:us-east-1:123456789012:profile/MODELTEST".to_string(),
                ),
                ..Default::default()
            })
            .collect();
        let mut config = Config::default();
        config.kiro_upstream_base_url = Some(base_url.to_string());
        config.kiro_upstream_response_timeout_secs = 2;
        let manager = Arc::new(
            MultiTokenManager::new(config, credentials, None, None, false)
                .expect("fake model discovery token manager"),
        );
        let mut endpoints: HashMap<String, Arc<dyn KiroEndpoint>> = HashMap::new();
        endpoints.insert("ide".to_string(), Arc::new(IdeEndpoint));
        Arc::new(KiroProvider::with_proxy(
            manager,
            direct_proxy(),
            endpoints,
            "ide".to_string(),
        ))
    }

    #[derive(Clone)]
    struct ModelAccessReviewStormState {
        hits: Arc<AtomicUsize>,
        active: Arc<AtomicUsize>,
        max_active: Arc<AtomicUsize>,
        fail: Arc<std::sync::atomic::AtomicBool>,
        release: Arc<tokio::sync::Semaphore>,
    }

    impl Default for ModelAccessReviewStormState {
        fn default() -> Self {
            Self {
                hits: Arc::new(AtomicUsize::new(0)),
                active: Arc::new(AtomicUsize::new(0)),
                max_active: Arc::new(AtomicUsize::new(0)),
                fail: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                release: Arc::new(tokio::sync::Semaphore::new(0)),
            }
        }
    }

    async fn model_access_review_storm_response(
        State(state): State<ModelAccessReviewStormState>,
        Query(query): Query<HashMap<String, String>>,
    ) -> axum::response::Response {
        state.hits.fetch_add(1, Ordering::SeqCst);
        let active = state.active.fetch_add(1, Ordering::SeqCst) + 1;
        state.max_active.fetch_max(active, Ordering::SeqCst);
        state.release.acquire().await.unwrap().forget();
        state.active.fetch_sub(1, Ordering::SeqCst);
        if state.fail.load(Ordering::SeqCst) {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"message":"controlled catalog query failure"})),
            )
                .into_response();
        }
        let last_page = query.get("nextToken").map(String::as_str) == Some("last-page");
        Json(serde_json::json!({
            "models":[{"modelId":if last_page {"qwen3-coder"} else {"claude-sonnet-5.5"}}],
            "nextToken":(!last_page).then_some("last-page"),
        }))
        .into_response()
    }

    struct ModelAccessReviewStormServer {
        base_url: String,
        state: ModelAccessReviewStormState,
        task: tokio::task::JoinHandle<()>,
    }

    impl ModelAccessReviewStormServer {
        async fn start() -> Self {
            let state = ModelAccessReviewStormState::default();
            let app = Router::new()
                .route(
                    "/ListAvailableModels",
                    get(model_access_review_storm_response),
                )
                .with_state(state.clone());
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base_url = format!("http://{}", listener.local_addr().unwrap());
            let task = tokio::spawn(async move {
                axum::serve(listener, app).await.unwrap();
            });
            Self {
                base_url,
                state,
                task,
            }
        }
    }

    impl Drop for ModelAccessReviewStormServer {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    async fn await_model_access_review_storm_idle(providers: &[Arc<KiroProvider>]) {
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while providers
                .iter()
                .any(|provider| provider.model_access_review_slots.available_permits() != 2)
            {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("all admitted catalog review tasks must complete");
    }

    async fn burst_model_access_reviews(providers: &[Arc<KiroProvider>], id: u64) {
        const TASKS: usize = 128;
        let barrier = Arc::new(tokio::sync::Barrier::new(TASKS + 1));
        let tasks = (0..TASKS)
            .map(|index| {
                let provider = providers[index % providers.len()].clone();
                let barrier = barrier.clone();
                tokio::spawn(async move {
                    barrier.wait().await;
                    provider.token_manager.request_model_access_review(id);
                })
            })
            .collect::<Vec<_>>();
        barrier.wait().await;
        for task in tasks {
            task.await.unwrap();
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn payment_required_reviews_catalog_before_disabling_and_persists_both_tags() {
        use crate::storage::{postgres::PostgresStore, redis_cache::RedisStore};

        let Some(pg_url) = crate::storage::integration_test_url("KIRO_RS_TEST_POSTGRES_URL") else {
            return;
        };
        let Some(redis_url) = crate::storage::integration_test_url("KIRO_RS_TEST_REDIS_URL") else {
            return;
        };
        for (status, models, forced, disable) in [
            (
                StatusCode::PAYMENT_REQUIRED,
                vec!["qwen3-coder"],
                false,
                true,
            ),
            (
                StatusCode::PAYMENT_REQUIRED,
                vec!["claude-sonnet-4.6"],
                false,
                false,
            ),
            (
                StatusCode::PAYMENT_REQUIRED,
                vec!["qwen3-coder"],
                true,
                false,
            ),
            (StatusCode::PAYMENT_REQUIRED, vec!["grok-4.7"], true, true),
            (StatusCode::PAYMENT_REQUIRED, vec![], true, true),
            (StatusCode::FORBIDDEN, vec!["qwen3-coder"], false, true),
            (
                StatusCode::FORBIDDEN,
                vec!["claude-sonnet-4.6"],
                false,
                false,
            ),
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                vec!["grok-4.7"],
                false,
                true,
            ),
        ] {
            let payment = status == StatusCode::PAYMENT_REQUIRED;
            let app = Router::new()
                .route("/generateAssistantResponse", post(move || async move {
                    let error = if payment { serde_json::json!({"code":"payment_required"}) }
                        else { serde_json::json!({"error":{"code":"kiro:model_access_restricted"}}) };
                    (status, Json(error))
                }))
                .route("/ListAvailableModels", get(move || async move {
                    Json(serde_json::json!({"models":models.iter().map(|id| serde_json::json!({"modelId":id})).collect::<Vec<_>>()}))
                }));
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let mut config = Config::default();
            config.kiro_upstream_base_url =
                Some(format!("http://{}", listener.local_addr().unwrap()));
            config.kiro_upstream_region_rotation_enabled = false;
            config.kiro_endpoint_fallback_enabled = false;
            config.credential_retry_max_attempts = 1;
            config.forced_model_mapping.enabled = forced;
            config.forced_model_mapping.default_target = "qwen3-coder".into();
            config.postgres.url = Some(pg_url.clone());
            config.redis.url = Some(redis_url.clone());
            config.redis.key_prefix = format!("kiro_rs:test:payment:{}", uuid::Uuid::new_v4());
            let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            let store = Arc::new(PostgresStore::connect_test(&config).await.unwrap());
            let redis = Arc::new(RedisStore::connect(&config).await.unwrap());
            let mut fixture = fake_bad_request_credentials(1).remove(0);
            fixture.id = None;
            fixture.refresh_token = Some("payment-fixture".into());
            fixture.profile_arn =
                Some("arn:aws:codewhisperer:us-east-1:123456789012:profile/PAYMENT".into());
            fixture.tags = vec!["operator".into()];
            let credential = store.insert_credential(&fixture).await.unwrap();
            let id = credential.id.unwrap();
            let manager = Arc::new(
                MultiTokenManager::new_with_stores(
                    config,
                    vec![credential],
                    None,
                    None,
                    false,
                    Some(store.clone()),
                    Some(redis),
                )
                .unwrap(),
            );
            let endpoints =
                HashMap::from([("ide".into(), Arc::new(IdeEndpoint) as Arc<dyn KiroEndpoint>)]);
            let provider = Arc::new(KiroProvider::with_proxy(
                manager.clone(),
                direct_proxy(),
                endpoints,
                "ide".into(),
            ));
            provider.attach_runtime();
            let body = serde_json::json!({"conversationState": {
                "conversationId":"payment-required-review",
                "currentMessage":{"userInputMessage":{"content":"test","modelId":"claude-sonnet-4"}}
            }})
            .to_string();
            let result = provider
                .call_api_with_context_with_request_id_and_attempt_budget(
                    &body,
                    Some("req-payment"),
                    AcquireMode::WaitForCapacity,
                    1,
                    Some("claude-sonnet-4"),
                    Arc::new(InferenceAttemptBudget::new(1)),
                    false,
                )
                .await;
            assert!(result.is_err());
            await_model_access_review_storm_idle(&[provider]).await;
            task.abort();
            let saved = store.load_credential(id).await.unwrap().unwrap();
            assert!(
                saved.verified_model_catalog.is_some(),
                "{status} must start a catalog review"
            );
            let entry = &manager.snapshot().entries[0];
            assert_eq!(saved.disabled, disable);
            assert_eq!(entry.disabled, disable);
            assert_eq!(entry.tags, saved.tags);
            let runtime = store.load_credential_runtime_state().await.unwrap();
            assert_eq!(
                runtime[&id].disabled_reason.as_deref(),
                disable.then_some("NoClaudeModels")
            );
            if disable && payment {
                assert_eq!(
                    saved.tags,
                    ["operator", "NoClaudeModels", "api_payment_required"]
                );
            } else if disable {
                assert_eq!(saved.tags, ["operator", "NoClaudeModels"]);
            } else {
                assert_eq!(saved.tags, ["operator"]);
            }
            let source: String = sqlx::query_scalar("SELECT detail->>'source' FROM credential_events WHERE credential_id=$1 AND event_type='model_access_review'")
                .bind(id as i64).fetch_one(store.pool()).await.unwrap();
            assert_eq!(
                source,
                if payment {
                    "api_payment_required"
                } else {
                    "model_access_restricted_review"
                }
            );
            store.drop_test_schema().await.unwrap();
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn model_access_review_storm_coalesces_real_redis_claims_and_positive_catalog_cache() {
        use crate::storage::{postgres::PostgresStore, redis_cache::RedisStore};

        let Some(pg_url) = crate::storage::integration_test_url("KIRO_RS_TEST_POSTGRES_URL") else {
            return;
        };
        let Some(redis_url) = crate::storage::integration_test_url("KIRO_RS_TEST_REDIS_URL") else {
            return;
        };
        let server = ModelAccessReviewStormServer::start().await;
        let mut config = Config::default();
        config.postgres.url = Some(pg_url);
        config.postgres.max_connections = 4;
        config.redis.url = Some(redis_url);
        config.redis.key_prefix = format!("kiro_rs:test:catalog-storm:{}", uuid::Uuid::new_v4());
        config.kiro_upstream_base_url = Some(server.base_url.clone());
        config.kiro_upstream_response_timeout_secs = 3;
        config.kiro_upstream_region_rotation_enabled = false;
        config.kiro_endpoint_fallback_enabled = false;
        config.refusal_protection.discovery_timeout_seconds = 5;
        let store = Arc::new(PostgresStore::connect_test(&config).await.unwrap());
        let redis = Arc::new(RedisStore::connect(&config).await.unwrap());
        let mut credentials = Vec::new();
        for index in 0..4 {
            credentials.push(
                store
                    .insert_credential(&KiroCredentials {
                        access_token: Some(format!("catalog-storm-test-token-{index}")),
                        refresh_token: Some(format!("catalog-storm-test-refresh-{index}")),
                        expires_at: Some((Utc::now() + Duration::hours(1)).to_rfc3339()),
                        auth_method: Some("social".into()),
                        profile_arn: Some(
                            "arn:aws:codewhisperer:us-east-1:123456789012:profile/MODELTEST".into(),
                        ),
                        ..Default::default()
                    })
                    .await
                    .unwrap(),
            );
        }
        let id = credentials[0].id.unwrap();
        let failure_id = credentials[1].id.unwrap();
        let concurrent_ids = [credentials[2].id.unwrap(), credentials[3].id.unwrap()];
        let providers = (0..2)
            .map(|_| {
                let manager = Arc::new(
                    MultiTokenManager::new_with_stores(
                        config.clone(),
                        credentials.clone(),
                        None,
                        None,
                        false,
                        Some(store.clone()),
                        Some(redis.clone()),
                    )
                    .unwrap(),
                );
                let endpoints: HashMap<String, Arc<dyn KiroEndpoint>> = HashMap::from([(
                    "ide".to_string(),
                    Arc::new(IdeEndpoint) as Arc<dyn KiroEndpoint>,
                )]);
                let provider = Arc::new(KiroProvider::with_proxy(
                    manager,
                    direct_proxy(),
                    endpoints,
                    "ide".into(),
                ));
                provider.attach_runtime();
                provider
            })
            .collect::<Vec<_>>();

        // Both providers have independent local maps and share only real Redis
        // admission. A 128-way burst must create one complete two-page query.
        burst_model_access_reviews(&providers, id).await;
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            while server.state.hits.load(Ordering::SeqCst) == 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_eq!(server.state.hits.load(Ordering::SeqCst), 1);
        server.state.release.add_permits(2);
        await_model_access_review_storm_idle(&providers).await;
        assert_eq!(server.state.hits.load(Ordering::SeqCst), 2);
        assert_eq!(server.state.max_active.load(Ordering::SeqCst), 1);
        let persisted = store.load_credential(id).await.unwrap().unwrap();
        assert!(!persisted.disabled);
        assert_eq!(persisted.verified_model_catalog.as_ref().unwrap().len(), 2);
        let owner = providers
            .iter()
            .find(|provider| {
                provider
                    .token_manager
                    .export_credentials()
                    .iter()
                    .any(|credential| {
                        credential.id == Some(id) && credential.verified_model_catalog.is_some()
                    })
            })
            .unwrap()
            .clone();

        // Remove interval claims to prove the fresh positive catalog itself
        // suppresses another query, independently of the five-minute lock.
        owner.model_access_reviews.lock().clear();
        redis
            .del(format!("model_access_review:{id}"))
            .await
            .unwrap();
        redis.del("model_access_review:rate").await.unwrap();
        burst_model_access_reviews(std::slice::from_ref(&owner), id).await;
        await_model_access_review_storm_idle(std::slice::from_ref(&owner)).await;
        assert_eq!(server.state.hits.load(Ordering::SeqCst), 2);

        // A distributed global-rate claim also blocks a different account.
        assert!(
            redis
                .set_nx_ex("model_access_review:rate", "held-test-rate", 30)
                .await
                .unwrap()
        );
        burst_model_access_reviews(&providers, failure_id).await;
        await_model_access_review_storm_idle(&providers).await;
        assert_eq!(server.state.hits.load(Ordering::SeqCst), 2);
        redis.del("model_access_review:rate").await.unwrap();
        redis
            .del(format!("model_access_review:{failure_id}"))
            .await
            .unwrap();
        for provider in &providers {
            provider.model_access_reviews.lock().remove(&failure_id);
        }

        // A real HTTP query failure is neither Claude absence nor permission
        // to disable. Its claim still coalesces a later concurrent burst.
        server.state.fail.store(true, Ordering::SeqCst);
        server.state.release.add_permits(1);
        burst_model_access_reviews(&providers, failure_id).await;
        await_model_access_review_storm_idle(&providers).await;
        assert_eq!(server.state.hits.load(Ordering::SeqCst), 3);
        let persisted = store.load_credential(failure_id).await.unwrap().unwrap();
        assert!(!persisted.disabled);
        assert!(persisted.verified_model_catalog.is_none());
        assert!(providers.iter().all(|provider| {
            provider
                .token_manager
                .export_credentials()
                .iter()
                .find(|credential| credential.id == Some(failure_id))
                .is_some_and(|credential| !credential.disabled)
        }));
        burst_model_access_reviews(&providers, failure_id).await;
        await_model_access_review_storm_idle(&providers).await;
        assert_eq!(server.state.hits.load(Ordering::SeqCst), 3);

        // Let the global 2-second request rate window elapse while account A's
        // catalog request remains blocked on the fake server. A second account
        // can then enter the other distributed slot, but the active query fanout
        // must remain bounded by the two Redis-backed permits.
        server.state.fail.store(false, Ordering::SeqCst);
        // The previous failure query claimed the same global rate key. Wait for
        // that claim to expire before admitting A; A then remains blocked long
        // enough for the next window to expire before B is admitted below.
        tokio::time::sleep(std::time::Duration::from_millis(2_100)).await;
        burst_model_access_reviews(&providers, concurrent_ids[0]).await;
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            while server.state.hits.load(Ordering::SeqCst) < 4 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(2_100)).await;
        burst_model_access_reviews(&providers, concurrent_ids[1]).await;
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            while server.state.active.load(Ordering::SeqCst) < 2 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_eq!(server.state.max_active.load(Ordering::SeqCst), 2);
        server.state.release.add_permits(4);
        await_model_access_review_storm_idle(&providers).await;
        // Two successful catalog reviews contribute two pages each; the
        // earlier controlled failure contributes one HTTP hit.
        assert_eq!(server.state.hits.load(Ordering::SeqCst), 7);
        assert!(server.state.max_active.load(Ordering::SeqCst) <= 2);
        drop(providers);
        drop(owner);
        store.drop_test_schema().await.unwrap();
    }

    fn fake_body_capture_provider(
        base_url: &str,
        endpoint_name: &str,
        profile_arn: Option<&str>,
        compression_enabled: bool,
    ) -> KiroProvider {
        let mut config = Config::default();
        config.kiro_upstream_base_url = Some(base_url.to_string());
        config.kiro_upstream_response_timeout_secs = 5;
        config.compression.enabled = compression_enabled;
        config.compression.whitespace_compression = true;

        let credentials = if let Some(profile_arn) = profile_arn {
            KiroCredentials {
                id: Some(1),
                access_token: Some("fake-body-capture-access-token".to_string()),
                expires_at: Some((Utc::now() + Duration::hours(1)).to_rfc3339()),
                auth_method: Some("social".to_string()),
                profile_arn: Some(profile_arn.to_string()),
                endpoint: Some(endpoint_name.to_string()),
                ..Default::default()
            }
        } else {
            KiroCredentials {
                id: Some(1),
                auth_method: Some("api_key".to_string()),
                kiro_api_key: Some("ksk_fake_body_capture".to_string()),
                endpoint: Some(endpoint_name.to_string()),
                ..Default::default()
            }
        };
        let manager = Arc::new(
            MultiTokenManager::new(config, vec![credentials], None, None, false)
                .expect("fake body capture token manager"),
        );
        let mut endpoints: HashMap<String, Arc<dyn KiroEndpoint>> = HashMap::new();
        endpoints.insert("ide".to_string(), Arc::new(IdeEndpoint));
        endpoints.insert("cli".to_string(), Arc::new(CliEndpoint::new()));
        KiroProvider::with_proxy(
            manager,
            direct_proxy(),
            endpoints,
            endpoint_name.to_string(),
        )
    }

    async fn call_body_capture_provider(provider: &KiroProvider, body: &str, is_stream: bool) {
        if is_stream {
            let response = provider
                .call_api_stream(body)
                .await
                .expect("stream body capture provider call");
            let (response, completion) = response.into_parts();
            assert_eq!(response.status(), reqwest::StatusCode::OK);
            drop(completion);
        } else {
            let response = provider
                .call_api_with_context(body)
                .await
                .expect("non-stream body capture provider call");
            let (response, completion) = response.into_parts();
            assert_eq!(response.status(), reqwest::StatusCode::OK);
            completion.release();
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn provider_sends_endpoint_and_compression_bytes_exactly_for_five_rounds() {
        const PROFILE_ARN: &str =
            "arn:aws:codewhisperer:us-east-1:123456789012:profile/BODYCAPTURE";
        let server = FakeProviderBodyCaptureServer::start().await;
        let no_op_body = " {\n  \"conversationState\" : {\n    \"conversationId\" : \"body-capture-no-op\",\n    \"currentMessage\" : { \"userInputMessage\" : { \"modelId\" : \"claude-sonnet-4\", \"content\" : \"keep  spaces\\n\\u00e9\" } }\n  },\n  \"z\" : 1.0, \"a\" : 1e+02, \"z\" : 18446744073709551616\n} \n";
        let compressed_no_op_body = "{\"conversationState\":{\"conversationId\":\"body-capture-no-op\",\"currentMessage\":{\"userInputMessage\":{\"modelId\":\"claude-sonnet-4\",\"content\":\"keep  spaces\\n\\u00e9\"}}},\"z\":1.0,\"a\":1e+02,\"z\":18446744073709551616}";

        let cli_mutation_body = r#"{
            "conversationState": {
                "conversationId": "body-capture-cli",
                "currentMessage": {"userInputMessage": {
                    "origin": "AI_EDITOR",
                    "modelId": "claude-sonnet-4",
                    "content": "keep  spaces\n\u00e9"
                }},
                "history": [{"userInputMessage":{"origin":"AI_EDITOR","content":"old"}}]
            },
            "additionalModelRequestFields": {
                "thinking": {"type":"adaptive"},
                "output_config": {"effort":"xhigh"},
                "unknown": [true, null]
            },
            "unknownRoot": {"z":1.0,"a":1e+02}
        }"#;
        let mut expected_cli: serde_json::Value = serde_json::from_str(cli_mutation_body).unwrap();
        expected_cli["conversationState"]["currentMessage"]["userInputMessage"]["origin"] =
            serde_json::json!("KIRO_CLI");
        expected_cli["conversationState"]["history"][0]["userInputMessage"]["origin"] =
            serde_json::json!("KIRO_CLI");
        expected_cli["profileArn"] = serde_json::json!(PROFILE_ARN);
        let expected_cli = serde_json::to_string(&expected_cli).unwrap();

        let ide_mutation_body = r#"{
            "conversationState": {
                "conversationId": "body-capture-ide",
                "currentMessage": {"userInputMessage": {
                    "modelId": "claude-sonnet-4",
                    "content": "keep  spaces\n\u00e9"
                }}
            },
            "additionalModelRequestFields": {
                "output_config": {"effort":"xhigh"},
                "unknown": [true, null]
            },
            "unknownRoot": {"z":1.0,"a":1e+02}
        }"#;
        // IDE 只缺 profileArn 时直接追加到根对象末尾，其余字节原样保留，不经过 DOM 重排。
        let ide_close = ide_mutation_body.rfind('}').unwrap();
        let expected_ide = format!(
            "{},\"profileArn\":\"{PROFILE_ARN}\"{}",
            &ide_mutation_body[..ide_close],
            &ide_mutation_body[ide_close..]
        );
        let expected_ide_compressed =
            crate::http_client::maybe_compress_json_whitespace(expected_ide.clone(), true);

        let mut capture_index = 0;
        for (
            endpoint_name,
            path,
            content_type,
            profile_arn,
            body,
            mutation_expected,
            compressed_expected,
        ) in [
            (
                "cli",
                "/",
                "application/x-amz-json-1.0",
                None,
                no_op_body,
                None,
                None,
            ),
            (
                "cli",
                "/",
                "application/x-amz-json-1.0",
                Some(PROFILE_ARN),
                cli_mutation_body,
                Some(expected_cli.as_str()),
                Some(expected_cli.as_str()),
            ),
            (
                "ide",
                "/generateAssistantResponse",
                "application/json",
                None,
                no_op_body,
                None,
                None,
            ),
            (
                "ide",
                "/generateAssistantResponse",
                "application/json",
                Some(PROFILE_ARN),
                ide_mutation_body,
                Some(expected_ide.as_str()),
                Some(expected_ide_compressed.as_str()),
            ),
        ] {
            for compression_enabled in [false, true] {
                let provider = fake_body_capture_provider(
                    &server.base_url,
                    endpoint_name,
                    profile_arn,
                    compression_enabled,
                );
                let expected = if compression_enabled {
                    compressed_expected.unwrap_or(compressed_no_op_body)
                } else {
                    mutation_expected.unwrap_or(no_op_body)
                };
                for is_stream in [false, true] {
                    for round in 0..5 {
                        call_body_capture_provider(&provider, body, is_stream).await;
                        let capture = server.capture(capture_index);
                        capture_index += 1;
                        assert_eq!(capture.path, path, "round={round}, stream={is_stream}");
                        assert_eq!(
                            capture.content_type, content_type,
                            "round={round}, stream={is_stream}"
                        );
                        assert_eq!(
                            capture.len,
                            expected.len(),
                            "endpoint={endpoint_name}, compression={compression_enabled}, round={round}, stream={is_stream}"
                        );
                        assert_eq!(
                            capture.sha256,
                            hex::encode(Sha256::digest(expected.as_bytes())),
                            "endpoint={endpoint_name}, compression={compression_enabled}, round={round}, stream={is_stream}"
                        );
                        assert_eq!(
                            capture.bytes,
                            expected.as_bytes(),
                            "endpoint={endpoint_name}, compression={compression_enabled}, round={round}, stream={is_stream}"
                        );
                    }
                }
            }
        }
        assert_eq!(capture_index, 80);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn provider_sends_converter_max_effort_with_native_adaptive_thinking_for_five_rounds() {
        use crate::anthropic::converter::{ConverterOptions, convert_request_with_options};
        use crate::anthropic::model_capabilities::{
            KiroReasoningCapabilityState, KiroReasoningFieldCapability, KiroReasoningFieldPath,
        };
        use crate::anthropic::types::{
            Message as AnthropicMessage, MessagesRequest, OutputConfig, Thinking,
        };
        use crate::kiro::model::requests::kiro::KiroRequest;

        let server = FakeProviderBodyCaptureServer::start().await;
        let request = MessagesRequest {
            model: "claude-opus-4.8".to_string(),
            max_tokens: 64_000,
            messages: vec![AnthropicMessage {
                role: "user".to_string(),
                content: serde_json::json!("Reply with wire-ok"),
            }],
            stream: true,
            system: None,
            tools: None,
            tool_choice: None,
            thinking: Some(Thinking {
                thinking_type: "adaptive".to_string(),
                budget_tokens: 0,
                display: None,
            }),
            output_config: Some(OutputConfig {
                effort: Some("max".to_string()),
                format: None,
            }),
            output_format: None,
            metadata: None,
            stop_sequences: None,
            context_management: None,
        };
        let options = ConverterOptions {
            native_reasoning_capability: KiroReasoningCapabilityState::Supported(
                KiroReasoningFieldCapability {
                    path: KiroReasoningFieldPath::OutputConfig,
                    efforts: ["high", "max"].map(str::to_string).to_vec(),
                    default_effort: Some("high".to_string()),
                },
            ),
            ..ConverterOptions::default()
        };

        let mut capture_index = 0;
        for (endpoint, expected_path, expected_content_type, expected_origin) in [
            ("cli", "/", "application/x-amz-json-1.0", "KIRO_CLI"),
            (
                "ide",
                "/generateAssistantResponse",
                "application/json",
                "AI_EDITOR",
            ),
        ] {
            let provider = fake_body_capture_provider(&server.base_url, endpoint, None, false);
            for is_stream in [false, true] {
                for round in 0..5 {
                    let converted = convert_request_with_options(&request, options.clone())
                        .unwrap_or_else(|error| {
                            panic!("{endpoint} stream={is_stream} round={round}: {error}")
                        });
                    let converted = KiroRequest {
                        conversation_state: converted.conversation_state,
                        profile_arn: None,
                        additional_model_request_fields: converted.additional_model_request_fields,
                        tool_cache_point_insert_after: converted.tool_cache_point_insert_after,
                        cache_point_plan_recording_enabled: converted
                            .cache_point_plan_recording_enabled,
                    };
                    let body = serde_json::to_string(&converted).expect("serialize converted body");
                    call_body_capture_provider(&provider, &body, is_stream).await;

                    let capture = server.capture(capture_index);
                    capture_index += 1;
                    assert_eq!(capture.path, expected_path, "round={round}");
                    assert_eq!(capture.content_type, expected_content_type, "round={round}");
                    assert_eq!(capture.len, capture.bytes.len(), "round={round}");
                    assert_eq!(
                        capture.sha256,
                        hex::encode(Sha256::digest(&capture.bytes)),
                        "round={round}"
                    );

                    let wire: serde_json::Value =
                        serde_json::from_slice(&capture.bytes).expect("captured wire JSON");
                    assert_eq!(
                        wire["additionalModelRequestFields"],
                        serde_json::json!({
                            "thinking": {"type": "adaptive"},
                            "output_config": {"effort": "max"}
                        }),
                        "{endpoint} stream={is_stream} round={round}: max and adaptive thinking must reach the final wire unchanged"
                    );
                    assert!(
                        wire["additionalModelRequestFields"]["thinking"]
                            .get("budget_tokens")
                            .is_none(),
                        "{endpoint} stream={is_stream} round={round}: native Kiro adaptive thinking must not carry Anthropic budget_tokens"
                    );
                    assert_eq!(
                        wire["conversationState"]["currentMessage"]["userInputMessage"]["origin"],
                        expected_origin,
                        "round={round}"
                    );
                }
            }
        }
        assert_eq!(capture_index, 20);
    }

    async fn ensure_profile_for_credential(
        provider: &KiroProvider,
        manager: &MultiTokenManager,
        id: u64,
    ) -> Option<String> {
        let mut ctx = manager
            .acquire_context_for_credential(id)
            .await
            .expect("acquire fake external IdP context");
        let config = provider.runtime_config();
        provider
            .ensure_profile_arn_for_context(&mut ctx, &config, "fake-machine", None)
            .await;
        ctx.credentials.profile_arn
    }

    fn short_profile_discovery_policy(max_entries: usize) -> ProfileArnDiscoveryPolicy {
        ProfileArnDiscoveryPolicy {
            negative_backoff_base: std::time::Duration::from_millis(30),
            negative_backoff_max: std::time::Duration::from_millis(30),
            success_handoff_ttl: std::time::Duration::from_secs(1),
            max_entries,
        }
    }

    async fn concurrently_ensure_profiles(
        provider: Arc<KiroProvider>,
        manager: Arc<MultiTokenManager>,
        credential_ids: &[u64],
        copies_per_credential: usize,
    ) -> Vec<Option<String>> {
        let mut contexts = Vec::new();
        for id in credential_ids {
            for _ in 0..copies_per_credential {
                contexts.push(
                    manager
                        .acquire_context_for_credential(*id)
                        .await
                        .expect("acquire fake external IdP context"),
                );
            }
        }
        let barrier = Arc::new(tokio::sync::Barrier::new(contexts.len()));
        let mut tasks = Vec::new();
        for mut ctx in contexts {
            let provider = provider.clone();
            let barrier = barrier.clone();
            tasks.push(tokio::spawn(async move {
                barrier.wait().await;
                let config = provider.runtime_config();
                provider
                    .ensure_profile_arn_for_context(&mut ctx, &config, "fake-machine", None)
                    .await;
                ctx.credentials.profile_arn
            }));
        }
        let mut profiles = Vec::new();
        for task in tasks {
            profiles.push(task.await.expect("profile discovery task joins"));
        }
        profiles
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_profile_discovery_for_one_credential_is_singleflight() {
        const SCENARIO: &str = "profile_discovery_success";
        let server = FakeBadRequestServer::start().await;
        for round in 1..=5 {
            let token = format!("slow-profile-concurrent-{round}");
            let hits_before = server.state.scenario_hits(SCENARIO);
            let (provider, manager) = fake_profile_provider(
                &server.base_url,
                vec![fake_external_idp_credential(1, &token)],
                None,
            );
            let mut contexts = Vec::new();
            for _ in 0..16 {
                contexts.push(
                    manager
                        .acquire_context_for_credential(1)
                        .await
                        .expect("acquire fake external IdP context"),
                );
            }
            let barrier = Arc::new(tokio::sync::Barrier::new(contexts.len()));
            let mut tasks = Vec::new();
            for mut ctx in contexts {
                let provider = provider.clone();
                let barrier = barrier.clone();
                tasks.push(tokio::spawn(async move {
                    barrier.wait().await;
                    let config = provider.runtime_config();
                    provider
                        .ensure_profile_arn_for_context(&mut ctx, &config, "fake-machine", None)
                        .await;
                    ctx.credentials.profile_arn
                }));
            }
            for task in tasks {
                assert!(
                    task.await.expect("profile discovery task joins").is_some(),
                    "round {round}: every coalesced caller should receive the profile ARN"
                );
            }

            assert_eq!(
                server.state.scenario_hits(SCENARIO) - hits_before,
                1,
                "round {round}: same-credential callers must share one auxiliary request"
            );
            assert_eq!(server.state.profile_hits(&token), 1);
            let metrics = provider.profile_arn_discovery_metrics();
            assert_eq!(metrics.upstream_attempts, 1);
            assert_eq!(metrics.successes, 1);
            assert_eq!(metrics.negative_results, 0);
            assert!(metrics.coalesced_waiters >= 1);
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn profile_discovery_403_and_500_are_coalesced_and_negatively_cached() {
        let server = FakeBadRequestServer::start().await;
        for failure_mode in ["forbidden", "server-error"] {
            for round in 1..=5 {
                let token = format!("{failure_mode}-slow-{round}");
                let (provider, manager) = fake_profile_provider(
                    &server.base_url,
                    vec![fake_external_idp_credential(1, &token)],
                    None,
                );

                let first_wave =
                    concurrently_ensure_profiles(provider.clone(), manager.clone(), &[1], 16).await;
                assert!(
                    first_wave.iter().all(Option::is_none),
                    "{failure_mode} round {round}: failure must keep fallback profile semantics"
                );
                assert_eq!(
                    server.state.profile_hits(&token),
                    1,
                    "{failure_mode} round {round}: concurrent failure must be singleflight"
                );

                let repeat_wave =
                    concurrently_ensure_profiles(provider.clone(), manager.clone(), &[1], 32).await;
                assert!(repeat_wave.iter().all(Option::is_none));
                assert_eq!(
                    server.state.profile_hits(&token),
                    1,
                    "{failure_mode} round {round}: short repeats must make zero auxiliary calls"
                );

                let metrics = provider.profile_arn_discovery_metrics();
                assert_eq!(metrics.upstream_attempts, 1);
                assert_eq!(metrics.successes, 0);
                assert_eq!(metrics.negative_results, 1);
                assert!(metrics.coalesced_waiters >= 1);
                assert!(metrics.negative_cache_suppressions >= 32);
            }
        }
    }

    fn fake_idc_credential(id: u64, token: &str, profile_arn: Option<&str>) -> KiroCredentials {
        KiroCredentials {
            id: Some(id),
            access_token: Some(token.to_string()),
            refresh_token: Some(format!("refresh-{token}-{}", "x".repeat(256))),
            expires_at: Some((Utc::now() + Duration::hours(1)).to_rfc3339()),
            auth_method: Some("idc".to_string()),
            client_id: Some("fake-client".to_string()),
            client_secret: Some("fake-secret".to_string()),
            profile_arn: profile_arn.map(str::to_string),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn organization_idc_without_profile_arn_discovers_and_stores_the_real_arn() {
        let server = FakeBadRequestServer::start().await;
        let (provider, manager) = fake_profile_provider(
            &server.base_url,
            vec![fake_idc_credential(1, "org-idc", None)],
            None,
        );
        provider
            .ensure_profile_arn_for_credential(1)
            .await
            .expect("discover organization profile");
        let stored = manager
            .acquire_context_for_credential(1)
            .await
            .expect("reacquire organization account")
            .credentials
            .profile_arn;
        assert_eq!(
            stored.as_deref(),
            Some("arn:aws:codewhisperer:us-east-1:123456789012:profile/FAKE")
        );
        assert_eq!(server.state.scenario_hits("profile_discovery_success"), 1);

        // 已存真实 ARN 后不再查询。
        provider
            .ensure_profile_arn_for_credential(1)
            .await
            .expect("second call is a no-op");
        assert_eq!(server.state.scenario_hits("profile_discovery_success"), 1);
    }

    #[tokio::test]
    async fn builder_id_profile_403_is_stored_as_placeholder_and_not_requeried() {
        let server = FakeBadRequestServer::start().await;
        let (provider, manager) = fake_profile_provider(
            &server.base_url,
            vec![fake_idc_credential(1, "builder-id-account", None)],
            Some(short_profile_discovery_policy(8)),
        );
        provider
            .ensure_profile_arn_for_credential(1)
            .await
            .expect("builder id discovery");
        let stored = manager
            .acquire_context_for_credential(1)
            .await
            .expect("reacquire builder id account")
            .credentials;
        assert_eq!(
            stored.profile_arn.as_deref(),
            Some(crate::kiro::protocol::KIRO_BUILDER_ID_PLACEHOLDER_ARN)
        );
        assert!(!crate::kiro::protocol::profile_arn_discovery_applies(
            &stored
        ));

        // 退避过期后也不再查询：标记已持久化在凭据上，而不是只在内存退避里。
        tokio::time::sleep(std::time::Duration::from_millis(60)).await;
        for _ in 0..3 {
            provider
                .ensure_profile_arn_for_credential(1)
                .await
                .expect("confirmed builder id is skipped");
        }
        assert_eq!(server.state.scenario_hits("profile_discovery_success"), 1);
    }

    #[tokio::test]
    async fn idc_profile_403_without_builder_id_answer_is_not_marked() {
        let server = FakeBadRequestServer::start().await;
        let (provider, manager) = fake_profile_provider(
            &server.base_url,
            vec![fake_idc_credential(1, "forbidden-expired-token", None)],
            None,
        );
        provider
            .ensure_profile_arn_for_credential(1)
            .await
            .expect("unclassified 403");
        let stored = manager
            .acquire_context_for_credential(1)
            .await
            .expect("reacquire account")
            .credentials;
        assert!(stored.profile_arn.is_none());
        assert!(crate::kiro::protocol::profile_arn_discovery_applies(
            &stored
        ));
    }

    #[tokio::test]
    async fn rediscover_replaces_a_wrong_builder_id_marker_with_the_organization_arn() {
        let server = FakeBadRequestServer::start().await;
        // 组织账号此前被误标为 Builder ID：补全会跳过它，只有重新识别能修正。
        let (provider, manager) = fake_profile_provider(
            &server.base_url,
            vec![fake_idc_credential(
                1,
                "org-mislabeled",
                Some(crate::kiro::protocol::KIRO_BUILDER_ID_PLACEHOLDER_ARN),
            )],
            None,
        );
        provider
            .ensure_profile_arn_for_credential(1)
            .await
            .expect("fill skips stored marker");
        assert_eq!(server.state.scenario_hits("profile_discovery_success"), 0);

        let discovered = provider
            .rediscover_profile_arn_for_credential(1)
            .await
            .expect("rediscover organization profile");
        let expected = "arn:aws:codewhisperer:us-east-1:123456789012:profile/FAKE";
        assert_eq!(discovered.as_deref(), Some(expected));
        assert_eq!(manager.credential_profile_arn(1).as_deref(), Some(expected));
    }

    #[tokio::test]
    async fn rediscover_keeps_the_stored_arn_when_the_query_fails() {
        let server = FakeBadRequestServer::start().await;
        let stored = "arn:aws:codewhisperer:us-east-1:123456789012:profile/STORED";
        let (provider, manager) = fake_profile_provider(
            &server.base_url,
            vec![fake_idc_credential(1, "server-error-org", Some(stored))],
            None,
        );
        provider
            .rediscover_profile_arn_for_credential(1)
            .await
            .expect_err("upstream 500 must surface");
        assert_eq!(manager.credential_profile_arn(1).as_deref(), Some(stored));
    }

    #[tokio::test]
    async fn idc_with_stored_placeholder_skips_profile_discovery() {
        let server = FakeBadRequestServer::start().await;
        let (provider, _manager) = fake_profile_provider(
            &server.base_url,
            vec![fake_idc_credential(
                1,
                "stored-builder-id",
                Some(crate::kiro::protocol::KIRO_BUILDER_ID_PLACEHOLDER_ARN),
            )],
            None,
        );
        provider
            .ensure_profile_arn_for_credential(1)
            .await
            .expect("stored placeholder");
        assert_eq!(server.state.scenario_hits("profile_discovery_success"), 0);
    }

    #[tokio::test]
    async fn profile_discovery_region_fallback_obeys_rotation_and_profile_arn_switches() {
        let server = FakeBadRequestServer::start().await;

        let (disabled_provider, disabled_manager) = fake_profile_provider(
            &server.base_url,
            vec![fake_external_idp_credential(1, "region-profile-disabled")],
            None,
        );
        let disabled_context = disabled_manager
            .acquire_context_for_credential(1)
            .await
            .expect("acquire disabled rotation account");
        let disabled_error = disabled_provider
            .fetch_enterprise_profile_arn_for_context(
                &disabled_context,
                &disabled_provider.runtime_config(),
                "fake-machine",
                None,
            )
            .await
            .expect_err("rotation disabled must preserve the primary Region failure");
        assert!(
            disabled_error
                .to_string()
                .contains("ListAvailableProfiles failed")
        );
        assert_eq!(
            server.state.profile_route_hits(
                "region-profile-disabled",
                "codewhisperer.us-east-1.amazonaws.com"
            ),
            1
        );
        assert_eq!(
            server.state.profile_route_hits(
                "region-profile-disabled",
                "codewhisperer.eu-central-1.amazonaws.com"
            ),
            0
        );
        assert!(disabled_context.credentials.profile_arn.is_none());

        let (enabled_provider, enabled_manager) = fake_profile_provider(
            &server.base_url,
            vec![fake_external_idp_credential(2, "region-profile-enabled")],
            None,
        );
        enabled_manager
            .update_runtime_config(|config| config.kiro_upstream_region_rotation_enabled = true)
            .expect("enable profile discovery Region rotation");
        let enabled_context = enabled_manager
            .acquire_context_for_credential(2)
            .await
            .expect("acquire enabled rotation account");
        let enabled_profile = enabled_provider
            .fetch_enterprise_profile_arn_for_context(
                &enabled_context,
                &enabled_provider.runtime_config(),
                "fake-machine",
                None,
            )
            .await
            .expect("alternate Region should discover the profile ARN");
        assert_eq!(
            enabled_profile.as_deref(),
            Some("arn:aws:codewhisperer:eu-central-1:123456789012:profile/REGION_FALLBACK")
        );
        assert_eq!(
            server.state.profile_route_hits(
                "region-profile-enabled",
                "codewhisperer.us-east-1.amazonaws.com"
            ),
            1
        );
        assert_eq!(
            server.state.profile_route_hits(
                "region-profile-enabled",
                "codewhisperer.eu-central-1.amazonaws.com"
            ),
            1
        );

        let real_profile_arn = "arn:aws:codewhisperer:us-east-1:123456789012:profile/REAL_REGION";
        for (allow_mismatch, expected_regions) in [
            (false, vec![Some("us-east-1")]),
            (true, vec![Some("us-east-1"), Some("eu-central-1")]),
        ] {
            let mut config = Config::default();
            config.kiro_upstream_region_rotation_enabled = true;
            config.kiro_region_profile_arn_mismatch_allowed = allow_mismatch;
            assert_eq!(
                auxiliary_region_candidates(&config, "us-east-1", Some(real_profile_arn),),
                expected_regions,
                "Profile ARN mismatch switch must control cross-Region candidates"
            );
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    async fn profile_discovery_is_per_credential_for_1_20_60_accounts_over_five_rounds() {
        let server = FakeBadRequestServer::start().await;
        for pool_size in [1_usize, 20, 60] {
            for round in 1..=5 {
                server.state.reset_profile_concurrency();
                let credentials = (1..=pool_size)
                    .map(|id| {
                        fake_external_idp_credential(
                            id as u64,
                            &format!("slow-matrix-{pool_size}-{round}-{id}"),
                        )
                    })
                    .collect();
                let ids = (1..=pool_size as u64).collect::<Vec<_>>();
                let hits_before = server.state.scenario_hits("profile_discovery_success");
                let (provider, manager) = fake_profile_provider_with_auxiliary_limit(
                    &server.base_url,
                    credentials,
                    None,
                    Some(pool_size as u32),
                );

                let profiles =
                    concurrently_ensure_profiles(provider.clone(), manager, &ids, 2).await;
                assert!(
                    profiles.iter().all(Option::is_some),
                    "pool {pool_size}, round {round}: every caller should receive its ARN"
                );
                assert_eq!(
                    server.state.scenario_hits("profile_discovery_success") - hits_before,
                    pool_size,
                    "pool {pool_size}, round {round}: each credential gets exactly one request"
                );
                for id in &ids {
                    let token = format!("slow-matrix-{pool_size}-{round}-{id}");
                    assert_eq!(server.state.profile_hits(&token), 1);
                }
                assert_eq!(
                    provider.profile_arn_discovery_metrics().upstream_attempts,
                    pool_size as u64
                );
                if pool_size > 1 {
                    assert!(
                        server.state.profile_max_active() > 1,
                        "pool {pool_size}, round {round}: different credentials were globally serialized"
                    );
                } else {
                    assert_eq!(server.state.profile_max_active(), 1);
                }
            }
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn profile_discovery_negative_backoff_recovers_and_recoalesces_for_five_rounds() {
        let server = FakeBadRequestServer::start().await;
        for round in 1..=5 {
            let token = format!("recover-slow-{round}");
            let (provider, manager) = fake_profile_provider(
                &server.base_url,
                vec![fake_external_idp_credential(1, &token)],
                Some(short_profile_discovery_policy(64)),
            );

            assert!(
                ensure_profile_for_credential(&provider, &manager, 1)
                    .await
                    .is_none()
            );
            assert_eq!(server.state.profile_hits(&token), 1);
            let suppressed =
                concurrently_ensure_profiles(provider.clone(), manager.clone(), &[1], 8).await;
            assert!(suppressed.iter().all(Option::is_none));
            assert_eq!(server.state.profile_hits(&token), 1);

            tokio::time::sleep(std::time::Duration::from_millis(40)).await;
            let recovered =
                concurrently_ensure_profiles(provider.clone(), manager.clone(), &[1], 16).await;
            assert!(
                recovered.iter().all(Option::is_some),
                "round {round}: callers should recover after bounded backoff"
            );
            assert_eq!(server.state.profile_hits(&token), 2);

            assert!(
                ensure_profile_for_credential(&provider, &manager, 1)
                    .await
                    .is_some(),
                "round {round}: persisted profile ARN should take the normal fast path"
            );
            assert_eq!(server.state.profile_hits(&token), 2);
            let metrics = provider.profile_arn_discovery_metrics();
            assert_eq!(metrics.upstream_attempts, 2);
            assert_eq!(metrics.negative_results, 1);
            assert_eq!(metrics.successes, 1);
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn profile_discovery_identity_prevents_id_reuse_backoff_and_state_is_bounded() {
        let server = FakeBadRequestServer::start().await;
        let (provider, manager) = fake_profile_provider(
            &server.base_url,
            vec![fake_external_idp_credential(1, "forbidden-reused-old")],
            Some(short_profile_discovery_policy(8)),
        );
        let config = provider.runtime_config();

        let mut old_ctx = manager
            .acquire_context_for_credential(1)
            .await
            .expect("acquire deleted credential simulation");
        let old_key = KiroProvider::profile_arn_discovery_key(&old_ctx, &config, "fake-machine");
        provider
            .ensure_profile_arn_for_context(&mut old_ctx, &config, "fake-machine", None)
            .await;
        assert!(old_ctx.credentials.profile_arn.is_none());

        let replacement_manager = MultiTokenManager::new(
            config.clone(),
            vec![fake_external_idp_credential(1, "replacement-reused-id")],
            None,
            None,
            false,
        )
        .expect("replacement manager");
        let mut replacement_ctx = replacement_manager
            .acquire_context_for_credential(1)
            .await
            .expect("acquire replacement credential simulation");
        assert_eq!(
            old_ctx.id, replacement_ctx.id,
            "both credentials reuse ID 1"
        );
        let replacement_key =
            KiroProvider::profile_arn_discovery_key(&replacement_ctx, &config, "fake-machine");
        assert_ne!(
            old_key, replacement_key,
            "replacement authentication identity must not inherit deleted credential state"
        );
        provider
            .ensure_profile_arn_for_context(&mut replacement_ctx, &config, "fake-machine", None)
            .await;
        assert!(replacement_ctx.credentials.profile_arn.is_some());
        assert_eq!(server.state.profile_hits("forbidden-reused-old"), 1);
        assert_eq!(server.state.profile_hits("replacement-reused-id"), 1);

        for index in 0..32 {
            let token = format!("forbidden-bounded-{index}");
            let reused_manager = MultiTokenManager::new(
                config.clone(),
                vec![fake_external_idp_credential(1, &token)],
                None,
                None,
                false,
            )
            .expect("bounded-state reused manager");
            let mut ctx = reused_manager
                .acquire_context_for_credential(1)
                .await
                .expect("acquire bounded-state credential");
            provider
                .ensure_profile_arn_for_context(&mut ctx, &config, "fake-machine", None)
                .await;
        }
        assert!(
            provider.profile_arn_discovery_entries.lock().len() <= 8,
            "deleted/replaced credential state must remain under the configured hard bound"
        );
    }

    #[tokio::test]
    async fn cross_region_profile_discovery_uses_a_stable_invalidation_key_for_five_rounds() {
        let server = FakeBadRequestServer::start().await;
        for round in 1..=5 {
            let token = format!("region-shift-{round}");
            let (provider, manager) = fake_profile_provider(
                &server.base_url,
                vec![fake_external_idp_credential(1, &token)],
                None,
            );
            let config = provider.runtime_config();
            let mut ctx = manager
                .acquire_context_for_credential(1)
                .await
                .expect("acquire cross-region context");
            let missing_profile_key =
                KiroProvider::profile_arn_discovery_key(&ctx, &config, "fake-machine");
            provider
                .ensure_profile_arn_for_context(&mut ctx, &config, "fake-machine", None)
                .await;
            assert!(
                ctx.credentials
                    .profile_arn
                    .as_deref()
                    .is_some_and(|arn| arn.contains(":eu-central-1:")),
                "round {round}: fake discovery should shift away from the configured region"
            );
            let discovered_profile_key =
                KiroProvider::profile_arn_discovery_key(&ctx, &config, "fake-machine");
            assert_eq!(
                missing_profile_key, discovered_profile_key,
                "round {round}: discovered ARN region must not change the invalidation identity"
            );

            provider.clear_profile_arn_discovery_state(&ctx, &config, "fake-machine");
            assert!(provider.profile_arn_discovery_entries.lock().is_empty());
            manager
                .update_credential_profile_arn(1, None)
                .expect("simulate profile_arn_bad_request persistence clear");
            assert!(
                ensure_profile_for_credential(&provider, &manager, 1)
                    .await
                    .is_some()
            );
            assert_eq!(
                server.state.profile_hits(&token),
                2,
                "round {round}: cleared state should allow one fresh discovery"
            );
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn profile_discovery_state_saturation_is_fail_closed_for_auxiliary_http() {
        let server = FakeBadRequestServer::start().await;
        let credentials = (1..=3)
            .map(|id| fake_external_idp_credential(id, &format!("very-slow-state-capacity-{id}")))
            .collect();
        let (provider, manager) = fake_profile_provider(
            &server.base_url,
            credentials,
            Some(short_profile_discovery_policy(2)),
        );

        let profiles = concurrently_ensure_profiles(provider.clone(), manager, &[1, 2, 3], 1).await;
        let resolved = profiles.iter().filter(|profile| profile.is_some()).count();
        assert_eq!(resolved, 2, "only bounded entries may start auxiliary HTTP");
        assert_eq!(
            server.state.scenario_hits("profile_discovery_success"),
            2,
            "state saturation must suppress, not bypass, singleflight coordination"
        );
        assert_eq!(provider.profile_arn_discovery_entries.lock().len(), 2);
        assert_eq!(
            provider
                .profile_arn_discovery_metrics()
                .state_capacity_suppressions,
            1
        );
    }

    #[tokio::test]
    async fn existing_real_profile_arn_has_zero_auxiliary_state_or_http_work() {
        let server = FakeBadRequestServer::start().await;
        let mut credential = fake_external_idp_credential(1, "existing-profile");
        credential.profile_arn =
            Some("arn:aws:codewhisperer:us-east-1:123456789012:profile/EXISTING".to_string());
        let (provider, manager) = fake_profile_provider(&server.base_url, vec![credential], None);

        for round in 1..=5 {
            for _ in 0..1_000 {
                assert!(
                    ensure_profile_for_credential(&provider, &manager, 1)
                        .await
                        .is_some(),
                    "round {round}: existing ARN should remain available"
                );
            }
        }
        assert_eq!(server.state.profile_hits("existing-profile"), 0);
        assert_eq!(
            provider.profile_arn_discovery_metrics(),
            super::ProfileArnDiscoveryMetricsSnapshot::default()
        );
        assert!(provider.profile_arn_discovery_entries.lock().is_empty());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn auxiliary_focus_profile_budget_rejection_does_not_create_negative_backoff_for_five_rounds()
     {
        let server = FakeBadRequestServer::start().await;
        for round in 1..=5 {
            let token = format!("profile-budget-suppression-{round}");
            let (provider, manager) = fake_profile_provider(
                &server.base_url,
                vec![fake_external_idp_credential(1, &token)],
                None,
            );
            let mut context = manager
                .acquire_context_for_credential(1)
                .await
                .expect("acquire profile budget context");
            let config = provider.runtime_config();
            let budget = AuxiliaryAttemptBudget::new(1);
            budget
                .reserve(AuxiliaryAttemptKind::TokenRefresh)
                .expect("simulate prior request refresh send");

            provider
                .ensure_profile_arn_for_context(
                    &mut context,
                    &config,
                    "fake-machine",
                    Some(&budget),
                )
                .await;
            assert!(context.credentials.profile_arn.is_none());
            assert_eq!(server.state.profile_hits(&token), 0);
            let suppressed = provider.profile_arn_discovery_metrics();
            assert_eq!(suppressed.upstream_attempts, 0);
            assert_eq!(suppressed.negative_results, 0);
            assert_eq!(suppressed.request_budget_suppressions, 1);
            let process_limit = manager.auxiliary_concurrency_snapshot();
            assert_eq!(process_limit.in_flight, 0);
            assert_eq!(process_limit.peak_in_flight, 0);

            let recovery_budget = AuxiliaryAttemptBudget::new(1);
            provider
                .ensure_profile_arn_for_context(
                    &mut context,
                    &config,
                    "fake-machine",
                    Some(&recovery_budget),
                )
                .await;
            assert!(context.credentials.profile_arn.is_some());
            assert_eq!(server.state.profile_hits(&token), 1);
            assert_eq!(recovery_budget.snapshot().profile_discovery_attempts, 1);
            let recovered = provider.profile_arn_discovery_metrics();
            assert_eq!(recovered.upstream_attempts, 1);
            assert_eq!(recovered.successes, 1);
            assert_eq!(recovered.negative_results, 0);
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn auxiliary_focus_profile_concurrency_rejection_does_not_create_negative_backoff_for_five_rounds()
     {
        let server = FakeBadRequestServer::start().await;
        for round in 1..=5 {
            let token = format!("profile-concurrency-suppression-{round}");
            let (provider, manager) = fake_profile_provider(
                &server.base_url,
                vec![fake_external_idp_credential(1, &token)],
                None,
            );
            manager
                .update_runtime_config(|config| {
                    config.auxiliary_upstream_max_concurrent_requests = 1;
                })
                .expect("set focused auxiliary concurrency limit");
            let controller = manager.auxiliary_concurrency_controller();
            let held = controller
                .try_acquire(AuxiliaryConcurrencyKind::TokenRefresh)
                .expect("hold the only auxiliary permit");
            let mut context = manager
                .acquire_context_for_credential(1)
                .await
                .expect("acquire profile concurrency context");
            let config = provider.runtime_config();

            provider
                .ensure_profile_arn_for_context(&mut context, &config, "fake-machine", None)
                .await;
            assert!(context.credentials.profile_arn.is_none());
            assert_eq!(server.state.profile_hits(&token), 0);
            let suppressed = provider.profile_arn_discovery_metrics();
            assert_eq!(suppressed.upstream_attempts, 0);
            assert_eq!(suppressed.negative_results, 0);
            assert_eq!(suppressed.concurrency_suppressions, 1);

            drop(held);
            provider
                .ensure_profile_arn_for_context(&mut context, &config, "fake-machine", None)
                .await;
            assert!(context.credentials.profile_arn.is_some());
            assert_eq!(server.state.profile_hits(&token), 1);
            let recovered = provider.profile_arn_discovery_metrics();
            assert_eq!(recovered.upstream_attempts, 1);
            assert_eq!(recovered.successes, 1);
            assert_eq!(recovered.negative_results, 0);
        }
    }

    #[tokio::test]
    async fn auxiliary_focus_profile_and_model_permits_precede_client_cache_misses_for_five_rounds()
    {
        let server = FakeBadRequestServer::start().await;
        for round in 1..=5 {
            let mut profile_credential =
                fake_external_idp_credential(1, &format!("permit-profile-{round}"));
            profile_credential.proxy_url = Some(format!("http://127.0.0.1:{}", 31_000 + round));
            let (profile_provider, profile_manager) =
                fake_profile_provider(&server.base_url, vec![profile_credential], None);
            profile_manager
                .update_runtime_config(|config| {
                    config.auxiliary_upstream_max_concurrent_requests = 1;
                })
                .unwrap();
            let profile_controller = profile_manager.auxiliary_concurrency_controller();
            let held_profile = profile_controller
                .try_acquire(AuxiliaryConcurrencyKind::TokenRefresh)
                .unwrap();
            let profile_context = profile_manager
                .acquire_context_for_credential(1)
                .await
                .unwrap();
            let profile_error = profile_provider
                .fetch_enterprise_profile_arn_for_context(
                    &profile_context,
                    &profile_provider.runtime_config(),
                    "fake-machine",
                    None,
                )
                .await
                .unwrap_err();
            assert!(
                profile_error
                    .downcast_ref::<AuxiliaryConcurrencySaturated>()
                    .is_some()
            );
            assert_eq!(profile_provider.client_cache.lock().entries.len(), 1);
            drop(held_profile);

            let mut model_credential = fake_bad_request_credentials(1).remove(0);
            model_credential.proxy_url = Some(format!("http://127.0.0.1:{}", 32_000 + round));
            let (model_provider, model_manager) =
                fake_profile_provider(&server.base_url, vec![model_credential], None);
            model_manager
                .update_runtime_config(|config| {
                    config.auxiliary_upstream_max_concurrent_requests = 1;
                })
                .unwrap();
            let model_controller = model_manager.auxiliary_concurrency_controller();
            let held_model = model_controller
                .try_acquire(AuxiliaryConcurrencyKind::TokenRefresh)
                .unwrap();
            let model_context = model_manager
                .acquire_context_for_credential(1)
                .await
                .unwrap();
            let model_error = model_provider
                .list_available_models_for_context(model_context, "1.4.121")
                .await
                .unwrap_err();
            assert!(
                model_error
                    .downcast_ref::<AuxiliaryConcurrencySaturated>()
                    .is_some()
            );
            assert_eq!(model_provider.client_cache.lock().entries.len(), 1);
            drop(held_model);
        }
    }

    #[tokio::test]
    async fn auxiliary_focus_provider_client_cache_is_bounded_and_reuses_hot_keys_for_five_rounds()
    {
        let server = FakeBadRequestServer::start().await;
        for round in 0..5 {
            let (provider, _) =
                fake_profile_provider(&server.base_url, fake_bad_request_credentials(1), None);

            // This test validates cache size, LRU eviction, and OnceCell singleflight semantics.
            // It does not need to construct hundreds of real TLS clients. On macOS, each
            // reqwest::Client build can scan the system Keychain; doing that 1,000+ times made the
            // release gate spend minutes in local certificate loading. Pre-fill the cache with
            // ready cells and use the production builder only for the hot keys under test.
            let dummy_client = Client::builder()
                .no_proxy()
                .build()
                .expect("dummy cached client");
            {
                let mut cache = provider.client_cache.lock();
                let missing_entries = KIRO_CLIENT_CACHE_MAX_ENTRIES - cache.entries.len();
                for index in 0..missing_entries {
                    let proxy_url = format!("http://127.0.0.1:{}", 33_000 + round * 1_000 + index);
                    let key = Some(ProxyConfig::new(proxy_url));
                    let cell = Arc::new(OnceCell::new());
                    cell.set(dummy_client.clone())
                        .expect("test cache cell must be empty");
                    cache.clock = cache.clock.saturating_add(1);
                    let last_used = cache.clock;
                    cache.entries.insert(
                        key,
                        ProviderClientCacheEntry {
                            client: cell,
                            last_used,
                        },
                    );
                }
                assert_eq!(cache.entries.len(), KIRO_CLIENT_CACHE_MAX_ENTRIES);
            }

            let mut last_credential = fake_bad_request_credentials(1).remove(0);
            last_credential.proxy_url = Some(format!("http://127.0.0.1:{}", 39_000 + round));
            provider.client_for(&last_credential).unwrap();
            assert_eq!(
                provider.client_cache.lock().entries.len(),
                KIRO_CLIENT_CACHE_MAX_ENTRIES
            );
            assert_eq!(provider.client_cache_builds.load(Ordering::Acquire), 2);

            let key = last_credential.effective_proxy(None);
            let before = provider.client_cache.lock().entries[&key].client.clone();
            provider.client_for(&last_credential).unwrap();
            let after = provider.client_cache.lock().entries[&key].client.clone();
            assert!(Arc::ptr_eq(&before, &after));

            let mut shared_credential = fake_bad_request_credentials(1).remove(0);
            shared_credential.proxy_url = Some(format!("http://127.0.0.1:{}", 40_000 + round));
            let builds_before = provider.client_cache_builds.load(Ordering::Acquire);
            let barrier = Arc::new(std::sync::Barrier::new(32));
            let threads = (0..32)
                .map(|_| {
                    let provider = provider.clone();
                    let credential = shared_credential.clone();
                    let barrier = barrier.clone();
                    std::thread::spawn(move || {
                        barrier.wait();
                        provider.client_for(&credential)
                    })
                })
                .collect::<Vec<_>>();
            for thread in threads {
                thread.join().unwrap().unwrap();
            }
            assert_eq!(
                provider.client_cache_builds.load(Ordering::Acquire),
                builds_before + 1
            );
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn auxiliary_focus_profile_discovery_is_accounted_separately_from_inference_budget_for_five_rounds()
     {
        let server = FakeBadRequestServer::start().await;
        for round in 1..=5 {
            let token = format!("budget-profile-{round}");
            let (provider, _manager) = fake_profile_provider(
                &server.base_url,
                vec![fake_external_idp_credential(1, &token)],
                None,
            );
            let request_body = serde_json::json!({
                "testScenario": "generic_body_invalid",
                "conversationState": {
                    "conversationId": format!("profile-budget-{round}"),
                    "currentMessage": {
                        "userInputMessage": {
                            "content": "test",
                            "modelId": "claude-sonnet-4"
                        }
                    }
                }
            })
            .to_string();
            let budget = Arc::new(InferenceAttemptBudget::new(4));
            provider
                .call_api_with_context_with_request_id_and_attempt_budget(
                    &request_body,
                    Some("req-profile-budget"),
                    AcquireMode::WaitForCapacity,
                    1,
                    Some("claude-sonnet-4"),
                    budget.clone(),
                    false,
                )
                .await
                .err()
                .expect("controlled inference endpoint returns deterministic 400");

            let inference = budget.snapshot();
            assert_eq!(inference.consumed, 1, "round {round}");
            assert_eq!(inference.local_attempts, 1, "round {round}");
            assert_eq!(inference.external_attempts, 0, "round {round}");
            let request_auxiliary = budget.auxiliary_snapshot();
            assert_eq!(request_auxiliary.consumed, 1, "round {round}");
            assert_eq!(
                request_auxiliary.profile_discovery_attempts, 1,
                "round {round}"
            );
            assert_eq!(request_auxiliary.token_refresh_attempts, 0, "round {round}");
            let auxiliary = provider.profile_arn_discovery_metrics();
            assert_eq!(auxiliary.upstream_attempts, 1, "round {round}");
            assert_eq!(auxiliary.successes, 1, "round {round}");
            assert_eq!(server.state.profile_hits(&token), 1, "round {round}");
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn model_discovery_fanout_is_bounded_and_concurrent_runs_are_rejected() {
        const SCENARIO: &str = "model_discovery_failure";
        let server = FakeBadRequestServer::start().await;
        let mut config = Config::default();
        config.kiro_upstream_base_url = Some(server.base_url.clone());
        config.kiro_upstream_response_timeout_secs = 2;
        let mut credentials = fake_bad_request_credentials(60);
        for (index, credential) in credentials.iter_mut().enumerate() {
            credential.subscription_title = Some(format!("capability-class-{index}"));
        }
        // One representative per cohort, capped by what a round's HTTP budget can carry.
        let expected_attempts = credentials.len().clamp(
            MODEL_DISCOVERY_MAX_CREDENTIAL_ATTEMPTS,
            MODEL_DISCOVERY_MAX_HTTP_SENDS.saturating_sub(4),
        );
        let manager = Arc::new(
            MultiTokenManager::new(config, credentials, None, None, false)
                .expect("fake model discovery token manager"),
        );
        let mut endpoints: HashMap<String, Arc<dyn KiroEndpoint>> = HashMap::new();
        endpoints.insert("ide".to_string(), Arc::new(IdeEndpoint));
        let provider = Arc::new(KiroProvider::with_proxy(
            manager,
            direct_proxy(),
            endpoints,
            "ide".to_string(),
        ));

        for round in 1..=5 {
            let hits_before = server.state.scenario_hits(SCENARIO);
            let running_provider = provider.clone();
            let running =
                tokio::spawn(async move { running_provider.list_available_models().await });
            tokio::time::timeout(std::time::Duration::from_secs(1), async {
                while server.state.scenario_hits(SCENARIO) == hits_before {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("first model discovery request should reach the fake upstream");

            let concurrent_error = provider
                .list_available_models()
                .await
                .expect_err("concurrent model discovery must be rejected");
            assert!(
                concurrent_error.to_string().contains("already in progress"),
                "round {round}: {concurrent_error}"
            );

            let bounded_error = running
                .await
                .expect("model discovery task should join")
                .expect_err("controlled upstream always fails");
            assert!(
                bounded_error
                    .to_string()
                    .contains(&format!("{expected_attempts}/60")),
                "round {round}: {bounded_error}"
            );
            assert_eq!(
                server.state.scenario_hits(SCENARIO) - hits_before,
                expected_attempts,
                "round {round}: auxiliary fan-out must not scale with account count"
            );
        }
    }

    #[test]
    fn model_discovery_reasoning_contract_intersects_or_rejects_heterogeneous_cohorts_five_rounds()
    {
        fn schema(field: &str, efforts: &[&str], default: Option<&str>) -> serde_json::Value {
            let mut effort = serde_json::json!({"type": "string", "enum": efforts});
            if let Some(default) = default {
                effort["default"] = serde_json::json!(default);
            }
            serde_json::json!({
                "type": "object",
                "properties": {
                    (field): {
                        "type": "object",
                        "properties": {"effort": effort}
                    }
                }
            })
        }
        fn model(schema: Option<serde_json::Value>) -> KiroAvailableModel {
            KiroAvailableModel {
                model_id: "claude-cohort-test".to_string(),
                additional_model_request_fields_schema: schema,
                ..Default::default()
            }
        }

        for round in 0..5 {
            let common = super::merge_model_discovery_catalogs(
                vec![
                    vec![model(Some(schema(
                        "output_config",
                        &["low", "high", "max"],
                        Some("high"),
                    )))],
                    vec![model(Some(schema(
                        "output_config",
                        &["medium", "high", "max"],
                        Some("high"),
                    )))],
                ],
                true,
            );
            let capability =
                crate::anthropic::model_capabilities::KiroReasoningFieldCapability::from_schema(
                    common[0]
                        .additional_model_request_fields_schema
                        .as_ref()
                        .expect("common schema"),
                )
                .unwrap_or_else(|| panic!("round {round}: common capability"));
            assert_eq!(capability.efforts, ["high", "max"].map(str::to_string));
            assert_eq!(capability.default_effort.as_deref(), Some("high"));

            let default_mismatch = super::merge_model_discovery_catalogs(
                vec![
                    vec![model(Some(schema(
                        "output_config",
                        &["high", "max"],
                        Some("high"),
                    )))],
                    vec![model(Some(schema(
                        "output_config",
                        &["high", "max"],
                        Some("max"),
                    )))],
                ],
                true,
            );
            let capability =
                crate::anthropic::model_capabilities::KiroReasoningFieldCapability::from_schema(
                    default_mismatch[0]
                        .additional_model_request_fields_schema
                        .as_ref()
                        .expect("default mismatch schema"),
                )
                .unwrap_or_else(|| panic!("round {round}: default intersection"));
            assert_eq!(capability.default_effort, None);

            let unsafe_catalogs = vec![
                vec![model(Some(schema(
                    "output_config",
                    &["high"],
                    Some("high"),
                )))],
                vec![model(Some(schema("reasoning", &["high"], Some("high"))))],
            ];
            let merged = super::merge_model_discovery_catalogs(unsafe_catalogs, true);
            let target = merged
                .iter()
                .find(|model| model.model_id == "claude-cohort-test")
                .unwrap_or_else(|| panic!("round {round}: target model"));
            assert_eq!(
                target.additional_model_request_fields_schema,
                Some(serde_json::Value::Null),
                "round {round}: heterogeneous path must fail closed"
            );

            // A credential whose catalog does not list the model must not veto the models the
            // other credentials do advertise: the contract is intersected over the catalogs that
            // carry it.
            let missing_in_one = super::merge_model_discovery_catalogs(
                vec![
                    vec![model(Some(schema(
                        "output_config",
                        &["high"],
                        Some("high"),
                    )))],
                    vec![KiroAvailableModel {
                        model_id: "other-model".to_string(),
                        ..Default::default()
                    }],
                ],
                true,
            );
            let target = missing_in_one
                .iter()
                .find(|model| model.model_id == "claude-cohort-test")
                .unwrap_or_else(|| panic!("round {round}: single-catalog target"));
            let capability =
                crate::anthropic::model_capabilities::KiroReasoningFieldCapability::from_schema(
                    target
                        .additional_model_request_fields_schema
                        .as_ref()
                        .expect("round {round}: partial cohort keeps the capability"),
                )
                .unwrap_or_else(|| panic!("round {round}: partial cohort capability"));
            assert_eq!(capability.efforts, ["high"].map(str::to_string));

            let absent = super::merge_model_discovery_catalogs(
                vec![
                    vec![model(Some(schema(
                        "output_config",
                        &["high"],
                        Some("high"),
                    )))],
                    vec![model(None)],
                ],
                true,
            );
            assert!(absent[0].additional_model_request_fields_schema.is_none());

            let incomplete = super::merge_model_discovery_catalogs(
                vec![vec![model(Some(schema(
                    "output_config",
                    &["high"],
                    Some("high"),
                )))]],
                false,
            );
            assert_eq!(
                incomplete[0].additional_model_request_fields_schema,
                Some(serde_json::Value::Null),
                "round {round}: partial cohort observation"
            );
        }
    }

    #[test]
    fn model_capability_cohort_keys_scale_by_class_not_account_count_five_rounds() {
        let mut credentials = fake_bad_request_credentials(4_096);
        for (index, credential) in credentials.iter_mut().enumerate() {
            credential.subscription_title = Some(format!("class-{}", index % 3));
        }
        let manager = MultiTokenManager::new(Config::default(), credentials, None, None, false)
            .expect("large capability cohort fixture");
        for round in 0..5 {
            assert_eq!(
                manager.local_model_capability_cohorts().len(),
                3,
                "round {round}: 4096 accounts collapse to three static cohorts"
            );
        }
        let hot_keys = manager.local_model_capability_cohort_keys();
        for _ in 0..10_000 {
            let read = manager.local_model_capability_cohort_keys();
            assert!(Arc::ptr_eq(&hot_keys, &read));
        }
        assert_eq!(manager.model_capability_cohort_rebuilds(), 1);
        manager
            .update_runtime_config(|config| {
                config.api_region = Some("eu-west-1".to_string());
            })
            .expect("mutate capability cohort config");
        let rebuilt_keys = manager.local_model_capability_cohort_keys();
        assert!(!Arc::ptr_eq(&hot_keys, &rebuilt_keys));
        assert_eq!(manager.model_capability_cohort_rebuilds(), 2);

        let sixty = MultiTokenManager::new(
            Config::default(),
            fake_bad_request_credentials(60),
            None,
            None,
            false,
        )
        .expect("60-account cohort fixture");
        let sixty_one = MultiTokenManager::new(
            Config::default(),
            fake_bad_request_credentials(61),
            None,
            None,
            false,
        )
        .expect("same-cohort account addition fixture");
        assert_eq!(
            sixty
                .local_model_capability_cohorts()
                .iter()
                .map(|cohort| cohort.key.clone())
                .collect::<Vec<_>>(),
            sixty_one
                .local_model_capability_cohorts()
                .iter()
                .map(|cohort| cohort.key.clone())
                .collect::<Vec<_>>()
        );

        for round in 0..5 {
            for mutate in 0..4 {
                let mut credentials = fake_bad_request_credentials(2);
                match mutate {
                    // 协议改造后全局默认端点是 cli；用 runtime 保证与默认端点族不同。
                    0 => credentials[1].endpoint = Some("runtime".to_string()),
                    1 => credentials[1].api_region = Some("eu-west-1".to_string()),
                    2 => credentials[1].subscription_title = Some("KIRO FREE".to_string()),
                    _ => credentials[1].supported_models = vec!["claude-haiku-4.5".to_string()],
                }
                let manager =
                    MultiTokenManager::new(Config::default(), credentials, None, None, false)
                        .expect("heterogeneous cohort fixture");
                assert_eq!(
                    manager.local_model_capability_cohorts().len(),
                    2,
                    "round {round}: endpoint/region/subscription/model support class {mutate}"
                );
            }
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn model_discovery_pagination_success_cycle_and_whole_run_budget_repeat_five_rounds() {
        let server = FakeBadRequestServer::start().await;

        let success =
            fake_model_discovery_provider(&server.base_url, ["pagination-success".to_string()]);
        for round in 1..=5 {
            let hits_before = server
                .state
                .scenario_hits("model_discovery_pagination_success");
            let models = success
                .list_available_models()
                .await
                .unwrap_or_else(|error| panic!("round {round}: pagination failed: {error}"));
            assert_eq!(
                models
                    .iter()
                    .map(|model| model.model_id.as_str())
                    .collect::<Vec<_>>(),
                vec!["success-model-0", "success-model-1", "success-model-2"],
                "round {round}"
            );
            assert_eq!(
                server
                    .state
                    .scenario_hits("model_discovery_pagination_success")
                    - hits_before,
                3,
                "round {round}"
            );
        }

        let cyclic =
            fake_model_discovery_provider(&server.base_url, ["pagination-cycle".to_string()]);
        for round in 1..=5 {
            let hits_before = server
                .state
                .scenario_hits("model_discovery_pagination_cycle");
            let error = cyclic
                .list_available_models()
                .await
                .expect_err("repeated pagination token must fail closed");
            assert!(
                error.to_string().contains("repeated pagination token"),
                "round {round}: {error}"
            );
            assert_eq!(
                server
                    .state
                    .scenario_hits("model_discovery_pagination_cycle")
                    - hits_before,
                2,
                "round {round}"
            );
        }

        let endless = fake_model_discovery_provider(
            &server.base_url,
            (0..MODEL_DISCOVERY_MAX_CREDENTIAL_ATTEMPTS)
                .map(|index| format!("pagination-endless-{index}")),
        );
        for round in 1..=5 {
            let hits_before = server
                .state
                .scenario_hits("model_discovery_pagination_endless");
            let error = endless
                .list_available_models()
                .await
                .expect_err("endless pagination must exhaust the whole-run send budget");
            assert!(
                error.to_string().contains("HTTP send budget exhausted"),
                "round {round}: {error}"
            );
            assert_eq!(
                server
                    .state
                    .scenario_hits("model_discovery_pagination_endless")
                    - hits_before,
                MODEL_DISCOVERY_MAX_HTTP_SENDS,
                "round {round}: send count must not multiply by credential count"
            );
        }
    }

    #[tokio::test]
    async fn model_discovery_uses_same_account_endpoint_fallback_and_shared_run_budget() {
        let server = FakeBadRequestServer::start().await;
        let mut config = Config::default();
        config.default_endpoint = "ide".to_string();
        config.kiro_upstream_base_url = Some(server.base_url.clone());
        config.kiro_upstream_response_timeout_secs = 2;
        config.kiro_endpoint_fallback_enabled = true;
        // runtime 域名不提供 ListAvailableModels，模型列表备用端点用 codewhisperer（独立 host）。
        config.kiro_endpoint_fallback_order = vec!["codewhisperer".to_string()];
        let credentials = vec![KiroCredentials {
            id: Some(1),
            access_token: Some("models-endpoint-fallback-token".to_string()),
            expires_at: Some((Utc::now() + Duration::hours(1)).to_rfc3339()),
            auth_method: Some("social".to_string()),
            profile_arn: Some(
                "arn:aws:codewhisperer:us-east-1:123456789012:profile/MODEL_FALLBACK".to_string(),
            ),
            ..Default::default()
        }];
        let manager = Arc::new(
            MultiTokenManager::new(config, credentials, None, None, false)
                .expect("model endpoint fallback manager"),
        );
        let mut endpoints: HashMap<String, Arc<dyn KiroEndpoint>> = HashMap::new();
        endpoints.insert("ide".to_string(), Arc::new(IdeEndpoint));
        endpoints.insert(
            "codewhisperer".to_string(),
            Arc::new(crate::kiro::endpoint::CodewhispererEndpoint::new()),
        );
        let provider =
            KiroProvider::with_proxy(manager, direct_proxy(), endpoints, "ide".to_string());

        let models = provider
            .list_available_models_for_credential(1)
            .await
            .expect("codewhisperer endpoint should recover model discovery");

        assert_eq!(
            models
                .iter()
                .map(|model| model.model_id.as_str())
                .collect::<Vec<_>>(),
            vec!["fallback-model"]
        );
        assert_eq!(
            server
                .state
                .scenario_hits("model_discovery_endpoint_fallback"),
            2,
            "primary 502 and same-account fallback are two physical sends"
        );
    }

    #[tokio::test]
    async fn model_discovery_region_fallback_is_bounded_and_respects_profile_region() {
        let server = FakeBadRequestServer::start().await;
        let mut config = Config::default();
        config.kiro_upstream_base_url = Some(server.base_url.clone());
        config.kiro_upstream_response_timeout_secs = 2;
        config.kiro_upstream_region_rotation_enabled = true;
        config.kiro_region_profile_arn_mismatch_allowed = true;
        config.kiro_endpoint_fallback_enabled = false;
        let credentials = KiroCredentials {
            id: Some(1),
            access_token: Some("models-region-fallback-token".to_string()),
            expires_at: Some((Utc::now() + Duration::hours(1)).to_rfc3339()),
            auth_method: Some("social".to_string()),
            ..Default::default()
        };
        let manager = Arc::new(
            MultiTokenManager::new(config.clone(), vec![credentials], None, None, false)
                .expect("model region fallback manager"),
        );
        let mut endpoints: HashMap<String, Arc<dyn KiroEndpoint>> = HashMap::new();
        endpoints.insert("ide".to_string(), Arc::new(IdeEndpoint));
        let provider =
            KiroProvider::with_proxy(manager, direct_proxy(), endpoints, "ide".to_string());

        let models = provider
            .list_available_models_for_credential(1)
            .await
            .expect("alternate Region should recover model discovery");
        assert_eq!(models[0].model_id, "region-fallback-model");
        assert_eq!(
            server
                .state
                .scenario_hits("model_discovery_region_fallback"),
            2,
            "primary 502 then alternate Region 200"
        );
        assert_eq!(
            server.state.scenario_hits("model_discovery_region_success"),
            1
        );

        let mut blocked_config = config;
        blocked_config.kiro_region_profile_arn_mismatch_allowed = false;
        let blocked_credentials = KiroCredentials {
            id: Some(2),
            access_token: Some("models-region-fallback-blocked-token".to_string()),
            expires_at: Some((Utc::now() + Duration::hours(1)).to_rfc3339()),
            auth_method: Some("social".to_string()),
            profile_arn: Some(
                "arn:aws:codewhisperer:us-east-1:123456789012:profile/BLOCKED".to_string(),
            ),
            ..Default::default()
        };
        let manager = Arc::new(
            MultiTokenManager::new(blocked_config, vec![blocked_credentials], None, None, false)
                .expect("profile region guard manager"),
        );
        let mut endpoints: HashMap<String, Arc<dyn KiroEndpoint>> = HashMap::new();
        endpoints.insert("ide".to_string(), Arc::new(IdeEndpoint));
        let provider =
            KiroProvider::with_proxy(manager, direct_proxy(), endpoints, "ide".to_string());
        let error = provider
            .list_available_models_for_credential(2)
            .await
            .expect_err("Profile ARN region mismatch must not try the alternate Region");
        assert!(error.to_string().contains("ListAvailableModels failed"));
        assert_eq!(
            server
                .state
                .scenario_hits("model_discovery_region_fallback"),
            3,
            "the second credential sends only its primary Region request"
        );
    }

    async fn call_fake_bad_request_provider(
        server: &FakeBadRequestServer,
        scenario: &str,
        pool_size: usize,
        round: usize,
        prompt_logic_retry_enabled: bool,
    ) -> (usize, Vec<crate::kiro::call_trace::KiroCredentialAttempt>) {
        call_fake_bad_request_provider_with_credentials(
            server,
            scenario,
            fake_bad_request_credentials(pool_size),
            round,
            prompt_logic_retry_enabled,
        )
        .await
    }

    async fn call_fake_bad_request_provider_with_credentials(
        server: &FakeBadRequestServer,
        scenario: &str,
        credentials: Vec<KiroCredentials>,
        round: usize,
        prompt_logic_retry_enabled: bool,
    ) -> (usize, Vec<crate::kiro::call_trace::KiroCredentialAttempt>) {
        let pool_size = credentials.len();
        let hits_before = server.state.scenario_hits(scenario);
        let total_hits_before = server.state.total_hits.load(Ordering::Relaxed);
        let mut config = Config::default();
        config.kiro_upstream_base_url = Some(server.base_url.clone());
        config.kiro_upstream_response_timeout_secs = 2;
        config.credential_retry_max_attempts = 100;
        config.credential_prompt_logic_retry_enabled = prompt_logic_retry_enabled;
        config.credential_prompt_logic_retry_max_attempts = 100;
        let manager = Arc::new(
            MultiTokenManager::new(config, credentials, None, None, false)
                .expect("fake provider token manager"),
        );
        let mut endpoints: HashMap<String, Arc<dyn KiroEndpoint>> = HashMap::new();
        endpoints.insert("ide".to_string(), Arc::new(IdeEndpoint));
        let provider =
            KiroProvider::with_proxy(manager, direct_proxy(), endpoints, "ide".to_string());
        let request_body = serde_json::json!({
            "testScenario": scenario,
            "conversationState": {
                "conversationId": format!("bad-request-{scenario}-{pool_size}-{round}"),
                "currentMessage": {
                    "userInputMessage": {
                        "content": "test",
                        "modelId": "claude-sonnet-4"
                    }
                }
            }
        })
        .to_string();
        let budget = Arc::new(InferenceAttemptBudget::new(4));
        let error = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            provider.call_api_with_context_with_request_id_and_attempt_budget(
                &request_body,
                Some("req-fake-bad-request"),
                AcquireMode::WaitForCapacity,
                1,
                Some("claude-sonnet-4"),
                budget.clone(),
                false,
            ),
        )
        .await
        .expect("fake bad-request provider call timed out")
        .err()
        .expect("fake upstream always returns 400");
        let hits = server.state.scenario_hits(scenario) - hits_before;
        assert_eq!(
            server.state.total_hits.load(Ordering::Relaxed) - total_hits_before,
            hits,
            "unexpected auxiliary upstream hit for {scenario}, pool {pool_size}, round {round}"
        );
        let snapshot = budget.snapshot();
        assert_eq!(snapshot.consumed as usize, hits);
        assert_eq!(snapshot.local_attempts as usize, hits);
        assert_eq!(snapshot.external_attempts, 0);
        (hits, KiroProvider::attempts_from_error(&error))
    }

    async fn call_free_model_filter_provider(
        server: &FakeBadRequestServer,
        scenario: &str,
        account_models_by_credential: &[&[&str]],
    ) -> (
        usize,
        usize,
        Vec<crate::kiro::call_trace::KiroCredentialAttempt>,
    ) {
        let mut config = Config::default();
        config.kiro_upstream_base_url = Some(server.base_url.clone());
        config.kiro_upstream_response_timeout_secs = 2;
        config.credential_retry_max_attempts = 20;
        config.subscription_model_lists.insert(
            "free".to_string(),
            crate::model::config::SubscriptionModelList {
                models: vec!["claude-sonnet-4".to_string()],
                source: "manual".to_string(),
                updated_at: None,
                source_credential_id: None,
                metadata: Default::default(),
            },
        );
        let mut credentials = fake_bad_request_credentials(4);
        for (index, credential) in credentials.iter_mut().enumerate() {
            credential.subscription_title = Some("KIRO FREE".to_string());
            credential.supported_models = account_models_by_credential
                .get(index)
                .copied()
                .unwrap_or_default()
                .iter()
                .map(|model| (*model).to_string())
                .collect();
            credential.profile_arn = Some(
                "arn:aws:codewhisperer:us-east-1:123456789012:profile/FREE_MODEL_FILTER"
                    .to_string(),
            );
        }
        let manager = Arc::new(
            MultiTokenManager::new(config, credentials, None, None, false)
                .expect("Free model-filter token manager"),
        );
        let mut endpoints: HashMap<String, Arc<dyn KiroEndpoint>> = HashMap::new();
        endpoints.insert("ide".to_string(), Arc::new(IdeEndpoint));
        let provider =
            KiroProvider::with_proxy(manager, direct_proxy(), endpoints, "ide".to_string());
        let request_body = serde_json::json!({
            "testScenario": scenario,
            "conversationState": {
                "conversationId": format!("free-model-filter-{scenario}"),
                "currentMessage": {
                    "userInputMessage": {
                        "content": "test",
                        "modelId": "claude-sonnet-4"
                    }
                }
            }
        })
        .to_string();
        let budget = Arc::new(InferenceAttemptBudget::new(4));
        let hits_before = server.state.scenario_hits(scenario);
        let total_hits_before = server.state.total_hits.load(Ordering::Relaxed);
        let error = match provider
            .call_api_with_context_with_request_id_and_attempt_budget(
                &request_body,
                Some("req-free-model-filter"),
                AcquireMode::WaitForCapacity,
                1,
                Some("claude-sonnet-4"),
                budget.clone(),
                false,
            )
            .await
        {
            Ok(_) => panic!("fake upstream must return a controlled error"),
            Err(error) => error,
        };
        let hits = server.state.scenario_hits(scenario) - hits_before;
        assert_eq!(
            server.state.total_hits.load(Ordering::Relaxed) - total_hits_before,
            hits,
            "Free model-filter request must not cause auxiliary upstream calls"
        );
        (
            hits,
            budget.snapshot().consumed as usize,
            KiroProvider::attempts_from_error(&error),
        )
    }

    fn fake_thinking_signature_provider(
        base_url: &str,
        pool_size: usize,
    ) -> (KiroProvider, Arc<MultiTokenManager>) {
        let mut config = Config::default();
        config.kiro_upstream_base_url = Some(base_url.to_string());
        config.kiro_upstream_response_timeout_secs = 2;
        config.credential_retry_max_attempts = 100;
        config.credential_rate_limit_cooldown_secs = 60;
        config.credential_server_error_cooldown_secs = 60;
        config.credential_network_error_cooldown_secs = 60;
        config.credential_protocol_error_cooldown_secs = 60;
        config.credential_cooldown_jitter_percent = 0;
        let manager = Arc::new(
            MultiTokenManager::new(
                config,
                fake_bad_request_credentials(pool_size),
                None,
                None,
                false,
            )
            .expect("thinking signature retry token manager"),
        );
        let mut endpoints: HashMap<String, Arc<dyn KiroEndpoint>> = HashMap::new();
        endpoints.insert("ide".to_string(), Arc::new(IdeEndpoint));
        (
            KiroProvider::with_proxy(
                manager.clone(),
                direct_proxy(),
                endpoints,
                "ide".to_string(),
            ),
            manager,
        )
    }

    fn thinking_signature_request_body(scenario: &str, round: usize) -> String {
        serde_json::json!({
            "testScenario": scenario,
            "secretMarker": format!("PRIVATE_SIGNATURE_RESPONSE_{scenario}_{round}"),
            "keepMarker": format!("KEEP_SIGNATURE_REQUEST_{scenario}_{round}"),
            "conversationState": {
                "conversationId": format!("thinking-signature-{scenario}-{round}"),
                "history": [{
                    "assistantResponseMessage": {
                        "content": format!("visible-history-{round}"),
                        "toolUses": [{
                            "toolUseId": format!("tool-{round}"),
                            "name": "read",
                            "input": {"path": "README.md"}
                        }],
                        "reasoningContent": {
                            "reasoningText": {
                                "text": format!("private-thought-{round}"),
                                "signature": format!("invalid-signature-{round}")
                            }
                        }
                    }
                }],
                "currentMessage": {
                    "userInputMessage": {
                        "content": "continue",
                        "modelId": "claude-sonnet-4"
                    }
                }
            }
        })
        .to_string()
    }

    fn strip_reasoning_content_for_provider_test(body: &str) -> String {
        let mut value: serde_json::Value =
            serde_json::from_str(body).expect("thinking signature fixture is JSON");
        let history = value
            .pointer_mut("/conversationState/history")
            .and_then(serde_json::Value::as_array_mut)
            .expect("thinking signature fixture history");
        for message in history {
            if let Some(assistant) = message
                .get_mut("assistantResponseMessage")
                .and_then(serde_json::Value::as_object_mut)
            {
                assistant.remove("reasoningContent");
            }
        }
        serde_json::to_string(&value).expect("serialize stripped thinking signature fixture")
    }

    async fn call_thinking_signature_retry<F>(
        provider: &KiroProvider,
        request_body: &str,
        is_stream: bool,
        budget: Arc<InferenceAttemptBudget>,
        preserve_external_attempt: bool,
        max_sends: Option<usize>,
        retry_body_builder: F,
    ) -> anyhow::Result<(u64, Vec<crate::kiro::call_trace::KiroCredentialAttempt>)>
    where
        F: FnOnce() -> anyhow::Result<String> + Send,
    {
        if is_stream {
            let response = provider
                .call_api_stream_with_request_id_and_thinking_signature_retry(
                    request_body,
                    Some("req-thinking-signature-test"),
                    AcquireMode::WaitForCapacity,
                    1,
                    Some("claude-sonnet-4"),
                    budget,
                    preserve_external_attempt,
                    max_sends,
                    retry_body_builder,
                )
                .await?;
            let (_, completion) = response.into_parts();
            let credential_id = completion.credential_id();
            let attempts = completion.attempts().to_vec();
            completion.report_success();
            Ok((credential_id, attempts))
        } else {
            let response = provider
                .call_api_with_context_with_request_id_and_thinking_signature_retry(
                    request_body,
                    Some("req-thinking-signature-test"),
                    AcquireMode::WaitForCapacity,
                    1,
                    Some("claude-sonnet-4"),
                    budget,
                    preserve_external_attempt,
                    max_sends,
                    retry_body_builder,
                )
                .await?;
            let (_, completion) = response.into_parts();
            let credential_id = completion.credential_id();
            let attempts = completion.attempts().to_vec();
            completion.report_success();
            Ok((credential_id, attempts))
        }
    }

    fn assert_signature_retry_did_not_cool_down(manager: &MultiTokenManager, context: &str) {
        let snapshot = manager.snapshot();
        assert!(
            snapshot.entries.iter().all(|entry| !entry.cooled_down),
            "{context}: thinking signature compatibility retry must not cool credentials"
        );
        assert!(
            snapshot
                .entries
                .iter()
                .all(|entry| entry.last_error_kind.is_none()),
            "{context}: compatibility retry must not record transient failure kinds"
        );
    }

    struct ProviderFailureOutcome {
        marker: String,
        error_text: String,
        attempts: Vec<crate::kiro::call_trace::KiroCredentialAttempt>,
        consumed_sends: usize,
        scheduler_snapshot: String,
        cooldown_kinds: Vec<Option<String>>,
        cooldown_reasons: Vec<String>,
        cooled_down: Vec<bool>,
    }

    const PROVIDER_FAILURE_MATRIX_MAX_IN_FLIGHT: usize = 4;

    async fn call_fake_provider_failure(
        server: &FakeBadRequestServer,
        scenario: &str,
        pool_size: usize,
        round: usize,
        is_stream: bool,
        response_timeout_secs: u64,
    ) -> ProviderFailureOutcome {
        call_fake_provider_failure_with(
            server,
            scenario,
            pool_size,
            round,
            is_stream,
            response_timeout_secs,
            |_| {},
        )
        .await
    }

    async fn call_fake_provider_failure_with(
        server: &FakeBadRequestServer,
        scenario: &str,
        pool_size: usize,
        round: usize,
        is_stream: bool,
        response_timeout_secs: u64,
        configure: impl FnOnce(&mut Config),
    ) -> ProviderFailureOutcome {
        let marker = format!(
            "PRIVATE_PROVIDER_MARKER_{scenario}_{pool_size}_{round}_{}",
            if is_stream { "stream" } else { "nonstream" }
        );
        let mut config = Config::default();
        config.kiro_upstream_base_url = Some(server.base_url.clone());
        config.kiro_upstream_response_timeout_secs = response_timeout_secs;
        config.credential_retry_max_attempts = 100;
        config.credential_rate_limit_cooldown_secs = 60;
        config.credential_server_error_cooldown_secs = 60;
        config.credential_network_error_cooldown_secs = 60;
        config.credential_protocol_error_cooldown_secs = 60;
        config.credential_auth_error_cooldown_secs = 60;
        config.credential_max_cooldown_secs = 60;
        config.credential_cooldown_jitter_percent = 0;
        configure(&mut config);
        let manager = Arc::new(
            MultiTokenManager::new(
                config,
                fake_bad_request_credentials(pool_size),
                None,
                None,
                false,
            )
            .expect("provider failure token manager"),
        );
        let provider = ide_provider_off_runtime(manager.clone()).await;
        let request_body = serde_json::json!({
            "testScenario": scenario,
            "secretMarker": marker,
            "conversationState": {
                "conversationId": format!("provider-failure-{scenario}-{pool_size}-{round}-{is_stream}"),
                "currentMessage": {
                    "userInputMessage": {
                        "content": "test",
                        "modelId": "claude-sonnet-4"
                    }
                }
            }
        })
        .to_string();
        let budget = Arc::new(InferenceAttemptBudget::new(4));
        let call = async {
            if is_stream {
                provider
                    .call_api_stream_with_request_id_and_attempt_budget(
                        &request_body,
                        Some("req-provider-failure"),
                        AcquireMode::WaitForCapacity,
                        1,
                        Some("claude-sonnet-4"),
                        budget.clone(),
                        false,
                    )
                    .await
                    .map(|_| ())
            } else {
                provider
                    .call_api_with_context_with_request_id_and_attempt_budget(
                        &request_body,
                        Some("req-provider-failure"),
                        AcquireMode::WaitForCapacity,
                        1,
                        Some("claude-sonnet-4"),
                        budget.clone(),
                        false,
                    )
                    .await
                    .map(|_| ())
            }
        };
        let error = tokio::time::timeout(std::time::Duration::from_secs(30), call)
            .await
            .unwrap_or_else(|_| {
                panic!(
                    "provider failure call timed out: scenario={scenario} stream={is_stream} pool={pool_size} round={round}"
                )
            })
            .expect_err("controlled provider upstream must fail");
        let attempts = KiroProvider::attempts_from_error(&error);
        let budget_snapshot = budget.snapshot();
        let snapshot = manager.snapshot();
        let scheduler_snapshot =
            serde_json::to_string(&snapshot).expect("serialize provider scheduler snapshot");
        let cooldown_kinds = snapshot
            .entries
            .iter()
            .map(|entry| entry.last_error_kind.clone())
            .collect();
        let cooldown_reasons = snapshot
            .entries
            .iter()
            .flat_map(|entry| entry.cooldowns.iter())
            .filter_map(|cooldown| cooldown.reason.clone())
            .collect();
        let cooled_down = snapshot
            .entries
            .iter()
            .map(|entry| entry.cooled_down)
            .collect();
        ProviderFailureOutcome {
            marker,
            error_text: error.to_string(),
            attempts,
            consumed_sends: budget_snapshot.consumed as usize,
            scheduler_snapshot,
            cooldown_kinds,
            cooldown_reasons,
            cooled_down,
        }
    }

    #[test]
    fn extracts_model_and_conversation_id_from_kiro_request() {
        let body = r#"{
            "conversationState": {
                "conversationId": "session-123",
                "currentMessage": {
                    "userInputMessage": {
                        "modelId": "claude-opus-4"
                    }
                }
            }
        }"#;

        assert_eq!(
            KiroProvider::test_extract_conversation_id_from_request(body).as_deref(),
            Some("session-123")
        );
        assert_eq!(
            KiroProvider::test_extract_model_from_request(body).as_deref(),
            Some("claude-opus-4")
        );
    }

    #[test]
    fn ignores_blank_conversation_id() {
        let body = r#"{"conversationState":{"conversationId":"  "}}"#;

        assert_eq!(
            KiroProvider::test_extract_conversation_id_from_request(body),
            None
        );
    }

    #[test]
    fn credential_log_label_always_includes_id() {
        assert_eq!(KiroProvider::format_credential_log_label(6, None), "#6");
        assert_eq!(
            KiroProvider::format_credential_log_label(6, Some("prevotrj@gmail.com".to_string())),
            "#6 prevotrj@gmail.com"
        );
        assert_eq!(
            KiroProvider::format_credential_log_label(6, Some("#6 custom".to_string())),
            "#6 custom"
        );
    }

    #[test]
    fn responses_account_signals_do_not_confuse_transient_and_terminal_failures() {
        let detect = KiroProvider::detect_risk_control_error;
        for (code, reason) in [
            (
                "kiro:account_suspended",
                CredentialRiskControlReason::AccountSuspended,
            ),
            (
                "kiro:temporarily_suspended",
                CredentialRiskControlReason::TemporarilySuspended,
            ),
            (
                "kiro:account_locked",
                CredentialRiskControlReason::AccountLocked,
            ),
        ] {
            let body = serde_json::json!({"error":{"code":code}}).to_string();
            assert_eq!(detect(StatusCode::FORBIDDEN, &body), Some(reason));
        }
        let quota = |body| {
            KiroProvider::is_quota_exhausted_response(
                &IdeEndpoint,
                StatusCode::TOO_MANY_REQUESTS,
                body,
            )
        };
        assert!(quota(r#"{"error":{"code":"kiro:monthly_request_count"}}"#));
        assert!(!quota(
            r#"{"error":{"code":"kiro:user_request_rate_exceeded"}}"#
        ));
        assert!(!quota(r#"{"error":{"type":"insufficient_quota"}}"#));
        let restricted = r#"{"error":{"code":"kiro:model_access_restricted"}}"#;
        assert!(KiroProvider::explicit_model_access_error(restricted));
        assert_eq!(
            KiroProvider::classify_bad_request_reason(restricted),
            "model_unavailable_bad_request"
        );
        assert!(!KiroProvider::explicit_model_access_error(
            r#"{"message":"model_access_restricted"}"#
        ));
        assert!(!KiroProvider::explicit_model_access_error(
            r#"{"error":{"code":"invalid_token"}}"#
        ));
        assert!(!KiroProvider::explicit_model_access_error(
            r#"{"error":{"code":"kiro:model_temporarily_unavailable"}}"#
        ));
    }

    #[test]
    fn detects_risk_controlled_upstream_errors() {
        assert_eq!(
            KiroProvider::detect_risk_control_error(
                reqwest::StatusCode::FORBIDDEN,
                r#"{"reason":"TEMPORARILY_SUSPENDED","message":"User ID is temporarily suspended"}"#
            ),
            Some(CredentialRiskControlReason::TemporarilySuspended)
        );
        assert_eq!(
            KiroProvider::detect_risk_control_error(
                reqwest::StatusCode::FORBIDDEN,
                r#"{"message":"Your User ID temporarily is suspended. We've locked your account as a security precaution.","reason":null}"#
            ),
            Some(CredentialRiskControlReason::TemporarilySuspended)
        );
        assert_eq!(
            KiroProvider::detect_risk_control_error(
                reqwest::StatusCode::TOO_MANY_REQUESTS,
                r#"{"message":"Due to suspicious activity, we are imposing temporary limits on your account."}"#
            ),
            Some(CredentialRiskControlReason::TemporarilySuspended)
        );
        assert_eq!(
            KiroProvider::detect_risk_control_error(
                reqwest::StatusCode::FORBIDDEN,
                r#"{"__type":"AccountSuspendedException","message":"Account suspended"}"#
            ),
            Some(CredentialRiskControlReason::AccountSuspended)
        );
        assert_eq!(
            KiroProvider::detect_risk_control_error(
                reqwest::StatusCode::LOCKED,
                r#"{"message":"Locked"}"#
            ),
            Some(CredentialRiskControlReason::AccountLocked)
        );
        assert_eq!(
            KiroProvider::detect_risk_control_error(
                reqwest::StatusCode::FORBIDDEN,
                r#"{"message":"We've locked your account as a security precaution."}"#
            ),
            Some(CredentialRiskControlReason::AccountLocked)
        );
        assert_eq!(
            KiroProvider::detect_risk_control_error(
                reqwest::StatusCode::FORBIDDEN,
                r#"{"message":"The bearer token included in the request is invalid"}"#
            ),
            None
        );
        assert_eq!(
            KiroProvider::detect_risk_control_error(
                reqwest::StatusCode::FORBIDDEN,
                r#"{"message":"User is not authorized to make this call.","reason":null}"#
            ),
            None
        );
    }

    #[test]
    fn downgrades_only_429_temporary_risk_when_credential_opted_out() {
        let opted_out = KiroCredentials {
            rate_limit_auto_disable_enabled: Some(false),
            ..Default::default()
        };
        let default_credential = KiroCredentials::default();

        assert!(KiroProvider::should_downgrade_rate_limit_risk_to_cooldown(
            reqwest::StatusCode::TOO_MANY_REQUESTS,
            CredentialRiskControlReason::TemporarilySuspended,
            &opted_out
        ));
        assert!(!KiroProvider::should_downgrade_rate_limit_risk_to_cooldown(
            reqwest::StatusCode::TOO_MANY_REQUESTS,
            CredentialRiskControlReason::TemporarilySuspended,
            &default_credential
        ));
        assert!(!KiroProvider::should_downgrade_rate_limit_risk_to_cooldown(
            reqwest::StatusCode::FORBIDDEN,
            CredentialRiskControlReason::TemporarilySuspended,
            &opted_out
        ));
        assert!(!KiroProvider::should_downgrade_rate_limit_risk_to_cooldown(
            reqwest::StatusCode::TOO_MANY_REQUESTS,
            CredentialRiskControlReason::AccountSuspended,
            &opted_out
        ));
        assert!(!KiroProvider::should_downgrade_rate_limit_risk_to_cooldown(
            reqwest::StatusCode::TOO_MANY_REQUESTS,
            CredentialRiskControlReason::AccountLocked,
            &opted_out
        ));
    }

    #[test]
    fn classifies_bad_request_protocol_reasons() {
        let cases = [
            (
                r#"{"message":"assistant-prefill final message is not supported; last message must be user"}"#,
                "assistant_prefill_bad_request",
            ),
            (
                r#"{"message":"profileArn is required for this request"}"#,
                "profile_arn_bad_request",
            ),
            (
                r#"{"message":"The request body is improperly formed"}"#,
                "malformed_request",
            ),
            (
                r#"{"message":"Invalid JSON in request body"}"#,
                "malformed_request",
            ),
            (
                r#"{"message":"Invalid tool use format.","reason":"REQUEST_BODY_INVALID"}"#,
                "tool_use_format_bad_request",
            ),
            (
                r#"{"error":{"message":"tools.26.custom.input_schema is invalid"},"reason":"TOOL_SCHEMA_INVALID"}"#,
                "tool_use_format_bad_request",
            ),
            (
                r#"{"message":"The request body has an invalid tool-use sequence."}"#,
                "tool_use_format_bad_request",
            ),
            (
                r#"{"message":"unknown model"}"#,
                "model_invalid_bad_request",
            ),
            (
                r#"{"message":"The requested model is not available for this endpoint. If this continues, contact the administrator with error ID: req_01example"}"#,
                "model_unavailable_bad_request",
            ),
            (
                r#"{"error":{"reason":"MODEL_UNAVAILABLE"},"message":"Try another account"}"#,
                "model_unavailable_bad_request",
            ),
            (
                r#"{"reason":"MODEL_NOT_AVAILABLE","message":"Try another account"}"#,
                "model_unavailable_bad_request",
            ),
            (
                r#"{"message":"The model is not supported in this region"}"#,
                "model_unavailable_bad_request",
            ),
            (
                r#"{"message":"The model is not available for this account"}"#,
                "model_unavailable_bad_request",
            ),
            (
                r#"{"message":"Invalid model ID. Please select a different model to continue.","reason":"INVALID_MODEL_ID"}"#,
                "model_invalid_bad_request",
            ),
            (
                r#"{"message":"Image data cannot be empty.","reason":"REQUEST_BODY_INVALID"}"#,
                "image_invalid_bad_request",
            ),
            (
                r#"{"message":"messages.6.content.1.image.source.base64: image exceeds 5 MB maximum: 5298668 bytes > 5242880 bytes","reason":"IMAGE_SIZE_EXCEEDED"}"#,
                "image_too_large_bad_request",
            ),
            (
                r#"{"message":"Tool use and tool result do not match","reason":"TOOL_USE_RESULT_MISMATCH"}"#,
                "tool_use_format_bad_request",
            ),
            (
                r#"{"message":"Expected toolResult blocks at messages.3.content for the following Ids: tooluse_abc"}"#,
                "tool_use_format_bad_request",
            ),
            (
                r#"{"message":"Bedrock could not process image","reason":"IMAGE_FORMAT_UNSUPPORTED"}"#,
                "image_invalid_bad_request",
            ),
            (
                r#"{"message":"Image data cannot be empty in a tool result image.","reason":"REQUEST_BODY_INVALID"}"#,
                "image_invalid_bad_request",
            ),
            (
                r#"{"message":"Request validation failed","reason":"REQUEST_BODY_INVALID"}"#,
                "request_body_invalid_bad_request",
            ),
            (
                r#"{"error":{"reason":"REQUEST_BODY_INVALID"},"message":"A required field is missing"}"#,
                "request_body_invalid_bad_request",
            ),
            (
                r#"{"message":"The requested feature is not available for this endpoint"}"#,
                "bad_request",
            ),
            (
                r#"{"message":"This feature is not available in this region"}"#,
                "bad_request",
            ),
            (
                r#"{"message":"This resource is not supported in this region"}"#,
                "bad_request",
            ),
            (
                r#"{"message":"Feature model_unavailable_preview is disabled"}"#,
                "bad_request",
            ),
            (r#"{"message":"Bad request"}"#, "bad_request"),
        ];

        for round in 0..5 {
            for (body, expected) in cases {
                assert_eq!(
                    KiroProvider::classify_bad_request_reason(body),
                    expected,
                    "classification mismatch in round {round} for body {body}"
                );
            }
        }
    }

    #[test]
    fn model_rejection_retry_requires_reason_and_model() {
        for reason in ["model_unavailable_bad_request", "model_invalid_bad_request"] {
            assert!(KiroProvider::should_retry_model_rejection(
                reason,
                Some("claude-opus-4-8"),
            ));
            assert!(!KiroProvider::should_retry_model_rejection(reason, None));
            assert!(!KiroProvider::should_retry_model_rejection(
                reason,
                Some("  "),
            ));
        }
        assert!(!KiroProvider::should_retry_model_rejection(
            "bad_request",
            Some("claude-opus-4-8"),
        ));
    }

    #[test]
    fn model_access_catalog_review_only_runs_for_claude_model_rejections() {
        assert!(is_claude_model_request(Some("claude-opus-5-5")));
        assert!(is_claude_model_request(Some(" CLAUDE-SONNET-5-5 ")));
        assert!(!is_claude_model_request(Some("gpt-5.6")));
        assert!(!is_claude_model_request(Some("auto")));
        assert!(!is_claude_model_request(None));
    }

    #[test]
    fn catalog_absence_review_retains_an_explicit_claude_default_but_not_auto() {
        let model = |id: &str| KiroAvailableModel {
            model_id: id.into(),
            ..Default::default()
        };
        let mut models = vec![model("grok-4.7")];
        preserve_explicit_default_claude_model(&mut models, Some(model("auto")));
        assert_eq!(models.len(), 1);
        preserve_explicit_default_claude_model(&mut models, Some(model("claude-sonnet-5.5")));
        assert_eq!(models.len(), 2);
        assert_eq!(models[1].model_id, "claude-sonnet-5.5");
        preserve_explicit_default_claude_model(&mut models, Some(model("claude-sonnet-5.5")));
        assert_eq!(models.len(), 2);
        preserve_explicit_default_claude_model(
            &mut models,
            Some(model("future-claude-generation")),
        );
        assert_eq!(models.len(), 3);
    }

    #[test]
    fn thinking_signature_invalid_classifier_is_exact_and_structural_for_five_rounds() {
        let positives = [
            r#"{"reason":"THINKING_SIGNATURE_INVALID"}"#,
            r#"{"error":{"reason":"THINKING_SIGNATURE_INVALID"}}"#,
            r#"{"reason":"OTHER","error":{"reason":"THINKING_SIGNATURE_INVALID"}}"#,
        ];
        let negatives = [
            r#"THINKING_SIGNATURE_INVALID"#,
            r#"{"message":"THINKING_SIGNATURE_INVALID"}"#,
            r#"{"code":"THINKING_SIGNATURE_INVALID"}"#,
            r#"{"reason":"thinking_signature_invalid"}"#,
            r#"{"reason":"PREFIX_THINKING_SIGNATURE_INVALID_SUFFIX"}"#,
            r#"{"error":{"message":"THINKING_SIGNATURE_INVALID"}}"#,
            r#"{"errors":[{"reason":"THINKING_SIGNATURE_INVALID"}]}"#,
            r#"{"reason":null}"#,
            r#"{"reason":400}"#,
            r#"{"reason":"THINKING_SIGNATURE_INVALID""#,
        ];

        for round in 1..=5 {
            for body in positives {
                assert!(
                    KiroProvider::is_thinking_signature_invalid_response(
                        reqwest::StatusCode::BAD_REQUEST,
                        body,
                    ),
                    "round {round}: exact structured reason must match: {body}"
                );
                assert!(
                    !KiroProvider::is_thinking_signature_invalid_response(
                        reqwest::StatusCode::INTERNAL_SERVER_ERROR,
                        body,
                    ),
                    "round {round}: non-400 status must not match"
                );
            }
            for body in negatives {
                assert!(
                    !KiroProvider::is_thinking_signature_invalid_response(
                        reqwest::StatusCode::BAD_REQUEST,
                        body,
                    ),
                    "round {round}: non-exact/non-structural marker must not match: {body}"
                );
            }
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn global_pool_screening_signature_revocation_reselects_with_identity_and_prior_send() {
        for is_stream in [false, true] {
            let server = FakeBadRequestServer::start().await;
            let (provider, manager) = fake_thinking_signature_provider(&server.base_url, 2);
            let body = thinking_signature_request_body("thinking_signature_root_success", 901);
            let retry = strip_reasoning_content_for_provider_test(&body);
            let mutate = manager.clone();
            let budget = Arc::new(InferenceAttemptBudget::new(4));
            let (id, attempts) = call_thinking_signature_retry(
                &provider,
                &body,
                is_stream,
                budget.clone(),
                false,
                Some(2),
                move || {
                    mutate.set_disabled(1, true).unwrap();
                    Ok(retry)
                },
            )
            .await
            .unwrap();
            assert_eq!(id, 2);
            assert_eq!(budget.snapshot().consumed, 2);
            assert_eq!(
                server
                    .state
                    .scenario_hits("thinking_signature_root_success"),
                2
            );
            assert_eq!(attempts.len(), 3, "{attempts:?}");
            assert_eq!(attempts[0].status, Some(400));
            assert_eq!(attempts[0].credential_id, 1);
            assert_eq!(attempts[1].action, "skip");
            assert_eq!(
                attempts[1].error_type.as_deref(),
                Some("selected_dispatch_revoked")
            );
            assert_eq!(attempts[2].credential_id, 2);
            let captures = server
                .state
                .signature_requests("thinking_signature_root_success");
            assert_ne!(
                captures[0].body["conversationState"]["conversationId"],
                captures[1].body["conversationState"]["conversationId"]
            );
            assert!(
                captures[1]
                    .body
                    .pointer(
                        "/conversationState/history/0/assistantResponseMessage/reasoningContent"
                    )
                    .is_none()
            );
            assert!(
                manager
                    .snapshot()
                    .entries
                    .iter()
                    .all(|e| e.in_flight_requests == 0 && e.failure_count == 0)
            );
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn global_pool_screening_mcp_revocation_reselects_without_send_or_health_penalty() {
        for count in [1, 2] {
            let server = FakeBadRequestServer::start().await;
            let (provider, manager) = fake_thinking_signature_provider(&server.base_url, count);
            let barrier = manager.install_test_selected_dispatch_barrier();
            let budget = Arc::new(InferenceAttemptBudget::new(4));
            let shared = budget.clone();
            let send = tokio::spawn(async move {
                provider.call_mcp(&serde_json::json!({"testScenario":"mcp_success_header","jsonrpc":"2.0","id":"x"}).to_string(), shared).await
            });
            tokio::time::timeout(
                std::time::Duration::from_secs(2),
                barrier.entered.notified(),
            )
            .await
            .unwrap();
            manager.set_disabled(1, true).unwrap();
            barrier.resume.notify_one();
            let result = send.await.unwrap();
            if count == 2 {
                let response = result.unwrap();
                let (_, completion) = response.into_parts();
                completion.report_success();
                let attribution = completion.attribution();
                assert_eq!(attribution.credential_id, Some(2));
                assert_eq!(attribution.attempts.len(), 2);
                assert_eq!(attribution.attempts[0].action, "skip");
            } else {
                let error = result.unwrap_err();
                assert!(
                    crate::kiro::token_manager::local_scheduler_error_kind(&error).is_some(),
                    "{error:?}"
                );
                let attribution = KiroProvider::mcp_attribution_from_error(&error);
                assert_eq!(attribution.attempts.len(), 1);
                assert_eq!(attribution.attempts[0].action, "skip");
            }
            assert_eq!(
                server.state.mcp_hits.load(Ordering::Relaxed),
                usize::from(count == 2)
            );
            assert_eq!(budget.snapshot().consumed, u32::from(count == 2));
            assert!(
                manager
                    .snapshot()
                    .entries
                    .iter()
                    .all(|e| e.in_flight_requests == 0 && e.failure_count == 0)
            );
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn thinking_signature_retry_success_is_lazy_same_credential_and_bounded_five_rounds() {
        let server = FakeBadRequestServer::start().await;
        for scenario in [
            "thinking_signature_root_success",
            "thinking_signature_nested_success",
            "thinking_signature_json_header_stream_success",
        ] {
            for is_stream in [false, true] {
                let (provider, manager) = fake_thinking_signature_provider(&server.base_url, 3);
                for round in 1..=5 {
                    let request_body = thinking_signature_request_body(scenario, round);
                    let retry_body = strip_reasoning_content_for_provider_test(&request_body);
                    let builder_calls = Arc::new(AtomicUsize::new(0));
                    let builder_counter = builder_calls.clone();
                    let budget = Arc::new(InferenceAttemptBudget::new(4));
                    let captures_before = server.state.signature_requests(scenario).len();
                    let hits_before = server.state.scenario_hits(scenario);

                    let (credential_id, attempts) = call_thinking_signature_retry(
                        &provider,
                        &request_body,
                        is_stream,
                        budget.clone(),
                        false,
                        Some(2),
                        move || {
                            builder_counter.fetch_add(1, Ordering::SeqCst);
                            Ok(retry_body)
                        },
                    )
                    .await
                    .unwrap_or_else(|error| {
                        panic!("{scenario} stream={is_stream} round {round}: {error}")
                    });

                    assert_eq!(
                        server.state.scenario_hits(scenario) - hits_before,
                        2,
                        "{scenario} stream={is_stream} round {round}: exactly two sends"
                    );
                    assert_eq!(builder_calls.load(Ordering::SeqCst), 1);
                    assert_eq!(attempts.len(), 2);
                    assert_eq!(attempts[0].credential_id, credential_id);
                    assert_eq!(attempts[1].credential_id, credential_id);
                    assert_eq!(
                        attempts
                            .iter()
                            .map(|attempt| attempt.credential_id)
                            .collect::<HashSet<_>>()
                            .len(),
                        1,
                        "{scenario} stream={is_stream} round {round}: no credential fan-out"
                    );
                    assert_eq!(
                        attempts[0].action,
                        "thinking_signature_retry_same_credential"
                    );
                    assert_eq!(
                        attempts[1].action,
                        "response_headers_received_after_thinking_signature_retry"
                    );
                    let budget = budget.snapshot();
                    assert_eq!(budget.consumed, 2);
                    assert_eq!(budget.local_attempts, 2);
                    assert_eq!(budget.external_attempts, 0);
                    assert_eq!(budget.mcp_attempts, 0);

                    let captures = server.state.signature_requests(scenario);
                    let pair = &captures[captures_before..];
                    assert_eq!(pair.len(), 2);
                    assert!(
                        pair[0]
                            .body
                            .pointer("/conversationState/history/0/assistantResponseMessage/reasoningContent")
                            .is_some()
                    );
                    assert!(
                        pair[1]
                            .body
                            .pointer("/conversationState/history/0/assistantResponseMessage/reasoningContent")
                            .is_none()
                    );
                    assert_eq!(pair[0].body["keepMarker"], pair[1].body["keepMarker"]);
                    assert_eq!(
                        pair[0].body.pointer(
                            "/conversationState/history/0/assistantResponseMessage/content"
                        ),
                        pair[1].body.pointer(
                            "/conversationState/history/0/assistantResponseMessage/content"
                        )
                    );
                    assert_eq!(
                        pair[0].body.pointer(
                            "/conversationState/history/0/assistantResponseMessage/toolUses"
                        ),
                        pair[1].body.pointer(
                            "/conversationState/history/0/assistantResponseMessage/toolUses"
                        )
                    );
                    assert!(pair[0].authorization.is_some());
                    assert_eq!(pair[0].authorization, pair[1].authorization);
                    assert_signature_retry_did_not_cool_down(
                        &manager,
                        &format!("{scenario} stream={is_stream} round {round}"),
                    );
                }
            }
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn reasoning_malformed_retry_strips_reasoning_same_credential_for_five_rounds() {
        let server = FakeBadRequestServer::start().await;
        let scenario = "thinking_signature_malformed_success";
        for is_stream in [false, true] {
            let (provider, manager) = fake_thinking_signature_provider(&server.base_url, 3);
            for round in 1..=5 {
                let request_body = thinking_signature_request_body(scenario, round);
                let retry_body = strip_reasoning_content_for_provider_test(&request_body);
                let builder_calls = Arc::new(AtomicUsize::new(0));
                let builder_counter = builder_calls.clone();
                let budget = Arc::new(InferenceAttemptBudget::new(4));
                let captures_before = server.state.signature_requests(scenario).len();
                let hits_before = server.state.scenario_hits(scenario);

                let (credential_id, attempts) = call_thinking_signature_retry(
                    &provider,
                    &request_body,
                    is_stream,
                    budget.clone(),
                    false,
                    Some(2),
                    move || {
                        builder_counter.fetch_add(1, Ordering::SeqCst);
                        Ok(retry_body)
                    },
                )
                .await
                .unwrap_or_else(|error| {
                    panic!("{scenario} stream={is_stream} round {round}: {error}")
                });

                assert_eq!(
                    server.state.scenario_hits(scenario) - hits_before,
                    2,
                    "{scenario} stream={is_stream} round {round}: exactly two sends"
                );
                assert_eq!(builder_calls.load(Ordering::SeqCst), 1);
                assert_eq!(attempts.len(), 2);
                assert_eq!(attempts[0].credential_id, credential_id);
                assert_eq!(attempts[1].credential_id, credential_id);
                assert_eq!(
                    attempts[0].action,
                    "reasoning_malformed_retry_same_credential"
                );
                assert_eq!(
                    attempts[0].error_type.as_deref(),
                    Some("reasoning_malformed_request")
                );
                assert_eq!(
                    attempts[1].action,
                    "response_headers_received_after_reasoning_malformed_retry"
                );
                let snapshot = budget.snapshot();
                assert_eq!(snapshot.consumed, 2);
                assert_eq!(snapshot.local_attempts, 2);
                assert_eq!(snapshot.external_attempts, 0);
                assert_eq!(snapshot.mcp_attempts, 0);

                let captures = server.state.signature_requests(scenario);
                let pair = &captures[captures_before..];
                assert_eq!(pair.len(), 2);
                assert!(
                    pair[0]
                        .body
                        .pointer(
                            "/conversationState/history/0/assistantResponseMessage/reasoningContent"
                        )
                        .is_some()
                );
                assert!(
                    pair[1]
                        .body
                        .pointer(
                            "/conversationState/history/0/assistantResponseMessage/reasoningContent"
                        )
                        .is_none()
                );
                assert_eq!(pair[0].body["keepMarker"], pair[1].body["keepMarker"]);
                assert_signature_retry_did_not_cool_down(
                    &manager,
                    &format!("{scenario} stream={is_stream} round {round}"),
                );
            }
        }
    }

    #[tokio::test]
    async fn thinking_signature_retry_uses_reserved_attempt_locally_and_never_falls_back_five_rounds()
     {
        let server = FakeBadRequestServer::start().await;
        let scenario = "thinking_signature_root_success";
        for is_stream in [false, true] {
            let (provider, manager) = fake_thinking_signature_provider(&server.base_url, 20);
            for round in 1..=5 {
                let request_body = thinking_signature_request_body(scenario, 100 + round);
                let retry_body = strip_reasoning_content_for_provider_test(&request_body);
                let budget = Arc::new(InferenceAttemptBudget::new(2));
                let hits_before = server.state.scenario_hits(scenario);
                let (credential_id, attempts) = call_thinking_signature_retry(
                    &provider,
                    &request_body,
                    is_stream,
                    budget.clone(),
                    true,
                    None,
                    move || Ok(retry_body),
                )
                .await
                .unwrap_or_else(|error| panic!("stream={is_stream} round {round}: {error}"));

                assert_eq!(server.state.scenario_hits(scenario) - hits_before, 2);
                assert_eq!(attempts.len(), 2);
                assert!(
                    attempts
                        .iter()
                        .all(|attempt| attempt.credential_id == credential_id)
                );
                let snapshot = budget.snapshot();
                assert_eq!(snapshot.max_attempts, 2);
                assert_eq!(snapshot.consumed, 2);
                assert_eq!(snapshot.local_attempts, 2);
                assert_eq!(snapshot.external_attempts, 0);
                assert_eq!(snapshot.mcp_attempts, 0);
                assert_signature_retry_did_not_cool_down(
                    &manager,
                    &format!("reserved-attempt stream={is_stream} round {round}"),
                );
            }
        }
    }

    /// The client resends the rejected history on every later turn; only the first turn pays
    /// for the rejected send, later turns go out without the rejected reasoning.
    #[tokio::test]
    async fn rejected_thinking_signatures_are_dropped_before_later_turns_are_sent() {
        let server = FakeBadRequestServer::start().await;
        let scenario = "thinking_signature_root_success";
        for is_stream in [false, true] {
            let (provider, manager) = fake_thinking_signature_provider(&server.base_url, 3);
            let request_body = thinking_signature_request_body(scenario, 200);
            for turn in 1..=3 {
                let retry_body = strip_reasoning_content_for_provider_test(&request_body);
                let budget = Arc::new(InferenceAttemptBudget::new(4));
                let hits_before = server.state.scenario_hits(scenario);
                let (_, attempts) = call_thinking_signature_retry(
                    &provider,
                    &request_body,
                    is_stream,
                    budget.clone(),
                    false,
                    None,
                    move || Ok(retry_body),
                )
                .await
                .unwrap_or_else(|error| panic!("stream={is_stream} turn {turn}: {error}"));
                let expected_sends = if turn == 1 { 2 } else { 1 };
                assert_eq!(
                    server.state.scenario_hits(scenario) - hits_before,
                    expected_sends,
                    "stream={is_stream} turn {turn}"
                );
                assert_eq!(
                    attempts.len(),
                    expected_sends,
                    "stream={is_stream} turn {turn}"
                );
                assert!(
                    attempts.iter().all(|attempt| attempt.action
                        != "thinking_signature_retry_same_credential"
                        || turn == 1),
                    "stream={is_stream} turn {turn}"
                );
                assert_signature_retry_did_not_cool_down(
                    &manager,
                    &format!("remembered stream={is_stream} turn {turn}"),
                );
            }
        }
    }

    #[tokio::test]
    async fn thinking_signature_retry_ignores_message_code_substring_case_and_status_five_rounds() {
        let server = FakeBadRequestServer::start().await;
        for scenario in [
            "thinking_signature_message_only",
            "thinking_signature_code_only",
            "thinking_signature_lowercase",
            "thinking_signature_substring",
            "thinking_signature_wrong_status",
        ] {
            for is_stream in [false, true] {
                let (provider, manager) = fake_thinking_signature_provider(&server.base_url, 3);
                for round in 1..=5 {
                    let request_body = thinking_signature_request_body(scenario, round);
                    let retry_body = strip_reasoning_content_for_provider_test(&request_body);
                    let builder_calls = Arc::new(AtomicUsize::new(0));
                    let builder_counter = builder_calls.clone();
                    let budget = Arc::new(InferenceAttemptBudget::new(4));
                    let hits_before = server.state.scenario_hits(scenario);
                    let error = call_thinking_signature_retry(
                        &provider,
                        &request_body,
                        is_stream,
                        budget.clone(),
                        false,
                        None,
                        move || {
                            builder_counter.fetch_add(1, Ordering::SeqCst);
                            Ok(retry_body)
                        },
                    )
                    .await
                    .expect_err("non-exact signature marker must stay on normal failure path");

                    assert_eq!(server.state.scenario_hits(scenario) - hits_before, 1);
                    assert_eq!(builder_calls.load(Ordering::SeqCst), 0);
                    assert_eq!(budget.snapshot().consumed, 1);
                    assert_eq!(KiroProvider::attempts_from_error(&error).len(), 1);
                    assert!(!matches!(
                        KiroProvider::call_failure_kind_from_error(&error),
                        Some(
                            KiroCallFailureKind::ThinkingSignatureInvalid
                                | KiroCallFailureKind::ThinkingSignatureRetryFailed
                        )
                    ));
                    assert_signature_retry_did_not_cool_down(
                        &manager,
                        &format!("{scenario} stream={is_stream} round {round}"),
                    );
                }
            }
        }
    }

    #[tokio::test]
    async fn thinking_signature_invalid_without_builder_never_retries_five_rounds() {
        let server = FakeBadRequestServer::start().await;
        for is_stream in [false, true] {
            let (provider, manager) = fake_thinking_signature_provider(&server.base_url, 3);
            for round in 1..=5 {
                let scenario = "thinking_signature_root_without_builder";
                let request_body = thinking_signature_request_body(scenario, round);
                let budget = Arc::new(InferenceAttemptBudget::new(4));
                let hits_before = server.state.scenario_hits(scenario);
                let call = async {
                    if is_stream {
                        provider
                            .call_api_stream_with_request_id_and_attempt_budget(
                                &request_body,
                                Some("req-signature-no-builder"),
                                AcquireMode::WaitForCapacity,
                                1,
                                Some("claude-sonnet-4"),
                                budget.clone(),
                                false,
                            )
                            .await
                            .map(|_| ())
                    } else {
                        provider
                            .call_api_with_context_with_request_id_and_attempt_budget(
                                &request_body,
                                Some("req-signature-no-builder"),
                                AcquireMode::WaitForCapacity,
                                1,
                                Some("claude-sonnet-4"),
                                budget.clone(),
                                false,
                            )
                            .await
                            .map(|_| ())
                    }
                };
                let error = call
                    .await
                    .expect_err("exact reason without eligible history must not retry");
                assert_eq!(server.state.scenario_hits(scenario) - hits_before, 1);
                assert_eq!(budget.snapshot().consumed, 1);
                assert_eq!(KiroProvider::attempts_from_error(&error).len(), 1);
                assert!(!matches!(
                    KiroProvider::call_failure_kind_from_error(&error),
                    Some(
                        KiroCallFailureKind::ThinkingSignatureInvalid
                            | KiroCallFailureKind::ThinkingSignatureRetryFailed
                    )
                ));
                assert_signature_retry_did_not_cool_down(
                    &manager,
                    &format!("no-builder stream={is_stream} round {round}"),
                );
            }
        }
    }

    #[tokio::test]
    async fn thinking_signature_second_response_always_terminates_typed_and_bounded_five_rounds() {
        let server = FakeBadRequestServer::start().await;
        for (scenario, expected_kind) in [
            (
                "thinking_signature_repeat",
                KiroCallFailureKind::ThinkingSignatureInvalid,
            ),
            (
                "thinking_signature_nested_repeat",
                KiroCallFailureKind::ThinkingSignatureInvalid,
            ),
            (
                "thinking_signature_read_failure",
                KiroCallFailureKind::ThinkingSignatureRetryFailed,
            ),
        ] {
            for is_stream in [false, true] {
                let (provider, manager) = fake_thinking_signature_provider(&server.base_url, 20);
                for round in 1..=5 {
                    let request_body = thinking_signature_request_body(scenario, round);
                    let retry_body = strip_reasoning_content_for_provider_test(&request_body);
                    let builder_calls = Arc::new(AtomicUsize::new(0));
                    let builder_counter = builder_calls.clone();
                    let budget = Arc::new(InferenceAttemptBudget::new(4));
                    let hits_before = server.state.scenario_hits(scenario);
                    let error = call_thinking_signature_retry(
                        &provider,
                        &request_body,
                        is_stream,
                        budget.clone(),
                        false,
                        None,
                        move || {
                            builder_counter.fetch_add(1, Ordering::SeqCst);
                            Ok(retry_body)
                        },
                    )
                    .await
                    .expect_err("controlled second response must terminate with typed failure");

                    assert_eq!(server.state.scenario_hits(scenario) - hits_before, 2);
                    assert_eq!(builder_calls.load(Ordering::SeqCst), 1);
                    let attempts = KiroProvider::attempts_from_error(&error);
                    assert_eq!(attempts.len(), 2);
                    assert_eq!(attempts[0].credential_id, attempts[1].credential_id);
                    assert_eq!(
                        KiroProvider::call_failure_kind_from_error(&error),
                        Some(expected_kind)
                    );
                    let snapshot = budget.snapshot();
                    assert_eq!(snapshot.consumed, 2);
                    assert_eq!(snapshot.local_attempts, 2);
                    assert_eq!(snapshot.external_attempts, 0);
                    assert!(error.to_string().len() < 1024);
                    assert!(!error.to_string().contains("PRIVATE_SIGNATURE_RESPONSE"));
                    assert_signature_retry_did_not_cool_down(
                        &manager,
                        &format!("{scenario} stream={is_stream} round {round}"),
                    );
                }
            }
        }
    }

    #[tokio::test]
    async fn thinking_signature_retry_retryable_second_response_is_transient_for_five_rounds() {
        let server = FakeBadRequestServer::start().await;
        for (scenario, expected_class, expected_status, cooldown_reason) in [
            (
                "thinking_signature_unexpected_second",
                "server_error",
                500,
                "api_server_error",
            ),
            (
                "thinking_signature_rate_limited_second",
                "rate_limit",
                429,
                "api_rate_limit",
            ),
        ] {
            for is_stream in [false, true] {
                let (provider, manager) = fake_thinking_signature_provider(&server.base_url, 20);
                for round in 1..=5 {
                    let request_body = thinking_signature_request_body(scenario, round);
                    let retry_body = strip_reasoning_content_for_provider_test(&request_body);
                    let builder_calls = Arc::new(AtomicUsize::new(0));
                    let builder_counter = builder_calls.clone();
                    let budget = Arc::new(InferenceAttemptBudget::new(4));
                    let hits_before = server.state.scenario_hits(scenario);
                    let error = call_thinking_signature_retry(
                        &provider,
                        &request_body,
                        is_stream,
                        budget.clone(),
                        false,
                        None,
                        move || {
                            builder_counter.fetch_add(1, Ordering::SeqCst);
                            Ok(retry_body)
                        },
                    )
                    .await
                    .expect_err("retryable second response must surface as transient failure");

                    // 签名重试（同账号 2 次发送）后，瞬态错误继续换号，直到请求级预算 4 用完；
                    // 签名重试占用的发送计入预算，每个账号都返回同类错误，以瞬态失败结束。
                    assert_eq!(server.state.scenario_hits(scenario) - hits_before, 4);
                    assert_eq!(builder_calls.load(Ordering::SeqCst), 1);
                    assert!(
                        error
                            .to_string()
                            .contains(&format!("class={expected_class}")),
                        "{scenario} stream={is_stream} round={round}: {}",
                        error
                    );
                    assert!(
                        !error
                            .to_string()
                            .contains("thinking_signature_retry_failed"),
                        "{scenario} stream={is_stream} round={round}: {}",
                        error
                    );
                    assert!(
                        !error.to_string().contains("PRIVATE_SIGNATURE_RESPONSE"),
                        "{scenario} stream={is_stream} round={round}: {}",
                        error
                    );
                    assert_eq!(KiroProvider::call_failure_kind_from_error(&error), None);
                    let attempts = KiroProvider::attempts_from_error(&error);
                    assert_eq!(attempts.len(), 4, "{attempts:?}");
                    assert_eq!(
                        attempts[0].error_type.as_deref(),
                        Some("thinking_signature_invalid")
                    );
                    assert_eq!(attempts[0].credential_id, attempts[1].credential_id);
                    for attempt in &attempts[1..] {
                        assert_eq!(attempt.status, Some(expected_status));
                        assert_eq!(attempt.error_type.as_deref(), Some(expected_class));
                    }
                    assert_eq!(attempts[1].action, "transient_retry", "{attempts:?}");
                    assert_eq!(attempts[2].action, "transient_retry", "{attempts:?}");
                    assert_eq!(attempts[3].action, "fail", "{attempts:?}");
                    // 换号后不再回到失败账号。
                    let switched = attempts[1..]
                        .iter()
                        .map(|attempt| attempt.credential_id)
                        .collect::<HashSet<_>>();
                    assert_eq!(switched.len(), 3, "{attempts:?}");
                    let snapshot = budget.snapshot();
                    assert_eq!(snapshot.consumed, 4);
                    assert_eq!(snapshot.local_attempts, 4);
                    assert_eq!(snapshot.external_attempts, 0);
                    let manager_snapshot = manager.snapshot();
                    let cooldown_reasons = manager_snapshot
                        .entries
                        .iter()
                        .flat_map(|entry| entry.cooldowns.iter())
                        .filter_map(|cooldown| cooldown.reason.as_deref())
                        .collect::<Vec<_>>();
                    if expected_status == 429 {
                        // Rate limits are about the account: it is cooled down.
                        assert!(
                            manager_snapshot
                                .entries
                                .iter()
                                .any(|entry| entry.cooled_down),
                            "{scenario} stream={is_stream} round={round}: expected rate-limit cooldown"
                        );
                        assert!(
                            cooldown_reasons
                                .iter()
                                .any(|reason| reason.contains(cooldown_reason)),
                            "{scenario} stream={is_stream} round={round}: {:?}",
                            cooldown_reasons
                        );
                    } else {
                        // A 5xx is an upstream fault: the retry moves to other accounts (checked
                        // above) without cooling any of them down.
                        assert!(
                            cooldown_reasons.is_empty(),
                            "{scenario} stream={is_stream} round={round}: {:?}",
                            cooldown_reasons
                        );
                    }
                }
            }
        }
    }

    #[tokio::test]
    async fn thinking_signature_retry_quota_switches_without_extra_budget() {
        let server = FakeBadRequestServer::start().await;
        for stream in [false, true] {
            let (provider, manager) = fake_thinking_signature_provider(&server.base_url, 3);
            let body = thinking_signature_request_body("thinking_signature_quota_then_switch", 1);
            let retry = strip_reasoning_content_for_provider_test(&body);
            let budget = Arc::new(InferenceAttemptBudget::new(3));
            let (id, attempts) = call_thinking_signature_retry(
                &provider,
                &body,
                stream,
                budget.clone(),
                false,
                None,
                move || Ok(retry),
            )
            .await
            .unwrap();
            assert_eq!(budget.snapshot().consumed, 3);
            assert_eq!(attempts[1].action, "disable_and_retry");
            assert_eq!(attempts[1].error_type.as_deref(), Some("quota_exhausted"));
            assert_ne!(id, attempts[1].credential_id);
            let snapshot = manager.snapshot();
            let failed = snapshot
                .entries
                .iter()
                .find(|e| e.id == attempts[1].credential_id)
                .unwrap();
            assert_eq!(failed.disabled_reason.as_deref(), Some("QuotaExceeded"));
        }
    }

    /// 现网 8 条样本：签名重试后撞上 MODEL_TEMPORARILY_UNAVAILABLE，旧逻辑直接失败不换号。
    /// 修复后换到另一个账号，并沿用去掉历史 reasoning 的请求体。
    #[tokio::test]
    async fn thinking_signature_retry_model_unavailable_switches_account_for_five_rounds() {
        let server = FakeBadRequestServer::start().await;
        let scenario = "thinking_signature_model_unavailable_then_switch";
        for is_stream in [false, true] {
            let (provider, _manager) = fake_thinking_signature_provider(&server.base_url, 20);
            for round in 1..=5 {
                let request_body = thinking_signature_request_body(scenario, round);
                let retry_body = strip_reasoning_content_for_provider_test(&request_body);
                let builder_calls = Arc::new(AtomicUsize::new(0));
                let builder_counter = builder_calls.clone();
                let budget = Arc::new(InferenceAttemptBudget::new(5));
                let requests_before = server.state.signature_requests(scenario).len();
                let (credential_id, attempts) = call_thinking_signature_retry(
                    &provider,
                    &request_body,
                    is_stream,
                    budget.clone(),
                    false,
                    None,
                    move || {
                        builder_counter.fetch_add(1, Ordering::SeqCst);
                        Ok(retry_body)
                    },
                )
                .await
                .unwrap_or_else(|error| {
                    panic!("stream={is_stream} round={round}: should switch account: {error}")
                });

                assert_eq!(builder_calls.load(Ordering::SeqCst), 1);
                let requests = server.state.signature_requests(scenario);
                let requests = &requests[requests_before..];
                assert_eq!(requests.len(), 3, "stream={is_stream} round={round}");
                // 签名重试在同一账号上，换号后是另一个账号。
                assert_eq!(requests[0].authorization, requests[1].authorization);
                assert_ne!(requests[1].authorization, requests[2].authorization);
                // 换号后的请求不再带历史 reasoning，且会话标识已刷新。
                assert!(
                    requests[2]
                        .body
                        .pointer(
                            "/conversationState/history/0/assistantResponseMessage/reasoningContent"
                        )
                        .is_none(),
                    "stream={is_stream} round={round}: {:?}",
                    requests[2].body
                );
                assert_ne!(
                    requests[2]
                        .body
                        .pointer("/conversationState/conversationId"),
                    requests[1]
                        .body
                        .pointer("/conversationState/conversationId"),
                );

                assert_eq!(attempts.len(), 3, "{attempts:?}");
                assert_eq!(
                    attempts[0].error_type.as_deref(),
                    Some("thinking_signature_invalid")
                );
                assert_eq!(attempts[1].action, "transient_retry");
                assert_eq!(attempts[1].status, Some(500));
                assert_eq!(attempts[2].credential_id, credential_id);
                assert_ne!(attempts[2].credential_id, attempts[1].credential_id);
                let snapshot = budget.snapshot();
                assert_eq!(snapshot.consumed, 3);
                assert_eq!(snapshot.local_attempts, 3);
            }
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn thinking_signature_retry_budget_send_limit_and_builder_failure_are_lazy_five_rounds() {
        let captured = CapturedProviderLogs::default();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .without_time()
            .with_max_level(tracing::Level::DEBUG)
            .with_writer(captured.clone())
            .finish();
        let dispatch = tracing::Dispatch::new(subscriber);
        let server = FakeBadRequestServer::start().await;
        for is_stream in [false, true] {
            for round in 1..=5 {
                for (case, budget_limit, max_sends, builder_should_run) in [
                    ("budget", 1, None, false),
                    ("send-limit", 4, Some(1), false),
                    ("builder-failure", 4, None, true),
                ] {
                    let scenario = "thinking_signature_repeat";
                    let (provider, manager) =
                        fake_thinking_signature_provider(&server.base_url, 20);
                    let request_body = thinking_signature_request_body(
                        scenario,
                        round * 10 + usize::from(is_stream),
                    );
                    let builder_calls = Arc::new(AtomicUsize::new(0));
                    let builder_counter = builder_calls.clone();
                    let budget = Arc::new(InferenceAttemptBudget::new(budget_limit));
                    let hits_before = server.state.scenario_hits(scenario);
                    let private_builder_marker =
                        format!("PRIVATE_BUILDER_FAILURE_{case}_{is_stream}_{round}");
                    let marker_for_builder = private_builder_marker.clone();
                    let call = call_thinking_signature_retry(
                        &provider,
                        &request_body,
                        is_stream,
                        budget.clone(),
                        false,
                        max_sends,
                        move || {
                            builder_counter.fetch_add(1, Ordering::SeqCst);
                            Err(anyhow::anyhow!(marker_for_builder))
                        },
                    )
                    .with_subscriber(dispatch.clone());
                    let error = call
                        .await
                        .expect_err("budget/send-limit/builder failure must terminate locally");

                    assert_eq!(server.state.scenario_hits(scenario) - hits_before, 1);
                    assert_eq!(
                        builder_calls.load(Ordering::SeqCst),
                        usize::from(builder_should_run),
                        "{case} stream={is_stream} round {round}"
                    );
                    assert_eq!(budget.snapshot().consumed, 1);
                    assert_eq!(
                        KiroProvider::call_failure_kind_from_error(&error),
                        Some(KiroCallFailureKind::ThinkingSignatureRetryFailed)
                    );
                    assert_eq!(KiroProvider::attempts_from_error(&error).len(), 1);
                    assert!(!error.to_string().contains(&private_builder_marker));
                    assert_signature_retry_did_not_cool_down(
                        &manager,
                        &format!("{case} stream={is_stream} round {round}"),
                    );
                }
            }
        }
        let logs = captured.snapshot();
        assert!(!logs.contains("PRIVATE_BUILDER_FAILURE"));
    }

    #[tokio::test]
    async fn thinking_signature_retry_transport_failure_is_typed_and_same_credential_five_rounds() {
        for is_stream in [false, true] {
            for round in 1..=5 {
                let server = FakeSignatureTransportServer::start().await;
                let (provider, manager) = fake_thinking_signature_provider(&server.base_url, 20);
                let request_body =
                    thinking_signature_request_body("thinking_signature_transport", round);
                let retry_body = strip_reasoning_content_for_provider_test(&request_body);
                let builder_calls = Arc::new(AtomicUsize::new(0));
                let builder_counter = builder_calls.clone();
                let budget = Arc::new(InferenceAttemptBudget::new(4));
                let error = call_thinking_signature_retry(
                    &provider,
                    &request_body,
                    is_stream,
                    budget.clone(),
                    false,
                    None,
                    move || {
                        builder_counter.fetch_add(1, Ordering::SeqCst);
                        Ok(retry_body)
                    },
                )
                .await
                .expect_err("second transport must close without response headers");

                assert_eq!(builder_calls.load(Ordering::SeqCst), 1);
                assert_eq!(
                    KiroProvider::call_failure_kind_from_error(&error),
                    Some(KiroCallFailureKind::ThinkingSignatureRetryFailed)
                );
                let attempts = KiroProvider::attempts_from_error(&error);
                assert_eq!(attempts.len(), 2);
                assert_eq!(attempts[0].credential_id, attempts[1].credential_id);
                let snapshot = budget.snapshot();
                assert_eq!(snapshot.consumed, 2);
                assert_eq!(snapshot.local_attempts, 2);
                assert_eq!(snapshot.external_attempts, 0);
                assert_signature_retry_did_not_cool_down(
                    &manager,
                    &format!("transport stream={is_stream} round {round}"),
                );
            }
        }
    }

    #[tokio::test]
    async fn free_account_model_filters_gate_upstream_sends_and_retries() {
        let server = FakeBadRequestServer::start().await;

        let (hits, consumed, attempts) = call_free_model_filter_provider(
            &server,
            "provider_status_500",
            &[
                &["claude-opus-4"],
                &["claude-opus-4"],
                &["claude-opus-4"],
                &["claude-opus-4"],
            ],
        )
        .await;
        assert_eq!(hits, 0, "no Free account allows the requested model");
        assert_eq!(consumed, 0, "an unavailable model spends no send budget");
        assert!(attempts.is_empty(), "no upstream attempt is recorded");

        let (hits, consumed, attempts) = call_free_model_filter_provider(
            &server,
            "model_unavailable",
            &[
                &["claude-opus-4"],
                &["claude-sonnet-4"],
                &["claude-opus-4"],
                &["claude-sonnet-4"],
            ],
        )
        .await;
        assert_eq!(hits, 2, "only compatible accounts receive bounded retries");
        assert_eq!(consumed, 2, "each retry consumes one physical send");
        assert_eq!(attempts.len(), 2);
        assert_eq!(
            attempts
                .iter()
                .map(|attempt| attempt.credential_id)
                .collect::<HashSet<_>>()
                .len(),
            2,
            "compatible retry dispatch rotates only through matching Free accounts"
        );
    }

    #[tokio::test]
    async fn failed_automatic_free_model_list_fetch_is_cooldown_limited_and_recovers() {
        let server = FakeBadRequestServer::start().await;
        let mut credentials = fake_bad_request_credentials(1);
        credentials[0].subscription_title = Some("KIRO FREE".to_string());
        credentials[0].profile_arn = Some(
            "arn:aws:codewhisperer:us-east-1:123456789012:profile/FREE_FETCH_RETRY".to_string(),
        );
        let mut config = Config::default();
        config.kiro_upstream_base_url = Some(server.base_url.clone());
        config.kiro_upstream_response_timeout_secs = 2;
        let manager = Arc::new(
            MultiTokenManager::new(config, credentials, None, None, false)
                .expect("Free model-list retry token manager"),
        );
        let mut endpoints: HashMap<String, Arc<dyn KiroEndpoint>> = HashMap::new();
        endpoints.insert("ide".to_string(), Arc::new(IdeEndpoint));
        let provider = Arc::new(KiroProvider::with_proxy(
            manager,
            direct_proxy(),
            endpoints,
            "ide".to_string(),
        ));
        provider.attach_runtime();

        let scenario = "model_discovery_failure";
        let initial_hits = server.state.scenario_hits(scenario);
        provider.ensure_tier_model_list_for(1, "free");
        provider.ensure_tier_model_list_for(1, "free");
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while server.state.scenario_hits(scenario) < initial_hits + 1 {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
            loop {
                let in_flight = provider
                    .tier_list_fetches
                    .lock()
                    .get("free")
                    .is_some_and(|state| state.in_flight);
                if !in_flight {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("first Free catalog fetch must complete");
        assert_eq!(
            server.state.scenario_hits(scenario) - initial_hits,
            1,
            "concurrent calls coalesce into one discovery"
        );

        provider.ensure_tier_model_list_for(1, "free");
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert_eq!(
            server.state.scenario_hits(scenario) - initial_hits,
            1,
            "a failed discovery cannot be retriggered on every request"
        );

        provider
            .tier_list_fetches
            .lock()
            .get_mut("free")
            .expect("failed fetch state remains available")
            .retry_after = Some(Instant::now() - std::time::Duration::from_millis(1));
        provider.ensure_tier_model_list_for(1, "free");
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while server.state.scenario_hits(scenario) < initial_hits + 2 {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("Free catalog discovery becomes retryable after cooldown");
        assert_eq!(server.state.scenario_hits(scenario) - initial_hits, 2);
    }

    #[tokio::test]
    async fn bad_request_retry_matrix_bounds_real_provider_http_hits() {
        let server = FakeBadRequestServer::start().await;
        let cases = [
            (
                "model_unavailable",
                "model_unavailable_bad_request",
                Some("model_unavailable_retry_next"),
            ),
            (
                "model_unavailable_404",
                "model_unavailable_bad_request",
                Some("model_unavailable_retry_next"),
            ),
            (
                "invalid_model",
                "model_invalid_bad_request",
                Some("model_unavailable_retry_next"),
            ),
            (
                "invalid_model_404",
                "model_invalid_bad_request",
                Some("model_unavailable_retry_next"),
            ),
            ("image_empty", "image_invalid_bad_request", None),
            (
                "image_format_unsupported",
                "image_invalid_bad_request",
                None,
            ),
            (
                "generic_body_invalid",
                "request_body_invalid_bad_request",
                None,
            ),
            ("malformed", "malformed_request", None),
            ("invalid_tool", "tool_use_format_bad_request", None),
            ("invalid_tool_schema", "tool_use_format_bad_request", None),
            (
                "invalid_tool_prompt_retry_disabled",
                "tool_use_format_bad_request",
                None,
            ),
            ("non_model_endpoint_unavailable", "bad_request", None),
        ];

        let mut expected_total_hits = 0;
        for pool_size in [1, 20, 60] {
            for round in 0..5 {
                for (scenario, expected_reason, retry_action) in cases {
                    let prompt_logic_retry_enabled =
                        scenario != "invalid_tool_prompt_retry_disabled";
                    let (hits, attempts) = call_fake_bad_request_provider(
                        &server,
                        scenario,
                        pool_size,
                        round,
                        prompt_logic_retry_enabled,
                    )
                    .await;
                    let expected_hits = if pool_size == 1 {
                        1
                    } else if retry_action.is_some() {
                        4
                    } else {
                        1
                    };
                    expected_total_hits += expected_hits;
                    assert_eq!(
                        hits, expected_hits,
                        "unexpected hit count for {scenario}, pool {pool_size}, round {round}"
                    );
                    assert_eq!(
                        attempts.len(),
                        expected_hits,
                        "attempt ledger mismatch for {scenario}, pool {pool_size}, round {round}"
                    );
                    assert_eq!(
                        attempts
                            .last()
                            .and_then(|attempt| attempt.error_type.as_deref()),
                        Some(expected_reason),
                        "final reason mismatch for {scenario}, pool {pool_size}, round {round}"
                    );
                    assert_eq!(
                        attempts.last().map(|attempt| attempt.action.as_str()),
                        Some("fail"),
                        "final action mismatch for {scenario}, pool {pool_size}, round {round}"
                    );
                    let unique_credentials = attempts
                        .iter()
                        .map(|attempt| attempt.credential_id)
                        .collect::<HashSet<_>>();
                    assert_eq!(
                        unique_credentials.len(),
                        expected_hits,
                        "credential was reused for {scenario}, pool {pool_size}, round {round}"
                    );
                    if let Some(retry_action) = retry_action {
                        for attempt in attempts.iter().take(expected_hits.saturating_sub(1)) {
                            assert_eq!(
                                attempt.action, retry_action,
                                "retry action mismatch for {scenario}, pool {pool_size}, round {round}"
                            );
                            assert_eq!(attempt.error_type.as_deref(), Some(expected_reason));
                        }
                    } else {
                        assert_eq!(
                            hits, 1,
                            "deterministic 400 retried for {scenario}, pool {pool_size}, round {round}"
                        );
                    }
                }
            }
        }

        assert_eq!(
            server.state.total_hits.load(Ordering::Relaxed),
            expected_total_hits,
            "the full retry matrix should issue exactly the sum of each case's expected inference requests"
        );
    }

    /// A 5xx whose body is a request-shape validation failure fails like the matching 400: one
    /// send, no account cooldown, a 400-class diagnostic. A 5xx that only mentions the reason in
    /// free text stays a retryable server error that switches accounts.
    #[tokio::test]
    async fn server_error_with_client_validation_body_fails_fast_for_five_rounds() {
        let server = FakeBadRequestServer::start().await;
        for is_stream in [false, true] {
            for scenario in [
                "tool_mismatch_500",
                "tool_schema_invalid_nested_500",
                "expected_tool_result_text_500",
            ] {
                for round in 1..=5 {
                    let outcome =
                        call_fake_provider_failure(&server, scenario, 20, round, is_stream, 0)
                            .await;
                    let label = format!("{scenario} stream={is_stream} round={round}");
                    assert_eq!(outcome.consumed_sends, 1, "{label}: no retry");
                    assert_eq!(outcome.attempts.len(), 1, "{label}");
                    assert_eq!(
                        outcome.attempts[0].error_type.as_deref(),
                        Some("tool_use_format_bad_request"),
                        "{label}"
                    );
                    assert_eq!(outcome.attempts[0].action, "fail", "{label}");
                    assert!(
                        outcome.error_text.contains("class=invalid_request"),
                        "{label}: {}",
                        outcome.error_text
                    );
                    assert!(
                        outcome.error_text.contains("public_status=400"),
                        "{label}: {}",
                        outcome.error_text
                    );
                    assert!(
                        outcome.cooled_down.iter().all(|cooled| !*cooled),
                        "{label}: a malformed request must not cool the account"
                    );
                }
            }
            for round in 1..=5 {
                let outcome = call_fake_provider_failure(
                    &server,
                    "tool_reason_in_free_text_500",
                    20,
                    round,
                    is_stream,
                    0,
                )
                .await;
                let label = format!("free-text stream={is_stream} round={round}");
                assert_eq!(outcome.consumed_sends, 4, "{label}: still a retryable 5xx");
                assert!(
                    outcome.error_text.contains("class=server_error"),
                    "{label}: {}",
                    outcome.error_text
                );
            }
        }
    }

    /// A Cloudflare 524 (or a 5xx whose body is the 524 timeout page) fails on the first send:
    /// no retry, no account switch, no cooldown, and a gateway-timeout diagnostic for the client.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn gateway_timeout_fails_fast_without_retry_or_cooldown() {
        let server = FakeBadRequestServer::start().await;
        for scenario in ["gateway_timeout_524", "gateway_timeout_page_502"] {
            for is_stream in [false, true] {
                for round in 1..=3 {
                    let outcome =
                        call_fake_provider_failure(&server, scenario, 20, round, is_stream, 0)
                            .await;
                    let label = format!("{scenario} stream={is_stream} round={round}");
                    assert_eq!(outcome.consumed_sends, 1, "{label}: no retry");
                    assert_eq!(outcome.attempts.len(), 1, "{label}");
                    assert_eq!(
                        outcome.attempts[0].error_type.as_deref(),
                        Some("gateway_timeout"),
                        "{label}"
                    );
                    assert!(
                        outcome.error_text.contains("reason=api_gateway_timeout"),
                        "{label}: {}",
                        outcome.error_text
                    );
                    assert!(
                        outcome.cooled_down.iter().all(|cooled| !*cooled),
                        "{label}: a gateway timeout must not cool the account"
                    );
                }
            }
        }
    }

    #[test]
    fn gateway_timeout_detection_needs_524_and_a_timeout_wording() {
        let status = |code: u16| reqwest::StatusCode::from_u16(code).unwrap();
        assert!(KiroProvider::is_gateway_timeout(status(524), ""));
        assert!(KiroProvider::is_gateway_timeout(
            status(502),
            "<title>A timeout occurred | error code 524</title>"
        ));
        assert!(!KiroProvider::is_gateway_timeout(
            status(502),
            "body_bytes=1524"
        ));
        assert!(!KiroProvider::is_gateway_timeout(
            status(500),
            "internal error"
        ));
        assert!(!KiroProvider::is_gateway_timeout(
            status(400),
            "A timeout occurred. Error code 524."
        ));
    }

    #[test]
    fn server_error_client_validation_detection_needs_an_exact_reason() {
        for body in [
            r#"{"message":"x","reason":"TOOL_USE_RESULT_MISMATCH"}"#,
            r#"{"error":{"reason":"TOOL_SCHEMA_INVALID"}}"#,
            "Expected toolResult blocks at messages.3.content",
        ] {
            assert!(
                KiroProvider::is_server_error_client_validation(body),
                "{body}"
            );
        }
        for body in [
            r#"{"message":"high load","reason":"MODEL_TEMPORARILY_UNAVAILABLE"}"#,
            r#"{"message":"checking TOOL_USE_RESULT_MISMATCH","reason":"INTERNAL"}"#,
            r#"{"__type":"ValidationException","message":"tool"}"#,
            "upstream timed out",
        ] {
            assert!(
                !KiroProvider::is_server_error_client_validation(body),
                "{body}"
            );
        }
    }

    /// Production 2026-10-28: `IMAGE_COUNT_EXCEEDED` was classified as a generic `bad_request`.
    /// It is now its own reason and still fails fast (the request itself is the problem).
    #[tokio::test]
    async fn image_count_exceeded_400_is_classified_and_not_retried() {
        let server = FakeBadRequestServer::start().await;
        for round in 0..3 {
            let (hits, attempts) =
                call_fake_bad_request_provider(&server, "image_count_exceeded", 20, round, true)
                    .await;
            assert_eq!(hits, 1, "round {round}");
            assert_eq!(
                attempts
                    .last()
                    .and_then(|attempt| attempt.error_type.as_deref()),
                Some("image_count_exceeded_bad_request"),
                "round {round}"
            );
        }
        assert_eq!(
            KiroProvider::classify_bad_request_reason(
                r#"{"message":"too many inline media segments: 123 exceeds limit 100","reason":"IMAGE_COUNT_EXCEEDED"}"#
            ),
            "image_count_exceeded_bad_request"
        );
    }

    #[tokio::test]
    async fn invalid_model_400_moves_across_catalog_listed_credentials_within_budget_for_five_rounds()
     {
        let server = FakeBadRequestServer::start().await;
        for round in 0..5 {
            // Credentials 1-2 have an empty catalog (failed discovery, e.g. invalid keys);
            // 3-8 explicitly list the model. The unknown-catalog credentials must neither be
            // picked first nor serve as invalid-model alternates while listed ones remain.
            let credentials = fake_bad_request_credentials(8)
                .into_iter()
                .map(|mut credential| {
                    if credential.id.unwrap_or_default() > 2 {
                        credential.supported_models = vec!["claude-sonnet-4".to_string()];
                    }
                    credential
                })
                .collect::<Vec<_>>();
            let (hits, attempts) = call_fake_bad_request_provider_with_credentials(
                &server,
                "invalid_model",
                credentials,
                round,
                true,
            )
            .await;
            // The request moves on until the 4-attempt budget is spent.
            assert_eq!(hits, 4, "round {round}");
            let ids = attempts
                .iter()
                .map(|attempt| attempt.credential_id)
                .collect::<Vec<_>>();
            assert_eq!(
                ids.iter().collect::<HashSet<_>>().len(),
                4,
                "round {round}: {ids:?}"
            );
            assert!(
                ids.iter().all(|id| *id > 2),
                "round {round}: unknown-catalog credential used while listed ones remained: {ids:?}"
            );
            for attempt in attempts.iter().take(3) {
                assert_eq!(attempt.action, "model_unavailable_retry_next");
            }
            assert_eq!(
                attempts.last().map(|attempt| attempt.action.as_str()),
                Some("fail")
            );
        }
    }

    #[tokio::test]
    async fn sticky_session_leaves_unknown_catalog_credential_after_model_rejection_for_five_rounds()
     {
        let server = FakeBadRequestServer::start().await;
        for round in 0..5 {
            let session = format!("sticky-invalid-model-{round}");
            let mut config = Config::default();
            config.kiro_upstream_base_url = Some(server.base_url.clone());
            config.kiro_upstream_response_timeout_secs = 2;
            config.credential_retry_max_attempts = 100;
            let mut credentials = fake_bad_request_credentials(2);
            credentials[1].supported_models = vec!["claude-sonnet-4".to_string()];
            let manager = Arc::new(
                MultiTokenManager::new(config, credentials, None, None, false)
                    .expect("fake provider token manager"),
            );
            // Bind the session to the unknown-catalog credential while the listed one is busy.
            let mut bound = manager
                .acquire_context_for_session(
                    Some("claude-sonnet-4"),
                    Some(&session),
                    &HashSet::from([2]),
                )
                .await
                .unwrap();
            assert_eq!(bound.id, 1);
            manager.report_success_for_session(bound.id, Some(&session));
            bound.release_in_flight();

            let mut endpoints: HashMap<String, Arc<dyn KiroEndpoint>> = HashMap::new();
            endpoints.insert("ide".to_string(), Arc::new(IdeEndpoint));
            let provider = KiroProvider::with_proxy(
                manager.clone(),
                direct_proxy(),
                endpoints,
                "ide".to_string(),
            );
            let request_body = serde_json::json!({
                "testScenario": "invalid_model",
                "conversationState": {
                    "conversationId": session,
                    "currentMessage": {
                        "userInputMessage": {"content": "test", "modelId": "claude-sonnet-4"}
                    }
                }
            })
            .to_string();
            // A one-attempt budget forces the final-failure path (no in-request retry).
            let error = provider
                .call_api_with_context_with_request_id_and_attempt_budget(
                    &request_body,
                    Some("req-sticky-invalid-model"),
                    AcquireMode::WaitForCapacity,
                    1,
                    Some("claude-sonnet-4"),
                    Arc::new(InferenceAttemptBudget::new(1)),
                    false,
                )
                .await
                .err()
                .expect("fake upstream rejects the model");
            let attempts = KiroProvider::attempts_from_error(&error);
            assert_eq!(attempts.len(), 1, "round {round}");
            assert_eq!(
                attempts[0].credential_id, 1,
                "round {round}: sticky was used"
            );

            let mut next = manager
                .acquire_context_for_session(
                    Some("claude-sonnet-4"),
                    Some(&session),
                    &HashSet::new(),
                )
                .await
                .unwrap();
            assert_eq!(
                next.id, 2,
                "round {round}: the session must move to the catalog-listed credential"
            );
            next.release_in_flight();
        }
    }

    /// "Invalid model" from one account says nothing about the others, even when no account's
    /// own model list names the model: the request keeps switching accounts until the shared
    /// attempt budget is spent.
    #[tokio::test]
    async fn invalid_model_switches_accounts_through_the_shared_budget_for_five_rounds() {
        let server = FakeBadRequestServer::start().await;
        let mut endpoints: HashMap<String, Arc<dyn KiroEndpoint>> = HashMap::new();
        endpoints.insert("ide".to_string(), Arc::new(IdeEndpoint));
        for round in 0..5 {
            let mut config = Config::default();
            config.kiro_upstream_base_url = Some(server.base_url.clone());
            config.kiro_upstream_response_timeout_secs = 2;
            config.credential_retry_max_attempts = 3;
            let provider = KiroProvider::with_proxy(
                Arc::new(
                    MultiTokenManager::new(
                        config,
                        fake_bad_request_credentials(12),
                        None,
                        None,
                        false,
                    )
                    .expect("token manager"),
                ),
                None,
                endpoints.clone(),
                "ide".to_string(),
            );
            let request = serde_json::json!({
                "testScenario": "invalid_model",
                "conversationState": {
                    "conversationId": format!("invalid-model-budget-{round}"),
                    "currentMessage": {
                        "userInputMessage": { "content": "test", "modelId": "claude-sonnet-4" }
                    }
                }
            })
            .to_string();
            let before = server.state.scenario_hits("invalid_model");
            let error = provider
                .call_api_with_context_with_request_id_and_attempt_budget(
                    &request,
                    Some("req-invalid-model-budget"),
                    AcquireMode::WaitForCapacity,
                    1,
                    Some("claude-sonnet-4"),
                    Arc::new(InferenceAttemptBudget::new(10)),
                    false,
                )
                .await
                .err()
                .expect("every account rejects the model");
            assert_eq!(
                server.state.scenario_hits("invalid_model") - before,
                10,
                "round {round}: all ten budgeted sends were used"
            );
            let attempts = KiroProvider::attempts_from_error(&error);
            let accounts: HashSet<u64> = attempts
                .iter()
                .map(|attempt| attempt.credential_id)
                .collect();
            assert_eq!(
                accounts.len(),
                10,
                "round {round}: each send used a new account"
            );
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn provider_status_and_non_eventstream_matrix_is_private_typed_and_bounded() {
        let captured = CapturedProviderLogs::default();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .without_time()
            .with_max_level(tracing::Level::DEBUG)
            .with_writer(captured.clone())
            .finish();
        let dispatch = tracing::Dispatch::new(subscriber);
        let server = FakeBadRequestServer::start().await;
        let cases = [
            (
                "provider_status_400",
                "invalid_request",
                Some(400),
                false,
                None,
            ),
            (
                "provider_status_401",
                "auth_error",
                Some(401),
                true,
                Some("api_auth_error"),
            ),
            (
                "provider_status_403",
                "auth_error",
                Some(403),
                true,
                Some("api_auth_error"),
            ),
            (
                "provider_status_408",
                "upstream_timeout",
                Some(408),
                true,
                // 上游故障，不是账号故障：换号但不冷却。
                None,
            ),
            (
                "provider_status_429",
                "rate_limit",
                Some(429),
                true,
                Some("api_rate_limit"),
            ),
            (
                "provider_status_500",
                "server_error",
                Some(500),
                true,
                // 上游故障，不是账号故障：换号但不冷却。
                None,
            ),
            (
                "provider_status_503",
                "server_error",
                Some(503),
                true,
                // 上游故障，不是账号故障：换号但不冷却。
                None,
            ),
            (
                "provider_200_non_eventstream",
                "protocol_error",
                Some(200),
                true,
                // 上游故障，不是账号故障：换号但不冷却。
                None,
            ),
        ];
        let mut all_markers = Vec::new();

        for is_stream in [false, true] {
            for (scenario, expected_class, expected_status, retryable, cooldown_reason) in cases {
                let hits_before = server.state.scenario_hits(scenario);
                let specifications = [1usize, 20, 60]
                    .into_iter()
                    .flat_map(|pool_size| (1..=5).map(move |round| (pool_size, round)))
                    .collect::<Vec<_>>();
                let outcomes =
                    futures::stream::iter(specifications.iter().map(|(pool_size, round)| {
                        call_fake_provider_failure(
                            &server, scenario, *pool_size, *round, is_stream, 0,
                        )
                        .with_subscriber(dispatch.clone())
                    }))
                    .buffered(PROVIDER_FAILURE_MATRIX_MAX_IN_FLIGHT)
                    .collect::<Vec<_>>()
                    .await;
                let mut expected_total_sends = 0usize;
                for ((pool_size, round), outcome) in specifications.iter().zip(outcomes) {
                    let expected_sends = if retryable && *pool_size > 1 { 4 } else { 1 };
                    expected_total_sends += expected_sends;
                    assert_eq!(
                        outcome.consumed_sends, expected_sends,
                        "{scenario} stream={is_stream} pool={pool_size} round={round}"
                    );
                    assert_eq!(
                        outcome.attempts.len(),
                        expected_sends,
                        "{scenario} stream={is_stream} pool={pool_size} round={round}: every real send must have one ledger entry"
                    );
                    assert!(
                        outcome
                            .attempts
                            .iter()
                            .all(|attempt| attempt.status == expected_status),
                        "{scenario} stream={is_stream} pool={pool_size} round={round}: {:?}",
                        outcome.attempts
                    );
                    assert!(
                        outcome
                            .error_text
                            .contains(&format!("class={expected_class}")),
                        "{scenario} stream={is_stream} pool={pool_size} round={round}: {}",
                        outcome.error_text
                    );
                    assert!(outcome.error_text.len() < 1024);
                    let serialized_attempts =
                        serde_json::to_string(&outcome.attempts).expect("serialize attempts");
                    for surface in [
                        outcome.error_text.as_str(),
                        serialized_attempts.as_str(),
                        outcome.scheduler_snapshot.as_str(),
                    ] {
                        assert!(
                            !surface.contains(&outcome.marker),
                            "{scenario} stream={is_stream} pool={pool_size} round={round}: private marker escaped: {surface}"
                        );
                    }
                    if let Some(cooldown_reason) = cooldown_reason {
                        assert!(
                            outcome.cooled_down.iter().any(|cooled| *cooled),
                            "{scenario} stream={is_stream} pool={pool_size} round={round}: expected cooldown"
                        );
                        assert!(
                            outcome
                                .cooldown_reasons
                                .iter()
                                .any(|reason| reason.contains(cooldown_reason)),
                            "{scenario} stream={is_stream} pool={pool_size} round={round}: {:?}",
                            outcome.cooldown_reasons
                        );
                    } else {
                        assert!(
                            outcome.cooled_down.iter().all(|cooled| !*cooled),
                            "{scenario} stream={is_stream} pool={pool_size} round={round}: invalid requests and upstream faults must not cool credentials"
                        );
                        assert!(outcome.cooldown_reasons.is_empty());
                        assert!(outcome.cooldown_kinds.iter().all(Option::is_none));
                    }
                    all_markers.push(outcome.marker);
                }
                assert_eq!(
                    server.state.scenario_hits(scenario) - hits_before,
                    expected_total_sends,
                    "{scenario} stream={is_stream}: actual HTTP hits must equal shared inference sends"
                );
            }
        }

        let logs = captured.snapshot();
        for marker in all_markers {
            assert!(
                !logs.contains(&marker),
                "provider logs captured private upstream response marker {marker}"
            );
        }
    }

    /// Upstream faults (5xx, timeouts, broken bodies) switch accounts without cooling them down by
    /// default; rate limits and auth failures are about the account and always cool it down. The
    /// `credentialUpstreamFailureCooldownEnabled` switch restores the old cooldown for upstream
    /// faults. A send failure on an account with its own proxy may be that proxy, so it cools down.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn upstream_faults_cool_down_only_when_switched_on() {
        let server = FakeBadRequestServer::start().await;
        for (scenario, response_timeout_secs, account_fault) in [
            ("provider_status_500", 10, false),
            ("provider_status_503", 10, false),
            ("provider_status_408", 10, false),
            ("provider_200_non_eventstream", 10, false),
            ("provider_body_disconnect", 10, false),
            ("provider_header_timeout", 1, false),
            ("provider_status_429", 10, true),
            ("provider_status_401", 10, true),
        ] {
            for switch_on in [false, true] {
                for round in 1..=3 {
                    let outcome = call_fake_provider_failure_with(
                        &server,
                        scenario,
                        4,
                        round,
                        round % 2 == 0,
                        response_timeout_secs,
                        |config| config.credential_upstream_failure_cooldown_enabled = switch_on,
                    )
                    .await;
                    let switched: HashSet<_> = outcome
                        .attempts
                        .iter()
                        .map(|attempt| attempt.credential_id)
                        .collect();
                    assert_eq!(
                        switched.len(),
                        outcome.attempts.len(),
                        "{scenario} switch={switch_on} round={round}: every retry moves to another account {:?}",
                        outcome.attempts
                    );
                    let cooled = outcome.cooled_down.iter().any(|cooled| *cooled);
                    assert_eq!(
                        cooled,
                        account_fault || switch_on,
                        "{scenario} switch={switch_on} round={round}: {:?}",
                        outcome.cooldown_reasons
                    );
                }
            }
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn provider_transport_and_body_fault_matrix_is_private_typed_and_bounded() {
        let captured = CapturedProviderLogs::default();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .without_time()
            .with_max_level(tracing::Level::DEBUG)
            .with_writer(captured.clone())
            .finish();
        let dispatch = tracing::Dispatch::new(subscriber);
        let server = FakeBadRequestServer::start().await;
        let cases = [
            (
                "provider_header_timeout",
                "upstream_timeout",
                None,
                "api_timeout",
                1,
            ),
            (
                "provider_error_content_length_over_limit",
                "response_too_large",
                Some(500),
                "api_response_too_large",
                10,
            ),
            (
                "provider_error_chunked_over_limit",
                "response_too_large",
                Some(500),
                "api_response_too_large",
                10,
            ),
            (
                "provider_body_timeout",
                "upstream_timeout",
                Some(500),
                "api_timeout",
                1,
            ),
            (
                "provider_body_disconnect",
                "body_read_error",
                Some(500),
                "api_body_read_error",
                10,
            ),
            (
                "provider_malformed_utf8",
                "protocol_error",
                Some(500),
                "api_protocol_error",
                10,
            ),
        ];
        let mut all_markers = Vec::new();

        for is_stream in [false, true] {
            for (
                scenario,
                expected_class,
                expected_status,
                cooldown_reason,
                response_timeout_secs,
            ) in cases
            {
                let hits_before = server.state.scenario_hits(scenario);
                let specifications = [1usize, 20, 60]
                    .into_iter()
                    .flat_map(|pool_size| (1..=5).map(move |round| (pool_size, round)))
                    .collect::<Vec<_>>();
                let outcomes =
                    futures::stream::iter(specifications.iter().map(|(pool_size, round)| {
                        call_fake_provider_failure(
                            &server,
                            scenario,
                            *pool_size,
                            *round,
                            is_stream,
                            response_timeout_secs,
                        )
                        .with_subscriber(dispatch.clone())
                    }))
                    .buffered(PROVIDER_FAILURE_MATRIX_MAX_IN_FLIGHT)
                    .collect::<Vec<_>>()
                    .await;
                let mut expected_total_sends = 0usize;
                let mut observed_body_stage_status = false;
                for ((pool_size, round), outcome) in specifications.iter().zip(outcomes) {
                    let expected_sends = if *pool_size > 1 { 4 } else { 1 };
                    expected_total_sends += expected_sends;
                    assert_eq!(
                        outcome.consumed_sends, expected_sends,
                        "{scenario} stream={is_stream} pool={pool_size} round={round}"
                    );
                    assert_eq!(outcome.attempts.len(), expected_sends);
                    if scenario == "provider_body_timeout" {
                        observed_body_stage_status |= outcome
                            .attempts
                            .iter()
                            .any(|attempt| attempt.status == expected_status);
                        assert!(
                            outcome.attempts.iter().all(|attempt| {
                                attempt.status == expected_status || attempt.status.is_none()
                            }),
                            "{scenario} stream={is_stream} pool={pool_size} round={round}: {:?}",
                            outcome.attempts
                        );
                    } else {
                        assert!(
                            outcome
                                .attempts
                                .iter()
                                .all(|attempt| attempt.status == expected_status),
                            "{scenario} stream={is_stream} pool={pool_size} round={round}: {:?}",
                            outcome.attempts
                        );
                    }
                    assert!(
                        outcome
                            .error_text
                            .contains(&format!("class={expected_class}")),
                        "{scenario} stream={is_stream} pool={pool_size} round={round}: {}",
                        outcome.error_text
                    );
                    let serialized_attempts =
                        serde_json::to_string(&outcome.attempts).expect("serialize attempts");
                    for surface in [
                        outcome.error_text.as_str(),
                        serialized_attempts.as_str(),
                        outcome.scheduler_snapshot.as_str(),
                    ] {
                        assert!(
                            !surface.contains(&outcome.marker),
                            "{scenario} stream={is_stream} pool={pool_size} round={round}: private marker escaped: {surface}"
                        );
                    }
                    // Transport and body faults on a shared route are upstream faults, not account
                    // faults: the retry moves to other accounts without cooling any of them down.
                    // `cooldown_reason` is still the scheduler reason recorded for the attempt.
                    let _ = cooldown_reason;
                    assert!(
                        outcome.cooled_down.iter().all(|cooled| !*cooled),
                        "{scenario} stream={is_stream} pool={pool_size} round={round}: {:?}",
                        outcome.cooldown_reasons
                    );
                    assert!(outcome.cooldown_reasons.is_empty());
                    all_markers.push(outcome.marker);
                }
                if scenario == "provider_body_timeout" {
                    assert!(
                        observed_body_stage_status,
                        "stream={is_stream}: at least one timeout must occur after response headers"
                    );
                }
                let received_hits = server.state.scenario_hits(scenario) - hits_before;
                if matches!(
                    scenario,
                    "provider_header_timeout" | "provider_body_timeout"
                ) {
                    assert!(
                        (15..=expected_total_sends).contains(&received_hits),
                        "{scenario} stream={is_stream}: server receipts cannot exceed bounded send attempts"
                    );
                } else {
                    assert_eq!(
                        received_hits, expected_total_sends,
                        "{scenario} stream={is_stream}: body-stage faults must account for every real HTTP send"
                    );
                }
            }
        }

        let logs = captured.snapshot();
        for marker in all_markers {
            assert!(
                !logs.contains(&marker),
                "provider logs captured private upstream fault marker {marker}"
            );
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn provider_recovers_after_typed_failure_and_never_ledgers_headers_as_success() {
        let server = FakeBadRequestServer::start().await;
        for is_stream in [false, true] {
            for round in 1..=5 {
                let mut config = Config::default();
                config.kiro_upstream_base_url = Some(server.base_url.clone());
                config.kiro_upstream_response_timeout_secs = 2;
                config.credential_retry_max_attempts = 100;
                config.credential_server_error_cooldown_secs = 60;
                config.credential_cooldown_jitter_percent = 0;
                let manager = Arc::new(
                    MultiTokenManager::new(
                        config,
                        fake_bad_request_credentials(1),
                        None,
                        None,
                        false,
                    )
                    .expect("provider recovery token manager"),
                );
                let mut endpoints: HashMap<String, Arc<dyn KiroEndpoint>> = HashMap::new();
                endpoints.insert("ide".to_string(), Arc::new(IdeEndpoint));
                let provider = KiroProvider::with_proxy(
                    manager.clone(),
                    direct_proxy(),
                    endpoints,
                    "ide".to_string(),
                );
                let failed_body = serde_json::json!({
                    "testScenario": "provider_status_500",
                    "secretMarker": format!("RECOVERY_PRIVATE_MARKER_{is_stream}_{round}"),
                    "conversationState": {
                        "conversationId": format!("provider-failure-recovery-{is_stream}-{round}"),
                        "currentMessage": {"userInputMessage": {
                            "content": "test",
                            "modelId": "claude-sonnet-4"
                        }}
                    }
                })
                .to_string();
                let failed_budget = Arc::new(InferenceAttemptBudget::new(4));
                let failed = if is_stream {
                    provider
                        .call_api_stream_with_request_id_and_attempt_budget(
                            &failed_body,
                            Some("req-provider-recovery-failure"),
                            AcquireMode::WaitForCapacity,
                            1,
                            Some("claude-sonnet-4"),
                            failed_budget.clone(),
                            false,
                        )
                        .await
                        .map(|_| ())
                } else {
                    provider
                        .call_api_with_context_with_request_id_and_attempt_budget(
                            &failed_body,
                            Some("req-provider-recovery-failure"),
                            AcquireMode::WaitForCapacity,
                            1,
                            Some("claude-sonnet-4"),
                            failed_budget.clone(),
                            false,
                        )
                        .await
                        .map(|_| ())
                };
                assert!(failed.is_err(), "stream={is_stream} round={round}");
                assert_eq!(failed_budget.snapshot().consumed, 1);

                let recovery_body = serde_json::json!({
                    "testScenario": "provider_eventstream_headers",
                    "conversationState": {
                        "conversationId": format!("provider-success-recovery-{is_stream}-{round}"),
                        "currentMessage": {"userInputMessage": {
                            "content": "test",
                            "modelId": "claude-opus-4"
                        }}
                    }
                })
                .to_string();
                let recovery_budget = Arc::new(InferenceAttemptBudget::new(4));
                if is_stream {
                    let response = provider
                        .call_api_stream_with_request_id_and_attempt_budget(
                            &recovery_body,
                            Some("req-provider-recovery-success"),
                            AcquireMode::WaitForCapacity,
                            1,
                            Some("claude-opus-4"),
                            recovery_budget.clone(),
                            false,
                        )
                        .await
                        .unwrap_or_else(|error| {
                            panic!("stream={is_stream} round={round}: {error}")
                        });
                    let (response, completion) = response.into_parts();
                    assert_eq!(response.status(), reqwest::StatusCode::OK);
                    assert_eq!(completion.attempts().len(), 1);
                    assert_eq!(completion.attempts()[0].action, "response_headers_received");
                    let pending = manager.snapshot();
                    assert_eq!(pending.entries[0].success_count, 0);
                    assert_eq!(pending.entries[0].in_flight_requests, 1);
                    completion.report_success();
                } else {
                    let response = provider
                        .call_api_with_context_with_request_id_and_attempt_budget(
                            &recovery_body,
                            Some("req-provider-recovery-success"),
                            AcquireMode::WaitForCapacity,
                            1,
                            Some("claude-opus-4"),
                            recovery_budget.clone(),
                            false,
                        )
                        .await
                        .unwrap_or_else(|error| {
                            panic!("stream={is_stream} round={round}: {error}")
                        });
                    assert_eq!(response.attempts().len(), 1);
                    assert_eq!(response.attempts()[0].action, "response_headers_received");
                    let pending = manager.snapshot();
                    assert_eq!(pending.entries[0].success_count, 0);
                    assert_eq!(pending.entries[0].in_flight_requests, 1);
                    let (response, completion) = response.into_parts();
                    assert_eq!(response.status(), reqwest::StatusCode::OK);
                    completion.report_success();
                }
                assert_eq!(recovery_budget.snapshot().consumed, 1);
                let completed = manager.snapshot();
                assert_eq!(completed.entries[0].success_count, 1);
                assert_eq!(completed.entries[0].in_flight_requests, 0);
            }
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn eventstream_content_type_json_body_remains_for_handler_sniffing_for_five_rounds() {
        let captured = CapturedProviderLogs::default();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .without_time()
            .with_max_level(tracing::Level::DEBUG)
            .with_writer(captured.clone())
            .finish();
        let _subscriber_guard = tracing::subscriber::set_default(subscriber);
        let server = FakeBadRequestServer::start().await;
        let mut markers = Vec::new();

        for is_stream in [false, true] {
            for round in 1..=5 {
                let mut config = Config::default();
                config.kiro_upstream_base_url = Some(server.base_url.clone());
                config.kiro_upstream_response_timeout_secs = 10;
                config.credential_retry_max_attempts = 100;
                let manager = Arc::new(
                    MultiTokenManager::new(
                        config,
                        fake_bad_request_credentials(1),
                        None,
                        None,
                        false,
                    )
                    .expect("eventstream JSON sniff token manager"),
                );
                let mut endpoints: HashMap<String, Arc<dyn KiroEndpoint>> = HashMap::new();
                endpoints.insert("ide".to_string(), Arc::new(IdeEndpoint));
                let provider = KiroProvider::with_proxy(
                    manager.clone(),
                    direct_proxy(),
                    endpoints,
                    "ide".to_string(),
                );
                let marker = format!("EVENTSTREAM_JSON_PRIVATE_MARKER_{is_stream}_{round}");
                let request_body = serde_json::json!({
                    "testScenario": "provider_eventstream_json_exception",
                    "secretMarker": marker,
                    "conversationState": {
                        "conversationId": format!("eventstream-json-{is_stream}-{round}"),
                        "currentMessage": {"userInputMessage": {
                            "content": "test",
                            "modelId": "claude-sonnet-4"
                        }}
                    }
                })
                .to_string();
                let budget = Arc::new(InferenceAttemptBudget::new(4));
                if is_stream {
                    let response = provider
                        .call_api_stream_with_request_id_and_attempt_budget(
                            &request_body,
                            Some("req-eventstream-json"),
                            AcquireMode::WaitForCapacity,
                            1,
                            Some("claude-sonnet-4"),
                            budget.clone(),
                            false,
                        )
                        .await
                        .expect("eventstream-labeled JSON reaches handler");
                    let (response, completion) = response.into_parts();
                    assert_eq!(completion.attempts()[0].action, "response_headers_received");
                    let body = crate::http_client::response_bytes_with_limit_and_body_timeout(
                        response,
                        10,
                        64 * 1024,
                    )
                    .await
                    .expect("read eventstream-labeled JSON body");
                    assert!(String::from_utf8_lossy(&body).contains(&marker));
                    assert_eq!(manager.snapshot().entries[0].success_count, 0);
                    drop(completion);
                } else {
                    let response = provider
                        .call_api_with_context_with_request_id_and_attempt_budget(
                            &request_body,
                            Some("req-eventstream-json"),
                            AcquireMode::WaitForCapacity,
                            1,
                            Some("claude-sonnet-4"),
                            budget.clone(),
                            false,
                        )
                        .await
                        .expect("eventstream-labeled JSON reaches handler");
                    assert_eq!(response.attempts()[0].action, "response_headers_received");
                    let (response, completion) = response.into_parts();
                    let body = crate::http_client::response_bytes_with_limit_and_body_timeout(
                        response,
                        10,
                        64 * 1024,
                    )
                    .await
                    .expect("read eventstream-labeled JSON body");
                    assert!(String::from_utf8_lossy(&body).contains(&marker));
                    assert_eq!(manager.snapshot().entries[0].success_count, 0);
                    completion.release();
                }
                assert_eq!(budget.snapshot().consumed, 1);
                assert_eq!(manager.snapshot().entries[0].in_flight_requests, 0);
                markers.push(marker);
            }
        }

        let logs = captured.snapshot();
        for marker in markers {
            assert!(
                !logs.contains(&marker),
                "provider must not log eventstream-labeled JSON body marker {marker}"
            );
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn json_content_type_response_headers_remain_for_handler_sniffing_for_five_rounds() {
        let server = FakeBadRequestServer::start().await;

        for is_stream in [false, true] {
            for round in 1..=5 {
                let mut config = Config::default();
                config.kiro_upstream_base_url = Some(server.base_url.clone());
                config.kiro_upstream_response_timeout_secs = 10;
                config.credential_retry_max_attempts = 100;
                let manager = Arc::new(
                    MultiTokenManager::new(
                        config,
                        fake_bad_request_credentials(1),
                        None,
                        None,
                        false,
                    )
                    .expect("JSON content-type sniff token manager"),
                );
                let mut endpoints: HashMap<String, Arc<dyn KiroEndpoint>> = HashMap::new();
                endpoints.insert("ide".to_string(), Arc::new(IdeEndpoint));
                let provider = KiroProvider::with_proxy(
                    manager.clone(),
                    direct_proxy(),
                    endpoints,
                    "ide".to_string(),
                );
                let request_body = serde_json::json!({
                    "testScenario": "provider_json_headers",
                    "conversationState": {
                        "conversationId": format!("json-content-type-{is_stream}-{round}"),
                        "currentMessage": {"userInputMessage": {
                            "content": "test",
                            "modelId": "claude-sonnet-4"
                        }}
                    }
                })
                .to_string();
                let budget = Arc::new(InferenceAttemptBudget::new(4));

                if is_stream {
                    let response = provider
                        .call_api_stream_with_request_id_and_attempt_budget(
                            &request_body,
                            Some("req-json-content-type"),
                            AcquireMode::WaitForCapacity,
                            1,
                            Some("claude-sonnet-4"),
                            budget.clone(),
                            false,
                        )
                        .await
                        .expect("JSON content-type reaches handler for stream");
                    let (response, completion) = response.into_parts();
                    assert_eq!(response.status(), reqwest::StatusCode::OK);
                    assert_eq!(completion.attempts()[0].action, "response_headers_received");
                    assert_eq!(manager.snapshot().entries[0].success_count, 0);
                    drop(completion);
                } else {
                    let response = provider
                        .call_api_with_context_with_request_id_and_attempt_budget(
                            &request_body,
                            Some("req-json-content-type"),
                            AcquireMode::WaitForCapacity,
                            1,
                            Some("claude-sonnet-4"),
                            budget.clone(),
                            false,
                        )
                        .await
                        .expect("JSON content-type reaches handler for non-stream");
                    assert_eq!(response.attempts()[0].action, "response_headers_received");
                    let (response, completion) = response.into_parts();
                    assert_eq!(response.status(), reqwest::StatusCode::OK);
                    assert_eq!(manager.snapshot().entries[0].success_count, 0);
                    completion.release();
                }

                assert_eq!(budget.snapshot().consumed, 1);
                assert_eq!(manager.snapshot().entries[0].in_flight_requests, 0);
            }
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn auxiliary_and_manual_provider_errors_never_persist_raw_bodies_for_five_rounds() {
        let captured = CapturedProviderLogs::default();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .without_time()
            .with_max_level(tracing::Level::DEBUG)
            .with_writer(captured.clone())
            .finish();
        let _subscriber_guard = tracing::subscriber::set_default(subscriber);
        let server = FakeBadRequestServer::start().await;
        let mut markers = Vec::new();

        for round in 1..=5 {
            let (provider, manager) =
                fake_profile_provider(&server.base_url, fake_bad_request_credentials(1), None);

            let manual_marker = format!("MANUAL_PROVIDER_PRIVATE_MARKER_{round}");
            let manual_error = provider
                .call_api_with_credential(
                    1,
                    &serde_json::json!({
                        "testScenario": "provider_status_500",
                        "secretMarker": manual_marker
                    })
                    .to_string(),
                )
                .await
                .err()
                .expect("manual credential test upstream failure");
            assert!(manual_error.to_string().contains("class=server_error"));
            assert!(!manual_error.to_string().contains(&manual_marker));
            markers.push(manual_marker);

            let model_marker = format!("MODEL_DISCOVERY_PRIVATE_MARKER_{round}");
            server.state.set_auxiliary_marker(model_marker.clone());
            let model_error = provider
                .list_available_models()
                .await
                .expect_err("model discovery upstream failure");
            assert!(model_error.to_string().contains("class=server_error"));
            assert!(!model_error.to_string().contains(&model_marker));
            markers.push(model_marker);

            let profile_marker = format!("PROFILE_DISCOVERY_PRIVATE_MARKER_{round}");
            server.state.set_auxiliary_marker(profile_marker.clone());
            let (profile_provider, profile_manager) = fake_profile_provider(
                &server.base_url,
                vec![fake_external_idp_credential(
                    1,
                    &format!("forbidden-private-{round}"),
                )],
                None,
            );
            let ctx = profile_manager
                .acquire_context_for_credential(1)
                .await
                .expect("acquire profile privacy credential");
            let profile = profile_provider
                .fetch_enterprise_profile_arn_for_context(
                    &ctx,
                    &profile_provider.runtime_config(),
                    "fake-machine",
                    None,
                )
                .await
                .expect("403 profile discovery is a safe negative result");
            assert!(profile.is_none());
            markers.push(profile_marker);

            let snapshots = format!(
                "{} {}",
                serde_json::to_string(&manager.snapshot()).expect("manual manager snapshot"),
                serde_json::to_string(&profile_manager.snapshot())
                    .expect("profile manager snapshot")
            );
            for marker in markers.iter().rev().take(3) {
                assert!(
                    !snapshots.contains(marker),
                    "scheduler snapshot captured auxiliary marker {marker}"
                );
            }
        }

        let logs = captured.snapshot();
        for marker in markers {
            assert!(
                !logs.contains(&marker),
                "provider logs captured auxiliary response marker {marker}"
            );
        }
    }

    #[test]
    fn list_available_profiles_headers_attach_external_idp_token_type() {
        let credentials = KiroCredentials {
            auth_method: Some("external_idp".to_string()),
            ..Default::default()
        };
        let headers = KiroProvider::list_available_profiles_headers(
            &credentials,
            "token",
            &Config::default(),
            "machine",
            "codewhisperer.us-east-1.amazonaws.com",
        )
        .unwrap();

        assert_eq!(
            headers.get("TokenType").and_then(|v| v.to_str().ok()),
            Some("EXTERNAL_IDP")
        );
        assert_eq!(
            headers.get("Authorization").and_then(|v| v.to_str().ok()),
            Some("Bearer token")
        );
        assert_eq!(
            headers.get("host").and_then(|v| v.to_str().ok()),
            Some("codewhisperer.us-east-1.amazonaws.com")
        );
        let expected_x_amz_user_agent = format!(
            "aws-sdk-js/1.0.34 KiroIDE-{}-machine",
            Config::default().kiro_version
        );
        assert_eq!(
            headers
                .get("x-amz-user-agent")
                .and_then(|v| v.to_str().ok()),
            Some(expected_x_amz_user_agent.as_str())
        );
    }

    #[test]
    fn list_available_profiles_headers_do_not_attach_token_type_for_social() {
        let credentials = KiroCredentials {
            auth_method: Some("social".to_string()),
            ..Default::default()
        };
        let headers = KiroProvider::list_available_profiles_headers(
            &credentials,
            "token",
            &Config::default(),
            "machine",
            "codewhisperer.us-east-1.amazonaws.com",
        )
        .unwrap();

        assert!(headers.get("TokenType").is_none());
    }

    #[test]
    fn list_available_profiles_headers_do_not_attach_token_type_for_organization_idc() {
        // KAM / kiro-manager-lite / Kiro-Go organization IdC export.
        let credentials = KiroCredentials {
            auth_method: Some("IdC".to_string()),
            provider: Some("Enterprise".to_string()),
            client_id: Some("client".to_string()),
            client_secret: Some("secret".to_string()),
            ..Default::default()
        };
        let headers = KiroProvider::list_available_profiles_headers(
            &credentials,
            "token",
            &Config::default(),
            "machine",
            "codewhisperer.us-east-1.amazonaws.com",
        )
        .unwrap();

        assert!(headers.get("TokenType").is_none());
    }

    #[test]
    fn stream_completion_reports_success_once() {
        let mut cred = KiroCredentials::default();
        cred.access_token = Some("token".to_string());
        cred.expires_at = Some((Utc::now() + Duration::hours(1)).to_rfc3339());
        let manager = Arc::new(
            MultiTokenManager::new(Config::default(), vec![cred], None, None, false).unwrap(),
        );
        let completion = KiroStreamCompletion::new(
            manager.clone(),
            1,
            None,
            Some("session".into()),
            Some("claude-sonnet-4.5".into()),
            false,
            false,
            Vec::new(),
            Instant::now(),
        );

        completion.report_success();
        completion.report_success();

        let snapshot = manager.snapshot();
        assert_eq!(snapshot.entries[0].success_count, 1);
    }

    #[test]
    fn stream_completion_soft_failure_does_not_count_success() {
        let mut cred = KiroCredentials::default();
        cred.access_token = Some("token".to_string());
        cred.expires_at = Some((Utc::now() + Duration::hours(1)).to_rfc3339());
        let manager = Arc::new(
            MultiTokenManager::new(Config::default(), vec![cred], None, None, false).unwrap(),
        );
        let completion = KiroStreamCompletion::new(
            manager.clone(),
            1,
            None,
            Some("session".into()),
            Some("claude-sonnet-4.5".into()),
            false,
            false,
            Vec::new(),
            Instant::now(),
        );

        completion.report_soft_failure();
        completion.report_success();

        let snapshot = manager.snapshot();
        assert_eq!(snapshot.entries[0].success_count, 0);
    }

    #[test]
    fn stream_completion_upstream_failure_cools_down_only_when_switched_on() {
        for cooldown_enabled in [false, true] {
            let mut cred = KiroCredentials::default();
            cred.access_token = Some("token".to_string());
            cred.expires_at = Some((Utc::now() + Duration::hours(1)).to_rfc3339());
            let mut config = Config::default();
            config.credential_upstream_failure_cooldown_enabled = cooldown_enabled;
            let manager =
                Arc::new(MultiTokenManager::new(config, vec![cred], None, None, false).unwrap());
            let completion = KiroStreamCompletion::new(
                manager.clone(),
                1,
                None,
                Some("session".into()),
                Some("claude-sonnet-4.5".into()),
                false,
                false,
                Vec::new(),
                Instant::now(),
            );

            completion.report_upstream_stream_failure("upstream stream read error");
            completion.report_success();

            let snapshot = manager.snapshot();
            assert_eq!(snapshot.entries[0].success_count, 0);
            assert_eq!(
                snapshot.entries[0].cooled_down, cooldown_enabled,
                "cooldown_enabled={cooldown_enabled}: an upstream stream fault is not an account fault"
            );
            assert_eq!(snapshot.entries[0].failure_count, 0);
        }
    }

    /// A one-off upstream fault does not cool the account, but the same account failing
    /// `UPSTREAM_FAULT_STREAK_COOLDOWN` times in a row (no success in between) does: the problem is
    /// then most likely that account. A success resets the count.
    #[test]
    fn repeated_upstream_faults_on_one_account_cool_it_down() {
        let cred = KiroCredentials {
            access_token: Some("token".to_string()),
            expires_at: Some((Utc::now() + Duration::hours(1)).to_rfc3339()),
            ..Default::default()
        };
        let manager = Arc::new(
            MultiTokenManager::new(Config::default(), vec![cred], None, None, false).unwrap(),
        );
        let completion = || {
            KiroStreamCompletion::new(
                manager.clone(),
                1,
                None,
                None,
                Some("claude-sonnet-4.5".into()),
                false,
                false,
                Vec::new(),
                Instant::now(),
            )
        };
        let streak = crate::kiro::token_manager::UPSTREAM_FAULT_STREAK_COOLDOWN;
        for _ in 1..streak {
            completion().report_upstream_stream_failure("upstream stream read error");
            assert!(!manager.snapshot().entries[0].cooled_down);
        }
        completion().report_success();
        for _ in 1..streak {
            completion().report_upstream_stream_failure("upstream stream read error");
        }
        assert!(
            !manager.snapshot().entries[0].cooled_down,
            "a success in between starts the count again"
        );
        completion().report_upstream_stream_failure("upstream stream read error");
        assert!(
            manager.snapshot().entries[0].cooled_down,
            "the {streak}th fault in a row cools the account"
        );
    }

    /// Mock run 2026-10-30 (30% upstream 500 on every account): each account reached three faults
    /// in a row by chance, the backoff stretched the cooldowns to 10-23 s and the whole pool was
    /// cooling, so the success rate fell from 98% to below 1%. Faults spread over the pool say
    /// nothing about one account; one account failing while the others keep working still cools.
    #[test]
    fn faults_spread_over_the_pool_do_not_cool_accounts_but_one_failing_account_still_does() {
        let manager = Arc::new(
            MultiTokenManager::new(
                Config::default(),
                fake_bad_request_credentials(5),
                None,
                None,
                false,
            )
            .unwrap(),
        );
        let completion = |id: u64| {
            KiroStreamCompletion::new(
                manager.clone(),
                id,
                None,
                None,
                Some("claude-sonnet-4.5".into()),
                false,
                false,
                Vec::new(),
                Instant::now(),
            )
        };
        let cooled = |id: u64| {
            manager
                .snapshot()
                .entries
                .iter()
                .find(|entry| entry.id == id)
                .is_some_and(|entry| entry.cooled_down)
        };

        // A wave across the pool: every account fails round after round.
        for _ in 0..4 {
            for id in 1..=5 {
                completion(id).report_upstream_stream_failure("upstream stream read error");
            }
        }
        assert!(
            (1..=5).all(|id| !cooled(id)),
            "a pool-wide wave must not cool the pool"
        );

        // Account 1 alone keeps failing while the rest of the pool answers.
        let streak = crate::kiro::token_manager::UPSTREAM_FAULT_STREAK_COOLDOWN;
        for round in 1..=streak {
            for id in 2..=5 {
                completion(id).report_success();
            }
            completion(1).report_upstream_stream_failure("upstream stream read error");
            assert_eq!(cooled(1), round == streak, "round {round}");
        }
        assert!((2..=5).all(|id| !cooled(id)));
    }

    #[test]
    fn api_completion_drop_releases_in_flight_without_counting_success() {
        let mut cred = KiroCredentials::default();
        cred.access_token = Some("token".to_string());
        cred.expires_at = Some((Utc::now() + Duration::hours(1)).to_rfc3339());
        let manager = Arc::new(
            MultiTokenManager::new(Config::default(), vec![cred], None, None, false).unwrap(),
        );
        let lease = manager.acquire_in_flight_lease_for_test(1);

        {
            let _completion = super::KiroApiCompletion::new(
                manager.clone(),
                1,
                lease,
                Some("session".into()),
                Some("claude-sonnet-4.5".into()),
                false,
                false,
                Vec::new(),
                Instant::now(),
            );
        }

        let snapshot = manager.snapshot();
        assert_eq!(snapshot.entries[0].in_flight_requests, 0);
        assert_eq!(snapshot.entries[0].success_count, 0);
    }

    fn degrade_test_credential() -> KiroCredentials {
        KiroCredentials {
            access_token: Some("token".to_string()),
            expires_at: Some((Utc::now() + Duration::hours(1)).to_rfc3339()),
            ..Default::default()
        }
    }

    fn degrade_test_manager() -> Arc<MultiTokenManager> {
        Arc::new(
            MultiTokenManager::new(
                Config::default(),
                vec![degrade_test_credential()],
                None,
                None,
                false,
            )
            .unwrap(),
        )
    }

    const DEGRADE_MODEL: &str = "claude-sonnet-4.5";

    fn degrade_stream_completion(manager: &Arc<MultiTokenManager>) -> KiroStreamCompletion {
        KiroStreamCompletion::new(
            manager.clone(),
            1,
            None,
            None,
            Some(DEGRADE_MODEL.into()),
            false,
            false,
            Vec::new(),
            Instant::now(),
        )
    }

    /// 端到端：流式空回 → 劣化分累积，且不冷却账号（默认 credentialEmptyTurnCooldownEnabled=false）。
    #[test]
    fn stream_empty_turn_feeds_the_degrade_score_without_cooling() {
        let manager = degrade_test_manager();
        let weight = Config::default().credential_degrade_empty_turn_weight;
        degrade_stream_completion(&manager).report_empty_turn("only usage");
        assert!((manager.degrade_score_for_test(1, Some(DEGRADE_MODEL)) - weight).abs() < 1e-3);
        let snapshot = manager.snapshot();
        assert!(!snapshot.entries[0].cooled_down, "空回默认不冷却");
        assert_eq!(
            snapshot.entries[0].in_flight_requests, 0,
            "空回必须释放并发占用"
        );
    }

    /// 端到端：非流式空回同样累积劣化分。
    #[test]
    fn api_empty_turn_feeds_the_degrade_score() {
        let manager = degrade_test_manager();
        let lease = manager.acquire_in_flight_lease_for_test(1);
        let completion = super::KiroApiCompletion::new(
            manager.clone(),
            1,
            lease,
            None,
            Some(DEGRADE_MODEL.into()),
            false,
            false,
            Vec::new(),
            Instant::now(),
        );
        completion.report_empty_turn("json_stream_incomplete_body");
        drop(completion);
        assert!(manager.degrade_score_for_test(1, Some(DEGRADE_MODEL)) > 0.0);
        assert_eq!(manager.snapshot().entries[0].in_flight_requests, 0);
    }

    /// 端到端：上游流故障（不冷却时）累积较低权重的劣化分；成功按系数衰减。
    #[test]
    fn upstream_stream_failure_and_success_move_the_degrade_score() {
        let manager = degrade_test_manager();
        let config = Config::default();
        degrade_stream_completion(&manager).report_upstream_stream_failure("read error");
        let after_failure = manager.degrade_score_for_test(1, Some(DEGRADE_MODEL));
        assert!((after_failure - config.credential_degrade_stream_weight).abs() < 1e-3);

        degrade_stream_completion(&manager).report_success();
        let after_success = manager.degrade_score_for_test(1, Some(DEGRADE_MODEL));
        assert!(
            (after_success - after_failure * config.credential_degrade_success_decay).abs() < 1e-3,
            "成功按 successDecay 衰减: {after_failure} -> {after_success}"
        );
    }

    /// 同一个完成对象重复上报只记一次，不会把单次空回放大成多次。
    #[test]
    fn repeated_reports_on_one_completion_count_once() {
        let manager = degrade_test_manager();
        let completion = degrade_stream_completion(&manager);
        completion.report_empty_turn("only usage");
        completion.report_empty_turn("only usage");
        completion.report_upstream_stream_failure("read error");
        drop(completion);
        let weight = Config::default().credential_degrade_empty_turn_weight;
        assert!((manager.degrade_score_for_test(1, Some(DEGRADE_MODEL)) - weight).abs() < 1e-3);
    }

    /// 开关关闭：完全不记劣化分。
    #[test]
    fn disabled_degrade_records_nothing() {
        let manager = degrade_test_manager();
        manager
            .update_runtime_config(|config| config.credential_degrade_enabled = false)
            .unwrap();
        degrade_stream_completion(&manager).report_empty_turn("only usage");
        assert_eq!(manager.degrade_score_for_test(1, Some(DEGRADE_MODEL)), 0.0);
    }

    #[test]
    fn api_completion_report_success_once() {
        let mut cred = KiroCredentials::default();
        cred.access_token = Some("token".to_string());
        cred.expires_at = Some((Utc::now() + Duration::hours(1)).to_rfc3339());
        let manager = Arc::new(
            MultiTokenManager::new(Config::default(), vec![cred], None, None, false).unwrap(),
        );
        let lease = manager.acquire_in_flight_lease_for_test(1);

        let completion = super::KiroApiCompletion::new(
            manager.clone(),
            1,
            lease,
            Some("session".into()),
            Some("claude-sonnet-4.5".into()),
            false,
            false,
            Vec::new(),
            Instant::now(),
        );
        completion.report_success();
        completion.report_success();
        drop(completion);

        let snapshot = manager.snapshot();
        assert_eq!(snapshot.entries[0].in_flight_requests, 0);
        assert_eq!(snapshot.entries[0].success_count, 1);
    }

    #[test]
    fn mcp_completion_holds_lease_until_validated_success_for_five_rounds() {
        for _ in 0..5 {
            let mut credential = KiroCredentials::default();
            credential.access_token = Some("mcp-success-token".to_string());
            credential.expires_at = Some((Utc::now() + Duration::hours(1)).to_rfc3339());
            let manager = Arc::new(
                MultiTokenManager::new(Config::default(), vec![credential], None, None, false)
                    .unwrap(),
            );
            let completion = McpCallCompletion::new(
                manager.clone(),
                1,
                "mcp-account".to_string(),
                manager.acquire_in_flight_lease_for_test(1),
                Vec::new(),
                0,
                reqwest::StatusCode::OK,
                Instant::now(),
            );

            let pending = manager.snapshot();
            assert_eq!(pending.entries[0].in_flight_requests, 1);
            assert_eq!(pending.entries[0].success_count, 0);

            completion.report_success();
            completion.report_success();

            let attribution = completion.attribution();
            assert_eq!(attribution.credential_id, Some(1));
            assert_eq!(attribution.credential_label.as_deref(), Some("mcp-account"));
            assert_eq!(attribution.attempts.len(), 1);
            assert_eq!(attribution.attempts[0].credential_id, 1);
            assert_eq!(attribution.attempts[0].status, Some(200));
            assert_eq!(attribution.attempts[0].action, "success");

            let completed = manager.snapshot();
            assert_eq!(completed.entries[0].in_flight_requests, 0);
            assert_eq!(completed.entries[0].success_count, 1);
        }
    }

    #[test]
    fn mcp_completion_failure_types_release_without_poisoning_core_credentials_for_five_rounds() {
        for kind in [
            McpCallFailureKind::Scheduler,
            McpCallFailureKind::InvalidRequest,
            McpCallFailureKind::AttemptLimit,
            McpCallFailureKind::AuxiliaryAttemptLimit,
            McpCallFailureKind::AuxiliaryConcurrency,
            McpCallFailureKind::RateLimit,
            McpCallFailureKind::Timeout,
            McpCallFailureKind::ResponseTooLarge,
            McpCallFailureKind::BodyRead,
            McpCallFailureKind::Protocol,
            McpCallFailureKind::Upstream,
        ] {
            for _ in 0..5 {
                let mut config = Config::default();
                config.credential_transient_cooldown_secs = 60;
                let mut credential = KiroCredentials::default();
                credential.access_token = Some("mcp-failure-token".to_string());
                credential.expires_at = Some((Utc::now() + Duration::hours(1)).to_rfc3339());
                let manager = Arc::new(
                    MultiTokenManager::new(config, vec![credential], None, None, false).unwrap(),
                );
                let completion = McpCallCompletion::new(
                    manager.clone(),
                    1,
                    "mcp-account".to_string(),
                    manager.acquire_in_flight_lease_for_test(1),
                    Vec::new(),
                    0,
                    reqwest::StatusCode::OK,
                    Instant::now(),
                );

                completion.report_failure(kind);
                completion.report_success();

                let attribution = completion.attribution();
                assert_eq!(attribution.attempts.len(), 1);
                assert_eq!(attribution.attempts[0].action, "fail");
                assert_eq!(
                    attribution.attempts[0].error_type.as_deref(),
                    Some(kind.as_error_type())
                );
                assert_eq!(
                    attribution.attempts[0].error_message.as_deref(),
                    Some(kind.scheduler_reason())
                );
                assert!(!format!("{:?}", attribution.attempts).contains("private-result-marker"));

                let snapshot = manager.snapshot();
                assert_eq!(snapshot.entries[0].in_flight_requests, 0);
                assert_eq!(snapshot.entries[0].success_count, 0);
                assert!(!snapshot.entries[0].cooled_down);
                assert_eq!(snapshot.entries[0].last_error_kind.as_deref(), None);
                assert_eq!(snapshot.entries[0].last_error_reason.as_deref(), None);
            }
        }
    }

    #[test]
    fn mcp_completion_drop_releases_pending_lease_without_false_success_for_five_rounds() {
        for _ in 0..5 {
            let mut credential = KiroCredentials::default();
            credential.access_token = Some("mcp-cancelled-token".to_string());
            credential.expires_at = Some((Utc::now() + Duration::hours(1)).to_rfc3339());
            let manager = Arc::new(
                MultiTokenManager::new(Config::default(), vec![credential], None, None, false)
                    .unwrap(),
            );
            let completion = McpCallCompletion::new(
                manager.clone(),
                1,
                "mcp-account".to_string(),
                manager.acquire_in_flight_lease_for_test(1),
                Vec::new(),
                0,
                reqwest::StatusCode::OK,
                Instant::now(),
            );

            assert_eq!(manager.snapshot().entries[0].in_flight_requests, 1);
            drop(completion);

            let snapshot = manager.snapshot();
            assert_eq!(snapshot.entries[0].in_flight_requests, 0);
            assert_eq!(snapshot.entries[0].success_count, 0);
            assert!(!snapshot.entries[0].cooled_down);
        }
    }

    #[test]
    fn accepts_only_binary_event_stream_content_types() {
        assert!(KiroProvider::is_event_stream_content_type(
            "application/vnd.amazon.eventstream"
        ));
        assert!(KiroProvider::is_event_stream_content_type(
            "application/octet-stream; charset=utf-8"
        ));
        assert!(!KiroProvider::is_event_stream_content_type(
            "application/json"
        ));
        assert!(!KiroProvider::is_event_stream_content_type("text/plain"));
    }

    #[test]
    fn auto_retry_attempts_are_bounded_independently_of_credential_pool_size() {
        let config = Config::default();

        assert_eq!(KiroProvider::test_max_retry_attempts(1, &config), 3);
        assert_eq!(KiroProvider::test_max_retry_attempts(3, &config), 3);
        assert_eq!(KiroProvider::test_max_retry_attempts(25, &config), 3);
        assert_eq!(KiroProvider::test_max_retry_attempts(10_000, &config), 3);
    }

    #[test]
    fn configured_retry_attempts_override_auto_pool_size() {
        let mut config = Config::default();
        config.credential_retry_max_attempts = 12;

        assert_eq!(KiroProvider::test_max_retry_attempts(1, &config), 12);
        assert_eq!(KiroProvider::test_max_retry_attempts(25, &config), 12);
        assert_eq!(KiroProvider::test_max_retry_attempts(10_000, &config), 12);
    }

    /// S1：账号级 429 只换账号；所有账号和轮次耗尽后失败，不推进 Region。
    #[tokio::test]
    async fn s1_berserk_exhausts_exactly_accounts_times_rounds_without_region_fallback() {
        for pool_size in [1usize, 3, 8] {
            for rounds in [1u32, 2, 3] {
                let server =
                    RotationServer::start(rule_always(RotationReply::TooManyRequests)).await;
                let settings = RotationConfig::new(pool_size)
                    .berserk(rounds)
                    .with_region_rotation();
                let result =
                    call_rotation_provider(&server, settings, &format!("s1-{pool_size}-{rounds}"))
                        .await;

                assert!(result.is_err(), "全 429 必须最终失败");
                let attempts = server.state.attempts();
                let expected = pool_size * rounds as usize;
                assert_eq!(
                    attempts.len(),
                    expected,
                    "pool={pool_size} rounds={rounds}：普通 429 只能按账号×轮数重试"
                );

                let mut seen: HashMap<u64, usize> = HashMap::new();
                for attempt in &attempts {
                    assert_eq!(attempt.region, "us-east-1", "429 不得切换 Region");
                    *seen.entry(attempt.account).or_insert(0) += 1;
                }
                assert_eq!(seen.len(), pool_size);
                for (account, count) in seen {
                    assert_eq!(count, rounds as usize, "账号 {account} 每轮应恰好尝试一次");
                }
            }
        }
    }

    #[tokio::test]
    async fn berserk_rounds_preserve_request_exclusions() {
        for stream in [false, true] {
            let (server, manager, provider) =
                dispatch_deadline_fixture(4, rule_always(RotationReply::TooManyRequests)).await;
            manager
                .update_runtime_config(|config| {
                    config.local_berserk_mode_enabled = true;
                    config.local_berserk_max_rounds = 2;
                    config.local_berserk_round_delay_ms = 0;
                })
                .expect("enable two retry rounds");
            manager
                .set_credential_route_policy(
                    1,
                    crate::model::config::ExternalPoolRouteMode::AllowList,
                    vec!["/ha".into()],
                )
                .expect("restrict account 1 to another route");
            let budget = Arc::new(InferenceAttemptBudget::new(8));
            budget.set_dispatch_route("/cc/v1/messages");
            budget.exclude_empty_turn_credential(2);
            budget
                .forced_dispatch
                .get_or_init(Default::default)
                .select("claude-sonnet-4".into(), HashSet::from([1, 2, 3]));

            dispatch_deadline_test_call(&provider, budget.clone(), stream)
                .await
                .expect_err("all eligible accounts returned 429");
            let accounts: Vec<_> = server
                .state
                .attempts()
                .iter()
                .map(|attempt| attempt.account)
                .collect();
            assert_eq!(accounts, [3, 3], "stream={stream}");
            assert_eq!(budget.snapshot().consumed, 2);
        }
    }

    /// S3：账号级 429 穷尽所有账号后，不能借用备用 Region 重放。
    #[tokio::test]
    async fn s3_berserk_429_switches_accounts_without_switching_region() {
        for pool_size in [2usize, 5, 12] {
            let server = RotationServer::start(rule_always(RotationReply::TooManyRequests)).await;
            let settings = RotationConfig::new(pool_size)
                .berserk(1)
                .with_region_rotation();
            let result =
                call_rotation_provider(&server, settings, &format!("s3-{pool_size}")).await;

            assert!(result.is_err(), "所有账号都返回 429 时必须失败");
            let attempts = server.state.attempts();
            assert_eq!(
                attempts.len(),
                pool_size,
                "pool={pool_size}：账号池每个账号只尝试一次"
            );
            assert!(attempts.iter().all(|attempt| attempt.region == "us-east-1"));
            let first_round_accounts: HashSet<u64> =
                attempts.iter().map(|attempt| attempt.account).collect();
            assert_eq!(
                first_round_accounts.len(),
                pool_size,
                "账号级 429 必须换到不同账号，不得换 Region"
            );
        }
    }

    /// S2：最后一个账号才成功 —— 恰好轮到即停，不多打一次上游。
    #[tokio::test]
    async fn s2_berserk_stops_immediately_once_an_account_succeeds() {
        for pool_size in [2usize, 6, 20] {
            let lucky = pool_size as u64;
            let rule: RotationRule = Arc::new(move |attempt: &RotationAttempt| {
                if attempt.account == lucky {
                    RotationReply::Success
                } else {
                    RotationReply::TooManyRequests
                }
            });
            let server = RotationServer::start(rule).await;
            let settings = RotationConfig::new(pool_size)
                .berserk(3)
                .with_region_rotation();
            let result =
                call_rotation_provider(&server, settings, &format!("s2-{pool_size}")).await;

            assert!(result.is_ok(), "存在可用账号时必须成功");
            let attempts = server.state.attempts();
            assert!(
                attempts.len() <= pool_size,
                "pool={pool_size}：命中后应立刻停止，实际打了 {} 次",
                attempts.len()
            );
            assert_eq!(
                attempts.last().expect("至少一次尝试").account,
                lucky,
                "最后一次尝试应当是成功的那个账号"
            );
            // 成功账号只应被使用一次，不应在成功后继续轮换。
            assert_eq!(
                attempts
                    .iter()
                    .filter(|attempt| attempt.account == lucky)
                    .count(),
                1
            );
        }
    }

    /// S8：两个开关全关 —— 调度序列必须与改造之前逐项一致（单端点、不做笛卡尔积）。
    #[tokio::test]
    async fn s8_both_switches_off_keeps_the_legacy_single_endpoint_behaviour() {
        for pool_size in [1usize, 4, 10] {
            let server = RotationServer::start(rule_always(RotationReply::TooManyRequests)).await;
            let settings = RotationConfig::new(pool_size);
            let result =
                call_rotation_provider(&server, settings, &format!("s8-{pool_size}")).await;

            assert!(result.is_err());
            let regions: HashSet<String> = server.state.regions().into_iter().collect();
            assert_eq!(
                regions.len(),
                1,
                "pool={pool_size}：开关全关时不得出现第二个端点，实际 {regions:?}"
            );
            // 关闭时必须落在凭据自身的 region 上，即改造之前的默认端点。
            assert_eq!(
                regions.into_iter().next().expect("单一端点"),
                Config::default().effective_api_region(),
                "开关全关时必须使用改造之前的默认端点"
            );
        }
    }

    /// S9：只开端点轮换（普通模式）—— 不做多轮笛卡尔积；
    /// 换到另一个账号时，必须用该账号自己的主端点（否则 profileArn 与端点 region 不一致，
    /// Kiro 会返回 "Improperly formed request"，现网 2026-10-21 的 429 换号全部失败）。
    #[tokio::test]
    async fn s9_region_rotation_alone_switches_endpoints_without_berserk_amplification() {
        for pool_size in [2usize, 5] {
            let server = RotationServer::start(rule_always(RotationReply::TooManyRequests)).await;
            let settings = RotationConfig::new(pool_size).with_region_rotation();
            let result =
                call_rotation_provider(&server, settings, &format!("s9-{pool_size}")).await;

            assert!(result.is_err());
            let attempts = server.state.attempts();
            let mut first_region_by_account: HashMap<u64, String> = HashMap::new();
            for attempt in &attempts {
                first_region_by_account
                    .entry(attempt.account)
                    .or_insert_with(|| attempt.region.clone());
            }
            assert!(
                first_region_by_account
                    .values()
                    .all(|region| region == "us-east-1"),
                "pool={pool_size}：换号后每个账号的首次尝试必须用自己的主端点，实际 {first_region_by_account:?}"
            );
            assert!(
                attempts
                    .iter()
                    .all(|a| KIRO_ROTATION_REGIONS.contains(&a.region.as_str())),
                "只能落在内置的两个官方端点上"
            );
            // 普通模式不豁免尝试预算，总量必须远小于狂暴模式的 账号×端点×轮数。
            assert!(
                attempts.len() <= pool_size * KIRO_ROTATION_REGIONS.len(),
                "pool={pool_size}：普通模式不应放大到狂暴规模，实际 {} 次",
                attempts.len()
            );
        }
    }

    /// S4：第一轮账号级 429 耗尽，第二轮从主 Region 重试并恢复。
    #[tokio::test]
    async fn s4_berserk_recovers_on_a_later_round() {
        for pool_size in [2usize, 4] {
            let first_round = pool_size;
            let seen = Arc::new(AtomicUsize::new(0));
            let rule: RotationRule = Arc::new(move |_: &RotationAttempt| {
                // 前一整轮的账号全部 429，之后恢复。
                if seen.fetch_add(1, Ordering::SeqCst) < first_round {
                    RotationReply::TooManyRequests
                } else {
                    RotationReply::Success
                }
            });
            let server = RotationServer::start(rule).await;

            // 只给 1 轮：第一轮全败后没有第二轮可用，必须失败。
            let single = RotationConfig::new(pool_size)
                .berserk(1)
                .with_region_rotation();
            assert!(
                call_rotation_provider(&server, single, &format!("s4-single-{pool_size}"))
                    .await
                    .is_err(),
                "pool={pool_size}：只配 1 轮时不应该等到第二轮的恢复"
            );
            assert_eq!(server.state.attempts().len(), first_round);

            // 给 2 轮：第二轮第一次尝试即命中。
            let seen = Arc::new(AtomicUsize::new(0));
            let rule: RotationRule = Arc::new(move |_: &RotationAttempt| {
                if seen.fetch_add(1, Ordering::SeqCst) < first_round {
                    RotationReply::TooManyRequests
                } else {
                    RotationReply::Success
                }
            });
            let server = RotationServer::start(rule).await;
            let two_rounds = RotationConfig::new(pool_size)
                .berserk(2)
                .with_region_rotation();
            assert!(
                call_rotation_provider(&server, two_rounds, &format!("s4-two-{pool_size}"))
                    .await
                    .is_ok(),
                "pool={pool_size}：配 2 轮时第二轮应当成功"
            );
            assert_eq!(
                server.state.attempts().len(),
                first_round + 1,
                "pool={pool_size}：第二轮第一次尝试应命中"
            );
            assert!(
                server
                    .state
                    .attempts()
                    .iter()
                    .all(|attempt| attempt.region == "us-east-1")
            );
        }
    }

    /// S5：带 `Retry-After` 的 429 —— 属于 kiro-rs-main 三分法的第 ② 类，
    /// 必须立即返回，不进入狂暴轮换。
    #[tokio::test]
    async fn s5_rate_limit_with_retry_after_does_not_trigger_berserk() {
        let server =
            RotationServer::start(rule_always(RotationReply::TooManyRequestsWithRetryAfter)).await;
        let settings = RotationConfig::new(8).berserk(3).with_region_rotation();
        let result = call_rotation_provider(&server, settings, "s5").await;

        assert!(result.is_err());
        let attempts = server.state.attempts().len();
        assert!(
            attempts < 8 * KIRO_ROTATION_REGIONS.len(),
            "带 Retry-After 的 429 不应打满整个 账号×端点 矩阵，实际 {attempts} 次"
        );
    }

    /// S6：风控型 429（suspicious activity）—— 第 ① 类，走冷却+故障转移，不狂暴。
    #[tokio::test]
    async fn s6_risk_control_rate_limit_does_not_trigger_berserk() {
        let server = RotationServer::start(rule_always(RotationReply::RiskControl)).await;
        let settings = RotationConfig::new(6).berserk(3).with_region_rotation();
        let result = call_rotation_provider(&server, settings, "s6").await;

        assert!(result.is_err());
        let attempts = server.state.attempts();
        // 风控账号会被冷却剔除，每个账号最多被试一次，绝不会 ×端点×轮数 地放大。
        let mut per_account: HashMap<u64, usize> = HashMap::new();
        for attempt in &attempts {
            *per_account.entry(attempt.account).or_insert(0) += 1;
        }
        for (account, count) in per_account {
            assert_eq!(
                count, 1,
                "风控型 429 的账号 {account} 不应被反复重试（实际 {count} 次）"
            );
        }
    }

    /// S7：400 / 403 属于终止类，必须立即停止，不参与轮换。
    #[tokio::test]
    async fn s7_terminal_failures_stop_immediately_even_in_berserk_mode() {
        for reply in [RotationReply::BadRequest, RotationReply::Forbidden] {
            let server = RotationServer::start(rule_always(reply)).await;
            let settings = RotationConfig::new(6).berserk(3).with_region_rotation();
            let result = call_rotation_provider(&server, settings, "s7").await;

            assert!(result.is_err());
            let attempts = server.state.attempts().len();
            assert!(
                attempts < 6 * KIRO_ROTATION_REGIONS.len(),
                "{reply:?}：终止类错误不应打满 账号×端点 矩阵，实际 {attempts} 次"
            );
        }
    }

    /// 瞬态失败（5xx/408/429）后的重试必须换新的会话标识，否则 Kiro 对同一标识的重发一律返回
    /// "Improperly formed request"。
    #[tokio::test]
    async fn retries_after_server_errors_use_fresh_conversation_identity() {
        let rule: RotationRule = Arc::new(|attempt: &RotationAttempt| {
            if attempt.account == 1 {
                RotationReply::ServerError
            } else {
                RotationReply::Success
            }
        });
        let server = RotationServer::start(rule).await;
        let result = call_rotation_provider(&server, RotationConfig::new(2), "conv-5xx").await;
        assert!(result.is_ok(), "retry on the second account should succeed");
        let ids = server.state.conversation_identities();
        assert_eq!(ids.len(), 2, "one failed attempt and one retry: {ids:?}");
        assert_eq!(ids[0].0, "conv-5xx");
        assert_eq!(ids[0].1.as_deref(), Some("conv-5xx-continuation"));
        assert_ne!(
            ids[1].0, ids[0].0,
            "retry after 5xx must use a new conversationId"
        );
        assert_ne!(
            ids[1].1, ids[0].1,
            "retry after 5xx must use a new agentContinuationId"
        );
        assert!(uuid::Uuid::parse_str(&ids[1].0).is_ok());

        let rule: RotationRule = Arc::new(|attempt: &RotationAttempt| {
            if attempt.account == 1 {
                RotationReply::TooManyRequests
            } else {
                RotationReply::Success
            }
        });
        let server = RotationServer::start(rule).await;
        let result = call_rotation_provider(&server, RotationConfig::new(2), "conv-429").await;
        assert!(result.is_ok());
        let ids = server.state.conversation_identities();
        assert_eq!(ids.len(), 2);
        assert_eq!(ids[0].0, "conv-429");
        assert_ne!(
            ids[1].0, "conv-429",
            "retry after 429 must use a new conversationId: {ids:?}"
        );
        assert_ne!(ids[1].1.as_deref(), Some("conv-429-continuation"));
    }

    /// Mock scenario 2026-10-30 (30% upstream 500 at 40 concurrent requests, every slot taken):
    /// 157 of 159 upstream errors reached the client because the retry needed a credential with
    /// a free slot at that very moment. The retry now queues for a busy healthy credential and
    /// is served once it frees its slot.
    #[tokio::test]
    async fn a_server_error_under_full_load_retries_on_a_busy_healthy_credential() {
        let rule: RotationRule = Arc::new(|attempt: &RotationAttempt| {
            if attempt.account == 1 {
                RotationReply::ServerError
            } else {
                RotationReply::Success
            }
        });
        let server = RotationServer::start(rule).await;
        let mut config = Config::default();
        config.kiro_upstream_base_url = Some(server.base_url.clone());
        config.kiro_upstream_response_timeout_secs = 5;
        config.credential_max_concurrent_requests = 1;
        config.credential_warmup_requests = 0;
        config.dispatch_max_queued_requests = 1;
        config.credential_dispatch_max_wait_secs = 10;
        let manager = Arc::new(
            MultiTokenManager::new(config, fake_bad_request_credentials(2), None, None, false)
                .expect("full-load token manager"),
        );
        // Credential 2 is busy with another request, and one more request waits in the queue,
        // so the queue is full when credential 1 fails.
        let mut busy = manager
            .acquire_context_for_dispatch(
                None,
                None,
                &HashSet::from([1]),
                AcquireMode::WaitForCapacity,
                DispatchAdmission::New,
                1,
                None,
            )
            .await
            .expect("occupy credential 2");
        assert_eq!(busy.id, 2);
        let queued = {
            let manager = manager.clone();
            tokio::spawn(async move {
                manager
                    .acquire_context_for_dispatch(
                        None,
                        None,
                        &HashSet::from([1]),
                        AcquireMode::WaitForCapacity,
                        DispatchAdmission::New,
                        1,
                        None,
                    )
                    .await
            })
        };
        let queued_requests = || {
            manager
                .dispatch_is_progressing(std::time::Duration::from_secs(3600))
                .queued_requests
        };
        for _ in 0..200 {
            if queued_requests() == 1 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert_eq!(queued_requests(), 1, "the queue (limit 1) is full");

        let provider = ide_provider_off_runtime(manager.clone()).await;
        let request_body = serde_json::json!({
            "conversationState": {
                "conversationId": "conv-full-load",
                "currentMessage": {
                    "userInputMessage": {"content": "test", "modelId": "claude-sonnet-4"}
                }
            }
        })
        .to_string();
        let call = tokio::spawn(async move {
            provider
                .call_api_with_context_with_request_id_and_attempt_budget(
                    &request_body,
                    Some("req-full-load"),
                    AcquireMode::WaitForCapacity,
                    1,
                    Some("claude-sonnet-4"),
                    Arc::new(InferenceAttemptBudget::new(4)),
                    false,
                )
                .await
                .map(|_| ())
        });
        // Let the call fail on credential 1 and queue its retry, then free credential 2.
        for _ in 0..400 {
            if !server.state.attempts().is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert!(
            !call.is_finished(),
            "the retry must wait for the busy credential instead of failing"
        );
        busy.release_in_flight();
        let mut queued = tokio::time::timeout(std::time::Duration::from_secs(10), queued)
            .await
            .expect("queued request served")
            .unwrap()
            .expect("queued request gets credential 2");
        queued.release_in_flight();

        let result = tokio::time::timeout(std::time::Duration::from_secs(10), call)
            .await
            .expect("retried call finished")
            .unwrap();
        assert!(result.is_ok(), "{result:?}");
        let accounts: Vec<u64> = server
            .state
            .attempts()
            .into_iter()
            .map(|attempt| attempt.account)
            .collect();
        assert_eq!(accounts, vec![1, 2]);
    }

    #[test]
    fn refresh_kiro_request_identity_only_swaps_the_ids() {
        let body = r#"{"conversationState":{"agentContinuationId":"c-1","conversationId":"conv-1","currentMessage":{"userInputMessage":{"content":"conversationId conv-1"}}},"profileArn":"arn"}"#;
        let refreshed = super::refresh_kiro_request_identity(body).expect("ids located");
        let value: serde_json::Value = serde_json::from_str(&refreshed).expect("json");
        let conversation = value["conversationState"]["conversationId"]
            .as_str()
            .unwrap();
        let continuation = value["conversationState"]["agentContinuationId"]
            .as_str()
            .unwrap();
        assert!(uuid::Uuid::parse_str(conversation).is_ok());
        assert!(uuid::Uuid::parse_str(continuation).is_ok());
        assert_ne!(conversation, continuation);
        // Everything else, including text that merely mentions the old id, is untouched.
        let restored = refreshed
            .replace(conversation, "conv-1")
            .replace(continuation, "c-1");
        assert_eq!(restored, body);

        assert!(super::refresh_kiro_request_identity(r#"{"conversationState":{}}"#).is_none());
        assert!(super::refresh_kiro_request_identity("not json").is_none());
    }

    /// conversationId 不一定是 36 位 UUID：客户端可以通过 `metadata.user_id` 换出别的形状。
    /// 换身份必须对任意长度都成立，不能假设 UUID 的定长。
    #[test]
    fn refresh_kiro_request_identity_accepts_any_conversation_id_length() {
        for id in ["", "a", "conv-1", &"x".repeat(2000)] {
            let body =
                format!(r#"{{"conversationState":{{"conversationId":"{id}","history":[]}}}}"#);
            let refreshed = super::refresh_kiro_request_identity(&body).expect("located");
            let value: serde_json::Value = serde_json::from_str(&refreshed).unwrap();
            let conversation = value["conversationState"]["conversationId"]
                .as_str()
                .unwrap();
            assert_eq!(conversation.len(), 36);
            let restored = refreshed.replacen(conversation, id, 1);
            assert_eq!(restored, body);
        }

        // 正文里出现同一个字符串不算冲突：只匹配完整片段 `"conversationId":"<id>"`。
        let echo =
            r#"{"conversationState":{"conversationId":"dup"},"history":[{"content":"dup"}]}"#;
        assert!(super::refresh_kiro_request_identity(echo).is_some());

        // 完整片段出现两次时无法确定改哪个，按原样重发，让上游裁决。
        let ambiguous = r#"{"conversationState":{"conversationId":"dup","agentContinuationId":"a"},"history":[{"conversationId":"dup"}]}"#;
        assert!(super::refresh_kiro_request_identity(ambiguous).is_none());

        // conversationId 是空字符串时同样可以定位（形如 `"conversationId":""`）。
        let empty = r#"{"conversationState":{"conversationId":""}}"#;
        let refreshed = super::refresh_kiro_request_identity(empty).expect("empty id located");
        assert!(!refreshed.contains(r#""conversationId":"""#));

        // 非字符串类型不换身份，交给上游裁决，和 `Value::as_str` 的语义一致。
        assert!(
            super::refresh_kiro_request_identity(r#"{"conversationState":{"conversationId":7}}"#)
                .is_none()
        );
    }

    #[test]
    fn refresh_kiro_request_identity_keeps_value_semantics_for_five_rounds() {
        for round in 0..5 {
            // 只有 conversationId 时只换它。
            let body = r#"{"conversationState":{"conversationId":"conv-1","history":[]}}"#;
            let refreshed = super::refresh_kiro_request_identity(body).expect("located");
            let value: serde_json::Value = serde_json::from_str(&refreshed).unwrap();
            let conversation = value["conversationState"]["conversationId"]
                .as_str()
                .unwrap();
            assert!(uuid::Uuid::parse_str(conversation).is_ok(), "round {round}");
            assert_eq!(refreshed.replace(conversation, "conv-1"), body);

            // 带转义的旧值也能定位。
            let body = r#"{"conversationState":{"agentContinuationId":"c\"1","conversationId":"a/b\u00e9"}}"#;
            let refreshed = super::refresh_kiro_request_identity(body);
            // serde_json 重新编码时 `\u00e9` 写成 é，和原文不一致，定位失败就按原样重发。
            assert!(refreshed.is_none(), "round {round}");
            let body =
                r#"{"conversationState":{"agentContinuationId":"c\"1","conversationId":"conv"}}"#;
            let refreshed = super::refresh_kiro_request_identity(body).expect("escaped located");
            assert!(!refreshed.contains(r#""c\"1""#), "round {round}");
            assert!(!refreshed.contains(r#""conv""#), "round {round}");

            // conversationId 不是字符串、或者出现不止一次（无法确定改哪个）时不改。
            for body in [
                r#"{"conversationState":{"conversationId":7}}"#,
                r#"{"conversationState":{"conversationId":"x"},"history":[{"conversationId":"x"}]}"#,
                r#"{"conversationState":"x"}"#,
                r#"[]"#,
            ] {
                assert!(
                    super::refresh_kiro_request_identity(body).is_none(),
                    "round {round}: {body}"
                );
            }
        }
    }

    /// S7 补充：500 与 429 混合时都能切换账号；普通 500 不证明 Region 故障。
    #[tokio::test]
    async fn s7_mixed_429_500_fail_over_accounts_without_region_rotation() {
        let pool_size = 4usize;
        // 账号级 429/500 都先换账号；普通 500 不应单独推进 Region。
        let primary = KIRO_ROTATION_REGIONS[0];
        let lucky = pool_size as u64;
        let rule: RotationRule = Arc::new(move |attempt: &RotationAttempt| {
            if attempt.account == lucky {
                RotationReply::Success
            } else if attempt.account.is_multiple_of(2) {
                RotationReply::ServerError
            } else {
                RotationReply::TooManyRequests
            }
        });
        let server = RotationServer::start(rule).await;
        let settings = RotationConfig::new(pool_size)
            .berserk(2)
            .with_region_rotation();
        let result = call_rotation_provider(&server, settings, "s7-mixed").await;

        assert!(result.is_ok(), "混合 429/500 时仍应轮换到可用组合并成功");
        let attempts = server.state.attempts();
        let last = attempts.last().expect("至少一次尝试");
        assert_eq!(last.account, lucky);
        assert_eq!(last.region, primary);
        // 500 的账号同样应被轮换覆盖，而不是卡在某一个账号上反复重试。
        let touched: HashSet<u64> = attempts.iter().map(|attempt| attempt.account).collect();
        assert_eq!(
            touched.len(),
            pool_size,
            "429 与 500 的账号都应被轮换到，实际只碰到 {touched:?}"
        );
        assert!(
            attempts.iter().all(|attempt| attempt.region == primary),
            "普通 500 不应被推断为 Region/host 故障"
        );
    }

    /// S12：高并发下轮换互不串扰 —— 每个请求的排除集与游标必须各自独立。
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn s12_concurrent_requests_do_not_share_rotation_state() {
        const CONCURRENCY: usize = 64;
        let pool_size = 4usize;

        // 每个账号都只在第二个端点上成功：并发请求若互相污染排除集或游标，
        // 就会出现「某个请求没轮到第二个端点就失败」。
        let secondary = KIRO_ROTATION_REGIONS[1];
        let rule: RotationRule = Arc::new(move |attempt: &RotationAttempt| {
            if attempt.region == secondary {
                RotationReply::Success
            } else {
                RotationReply::GatewayError
            }
        });
        let server = Arc::new(RotationServer::start(rule).await);
        let settings = RotationConfig::new(pool_size).with_region_rotation();

        let mut handles = Vec::with_capacity(CONCURRENCY);
        for index in 0..CONCURRENCY {
            let server = Arc::clone(&server);
            handles.push(tokio::spawn(async move {
                call_rotation_provider(&server, settings, &format!("s12-{index}")).await
            }));
        }

        let mut succeeded = 0usize;
        for handle in handles {
            if handle.await.expect("并发任务不应 panic").is_ok() {
                succeeded += 1;
            }
        }
        assert_eq!(
            succeeded, CONCURRENCY,
            "第二个端点始终可用时，{CONCURRENCY} 个并发请求都应当成功"
        );

        // 所有请求最终都应落到可用端点上，且没有任何请求被卡死或漏掉。
        let attempts = server.state.attempts();
        assert_eq!(
            attempts
                .iter()
                .filter(|attempt| attempt.region == secondary)
                .count(),
            CONCURRENCY,
            "每个请求都应当恰好在可用端点上成功一次"
        );
    }

    /// S11：下游已提交后必须立刻停止重试 —— 狂暴模式抬高预算上限不得削弱这道保护，
    /// 否则会对同一个下游连接重复吐字节。
    #[test]
    fn s11_raising_the_berserk_budget_still_stops_once_downstream_is_committed() {
        let budget = InferenceAttemptBudget::new(4);
        budget.raise_max_attempts_for_berserk(120);
        assert_eq!(budget.max_attempts(), 120, "狂暴模式应当抬高上限");

        // 抬高之后仍能正常预留。
        budget
            .reserve(InferenceAttemptKind::LocalCredential, 0)
            .expect("抬高上限后应可继续预留");

        budget.mark_downstream_committed();
        assert!(
            matches!(
                budget.reserve(InferenceAttemptKind::LocalCredential, 0),
                Err(InferenceAttemptRejection::DownstreamCommitted)
            ),
            "下游已提交后，无论预算多大都必须停止重试"
        );
        assert_eq!(budget.available_attempts(0), 0);
    }

    #[test]
    fn berserk_budget_raise_is_monotonic_and_cannot_touch_the_committed_flag() {
        let budget = InferenceAttemptBudget::new(4);
        budget.raise_max_attempts_for_berserk(50);
        // 只升不降：并发 fallback 路径不应因为一次较小的抬高而丢失额度。
        budget.raise_max_attempts_for_berserk(10);
        assert_eq!(budget.max_attempts(), 50);

        // 消耗计数只占低 31 位，上限不得溢出踩到「下游已提交」标志位。
        budget.raise_max_attempts_for_berserk(u32::MAX);
        assert!(budget.max_attempts() < 1 << 31);
        budget
            .reserve(InferenceAttemptKind::LocalCredential, 0)
            .expect("上限被夹取后仍应可用");
        assert!(!budget.snapshot().downstream_committed);
    }

    /// S10：狂暴模式与外部池共存 —— 狂暴只作用于本地账号，外部池的预留语义不变。
    #[test]
    fn s10_berserk_does_not_consume_the_external_pool_reservation() {
        let budget = InferenceAttemptBudget::new(4);
        // preserve_attempts=1 表示给外部池 fallback 留一次机会。
        budget.raise_max_attempts_for_berserk(60);

        // 本地狂暴把放大后的额度几乎耗尽……
        for _ in 0..59 {
            budget
                .reserve(InferenceAttemptKind::LocalCredential, 1)
                .expect("本地狂暴应可持续预留");
        }
        // ……第 60 次本地预留被「为 fallback 预留」挡下，而不是直接耗尽。
        assert!(
            matches!(
                budget.reserve(InferenceAttemptKind::LocalCredential, 1),
                Err(InferenceAttemptRejection::ReservedForFallback)
            ),
            "狂暴模式不得吃掉留给外部池的那一次尝试"
        );
        // 外部池仍然拿得到它被预留的那次机会。
        budget
            .reserve(InferenceAttemptKind::ExternalPool, 0)
            .expect("外部池的预留额度必须仍然可用");

        let snapshot = budget.snapshot();
        assert_eq!(snapshot.external_attempts, 1);
        assert_eq!(snapshot.local_attempts, 59);
    }

    #[test]
    fn berserk_switches_do_not_change_the_retry_attempt_budget() {
        // 狂暴模式的放大发生在轮换游标上，不该偷偷改写 max_retry_attempts，
        // 否则「关闭时零影响」的保证就无从谈起。
        let baseline = KiroProvider::test_max_retry_attempts(25, &Config::default());

        let mut config = Config::default();
        config.kiro_upstream_region_rotation_enabled = true;
        assert_eq!(KiroProvider::test_max_retry_attempts(25, &config), baseline);

        config.local_berserk_mode_enabled = true;
        config.local_berserk_max_rounds = 10;
        config.local_berserk_round_delay_ms = 8_000;
        assert_eq!(KiroProvider::test_max_retry_attempts(25, &config), baseline);
    }

    #[test]
    fn retry_backoff_doubles_from_200ms_and_caps_at_two_seconds() {
        assert_eq!(KiroProvider::test_retry_backoff_ms(0), 200);
        assert_eq!(KiroProvider::test_retry_backoff_ms(1), 400);
        assert_eq!(KiroProvider::test_retry_backoff_ms(2), 800);
        assert_eq!(KiroProvider::test_retry_backoff_ms(3), 1_600);
        // 第 4 次起触顶，之后恒为 2s —— 包括远超 `attempt.min(6)` 夹取点的取值，
        // 确认不会因 2^n 溢出而回绕成一个很小的退避。
        for attempt in [4usize, 5, 6, 7, 64, usize::MAX] {
            assert_eq!(
                KiroProvider::test_retry_backoff_ms(attempt),
                2_000,
                "attempt={attempt} 应封顶在 2s"
            );
        }
    }

    #[test]
    fn retry_backoff_is_monotonic_until_the_cap() {
        let mut previous = 0;
        for attempt in 0..8 {
            let current = KiroProvider::test_retry_backoff_ms(attempt);
            assert!(
                current >= previous,
                "退避曲线必须单调不降：attempt={attempt} {current} < {previous}"
            );
            previous = current;
        }
    }

    #[test]
    fn retry_jitter_stays_within_a_quarter_of_the_backoff() {
        for attempt in 0..8 {
            let backoff = KiroProvider::test_retry_backoff_ms(attempt);
            let ceiling = KiroProvider::test_retry_jitter_ceiling_ms(backoff);
            assert_eq!(ceiling, (backoff / 4).max(1));
            // 抖动只能往上加 25%，总时长因此严格落在 [backoff, backoff * 1.25]。
            assert!(backoff + ceiling <= backoff + backoff / 4 + 1);
        }

        // 退避极小时抖动不能塌成 0..=0 的空区间。
        assert_eq!(KiroProvider::test_retry_jitter_ceiling_ms(0), 1);
        assert_eq!(KiroProvider::test_retry_jitter_ceiling_ms(3), 1);
    }

    #[test]
    fn http_status_classification_separates_retryable_from_terminal_failures() {
        use super::ApiUpstreamFailureKind;
        use reqwest::StatusCode;

        // 参与重试/轮换的瞬态类：429 / 408 / 5xx。
        assert_eq!(
            KiroProvider::test_classify_http_status_failure(StatusCode::TOO_MANY_REQUESTS),
            ApiUpstreamFailureKind::RateLimit
        );
        assert_eq!(
            KiroProvider::test_classify_http_status_failure(StatusCode::REQUEST_TIMEOUT),
            ApiUpstreamFailureKind::Timeout
        );
        for status in [
            StatusCode::INTERNAL_SERVER_ERROR,
            StatusCode::BAD_GATEWAY,
            StatusCode::SERVICE_UNAVAILABLE,
            StatusCode::GATEWAY_TIMEOUT,
        ] {
            assert_eq!(
                KiroProvider::test_classify_http_status_failure(status),
                ApiUpstreamFailureKind::Server,
                "{status} 应归类为可重试的服务端错误"
            );
        }

        // 终止类：不得进入狂暴轮换，否则会把必然失败的请求放大 N×M×R 倍。
        assert_eq!(
            KiroProvider::test_classify_http_status_failure(StatusCode::BAD_REQUEST),
            ApiUpstreamFailureKind::InvalidRequest
        );
        assert_eq!(
            KiroProvider::test_classify_http_status_failure(StatusCode::PAYMENT_REQUIRED),
            ApiUpstreamFailureKind::Quota
        );
        for status in [StatusCode::UNAUTHORIZED, StatusCode::FORBIDDEN] {
            assert_eq!(
                KiroProvider::test_classify_http_status_failure(status),
                ApiUpstreamFailureKind::Auth,
                "{status} 应归类为鉴权失败"
            );
        }
        // 其余 4xx 一律按无效请求处理，不参与轮换。
        assert_eq!(
            KiroProvider::test_classify_http_status_failure(StatusCode::NOT_FOUND),
            ApiUpstreamFailureKind::InvalidRequest
        );
        assert_eq!(
            KiroProvider::test_classify_http_status_failure(StatusCode::PAYLOAD_TOO_LARGE),
            ApiUpstreamFailureKind::InvalidRequest
        );
    }

    #[test]
    fn raw_upstream_error_is_attached_to_the_latest_attempt() {
        use crate::kiro::call_trace::KiroCredentialAttempt;
        use reqwest::StatusCode;

        let mut attempts = vec![KiroCredentialAttempt::new(
            0,
            42,
            Some("diagnostic@example.com".to_string()),
            Some(StatusCode::TOO_MANY_REQUESTS),
            "transient_retry",
            Some("rate_limit"),
            Some("upstream_failure reason=api_rate_limit".to_string()),
            1,
        )];
        KiroProvider::attach_raw_upstream_error(
            &mut attempts,
            StatusCode::TOO_MANY_REQUESTS,
            super::UpstreamContentKind::Json,
            r#"{"__type":"ThrottlingException","message":"too many requests"}"#,
        );

        let raw = attempts[0].raw_upstream_error.as_ref().expect("raw error");
        assert_eq!(raw.status_code, Some(429));
        assert!(raw.body.contains("ThrottlingException"));
        assert!(raw.body.contains("too many requests"));
    }

    #[test]
    fn ordinary_error_attempts_redact_raw_upstream_body_but_diagnostics_keep_it() {
        use crate::kiro::call_trace::KiroCredentialAttempt;
        use reqwest::StatusCode;

        let mut attempts = vec![KiroCredentialAttempt::new(
            0,
            42,
            Some("diagnostic@example.com".to_string()),
            Some(StatusCode::TOO_MANY_REQUESTS),
            "fail",
            Some("rate_limit"),
            Some("upstream_failure reason=api_rate_limit"),
            1,
        )];
        KiroProvider::attach_raw_upstream_error(
            &mut attempts,
            StatusCode::TOO_MANY_REQUESTS,
            super::UpstreamContentKind::Json,
            r#"{"__type":"PRIVATE_PROVIDER_MARKER"}"#,
        );
        let error = KiroProvider::traced_error("upstream failed", &attempts);

        assert!(
            KiroProvider::attempts_from_error(&error)[0]
                .raw_upstream_error
                .is_none()
        );
        assert!(
            KiroProvider::diagnostic_attempts_from_error(&error)[0]
                .raw_upstream_error
                .is_some()
        );
    }

    #[tokio::test]
    async fn mcp_local_acquire_failure_stops_retry_loop() {
        let mut config = Config::default();
        config.credential_retry_max_attempts = 100_000;

        let mut disabled = KiroCredentials::default();
        disabled.disabled = true;
        let manager =
            Arc::new(MultiTokenManager::new(config, vec![disabled], None, None, false).unwrap());
        let mut endpoints: HashMap<String, Arc<dyn KiroEndpoint>> = HashMap::new();
        endpoints.insert("ide".to_string(), Arc::new(IdeEndpoint));
        let provider =
            KiroProvider::with_proxy(manager, direct_proxy(), endpoints, "ide".to_string());

        let err = tokio::time::timeout(
            std::time::Duration::from_millis(200),
            provider.call_mcp("{}", Arc::new(InferenceAttemptBudget::new(4))),
        )
        .await
        .expect("本地无可用凭据时 MCP 不应跑满 retry 上限")
        .err()
        .unwrap();

        assert!(
            err.to_string().contains("所有账号均已禁用"),
            "错误应直接来自本地调度失败，实际: {}",
            err
        );
        assert_eq!(
            KiroProvider::mcp_failure_kind_from_error(&err),
            Some(McpCallFailureKind::Scheduler)
        );
        let attribution = KiroProvider::mcp_attribution_from_error(&err);
        let selection_failure = attribution
            .selection_failure
            .expect("MCP acquire failure must carry selectionFailure");
        assert_eq!(selection_failure.request_id, "mcp");
        assert_eq!(
            selection_failure.stage,
            crate::kiro::call_trace::SelectionFailureStage::AccountEligibility
        );
        assert_eq!(
            selection_failure.primary_reason,
            crate::kiro::call_trace::AccountRejectReason::Disabled
        );
    }

    #[tokio::test]
    async fn cooldown_v6_mcp_first_dispatch_uses_remaining_request_budget() {
        let server = FakeBadRequestServer::start().await;
        let mut config = Config::default();
        config.kiro_upstream_base_url = Some(server.base_url.clone());
        config.credential_dispatch_max_wait_secs = 3;
        config.credential_retry_max_attempts = 1;
        let manager = Arc::new(
            MultiTokenManager::new(config, fake_bad_request_credentials(1), None, None, false)
                .unwrap(),
        );
        manager
            .report_transient_failure_kind(
                1,
                None,
                crate::kiro::token_manager::TransientFailureKind::RateLimit,
                Some(std::time::Duration::from_millis(350)),
                "isolated_mcp_cooldown_budget",
            )
            .unwrap();
        let mut endpoints: HashMap<String, Arc<dyn KiroEndpoint>> = HashMap::new();
        endpoints.insert("ide".to_string(), Arc::new(IdeEndpoint));
        let provider = KiroProvider::with_proxy(
            manager.clone(),
            direct_proxy(),
            endpoints,
            "ide".to_string(),
        );
        let budget = Arc::new(InferenceAttemptBudget::new(4));
        budget.set_dispatch_deadline_after(std::time::Duration::from_millis(80));
        let error = tokio::time::timeout(
            std::time::Duration::from_millis(250),
            provider.call_mcp(
                r#"{"testScenario":"mcp_success_header","jsonrpc":"2.0","id":"budget"}"#,
                budget.clone(),
            ),
        )
        .await
        .expect("MCP cooldown must not outlive the original remaining dispatch budget")
        .expect_err("cooldown exceeds remaining request budget");
        assert_eq!(
            KiroProvider::mcp_failure_kind_from_error(&error),
            Some(McpCallFailureKind::Scheduler)
        );
        assert_eq!(budget.snapshot().consumed, 0);
        assert_eq!(budget.auxiliary_snapshot().consumed, 0);
        assert_eq!(server.state.mcp_hits.load(Ordering::Relaxed), 0);
        assert_eq!(manager.snapshot().global_in_flight_requests, 0);
        assert_eq!(manager.snapshot().queued_requests, 0);
    }

    #[tokio::test]
    async fn mcp_success_header_keeps_real_lease_until_body_validation_for_five_rounds() {
        let server = FakeBadRequestServer::start().await;
        let mut config = Config::default();
        config.kiro_upstream_base_url = Some(server.base_url.clone());
        config.kiro_upstream_response_timeout_secs = 2;
        config.credential_retry_max_attempts = 1;
        let manager = Arc::new(
            MultiTokenManager::new(config, fake_bad_request_credentials(1), None, None, false)
                .expect("MCP completion token manager"),
        );
        let mut endpoints: HashMap<String, Arc<dyn KiroEndpoint>> = HashMap::new();
        endpoints.insert("ide".to_string(), Arc::new(IdeEndpoint));
        let provider = KiroProvider::with_proxy(
            manager.clone(),
            direct_proxy(),
            endpoints,
            "ide".to_string(),
        );

        for round in 1..=5 {
            let response = provider
                .call_mcp(
                    &serde_json::json!({
                        "testScenario": "mcp_success_header",
                        "jsonrpc": "2.0",
                        "id": "x"
                    })
                    .to_string(),
                    Arc::new(InferenceAttemptBudget::new(4)),
                )
                .await
                .unwrap_or_else(|error| panic!("round {round}: {error}"));
            let pending = manager.snapshot();
            assert_eq!(pending.entries[0].in_flight_requests, 1, "round {round}");
            assert_eq!(
                pending.entries[0].success_count,
                (round - 1) as u64,
                "round {round}: response headers alone must not count success"
            );

            let (response, completion) = response.into_parts();
            let body = crate::http_client::response_bytes_with_limit_and_body_timeout(
                response,
                2,
                64 * 1024,
            )
            .await
            .unwrap_or_else(|error| panic!("round {round}: {error}"));
            let envelope: serde_json::Value = serde_json::from_slice(&body)
                .unwrap_or_else(|error| panic!("round {round}: {error}"));
            assert_eq!(envelope["jsonrpc"], "2.0");
            assert_eq!(envelope["id"], "x");
            completion.report_success();

            let completed = manager.snapshot();
            assert_eq!(completed.entries[0].in_flight_requests, 0, "round {round}");
            assert_eq!(completed.entries[0].success_count, round as u64);
            let attribution = completion.attribution();
            assert_eq!(attribution.credential_id, Some(1));
            assert_eq!(attribution.attempts.len(), 1);
            assert_eq!(attribution.attempts[0].action, "success");
        }
    }

    #[tokio::test]
    async fn mcp_real_sends_share_request_budget_for_1_20_60_accounts_over_five_rounds() {
        let server = FakeBadRequestServer::start().await;
        for pool_size in [1, 20, 60] {
            for round in 1..=5 {
                let mut config = Config::default();
                config.kiro_upstream_base_url = Some(server.base_url.clone());
                config.kiro_upstream_response_timeout_secs = 2;
                config.credential_retry_max_attempts = 100;
                let manager = Arc::new(
                    MultiTokenManager::new(
                        config,
                        fake_bad_request_credentials(pool_size),
                        None,
                        None,
                        false,
                    )
                    .expect("fake MCP token manager"),
                );
                let mut endpoints: HashMap<String, Arc<dyn KiroEndpoint>> = HashMap::new();
                endpoints.insert("ide".to_string(), Arc::new(IdeEndpoint));
                let provider = KiroProvider::with_proxy(
                    manager.clone(),
                    direct_proxy(),
                    endpoints,
                    "ide".to_string(),
                );
                let budget = Arc::new(InferenceAttemptBudget::new(4));
                let hits_before = server.state.mcp_hits.load(Ordering::Relaxed);

                let error = provider
                    .call_mcp(r#"{"jsonrpc":"2.0","id":"x"}"#, budget.clone())
                    .await
                    .expect_err("controlled MCP upstream always fails");

                let expected_sends = pool_size.min(4);
                assert_eq!(
                    server.state.mcp_hits.load(Ordering::Relaxed) - hits_before,
                    expected_sends,
                    "pool {pool_size} round {round}: sends stay bounded by request budget"
                );
                let snapshot = budget.snapshot();
                assert_eq!(snapshot.consumed, expected_sends as u32);
                assert_eq!(snapshot.local_attempts, 0);
                assert_eq!(snapshot.external_attempts, 0);
                assert_eq!(snapshot.mcp_attempts, expected_sends as u32);
                assert_eq!(
                    snapshot.local_attempts + snapshot.external_attempts + snapshot.mcp_attempts,
                    snapshot.consumed
                );
                let attribution = KiroProvider::mcp_attribution_from_error(&error);
                assert_eq!(
                    attribution.attempts.len(),
                    expected_sends,
                    "pool {pool_size} round {round}: every real send is attributed"
                );
                assert!(attribution.credential_id.is_some());
                assert!(attribution.attempts.iter().all(|attempt| {
                    attempt.attempt <= 4
                        && attempt.error_message.as_deref() == Some("upstream_error")
                }));
                let scheduler_snapshot = manager.snapshot();
                assert!(
                    scheduler_snapshot
                        .entries
                        .iter()
                        .all(|entry| !entry.cooled_down),
                    "pool {pool_size} round {round}: MCP auxiliary failures must not globally cool model credentials"
                );
                assert!(
                    scheduler_snapshot
                        .entries
                        .iter()
                        .all(|entry| entry.last_error_kind.is_none()),
                    "pool {pool_size} round {round}: MCP auxiliary failures must not write model scheduler errors"
                );
            }
        }
    }

    #[tokio::test]
    async fn mcp_error_response_body_is_bounded_while_reading_for_five_rounds() {
        let server = FakeBadRequestServer::start().await;
        for (scenario, expected_kind) in [
            (
                "mcp_error_content_length_over_limit",
                McpCallFailureKind::ResponseTooLarge,
            ),
            (
                "mcp_error_chunked_over_limit",
                McpCallFailureKind::ResponseTooLarge,
            ),
            ("mcp_misleading_500", McpCallFailureKind::Upstream),
        ] {
            for round in 1..=5 {
                let mut config = Config::default();
                config.kiro_upstream_base_url = Some(server.base_url.clone());
                config.kiro_upstream_response_timeout_secs = 2;
                config.credential_retry_max_attempts = 1;
                let manager = Arc::new(
                    MultiTokenManager::new(
                        config,
                        fake_bad_request_credentials(1),
                        None,
                        None,
                        false,
                    )
                    .expect("bounded MCP error token manager"),
                );
                let mut endpoints: HashMap<String, Arc<dyn KiroEndpoint>> = HashMap::new();
                endpoints.insert("ide".to_string(), Arc::new(IdeEndpoint));
                let provider = KiroProvider::with_proxy(
                    manager.clone(),
                    direct_proxy(),
                    endpoints,
                    "ide".to_string(),
                );
                let budget = Arc::new(InferenceAttemptBudget::new(4));
                let started = Instant::now();
                let error = provider
                    .call_mcp(
                        &serde_json::json!({"testScenario": scenario}).to_string(),
                        budget.clone(),
                    )
                    .await
                    .expect_err("controlled MCP error response");

                assert!(
                    started.elapsed() < std::time::Duration::from_secs(1),
                    "{scenario} round {round}: bounded read must not wait for pending EOF"
                );
                assert_eq!(
                    KiroProvider::mcp_failure_kind_from_error(&error),
                    Some(expected_kind),
                    "{scenario} round {round}: body text cannot spoof status classification: {error:?}"
                );
                assert_eq!(budget.snapshot().consumed, 1);
                assert!(error.to_string().len() < 1024);
                assert!(!error.to_string().contains("misleading private body"));
                let attribution = KiroProvider::mcp_attribution_from_error(&error);
                assert_eq!(attribution.credential_id, Some(1));
                assert_eq!(attribution.attempts.len(), 1);
                assert_eq!(attribution.attempts[0].credential_id, 1);
                assert_eq!(attribution.attempts[0].status, Some(500));
                assert_eq!(
                    attribution.attempts[0].error_type.as_deref(),
                    Some(expected_kind.as_error_type())
                );
                assert!(!format!("{:?}", attribution).contains("misleading private body"));
                let snapshot = manager.snapshot();
                assert!(
                    snapshot.entries.iter().all(|entry| !entry.cooled_down),
                    "{scenario} round {round}: MCP error body handling must not cool model credentials"
                );
                assert!(
                    snapshot
                        .entries
                        .iter()
                        .all(|entry| entry.last_error_kind.is_none()),
                    "{scenario} round {round}: MCP error body handling must not write model scheduler errors"
                );
            }
        }
    }

    #[tokio::test]
    async fn mcp_invalid_request_is_not_retried_or_exposed_in_usage_attribution() {
        let server = FakeBadRequestServer::start().await;
        let mut config = Config::default();
        config.kiro_upstream_base_url = Some(server.base_url.clone());
        config.kiro_upstream_response_timeout_secs = 2;
        config.credential_retry_max_attempts = 4;
        config.kiro_endpoint_fallback_enabled = true;
        config.kiro_endpoint_fallback_order = vec!["runtime".to_string()];
        config.kiro_upstream_region_rotation_enabled = true;
        config.kiro_region_profile_arn_mismatch_allowed = true;
        let manager = Arc::new(
            MultiTokenManager::new(config, fake_bad_request_credentials(2), None, None, false)
                .expect("MCP invalid request token manager"),
        );
        let mut endpoints: HashMap<String, Arc<dyn KiroEndpoint>> = HashMap::new();
        endpoints.insert("ide".to_string(), Arc::new(IdeEndpoint));
        endpoints.insert(
            "runtime".to_string(),
            Arc::new(crate::kiro::endpoint::RuntimeEndpoint::new()),
        );
        let provider =
            KiroProvider::with_proxy(manager, direct_proxy(), endpoints, "ide".to_string());
        let budget = Arc::new(InferenceAttemptBudget::new(4));

        let error = provider
            .call_mcp(
                &serde_json::json!({
                    "id": "web_search_tooluse_invalid_request_fixture",
                    "jsonrpc": "2.0",
                    "method": "tools/call",
                    "params": {
                        "name": "web_search",
                        "arguments": {"query": "ordinary protocol error"}
                    },
                    "testScenario": "mcp_invalid_request_400"
                })
                .to_string(),
                budget.clone(),
            )
            .await
            .expect_err("MCP 400 is an invalid request");

        assert_eq!(
            KiroProvider::mcp_failure_kind_from_error(&error),
            Some(McpCallFailureKind::InvalidRequest)
        );
        assert_eq!(budget.snapshot().consumed, 1);
        assert_eq!(server.state.mcp_hits.load(Ordering::Relaxed), 1);
        assert!(!error.to_string().contains("query format is rejected"));

        let attempts = KiroProvider::mcp_attribution_from_error(&error).attempts;
        assert_eq!(attempts.len(), 1);
        assert_eq!(attempts[0].action, "fail");
        assert!(attempts[0].raw_upstream_error.is_none());
        assert_eq!(attempts[0].credential_id, 1);
        let requests = server
            .state
            .mcp_requests
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        assert_eq!(
            requests.len(),
            1,
            "400 must not advance endpoint or account"
        );
        assert_eq!(
            requests[0].authorization.as_deref(),
            Some("Bearer fake-token-1")
        );
        assert_eq!(requests[0].body["jsonrpc"], "2.0");
        assert_eq!(requests[0].body["method"], "tools/call");
        assert_eq!(requests[0].body["params"]["name"], "web_search");
        assert_eq!(
            requests[0].body["params"]["arguments"]["query"],
            "ordinary protocol error"
        );
        assert_eq!(server.state.mcp_hits.load(Ordering::Relaxed), 1);
        assert_eq!(budget.snapshot().mcp_attempts, 1);
    }

    #[tokio::test]
    async fn idc_mcp_request_carries_required_builder_profile_header() {
        let server = FakeBadRequestServer::start().await;
        let mut config = Config::default();
        config.kiro_upstream_base_url = Some(server.base_url.clone());
        config.kiro_upstream_response_timeout_secs = 2;
        config.credential_retry_max_attempts = 3;
        let credential = KiroCredentials {
            id: Some(1),
            auth_method: Some("idc".to_string()),
            provider: Some("BuilderId".to_string()),
            access_token: Some("fake-idc-access-token".to_string()),
            refresh_token: Some("fake-idc-refresh-token".to_string()),
            client_id: Some("fake-client-id".to_string()),
            client_secret: Some("fake-client-secret".to_string()),
            expires_at: Some((Utc::now() + Duration::hours(1)).to_rfc3339()),
            ..Default::default()
        };
        let manager = Arc::new(
            MultiTokenManager::new(config, vec![credential], None, None, false)
                .expect("IdC MCP token manager"),
        );
        let mut endpoints: HashMap<String, Arc<dyn KiroEndpoint>> = HashMap::new();
        endpoints.insert("ide".to_string(), Arc::new(IdeEndpoint));
        let provider =
            KiroProvider::with_proxy(manager, direct_proxy(), endpoints, "ide".to_string());
        let budget = Arc::new(InferenceAttemptBudget::new(3));

        let response = provider
            .call_mcp(
                &serde_json::json!({
                    "id": "web_search_tooluse_protocol_fixture",
                    "jsonrpc": "2.0",
                    "method": "tools/call",
                    "params": {
                        "name": "web_search",
                        "arguments": {"query": "builder-profile-required"}
                    }
                })
                .to_string(),
                budget.clone(),
            )
            .await
            .expect("Builder ID MCP request with the required Profile header should succeed");
        response.completion.report_success();

        assert_eq!(budget.snapshot().consumed, 1);
        assert_eq!(server.state.mcp_hits.load(Ordering::Relaxed), 1);
        let requests = server
            .state
            .mcp_requests
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        assert_eq!(requests.len(), 1);
        assert_eq!(
            requests[0].profile_arn.as_deref(),
            Some(crate::kiro::protocol::KIRO_BUILDER_ID_PLACEHOLDER_ARN)
        );
        assert_eq!(
            requests[0].content_type.as_deref(),
            Some("application/json")
        );
        assert_eq!(requests[0].body["jsonrpc"], "2.0");
        assert_eq!(requests[0].body["method"], "tools/call");
        assert_eq!(requests[0].body["params"]["name"], "web_search");
        assert_eq!(
            requests[0].body["params"]["arguments"]["query"],
            "builder-profile-required"
        );
    }

    #[tokio::test]
    async fn mcp_gateway_failure_falls_back_on_the_same_account_with_shared_budget() {
        let server = FakeBadRequestServer::start().await;
        let mut config = Config::default();
        config.kiro_upstream_base_url = Some(server.base_url.clone());
        config.kiro_upstream_response_timeout_secs = 2;
        config.credential_retry_max_attempts = 1;
        config.kiro_endpoint_fallback_enabled = true;
        config.kiro_endpoint_fallback_order = vec!["runtime".to_string()];
        let manager = Arc::new(
            MultiTokenManager::new(config, fake_bad_request_credentials(1), None, None, false)
                .expect("MCP endpoint fallback token manager"),
        );
        let mut endpoints: HashMap<String, Arc<dyn KiroEndpoint>> = HashMap::new();
        endpoints.insert("ide".to_string(), Arc::new(IdeEndpoint));
        endpoints.insert(
            "runtime".to_string(),
            Arc::new(crate::kiro::endpoint::RuntimeEndpoint::new()),
        );
        let provider =
            KiroProvider::with_proxy(manager, direct_proxy(), endpoints, "ide".to_string());
        let budget = Arc::new(InferenceAttemptBudget::new(2));

        let response = provider
            .call_mcp(
                &serde_json::json!({"testScenario": "mcp_endpoint_gateway"}).to_string(),
                budget.clone(),
            )
            .await
            .expect("runtime endpoint should recover MCP gateway failure");

        assert_eq!(response.completion.credential_id, 1);
        response.completion.report_success();
        assert_eq!(budget.snapshot().consumed, 2);
        assert_eq!(budget.snapshot().mcp_attempts, 2);
        assert_eq!(server.state.mcp_hits.load(Ordering::Relaxed), 2);
        let attempts = response.completion.attempts.lock().clone();
        assert_eq!(attempts.len(), 2);
        assert_eq!(attempts[0].credential_id, 1);
        assert_eq!(attempts[0].status, Some(502));
        assert_eq!(
            attempts[0].error_type.as_deref(),
            Some("mcp_endpoint_gateway_failure")
        );
        assert_eq!(attempts[1].credential_id, 1);
        assert_eq!(attempts[1].status, Some(200));
        assert_eq!(attempts[1].action, "success");
    }

    #[tokio::test]
    async fn mcp_region_fallback_is_bounded_and_respects_profile_region() {
        let server = FakeBadRequestServer::start().await;
        let mut config = Config::default();
        config.kiro_upstream_base_url = Some(server.base_url.clone());
        config.kiro_upstream_response_timeout_secs = 2;
        config.credential_retry_max_attempts = 1;
        config.kiro_upstream_region_rotation_enabled = true;
        config.kiro_region_profile_arn_mismatch_allowed = true;
        config.kiro_endpoint_fallback_enabled = false;
        let manager = Arc::new(
            MultiTokenManager::new(
                config.clone(),
                fake_bad_request_credentials(1),
                None,
                None,
                false,
            )
            .expect("MCP Region fallback token manager"),
        );
        let mut endpoints: HashMap<String, Arc<dyn KiroEndpoint>> = HashMap::new();
        endpoints.insert("ide".to_string(), Arc::new(IdeEndpoint));
        let provider =
            KiroProvider::with_proxy(manager, direct_proxy(), endpoints, "ide".to_string());
        let budget = Arc::new(InferenceAttemptBudget::new(2));

        let response = provider
            .call_mcp(
                &serde_json::json!({"testScenario": "mcp_region_fallback"}).to_string(),
                budget.clone(),
            )
            .await
            .expect("alternate Region should recover an MCP gateway failure");
        response.completion.report_success();
        assert_eq!(budget.snapshot().consumed, 2);
        assert_eq!(server.state.mcp_hits.load(Ordering::Relaxed), 2);

        let mut blocked_config = config;
        blocked_config.kiro_region_profile_arn_mismatch_allowed = false;
        blocked_config.kiro_endpoint_fallback_enabled = false;
        let blocked_credentials = KiroCredentials {
            profile_arn: Some(
                "arn:aws:codewhisperer:us-east-1:123456789012:profile/MCP".to_string(),
            ),
            ..fake_bad_request_credentials(1).remove(0)
        };
        let manager = Arc::new(
            MultiTokenManager::new(blocked_config, vec![blocked_credentials], None, None, false)
                .expect("MCP Profile Region guard manager"),
        );
        let mut endpoints: HashMap<String, Arc<dyn KiroEndpoint>> = HashMap::new();
        endpoints.insert("ide".to_string(), Arc::new(IdeEndpoint));
        let provider =
            KiroProvider::with_proxy(manager, direct_proxy(), endpoints, "ide".to_string());
        let budget = Arc::new(InferenceAttemptBudget::new(2));
        let error = provider
            .call_mcp(
                &serde_json::json!({"testScenario": "mcp_region_fallback"}).to_string(),
                budget.clone(),
            )
            .await
            .expect_err("Profile ARN must block a cross-Region retry by default");
        assert_eq!(
            KiroProvider::mcp_failure_kind_from_error(&error),
            Some(McpCallFailureKind::Upstream)
        );
        assert_eq!(budget.snapshot().consumed, 1);
    }

    #[tokio::test]
    async fn local_rescue_is_one_real_send_and_zero_when_shared_budget_is_empty_for_five_rounds() {
        const SCENARIO: &str = "rescue_server_error";
        let server = FakeBadRequestServer::start().await;
        let mut config = Config::default();
        config.kiro_upstream_base_url = Some(server.base_url.clone());
        config.kiro_upstream_response_timeout_secs = 2;
        config.credential_retry_max_attempts = 100;
        let manager = Arc::new(
            MultiTokenManager::new(config, fake_bad_request_credentials(20), None, None, false)
                .expect("fake rescue token manager"),
        );
        let mut endpoints: HashMap<String, Arc<dyn KiroEndpoint>> = HashMap::new();
        endpoints.insert("ide".to_string(), Arc::new(IdeEndpoint));
        let provider =
            KiroProvider::with_proxy(manager, direct_proxy(), endpoints, "ide".to_string());

        for round in 1..=5 {
            let request_body = serde_json::json!({
                "testScenario": SCENARIO,
                "conversationState": {
                    "conversationId": format!("rescue-budget-{round}"),
                    "currentMessage": {
                        "userInputMessage": {
                            "content": "test",
                            "modelId": "claude-sonnet-4"
                        }
                    }
                }
            })
            .to_string();

            let remaining = Arc::new(InferenceAttemptBudget::new(4));
            remaining
                .reserve(InferenceAttemptKind::LocalCredential, 0)
                .unwrap();
            remaining
                .reserve(InferenceAttemptKind::ExternalPool, 0)
                .unwrap();
            let hits_before = server.state.scenario_hits(SCENARIO);
            provider
                .call_api_with_context_with_request_id_and_attempt_budget_max_sends(
                    &request_body,
                    Some("req-rescue-one-send"),
                    AcquireMode::WaitForCapacity,
                    1,
                    Some("claude-sonnet-4"),
                    remaining.clone(),
                    false,
                    Some(1),
                )
                .await
                .err()
                .expect("controlled rescue upstream returns 500");
            assert_eq!(
                server.state.scenario_hits(SCENARIO) - hits_before,
                1,
                "round {round}: local1 + external1 + rescue must send exactly once"
            );
            assert_eq!(remaining.snapshot().consumed, 3, "round {round}");

            let exhausted = Arc::new(InferenceAttemptBudget::new(4));
            for _ in 0..3 {
                exhausted
                    .reserve(InferenceAttemptKind::LocalCredential, 0)
                    .unwrap();
            }
            exhausted
                .reserve(InferenceAttemptKind::ExternalPool, 0)
                .unwrap();
            let hits_before = server.state.scenario_hits(SCENARIO);
            provider
                .call_api_with_context_with_request_id_and_attempt_budget_max_sends(
                    &request_body,
                    Some("req-rescue-no-budget"),
                    AcquireMode::WaitForCapacity,
                    1,
                    Some("claude-sonnet-4"),
                    exhausted.clone(),
                    false,
                    Some(1),
                )
                .await
                .err()
                .expect("exhausted request budget must reject rescue before send");
            assert_eq!(
                server.state.scenario_hits(SCENARIO) - hits_before,
                0,
                "round {round}: local3 + external1 leaves no rescue send"
            );
            assert_eq!(exhausted.snapshot().consumed, 4, "round {round}");
        }
    }

    #[tokio::test]
    async fn api_local_acquire_failure_attaches_selection_summary() {
        let mut config = Config::default();
        config.credential_retry_max_attempts = 100_000;

        let mut disabled = KiroCredentials::default();
        disabled.disabled = true;
        disabled.access_token = Some("secret-token-should-not-leak".to_string());
        let manager =
            Arc::new(MultiTokenManager::new(config, vec![disabled], None, None, false).unwrap());
        let mut endpoints: HashMap<String, Arc<dyn KiroEndpoint>> = HashMap::new();
        endpoints.insert("ide".to_string(), Arc::new(IdeEndpoint));
        let provider =
            KiroProvider::with_proxy(manager, direct_proxy(), endpoints, "ide".to_string());
        let body = r#"{
            "conversationState": {
                "currentMessage": {
                    "userInputMessage": {
                        "modelId": "claude-sonnet-4.5"
                    }
                }
            }
        }"#;

        let err = tokio::time::timeout(
            std::time::Duration::from_millis(200),
            provider.call_api_with_context_with_request_id(body, Some("req-selection-1")),
        )
        .await
        .expect("本地无可用账号时 API 不应跑满 retry 上限")
        .err()
        .unwrap();

        let summary = KiroProvider::selection_failure_from_error(&err)
            .expect("API 调度失败应携带结构化选择失败摘要");
        assert_eq!(summary.request_id, "req-selection-1");
        assert_eq!(summary.route, "local_account");
        assert_eq!(summary.model, "claude-sonnet-4.5");
        assert_eq!(summary.stage, SelectionFailureStage::AccountEligibility);
        assert_eq!(summary.primary_reason, AccountRejectReason::Disabled);
        assert_eq!(
            summary.reason_counts.get(&AccountRejectReason::Disabled),
            Some(&1)
        );
        assert_eq!(summary.sampled_accounts.len(), 1);

        let serialized = serde_json::to_string(&summary).unwrap();
        assert!(!serialized.contains("secret-token-should-not-leak"));
    }
}

fn model_access_review_error_class(error: &anyhow::Error) -> &'static str {
    if error.downcast_ref::<sqlx::Error>().is_some() {
        "database"
    } else if error.downcast_ref::<reqwest::Error>().is_some() {
        "http"
    } else {
        "other"
    }
}

fn is_claude_model_request(model: Option<&str>) -> bool {
    model
        .map(str::trim)
        .is_some_and(|model| model.to_ascii_lowercase().starts_with("claude-"))
}

fn preserve_explicit_default_claude_model(
    models: &mut Vec<KiroAvailableModel>,
    default_model: Option<KiroAvailableModel>,
) {
    if let Some(default_model) = default_model
        && default_model
            .model_id
            .to_ascii_lowercase()
            .contains("claude")
        && !models
            .iter()
            .any(|model| model.model_id == default_model.model_id)
    {
        // The default model can be listed separately from the selectable
        // catalog. An explicit Claude default is evidence against absence;
        // `auto` by itself is not evidence that Claude remains available.
        models.push(default_model);
    }
}

impl KiroProvider {
    /// 创建带代理配置和端点注册表的 KiroProvider 实例
    ///
    /// # Arguments
    /// * `token_manager` - 多凭据 Token 管理器
    /// * `proxy` - 全局代理配置
    /// * `endpoints` - 端点名 → 实现的注册表（至少包含 `default_endpoint` 对应条目）
    /// * `default_endpoint` - 凭据未显式指定 endpoint 时使用的名称
    pub fn with_proxy(
        token_manager: Arc<MultiTokenManager>,
        proxy: Option<ProxyConfig>,
        endpoints: HashMap<String, Arc<dyn KiroEndpoint>>,
        default_endpoint: String,
    ) -> Self {
        assert!(
            endpoints.contains_key(&default_endpoint),
            "默认端点 {} 未在 endpoints 注册表中",
            default_endpoint
        );
        let tls_backend = token_manager.runtime_config_snapshot().tls_backend;
        // 预热：构建全局代理对应的 Client
        let initial_client =
            build_client(proxy.as_ref(), KIRO_CLIENT_TOTAL_TIMEOUT_SECS, tls_backend)
                .expect("创建 HTTP 客户端失败");
        let initial_cell = Arc::new(OnceCell::new());
        initial_cell
            .set(initial_client)
            .expect("initial Kiro client cache cell must be empty");
        let mut cache = HashMap::new();
        cache.insert(
            proxy.clone(),
            ProviderClientCacheEntry {
                client: initial_cell,
                last_used: 1,
            },
        );

        Self {
            token_manager,
            global_proxy: proxy,
            client_cache: Mutex::new(ProviderClientCache {
                entries: cache,
                clock: 1,
            }),
            client_cache_builds: AtomicU64::new(1),
            tls_backend,
            endpoints,
            default_endpoint,
            model_discovery_in_progress: AtomicBool::new(false),
            model_discovery_round: AtomicU64::new(0),
            profile_arn_discovery_entries: Mutex::new(HashMap::new()),
            profile_arn_discovery_clock: AtomicU64::new(0),
            profile_arn_discovery_policy: ProfileArnDiscoveryPolicy::default(),
            profile_arn_discovery_metrics: ProfileArnDiscoveryMetrics::default(),
            feature_config_entries: Mutex::new(HashMap::new()),
            feature_config_clock: AtomicU64::new(0),
            endpoint_rotation_counters: Mutex::new(HashMap::new()),
            upstream_request_pacer: crate::kiro::pacing::UpstreamRequestPacer::default(),
            self_handle: std::sync::OnceLock::new(),
            tier_list_fetches: Mutex::new(HashMap::new()),
            model_access_reviews: Mutex::new(HashMap::new()),
            model_access_review_slots: Arc::new(tokio::sync::Semaphore::new(2)),
            rejected_reasoning_signatures: Default::default(),
        }
    }

    /// Attaches the provider's own handle; called once at startup after the provider is wrapped
    /// in an `Arc`.
    pub fn attach_runtime(self: &Arc<Self>) {
        let _ = self.self_handle.set(Arc::downgrade(self));
        self.watch_subscription_changes();
        let weak = Arc::downgrade(self);
        self.token_manager
            .set_model_access_observer(Box::new(move |review| {
                if let Some(provider) = weak.upgrade() {
                    provider.spawn_model_access_review(review);
                }
            }));
    }

    fn self_handle(&self) -> Option<Arc<Self>> {
        self.self_handle.get().and_then(std::sync::Weak::upgrade)
    }

    /// 根据凭据的代理配置获取（或创建并缓存）对应的 reqwest::Client
    fn client_for(&self, credentials: &KiroCredentials) -> anyhow::Result<Client> {
        let effective = credentials.effective_proxy(self.global_proxy.as_ref());
        let cell = {
            let mut cache = self.client_cache.lock();
            cache.clock = cache.clock.saturating_add(1);
            let now = cache.clock;
            if let Some(entry) = cache.entries.get_mut(&effective) {
                entry.last_used = now;
                entry.client.clone()
            } else {
                if cache.entries.len() >= KIRO_CLIENT_CACHE_MAX_ENTRIES {
                    let evicted = cache
                        .entries
                        .iter()
                        .filter(|(_, entry)| Arc::strong_count(&entry.client) == 1)
                        .min_by_key(|(_, entry)| entry.last_used)
                        .map(|(key, _)| key.clone())
                        .ok_or_else(|| {
                            anyhow::anyhow!(
                                "Kiro HTTP client cache is temporarily saturated with active lookups"
                            )
                        })?;
                    cache.entries.remove(&evicted);
                }
                let cell = Arc::new(OnceCell::new());
                cache.entries.insert(
                    effective.clone(),
                    ProviderClientCacheEntry {
                        client: cell.clone(),
                        last_used: now,
                    },
                );
                cell
            }
        };

        let built = cell.get_or_try_init(|| {
            self.client_cache_builds.fetch_add(1, Ordering::Relaxed);
            build_client(
                effective.as_ref(),
                KIRO_CLIENT_TOTAL_TIMEOUT_SECS,
                self.tls_backend,
            )
        });
        built.cloned()
    }

    /// 获取凭据的脱敏展示名称，用于请求级 usage 记录。
    pub fn credential_label(&self, id: u64) -> Option<String> {
        self.token_manager.credential_display_label(id)
    }

    pub(crate) fn screening_pool(&self) -> Option<sqlx::PgPool> {
        self.token_manager
            .screening_store()
            .map(|s| s.pool().clone())
    }

    /// 获取当前运行时配置的独立副本。热路径用 [`Self::runtime_config_snapshot`]。
    #[cfg(test)]
    pub fn runtime_config(&self) -> Config {
        self.token_manager.runtime_config()
    }

    /// 当前运行时配置的共享快照，只克隆 `Arc`。
    pub fn runtime_config_snapshot(&self) -> Arc<Config> {
        self.token_manager.runtime_config_snapshot()
    }

    /// 共享快照和它的配置代数；代数在每次换配置时变化。
    pub fn runtime_config_snapshot_with_generation(&self) -> (Arc<Config>, u64) {
        self.token_manager.runtime_config_snapshot_with_generation()
    }

    /// 上游故障是否冷却账号（`credentialUpstreamFailureCooldownEnabled`，默认否）。
    pub fn upstream_failure_cooldown_enabled(&self) -> bool {
        self.token_manager.upstream_failure_cooldown_enabled()
    }

    /// 账号问题（限流、鉴权、额度、风控）照常冷却；上游故障默认不冷却，本请求内的换号由
    /// `excluded_ids` 负责，开关打开时恢复冷却。网络/传输故障出现在走专属代理的账号上时，
    /// 可能是它自己的代理坏了，仍然冷却。
    ///
    /// 同一个账号连续几次上游故障（中间没有成功）时也冷却：问题多半在这个账号上，不冷却的话
    /// 优先级调度会让后面每个请求都先在它身上失败一次。
    fn cools_down_for(
        &self,
        credential_id: u64,
        failure_kind: ApiUpstreamFailureKind,
        credentials: &KiroCredentials,
    ) -> bool {
        if !failure_kind.is_upstream_fault() || self.upstream_failure_cooldown_enabled() {
            return true;
        }
        let repeated = self.token_manager.note_upstream_fault(credential_id);
        // A timeout or read failure on an account with its own proxy may be that proxy failing,
        // so it cools the account at once, unless most active accounts fail the same way right
        // now: then it is the upstream (or a shared proxy), and cooling would empty the pool.
        repeated
            || matches!(
                failure_kind,
                ApiUpstreamFailureKind::Timeout | ApiUpstreamFailureKind::BodyRead
            ) && credentials.uses_dedicated_proxy()
                && self
                    .token_manager
                    .last_upstream_fault_was_concentrated(credential_id)
    }

    fn log_upstream_fault_without_cooldown(
        credential_id: u64,
        credential_label: &str,
        failure_kind: ApiUpstreamFailureKind,
    ) {
        tracing::info!(
            credential_id,
            credential_label = %credential_label,
            failure_class = failure_kind.as_error_type(),
            "上游故障与账号无关，不冷却账号，只在本次请求内换号"
        );
    }

    #[cfg(test)]
    fn profile_arn_discovery_metrics(&self) -> ProfileArnDiscoveryMetricsSnapshot {
        self.profile_arn_discovery_metrics.snapshot()
    }

    /// 获取下游错误响应的 Retry-After 提示。
    ///
    /// 该路径只读本进程内存状态，避免在请求失败热路径触发 Admin 完整快照的
    /// PgSQL/Redis 同步。
    pub fn cooldown_retry_after_hint_secs(&self, fallback_secs: u64) -> u64 {
        self.token_manager
            .cooldown_retry_after_hint_secs(fallback_secs)
    }

    /// See [`MultiTokenManager::usable_explicit_model_catalog`].
    pub fn usable_explicit_model_catalog(&self) -> Option<Vec<String>> {
        self.token_manager.usable_explicit_model_catalog()
    }

    pub(crate) fn forced_target_overrides(&self) -> HashMap<u64, Option<String>> {
        self.token_manager.forced_target_overrides()
    }

    pub(crate) fn select_forced_target(
        &self,
        targets: &HashMap<u64, crate::model::forced_model_mapping::ForcedCredentialTarget>,
        failed_models: &HashSet<String>,
        route: &str,
        session_id: Option<&str>,
        only_dispatchable: bool,
    ) -> Option<(String, HashSet<u64>)> {
        self.token_manager.select_forced_target(
            targets,
            failed_models,
            route,
            session_id,
            only_dispatchable,
        )
    }

    pub fn local_pool_route_state_fresh_for_route(
        &self,
        model: Option<&str>,
        route: Option<&str>,
    ) -> LocalPoolRouteState {
        self.token_manager
            .local_pool_route_state_fresh_for_route(model, route)
    }

    pub(crate) fn local_pool_route_state_for_dispatch(
        &self,
        model: Option<&str>,
        route: &str,
        budget: &InferenceAttemptBudget,
    ) -> LocalPoolRouteState {
        let vm = budget.slot_dispatch.lock().clone();
        let Some(vm) = vm.filter(|vm| Some(vm.model.as_str()) == model) else {
            return self.local_pool_route_state_fresh_for_route(model, Some(route));
        };
        let slots = vm.pool.candidates(vm.session_key.as_deref());
        self.token_manager
            .local_pool_route_state_with_slots(model, Some(route), Some(&slots))
    }

    pub fn dispatch_queue_full_retry_after(&self, model: &str, route: &str) -> Option<u64> {
        self.token_manager
            .dispatch_queue_full_retry_after_for_route(Some(model), Some(route))
    }

    pub fn local_pool_route_state_cached_for_route(
        &self,
        model: Option<&str>,
        route: Option<&str>,
    ) -> LocalPoolRouteState {
        self.token_manager
            .local_pool_route_state_cached_for_route(model, route)
    }

    /// Whether every local credential's route rules reject `route`.
    pub fn route_rejected_by_all_credentials(&self, route: &str) -> bool {
        self.token_manager.route_rejected_by_all_credentials(route)
    }

    /// Initial per-request exclusions: credentials whose route rules reject the request route,
    /// plus credentials that already answered this request with an empty turn.
    fn route_excluded_credential_ids(
        &self,
        inference_attempt_budget: Option<&InferenceAttemptBudget>,
    ) -> HashSet<u64> {
        let Some(budget) = inference_attempt_budget else {
            return HashSet::new();
        };
        let mut excluded = budget.empty_turn_credential_ids();
        if let Some(route) = budget.dispatch_route() {
            excluded.extend(self.token_manager.credential_ids_rejecting_route(route));
        }
        excluded
    }

    fn credential_log_label(&self, id: u64) -> String {
        Self::format_credential_log_label(id, self.credential_label(id))
    }

    fn format_credential_log_label(id: u64, label: Option<String>) -> String {
        let prefix = format!("#{}", id);
        let Some(label) = label
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
        else {
            return prefix;
        };

        if label == prefix || label.starts_with(&format!("{} ", prefix)) {
            label
        } else {
            format!("{} {}", prefix, label)
        }
    }

    #[allow(dead_code)]
    pub fn attempts_from_error(err: &anyhow::Error) -> Vec<KiroCredentialAttempt> {
        Self::attempts_from_error_with_raw(err, false)
    }

    /// Returns attempts with bounded upstream bodies for usage persistence and
    /// the admin diagnostics view. Ordinary error surfaces intentionally use
    /// `attempts_from_error` so provider-private response fields do not escape.
    pub fn diagnostic_attempts_from_error(err: &anyhow::Error) -> Vec<KiroCredentialAttempt> {
        Self::attempts_from_error_with_raw(err, true)
    }

    fn attempts_from_error_with_raw(
        err: &anyhow::Error,
        include_raw_upstream_error: bool,
    ) -> Vec<KiroCredentialAttempt> {
        err.downcast_ref::<KiroCallError>()
            .map(|err| {
                err.attempts()
                    .iter()
                    .cloned()
                    .map(|mut attempt| {
                        if !include_raw_upstream_error {
                            attempt.raw_upstream_error = None;
                        }
                        attempt
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn selection_failure_from_error(err: &anyhow::Error) -> Option<SelectionFailureSummary> {
        err.downcast_ref::<KiroCallError>()
            .and_then(|err| err.selection_failure().cloned())
    }

    pub fn call_failure_kind_from_error(err: &anyhow::Error) -> Option<KiroCallFailureKind> {
        err.downcast_ref::<KiroCallError>()
            .and_then(KiroCallError::failure_kind)
    }

    pub fn error_metadata_from_error(err: &anyhow::Error) -> Option<serde_json::Value> {
        err.downcast_ref::<KiroCallError>()
            .and_then(|err| err.error_metadata().cloned())
    }

    fn auxiliary_call_failure_kind(err: &anyhow::Error) -> Option<KiroCallFailureKind> {
        if err
            .downcast_ref::<AuxiliaryAttemptBudgetExhausted>()
            .is_some()
        {
            Some(KiroCallFailureKind::AuxiliaryAttemptsExhausted)
        } else if err
            .downcast_ref::<AuxiliaryConcurrencySaturated>()
            .is_some()
        {
            Some(KiroCallFailureKind::AuxiliaryConcurrencySaturated)
        } else {
            None
        }
    }

    fn auxiliary_mcp_failure_kind(err: &anyhow::Error) -> Option<McpCallFailureKind> {
        if err
            .downcast_ref::<AuxiliaryAttemptBudgetExhausted>()
            .is_some()
        {
            Some(McpCallFailureKind::AuxiliaryAttemptLimit)
        } else if err
            .downcast_ref::<AuxiliaryConcurrencySaturated>()
            .is_some()
        {
            Some(McpCallFailureKind::AuxiliaryConcurrency)
        } else {
            None
        }
    }

    async fn retry_handoff_error(
        budget: Option<&InferenceAttemptBudget>,
        attempts: &[KiroCredentialAttempt],
    ) -> Option<anyhow::Error> {
        let budget = budget?;
        let threshold = budget.local_retry_handoff_after_failures();
        if threshold == 0
            || !budget.permits_pool(crate::anthropic::pool_screening::PoolSide::External)
            || budget.available_attempts(0) == 0
        {
            return None;
        }
        let failures = attempts
            .iter()
            .rev()
            .take_while(|attempt| {
                matches!(
                    attempt.error_type.as_deref(),
                    Some(
                        "rate_limit"
                            | "server_error"
                            | "upstream_timeout"
                            | "network_error"
                            | "send_error"
                            | "body_read_error"
                            | "protocol_error"
                    )
                )
            })
            .count();
        if failures >= threshold as usize && budget.local_retry_handoff_ready().await {
            Some(Self::traced_error(
                "local transient retry handoff: external capacity ready",
                attempts,
            ))
        } else {
            None
        }
    }

    async fn wait_before_retry(
        attempt: usize,
        budget: Option<&InferenceAttemptBudget>,
        attempts: &[KiroCredentialAttempt],
    ) -> anyhow::Result<()> {
        if let Some(error) = Self::retry_handoff_error(budget, attempts).await {
            return Err(error);
        }
        let delay = Self::retry_delay(attempt);
        let delay = budget
            .and_then(InferenceAttemptBudget::dispatch_remaining)
            .map_or(delay, |remaining| delay.min(remaining));
        sleep(delay).await;
        Ok(())
    }

    fn inference_attempt_rejected_error(
        rejection: InferenceAttemptRejection,
        attempts: &[KiroCredentialAttempt],
    ) -> anyhow::Error {
        let (message, failure_kind) = match rejection {
            InferenceAttemptRejection::PolicyBlocked => (
                "upstream refusal protection stopped further dispatch",
                KiroCallFailureKind::RequestScreeningBlocked,
            ),
            InferenceAttemptRejection::Exhausted => (
                "local inference routing limit reached",
                KiroCallFailureKind::InferenceAttemptsExhausted,
            ),
            InferenceAttemptRejection::ReservedForFallback => (
                "local inference attempt reserved for fallback",
                KiroCallFailureKind::InferenceAttemptReservedForFallback,
            ),
            InferenceAttemptRejection::DownstreamCommitted => (
                "downstream response already committed",
                KiroCallFailureKind::DownstreamCommitted,
            ),
        };
        KiroCallError::new(message, attempts.to_vec())
            .with_failure_kind(failure_kind)
            .into()
    }

    fn traced_error(
        message: impl Into<String>,
        attempts: &[KiroCredentialAttempt],
    ) -> anyhow::Error {
        KiroCallError::new(message, attempts.to_vec()).into()
    }

    fn traced_error_with_metadata(
        message: impl Into<String>,
        attempts: &[KiroCredentialAttempt],
        error_metadata: Option<serde_json::Value>,
    ) -> anyhow::Error {
        KiroCallError::new(message, attempts.to_vec())
            .with_error_metadata(error_metadata)
            .into()
    }

    fn traced_error_with_failure_kind(
        message: impl Into<String>,
        attempts: &[KiroCredentialAttempt],
        failure_kind: KiroCallFailureKind,
    ) -> anyhow::Error {
        KiroCallError::new(message, attempts.to_vec())
            .with_failure_kind(failure_kind)
            .into()
    }

    fn traced_error_with_selection_failure_and_scheduler_kind(
        message: impl Into<String>,
        attempts: &[KiroCredentialAttempt],
        selection_failure: Option<SelectionFailureSummary>,
        failure_kind: Option<KiroCallFailureKind>,
        scheduler_error_kind: Option<LocalSchedulerErrorKind>,
    ) -> anyhow::Error {
        let mut error = KiroCallError::new(message, attempts.to_vec())
            .with_selection_failure(selection_failure);
        if let Some(failure_kind) = failure_kind {
            error = error.with_failure_kind(failure_kind);
        }
        if let Some(kind) = scheduler_error_kind {
            error = error.with_scheduler_error_kind(kind);
        }
        error.into()
    }

    fn upstream_content_kind(response: &reqwest::Response) -> UpstreamContentKind {
        let Some(content_type) = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
        else {
            return UpstreamContentKind::Missing;
        };
        let media_type = content_type
            .split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        if Self::is_event_stream_content_type(&media_type) {
            UpstreamContentKind::EventStream
        } else if media_type == "text/event-stream" {
            UpstreamContentKind::Sse
        } else if media_type == "application/json" || media_type.ends_with("+json") {
            UpstreamContentKind::Json
        } else {
            UpstreamContentKind::Other
        }
    }

    async fn read_upstream_body_strict(
        response: reqwest::Response,
        timeout_secs: u64,
        max_bytes: usize,
    ) -> Result<ApiUpstreamBody, ApiUpstreamBodyReadFailure> {
        let declared_body_bytes = response
            .content_length()
            .map(|bytes| usize::try_from(bytes).unwrap_or(usize::MAX));
        let bytes = response_bytes_with_limit_and_body_timeout(response, timeout_secs, max_bytes)
            .await
            .map_err(|error| {
                let kind = match error {
                    HttpSendError::ResponseHeaderTimeout { .. }
                    | HttpSendError::ResponseBodyTimeout { .. } => ApiUpstreamFailureKind::Timeout,
                    HttpSendError::ResponseBodyTooLarge { .. } => {
                        ApiUpstreamFailureKind::ResponseTooLarge
                    }
                    HttpSendError::Request(error) if error.is_timeout() => {
                        ApiUpstreamFailureKind::Timeout
                    }
                    HttpSendError::Request(_) => ApiUpstreamFailureKind::BodyRead,
                };
                ApiUpstreamBodyReadFailure {
                    kind,
                    body_bytes: declared_body_bytes.or_else(|| {
                        (kind == ApiUpstreamFailureKind::ResponseTooLarge)
                            .then_some(max_bytes.saturating_add(1))
                    }),
                }
            })?;
        let body_bytes = bytes.len();
        let text = std::str::from_utf8(&bytes)
            .map_err(|_| ApiUpstreamBodyReadFailure {
                kind: ApiUpstreamFailureKind::Protocol,
                body_bytes: Some(body_bytes),
            })?
            .to_owned();
        Ok(ApiUpstreamBody {
            text,
            bytes: body_bytes,
        })
    }

    fn api_failure_diagnostic(
        kind: ApiUpstreamFailureKind,
        status: reqwest::StatusCode,
        body_bytes: Option<usize>,
        retry_after: Option<Duration>,
        content_kind: Option<UpstreamContentKind>,
        reason: Option<&'static str>,
    ) -> String {
        let body_bytes = body_bytes
            .map(|bytes| bytes.to_string())
            .unwrap_or_else(|| "unknown".to_string());
        let retry_after_secs = retry_after
            .map(|duration| duration.as_secs().max(1).to_string())
            .unwrap_or_else(|| "unknown".to_string());
        format!(
            "upstream_failure class={} upstream_status={} public_status={} body_bytes={} retry_after_secs={} content_type={} reason={}",
            kind.as_error_type(),
            status.as_u16(),
            kind.effective_public_status(status),
            body_bytes,
            retry_after_secs,
            content_kind
                .map(UpstreamContentKind::as_str)
                .unwrap_or("unknown"),
            reason.unwrap_or(kind.scheduler_reason())
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn log_model_region_diagnostic(
        endpoint: &str,
        reason: &'static str,
        credential_id: u64,
        credential_label: &str,
        model: Option<&str>,
        credentials: &KiroCredentials,
        config: &Config,
        upstream_status: reqwest::StatusCode,
        body_bytes: usize,
        attempt: usize,
        max_retries: usize,
    ) {
        let effective_api_region = credentials.effective_api_region(config);
        let profile_arn_region = credentials
            .profile_arn
            .as_deref()
            .and_then(profile_arn_region);
        let supports_requested_model = model
            .map(|requested| {
                credentials.supports_model_with_tier_lists(
                    &[Some(requested)],
                    &config.subscription_model_lists,
                )
            })
            .unwrap_or(true);
        let subscription_tier = credentials.subscription_tier();
        tracing::warn!(
            credential_id,
            credential_label = %credential_label,
            endpoint,
            model = ?model,
            effective_api_region,
            profile_arn_region = ?profile_arn_region,
            auth_method = ?credentials.auth_method.as_deref(),
            provider = ?credentials.provider.as_deref(),
            supported_model_count = credentials.supported_models.len(),
            supports_requested_model,
            subscription_tier,
            upstream_status = upstream_status.as_u16(),
            body_bytes,
            attempt,
            max_retries,
            reason,
            "Kiro bad request carried routing capability context"
        );
    }

    fn upstream_body_diagnostics_metadata(
        trigger: &'static str,
        content_kind: UpstreamContentKind,
        body: &str,
        body_kind: &'static str,
    ) -> Option<serde_json::Value> {
        let raw = body.as_bytes();
        let digest = hex::encode(Sha256::digest(raw));
        let first_non_whitespace = raw
            .iter()
            .copied()
            .find(|byte| !byte.is_ascii_whitespace())
            .map(|byte| match byte {
                b'{' => "json_object",
                b'[' => "json_array",
                byte if byte.is_ascii() && !byte.is_ascii_control() => "text",
                _ => "binary",
            })
            .unwrap_or("empty");
        let mut json_top_level_keys: Vec<String> = Vec::new();
        let mut code_present = false;
        let mut reason_present = false;
        let mut message_present = false;
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(body) {
            if let Some(object) = value.as_object() {
                json_top_level_keys = object
                    .keys()
                    .take(16)
                    .map(|key| key.chars().take(64).collect::<String>())
                    .collect();
                json_top_level_keys.sort();
            }
            code_present = Self::json_value_has_string_at(
                &value,
                &[
                    "/__type",
                    "/code",
                    "/Code",
                    "/type",
                    "/error/type",
                    "/error/code",
                    "/error/Code",
                ],
            );
            reason_present = Self::json_value_has_string_at(
                &value,
                &["/reason", "/Reason", "/error/reason", "/error/Reason"],
            );
            message_present = Self::json_value_has_string_at(
                &value,
                &[
                    "/message",
                    "/Message",
                    "/error/message",
                    "/error/Message",
                    "/error",
                ],
            );
        }
        Some(serde_json::json!({
            "upstreamBodyDiagnostics": {
                "trigger": trigger,
                "bodyBytes": raw.len(),
                "contentType": content_kind.as_str(),
                "firstNonWhitespace": first_non_whitespace,
                "bodyKind": body_kind,
                "bodyFingerprint": format!("sha256:{}", &digest[..16]),
                "jsonTopLevelKeys": json_top_level_keys,
                "jsonErrorFields": {
                    "codePresent": code_present,
                    "reasonPresent": reason_present,
                    "messagePresent": message_present
                },
                "eventstreamPreludeLike": false,
                "eventstreamDecoded": false
            }
        }))
    }

    fn json_value_has_string_at(value: &serde_json::Value, pointers: &[&str]) -> bool {
        pointers.iter().any(|pointer| {
            value
                .pointer(pointer)
                .and_then(serde_json::Value::as_str)
                .is_some_and(|text| !text.trim().is_empty())
        })
    }

    fn send_failure_kind(error: &HttpSendError) -> ApiUpstreamFailureKind {
        match error {
            HttpSendError::ResponseHeaderTimeout { .. } => ApiUpstreamFailureKind::Timeout,
            HttpSendError::Request(error) if error.is_timeout() => ApiUpstreamFailureKind::Timeout,
            HttpSendError::Request(_)
            | HttpSendError::ResponseBodyTimeout { .. }
            | HttpSendError::ResponseBodyTooLarge { .. } => ApiUpstreamFailureKind::BodyRead,
        }
    }

    fn classify_http_status_failure(status: reqwest::StatusCode) -> ApiUpstreamFailureKind {
        match status.as_u16() {
            400 => ApiUpstreamFailureKind::InvalidRequest,
            401 | 403 => ApiUpstreamFailureKind::Auth,
            402 => ApiUpstreamFailureKind::Quota,
            408 => ApiUpstreamFailureKind::Timeout,
            429 => ApiUpstreamFailureKind::RateLimit,
            _ if status.is_server_error() => ApiUpstreamFailureKind::Server,
            _ if status.is_client_error() => ApiUpstreamFailureKind::InvalidRequest,
            _ => ApiUpstreamFailureKind::Unknown,
        }
    }

    #[cfg(test)]
    fn test_classify_http_status_failure(status: reqwest::StatusCode) -> ApiUpstreamFailureKind {
        Self::classify_http_status_failure(status)
    }

    fn api_transport_failure_diagnostic(kind: ApiUpstreamFailureKind) -> String {
        format!(
            "upstream_failure class={} upstream_status=none public_status=502 body_bytes=0 retry_after_secs=unknown content_type=unknown reason={}",
            kind.as_error_type(),
            kind.scheduler_reason()
        )
    }

    fn risk_control_reason_token(reason: CredentialRiskControlReason) -> &'static str {
        match reason {
            CredentialRiskControlReason::TemporarilySuspended => "temporarily_suspended",
            CredentialRiskControlReason::AccountSuspended => "account_suspended",
            CredentialRiskControlReason::AccountLocked => "account_locked",
            CredentialRiskControlReason::SelectedModelRefusal => "selected_model_refusal",
            CredentialRiskControlReason::ModelAccessRestricted => "model_access_restricted",
        }
    }

    fn bad_request_diagnostic_reason(reason: &'static str) -> &'static str {
        match reason {
            "content_length_exceeds_threshold" => "CONTENT_LENGTH_EXCEEDS_THRESHOLD",
            "context_window_full_bad_request" => {
                "context window is full; reduce conversation history"
            }
            "tool_use_format_bad_request" => "invalid tool use format",
            _ => reason,
        }
    }

    fn structured_upstream_error_codes(body: &str) -> Vec<String> {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(body) else {
            return Vec::new();
        };
        [
            "/__type",
            "/type",
            "/code",
            "/reason",
            "/exceptionType",
            "/error/__type",
            "/error/type",
            "/error/code",
            "/error/reason",
            "/error/exceptionType",
        ]
        .into_iter()
        .filter_map(|pointer| {
            value
                .pointer(pointer)
                .and_then(serde_json::Value::as_str)
                .map(str::to_string)
        })
        .collect()
    }

    fn classify_non_eventstream_body(
        body: &str,
        content_kind: UpstreamContentKind,
    ) -> ApiUpstreamFailureKind {
        let codes = Self::structured_upstream_error_codes(body);
        for code in &codes {
            let normalized = code.to_ascii_lowercase();
            if normalized.contains("throttl")
                || normalized.contains("too_many_request")
                || normalized.contains("toomanyrequest")
                || normalized.contains("rate_limit")
                || normalized.contains("ratelimit")
            {
                return ApiUpstreamFailureKind::RateLimit;
            }
            if normalized.contains("invalid_request")
                || normalized.contains("invalidrequest")
                || normalized.contains("validationexception")
                || normalized.contains("bad_request")
                || normalized.contains("badrequest")
            {
                return ApiUpstreamFailureKind::InvalidRequest;
            }
            if normalized.contains("serviceunavailable")
                || normalized.contains("internalserver")
                || normalized.contains("internalfailure")
                || normalized.contains("temporarilyunavailable")
                || normalized.contains("modelstreamerror")
            {
                return ApiUpstreamFailureKind::Server;
            }
            if normalized.contains("requesttimeout")
                || normalized.contains("request_timeout")
                || normalized == "timeout"
                || normalized == "timeout_error"
            {
                return ApiUpstreamFailureKind::Timeout;
            }
            if normalized.contains("unauthorized")
                || normalized.contains("accessdenied")
                || normalized.contains("unrecognizedclient")
                || normalized.contains("invalidsignature")
            {
                return ApiUpstreamFailureKind::Auth;
            }
        }

        if content_kind == UpstreamContentKind::Json {
            match serde_json::from_str::<serde_json::Value>(body) {
                Ok(value)
                    if !codes.is_empty()
                        || value.get("error").is_some()
                        || value.get("errors").is_some() =>
                {
                    ApiUpstreamFailureKind::Unknown
                }
                Ok(_) | Err(_) => ApiUpstreamFailureKind::Protocol,
            }
        } else {
            ApiUpstreamFailureKind::Protocol
        }
    }

    fn push_attempt(
        attempts: &mut Vec<KiroCredentialAttempt>,
        attempt: usize,
        credential_id: u64,
        credential_label: &str,
        status: Option<reqwest::StatusCode>,
        action: &str,
        error_type: Option<&str>,
        error_message: Option<String>,
        started_at: Instant,
        model: Option<&str>,
    ) {
        attempts.push(
            KiroCredentialAttempt::new(
                attempt,
                credential_id,
                Some(credential_label.to_string()),
                status,
                action,
                error_type,
                error_message,
                started_at.elapsed().as_millis() as u64,
            )
            .with_model(model),
        );
    }

    fn attach_raw_upstream_error(
        attempts: &mut [KiroCredentialAttempt],
        status: reqwest::StatusCode,
        content_kind: UpstreamContentKind,
        body: &str,
    ) {
        if let Some(last) = attempts.last_mut() {
            last.raw_upstream_error =
                Some(crate::common::upstream_error::RawUpstreamError::from_text(
                    "kiro_api",
                    Some(status.as_u16()),
                    Some(content_kind.as_str()),
                    body,
                ));
        }
    }

    fn push_mcp_attempt(
        attribution_sink: &McpCallAttributionSink,
        attempts: &mut Vec<KiroCredentialAttempt>,
        attempt: usize,
        credential_id: u64,
        credential_label: &str,
        status: Option<reqwest::StatusCode>,
        action: &str,
        error_type: Option<&str>,
        error_message: Option<String>,
        started_at: Instant,
        model: Option<&str>,
    ) {
        Self::push_attempt(
            attempts,
            attempt,
            credential_id,
            credential_label,
            status,
            action,
            error_type,
            error_message,
            started_at,
            model,
        );
        attribution_sink.replace(
            Some(credential_id),
            Some(credential_label.to_string()),
            attempts.clone(),
        );
    }

    fn log_attempt_chain(
        request_id: Option<&str>,
        api_type: &str,
        attempts: &[KiroCredentialAttempt],
        outcome: &str,
    ) {
        if attempts.is_empty() {
            return;
        }
        let chain = summarize_attempts(attempts);
        match request_id {
            Some(request_id) => tracing::info!(
                request_id,
                api_type,
                outcome,
                credential_chain = %chain,
                "Kiro API 凭据调用链路"
            ),
            None => tracing::info!(
                api_type,
                outcome,
                credential_chain = %chain,
                "Kiro API 凭据调用链路"
            ),
        }
    }

    /// 把解析出的主端点映射到已注册实现；缺失时回退到 provider 默认端点。
    fn registered_primary_endpoint_name(&self, requested: &str) -> String {
        if self.endpoints.contains_key(requested) {
            return requested.to_string();
        }
        if self.endpoints.contains_key(&self.default_endpoint) {
            tracing::warn!(
                requested = %requested,
                fallback = %self.default_endpoint,
                "凭据解析出的端点未注册，回退到默认端点"
            );
            return self.default_endpoint.clone();
        }
        requested.to_string()
    }

    /// 根据凭据选择 endpoint 实现
    fn endpoint_for(&self, credentials: &KiroCredentials) -> anyhow::Result<Arc<dyn KiroEndpoint>> {
        let config = self.token_manager.runtime_config();
        let name = config.resolve_endpoint_for_credentials(credentials);
        let name = self.registered_primary_endpoint_name(&name);
        self.endpoints
            .get(&name)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("未知端点: {}", name))
    }

    /// P1-3：本次凭据尝试是否改用轮换端点。
    ///
    /// 返回 `None` 表示保持现状解析链。开启 `sameAccountEndpointRotationEnabled`
    /// 后，仅当凭据未显式指定 `endpoint`、认证类型可判定、凭据级客户端画像三项
    /// 版本字段齐全，且该认证类型可用的已注册推理端点 ≥ 2 时返回轮换端点。
    /// 端点 × 认证矩阵硬绑定由 `supports_auth_kind` 把关：API Key 凭据只在
    /// `cli`/`cli-responses` 间轮换，OAuth 凭据在除 `cli` 外的七个端点间轮换。
    /// 副作用：推进该凭据的轮换计数（每个凭据尝试只调用一次）。
    fn endpoint_rotation_override(
        &self,
        credentials: &KiroCredentials,
        config: &Config,
    ) -> Option<String> {
        if !config.same_account_endpoint_rotation_enabled {
            return None;
        }
        if credentials
            .endpoint
            .as_deref()
            .map(str::trim)
            .is_some_and(|endpoint| !endpoint.is_empty())
        {
            // 显式端点优先级最高：钉死端点的凭据不参与轮换。
            return None;
        }
        let auth_kind = endpoint_auth_kind(credentials);
        if auth_kind == crate::kiro::endpoint::EndpointAuthKind::Unknown {
            return None;
        }
        // 画像自洽门：P1-1 自洽校验落地前以"版本字段齐全"为准。
        if !credentials.explicit_client_profile_complete() {
            return None;
        }
        let default_endpoint = config.resolve_endpoint_for_credentials(credentials);
        let default_protocol =
            crate::kiro::endpoint::protocol_for_endpoint_name(&default_endpoint, credentials);
        let eligible = self
            .endpoints
            .values()
            .filter(|endpoint| {
                endpoint.supports_auth_kind(auth_kind)
                    && endpoint.supports_operation(EndpointOperation::Inference)
                    && default_protocol.is_none_or(|protocol| {
                        endpoint.protocol(credentials).family() == protocol.family()
                    })
            })
            .map(|endpoint| endpoint.name());
        let pool = crate::kiro::endpoint::rotation_candidates(&default_endpoint, eligible);
        if pool.is_empty() {
            return None;
        }
        let index = self.advance_endpoint_rotation_index(credentials.id);
        Some(pool[(index % pool.len() as u64) as usize].clone())
    }

    /// P1-3：推进并返回该凭据的下一次轮换槽位（无 id 的凭据共享游标 0）。
    fn advance_endpoint_rotation_index(&self, credential_id: Option<u64>) -> u64 {
        let mut counters = self.endpoint_rotation_counters.lock();
        let counter = counters.entry(credential_id.unwrap_or(0)).or_insert(0);
        let index = *counter;
        *counter = counter.wrapping_add(1);
        index
    }

    /// P1-6：出站请求节奏平滑。
    ///
    /// 与 requestAdmission 的入站排队语义无关：这里只在物理发送前领取一个全局
    /// 匀速槽位，把同时到达的突发请求在时间轴上摊开（微秒级间隔）。未启用时
    /// 立即返回；需要等待超过上限的请求 fail-open 直接放行，不排队不积压。
    async fn apply_upstream_request_pacing(&self, config: &Config) {
        if !self.upstream_request_pacer.configure_from(config) {
            return;
        }
        if let Some(delay) = self.upstream_request_pacer.claim_send_slot()
            && !delay.is_zero()
        {
            sleep(delay).await;
        }
    }

    fn endpoint_candidates_for(
        &self,
        credentials: &KiroCredentials,
        config: &Config,
        operation: EndpointOperation,
    ) -> anyhow::Result<Vec<Arc<dyn KiroEndpoint>>> {
        let requested = config.resolve_endpoint_for_credentials(credentials);
        let primary = self.registered_primary_endpoint_name(&requested);
        let names = resolve_endpoint_candidates_for_primary(
            credentials,
            &primary,
            self.endpoints.values().map(Arc::as_ref),
            &EndpointRoutingPlan::from_config(config),
            operation,
        );
        let names = self.registered_endpoint_candidate_names(names);
        if names.is_empty() {
            return Err(anyhow::anyhow!(
                "未知端点: {}",
                credentials.endpoint.as_deref().unwrap_or("未设置")
            ));
        }
        Ok(names
            .into_iter()
            .filter_map(|name| self.endpoints.get(&name).cloned())
            .collect())
    }

    /// 解析出的 primary 端点未注册时回退到 provider 默认端点；未注册的备用
    /// 候选直接丢弃，与 `endpoint_for` 的回退语义保持一致。
    fn registered_endpoint_candidate_names(&self, mut names: Vec<String>) -> Vec<String> {
        let mut seen = std::collections::HashSet::new();
        if let Some(primary) = names.first_mut()
            && !self.endpoints.contains_key(primary)
            && self.endpoints.contains_key(&self.default_endpoint)
        {
            tracing::warn!(
                requested = %primary,
                fallback = %self.default_endpoint,
                "凭据解析出的端点未注册，回退到默认端点"
            );
            *primary = self.default_endpoint.clone();
        }
        names
            .into_iter()
            .filter(|name| self.endpoints.contains_key(name))
            .filter(|name| seen.insert(name.clone()))
            .collect()
    }

    fn gateway_response_allows_endpoint_fallback(
        status: reqwest::StatusCode,
        body: &str,
        content_kind: UpstreamContentKind,
    ) -> bool {
        matches!(status.as_u16(), 502 | 504)
            && matches!(
                Self::classify_non_eventstream_body(body, content_kind),
                ApiUpstreamFailureKind::Protocol | ApiUpstreamFailureKind::Server
            )
    }

    /// P1：旧 wire 429 降级重发的资格判断。
    ///
    /// 仅当总开关开启、当前端点是旧 wire `cli`、且下一个候选是 `cli-responses` 时成立；
    /// 其余端点/状态维持既有回退语义。
    fn feature_config_downgrade_eligible(
        &self,
        endpoint_name: &str,
        next_endpoint_name: &str,
        config: &Config,
    ) -> bool {
        config.kiro_cli_feature_config_probing_enabled
            && endpoint_name == CLI_ENDPOINT_NAME
            && next_endpoint_name == CLI_RESPONSES_ENDPOINT_NAME
    }

    /// 重建一个已经读过正文的响应：状态与响应头保持原样，正文用已读字节重建。
    ///
    /// 降级判定需要先读 429 正文；未命中的响应必须能回到既有 429 分类路径，
    /// 因此用 `http::Response` 原样重建（`reqwest::Response::from`）。
    fn rebuild_response_with_body(
        status: reqwest::StatusCode,
        headers: HeaderMap,
        body: impl Into<reqwest::Body>,
    ) -> reqwest::Response {
        let mut builder = http::Response::builder().status(status);
        {
            let headers_mut = builder.headers_mut().expect("fresh http response builder");
            for (name, value) in headers.iter() {
                headers_mut.append(name, value.clone());
            }
        }
        let rebuilt = builder
            .body(body)
            .expect("rebuild drained upstream response");
        reqwest::Response::from(rebuilt)
    }

    /// `responses` 端点与旧端点共用同一账号配额，只有请求层面的不兼容才值得换端点重发。
    /// 鉴权、额度、限流、风控都是账号状态，换端点只会白烧一次配额并拖慢失败路径。
    fn endpoint_route_fallback_eligible(
        endpoint_name: &str,
        status: reqwest::StatusCode,
        body: &str,
        content_kind: UpstreamContentKind,
    ) -> bool {
        if Self::gateway_response_allows_endpoint_fallback(status, body, content_kind) {
            return true;
        }
        if !matches!(
            endpoint_name,
            RESPONSES_ENDPOINT_NAME
                | crate::kiro::endpoint::CLI_RESPONSES_ENDPOINT_NAME
                | crate::kiro::endpoint::IDE_RESPONSES_ENDPOINT_NAME
        ) {
            return false;
        }
        matches!(
            status.as_u16(),
            400 | 404 | 405 | 415 | 422 | 500 | 501 | 503
        ) && !Self::body_is_account_level_failure(body)
            && !Self::explicit_model_access_error(body)
            && !crate::kiro::endpoint::is_quota_exhausted_bad_request(body)
    }

    fn body_is_account_level_failure(body: &str) -> bool {
        let body = body.to_ascii_lowercase();
        [
            "insufficient_quota",
            "insufficient quota",
            "unauthorized",
            "invalid_token",
            "throttl",
            "too many requests",
            "rate limit",
            "suspended",
            "monthly_request_count",
        ]
        .iter()
        .any(|marker| body.contains(marker))
    }

    /// 新协议端点默认带旧端点做隐式降级链。
    ///
    /// `/v1/responses` 与 `generateAssistantResponse` 的请求形状不同，新通道偶尔会因为
    /// 协议差异直接 4xx/5xx。客户端不该看到这类差异，所以只要首选端点是 `responses`
    /// 且运维没有显式配置候选链，就在同一次请求内把旧端点接在后面重发。
    fn inference_routing_plan(
        credentials: &KiroCredentials,
        config: &Config,
        endpoint_override: Option<&str>,
    ) -> EndpointRoutingPlan {
        let plan = EndpointRoutingPlan::from_config(config);
        let resolved_primary = config.resolve_endpoint_for_credentials(credentials);
        // P1-3：轮换只替换"本次请求的主端点"，故障转移候选顺序维持全局配置；
        // 显式端点凭据不轮换（override 恒为 None）。
        let rotated = endpoint_override.map(str::trim);
        let primary = rotated.unwrap_or(resolved_primary.as_str());
        let plan = match rotated {
            Some(rotated) => {
                EndpointRoutingPlan::new(rotated, plan.enabled(), plan.fallback_order().to_vec())
            }
            None => plan,
        };
        if plan.enabled() {
            return EndpointRoutingPlan::new(
                primary.to_string(),
                true,
                plan.fallback_order().to_vec(),
            );
        }
        // 新 wire 只在同一协议族内降级到旧 wire，避免 CLI/IDE 身份混用。
        // 旧 wire `cli` 在旗标探测开启时把 `cli-responses` 接为隐式降级候选，
        // 供 429（USER_REQUEST_RATE_EXCEEDED）降级重发。
        let fallback = match primary {
            RESPONSES_ENDPOINT_NAME => {
                let legacy = match protocol_for_endpoint_name(&primary, credentials) {
                    Some(protocol)
                        if protocol.family() == crate::kiro::endpoint::KiroProtocolFamily::Cli =>
                    {
                        crate::kiro::endpoint::cli::CLI_ENDPOINT_NAME.to_string()
                    }
                    _ => crate::kiro::endpoint::ide::IDE_ENDPOINT_NAME.to_string(),
                };
                vec![legacy]
            }
            crate::kiro::endpoint::CLI_RESPONSES_ENDPOINT_NAME => {
                vec![crate::kiro::endpoint::cli::CLI_ENDPOINT_NAME.to_string()]
            }
            crate::kiro::endpoint::IDE_RESPONSES_ENDPOINT_NAME => {
                vec![crate::kiro::endpoint::ide::IDE_ENDPOINT_NAME.to_string()]
            }
            CLI_ENDPOINT_NAME if config.kiro_cli_feature_config_probing_enabled => {
                vec![CLI_RESPONSES_ENDPOINT_NAME.to_string()]
            }
            _ => return EndpointRoutingPlan::new(primary, false, Vec::new()),
        };
        EndpointRoutingPlan::new(primary, true, fallback)
    }

    /// 解析推理请求的端点候选，并按缓存的特性旗标执行请求级降级。
    ///
    /// 旗标命中 `create_response` 时把旧 wire `cli` 主端点换到 `cli-responses`
    /// （`cli` 退为协议级 fallback）；其余情况保持既有候选顺序。
    fn resolve_inference_endpoint_candidates(
        &self,
        credentials: &KiroCredentials,
        config: &Config,
        feature_config_state: Option<FeatureConfigState>,
    ) -> Vec<String> {
        // P1-3：开关关闭或门槛不满足时恒为 None，解析链与引入轮换前完全一致。
        let endpoint_override = self.endpoint_rotation_override(credentials, config);
        let plan = Self::inference_routing_plan(credentials, config, endpoint_override.as_deref());
        let primary = self.registered_primary_endpoint_name(plan.preferred_endpoint());
        let plan =
            EndpointRoutingPlan::new(primary, plan.enabled(), plan.fallback_order().to_vec());
        let names = resolve_endpoint_candidates_for_primary(
            credentials,
            plan.preferred_endpoint(),
            self.endpoints.values().map(Arc::as_ref),
            &plan,
            EndpointOperation::Inference,
        );
        let Some(FeatureConfigState::CreateResponseEnabled) = feature_config_state else {
            return names;
        };
        if !config.kiro_cli_feature_config_probing_enabled {
            return names;
        }
        if names.first().map(String::as_str) != Some(CLI_ENDPOINT_NAME) {
            return names;
        }
        let auth_kind = endpoint_auth_kind(credentials);
        let cli_responses_eligible =
            self.endpoints
                .get(CLI_RESPONSES_ENDPOINT_NAME)
                .is_some_and(|endpoint| {
                    endpoint.supports_auth_kind(auth_kind)
                        && endpoint.supports_operation(EndpointOperation::Inference)
                });
        if !cli_responses_eligible {
            return names;
        }
        let mut reordered = vec![CLI_RESPONSES_ENDPOINT_NAME.to_string()];
        reordered.extend(
            names
                .into_iter()
                .filter(|name| name != CLI_RESPONSES_ENDPOINT_NAME),
        );
        reordered
    }

    fn update_profile_arn_identity_field(hasher: &mut Sha256, label: &str, value: Option<&str>) {
        hasher.update((label.len() as u64).to_be_bytes());
        hasher.update(label.as_bytes());
        match value {
            Some(value) => {
                hasher.update([1]);
                hasher.update((value.len() as u64).to_be_bytes());
                hasher.update(value.as_bytes());
            }
            None => hasher.update([0]),
        }
    }

    /// Per-credential probe identity shared by auxiliary caches (feature flags, profile ARN).
    ///
    /// Prefer a refresh credential so a routine access-token rotation does not split the
    /// singleflight domain. Access-token-only imports still get an identity that changes when
    /// the credential is replaced, preventing numeric ID reuse from inheriting stale state.
    fn credential_probe_identity(ctx: &CallContext, config: &Config, machine_id: &str) -> [u8; 32] {
        let mut hasher = Sha256::new();
        hasher.update(ctx.id.to_be_bytes());

        let (secret_kind, secret) = if let Some(refresh_token) = ctx
            .credentials
            .refresh_token
            .as_deref()
            .filter(|value| !value.is_empty())
        {
            ("refresh_token", refresh_token)
        } else if let Some(api_key) = ctx
            .credentials
            .kiro_api_key
            .as_deref()
            .filter(|value| !value.is_empty())
        {
            ("kiro_api_key", api_key)
        } else {
            ("access_token", ctx.token.as_str())
        };
        Self::update_profile_arn_identity_field(&mut hasher, "secret_kind", Some(secret_kind));
        Self::update_profile_arn_identity_field(&mut hasher, "secret", Some(secret));
        Self::update_profile_arn_identity_field(
            &mut hasher,
            "auth_method",
            ctx.credentials.auth_method.as_deref(),
        );
        Self::update_profile_arn_identity_field(
            &mut hasher,
            "provider",
            ctx.credentials.provider.as_deref(),
        );
        Self::update_profile_arn_identity_field(
            &mut hasher,
            "client_id",
            ctx.credentials.client_id.as_deref(),
        );
        Self::update_profile_arn_identity_field(
            &mut hasher,
            "token_endpoint",
            ctx.credentials.token_endpoint.as_deref(),
        );
        Self::update_profile_arn_identity_field(
            &mut hasher,
            "api_region",
            Some(
                ctx.credentials
                    .api_region
                    .as_deref()
                    .unwrap_or(config.effective_api_region()),
            ),
        );
        Self::update_profile_arn_identity_field(
            &mut hasher,
            "endpoint",
            ctx.credentials.endpoint.as_deref(),
        );
        Self::update_profile_arn_identity_field(&mut hasher, "machine_id", Some(machine_id));

        let digest = hasher.finalize();
        let mut identity = [0_u8; 32];
        identity.copy_from_slice(&digest);
        identity
    }

    fn profile_arn_discovery_key(
        ctx: &CallContext,
        config: &Config,
        machine_id: &str,
    ) -> ProfileArnDiscoveryKey {
        ProfileArnDiscoveryKey {
            credential_id: ctx.id,
            identity: Self::credential_probe_identity(ctx, config, machine_id),
        }
    }

    fn feature_config_key(
        ctx: &CallContext,
        config: &Config,
        machine_id: &str,
    ) -> FeatureConfigKey {
        FeatureConfigKey {
            credential_id: ctx.id,
            identity: Self::credential_probe_identity(ctx, config, machine_id),
        }
    }

    fn profile_arn_discovery_entry(
        &self,
        key: ProfileArnDiscoveryKey,
    ) -> Option<Arc<ProfileArnDiscoveryEntry>> {
        let last_used = self
            .profile_arn_discovery_clock
            .fetch_add(1, Ordering::Relaxed)
            .saturating_add(1);
        let mut entries = self.profile_arn_discovery_entries.lock();
        if let Some(entry) = entries.get(&key) {
            entry.last_used.store(last_used, Ordering::Relaxed);
            return Some(entry.clone());
        }

        let max_entries = self.profile_arn_discovery_policy.max_entries.max(1);
        if entries.len() >= max_entries {
            let evict = entries
                .iter()
                .filter(|(_, entry)| Arc::strong_count(entry) == 1)
                .min_by_key(|(_, entry)| entry.last_used.load(Ordering::Relaxed))
                .map(|(key, _)| *key);
            if let Some(evict) = evict {
                entries.remove(&evict);
            }
        }
        if entries.len() >= max_entries {
            let suppressed = self
                .profile_arn_discovery_metrics
                .state_capacity_suppressions
                .fetch_add(1, Ordering::Relaxed)
                .saturating_add(1);
            if suppressed.is_power_of_two() {
                tracing::warn!(
                    auxiliary_channel = "profile_arn_discovery",
                    outcome = "state_capacity_suppressed",
                    state_entries = entries.len(),
                    max_entries,
                    suppressed,
                    "ListAvailableProfiles auxiliary coordination state is saturated; using request fallback"
                );
            }
            return None;
        }

        let entry = Arc::new(ProfileArnDiscoveryEntry::new(last_used));
        entries.insert(key, entry.clone());
        Some(entry)
    }

    fn apply_profile_arn_discovery_cached_state(
        &self,
        entry: &ProfileArnDiscoveryEntry,
        ctx: &mut CallContext,
        now: Instant,
    ) -> bool {
        let state = entry.state.lock();
        match &*state {
            ProfileArnDiscoveryEntryState::Resolved {
                profile_arn,
                expires_at,
            } if *expires_at > now => {
                ctx.credentials.profile_arn = Some(profile_arn.clone());
                true
            }
            ProfileArnDiscoveryEntryState::Negative { retry_at, failures } if *retry_at > now => {
                let retry_after_ms = retry_at.saturating_duration_since(now).as_millis() as u64;
                let suppressed = self
                    .profile_arn_discovery_metrics
                    .negative_cache_suppressions
                    .fetch_add(1, Ordering::Relaxed)
                    .saturating_add(1);
                if suppressed.is_power_of_two() {
                    tracing::debug!(
                        auxiliary_channel = "profile_arn_discovery",
                        outcome = "negative_cache_suppressed",
                        credential_id = ctx.id,
                        failures,
                        retry_after_ms,
                        suppressed,
                        inference_attempt_consumed = false,
                        "ListAvailableProfiles auxiliary request suppressed by per-credential backoff"
                    );
                }
                true
            }
            _ => false,
        }
    }

    fn clear_profile_arn_discovery_state(
        &self,
        ctx: &CallContext,
        config: &Config,
        machine_id: &str,
    ) {
        let key = Self::profile_arn_discovery_key(ctx, config, machine_id);
        self.profile_arn_discovery_entries.lock().remove(&key);
    }

    fn codewhisperer_host_for_region(region: &str) -> &'static str {
        if region.starts_with("eu-") {
            "codewhisperer.eu-central-1.amazonaws.com"
        } else {
            "codewhisperer.us-east-1.amazonaws.com"
        }
    }

    fn list_available_profiles_headers(
        credentials: &KiroCredentials,
        token: &str,
        config: &Config,
        machine_id: &str,
        host: &str,
    ) -> anyhow::Result<HeaderMap> {
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        headers.insert(
            "Authorization",
            HeaderValue::from_str(&format!("Bearer {}", token))?,
        );
        headers.insert(
            "x-amz-user-agent",
            HeaderValue::from_str(&format!(
                "aws-sdk-js/1.0.34 KiroIDE-{}-{}",
                config.effective_kiro_version(),
                machine_id
            ))?,
        );
        headers.insert(
            "user-agent",
            HeaderValue::from_str(&format!(
                "aws-sdk-js/1.0.34 ua/2.1 os/{} lang/js md/nodejs#{} api/codewhispererruntime#1.0.34 m/E KiroIDE-{}-{}",
                config.system_version,
                config.node_version,
                config.effective_kiro_version(),
                machine_id
            ))?,
        );
        headers.insert("host", HeaderValue::from_str(host)?);
        headers.insert(
            "amz-sdk-invocation-id",
            HeaderValue::from_str(&uuid::Uuid::new_v4().to_string())?,
        );
        headers.insert(
            "amz-sdk-request",
            HeaderValue::from_static("attempt=1; max=1"),
        );
        headers.insert("Connection", HeaderValue::from_static("close"));

        if is_external_idp_credentials(credentials) {
            headers.insert("TokenType", HeaderValue::from_static("EXTERNAL_IDP"));
        }

        Ok(headers)
    }

    async fn fetch_enterprise_profile_arn_for_context(
        &self,
        ctx: &CallContext,
        config: &Config,
        machine_id: &str,
        auxiliary_budget: Option<&AuxiliaryAttemptBudget>,
    ) -> anyhow::Result<Option<String>> {
        if !profile_arn_discovery_applies(&ctx.credentials) {
            return Ok(None);
        }
        if ctx
            .credentials
            .profile_arn
            .as_deref()
            .map(str::trim)
            .is_some_and(|arn| !arn.is_empty() && is_real_profile_arn(arn))
        {
            return Ok(ctx.credentials.profile_arn.clone());
        }

        let credential_region = ctx.credentials.effective_api_region(config);
        let regions = auxiliary_region_candidates(
            config,
            credential_region,
            ctx.credentials.profile_arn.as_deref(),
        );
        if !regions.is_empty()
            && let Some(budget) = auxiliary_budget
        {
            budget.ensure_available(AuxiliaryAttemptKind::ProfileDiscovery)?;
        }
        let auxiliary_controller = self.token_manager.auxiliary_concurrency_controller();
        let _auxiliary_permit =
            auxiliary_controller.try_acquire(AuxiliaryConcurrencyKind::ProfileDiscovery)?;
        let client = self.client_for(&ctx.credentials)?;
        for (region_index, region_override) in regions.iter().enumerate() {
            let region = region_override.unwrap_or(credential_region);
            let host = Self::codewhisperer_host_for_region(region);
            let url = configured_upstream_url(config, "ListAvailableProfiles")
                .unwrap_or_else(|| format!("https://{}/ListAvailableProfiles", host));
            if let Some(budget) = auxiliary_budget {
                budget.ensure_available(AuxiliaryAttemptKind::ProfileDiscovery)?;
            }
            let request = client
                .post(&url)
                .headers(Self::list_available_profiles_headers(
                    &ctx.credentials,
                    &ctx.token,
                    config,
                    machine_id,
                    host,
                )?)
                .body("{}");
            if let Some(budget) = auxiliary_budget {
                budget.reserve(AuxiliaryAttemptKind::ProfileDiscovery)?;
            }
            let auxiliary_attempt = self
                .profile_arn_discovery_metrics
                .upstream_attempts
                .fetch_add(1, Ordering::Relaxed)
                .saturating_add(1);
            tracing::debug!(
                auxiliary_channel = "profile_arn_discovery",
                operation = "ListAvailableProfiles",
                credential_id = ctx.id,
                auxiliary_attempt,
                region,
                inference_attempt_consumed = false,
                "sending bounded auxiliary profile discovery request"
            );
            capture_upstream_request(
                None,
                "profile_discovery",
                auxiliary_attempt.saturating_sub(1),
                ctx.id,
                "codewhisperer",
                region,
                config,
                &request,
            );
            let response = match send_with_response_header_timeout(
                request,
                config.kiro_upstream_response_timeout_secs,
            )
            .await
            {
                Ok(response) => response,
                Err(error)
                    if region_index + 1 < regions.len()
                        && matches!(&error, HttpSendError::Request(request_error) if request_error.is_connect()) =>
                {
                    tracing::warn!(
                        credential_id = ctx.id,
                        region,
                        next_region = regions[region_index + 1].unwrap_or(credential_region),
                        "ListAvailableProfiles connection failed; trying the next eligible Region"
                    );
                    continue;
                }
                Err(error) => return Err(error.into()),
            };
            capture_upstream_response(
                None,
                "profile_discovery",
                auxiliary_attempt.saturating_sub(1),
                ctx.id,
                "codewhisperer",
                region,
                config,
                &response,
                Duration::ZERO,
            );

            let status = response.status();
            let content_kind = Self::upstream_content_kind(&response);
            let retry_after = Self::retry_after_duration(response.headers());
            if !status.is_success() {
                let body = Self::read_upstream_body_strict(
                    response,
                    config.kiro_upstream_response_timeout_secs,
                    PROVIDER_DIAGNOSTIC_BODY_MAX_BYTES,
                )
                .await
                .map_err(|failure| {
                    anyhow::anyhow!(Self::api_failure_diagnostic(
                        failure.kind,
                        status,
                        failure.body_bytes,
                        retry_after,
                        Some(content_kind),
                        Some("profile_discovery_body"),
                    ))
                })?;
                if status.as_u16() == 403 {
                    tracing::warn!(
                        credential_id = ctx.id,
                        region,
                        upstream_status = status.as_u16(),
                        "ListAvailableProfiles denied the auxiliary request; using fallback profile ARN"
                    );
                    // Builder ID 没有 profile，上游以 403 拒绝（实测文案为 "User is not authorized to access
                    // this feature."，也见过 "Builder ID is not supported"）。只有这类明确答复才把占位 ARN
                    // 存为“已确认是 BuilderId”的标记；token 失效（"Invalid token"）等其它 403 不能据此定性。
                    if !is_external_idp_credentials(&ctx.credentials)
                        && profile_listing_denied_for_builder_id(&body.text)
                    {
                        return Ok(Some(KIRO_BUILDER_ID_PLACEHOLDER_ARN.to_string()));
                    }
                    return Ok(None);
                }
                if region_index + 1 < regions.len()
                    && Self::gateway_response_allows_endpoint_fallback(
                        status,
                        &body.text,
                        content_kind,
                    )
                {
                    tracing::warn!(
                        credential_id = ctx.id,
                        region,
                        next_region = regions[region_index + 1].unwrap_or(credential_region),
                        upstream_status = status.as_u16(),
                        "ListAvailableProfiles gateway failure; trying the next eligible Region"
                    );
                    continue;
                }
                anyhow::bail!(
                    "ListAvailableProfiles failed: {}",
                    Self::api_failure_diagnostic(
                        Self::classify_http_status_failure(status),
                        status,
                        Some(body.bytes),
                        retry_after,
                        Some(content_kind),
                        Some("profile_discovery"),
                    )
                );
            }

            let body = Self::read_upstream_body_strict(
                response,
                config.kiro_upstream_response_timeout_secs,
                PROVIDER_AUXILIARY_BODY_MAX_BYTES,
            )
            .await
            .map_err(|failure| {
                anyhow::anyhow!(Self::api_failure_diagnostic(
                    failure.kind,
                    status,
                    failure.body_bytes,
                    retry_after,
                    Some(content_kind),
                    Some("profile_discovery_body"),
                ))
            })?;
            return Ok(extract_preferred_profile_arn(&body.text, credential_region)
                .filter(|arn| is_real_profile_arn(arn)));
        }

        Ok(None)
    }

    async fn ensure_profile_arn_for_context(
        &self,
        ctx: &mut CallContext,
        config: &Config,
        machine_id: &str,
        auxiliary_budget: Option<&AuxiliaryAttemptBudget>,
    ) {
        if !profile_arn_discovery_applies(&ctx.credentials) {
            return;
        }
        let existing = ctx
            .credentials
            .profile_arn
            .as_deref()
            .map(str::trim)
            .filter(|arn| !arn.is_empty() && is_real_profile_arn(arn));
        if existing.is_some() {
            return;
        }

        let key = Self::profile_arn_discovery_key(ctx, config, machine_id);
        let Some(entry) = self.profile_arn_discovery_entry(key) else {
            return;
        };
        if self.apply_profile_arn_discovery_cached_state(&entry, ctx, Instant::now()) {
            return;
        }

        let _gate = match entry.gate.try_lock() {
            Ok(guard) => guard,
            Err(_) => {
                self.profile_arn_discovery_metrics
                    .coalesced_waiters
                    .fetch_add(1, Ordering::Relaxed);
                entry.gate.lock().await
            }
        };
        if self.apply_profile_arn_discovery_cached_state(&entry, ctx, Instant::now()) {
            return;
        }

        let previous_failures = {
            let mut state = entry.state.lock();
            let previous_failures = match &*state {
                ProfileArnDiscoveryEntryState::Idle { previous_failures }
                | ProfileArnDiscoveryEntryState::InFlight { previous_failures } => {
                    *previous_failures
                }
                ProfileArnDiscoveryEntryState::Negative { failures, .. } => *failures,
                ProfileArnDiscoveryEntryState::Resolved { .. } => 0,
            };
            *state = ProfileArnDiscoveryEntryState::InFlight { previous_failures };
            previous_failures
        };

        let discovery = self
            .fetch_enterprise_profile_arn_for_context(ctx, config, machine_id, auxiliary_budget)
            .await;
        match discovery {
            Ok(Some(profile_arn)) => {
                ctx.credentials.profile_arn = Some(profile_arn.clone());
                if ctx.id != EXTERNAL_CREDENTIAL_CONTEXT_ID {
                    if let Err(err) = self
                        .token_manager
                        .update_credential_profile_arn_deferred(ctx.id, Some(profile_arn.clone()))
                    {
                        tracing::warn!(
                            credential_id = ctx.id,
                            profile_arn = %profile_arn,
                            "profileArn 已解析但本地更新失败: {}",
                            err
                        );
                    } else {
                        tracing::info!(
                            credential_id = ctx.id,
                            profile_arn = %profile_arn,
                            "profileArn 已解析，本地已更新并异步持久化"
                        );
                    }
                }
                *entry.state.lock() = ProfileArnDiscoveryEntryState::Resolved {
                    profile_arn,
                    expires_at: Instant::now()
                        + self.profile_arn_discovery_policy.success_handoff_ttl,
                };
                self.profile_arn_discovery_metrics
                    .successes
                    .fetch_add(1, Ordering::Relaxed);
            }
            Ok(None) => {
                let failures = previous_failures.saturating_add(1);
                let backoff = self.profile_arn_discovery_policy.negative_backoff(failures);
                *entry.state.lock() = ProfileArnDiscoveryEntryState::Negative {
                    failures,
                    retry_at: Instant::now() + backoff,
                };
                self.profile_arn_discovery_metrics
                    .negative_results
                    .fetch_add(1, Ordering::Relaxed);
                tracing::warn!(
                    auxiliary_channel = "profile_arn_discovery",
                    outcome = "negative_result",
                    credential_id = ctx.id,
                    failures,
                    retry_after_ms = backoff.as_millis() as u64,
                    inference_attempt_consumed = false,
                    "ListAvailableProfiles 未返回可用 profileArn，继续使用 fallback profileArn"
                );
            }
            Err(err)
                if err
                    .downcast_ref::<AuxiliaryAttemptBudgetExhausted>()
                    .is_some() =>
            {
                *entry.state.lock() = ProfileArnDiscoveryEntryState::Idle { previous_failures };
                self.profile_arn_discovery_metrics
                    .request_budget_suppressions
                    .fetch_add(1, Ordering::Relaxed);
                tracing::debug!(
                    auxiliary_channel = "profile_arn_discovery",
                    outcome = "request_budget_suppressed",
                    credential_id = ctx.id,
                    inference_attempt_consumed = false,
                    "profile discovery skipped because the request auxiliary budget is exhausted"
                );
            }
            Err(err)
                if err
                    .downcast_ref::<AuxiliaryConcurrencySaturated>()
                    .is_some() =>
            {
                *entry.state.lock() = ProfileArnDiscoveryEntryState::Idle { previous_failures };
                self.profile_arn_discovery_metrics
                    .concurrency_suppressions
                    .fetch_add(1, Ordering::Relaxed);
                tracing::debug!(
                    auxiliary_channel = "profile_arn_discovery",
                    outcome = "concurrency_suppressed",
                    credential_id = ctx.id,
                    inference_attempt_consumed = false,
                    "profile discovery skipped because process auxiliary concurrency is saturated"
                );
            }
            Err(err) => {
                let failures = previous_failures.saturating_add(1);
                let backoff = self.profile_arn_discovery_policy.negative_backoff(failures);
                *entry.state.lock() = ProfileArnDiscoveryEntryState::Negative {
                    failures,
                    retry_at: Instant::now() + backoff,
                };
                self.profile_arn_discovery_metrics
                    .negative_results
                    .fetch_add(1, Ordering::Relaxed);
                tracing::warn!(
                    auxiliary_channel = "profile_arn_discovery",
                    outcome = "error",
                    credential_id = ctx.id,
                    failures,
                    retry_after_ms = backoff.as_millis() as u64,
                    inference_attempt_consumed = false,
                    "Enterprise profileArn 自愈失败，继续使用 fallback profileArn: {}",
                    err
                );
            }
        }
    }

    /// `cli` 端点凭据是否需要特性旗标探测（P1 前提条件集合）。
    ///
    /// 仅当总开关开启、凭据 primary 端点是旧 wire `cli`、且 `cli-responses`
    /// 已注册并接受该凭据认证类型时探测；否则该账号没有可降级目标。
    fn feature_config_probe_applies(&self, credentials: &KiroCredentials, config: &Config) -> bool {
        if !config.kiro_cli_feature_config_probing_enabled {
            return false;
        }
        if config.resolve_endpoint_for_credentials(credentials) != CLI_ENDPOINT_NAME {
            return false;
        }
        let auth_kind = endpoint_auth_kind(credentials);
        self.endpoints
            .get(CLI_RESPONSES_ENDPOINT_NAME)
            .is_some_and(|endpoint| {
                endpoint.supports_auth_kind(auth_kind)
                    && endpoint.supports_operation(EndpointOperation::Inference)
            })
    }

    /// 读取（必要时执行）该凭据的 `GetFeatureConfiguration` 旗标探测。
    ///
    /// 返回 `None` 表示保持 legacy：开关关闭、不适用、命中负缓存、或探测失败。
    /// 探测在首个推理请求前进行，读失败不阻断请求（cli2api 同语义）。
    async fn ensure_feature_config_flag(
        &self,
        ctx: &CallContext,
        config: &Config,
        machine_id: &str,
    ) -> Option<FeatureConfigState> {
        if !self.feature_config_probe_applies(&ctx.credentials, config) {
            return None;
        }
        let key = Self::feature_config_key(ctx, config, machine_id);
        let entry = self.feature_config_entry(key)?;
        let now = Instant::now();
        if let Some(state) = self.feature_config_cached_state(&entry, now) {
            return Some(state);
        }

        // 已有并发探测在跑：等它结束再读缓存，避免同账号探测风暴。
        let _gate = match entry.gate.try_lock() {
            Ok(guard) => guard,
            Err(_) => entry.gate.lock().await,
        };
        if let Some(state) = self.feature_config_cached_state(&entry, Instant::now()) {
            return Some(state);
        }
        self.probe_feature_config_flag(ctx, config, machine_id, &entry)
            .await
    }

    /// 旧 wire 429 触发的旗标复查：绕过 TTL 强制重新握手一次。
    async fn recheck_feature_config_flag(
        &self,
        ctx: &CallContext,
        config: &Config,
        machine_id: &str,
    ) -> Option<FeatureConfigState> {
        if !self.feature_config_probe_applies(&ctx.credentials, config) {
            return None;
        }
        let key = Self::feature_config_key(ctx, config, machine_id);
        let entry = self.feature_config_entry(key)?;
        let _gate = entry.gate.lock().await;
        self.probe_feature_config_flag(ctx, config, machine_id, &entry)
            .await
    }

    /// 执行一次握手并更新缓存状态。探测失败保持 legacy（返回 None）。
    async fn probe_feature_config_flag(
        &self,
        ctx: &CallContext,
        config: &Config,
        machine_id: &str,
        entry: &FeatureConfigEntry,
    ) -> Option<FeatureConfigState> {
        let previous_failures = {
            let mut state = entry.state.lock();
            let previous_failures = match &*state {
                FeatureConfigEntryState::Idle { previous_failures }
                | FeatureConfigEntryState::InFlight { previous_failures } => *previous_failures,
                FeatureConfigEntryState::Negative { failures, .. } => *failures,
                FeatureConfigEntryState::Resolved { .. } => 0,
            };
            *state = FeatureConfigEntryState::InFlight { previous_failures };
            previous_failures
        };

        let outcome = self
            .fetch_feature_configuration(ctx, config, machine_id)
            .await;
        match outcome {
            Ok(state) => {
                *entry.state.lock() = FeatureConfigEntryState::Resolved {
                    state,
                    expires_at: Instant::now() + FEATURE_CONFIG_CACHE_TTL,
                };
                tracing::info!(
                    auxiliary_channel = "feature_config",
                    operation = "GetFeatureConfiguration",
                    credential_id = ctx.id,
                    state = if state == FeatureConfigState::CreateResponseEnabled {
                        "create_response_enabled"
                    } else {
                        "legacy"
                    },
                    "feature flag handshake resolved"
                );
                Some(state)
            }
            Err(error) => {
                let failures = previous_failures.saturating_add(1);
                let backoff = Self::feature_config_negative_backoff(failures);
                *entry.state.lock() = FeatureConfigEntryState::Negative {
                    failures,
                    retry_at: Instant::now() + backoff,
                };
                tracing::warn!(
                    auxiliary_channel = "feature_config",
                    operation = "GetFeatureConfiguration",
                    credential_id = ctx.id,
                    failures,
                    retry_after_ms = backoff.as_millis() as u64,
                    "feature flag handshake failed; keeping legacy routing: {error}"
                );
                None
            }
        }
    }

    fn feature_config_negative_backoff(failures: u32) -> Duration {
        let exponent = failures.saturating_sub(1).min(10);
        FEATURE_CONFIG_NEGATIVE_BACKOFF_BASE
            .saturating_mul(1_u32 << exponent)
            .min(FEATURE_CONFIG_NEGATIVE_BACKOFF_MAX)
    }

    /// 命中缓存返回旗标状态；负缓存窗口内返回 None（保持 legacy）。
    fn feature_config_cached_state(
        &self,
        entry: &FeatureConfigEntry,
        now: Instant,
    ) -> Option<FeatureConfigState> {
        let state = entry.state.lock();
        match &*state {
            FeatureConfigEntryState::Resolved { state, expires_at } if *expires_at > now => {
                Some(*state)
            }
            FeatureConfigEntryState::Negative { retry_at, .. } if *retry_at > now => None,
            _ => None,
        }
    }

    fn feature_config_entry(&self, key: FeatureConfigKey) -> Option<Arc<FeatureConfigEntry>> {
        let last_used = self
            .feature_config_clock
            .fetch_add(1, Ordering::Relaxed)
            .saturating_add(1);
        let mut entries = self.feature_config_entries.lock();
        if let Some(entry) = entries.get(&key) {
            entry.last_used.store(last_used, Ordering::Relaxed);
            return Some(entry.clone());
        }
        if entries.len() >= FEATURE_CONFIG_MAX_ENTRIES
            && let Some(evict) = entries
                .iter()
                .filter(|(_, entry)| Arc::strong_count(entry) == 1)
                .min_by_key(|(_, entry)| entry.last_used.load(Ordering::Relaxed))
                .map(|(key, _)| *key)
        {
            entries.remove(&evict);
        }
        if entries.len() >= FEATURE_CONFIG_MAX_ENTRIES {
            tracing::warn!(
                auxiliary_channel = "feature_config",
                outcome = "state_capacity_suppressed",
                state_entries = entries.len(),
                max_entries = FEATURE_CONFIG_MAX_ENTRIES,
                "feature flag coordination state is saturated; keeping legacy routing"
            );
            return None;
        }
        let entry = Arc::new(FeatureConfigEntry::new(last_used));
        entries.insert(key, entry.clone());
        Some(entry)
    }

    /// 发送 `KiroRuntimeService.GetFeatureConfiguration` 握手（抓包 idx 38 形态）。
    ///
    /// 任何失败（发送、非 200、正文不可解析）都按探测失败处理，返回 Err 保持 legacy。
    async fn fetch_feature_configuration(
        &self,
        ctx: &CallContext,
        config: &Config,
        machine_id: &str,
    ) -> anyhow::Result<FeatureConfigState> {
        // CliEndpoint 无状态，直接构造即可；探测的 URL/体/头都由 ctx 决定。
        let endpoint = CliEndpoint::new();
        let rctx = RequestContext {
            credentials: &ctx.credentials,
            token: &ctx.token,
            machine_id,
            config,
            region_override: None,
        };
        let url = endpoint.feature_config_url(&rctx);
        let body = endpoint
            .feature_config_body(&rctx)
            .ok_or_else(|| anyhow::anyhow!("feature flag probe body unavailable"))?;
        let client = self.client_for(&ctx.credentials)?;
        let request = endpoint.decorate_feature_config(
            client
                .post(&url)
                .header("content-type", endpoint.content_type())
                .body(body.to_string()),
            &rctx,
        );
        capture_upstream_request(
            None,
            "feature_config",
            0,
            ctx.id,
            endpoint.name(),
            rctx.effective_api_region(),
            config,
            &request,
        );
        let response =
            send_with_response_header_timeout(request, config.kiro_upstream_response_timeout_secs)
                .await?;
        capture_upstream_response(
            None,
            "feature_config",
            0,
            ctx.id,
            endpoint.name(),
            rctx.effective_api_region(),
            config,
            &response,
            Duration::ZERO,
        );
        let status = response.status();
        let upstream_body = Self::read_upstream_body_strict(
            response,
            config.kiro_upstream_response_timeout_secs,
            PROVIDER_AUXILIARY_BODY_MAX_BYTES,
        )
        .await
        .map_err(|failure| {
            anyhow::anyhow!(
                "feature flag response body unreadable: {} (body_bytes={:?})",
                failure.kind.as_error_type(),
                failure.body_bytes
            )
        })?;
        if !status.is_success() {
            anyhow::bail!(
                "feature flag handshake failed: status={} body_preview={:?}",
                status,
                upstream_body.text.chars().take(256).collect::<String>()
            );
        }
        parse_feature_config_create_response(&upstream_body.text)
            .map(FeatureConfigState::from_parsed)
            .ok_or_else(|| {
                anyhow::anyhow!("feature flag response missing the create_response_api key")
            })
    }

    fn maybe_exclude_after_soft_failure(
        &self,
        session_id: Option<&str>,
        model: Option<&str>,
        credential_id: u64,
        credential_label: &str,
        excluded_ids: &mut HashSet<u64>,
    ) {
        let Some(session_id) = session_id else {
            return;
        };
        if !self
            .token_manager
            .record_session_soft_failure_deferred(session_id, credential_id)
        {
            return;
        }

        if self
            .token_manager
            .has_alternate_usable_credential(model, excluded_ids, credential_id)
        {
            tracing::warn!(
                credential_id,
                credential_label = %credential_label,
                session_id,
                "会话软失败达到阈值，临时排除当前凭据并 fallback"
            );
            excluded_ids.insert(credential_id);
        } else {
            tracing::warn!(
                credential_id,
                credential_label = %credential_label,
                session_id,
                "会话软失败达到阈值，但没有其他可用凭据；保留当前凭据继续重试"
            );
        }
    }

    /// After an upstream failure on `credential_id`, excludes it for the rest of the request and
    /// tells whether another credential can take the retry. `waits_for_capacity` lets a busy
    /// but healthy credential count, see [`MultiTokenManager::has_alternate_retry_target_cached`].
    fn maybe_exclude_after_transient_failure(
        &self,
        model: Option<&str>,
        credential_id: u64,
        credential_label: &str,
        excluded_ids: &mut HashSet<u64>,
        waits_for_capacity: bool,
    ) -> bool {
        let has_target = self.token_manager.has_alternate_retry_target_cached(
            model,
            excluded_ids,
            credential_id,
            waits_for_capacity,
        );
        if excluded_ids.contains(&credential_id) {
            return has_target;
        }
        if has_target {
            tracing::warn!(
                credential_id,
                credential_label = %credential_label,
                "账号发生上游瞬态错误，本次请求临时排除当前账号并重试其他账号"
            );
            excluded_ids.insert(credential_id);
            true
        } else {
            false
        }
    }

    async fn handle_credential_auth_failure(
        &self,
        call_scope: &str,
        status: reqwest::StatusCode,
        body: &str,
        recorded_detail: &str,
        ctx: &CallContext,
        endpoint: &dyn KiroEndpoint,
        credential_label: &str,
        model: Option<&str>,
        session_id: Option<&str>,
        request_kiro_version: &str,
        auxiliary_attempt_budget: Arc<AuxiliaryAttemptBudget>,
        excluded_ids: &mut HashSet<u64>,
        automatic_recovery_attempted: &mut HashSet<u64>,
        automatic_recovery_allowed: &mut bool,
        can_retry_after_recovery: bool,
    ) -> anyhow::Result<CredentialAuthFailureDecision> {
        // An invalid bearer token gets one conditional, request-budgeted recovery opportunity.
        // Admin force-refresh remains unconditional; request traffic must never call that API.
        if *automatic_recovery_allowed
            && can_retry_after_recovery
            && endpoint.is_bearer_token_invalid(body)
            && !automatic_recovery_attempted.contains(&ctx.id)
        {
            automatic_recovery_attempted.insert(ctx.id);
            tracing::info!(
                credential_id = ctx.id,
                credential_label = %credential_label,
                call_scope,
                "凭据 token 疑似被上游失效，尝试条件自动恢复"
            );
            match self
                .token_manager
                .recover_invalid_access_token_for(
                    ctx.id,
                    &ctx.token,
                    ctx.credentials.storage_revision,
                    auxiliary_attempt_budget,
                    Some(request_kiro_version),
                )
                .await
            {
                Ok(outcome) => {
                    tracing::info!(
                        credential_id = ctx.id,
                        credential_label = %credential_label,
                        call_scope,
                        recovery_outcome = match outcome {
                            AutomaticTokenRecoveryOutcome::Refreshed => "refreshed",
                            AutomaticTokenRecoveryOutcome::CredentialChanged => {
                                "credential_changed"
                            }
                        },
                        "凭据 token 自动恢复完成，重试请求"
                    );
                    return Ok(CredentialAuthFailureDecision::TokenRecoveryRetry);
                }
                Err(error) => {
                    let auxiliary_suppressed = error
                        .downcast_ref::<AuxiliaryAttemptBudgetExhausted>()
                        .is_some()
                        || error
                            .downcast_ref::<AuxiliaryConcurrencySaturated>()
                            .is_some()
                        || error
                            .downcast_ref::<TokenRefreshAdmissionRejected>()
                            .is_some();
                    if auxiliary_suppressed {
                        *automatic_recovery_allowed = false;
                    }
                    let refresh_failure = error.downcast_ref::<RefreshFailure>();

                    if let Some(failure) = refresh_failure {
                        tracing::warn!(
                            credential_id = ctx.id,
                            credential_label = %credential_label,
                            call_scope,
                            refresh_stage = failure.stage.as_str(),
                            refresh_kind = failure.kind.as_str(),
                            shared_failure_wave = failure.shared_failure_wave,
                            "凭据 token 自动恢复失败"
                        );
                    } else if auxiliary_suppressed {
                        tracing::debug!(
                            credential_id = ctx.id,
                            credential_label = %credential_label,
                            call_scope,
                            "凭据 token 自动恢复被请求预算或进程并发边界抑制"
                        );
                    } else {
                        tracing::warn!(
                            credential_id = ctx.id,
                            credential_label = %credential_label,
                            call_scope,
                            "凭据 token 自动恢复发生健康中性的内部失败"
                        );
                    }

                    // A typed negative wave has exactly one health-action owner. Shared followers,
                    // infrastructure failures, and auxiliary admission failures are request-local
                    // exclusions and must never amplify report_failure or cooldown state.
                    // Refresh-wave health ownership and Redis claim acknowledgement live entirely
                    // in MultiTokenManager. Provider retries only make a request-local routing
                    // decision and must never repeat an account-wide auth/429 mutation.
                    let has_available = self.token_manager.available_count() > 0;

                    excluded_ids.insert(ctx.id);
                    if let Some(session_id) = session_id {
                        self.token_manager
                            .unbind_session_if_bound_to_deferred(session_id, ctx.id);
                    }
                    if !has_available {
                        return Ok(CredentialAuthFailureDecision::Exhausted);
                    }
                    return Ok(CredentialAuthFailureDecision::Retry {
                        excluded_current: true,
                    });
                }
            }
        }

        self.token_manager.report_transient_failure_kind(
            ctx.id,
            model,
            TransientFailureKind::Auth,
            None,
            format!("auth_error {} {}", status, recorded_detail),
        )?;

        let has_available = self.token_manager.report_failure_deferred(ctx.id);
        if let Some(session_id) = session_id {
            self.token_manager
                .unbind_session_if_bound_to_deferred(session_id, ctx.id);
        }

        if !has_available {
            return Ok(CredentialAuthFailureDecision::Exhausted);
        }

        let excluded_current =
            if self
                .token_manager
                .has_alternate_usable_credential(model, excluded_ids, ctx.id)
            {
                excluded_ids.insert(ctx.id);
                true
            } else {
                false
            };

        Ok(CredentialAuthFailureDecision::Retry { excluded_current })
    }

    fn finish_attempt(&self, ctx: &mut CallContext) {
        ctx.release_in_flight();
    }

    /// 发送非流式 API 请求
    ///
    /// 支持多凭据故障转移（见 [`Self::call_api_with_retry`]）
    #[allow(dead_code)]
    pub async fn call_api(&self, request_body: &str) -> anyhow::Result<reqwest::Response> {
        let response = self.call_api_with_context(request_body).await?;
        let (response, completion) = response.into_parts();
        completion.report_success();
        Ok(response)
    }

    /// 发送非流式 API 请求，并返回实际使用的凭据与 sticky 会话信息。
    pub async fn call_api_with_context(
        &self,
        request_body: &str,
    ) -> anyhow::Result<KiroApiResponse> {
        self.call_api_with_context_with_request_id(request_body, None)
            .await
    }

    pub async fn call_api_with_context_with_request_id(
        &self,
        request_body: &str,
        request_id: Option<&str>,
    ) -> anyhow::Result<KiroApiResponse> {
        self.call_api_with_context_with_request_id_and_capacity_weight(request_body, request_id, 1)
            .await
    }

    pub async fn call_api_with_context_with_request_id_and_capacity_weight(
        &self,
        request_body: &str,
        request_id: Option<&str>,
        capacity_weight_units: u32,
    ) -> anyhow::Result<KiroApiResponse> {
        self.call_api_with_context_with_request_id_and_mode(
            request_body,
            request_id,
            AcquireMode::WaitForCapacity,
            capacity_weight_units,
            None,
        )
        .await
    }

    #[allow(dead_code)]
    pub async fn call_api_with_context_with_request_id_fail_fast(
        &self,
        request_body: &str,
        request_id: Option<&str>,
    ) -> anyhow::Result<KiroApiResponse> {
        self.call_api_with_context_with_request_id_and_mode(
            request_body,
            request_id,
            AcquireMode::FailFastOnCapacity,
            1,
            None,
        )
        .await
    }

    #[allow(dead_code)]
    pub async fn call_api_with_context_with_request_id_fail_fast_and_capacity_weight(
        &self,
        request_body: &str,
        request_id: Option<&str>,
        capacity_weight_units: u32,
    ) -> anyhow::Result<KiroApiResponse> {
        self.call_api_with_context_with_request_id_and_mode(
            request_body,
            request_id,
            AcquireMode::FailFastOnCapacity,
            capacity_weight_units,
            None,
        )
        .await
    }

    #[allow(dead_code)]
    pub async fn call_api_with_context_with_request_id_max_wait(
        &self,
        request_body: &str,
        request_id: Option<&str>,
        max_wait: Duration,
    ) -> anyhow::Result<KiroApiResponse> {
        self.call_api_with_context_with_request_id_and_mode(
            request_body,
            request_id,
            AcquireMode::WaitForCapacityMax(max_wait),
            1,
            None,
        )
        .await
    }

    #[allow(dead_code)]
    pub async fn call_api_with_context_with_request_id_max_wait_and_capacity_weight(
        &self,
        request_body: &str,
        request_id: Option<&str>,
        max_wait: Duration,
        capacity_weight_units: u32,
    ) -> anyhow::Result<KiroApiResponse> {
        self.call_api_with_context_with_request_id_and_mode(
            request_body,
            request_id,
            AcquireMode::WaitForCapacityMax(max_wait),
            capacity_weight_units,
            None,
        )
        .await
    }

    async fn call_api_with_context_with_request_id_and_mode(
        &self,
        request_body: &str,
        request_id: Option<&str>,
        acquire_mode: AcquireMode,
        capacity_weight_units: u32,
        dispatch_model_filter: Option<&str>,
    ) -> anyhow::Result<KiroApiResponse> {
        let result = self
            .call_api_with_retry(
                request_body,
                false,
                request_id,
                acquire_mode,
                capacity_weight_units,
                dispatch_model_filter,
                None,
                false,
                None,
                None,
            )
            .await?;
        Ok(KiroApiResponse {
            response: result.response,
            completion: KiroApiCompletion::new(
                self.token_manager.clone(),
                result.credential_id,
                result.in_flight_lease,
                result.session_id,
                result.model,
                result.sticky_bound,
                result.fallback_from_sticky,
                result.attempts,
                result.started_at,
            ),
        })
    }

    pub(crate) async fn call_api_with_context_with_request_id_and_attempt_budget(
        &self,
        request_body: &str,
        request_id: Option<&str>,
        acquire_mode: AcquireMode,
        capacity_weight_units: u32,
        dispatch_model_filter: Option<&str>,
        inference_attempt_budget: Arc<InferenceAttemptBudget>,
        preserve_external_attempt: bool,
    ) -> anyhow::Result<KiroApiResponse> {
        self.call_api_with_context_with_request_id_and_attempt_budget_max_sends(
            request_body,
            request_id,
            acquire_mode,
            capacity_weight_units,
            dispatch_model_filter,
            inference_attempt_budget,
            preserve_external_attempt,
            None,
        )
        .await
    }

    pub(crate) async fn call_api_with_context_with_request_id_and_thinking_signature_retry<F>(
        &self,
        request_body: &str,
        request_id: Option<&str>,
        acquire_mode: AcquireMode,
        capacity_weight_units: u32,
        dispatch_model_filter: Option<&str>,
        inference_attempt_budget: Arc<InferenceAttemptBudget>,
        preserve_external_attempt: bool,
        max_sends: Option<usize>,
        retry_body_builder: F,
    ) -> anyhow::Result<KiroApiResponse>
    where
        F: FnOnce() -> anyhow::Result<String> + Send,
    {
        let result = self
            .call_api_with_retry(
                request_body,
                false,
                request_id,
                acquire_mode,
                capacity_weight_units,
                dispatch_model_filter,
                Some(inference_attempt_budget.as_ref()),
                preserve_external_attempt,
                max_sends,
                Some(Box::new(retry_body_builder)),
            )
            .await?;
        Ok(KiroApiResponse {
            response: result.response,
            completion: KiroApiCompletion::new(
                self.token_manager.clone(),
                result.credential_id,
                result.in_flight_lease,
                result.session_id,
                result.model,
                result.sticky_bound,
                result.fallback_from_sticky,
                result.attempts,
                result.started_at,
            ),
        })
    }

    pub(crate) async fn call_api_with_context_with_request_id_and_attempt_budget_max_sends(
        &self,
        request_body: &str,
        request_id: Option<&str>,
        acquire_mode: AcquireMode,
        capacity_weight_units: u32,
        dispatch_model_filter: Option<&str>,
        inference_attempt_budget: Arc<InferenceAttemptBudget>,
        preserve_external_attempt: bool,
        max_sends: Option<usize>,
    ) -> anyhow::Result<KiroApiResponse> {
        let result = self
            .call_api_with_retry(
                request_body,
                false,
                request_id,
                acquire_mode,
                capacity_weight_units,
                dispatch_model_filter,
                Some(inference_attempt_budget.as_ref()),
                preserve_external_attempt,
                max_sends,
                None,
            )
            .await?;
        Ok(KiroApiResponse {
            response: result.response,
            completion: KiroApiCompletion::new(
                self.token_manager.clone(),
                result.credential_id,
                result.in_flight_lease,
                result.session_id,
                result.model,
                result.sticky_bound,
                result.fallback_from_sticky,
                result.attempts,
                result.started_at,
            ),
        })
    }

    /// 使用指定凭据发送一次非流式 API 请求。
    ///
    /// Admin 测试账号连通性时使用；不参与负载均衡、不做凭据 fallback，
    /// 失败也不累计禁用计数，避免手动测试改变调度状态。
    pub async fn call_api_with_credential(
        &self,
        credential_id: u64,
        request_body: &str,
    ) -> anyhow::Result<KiroApiResponse> {
        let request_kiro_version = self.token_manager.runtime_config().effective_kiro_version();
        let ctx = self
            .token_manager
            .acquire_context_for_credential_with_version(credential_id, Some(&request_kiro_version))
            .await?;
        let credential_label = self.credential_log_label(ctx.id);
        let credential_context = format!("账号 {}", credential_label);
        self.call_api_with_single_context(
            ctx,
            request_body,
            credential_label,
            credential_context,
            request_kiro_version,
        )
        .await
    }

    /// 丢弃已存的 profileArn 并重新查询，用于已存值本身有误的情况（组织账号被误标为 Builder ID、
    /// profile 被重建、外部工具导出的 ARN 已失效）。只处理 IdC 与 External IdP；返回查询后的值。
    pub async fn rediscover_profile_arn_for_credential(
        &self,
        credential_id: u64,
    ) -> anyhow::Result<Option<String>> {
        let mut config = self
            .token_manager
            .runtime_config_snapshot()
            .as_ref()
            .clone();
        config.snapshot_kiro_version_for_request();
        let request_kiro_version = config.effective_kiro_version();
        let mut ctx = self
            .token_manager
            .acquire_context_for_credential_with_version(credential_id, Some(&request_kiro_version))
            .await?;
        if ctx.credentials.is_api_key_credential()
            || !(ctx.credentials.is_idc_refresh_credential()
                || is_external_idp_credentials(&ctx.credentials))
        {
            anyhow::bail!("只有 IdC 与 External IdP 账号需要重新识别 profileArn");
        }
        let machine_id = machine_id::generate_from_credentials(&ctx.credentials, &config);
        self.clear_profile_arn_discovery_state(&ctx, &config, &machine_id);
        ctx.credentials.profile_arn = None;
        let discovered = self
            .fetch_enterprise_profile_arn_for_context(&ctx, &config, &machine_id, None)
            .await?;
        // 查询失败会在上面返回错误，原值保持不变；只有拿到明确结果才覆盖。
        if let Some(profile_arn) = discovered.as_ref() {
            self.token_manager
                .update_credential_profile_arn_deferred(credential_id, Some(profile_arn.clone()))?;
        }
        Ok(discovered)
    }

    /// 账号缺少 profileArn 时立即查询并写回（导入后、额度查询前调用）。
    ///
    /// 与请求前的自动补全共用同一套单飞与退避；Builder ID 的 403 会把占位 ARN 存为标记。
    pub async fn ensure_profile_arn_for_credential(
        &self,
        credential_id: u64,
    ) -> anyhow::Result<()> {
        let mut config = self
            .token_manager
            .runtime_config_snapshot()
            .as_ref()
            .clone();
        config.snapshot_kiro_version_for_request();
        let request_kiro_version = config.effective_kiro_version();
        let mut ctx = self
            .token_manager
            .acquire_context_for_credential_with_version(credential_id, Some(&request_kiro_version))
            .await?;
        if !profile_arn_discovery_applies(&ctx.credentials) {
            return Ok(());
        }
        let machine_id = machine_id::generate_from_credentials(&ctx.credentials, &config);
        self.ensure_profile_arn_for_context(&mut ctx, &config, &machine_id, None)
            .await;
        Ok(())
    }

    /// Import already refreshed the credential. Refreshing it twice may rotate
    /// the refresh token again before the first database write.
    pub(crate) async fn list_available_models_before_insert(
        &self,
        credentials: KiroCredentials,
    ) -> anyhow::Result<Vec<KiroAvailableModel>> {
        let version = self.token_manager.runtime_config().effective_kiro_version();
        let ctx = self.token_manager.detached_call_context(credentials)?;
        self.list_available_models_for_context(ctx, &version).await
    }

    /// 使用外部临时凭据同步可用模型列表。
    ///
    /// 该方法不把凭据写入调度池，适合 Admin 新增 / 导入 API Key 时先做能力发现，
    /// 然后再把发现结果写回 supportedModels。
    pub async fn list_available_models_for_external_credentials(
        &self,
        credentials: KiroCredentials,
    ) -> anyhow::Result<Vec<KiroAvailableModel>> {
        let request_kiro_version = self.token_manager.runtime_config().effective_kiro_version();
        let ctx = self
            .token_manager
            .acquire_context_for_external_credentials_with_version(
                credentials,
                Some(&request_kiro_version),
            )
            .await?;
        self.list_available_models_for_context(ctx, &request_kiro_version)
            .await
    }

    /// Calls the API once for a credential outside the pool (an inventory account) with a
    /// context the caller built: no scheduling slot, nothing recorded against a pool account.
    pub(crate) async fn call_api_with_detached_context(
        &self,
        ctx: CallContext,
        request_body: &str,
        credential_label: String,
    ) -> anyhow::Result<KiroApiResponse> {
        let request_kiro_version = self.token_manager.runtime_config().effective_kiro_version();
        let credential_context = format!("库存账号 {}", credential_label);
        self.call_api_with_single_context(
            ctx,
            request_body,
            credential_label,
            credential_context,
            request_kiro_version,
        )
        .await
    }

    async fn call_api_with_single_context(
        &self,
        mut ctx: CallContext,
        request_body: &str,
        credential_label: String,
        credential_context: String,
        request_kiro_version: String,
    ) -> anyhow::Result<KiroApiResponse> {
        ctx.mark_in_flight_kind(InFlightKind::Test);
        let started_at = Instant::now();

        let mut config = self
            .token_manager
            .runtime_config_snapshot()
            .as_ref()
            .clone();
        config.pin_kiro_version_for_request(request_kiro_version);
        let machine_id = machine_id::generate_from_credentials(&ctx.credentials, &config);
        self.ensure_profile_arn_for_context(&mut ctx, &config, &machine_id, None)
            .await;
        let endpoint = self.endpoint_for(&ctx.credentials).map_err(|e| {
            anyhow::anyhow!(
                "非流式 API 凭据 endpoint 解析失败（{}）: {}",
                credential_context,
                e
            )
        })?;

        let rctx = RequestContext {
            credentials: &ctx.credentials,
            token: &ctx.token,
            machine_id: &machine_id,
            config: &config,
            // 辅助通道（models / profile 发现）不参与 region 轮换。
            region_override: None,
        };

        let url = endpoint.api_url(&rctx);
        let body = crate::http_client::maybe_compress_json_whitespace(
            endpoint.transform_api_body(request_body, &rctx),
            config.compression.enabled && config.compression.whitespace_compression,
        );
        let body_weight = kiro_payload_weight(&body);
        if should_log_upstream_body_size_at_info(body_weight, &config) {
            tracing::info!(
                endpoint = endpoint.name(),
                credential_id = ctx.id,
                credential_label = %credential_label,
                upstream_body_bytes = body.len(),
                upstream_body_weight = body_weight,
                upstream_body_weight_limit = config.payload_guard_kiro_max_weight,
                pre_endpoint_body_bytes = request_body.len(),
                compression_enabled = config.compression.enabled
                    && config.compression.whitespace_compression,
                "Kiro upstream request body size"
            );
        } else {
            tracing::debug!(
                endpoint = endpoint.name(),
                credential_id = ctx.id,
                credential_label = %credential_label,
                upstream_body_bytes = body.len(),
                upstream_body_weight = body_weight,
                upstream_body_weight_limit = config.payload_guard_kiro_max_weight,
                pre_endpoint_body_bytes = request_body.len(),
                compression_enabled = config.compression.enabled
                    && config.compression.whitespace_compression,
                "Kiro upstream request body size"
            );
        }
        let base = self
            .client_for(&ctx.credentials)
            .map_err(|e| {
                anyhow::anyhow!(
                    "非流式 API 创建 HTTP client 失败（{}）: {}",
                    credential_context,
                    e
                )
            })?
            .post(&url)
            .body(body)
            .header("content-type", endpoint.content_type())
            .header("Connection", "close");
        let request = endpoint.decorate_api(base, &rctx);

        apply_account_protection_request_jitter(&config).await;
        let response =
            send_with_response_header_timeout(request, config.kiro_upstream_response_timeout_secs)
                .await
                .map_err(|e| {
                    anyhow::anyhow!("非流式 API 请求发送失败（{}）: {}", credential_context, e)
                })?;
        let status = response.status();
        if status.is_success() {
            return Ok(KiroApiResponse {
                response,
                completion: KiroApiCompletion::new(
                    self.token_manager.clone(),
                    ctx.id,
                    ctx.take_in_flight_lease(),
                    None,
                    None,
                    false,
                    false,
                    Vec::new(),
                    started_at,
                ),
            });
        }

        let content_kind = Self::upstream_content_kind(&response);
        let retry_after = Self::retry_after_duration(response.headers());
        let message = match Self::read_upstream_body_strict(
            response,
            config.kiro_upstream_response_timeout_secs,
            PROVIDER_DIAGNOSTIC_BODY_MAX_BYTES,
        )
        .await
        {
            Ok(body) => Self::api_failure_diagnostic(
                Self::classify_http_status_failure(status),
                status,
                Some(body.bytes),
                retry_after,
                Some(content_kind),
                None,
            ),
            Err(failure) => Self::api_failure_diagnostic(
                failure.kind,
                status,
                failure.body_bytes,
                retry_after,
                Some(content_kind),
                None,
            ),
        };
        anyhow::bail!("non_stream credential test failed: {}", message);
    }

    /// 从 Kiro 上游同步可用模型列表。
    ///
    /// 该方法只用于后台模型能力同步：失败会返回给调用方记录状态，不会写入调度失败、
    /// 不会禁用凭据，也不会占用请求并发槽。由于同步会真实调用 Kiro 上游，
    /// 这里只自动使用未禁用凭据，避免后台任务绕过用户手动禁用。
    pub async fn list_available_models(&self) -> anyhow::Result<KiroAvailableModelCatalog> {
        let _run_guard = ModelDiscoveryRunGuard::acquire(&self.model_discovery_in_progress)?;
        let request_kiro_version = self.token_manager.runtime_config().effective_kiro_version();
        let mut send_budget = ModelDiscoverySendBudget::new();
        let cohorts = self.token_manager.local_model_capability_cohorts();
        let cohort_count = cohorts.len();
        if cohort_count == 0 {
            anyhow::bail!("没有健康且可用于同步模型能力的账号");
        }
        let discovery_round = self.model_discovery_round.fetch_add(1, Ordering::AcqRel) as usize;
        // One representative per cohort is the only way a contract covering every cohort can be
        // established; anything above the HTTP budget would starve pagination, so the sampling
        // ceiling scales with the cohort count but stays below the round's send budget.
        let attempt_cap = cohort_count.clamp(
            MODEL_DISCOVERY_MAX_CREDENTIAL_ATTEMPTS,
            MODEL_DISCOVERY_MAX_HTTP_SENDS.saturating_sub(4),
        );
        let mut samples = Vec::<(usize, u64)>::new();
        for (cohort_index, cohort) in cohorts.iter().enumerate().take(attempt_cap) {
            if !cohort.credential_ids.is_empty() {
                let index =
                    discovery_round.wrapping_add(cohort_index) % cohort.credential_ids.len();
                samples.push((cohort_index, cohort.credential_ids[index]));
            }
        }
        // When there are few cohorts, spend at most one remaining attempt per cohort on a second
        // rotating representative. This detects same-class account drift over repeated syncs
        // without scaling auxiliary RPM with account count.
        let mut secondary_depth = 1usize;
        while samples.len() < attempt_cap {
            let mut added = false;
            for offset in 0..cohort_count {
                if samples.len() >= attempt_cap {
                    break;
                }
                let cohort_index = discovery_round.wrapping_add(offset) % cohort_count;
                let cohort = &cohorts[cohort_index];
                if cohort.credential_ids.len() <= secondary_depth {
                    continue;
                }
                let index = discovery_round
                    .wrapping_add(cohort_index)
                    .wrapping_add(secondary_depth)
                    % cohort.credential_ids.len();
                let id = cohort.credential_ids[index];
                if !samples.iter().any(|(_, sampled_id)| *sampled_id == id) {
                    samples.push((cohort_index, id));
                    added = true;
                }
            }
            if !added {
                break;
            }
            secondary_depth = secondary_depth.saturating_add(1);
        }
        let attempt_limit = samples.len();
        let mut last_error: Option<anyhow::Error> = None;
        let mut attempted = 0usize;
        let mut successful_catalogs = Vec::new();
        let mut successful_cohorts = HashSet::new();

        for (cohort_index, id) in samples {
            attempted += 1;
            let ctx = match self
                .token_manager
                .acquire_context_for_credential_with_version(id, Some(&request_kiro_version))
                .await
            {
                Ok(ctx) => ctx,
                Err(err) => {
                    last_error = Some(anyhow::anyhow!("账号 #{} 获取 token 失败: {}", id, err));
                    continue;
                }
            };
            let ctx_id = ctx.id;
            match self
                .list_available_models_for_context_with_budget(
                    ctx,
                    &request_kiro_version,
                    &mut send_budget,
                )
                .await
            {
                Ok(models) if !models.is_empty() => {
                    successful_cohorts.insert(cohort_index);
                    successful_catalogs.push(models);
                }
                Ok(_) => {
                    last_error = Some(anyhow::anyhow!("账号 #{} 返回空模型列表", id));
                }
                Err(err) => {
                    let label = self.credential_log_label(ctx_id);
                    tracing::warn!(
                        credential_id = ctx_id,
                        credential_label = %label,
                        "同步 Kiro 模型能力失败: {}",
                        err
                    );
                    last_error = Some(err);
                }
            }
        }

        if !successful_catalogs.is_empty() {
            let successful_cohort_count = successful_cohorts.len();
            // A contract is complete when every cohort the round could sample reported. The
            // previous form also demanded `cohort_count <= 4`, which made any pool with more than
            // four cohorts permanently "partially observed" and forced native reasoning to fail
            // closed forever.
            let complete = successful_cohort_count == cohort_count;
            if !complete {
                tracing::warn!(
                    attempted,
                    successful_cohort_count,
                    cohort_count,
                    attempt_limit,
                    "Kiro model capability cohorts were only partially observed; native reasoning will fail closed"
                );
            }
            return Ok(KiroAvailableModelCatalog {
                models: merge_model_discovery_catalogs(successful_catalogs, complete),
                capability_cohort_keys: cohorts.iter().map(|cohort| cohort.key.clone()).collect(),
                successful_cohort_count,
                cohort_count,
                complete,
            });
        }

        let last_error = last_error
            .map(|error| error.to_string())
            .unwrap_or_else(|| "模型目录为空".to_string());
        tracing::warn!(
            attempted,
            cohort_count,
            attempt_limit,
            "Kiro model discovery exhausted its bounded auxiliary credential attempts"
        );
        Err(anyhow::anyhow!(
            "Kiro model discovery failed after {attempted}/{cohort_count} capability cohorts (limit {attempt_limit}): {last_error}"
        ))
    }

    /// 账号启用、新增或订阅变化导致 cohort 改变时提前醒来，最多等 `max_wait`。
    pub(crate) async fn wait_model_capability_cohort_change(&self, max_wait: Duration) {
        self.token_manager
            .wait_model_capability_cohort_change(max_wait)
            .await;
    }

    pub(crate) fn model_capability_cohort_keys(
        &self,
    ) -> Arc<Vec<crate::kiro::model::available_models::KiroModelCapabilityCohortKey>> {
        self.token_manager.local_model_capability_cohort_keys()
    }

    pub(crate) fn model_capability_cohort_keys_for_credentials(
        &self,
        credential_ids: &[u64],
    ) -> Vec<crate::kiro::model::available_models::KiroModelCapabilityCohortKey> {
        self.token_manager
            .model_capability_cohort_keys_for_credentials(credential_ids)
    }

    /// Tiers whose model list is fetched automatically the first time one of their accounts is
    /// seen, by a call or by a subscription change. Every other tier is listed by hand.
    const AUTO_LISTED_TIERS: &'static [&'static str] = &["free"];

    /// The first call dispatched to an account of an auto-listed tier without a list fetches the
    /// list once, in the background, from that account.
    fn ensure_tier_model_list(&self, ctx: &CallContext) {
        self.ensure_tier_model_list_for(ctx.id, ctx.credentials.subscription_tier());
    }

    /// Fetches the tier list from credential `id` when `tier` is auto-listed and has no list yet.
    /// The stored list then restricts every account of that tier through the normal model check.
    fn ensure_tier_model_list_for(&self, id: u64, tier: &'static str) {
        if !Self::AUTO_LISTED_TIERS.contains(&tier) {
            return;
        }
        if self
            .token_manager
            .runtime_config()
            .subscription_model_lists
            .get(tier)
            .is_some_and(|list| !list.models.is_empty())
        {
            self.tier_list_fetches.lock().remove(tier);
            return;
        }
        let Some(provider) = self.self_handle() else {
            return;
        };
        {
            let now = Instant::now();
            let mut fetches = provider.tier_list_fetches.lock();
            let state = fetches.entry(tier).or_default();
            if state.in_flight
                || state
                    .retry_after
                    .is_some_and(|retry_after| retry_after > now)
            {
                return;
            }
            state.in_flight = true;
        }
        tokio::spawn(async move {
            let succeeded = provider.auto_fetch_subscription_model_list(id, tier).await;
            let mut fetches = provider.tier_list_fetches.lock();
            if succeeded {
                fetches.remove(tier);
            } else {
                let state = fetches.entry(tier).or_default();
                state.in_flight = false;
                state.retry_after = Some(Instant::now() + TIER_MODEL_LIST_FETCH_FAILURE_COOLDOWN);
            }
        });
    }

    /// Hooks subscription changes: an account that moved to an auto-listed tier without a list
    /// fetches it. Called once at startup.
    fn watch_subscription_changes(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        self.token_manager
            .set_subscription_tier_observer(Box::new(move |id, tier| {
                if tokio::runtime::Handle::try_current().is_err() {
                    return;
                }
                if let Some(provider) = weak.upgrade() {
                    provider.ensure_tier_model_list_for(id, tier);
                }
            }));
    }

    /// Refreshes the rejecting account's info in the background. A changed subscription goes
    /// through [`Self::watch_subscription_changes`].
    fn refresh_account_after_model_rejection(&self, id: u64, model: Option<&str>) {
        // A 400/404 can be account-specific (for example, a subscription that
        // lost Claude access). Reuse the bounded model-catalog review path;
        // never disable from the rejection text alone.
        if is_claude_model_request(model) {
            self.token_manager.request_model_access_review(id);
        }
        if let Some(provider) = self.self_handle() {
            provider
                .token_manager
                .spawn_model_rejection_account_refresh(id);
        }
    }

    /// Fetches the model list of `tier` from credential `id` and stores it unless the tier got a
    /// list in the meantime. Failed and empty fetches remain retryable after a cooldown.
    pub(crate) async fn auto_fetch_subscription_model_list(
        &self,
        id: u64,
        tier: &'static str,
    ) -> bool {
        let discovered = match self.list_available_models_for_credential(id).await {
            Ok(models) => models,
            Err(error) => {
                tracing::warn!(
                    credential_id = id,
                    tier,
                    "自动获取订阅等级模型列表失败: {}",
                    error
                );
                return false;
            }
        };
        let metadata = discovered
            .iter()
            .map(|model| {
                (
                    crate::model::model_identity::canonical_model_id(&model.model_id),
                    crate::model::config::SubscriptionModelMetadata::from_kiro(model),
                )
            })
            .collect();
        let models = normalize_supported_models(discovered.into_iter().map(|model| model.model_id));
        if models.is_empty() {
            tracing::warn!(
                credential_id = id,
                tier,
                "自动获取订阅等级模型列表返回空列表，未保存"
            );
            return false;
        }
        let count = models.len();
        let list = crate::model::config::SubscriptionModelList {
            models,
            source: "auto".to_string(),
            updated_at: Some(chrono::Utc::now().to_rfc3339()),
            source_credential_id: Some(id),
            metadata,
        };
        match self
            .token_manager
            .set_subscription_model_list(tier, list, true)
        {
            Ok(true) => tracing::info!(
                credential_id = id,
                tier,
                count,
                "已自动保存订阅等级模型列表"
            ),
            Ok(false) => return true,
            Err(error) => {
                tracing::warn!(tier, "保存订阅等级模型列表失败: {}", error);
                return false;
            }
        }
        true
    }

    fn spawn_model_access_review(
        self: &Arc<Self>,
        review: crate::kiro::token_manager::ModelAccessReview,
    ) {
        if tokio::runtime::Handle::try_current().is_err() {
            return;
        }
        let config = self
            .token_manager
            .runtime_config_snapshot()
            .refusal_protection
            .clone()
            .normalized();
        if !config.model_discovery_enabled {
            return;
        }
        let Some(id) = review.credential.id else {
            return;
        };
        let Some(redis) = self.token_manager.refusal_discovery_redis() else {
            return;
        };
        let Ok(permit) = self.model_access_review_slots.clone().try_acquire_owned() else {
            return;
        };
        let review_started = Instant::now();
        {
            let now = review_started;
            let mut reviews = self.model_access_reviews.lock();
            reviews.retain(|_, started| {
                now.duration_since(*started)
                    < Duration::from_secs(config.discovery_min_interval_seconds)
            });
            if reviews.contains_key(&id) || reviews.len() >= 4_096 {
                return;
            }
            reviews.insert(id, now);
        }
        let provider = Arc::clone(self);
        tokio::spawn(async move {
            let _permit = permit;
            let claim = format!("model_access_review:{id}");
            let account_token = uuid::Uuid::new_v4().to_string();
            let claimed = tokio::time::timeout(
                Duration::from_secs(2),
                redis.set_nx_ex(
                    &claim,
                    &account_token,
                    config.discovery_min_interval_seconds as usize,
                ),
            )
            .await;
            if !matches!(claimed, Ok(Ok(true))) {
                return;
            }
            let token = uuid::Uuid::new_v4().to_string();
            let ttl = config.discovery_timeout_seconds.saturating_add(3) as usize;
            let global_admission = tokio::time::timeout(Duration::from_secs(2), async {
                if !redis
                    .set_nx_ex("model_access_review:rate", &token, 2)
                    .await?
                {
                    return Ok::<_, anyhow::Error>(None);
                }
                for slot in 0..2 {
                    let key = format!("model_access_review:slot:{slot}");
                    if redis.set_nx_ex(&key, &token, ttl).await? {
                        return Ok(Some(key));
                    }
                }
                Ok(None)
            })
            .await;
            let Ok(Ok(Some(slot))) = global_admission else {
                // No model request was admitted. Release only claims owned by this attempt,
                // otherwise a full global gate would suppress an account's first review.
                let released = tokio::time::timeout(Duration::from_secs(2), async {
                    let released = redis.release_lock(&claim, &account_token).await?;
                    let _ = redis
                        .release_lock("model_access_review:rate", &token)
                        .await?;
                    Ok::<_, anyhow::Error>(released)
                })
                .await;
                if matches!(released, Ok(Ok(_))) {
                    let mut reviews = provider.model_access_reviews.lock();
                    if reviews.get(&id) == Some(&review_started) {
                        reviews.remove(&id);
                    }
                }
                return;
            };
            let result = tokio::time::timeout(
                Duration::from_secs(config.discovery_timeout_seconds),
                provider.list_available_models_for_credential(id),
            )
            .await;
            let _ = tokio::time::timeout(Duration::from_secs(2), redis.release_lock(slot, &token))
                .await;
            match result {
                Ok(Ok(models)) => {
                    let model_count = models.len();
                    let model_ids = models.into_iter().map(|model| model.model_id).collect();
                    let applied = tokio::time::timeout(
                        Duration::from_secs(10),
                        provider
                            .token_manager
                            .apply_model_access_review(review, model_ids),
                    )
                    .await;
                    match applied {
                        Ok(Ok(true)) => tracing::debug!(
                            credential_id = id,
                            model_count,
                            "model access review completed"
                        ),
                        Ok(Ok(false)) => tracing::debug!(
                            credential_id = id,
                            model_count,
                            outcome = "stale_or_unavailable",
                            "model access review result was not applied"
                        ),
                        Ok(Err(error)) => tracing::warn!(
                            credential_id = id,
                            model_count,
                            failure_stage = "apply",
                            error_class = model_access_review_error_class(&error),
                            "model access review application failed; committed state may require reconciliation"
                        ),
                        Err(_) => tracing::warn!(
                            credential_id = id,
                            model_count,
                            failure_stage = "apply",
                            outcome = "timeout",
                            "model access review application timed out; account state may require reconciliation"
                        ),
                    }
                }
                Ok(Err(error)) => tracing::warn!(
                    credential_id = id,
                    failure_stage = "catalog_query",
                    error_class = model_access_review_error_class(&error),
                    "model access review catalog query failed; account state was left unchanged"
                ),
                Err(_) => tracing::warn!(
                    credential_id = id,
                    failure_stage = "catalog_query",
                    outcome = "timeout",
                    "model access review catalog query timed out; account state was left unchanged"
                ),
            }
        });
    }

    /// 使用指定凭据同步 Kiro 可用模型列表。
    ///
    /// 该方法会真实调用上游模型列表接口，但不占用普通请求并发槽。
    pub async fn list_available_models_for_credential(
        &self,
        id: u64,
    ) -> anyhow::Result<Vec<KiroAvailableModel>> {
        let request_kiro_version = self.token_manager.runtime_config().effective_kiro_version();
        let ctx = self
            .token_manager
            .acquire_context_for_credential_with_version(id, Some(&request_kiro_version))
            .await
            .map_err(|err| anyhow::anyhow!("账号 #{} 获取 token 失败: {}", id, err))?;
        self.list_available_models_for_context(ctx, &request_kiro_version)
            .await
    }

    async fn list_available_models_for_context(
        &self,
        ctx: CallContext,
        request_kiro_version: &str,
    ) -> anyhow::Result<Vec<KiroAvailableModel>> {
        let mut send_budget = ModelDiscoverySendBudget::new();
        self.list_available_models_for_context_with_budget(
            ctx,
            request_kiro_version,
            &mut send_budget,
        )
        .await
    }

    async fn list_available_models_for_context_with_budget(
        &self,
        mut ctx: CallContext,
        request_kiro_version: &str,
        send_budget: &mut ModelDiscoverySendBudget,
    ) -> anyhow::Result<Vec<KiroAvailableModel>> {
        let mut config = self
            .token_manager
            .runtime_config_snapshot()
            .as_ref()
            .clone();
        config.pin_kiro_version_for_request(request_kiro_version.to_string());
        let machine_id = machine_id::generate_from_credentials(&ctx.credentials, &config);
        self.ensure_profile_arn_for_context(&mut ctx, &config, &machine_id, None)
            .await;
        let auxiliary_controller = self.token_manager.auxiliary_concurrency_controller();
        let _auxiliary_permit =
            auxiliary_controller.try_acquire(AuxiliaryConcurrencyKind::ModelDiscovery)?;
        let endpoints =
            self.endpoint_candidates_for(&ctx.credentials, &config, EndpointOperation::Models)?;
        let regions = auxiliary_region_candidates(
            &config,
            ctx.credentials.effective_api_region(&config),
            resolve_models_profile_arn(&ctx.credentials, &config).as_deref(),
        );
        let route_candidates = regions
            .into_iter()
            .flat_map(|region| {
                endpoints
                    .iter()
                    .cloned()
                    .map(move |endpoint| (endpoint, region))
            })
            .collect::<Vec<_>>();
        self.list_models_on_routes(&ctx, &config, &machine_id, &route_candidates, send_budget)
            .await
    }

    async fn list_models_on_routes(
        &self,
        ctx: &CallContext,
        config: &Config,
        machine_id: &str,
        route_candidates: &[(Arc<dyn KiroEndpoint>, Option<&str>)],
        send_budget: &mut ModelDiscoverySendBudget,
    ) -> anyhow::Result<Vec<KiroAvailableModel>> {
        let client = self.client_for(&ctx.credentials)?;
        for (route_index, (endpoint, region_override)) in route_candidates.iter().enumerate() {
            let rctx = RequestContext {
                credentials: &ctx.credentials,
                token: &ctx.token,
                machine_id,
                config,
                region_override: *region_override,
            };
            let mut all_models = Vec::new();
            let mut next_token: Option<String> = None;
            let mut seen_next_tokens = HashSet::new();
            let endpoint_failure = loop {
                let url = endpoint.models_url(&rctx, next_token.as_deref());
                let mut request = match endpoint.models_method(&rctx) {
                    Method::GET => client.get(&url),
                    Method::POST => client.post(&url),
                    method => client.request(method, &url),
                };
                if let Some(body) = endpoint.models_body(&rctx, next_token.as_deref()) {
                    request = request
                        .body(serde_json::to_vec(&body)?)
                        .header("content-type", "application/json");
                }
                let request = endpoint.decorate_models(request, &rctx);
                send_budget.reserve()?;
                let send_index = send_budget.consumed.saturating_sub(1);
                capture_upstream_request(
                    None,
                    "models",
                    send_index,
                    ctx.id,
                    endpoint.name(),
                    rctx.effective_api_region(),
                    config,
                    &request,
                );
                let request = request
                    .build()
                    .map_err(|_| anyhow::anyhow!("ListAvailableModels request_build_error"))?;
                let response = match execute_with_response_header_timeout(
                    &client,
                    request,
                    config.kiro_upstream_response_timeout_secs,
                )
                .await
                {
                    Ok(response) => response,
                    Err(error)
                        if route_index + 1 < route_candidates.len()
                            && matches!(&error, HttpSendError::Request(request_error) if request_error.is_connect()) =>
                    {
                        break Some(format!(
                            "ListAvailableModels connection failed on {} / {}",
                            endpoint.name(),
                            rctx.effective_api_region()
                        ));
                    }
                    Err(error) => return Err(error.into()),
                };
                capture_upstream_response(
                    None,
                    "models",
                    send_index,
                    ctx.id,
                    endpoint.name(),
                    rctx.effective_api_region(),
                    config,
                    &response,
                    Duration::ZERO,
                );
                let status = response.status();
                let content_kind = Self::upstream_content_kind(&response);
                let retry_after = Self::retry_after_duration(response.headers());
                let body = Self::read_upstream_body_strict(
                    response,
                    config.kiro_upstream_response_timeout_secs,
                    PROVIDER_AUXILIARY_BODY_MAX_BYTES,
                )
                .await
                .map_err(|failure| {
                    anyhow::anyhow!(Self::api_failure_diagnostic(
                        failure.kind,
                        status,
                        failure.body_bytes,
                        retry_after,
                        Some(content_kind),
                        Some("model_discovery_body"),
                    ))
                })?;
                if !status.is_success() {
                    let diagnostic = Self::api_failure_diagnostic(
                        Self::classify_http_status_failure(status),
                        status,
                        Some(body.bytes),
                        retry_after,
                        Some(content_kind),
                        Some("model_discovery"),
                    );
                    if route_index + 1 < route_candidates.len()
                        && Self::gateway_response_allows_endpoint_fallback(
                            status,
                            &body.text,
                            content_kind,
                        )
                    {
                        break Some(diagnostic);
                    }
                    anyhow::bail!("ListAvailableModels failed: {diagnostic}");
                }
                let parsed = KiroAvailableModelsResponse::parse_complete_page(&body.text).map_err(
                    |error| {
                        let preview = body.text.chars().take(512).collect::<String>();
                        anyhow::anyhow!(
                            "ListAvailableModels protocol_error: {error}; body_preview={preview:?}"
                        )
                    },
                )?;
                if parsed
                    .models
                    .iter()
                    .any(|model| model.model_id.trim().is_empty())
                {
                    anyhow::bail!("ListAvailableModels protocol_error: modelId is empty");
                }
                if all_models.len().saturating_add(parsed.models.len()) > 2048 {
                    anyhow::bail!(
                        "ListAvailableModels protocol_error: catalog size limit exceeded"
                    );
                }
                all_models.extend(parsed.models);
                preserve_explicit_default_claude_model(&mut all_models, parsed.default_model);
                next_token = parsed
                    .next_token
                    .map(|token| token.trim().to_string())
                    .filter(|token| !token.is_empty());
                let Some(token) = next_token.as_ref() else {
                    return Ok(all_models);
                };
                if !seen_next_tokens.insert(token.clone()) {
                    anyhow::bail!("ListAvailableModels protocol_error: repeated pagination token");
                }
            };
            tracing::warn!(
                credential_id = ctx.id,
                endpoint = endpoint.name(),
                region = rctx.effective_api_region(),
                next_endpoint = route_candidates[route_index + 1].0.name(),
                next_region = route_candidates[route_index + 1]
                    .1
                    .unwrap_or(ctx.credentials.effective_api_region(config)),
                "ListAvailableModels route failed; retrying the complete catalog on the next endpoint/Region: {endpoint_failure:?}"
            );
        }

        anyhow::bail!("ListAvailableModels endpoint candidates exhausted")
    }

    /// 发送流式 API 请求
    #[allow(dead_code)]
    pub async fn call_api_stream(&self, request_body: &str) -> anyhow::Result<KiroStreamResponse> {
        self.call_api_stream_with_request_id(request_body, None)
            .await
    }

    pub async fn call_api_stream_with_request_id(
        &self,
        request_body: &str,
        request_id: Option<&str>,
    ) -> anyhow::Result<KiroStreamResponse> {
        self.call_api_stream_with_request_id_and_capacity_weight(request_body, request_id, 1)
            .await
    }

    pub async fn call_api_stream_with_request_id_and_capacity_weight(
        &self,
        request_body: &str,
        request_id: Option<&str>,
        capacity_weight_units: u32,
    ) -> anyhow::Result<KiroStreamResponse> {
        self.call_api_stream_with_request_id_and_mode(
            request_body,
            request_id,
            AcquireMode::WaitForCapacity,
            capacity_weight_units,
            None,
        )
        .await
    }

    #[allow(dead_code)]
    pub async fn call_api_stream_with_request_id_fail_fast(
        &self,
        request_body: &str,
        request_id: Option<&str>,
    ) -> anyhow::Result<KiroStreamResponse> {
        self.call_api_stream_with_request_id_and_mode(
            request_body,
            request_id,
            AcquireMode::FailFastOnCapacity,
            1,
            None,
        )
        .await
    }

    #[allow(dead_code)]
    pub async fn call_api_stream_with_request_id_fail_fast_and_capacity_weight(
        &self,
        request_body: &str,
        request_id: Option<&str>,
        capacity_weight_units: u32,
    ) -> anyhow::Result<KiroStreamResponse> {
        self.call_api_stream_with_request_id_and_mode(
            request_body,
            request_id,
            AcquireMode::FailFastOnCapacity,
            capacity_weight_units,
            None,
        )
        .await
    }

    #[allow(dead_code)]
    pub async fn call_api_stream_with_request_id_max_wait(
        &self,
        request_body: &str,
        request_id: Option<&str>,
        max_wait: Duration,
    ) -> anyhow::Result<KiroStreamResponse> {
        self.call_api_stream_with_request_id_and_mode(
            request_body,
            request_id,
            AcquireMode::WaitForCapacityMax(max_wait),
            1,
            None,
        )
        .await
    }

    #[allow(dead_code)]
    pub async fn call_api_stream_with_request_id_max_wait_and_capacity_weight(
        &self,
        request_body: &str,
        request_id: Option<&str>,
        max_wait: Duration,
        capacity_weight_units: u32,
    ) -> anyhow::Result<KiroStreamResponse> {
        self.call_api_stream_with_request_id_and_mode(
            request_body,
            request_id,
            AcquireMode::WaitForCapacityMax(max_wait),
            capacity_weight_units,
            None,
        )
        .await
    }

    async fn call_api_stream_with_request_id_and_mode(
        &self,
        request_body: &str,
        request_id: Option<&str>,
        acquire_mode: AcquireMode,
        capacity_weight_units: u32,
        dispatch_model_filter: Option<&str>,
    ) -> anyhow::Result<KiroStreamResponse> {
        let result = self
            .call_api_with_retry(
                request_body,
                true,
                request_id,
                acquire_mode,
                capacity_weight_units,
                dispatch_model_filter,
                None,
                false,
                None,
                None,
            )
            .await?;
        Ok(KiroStreamResponse {
            response: result.response,
            completion: KiroStreamCompletion::new(
                self.token_manager.clone(),
                result.credential_id,
                result.in_flight_lease,
                result.session_id,
                result.model,
                result.sticky_bound,
                result.fallback_from_sticky,
                result.attempts,
                result.started_at,
            ),
        })
    }

    pub(crate) async fn call_api_stream_with_request_id_and_attempt_budget(
        &self,
        request_body: &str,
        request_id: Option<&str>,
        acquire_mode: AcquireMode,
        capacity_weight_units: u32,
        dispatch_model_filter: Option<&str>,
        inference_attempt_budget: Arc<InferenceAttemptBudget>,
        preserve_external_attempt: bool,
    ) -> anyhow::Result<KiroStreamResponse> {
        self.call_api_stream_with_request_id_and_attempt_budget_max_sends(
            request_body,
            request_id,
            acquire_mode,
            capacity_weight_units,
            dispatch_model_filter,
            inference_attempt_budget,
            preserve_external_attempt,
            None,
        )
        .await
    }

    pub(crate) async fn call_api_stream_with_request_id_and_thinking_signature_retry<F>(
        &self,
        request_body: &str,
        request_id: Option<&str>,
        acquire_mode: AcquireMode,
        capacity_weight_units: u32,
        dispatch_model_filter: Option<&str>,
        inference_attempt_budget: Arc<InferenceAttemptBudget>,
        preserve_external_attempt: bool,
        max_sends: Option<usize>,
        retry_body_builder: F,
    ) -> anyhow::Result<KiroStreamResponse>
    where
        F: FnOnce() -> anyhow::Result<String> + Send,
    {
        let result = self
            .call_api_with_retry(
                request_body,
                true,
                request_id,
                acquire_mode,
                capacity_weight_units,
                dispatch_model_filter,
                Some(inference_attempt_budget.as_ref()),
                preserve_external_attempt,
                max_sends,
                Some(Box::new(retry_body_builder)),
            )
            .await?;
        Ok(KiroStreamResponse {
            response: result.response,
            completion: KiroStreamCompletion::new(
                self.token_manager.clone(),
                result.credential_id,
                result.in_flight_lease,
                result.session_id,
                result.model,
                result.sticky_bound,
                result.fallback_from_sticky,
                result.attempts,
                result.started_at,
            ),
        })
    }

    pub(crate) async fn call_api_stream_with_request_id_and_attempt_budget_max_sends(
        &self,
        request_body: &str,
        request_id: Option<&str>,
        acquire_mode: AcquireMode,
        capacity_weight_units: u32,
        dispatch_model_filter: Option<&str>,
        inference_attempt_budget: Arc<InferenceAttemptBudget>,
        preserve_external_attempt: bool,
        max_sends: Option<usize>,
    ) -> anyhow::Result<KiroStreamResponse> {
        let result = self
            .call_api_with_retry(
                request_body,
                true,
                request_id,
                acquire_mode,
                capacity_weight_units,
                dispatch_model_filter,
                Some(inference_attempt_budget.as_ref()),
                preserve_external_attempt,
                max_sends,
                None,
            )
            .await?;
        Ok(KiroStreamResponse {
            response: result.response,
            completion: KiroStreamCompletion::new(
                self.token_manager.clone(),
                result.credential_id,
                result.in_flight_lease,
                result.session_id,
                result.model,
                result.sticky_bound,
                result.fallback_from_sticky,
                result.attempts,
                result.started_at,
            ),
        })
    }

    /// 发送 MCP API 请求（WebSearch 等工具调用）
    #[cfg(test)]
    pub async fn call_mcp(
        &self,
        request_body: &str,
        inference_attempt_budget: Arc<InferenceAttemptBudget>,
    ) -> anyhow::Result<McpCallResponse> {
        self.call_mcp_with_attribution_sink(
            request_body,
            inference_attempt_budget,
            Arc::new(McpCallAttributionSink::default()),
            None,
        )
        .await
    }

    pub async fn call_mcp_with_attribution_sink(
        &self,
        request_body: &str,
        inference_attempt_budget: Arc<InferenceAttemptBudget>,
        attribution_sink: Arc<McpCallAttributionSink>,
        request_id: Option<&str>,
    ) -> anyhow::Result<McpCallResponse> {
        match self
            .call_mcp_with_retry(
                request_body,
                inference_attempt_budget.as_ref(),
                attribution_sink.clone(),
                request_id,
            )
            .await
        {
            Ok(response) => Ok(response),
            Err(error)
                if error.downcast_ref::<McpCallError>().is_some()
                    || crate::anthropic::pool_screening::PoolScreeningControl::from_error(
                        &error,
                    )
                    .is_some() =>
            {
                Err(error)
            }
            Err(error) => {
                let kind = if local_scheduler_error_kind(&error).is_some() {
                    McpCallFailureKind::Scheduler
                } else if Self::call_failure_kind_from_error(&error).is_some() {
                    McpCallFailureKind::AttemptLimit
                } else {
                    McpCallFailureKind::Upstream
                };
                let attribution = attribution_sink.snapshot();
                Err(Self::mcp_failure_error_with_attribution(
                    kind,
                    error.to_string(),
                    attribution.credential_id,
                    attribution.credential_label,
                    attribution.attempts,
                ))
            }
        }
    }

    pub fn mcp_failure_kind_from_error(error: &anyhow::Error) -> Option<McpCallFailureKind> {
        error.downcast_ref::<McpCallError>().map(|error| error.kind)
    }

    pub fn mcp_attribution_from_error(error: &anyhow::Error) -> McpCallAttribution {
        error
            .downcast_ref::<McpCallError>()
            .map(|error| error.attribution.clone())
            .unwrap_or_default()
    }

    pub(crate) fn mcp_failure_error(
        kind: McpCallFailureKind,
        message: impl Into<String>,
    ) -> anyhow::Error {
        McpCallError {
            kind,
            message: message.into(),
            attribution: McpCallAttribution::default(),
        }
        .into()
    }

    fn mcp_failure_error_with_attribution(
        kind: McpCallFailureKind,
        message: impl Into<String>,
        credential_id: Option<u64>,
        credential_label: Option<String>,
        attempts: Vec<KiroCredentialAttempt>,
    ) -> anyhow::Error {
        McpCallError {
            kind,
            message: message.into(),
            attribution: McpCallAttribution {
                credential_id,
                credential_label,
                attempts,
                selection_failure: None,
            },
        }
        .into()
    }

    fn mcp_failure_error_with_selection_failure(
        kind: McpCallFailureKind,
        message: impl Into<String>,
        selection_failure: SelectionFailureSummary,
    ) -> anyhow::Error {
        McpCallError {
            kind,
            message: message.into(),
            attribution: McpCallAttribution {
                selection_failure: Some(selection_failure),
                ..Default::default()
            },
        }
        .into()
    }

    fn mcp_failure_kind_for_status(status: reqwest::StatusCode) -> McpCallFailureKind {
        match status.as_u16() {
            400 => McpCallFailureKind::InvalidRequest,
            408 => McpCallFailureKind::Timeout,
            429 => McpCallFailureKind::RateLimit,
            _ => McpCallFailureKind::Upstream,
        }
    }

    // 同账号 route 循环共享调用方的预算、归因和尝试记录，拆成结构体只会多一层转发。
    #[allow(clippy::too_many_arguments)]
    async fn send_mcp_with_endpoint_fallback(
        &self,
        request_body: &str,
        request_id: Option<&str>,
        ctx: &CallContext,
        machine_id: &str,
        config: &Config,
        client: &Client,
        routes: &[(Arc<dyn KiroEndpoint>, Option<&'static str>)],
        budget: &InferenceAttemptBudget,
        attribution_sink: &McpCallAttributionSink,
        attempts: &mut Vec<KiroCredentialAttempt>,
        credential_label: &str,
        attempt_started_at: Instant,
    ) -> McpEndpointSendOutcome {
        for (route_index, (endpoint, region_override)) in routes.iter().enumerate() {
            let rctx = RequestContext {
                credentials: &ctx.credentials,
                token: &ctx.token,
                machine_id,
                config,
                region_override: *region_override,
            };
            let url = endpoint.mcp_url(&rctx);
            let body = crate::http_client::maybe_compress_json_whitespace(
                endpoint.transform_mcp_body(request_body, &rctx),
                config.compression.enabled && config.compression.whitespace_compression,
            );
            let base = client
                .post(&url)
                .body(body)
                .header("content-type", endpoint.mcp_content_type())
                .header("Connection", "close");
            let request = endpoint.decorate_mcp(base, &rctx);
            if let Err(error) =
                self.token_manager
                    .validate_selected_dispatch(ctx.id, None, budget.dispatch_route())
            {
                return McpEndpointSendOutcome::SchedulerRevoked(error);
            }
            let physical_attempt = match budget.reserve(InferenceAttemptKind::Mcp, 0) {
                Ok(sequence) => sequence.saturating_sub(1) as usize,
                Err(rejection) => return McpEndpointSendOutcome::BudgetRejected(rejection),
            };
            capture_upstream_request(
                request_id,
                "mcp",
                physical_attempt,
                ctx.id,
                endpoint.name(),
                rctx.effective_api_region(),
                config,
                &request,
            );
            attribution_sink.begin_send(physical_attempt, ctx.id, credential_label);

            let request = match request.build() {
                Ok(request) => request,
                Err(error) => {
                    return McpEndpointSendOutcome::TransportFailure {
                        error: HttpSendError::Request(error),
                        physical_attempt,
                    };
                }
            };
            if let Some(policy) = budget.pool_screening() {
                policy.mark_replay_unsafe();
            }
            let upstream_header_started_at = Instant::now();
            let response = execute_with_response_header_timeout(
                client,
                request,
                config.kiro_upstream_response_timeout_secs,
            )
            .await;
            budget.record_upstream_header_wait(upstream_header_started_at.elapsed());
            let response = match response {
                Ok(response) => response,
                Err(error)
                    if route_index + 1 < routes.len()
                        && matches!(&error, HttpSendError::Request(request_error) if request_error.is_connect()) =>
                {
                    Self::push_mcp_attempt(
                        attribution_sink,
                        attempts,
                        physical_attempt,
                        ctx.id,
                        credential_label,
                        None,
                        "retry",
                        Some("mcp_endpoint_connect_failure"),
                        Some(format!("endpoint={}", endpoint.name())),
                        attempt_started_at,
                        None,
                    );
                    tracing::warn!(
                        credential_id = ctx.id,
                        endpoint = endpoint.name(),
                        next_endpoint = routes[route_index + 1].0.name(),
                        next_region = routes[route_index + 1]
                            .1
                            .unwrap_or(ctx.credentials.effective_api_region(config)),
                        "MCP connection failed before reaching the route; trying the next endpoint/Region"
                    );
                    continue;
                }
                Err(error) => {
                    return McpEndpointSendOutcome::TransportFailure {
                        error,
                        physical_attempt,
                    };
                }
            };

            capture_upstream_response(
                request_id,
                "mcp",
                physical_attempt,
                ctx.id,
                endpoint.name(),
                rctx.effective_api_region(),
                config,
                &response,
                upstream_header_started_at.elapsed(),
            );
            let status = response.status();
            if !status.is_success() && matches!(status.as_u16(), 502 | 504) {
                let content_kind = Self::upstream_content_kind(&response);
                let response_body = response_text_with_limit_and_body_timeout(
                    response,
                    config.kiro_upstream_response_timeout_secs,
                    PROVIDER_DIAGNOSTIC_BODY_MAX_BYTES,
                )
                .await;
                if crate::diagnostics::capture::is_active()
                    && let Ok(body) = &response_body
                {
                    capture_upstream_error_body(
                        request_id,
                        "mcp",
                        physical_attempt,
                        ctx.id,
                        endpoint.name(),
                        rctx.effective_api_region(),
                        config,
                        status,
                        &ApiUpstreamBody {
                            text: body.clone(),
                            bytes: body.len(),
                        },
                    );
                }
                if let (Ok(body), true) = (&response_body, route_index + 1 < routes.len())
                    && Self::gateway_response_allows_endpoint_fallback(status, body, content_kind)
                {
                    Self::push_mcp_attempt(
                        attribution_sink,
                        attempts,
                        physical_attempt,
                        ctx.id,
                        credential_label,
                        Some(status),
                        "retry",
                        Some("mcp_endpoint_gateway_failure"),
                        Some(format!("endpoint={}", endpoint.name())),
                        attempt_started_at,
                        None,
                    );
                    tracing::warn!(
                        credential_id = ctx.id,
                        endpoint = endpoint.name(),
                        next_endpoint = routes[route_index + 1].0.name(),
                        next_region = routes[route_index + 1]
                            .1
                            .unwrap_or(ctx.credentials.effective_api_region(config)),
                        upstream_status = status.as_u16(),
                        response_body_bytes = body.len(),
                        "MCP gateway response classified before endpoint/Region fallback"
                    );
                    continue;
                }
                return McpEndpointSendOutcome::Response {
                    response: None,
                    status,
                    body: Some(response_body),
                    endpoint: endpoint.clone(),
                    region: rctx.effective_api_region().to_string(),
                    physical_attempt,
                };
            }

            return McpEndpointSendOutcome::Response {
                response: Some(response),
                status,
                body: None,
                endpoint: endpoint.clone(),
                region: rctx.effective_api_region().to_string(),
                physical_attempt,
            };
        }

        unreachable!("endpoint candidate list always includes the primary endpoint")
    }

    /// 内部方法：带重试逻辑的 MCP API 调用
    async fn call_mcp_with_retry(
        &self,
        request_body: &str,
        inference_attempt_budget: &InferenceAttemptBudget,
        attribution_sink: Arc<McpCallAttributionSink>,
        request_id: Option<&str>,
    ) -> anyhow::Result<McpCallResponse> {
        inference_attempt_budget.begin_retry_dispatch();
        let mut request_config = inference_attempt_budget
            .provider_config()
            .map(|config| (*config).clone())
            .unwrap_or_else(|| self.token_manager.runtime_config());
        request_config.snapshot_kiro_version_for_request();
        let request_kiro_version = request_config.effective_kiro_version();
        let total_credentials = self.token_manager.total_count();
        let max_retries = Self::max_retry_attempts(total_credentials, &request_config)
            .min(inference_attempt_budget.available_attempts(0) as usize);
        if max_retries == 0 {
            let snapshot = inference_attempt_budget.snapshot();
            let rejection = if inference_attempt_budget.policy_stopped() {
                InferenceAttemptRejection::PolicyBlocked
            } else if snapshot.downstream_committed {
                InferenceAttemptRejection::DownstreamCommitted
            } else {
                InferenceAttemptRejection::Exhausted
            };
            return Err(Self::inference_attempt_rejected_error(rejection, &[]));
        }
        let mut last_error: Option<anyhow::Error> = None;
        let mut last_credential_id = None;
        let mut last_credential_label = None;
        let mut attempts = Vec::new();
        let mut automatic_recovery_attempted: HashSet<u64> = HashSet::new();
        let mut automatic_recovery_allowed = true;
        let mut excluded_ids: HashSet<u64> =
            self.route_excluded_credential_ids(Some(inference_attempt_budget));
        let auxiliary_attempt_budget = inference_attempt_budget.auxiliary_budget();

        let mut next_attempt = 0usize;
        let mut revoked_selections = 0usize;
        let mut last_scheduler_revocation = None;
        while next_attempt < max_retries {
            inference_attempt_budget.begin_retry_dispatch();
            let attempt = next_attempt;
            next_attempt += 1;
            // MCP 调用（WebSearch 等工具）不涉及模型选择，无需按模型过滤凭据
            let acquire_started_at = Instant::now();
            let acquire_result = self
                .token_manager
                .acquire_context_for_dispatch_with_version_and_cooldown_budget(
                    None,
                    None,
                    &excluded_ids,
                    AcquireMode::WaitForCapacity,
                    if attempt > 0 {
                        DispatchAdmission::Retry
                    } else {
                        DispatchAdmission::New
                    },
                    1,
                    Some(auxiliary_attempt_budget.clone()),
                    Some(&request_kiro_version),
                    inference_attempt_budget.dispatch_deadline(),
                    inference_attempt_budget.dispatch_route(),
                )
                .await;
            inference_attempt_budget
                .record_credential_dispatch_elapsed(acquire_started_at.elapsed());
            let mut ctx = match acquire_result {
                Ok(c) => c,
                Err(e) => {
                    if last_error.is_none() {
                        let error_message = e.to_string();
                        let failure_kind = Self::auxiliary_mcp_failure_kind(&e)
                            .unwrap_or(McpCallFailureKind::Scheduler);
                        let selection_failure =
                            self.token_manager.selection_failure_summary_for_route(
                                request_id.unwrap_or("mcp"),
                                "mcp",
                                None,
                                &e,
                                inference_attempt_budget.dispatch_route(),
                            );
                        return Err(Self::mcp_failure_error_with_selection_failure(
                            failure_kind,
                            format!("MCP 获取凭据失败: {error_message}"),
                            selection_failure,
                        ));
                    } else {
                        tracing::warn!(
                            error = %e,
                            "MCP 获取凭据失败，但保留之前的上游错误"
                        );
                    }
                    break;
                }
            };
            inference_attempt_budget
                .gate_pool(crate::anthropic::pool_screening::PoolSide::Local)
                .await?;
            #[cfg(test)]
            self.token_manager
                .wait_test_selected_dispatch_barrier()
                .await;
            ctx.mark_in_flight_kind(InFlightKind::Mcp);
            let credential_label = self.credential_log_label(ctx.id);
            let credential_context = format!("账号 {}", credential_label);
            let attempt_started_at = Instant::now();
            last_credential_id = Some(ctx.id);
            last_credential_label = Some(credential_label.clone());

            let mut config = request_config.clone();
            config.pin_kiro_version_for_request(request_kiro_version.clone());
            let machine_id = machine_id::generate_from_credentials(&ctx.credentials, &config);
            self.ensure_profile_arn_for_context(
                &mut ctx,
                &config,
                &machine_id,
                Some(auxiliary_attempt_budget.as_ref()),
            )
            .await;

            let endpoints = match self.endpoint_candidates_for(
                &ctx.credentials,
                &config,
                EndpointOperation::Mcp,
            ) {
                Ok(endpoints) => endpoints,
                Err(e) => {
                    Self::push_mcp_attempt(
                        attribution_sink.as_ref(),
                        &mut attempts,
                        attempt,
                        ctx.id,
                        &credential_label,
                        None,
                        "fail",
                        Some("mcp_endpoint_resolution"),
                        Some("mcp_endpoint_resolution".to_string()),
                        attempt_started_at,
                        None,
                    );
                    last_error = Some(anyhow::anyhow!(
                        "MCP 凭据 endpoint 解析失败（{}）: {}",
                        credential_context,
                        e
                    ));
                    // endpoint 解析失败：记为失败，换下一张凭据
                    tracing::warn!(
                        credential_id = ctx.id,
                        credential_label = %credential_label,
                        "MCP 凭据 endpoint 解析失败（{}），计入失败: {}",
                        credential_context,
                        e
                    );
                    self.token_manager.report_failure_deferred(ctx.id);
                    self.finish_attempt(&mut ctx);
                    continue;
                }
            };

            let regions = auxiliary_region_candidates(
                &config,
                ctx.credentials.effective_api_region(&config),
                resolve_mcp_profile_arn(&ctx.credentials, &config).as_deref(),
            );
            let routes = regions
                .into_iter()
                .flat_map(|region| {
                    endpoints
                        .iter()
                        .cloned()
                        .map(move |endpoint| (endpoint, region))
                })
                .collect::<Vec<_>>();

            let client = match self.client_for(&ctx.credentials) {
                Ok(client) => client,
                Err(e) => {
                    Self::push_mcp_attempt(
                        attribution_sink.as_ref(),
                        &mut attempts,
                        attempt,
                        ctx.id,
                        &credential_label,
                        None,
                        "fail",
                        Some("mcp_http_client"),
                        Some("mcp_http_client_creation".to_string()),
                        attempt_started_at,
                        None,
                    );
                    self.finish_attempt(&mut ctx);
                    return Err(Self::mcp_failure_error_with_attribution(
                        McpCallFailureKind::Upstream,
                        format!("MCP 创建 HTTP client 失败（{}）: {}", credential_context, e),
                        Some(ctx.id),
                        Some(credential_label),
                        attempts,
                    ));
                }
            };

            // This internal MCP caller sends WebSearch tools/call only; WebSearch is read-only,
            // so an eligible gateway fallback may replay the same JSON-RPC id and body.
            let outcome = self
                .send_mcp_with_endpoint_fallback(
                    request_body,
                    request_id,
                    &ctx,
                    &machine_id,
                    &config,
                    &client,
                    &routes,
                    inference_attempt_budget,
                    attribution_sink.as_ref(),
                    &mut attempts,
                    &credential_label,
                    attempt_started_at,
                )
                .await;
            let (response, status, preloaded_body, endpoint, endpoint_region, physical_attempt) =
                match outcome {
                    McpEndpointSendOutcome::SchedulerRevoked(error) => {
                        Self::push_mcp_attempt(
                            attribution_sink.as_ref(),
                            &mut attempts,
                            attempt,
                            ctx.id,
                            &credential_label,
                            None,
                            "skip",
                            Some("selected_dispatch_revoked"),
                            Some(error.to_string()),
                            attempt_started_at,
                            None,
                        );
                        excluded_ids.insert(ctx.id);
                        self.finish_attempt(&mut ctx);
                        last_error = Some(Self::mcp_failure_error(
                            McpCallFailureKind::Scheduler,
                            error.to_string(),
                        ));
                        last_scheduler_revocation = Some(error);
                        // A revoked selection sends no request and changes no account health.
                        // Bound reselections by the original candidate count as well as exclusions.
                        revoked_selections += 1;
                        if revoked_selections >= total_credentials {
                            break;
                        }
                        next_attempt = next_attempt.saturating_sub(1);
                        continue;
                    }
                    McpEndpointSendOutcome::BudgetRejected(rejection) => {
                        tracing::warn!(
                            credential_id = ctx.id,
                            credential_label = %credential_label,
                            rejection = ?rejection,
                            "shared inference attempt policy rejected MCP upstream send"
                        );
                        Self::push_attempt(
                            &mut attempts,
                            attempt,
                            ctx.id,
                            &credential_label,
                            None,
                            "fail",
                            Some("mcp_attempt_limit"),
                            Some("mcp_shared_attempt_limit".to_string()),
                            attempt_started_at,
                            None,
                        );
                        self.finish_attempt(&mut ctx);
                        return Err(Self::mcp_failure_error_with_attribution(
                            McpCallFailureKind::AttemptLimit,
                            Self::inference_attempt_rejected_error(rejection, &attempts)
                                .to_string(),
                            Some(ctx.id),
                            Some(credential_label),
                            attempts,
                        ));
                    }
                    McpEndpointSendOutcome::TransportFailure {
                        error: e,
                        physical_attempt,
                    } => {
                        tracing::warn!(
                            credential_id = ctx.id,
                            credential_label = %credential_label,
                            "MCP 请求发送失败（{}，尝试 {}/{}）: {}",
                            credential_context,
                            attempt + 1,
                            max_retries,
                            e
                        );
                        let failure_kind = match e {
                            HttpSendError::ResponseHeaderTimeout { .. }
                            | HttpSendError::ResponseBodyTimeout { .. } => {
                                McpCallFailureKind::Timeout
                            }
                            HttpSendError::Request(_)
                            | HttpSendError::ResponseBodyTooLarge { .. } => {
                                McpCallFailureKind::Upstream
                            }
                        };
                        Self::push_mcp_attempt(
                            attribution_sink.as_ref(),
                            &mut attempts,
                            physical_attempt,
                            ctx.id,
                            &credential_label,
                            None,
                            if attempt + 1 < max_retries {
                                "retry"
                            } else {
                                "fail"
                            },
                            Some(failure_kind.as_error_type()),
                            Some(failure_kind.scheduler_reason().to_string()),
                            attempt_started_at,
                            None,
                        );
                        last_error = Some(Self::mcp_failure_error(
                            failure_kind,
                            format!("MCP 请求发送失败（{}）: {}", credential_context, e),
                        ));
                        let retry_target_available = self.maybe_exclude_after_transient_failure(
                            None,
                            ctx.id,
                            &credential_label,
                            &mut excluded_ids,
                            true,
                        );
                        self.finish_attempt(&mut ctx);
                        if attempt + 1 < max_retries && retry_target_available {
                            sleep(Self::retry_delay(attempt)).await;
                            continue;
                        }
                        if let Some(last) = attempts.last_mut() {
                            last.action = "fail".to_string();
                        }
                        return Err(Self::mcp_failure_error_with_attribution(
                            failure_kind,
                            last_error
                                .take()
                                .map(|error| error.to_string())
                                .unwrap_or_else(|| {
                                    format!("MCP 请求发送失败（{}）", credential_context)
                                }),
                            Some(ctx.id),
                            Some(credential_label),
                            attempts,
                        ));
                    }
                    McpEndpointSendOutcome::Response {
                        response,
                        status,
                        body,
                        endpoint,
                        region,
                        physical_attempt,
                    } => (response, status, body, endpoint, region, physical_attempt),
                };
            // 成功响应
            if status.is_success() {
                return Ok(McpCallResponse {
                    response: response.expect("successful MCP response is retained"),
                    completion: McpCallCompletion::new_with_attribution_sink(
                        self.token_manager.clone(),
                        ctx.id,
                        credential_label,
                        ctx.take_in_flight_lease(),
                        attempts,
                        physical_attempt,
                        status,
                        attempt_started_at,
                        attribution_sink,
                    ),
                });
            }

            // 失败响应
            let body_result = match preloaded_body {
                Some(body) => body,
                None => {
                    response_text_with_limit_and_body_timeout(
                        response.expect("unconsumed MCP error response is retained"),
                        config.kiro_upstream_response_timeout_secs,
                        PROVIDER_DIAGNOSTIC_BODY_MAX_BYTES,
                    )
                    .await
                }
            };
            let body = match body_result {
                Ok(body) => body,
                Err(error) => {
                    let failure_kind = match status.as_u16() {
                        400 => McpCallFailureKind::InvalidRequest,
                        408 => McpCallFailureKind::Timeout,
                        429 => McpCallFailureKind::RateLimit,
                        _ => match error {
                            HttpSendError::ResponseBodyTimeout { .. }
                            | HttpSendError::ResponseHeaderTimeout { .. } => {
                                McpCallFailureKind::Timeout
                            }
                            HttpSendError::ResponseBodyTooLarge { .. } => {
                                McpCallFailureKind::ResponseTooLarge
                            }
                            HttpSendError::Request(_) => McpCallFailureKind::BodyRead,
                        },
                    };
                    Self::push_mcp_attempt(
                        attribution_sink.as_ref(),
                        &mut attempts,
                        attempt,
                        ctx.id,
                        &credential_label,
                        Some(status),
                        if failure_kind == McpCallFailureKind::InvalidRequest
                            || attempt + 1 >= max_retries
                        {
                            "fail"
                        } else {
                            "retry"
                        },
                        Some(failure_kind.as_error_type()),
                        Some(failure_kind.scheduler_reason().to_string()),
                        attempt_started_at,
                        None,
                    );
                    self.finish_attempt(&mut ctx);

                    if failure_kind == McpCallFailureKind::InvalidRequest {
                        return Err(Self::mcp_failure_error_with_attribution(
                            failure_kind,
                            format!("MCP 请求失败（{}）: {}", credential_context, status),
                            Some(ctx.id),
                            Some(credential_label),
                            attempts,
                        ));
                    }

                    last_error = Some(Self::mcp_failure_error(
                        failure_kind,
                        format!("MCP 响应正文读取失败（{}）", credential_context),
                    ));
                    let retry_target_available = failure_kind
                        .should_retry_mcp_with_alternate_credential()
                        && self.maybe_exclude_after_transient_failure(
                            None,
                            ctx.id,
                            &credential_label,
                            &mut excluded_ids,
                            true,
                        );
                    if attempt + 1 < max_retries && retry_target_available {
                        sleep(Self::retry_delay(attempt)).await;
                        continue;
                    }
                    if let Some(last) = attempts.last_mut() {
                        last.action = "fail".to_string();
                    }
                    return Err(Self::mcp_failure_error_with_attribution(
                        failure_kind,
                        last_error
                            .take()
                            .map(|error| error.to_string())
                            .unwrap_or_else(|| {
                                format!("MCP 响应正文读取失败（{}）", credential_context)
                            }),
                        Some(ctx.id),
                        Some(credential_label),
                        attempts,
                    ));
                }
            };
            let response_body_bytes = body.len();
            if crate::diagnostics::capture::is_active() {
                capture_upstream_error_body(
                    request_id,
                    "mcp",
                    physical_attempt,
                    ctx.id,
                    endpoint.name(),
                    &endpoint_region,
                    &config,
                    status,
                    &ApiUpstreamBody {
                        text: body.clone(),
                        bytes: response_body_bytes,
                    },
                );
            }

            if let Some(risk_reason) = Self::detect_risk_control_error(status, &body) {
                if Self::should_downgrade_rate_limit_risk_to_cooldown(
                    status,
                    risk_reason,
                    &ctx.credentials,
                ) {
                    self.token_manager.record_fleet_risk_incident(ctx.id);
                    tracing::warn!(
                        credential_id = ctx.id,
                        credential_label = %credential_label,
                        risk_reason = ?risk_reason,
                        "MCP 请求失败（{}，429 临时风控按账号配置仅进入冷却并切换，尝试 {}/{}）: status={}, body_bytes={}",
                        credential_context,
                        attempt + 1,
                        max_retries,
                        status,
                        response_body_bytes
                    );
                    let failure_kind = Self::mcp_failure_kind_for_status(status);
                    Self::push_mcp_attempt(
                        attribution_sink.as_ref(),
                        &mut attempts,
                        attempt,
                        ctx.id,
                        &credential_label,
                        Some(status),
                        if attempt + 1 < max_retries {
                            "retry"
                        } else {
                            "fail"
                        },
                        Some(failure_kind.as_error_type()),
                        Some("mcp_rate_limit_risk_control".to_string()),
                        attempt_started_at,
                        None,
                    );
                    last_error = Some(Self::mcp_failure_error(
                        failure_kind,
                        format!("MCP 请求失败（{}）: {}", credential_context, status),
                    ));
                    let retry_target_available = self.maybe_exclude_after_transient_failure(
                        None,
                        ctx.id,
                        &credential_label,
                        &mut excluded_ids,
                        true,
                    );
                    self.finish_attempt(&mut ctx);
                    if attempt + 1 < max_retries && retry_target_available {
                        continue;
                    }
                    if let Some(last) = attempts.last_mut() {
                        last.action = "fail".to_string();
                    }
                    return Err(Self::mcp_failure_error_with_attribution(
                        failure_kind,
                        last_error
                            .take()
                            .map(|error| error.to_string())
                            .unwrap_or_else(|| {
                                format!("MCP 请求失败（{}）: {}", credential_context, status)
                            }),
                        Some(ctx.id),
                        Some(credential_label),
                        attempts,
                    ));
                }

                tracing::error!(
                    credential_id = ctx.id,
                    credential_label = %credential_label,
                    risk_reason = ?risk_reason,
                    "MCP 请求失败（{}，命中上游风控/封禁状态，禁用凭据并切换，尝试 {}/{}）: status={}, body_bytes={}",
                    credential_context,
                    attempt + 1,
                    max_retries,
                    status,
                    response_body_bytes
                );
                let risk_outcome = self.token_manager.report_risk_controlled_outcome_deferred(
                    ctx.id,
                    risk_reason,
                    format!("MCP status={status} risk_control={risk_reason:?}"),
                );
                let failure_kind = Self::mcp_failure_kind_for_status(status);
                Self::push_mcp_attempt(
                    attribution_sink.as_ref(),
                    &mut attempts,
                    attempt,
                    ctx.id,
                    &credential_label,
                    Some(status),
                    if risk_outcome.can_retry_local() {
                        "retry"
                    } else {
                        "fail"
                    },
                    Some(failure_kind.as_error_type()),
                    Some("mcp_risk_control".to_string()),
                    attempt_started_at,
                    None,
                );
                if !risk_outcome.can_retry_local() {
                    self.finish_attempt(&mut ctx);
                    return Err(Self::mcp_failure_error_with_attribution(
                        failure_kind,
                        if risk_outcome.circuit_open {
                            format!(
                                "MCP 请求失败（{}，本地账号池风险保护已打开，retry_after_secs={}）: {}",
                                credential_context,
                                risk_outcome.retry_after_secs.unwrap_or(1),
                                status
                            )
                        } else {
                            format!(
                                "MCP 请求失败（{}，所有账号已用尽）: {}",
                                credential_context, status
                            )
                        },
                        Some(ctx.id),
                        Some(credential_label),
                        attempts,
                    ));
                }
                last_error = Some(Self::mcp_failure_error(
                    failure_kind,
                    format!("MCP 请求失败（{}）: {}", credential_context, status),
                ));
                self.finish_attempt(&mut ctx);
                continue;
            }

            // 额度用尽（402，或 cli 端点的 400 + 结构化额度 reason）
            if Self::is_quota_exhausted_response(endpoint.as_ref(), status, &body) {
                tracing::warn!(
                    credential_id = ctx.id,
                    credential_label = %credential_label,
                    "MCP 请求失败（{}，额度已用尽，禁用凭据并切换，尝试 {}/{}）: status={}, body_bytes={}",
                    credential_context,
                    attempt + 1,
                    max_retries,
                    status,
                    response_body_bytes
                );
                let has_available = self
                    .token_manager
                    .report_quota_exhausted_deferred_with_account_info_refresh(ctx.id);
                // 额度用尽是账号问题，400 形态也不能按「请求无效」上报。
                let failure_kind = McpCallFailureKind::Upstream;
                Self::push_mcp_attempt(
                    attribution_sink.as_ref(),
                    &mut attempts,
                    attempt,
                    ctx.id,
                    &credential_label,
                    Some(status),
                    if has_available { "retry" } else { "fail" },
                    Some(failure_kind.as_error_type()),
                    Some("mcp_quota_exhausted".to_string()),
                    attempt_started_at,
                    None,
                );
                if !has_available {
                    self.finish_attempt(&mut ctx);
                    return Err(Self::mcp_failure_error_with_attribution(
                        failure_kind,
                        format!(
                            "MCP 请求失败（{}，所有账号已用尽）: {}",
                            credential_context, status
                        ),
                        Some(ctx.id),
                        Some(credential_label),
                        attempts,
                    ));
                }
                last_error = Some(Self::mcp_failure_error(
                    failure_kind,
                    format!("MCP 请求失败（{}）: {}", credential_context, status),
                ));
                self.finish_attempt(&mut ctx);
                continue;
            }

            if status.as_u16() == 402 {
                let failure_kind = Self::mcp_failure_kind_for_status(status);
                Self::push_mcp_attempt(
                    attribution_sink.as_ref(),
                    &mut attempts,
                    attempt,
                    ctx.id,
                    &credential_label,
                    Some(status),
                    if attempt + 1 < max_retries {
                        "retry"
                    } else {
                        "fail"
                    },
                    Some(failure_kind.as_error_type()),
                    Some("mcp_payment_required".to_string()),
                    attempt_started_at,
                    None,
                );
                last_error = Some(Self::mcp_failure_error(
                    failure_kind,
                    format!(
                        "MCP 请求失败（{}，支付状态待确认）: {}",
                        credential_context, status
                    ),
                ));
                let retry_target_available = self.maybe_exclude_after_transient_failure(
                    None,
                    ctx.id,
                    &credential_label,
                    &mut excluded_ids,
                    true,
                );
                self.finish_attempt(&mut ctx);
                if attempt + 1 < max_retries && retry_target_available {
                    continue;
                }
                if let Some(last) = attempts.last_mut() {
                    last.action = "fail".to_string();
                }
                return Err(Self::mcp_failure_error_with_attribution(
                    failure_kind,
                    last_error
                        .take()
                        .map(|error| error.to_string())
                        .unwrap_or_else(|| {
                            format!(
                                "MCP 请求失败（{}，支付状态待确认）: {}",
                                credential_context, status
                            )
                        }),
                    Some(ctx.id),
                    Some(credential_label),
                    attempts,
                ));
            }

            // 400 Bad Request
            if status.as_u16() == 400 {
                let bad_request_reason = Self::classify_bad_request_reason(&body);
                Self::push_mcp_attempt(
                    attribution_sink.as_ref(),
                    &mut attempts,
                    attempt,
                    ctx.id,
                    &credential_label,
                    Some(status),
                    "fail",
                    Some("mcp_invalid_request"),
                    Some("mcp_invalid_request".to_string()),
                    attempt_started_at,
                    None,
                );
                self.finish_attempt(&mut ctx);
                return Err(Self::mcp_failure_error_with_attribution(
                    McpCallFailureKind::InvalidRequest,
                    format!(
                        "MCP 请求失败（{}，{}）: {}",
                        credential_context,
                        Self::bad_request_reason_label(bad_request_reason),
                        status
                    ),
                    Some(ctx.id),
                    Some(credential_label),
                    attempts,
                ));
            }

            // 401/403 凭据问题
            if matches!(status.as_u16(), 401 | 403) {
                tracing::warn!(
                    credential_id = ctx.id,
                    credential_label = %credential_label,
                    "MCP 请求失败（{}，可能为账号认证错误，尝试 {}/{}）: status={}, body_bytes={}",
                    credential_context,
                    attempt + 1,
                    max_retries,
                    status,
                    response_body_bytes
                );
                let decision = match self
                    .handle_credential_auth_failure(
                        "MCP",
                        status,
                        &body,
                        "mcp_response_redacted",
                        &ctx,
                        endpoint.as_ref(),
                        &credential_label,
                        None,
                        None,
                        &request_kiro_version,
                        auxiliary_attempt_budget.clone(),
                        &mut excluded_ids,
                        &mut automatic_recovery_attempted,
                        &mut automatic_recovery_allowed,
                        attempt + 1 < max_retries,
                    )
                    .await
                {
                    Ok(decision) => decision,
                    Err(err) => {
                        Self::push_mcp_attempt(
                            attribution_sink.as_ref(),
                            &mut attempts,
                            attempt,
                            ctx.id,
                            &credential_label,
                            Some(status),
                            "fail",
                            Some("mcp_auth"),
                            Some("mcp_auth_state_write".to_string()),
                            attempt_started_at,
                            None,
                        );
                        self.finish_attempt(&mut ctx);
                        return Err(Self::mcp_failure_error_with_attribution(
                            McpCallFailureKind::Upstream,
                            format!(
                                "MCP 请求失败（{}，调度状态写入失败）: {}",
                                credential_context, err
                            ),
                            Some(ctx.id),
                            Some(credential_label),
                            attempts,
                        ));
                    }
                };
                let failure_kind = Self::mcp_failure_kind_for_status(status);
                Self::push_mcp_attempt(
                    attribution_sink.as_ref(),
                    &mut attempts,
                    attempt,
                    ctx.id,
                    &credential_label,
                    Some(status),
                    if matches!(decision, CredentialAuthFailureDecision::Exhausted) {
                        "fail"
                    } else {
                        "retry"
                    },
                    Some("mcp_auth"),
                    Some("mcp_auth_failure".to_string()),
                    attempt_started_at,
                    None,
                );
                last_error = Some(Self::mcp_failure_error(
                    failure_kind,
                    format!("MCP 请求失败（{}）: {}", credential_context, status),
                ));
                self.finish_attempt(&mut ctx);
                if matches!(decision, CredentialAuthFailureDecision::Exhausted) {
                    return Err(Self::mcp_failure_error_with_attribution(
                        failure_kind,
                        format!(
                            "MCP 请求失败（{}，所有账号已用尽）: {}",
                            credential_context, status
                        ),
                        Some(ctx.id),
                        Some(credential_label),
                        attempts,
                    ));
                }
                continue;
            }

            // 瞬态错误
            if matches!(status.as_u16(), 408 | 429) || status.is_server_error() {
                tracing::warn!(
                    credential_id = ctx.id,
                    credential_label = %credential_label,
                    "MCP 请求失败（{}，上游瞬态错误，尝试 {}/{}）: status={}, body_bytes={}",
                    credential_context,
                    attempt + 1,
                    max_retries,
                    status,
                    response_body_bytes
                );
                let failure_kind = Self::mcp_failure_kind_for_status(status);
                Self::push_mcp_attempt(
                    attribution_sink.as_ref(),
                    &mut attempts,
                    attempt,
                    ctx.id,
                    &credential_label,
                    Some(status),
                    if attempt + 1 < max_retries {
                        "retry"
                    } else {
                        "fail"
                    },
                    Some(failure_kind.as_error_type()),
                    Some(failure_kind.scheduler_reason().to_string()),
                    attempt_started_at,
                    None,
                );
                last_error = Some(Self::mcp_failure_error(
                    failure_kind,
                    format!("MCP 请求失败（{}）: {}", credential_context, status),
                ));
                let retry_target_available = self.maybe_exclude_after_transient_failure(
                    None,
                    ctx.id,
                    &credential_label,
                    &mut excluded_ids,
                    true,
                );
                self.finish_attempt(&mut ctx);
                if attempt + 1 < max_retries && retry_target_available {
                    sleep(Self::retry_delay(attempt)).await;
                    continue;
                }
                if let Some(last) = attempts.last_mut() {
                    last.action = "fail".to_string();
                }
                return Err(Self::mcp_failure_error_with_attribution(
                    failure_kind,
                    last_error
                        .take()
                        .map(|error| error.to_string())
                        .unwrap_or_else(|| {
                            format!("MCP 请求失败（{}）: {}", credential_context, status)
                        }),
                    Some(ctx.id),
                    Some(credential_label),
                    attempts,
                ));
            }

            // 其他 4xx
            if status.is_client_error() {
                let failure_kind = Self::mcp_failure_kind_for_status(status);
                Self::push_mcp_attempt(
                    attribution_sink.as_ref(),
                    &mut attempts,
                    attempt,
                    ctx.id,
                    &credential_label,
                    Some(status),
                    "fail",
                    Some(failure_kind.as_error_type()),
                    Some("mcp_client_error".to_string()),
                    attempt_started_at,
                    None,
                );
                self.finish_attempt(&mut ctx);
                return Err(Self::mcp_failure_error_with_attribution(
                    failure_kind,
                    format!("MCP 请求失败（{}）: {}", credential_context, status),
                    Some(ctx.id),
                    Some(credential_label),
                    attempts,
                ));
            }

            // 兜底
            tracing::warn!(
                credential_id = ctx.id,
                credential_label = %credential_label,
                "MCP 请求失败（{}，未知错误，尝试 {}/{}）: status={}, body_bytes={}",
                credential_context,
                attempt + 1,
                max_retries,
                status,
                response_body_bytes
            );
            let failure_kind = McpCallFailureKind::Protocol;
            Self::push_mcp_attempt(
                attribution_sink.as_ref(),
                &mut attempts,
                attempt,
                ctx.id,
                &credential_label,
                Some(status),
                if attempt + 1 < max_retries {
                    "retry"
                } else {
                    "fail"
                },
                Some(failure_kind.as_error_type()),
                Some("mcp_protocol_failure".to_string()),
                attempt_started_at,
                None,
            );
            last_error = Some(Self::mcp_failure_error(
                failure_kind,
                format!("MCP 请求失败（{}）: {}", credential_context, status),
            ));
            let retry_target_available = failure_kind.should_retry_mcp_with_alternate_credential()
                && self.maybe_exclude_after_transient_failure(
                    None,
                    ctx.id,
                    &credential_label,
                    &mut excluded_ids,
                    true,
                );
            self.finish_attempt(&mut ctx);
            if attempt + 1 < max_retries && retry_target_available {
                sleep(Self::retry_delay(attempt)).await;
                continue;
            }
            if let Some(last) = attempts.last_mut() {
                last.action = "fail".to_string();
            }
            return Err(Self::mcp_failure_error_with_attribution(
                failure_kind,
                last_error
                    .take()
                    .map(|error| error.to_string())
                    .unwrap_or_else(|| {
                        format!("MCP 请求失败（{}）: {}", credential_context, status)
                    }),
                Some(ctx.id),
                Some(credential_label),
                attempts,
            ));
        }

        let (kind, message) = last_error
            .map(|error| {
                (
                    Self::auxiliary_mcp_failure_kind(&error)
                        .or_else(|| Self::mcp_failure_kind_from_error(&error))
                        .unwrap_or(McpCallFailureKind::Upstream),
                    error.to_string(),
                )
            })
            .unwrap_or((
                McpCallFailureKind::AttemptLimit,
                format!("MCP 请求失败：已达到最大重试次数（{}次）", max_retries),
            ));
        let error = Self::mcp_failure_error_with_attribution(
            kind,
            message,
            last_credential_id,
            last_credential_label,
            attempts,
        );
        Err(match last_scheduler_revocation {
            Some(scheduler) => error.context(scheduler),
            None => error,
        })
    }

    /// 内部方法：带重试逻辑的 API 调用
    ///
    /// 重试策略：
    /// - `credentialRetryMaxAttempts > 0` 时使用显式上限
    /// - 默认 `0` 使用 3 次固定预算，不随凭据池规模增长
    /// - 每个凭据触发瞬态错误后会进入临时冷却，后续调度优先换其他凭据
    async fn call_api_with_retry(
        &self,
        request_body: &str,
        is_stream: bool,
        request_id: Option<&str>,
        acquire_mode: AcquireMode,
        capacity_weight_units: u32,
        dispatch_model_filter: Option<&str>,
        inference_attempt_budget: Option<&InferenceAttemptBudget>,
        preserve_external_attempt: bool,
        max_sends: Option<usize>,
        thinking_signature_retry_body_builder: Option<ThinkingSignatureRetryBodyBuilder<'_>>,
    ) -> anyhow::Result<ApiCallResponse> {
        if let Some(budget) = inference_attempt_budget {
            budget.begin_retry_dispatch();
        }
        let total_credentials = self.token_manager.total_count();
        // 请求开始时拍一次配置快照：热重载不得在同一请求中途改变轮换语义，
        // 否则轮换计划会前后不一致。
        let initial_config = inference_attempt_budget
            .and_then(|budget| budget.provider_config())
            .unwrap_or_else(|| self.token_manager.runtime_config_snapshot());
        let request_kiro_version = initial_config.effective_kiro_version();
        let berserk_plan = BerserkPlan::from_config(&initial_config);
        let mut rotation_cursor = RotationCursor::new(&berserk_plan);
        // 仅在跨轮次推进时置位一次，用于在下一次重试前做轮次间隔退避。
        let mut berserk_round_delay: Option<Duration> = None;
        let max_sends = if let Some(budget) = inference_attempt_budget
            && budget
                .forced_dispatch
                .get()
                .is_some_and(|plan| plan.has_alternatives.load(Ordering::Acquire))
        {
            let cap = budget
                .available_attempts(u32::from(preserve_external_attempt))
                .saturating_sub(1)
                .max(1) as usize;
            Some(max_sends.map_or(cap, |existing| existing.min(cap)))
        } else {
            max_sends
        };
        let mut max_retries = Self::max_retry_attempts(total_credentials, &initial_config);
        if let Some(berserk_budget) = berserk_plan.attempt_budget(total_credentials) {
            // 狂暴模式接管尝试预算：账号数 × 轮数。
            max_retries = max_retries.max(berserk_budget);
        }
        if let Some(max_sends) = max_sends {
            max_retries = max_retries.min(max_sends);
        }
        if let Some(budget) = inference_attempt_budget
            && budget
                .forced_dispatch
                .get()
                .is_some_and(|plan| plan.has_alternatives.load(Ordering::Acquire))
        {
            max_retries = max_retries.min(
                budget
                    .available_attempts(u32::from(preserve_external_attempt))
                    .saturating_sub(1)
                    .max(1) as usize,
            );
        }
        if let Some(budget) = inference_attempt_budget {
            let preserve_attempts = u32::from(preserve_external_attempt);
            // 狂暴模式豁免请求级发送预算（常规 clamp 在 1..=32），否则更多账号
            // 根本轮不完就被静默截断。豁免后仍由 max_retries 硬封顶，且下游一旦
            // 提交就立即停止重试，不会重复吐字节。
            if berserk_plan.active()
                && let Some(budget) = inference_attempt_budget
            {
                // 仅放宽 max_retries 是不够的：每次发送前还要过 `budget.reserve`，
                // 那里以预算自身的上限为准，狂暴模式会被常规上限静默截断。
                budget.raise_max_attempts_for_berserk(
                    max_retries.saturating_add(preserve_attempts as usize) as u32,
                );
            } else {
                max_retries =
                    max_retries.min(budget.available_attempts(preserve_attempts) as usize);
            }
            if max_retries == 0 {
                let snapshot = budget.snapshot();
                let rejection = if budget.policy_stopped() {
                    InferenceAttemptRejection::PolicyBlocked
                } else if snapshot.downstream_committed {
                    InferenceAttemptRejection::DownstreamCommitted
                } else if snapshot.consumed < snapshot.max_attempts {
                    InferenceAttemptRejection::ReservedForFallback
                } else {
                    InferenceAttemptRejection::Exhausted
                };
                return Err(Self::inference_attempt_rejected_error(rejection, &[]));
            }
        }
        let mut last_error: Option<anyhow::Error> = None;
        let mut last_selection_failure: Option<SelectionFailureSummary> = None;
        let mut last_call_failure_kind: Option<KiroCallFailureKind> = None;
        let mut last_scheduler_error_kind: Option<LocalSchedulerErrorKind> = None;
        let mut automatic_recovery_attempted: HashSet<u64> = HashSet::new();
        let mut automatic_recovery_allowed = true;
        let api_type = if is_stream { "流式" } else { "非流式" };
        let mut attempts: Vec<KiroCredentialAttempt> = Vec::new();

        let (request_model, conversation_id) =
            Self::extract_dispatch_keys_from_request(request_body);
        let model = dispatch_model_filter.map(str::to_string).or(request_model);
        let vm = inference_attempt_budget
            .filter(|_| initial_config.slots.enabled)
            .and_then(|budget| budget.slot_dispatch.lock().clone())
            .filter(|vm| {
                conversation_id.as_deref() == Some(vm.conversation_id.as_str())
                    && model.as_deref() == Some(vm.model.as_str())
            });
        // The shared deadline also covers external dispatch and local rescue.
        // A longer external wait must not extend a VM queue's local limit.
        let acquire_mode = if vm.is_some() && initial_config.credential_dispatch_max_wait_secs > 0 {
            acquire_mode.with_remaining_wait(Duration::from_secs(
                initial_config.credential_dispatch_max_wait_secs,
            ))
        } else {
            acquire_mode
        };
        // Credentials whose route rules reject this request route never take it; excluding them
        // up front keeps every later retry, sticky and alternate check route-aware.
        let mut excluded_ids: HashSet<u64> =
            self.route_excluded_credential_ids(inference_attempt_budget);
        if let Some(plan) = inference_attempt_budget.and_then(|budget| budget.forced_dispatch.get())
        {
            excluded_ids.extend(
                self.token_manager
                    .forced_target_overrides()
                    .keys()
                    .copied()
                    .filter(|id| !plan.allows_credential(*id)),
            );
        }
        // 跨轮次只重置本轮的失败账号，路由、空回和强制目标限制对整个请求生效。
        let fixed_exclusions = if berserk_plan.active() && berserk_plan.rounds() > 1 {
            excluded_ids.clone()
        } else {
            HashSet::new()
        };
        // Replaced after an attempt the upstream had already started processing, so the retry
        // carries a fresh request identity (see `refresh_kiro_request_identity`). Starts without
        // the historical reasoning this conversation already had rejected for its signature.
        let mut refreshed_request_body: Option<String> = conversation_id
            .as_deref()
            .and_then(|id| self.rejected_reasoning_signatures.strip(id, request_body));
        let auxiliary_attempt_budget = inference_attempt_budget
            .map(InferenceAttemptBudget::auxiliary_budget)
            .unwrap_or_else(|| {
                Arc::new(AuxiliaryAttemptBudget::new(
                    initial_config.auxiliary_upstream_max_attempts,
                ))
            });
        let mut thinking_signature_retry_body_builder = thinking_signature_retry_body_builder;
        // 同一次尝试内额外发送的次数（thinking 签名原地重试），用于按真实发送次数核算预算。
        let mut extra_sends: usize = 0;

        // `max_retries` 在循环中可能被调整（MODEL_TEMPORARILY_UNAVAILABLE 放宽换号次数、
        // 签名原地重试占用发送），因此用 while 每轮重新判断上限。
        let mut next_attempt: usize = 0;
        let mut total_send_attempts: usize = 0;
        let mut revoked_selections = 0usize;
        'credential_attempt: while next_attempt < max_retries {
            if let Some(error) =
                Self::retry_handoff_error(inference_attempt_budget, &attempts).await
            {
                return Err(error);
            }
            let attempt = next_attempt;
            next_attempt += 1;
            if max_sends.is_some_and(|limit| total_send_attempts >= limit) {
                tracing::debug!(
                    request_id,
                    total_send_attempts,
                    max_sends = max_sends.unwrap_or_default(),
                    "Kiro request reached its explicit physical send cap"
                );
                break;
            }
            // 获取调用上下文（绑定 index、credentials、token）
            if let Some(budget) = inference_attempt_budget {
                budget.begin_retry_dispatch();
            }
            let acquire_started_at = Instant::now();
            // A stream retried before its first downstream event re-enters this loop with the
            // same budget, so earlier local sends of the request count too.
            let admission = if attempt > 0
                || inference_attempt_budget
                    .is_some_and(|budget| budget.snapshot().local_attempts > 0)
            {
                DispatchAdmission::Retry
            } else {
                DispatchAdmission::New
            };
            let acquire_result = self
                .token_manager
                .acquire_dispatch_with_slots(
                    model.as_deref(),
                    conversation_id.as_deref(),
                    &excluded_ids,
                    inference_attempt_budget
                        .and_then(InferenceAttemptBudget::dispatch_remaining)
                        .map_or(acquire_mode, |remaining| {
                            // Expired dispatch time forbids more queueing, not
                            // another bounded send on an immediately ready account.
                            acquire_mode.with_remaining_wait(remaining)
                        }),
                    admission,
                    capacity_weight_units,
                    Some(auxiliary_attempt_budget.clone()),
                    Some(&request_kiro_version),
                    inference_attempt_budget.and_then(InferenceAttemptBudget::dispatch_deadline),
                    inference_attempt_budget.and_then(InferenceAttemptBudget::dispatch_route),
                    vm.as_deref(),
                )
                .await;
            if let Some(budget) = inference_attempt_budget {
                budget.record_credential_dispatch_elapsed(acquire_started_at.elapsed());
            }
            let (mut ctx, slot_lease) = match acquire_result {
                Ok(c) => c,
                Err(e) => {
                    let call_failure_kind = Self::auxiliary_call_failure_kind(&e);
                    let selection_failure = self.token_manager.selection_failure_summary_for_route(
                        request_id.unwrap_or_default(),
                        "local_account",
                        model.as_deref(),
                        &e,
                        inference_attempt_budget.and_then(InferenceAttemptBudget::dispatch_route),
                    );
                    if last_error.is_none() {
                        last_selection_failure = Some(selection_failure);
                        last_call_failure_kind = call_failure_kind;
                        last_scheduler_error_kind = local_scheduler_error_kind(&e);
                        last_error = Some(e);
                    } else {
                        tracing::warn!(
                            error = %e,
                            "获取凭据失败，但保留之前的上游错误"
                        );
                    }
                    break;
                }
            };
            if let Some(budget) = inference_attempt_budget {
                budget
                    .gate_pool(crate::anthropic::pool_screening::PoolSide::Local)
                    .await?;
            }
            #[cfg(test)]
            self.token_manager
                .wait_test_selected_dispatch_barrier()
                .await;
            self.ensure_tier_model_list(&ctx);
            ctx.mark_in_flight_kind(if is_stream {
                InFlightKind::Stream
            } else {
                InFlightKind::Api
            });
            let credential_label = self.credential_log_label(ctx.id);
            let credential_context = format!("账号 {}", credential_label);
            let attempt_started_at = Instant::now();

            if let (Some(vm), Some(lease), Some(budget)) =
                (vm.as_ref(), slot_lease, inference_attempt_budget)
            {
                use crate::kiro::slots::{bridge::ModelRejected, bus::SlotBusy};
                use crate::kiro::token_manager::LocalSchedulerError;
                apply_account_protection_request_jitter(&initial_config).await;
                self.apply_upstream_request_pacing(&initial_config).await;
                let mut sent = false;
                let mut refused = None;
                let response =
                    Box::pin(
                        vm.open(ctx.id, &ctx.credentials, lease, budget.request_id(), || {
                            self.token_manager.validate_selected_dispatch(
                                ctx.id,
                                model.as_deref(),
                                budget.dispatch_route(),
                            )?;
                            if !self.token_manager.credential_is_vm_enabled(ctx.id)
                                || !vm.pool.can_send(ctx.id, vm.session_key.as_deref())
                            {
                                anyhow::bail!("slot state changed before dispatch");
                            }
                            if let Err(rejection) = budget.reserve(
                                InferenceAttemptKind::LocalCredential,
                                u32::from(preserve_external_attempt),
                            ) {
                                refused = Some(rejection);
                                anyhow::bail!("slot attempt rejected");
                            }
                            budget.attribution().begin_send(
                                total_send_attempts + 1,
                                ctx.id,
                                &credential_label,
                            );
                            budget.slot_sent.store(true, Ordering::Release);
                            sent = true;
                            Ok(())
                        }),
                    )
                    .await;
                if let Some(rejection) = refused {
                    return Err(Self::inference_attempt_rejected_error(rejection, &attempts));
                }
                if sent {
                    total_send_attempts += 1;
                    budget.record_upstream_header_wait(attempt_started_at.elapsed());
                }
                match response {
                    Ok(response) => {
                        Self::push_attempt(
                            &mut attempts,
                            attempt,
                            ctx.id,
                            &credential_label,
                            Some(response.status()),
                            "response_headers_received",
                            None::<&str>,
                            None::<String>,
                            attempt_started_at,
                            model.as_deref(),
                        );
                        return Ok(ApiCallResponse {
                            response,
                            credential_id: ctx.id,
                            in_flight_lease: ctx.take_in_flight_lease(),
                            session_id: conversation_id.clone(),
                            model: model.clone(),
                            sticky_bound: ctx.sticky_bound,
                            fallback_from_sticky: ctx.fallback_from_sticky,
                            attempts,
                            started_at: attempt_started_at,
                        });
                    }
                    Err(error) => {
                        let (kind, reason) = if error.is::<SlotBusy>() {
                            (LocalSchedulerErrorKind::CapacityUnavailable, "slot_busy")
                        } else if error.is::<ModelRejected>() {
                            (
                                LocalSchedulerErrorKind::NoModelCompatible,
                                "slot_model_not_supported",
                            )
                        } else if !sent {
                            (
                                local_scheduler_error_kind(&error)
                                    .unwrap_or(LocalSchedulerErrorKind::RequestExcludedAll),
                                "slot_unavailable",
                            )
                        } else {
                            // No evidence of rejection: the daemon may already be
                            // producing output. Never replay the prompt.
                            Self::push_attempt(
                                &mut attempts,
                                attempt,
                                ctx.id,
                                &credential_label,
                                None,
                                "fail",
                                Some("slot_failed"),
                                None::<String>,
                                attempt_started_at,
                                model.as_deref(),
                            );
                            return Err(Self::traced_error(
                                "slot inference failed".to_string(),
                                &attempts,
                            ));
                        };
                        if sent {
                            budget.slot_sent.store(false, Ordering::Release);
                        }
                        tracing::warn!(
                            request_id,
                            credential_id = ctx.id,
                            reason,
                            "VM slot not available for request"
                        );
                        Self::push_attempt(
                            &mut attempts,
                            attempt,
                            ctx.id,
                            &credential_label,
                            None,
                            if sent { "retry" } else { "skip" },
                            Some(reason),
                            None::<String>,
                            attempt_started_at,
                            model.as_deref(),
                        );
                        self.finish_attempt(&mut ctx);
                        excluded_ids.insert(ctx.id);
                        last_scheduler_error_kind = Some(kind);
                        last_error = Some(LocalSchedulerError::new(kind, reason).into());
                        if !sent {
                            next_attempt = next_attempt.saturating_sub(1);
                        }
                        continue 'credential_attempt;
                    }
                }
            }

            let mut config = initial_config.as_ref().clone();
            config.pin_kiro_version_for_request(request_kiro_version.clone());
            let machine_id = machine_id::generate_from_credentials(&ctx.credentials, &config);
            self.ensure_profile_arn_for_context(
                &mut ctx,
                &config,
                &machine_id,
                Some(auxiliary_attempt_budget.as_ref()),
            )
            .await;
            // P1：旧 wire cli 账号在首个推理请求前探测 GetFeatureConfiguration 旗标并缓存；
            // 读失败保持 legacy 且不阻断请求。
            let feature_config_state = self
                .ensure_feature_config_flag(&ctx, &config, &machine_id)
                .await;

            match self.endpoint_for(&ctx.credentials) {
                Ok(_) => {}
                Err(e) => {
                    let message = format!(
                        "{} API 凭据 endpoint 解析失败（{}）: {}",
                        api_type, credential_context, e
                    );
                    Self::push_attempt(
                        &mut attempts,
                        attempt,
                        ctx.id,
                        &credential_label,
                        None,
                        "retry",
                        Some("endpoint_error"),
                        Some(message.clone()),
                        attempt_started_at,
                        model.as_deref(),
                    );
                    last_error = Some(anyhow::anyhow!(message.clone()));
                    if let Some(session_id) = conversation_id.as_deref() {
                        self.token_manager
                            .unbind_session_if_bound_to_deferred(session_id, ctx.id);
                    }
                    tracing::warn!(
                        credential_id = ctx.id,
                        credential_label = %credential_label,
                        "凭据 endpoint 解析失败（{}），计入失败: {}",
                        credential_context,
                        e
                    );
                    self.token_manager.report_failure_deferred(ctx.id);
                    self.finish_attempt(&mut ctx);
                    continue;
                }
            };

            // 本次尝试使用的 region 覆盖：由轮换游标决定，顺序以凭据自身的 region
            // 为主端点（对齐 kiro-rs-main）。关闭轮换时为 None，退回凭据自身的
            // 解析链，行为与引入轮换之前一致。
            let credential_region = ctx.credentials.effective_api_region(&config).to_string();
            let profile_arn_for_region = resolve_streaming_profile_arn(&ctx.credentials, &config);
            let region_index = rotation_cursor.region_index_for(ctx.id);
            let attempt_region_override = berserk_plan.region_at_for_profile(
                &credential_region,
                profile_arn_for_region.as_deref(),
                region_index,
            );
            if region_index > 0 && attempt_region_override.is_none() {
                let blocked_region = berserk_plan
                    .region_at(&credential_region, region_index)
                    .unwrap_or("unknown");
                Self::push_attempt(
                    &mut attempts,
                    attempt,
                    ctx.id,
                    &credential_label,
                    None,
                    "skip",
                    Some("profile_arn_region_mismatch"),
                    Some(format!(
                        "备用 Region {blocked_region} 与 Profile ARN Region 不匹配，已跳过"
                    )),
                    attempt_started_at,
                    model.as_deref(),
                );
                excluded_ids.insert(ctx.id);
                self.finish_attempt(&mut ctx);
                continue;
            }
            let client = match self.client_for(&ctx.credentials) {
                Ok(client) => client,
                Err(e) => {
                    let message = format!(
                        "{} API 创建 HTTP client 失败（{}）: {}",
                        api_type, credential_context, e
                    );
                    Self::push_attempt(
                        &mut attempts,
                        attempt,
                        ctx.id,
                        &credential_label,
                        None,
                        "fail",
                        Some("client_error"),
                        Some(message.clone()),
                        attempt_started_at,
                        model.as_deref(),
                    );
                    Self::log_attempt_chain(request_id, api_type, &attempts, "fail");
                    self.finish_attempt(&mut ctx);
                    return Err(Self::traced_error(message, &attempts));
                }
            };
            let endpoint_candidates = {
                let names = self.resolve_inference_endpoint_candidates(
                    &ctx.credentials,
                    &config,
                    feature_config_state,
                );
                let names = self.registered_endpoint_candidate_names(names);
                if names.is_empty() {
                    let message = format!(
                        "凭据 endpoint 解析失败（{}）: 未知端点: {}",
                        credential_context,
                        ctx.credentials.endpoint.as_deref().unwrap_or("未设置")
                    );
                    Self::push_attempt(
                        &mut attempts,
                        attempt,
                        ctx.id,
                        &credential_label,
                        None,
                        "fail",
                        Some("client_error"),
                        Some(message.clone()),
                        attempt_started_at,
                        model.as_deref(),
                    );
                    Self::log_attempt_chain(request_id, api_type, &attempts, "fail");
                    self.finish_attempt(&mut ctx);
                    return Err(Self::traced_error(message, &attempts));
                }
                names
            };
            let mut region_candidates = vec![attempt_region_override];
            if berserk_plan.region_rotation_active() {
                for candidate_index in 0..berserk_plan.region_slots() {
                    let candidate = berserk_plan.region_at_for_profile(
                        &credential_region,
                        profile_arn_for_region.as_deref(),
                        candidate_index,
                    );
                    if candidate.is_some() && !region_candidates.contains(&candidate) {
                        region_candidates.push(candidate);
                    }
                }
            }
            let route_candidates = region_candidates
                .into_iter()
                .flat_map(|region| {
                    endpoint_candidates
                        .iter()
                        .cloned()
                        .map(move |endpoint| (endpoint, region))
                })
                .collect::<Vec<_>>();
            if berserk_plan.active()
                && let Some(budget) = inference_attempt_budget
            {
                // Berserk's outer loop counts credential attempts, while a host/Region
                // fallback consumes additional physical sends for the same credential.
                // Expand the shared budget by the actual route width so a valid fallback
                // cannot be truncated at the credential-attempt limit.
                budget.raise_max_attempts_for_berserk(
                    max_retries
                        .saturating_mul(route_candidates.len().max(1))
                        .saturating_add(usize::from(preserve_external_attempt))
                        .min(u32::MAX as usize) as u32,
                );
            }
            let mut route_index = 0usize;
            let mut route_outcome = None;
            while route_index < route_candidates.len() {
                let (endpoint_name, route_region_override) = &route_candidates[route_index];
                let endpoint = self
                    .endpoints
                    .get(endpoint_name)
                    .cloned()
                    .expect("endpoint candidates only contain registered endpoints");
                let rctx = RequestContext {
                    credentials: &ctx.credentials,
                    token: &ctx.token,
                    machine_id: &machine_id,
                    config: &config,
                    region_override: *route_region_override,
                };
                let url = endpoint.api_url(&rctx);
                let body = crate::http_client::maybe_compress_json_whitespace(
                    endpoint.transform_api_body(
                        refreshed_request_body.as_deref().unwrap_or(request_body),
                        &rctx,
                    ),
                    config.compression.enabled && config.compression.whitespace_compression,
                );
                let body_weight = kiro_payload_weight(&body);
                if should_log_upstream_body_size_at_info(body_weight, &config) {
                    tracing::info!(
                        request_id,
                        api_type,
                        endpoint = endpoint.name(),
                        credential_id = ctx.id,
                        credential_label = %credential_label,
                        attempt = total_send_attempts + 1,
                        max_retries,
                        upstream_body_bytes = body.len(),
                        upstream_body_weight = body_weight,
                        upstream_body_weight_limit = config.payload_guard_kiro_max_weight,
                        model = model.as_deref(),
                        conversation_id = conversation_id.as_deref(),
                        pre_endpoint_body_bytes = request_body.len(),
                        compression_enabled = config.compression.enabled
                            && config.compression.whitespace_compression,
                        "Kiro upstream request body size"
                    );
                } else {
                    tracing::debug!(
                        request_id,
                        api_type,
                        endpoint = endpoint.name(),
                        credential_id = ctx.id,
                        credential_label = %credential_label,
                        attempt = total_send_attempts + 1,
                        max_retries,
                        upstream_body_bytes = body.len(),
                        upstream_body_weight = body_weight,
                        upstream_body_weight_limit = config.payload_guard_kiro_max_weight,
                        model = model.as_deref(),
                        conversation_id = conversation_id.as_deref(),
                        pre_endpoint_body_bytes = request_body.len(),
                        compression_enabled = config.compression.enabled
                            && config.compression.whitespace_compression,
                        "Kiro upstream request body size"
                    );
                }
                let base = client
                    .post(&url)
                    .body(body)
                    .header("content-type", endpoint.content_type())
                    .header("Connection", "close");
                let request = endpoint.decorate_api(base, &rctx);
                let current_send_attempt = total_send_attempts;
                capture_upstream_request(
                    request_id,
                    "api",
                    current_send_attempt,
                    ctx.id,
                    endpoint.name(),
                    route_region_override.unwrap_or(&credential_region),
                    &config,
                    &request,
                );

                if let Err(error) = self.token_manager.validate_selected_dispatch(
                    ctx.id,
                    model.as_deref(),
                    inference_attempt_budget.and_then(|budget| budget.dispatch_route()),
                ) {
                    Self::push_attempt(
                        &mut attempts,
                        attempt,
                        ctx.id,
                        &credential_label,
                        None,
                        "skip",
                        Some("selected_dispatch_revoked"),
                        Some(error.to_string()),
                        attempt_started_at,
                        model.as_deref(),
                    );
                    last_scheduler_error_kind = Some(error.kind());
                    last_error = Some(error.into());
                    excluded_ids.insert(ctx.id);
                    self.finish_attempt(&mut ctx);
                    revoked_selections += 1;
                    if revoked_selections >= total_credentials {
                        break 'credential_attempt;
                    }
                    // The fence consumes no physical send. Reuse the selection slot while
                    // preserving all earlier sends and the original shared budget/deadline.
                    next_attempt = next_attempt.saturating_sub(1);
                    continue 'credential_attempt;
                }
                if let Some(budget) = inference_attempt_budget {
                    if let Err(rejection) = budget.reserve(
                        InferenceAttemptKind::LocalCredential,
                        u32::from(preserve_external_attempt),
                    ) {
                        tracing::warn!(
                            request_id,
                            credential_id = ctx.id,
                            credential_label = %credential_label,
                            endpoint = endpoint.name(),
                            rejection = ?rejection,
                            "shared inference attempt policy rejected local upstream send"
                        );
                        self.finish_attempt(&mut ctx);
                        return Err(Self::inference_attempt_rejected_error(rejection, &attempts));
                    }
                    budget.attribution().begin_send(
                        current_send_attempt + 1,
                        ctx.id,
                        &credential_label,
                    );
                }
                total_send_attempts = total_send_attempts.saturating_add(1);

                if route_index == 0 {
                    apply_account_protection_request_jitter(&config).await;
                    self.apply_upstream_request_pacing(&config).await;
                }

                let upstream_header_started_at = Instant::now();
                let result = send_with_response_header_timeout(
                    request,
                    config.kiro_upstream_response_timeout_secs,
                )
                .await;
                if let Some(budget) = inference_attempt_budget {
                    budget.record_upstream_header_wait(upstream_header_started_at.elapsed());
                }

                let can_fallback = route_index + 1 < route_candidates.len()
                    && max_sends.is_none_or(|limit| total_send_attempts < limit)
                    && inference_attempt_budget
                        .is_none_or(|budget| !budget.snapshot().downstream_committed);
                match result {
                    Err(error) if can_fallback => {
                        let identity_source =
                            refreshed_request_body.as_deref().unwrap_or(request_body);
                        if let Some(refreshed) = refresh_kiro_request_identity(identity_source) {
                            Self::push_attempt(
                                &mut attempts,
                                attempt,
                                ctx.id,
                                &credential_label,
                                None,
                                "retry",
                                Some("endpoint_transport_failure"),
                                Some(format!(
                                    "endpoint {} / Region {} 传输失败，切换到 endpoint {} / Region {}: {}",
                                    endpoint.name(),
                                    route_region_override.unwrap_or(&credential_region),
                                    route_candidates[route_index + 1].0,
                                    route_candidates[route_index + 1]
                                        .1
                                        .unwrap_or(&credential_region),
                                    Self::api_transport_failure_diagnostic(
                                        Self::send_failure_kind(&error)
                                    )
                                )),
                                attempt_started_at,
                                model.as_deref(),
                            );
                            refreshed_request_body = Some(refreshed);
                            tracing::warn!(
                                request_id,
                                credential_id = ctx.id,
                                endpoint = endpoint.name(),
                                region = route_region_override.unwrap_or(&credential_region),
                                next_endpoint = route_candidates[route_index + 1].0,
                                next_region = route_candidates[route_index + 1]
                                    .1
                                    .unwrap_or(&credential_region),
                                cause = %crate::http_client::send_error_cause(&error),
                                "Kiro route transport failure; retrying the same credential"
                            );
                            route_index += 1;
                            continue;
                        }
                        route_outcome = Some((
                            Err(error),
                            endpoint,
                            upstream_header_started_at,
                            current_send_attempt,
                        ));
                        break;
                    }
                    Ok(response)
                        if can_fallback
                            // Kiro uses HTTP 500 for structured request/model errors, and 503
                            // bodies may carry the same semantics. Keep both with the response
                            // classifier; only the unambiguous gateway statuses enter route fallback.
                            && matches!(response.status().as_u16(), 502 | 504) =>
                    {
                        let status = response.status();
                        let identity_source =
                            refreshed_request_body.as_deref().unwrap_or(request_body);
                        if let Some(refreshed) = refresh_kiro_request_identity(identity_source) {
                            capture_upstream_response(
                                request_id,
                                "api",
                                current_send_attempt,
                                ctx.id,
                                endpoint.name(),
                                route_region_override.unwrap_or(&credential_region),
                                &config,
                                &response,
                                upstream_header_started_at.elapsed(),
                            );
                            Self::push_attempt(
                                &mut attempts,
                                attempt,
                                ctx.id,
                                &credential_label,
                                Some(status),
                                "retry",
                                Some("endpoint_gateway_failure"),
                                Some(format!(
                                    "endpoint {} / Region {} 返回 HTTP {}，切换到 endpoint {} / Region {}",
                                    endpoint.name(),
                                    route_region_override.unwrap_or(&credential_region),
                                    status.as_u16(),
                                    route_candidates[route_index + 1].0,
                                    route_candidates[route_index + 1]
                                        .1
                                        .unwrap_or(&credential_region)
                                )),
                                attempt_started_at,
                                model.as_deref(),
                            );
                            refreshed_request_body = Some(refreshed);
                            tracing::warn!(
                                request_id,
                                credential_id = ctx.id,
                                endpoint = endpoint.name(),
                                region = route_region_override.unwrap_or(&credential_region),
                                next_endpoint = route_candidates[route_index + 1].0,
                                next_region = route_candidates[route_index + 1]
                                    .1
                                    .unwrap_or(&credential_region),
                                upstream_status = status.as_u16(),
                                "Kiro route gateway failure; retrying the same credential"
                            );
                            route_index += 1;
                            continue;
                        }
                        route_outcome = Some((
                            Ok(response),
                            endpoint,
                            upstream_header_started_at,
                            current_send_attempt,
                        ));
                        break;
                    }
                    Ok(response)
                        if can_fallback
                            && response.status().as_u16() == 429
                            && self.feature_config_downgrade_eligible(
                                endpoint.name(),
                                route_candidates[route_index + 1].0.as_str(),
                                &config,
                            ) =>
                    {
                        // P1：旧 wire 的 USER_REQUEST_RATE_EXCEEDED 429 是「账号已迁移」信号，
                        // 不是普通限流：复查旗标后在同一账号内降级切 cli-responses 重发，
                        // 不写账号冷却、不排除账号（账号调度语义不变）。
                        let status = response.status();
                        let headers = response.headers().clone();
                        let drained_body = response_text_with_limit_and_body_timeout(
                            response,
                            config.kiro_upstream_response_timeout_secs,
                            PROVIDER_DIAGNOSTIC_BODY_MAX_BYTES,
                        );
                        let body = (drained_body.await).unwrap_or_default();
                        let migration_signal = is_user_request_rate_exceeded(&body);
                        let rebuilt = Self::rebuild_response_with_body(status, headers, body);
                        let identity_source =
                            refreshed_request_body.as_deref().unwrap_or(request_body);
                        let downgrade_confirmed = migration_signal
                            && self
                                .recheck_feature_config_flag(&ctx, &config, &machine_id)
                                .await
                                == Some(FeatureConfigState::CreateResponseEnabled);
                        if downgrade_confirmed
                            && let Some(refreshed) = refresh_kiro_request_identity(identity_source)
                        {
                            capture_upstream_response(
                                request_id,
                                "api",
                                current_send_attempt,
                                ctx.id,
                                endpoint.name(),
                                route_region_override.unwrap_or(&credential_region),
                                &config,
                                &rebuilt,
                                upstream_header_started_at.elapsed(),
                            );
                            Self::push_attempt(
                                &mut attempts,
                                attempt,
                                ctx.id,
                                &credential_label,
                                Some(status),
                                "retry",
                                Some("create_response_feature_downgrade"),
                                Some(format!(
                                    "endpoint {} 收到 USER_REQUEST_RATE_EXCEEDED（HTTP {}），旗标命中 create_response，降级到 endpoint {} 重发",
                                    endpoint.name(),
                                    status.as_u16(),
                                    route_candidates[route_index + 1].0,
                                )),
                                attempt_started_at,
                                model.as_deref(),
                            );
                            refreshed_request_body = Some(refreshed);
                            tracing::warn!(
                                request_id,
                                credential_id = ctx.id,
                                endpoint = endpoint.name(),
                                region = route_region_override.unwrap_or(&credential_region),
                                next_endpoint = route_candidates[route_index + 1].0,
                                upstream_status = status.as_u16(),
                                "Kiro legacy 429 indicates the account migrated to CreateResponse; downgrading this request to cli-responses"
                            );
                            route_index += 1;
                            continue;
                        }
                        // 非迁移信号（普通限流/容量/风控）或复查未确认：按普通限流处理。
                        route_outcome = Some((
                            Ok(rebuilt),
                            endpoint,
                            upstream_header_started_at,
                            current_send_attempt,
                        ));
                        break;
                    }
                    result => {
                        route_outcome = Some((
                            result,
                            endpoint,
                            upstream_header_started_at,
                            current_send_attempt,
                        ));
                        break;
                    }
                }
            }
            let (response_result, endpoint, upstream_header_started_at, response_attempt) =
                route_outcome.expect("the route loop always breaks with an outcome");
            let response = match response_result {
                Ok(resp) => resp,
                Err(e) => {
                    let failure_kind = Self::send_failure_kind(&e);
                    let message = Self::api_transport_failure_diagnostic(failure_kind);
                    tracing::warn!(
                        credential_id = ctx.id,
                        credential_label = %credential_label,
                        failure_class = failure_kind.as_error_type(),
                        attempt = attempt + 1,
                        max_retries,
                        cause = %crate::http_client::send_error_cause(&e),
                        "Kiro API upstream send failed"
                    );
                    // 网络错误通常是上游/链路瞬态问题，不禁用凭据；若本机内存态存在备选，
                    // 仅在当前请求内临时排除失败账号，避免重试链反复命中同一账号。
                    Self::push_attempt(
                        &mut attempts,
                        attempt,
                        ctx.id,
                        &credential_label,
                        None,
                        "retry",
                        Some(failure_kind.as_error_type()),
                        Some(message.clone()),
                        attempt_started_at,
                        model.as_deref(),
                    );
                    last_error = Some(anyhow::anyhow!(message.clone()));
                    let cooldown = if self.cools_down_for(ctx.id, failure_kind, &ctx.credentials) {
                        self.token_manager.report_transient_failure_kind(
                            ctx.id,
                            model.as_deref(),
                            failure_kind
                                .transient_failure_kind()
                                .unwrap_or(TransientFailureKind::Network),
                            None,
                            failure_kind.scheduler_reason(),
                        )
                    } else {
                        Self::log_upstream_fault_without_cooldown(
                            ctx.id,
                            &credential_label,
                            failure_kind,
                        );
                        Ok(true)
                    };
                    if let Err(err) = cooldown {
                        let final_message = format!(
                            "{} API 请求发送失败（{}，调度状态写入失败）: {}",
                            api_type, credential_context, err
                        );
                        if let Some(last) = attempts.last_mut() {
                            last.action = "fail".to_string();
                            last.error_type = Some("scheduler_state_error".to_string());
                            last.error_message = Some(final_message.clone());
                        }
                        Self::log_attempt_chain(request_id, api_type, &attempts, "fail");
                        self.finish_attempt(&mut ctx);
                        return Err(Self::traced_error(final_message, &attempts));
                    }
                    self.maybe_exclude_after_soft_failure(
                        conversation_id.as_deref(),
                        model.as_deref(),
                        ctx.id,
                        &credential_label,
                        &mut excluded_ids,
                    );
                    let retry_target_available = self.maybe_exclude_after_transient_failure(
                        model.as_deref(),
                        ctx.id,
                        &credential_label,
                        &mut excluded_ids,
                        acquire_mode.waits_for_capacity(),
                    );
                    self.finish_attempt(&mut ctx);
                    if attempt + 1 < max_retries && retry_target_available {
                        let identity_refreshed = Self::refresh_request_identity_for_retry(
                            &mut refreshed_request_body,
                            request_body,
                            request_id,
                        );
                        if identity_refreshed {
                            Self::wait_before_retry(attempt, inference_attempt_budget, &attempts)
                                .await?;
                            continue;
                        }
                        if let Some(last) = attempts.last_mut() {
                            last.action = "fail".to_string();
                            last.error_type = Some("identity_refresh_failed".to_string());
                            last.error_message =
                                Some("无法生成新的 conversation identity，禁止重放".to_string());
                        }
                    }
                    if let Some(last) = attempts.last_mut() {
                        last.action = "fail".to_string();
                    }
                    Self::log_attempt_chain(request_id, api_type, &attempts, "fail");
                    return Err(Self::traced_error(message, &attempts));
                }
            };

            capture_upstream_response(
                request_id,
                "api",
                response_attempt,
                ctx.id,
                endpoint.name(),
                route_candidates[route_index]
                    .1
                    .unwrap_or(&credential_region),
                &config,
                &response,
                upstream_header_started_at.elapsed(),
            );
            let status = response.status();
            let retry_after = Self::retry_after_duration(response.headers());

            let content_kind = Self::upstream_content_kind(&response);

            // A 200 response header is not a successful inference. The body parser owns the
            // terminal success decision, so the provider records only a pending header outcome.
            //
            // The legacy IDE endpoint can return a binary AWS EventStream while labeling the
            // response as `application/json`. This is valid Kiro behavior observed in production
            // for social accounts: the body starts with an EventStream prelude and contains
            // assistantResponseEvent/contextUsageEvent/meteringEvent frames. Let the downstream
            // stream/non-stream handlers sniff the body bytes: binary frames pass through to the
            // EventStream decoder, while real JSON error envelopes are still rejected before any
            // downstream success is committed.
            if status.is_success()
                && matches!(
                    content_kind,
                    UpstreamContentKind::EventStream
                        | UpstreamContentKind::Sse
                        | UpstreamContentKind::Json
                )
            {
                return Ok(ApiCallResponse {
                    response,
                    credential_id: ctx.id,
                    in_flight_lease: ctx.take_in_flight_lease(),
                    session_id: conversation_id.clone(),
                    model: model.clone(),
                    sticky_bound: ctx.sticky_bound,
                    fallback_from_sticky: ctx.fallback_from_sticky,
                    attempts: {
                        Self::push_attempt(
                            &mut attempts,
                            attempt,
                            ctx.id,
                            &credential_label,
                            Some(status),
                            "response_headers_received",
                            None::<&str>,
                            None::<String>,
                            attempt_started_at,
                            model.as_deref(),
                        );
                        Self::log_attempt_chain(
                            request_id,
                            api_type,
                            &attempts,
                            "response_headers_received",
                        );
                        attempts
                    },
                    started_at: attempt_started_at,
                });
            }

            // Error and non-eventstream bodies are classification inputs only. They never leave
            // this scope through logs, attempt attribution, scheduler state, or provider errors.
            let upstream_body = match Self::read_upstream_body_strict(
                response,
                config.kiro_upstream_response_timeout_secs,
                PROVIDER_DIAGNOSTIC_BODY_MAX_BYTES,
            )
            .await
            {
                Ok(body) => {
                    capture_upstream_error_body(
                        request_id,
                        "api",
                        attempt,
                        ctx.id,
                        endpoint.name(),
                        route_candidates[route_index]
                            .1
                            .unwrap_or(&credential_region),
                        &config,
                        status,
                        &body,
                    );
                    body
                }
                Err(read_failure) => {
                    let message = Self::api_failure_diagnostic(
                        read_failure.kind,
                        status,
                        read_failure.body_bytes,
                        retry_after,
                        Some(content_kind),
                        None,
                    );
                    tracing::warn!(
                        credential_id = ctx.id,
                        credential_label = %credential_label,
                        failure_class = read_failure.kind.as_error_type(),
                        upstream_status = status.as_u16(),
                        body_bytes = ?read_failure.body_bytes,
                        attempt = attempt + 1,
                        max_retries,
                        "Kiro API upstream response body could not be validated"
                    );
                    let mut can_retry =
                        read_failure.kind.is_retryable() && attempt + 1 < max_retries;
                    Self::push_attempt(
                        &mut attempts,
                        attempt,
                        ctx.id,
                        &credential_label,
                        Some(status),
                        if can_retry { "retry" } else { "fail" },
                        Some(read_failure.kind.as_error_type()),
                        Some(message.clone()),
                        attempt_started_at,
                        model.as_deref(),
                    );
                    let cools_down =
                        self.cools_down_for(ctx.id, read_failure.kind, &ctx.credentials);
                    if !cools_down {
                        Self::log_upstream_fault_without_cooldown(
                            ctx.id,
                            &credential_label,
                            read_failure.kind,
                        );
                    }
                    if let Some(transient_kind) = read_failure
                        .kind
                        .transient_failure_kind()
                        .filter(|_| cools_down)
                        && let Err(err) = self.token_manager.report_transient_failure_kind(
                            ctx.id,
                            model.as_deref(),
                            transient_kind,
                            retry_after,
                            read_failure.kind.scheduler_reason(),
                        )
                    {
                        let final_message = format!(
                            "{} API 响应读取失败（{}，调度状态写入失败）: {}",
                            api_type, credential_context, err
                        );
                        if let Some(last) = attempts.last_mut() {
                            last.action = "fail".to_string();
                            last.error_type = Some("scheduler_state_error".to_string());
                            last.error_message = Some(final_message.clone());
                        }
                        Self::log_attempt_chain(request_id, api_type, &attempts, "fail");
                        self.finish_attempt(&mut ctx);
                        return Err(Self::traced_error(final_message, &attempts));
                    }
                    self.maybe_exclude_after_soft_failure(
                        conversation_id.as_deref(),
                        model.as_deref(),
                        ctx.id,
                        &credential_label,
                        &mut excluded_ids,
                    );
                    let retry_target_available = self.maybe_exclude_after_transient_failure(
                        model.as_deref(),
                        ctx.id,
                        &credential_label,
                        &mut excluded_ids,
                        acquire_mode.waits_for_capacity(),
                    );
                    can_retry &= retry_target_available;
                    self.finish_attempt(&mut ctx);
                    if can_retry {
                        let identity_refreshed = Self::refresh_request_identity_for_retry(
                            &mut refreshed_request_body,
                            request_body,
                            request_id,
                        );
                        if identity_refreshed {
                            last_error = Some(anyhow::anyhow!(message));
                            Self::wait_before_retry(attempt, inference_attempt_budget, &attempts)
                                .await?;
                            continue;
                        }
                        if let Some(last) = attempts.last_mut() {
                            last.action = "fail".to_string();
                            last.error_type = Some("identity_refresh_failed".to_string());
                            last.error_message =
                                Some("无法生成新的 conversation identity，禁止重放".to_string());
                        }
                    }
                    if let Some(last) = attempts.last_mut() {
                        last.action = "fail".to_string();
                    }
                    Self::log_attempt_chain(request_id, api_type, &attempts, "fail");
                    return Err(Self::traced_error(message, &attempts));
                }
            };
            let body_bytes = upstream_body.bytes;
            let body = upstream_body.text;
            if !status.is_success()
                && route_index + 1 < route_candidates.len()
                && max_sends.is_none_or(|limit| total_send_attempts < limit)
                && inference_attempt_budget
                    .is_none_or(|budget| !budget.snapshot().downstream_committed)
                && Self::endpoint_route_fallback_eligible(
                    endpoint.name(),
                    status,
                    &body,
                    content_kind,
                )
            {
                let identity_source = refreshed_request_body.as_deref().unwrap_or(request_body);
                if let Some(refreshed) = refresh_kiro_request_identity(identity_source) {
                    route_index += 1;
                    let next_endpoint = route_candidates[route_index].0.clone();
                    let next_region = route_candidates[route_index]
                        .1
                        .unwrap_or(&credential_region);
                    Self::push_attempt(
                        &mut attempts,
                        attempt,
                        ctx.id,
                        &credential_label,
                        Some(status),
                        "retry",
                        Some("endpoint_incompatible"),
                        Some(format!(
                            "endpoint {} 拒绝请求（HTTP {}），切换到 endpoint {} / Region {} 重发",
                            endpoint.name(),
                            status.as_u16(),
                            next_endpoint,
                            next_region
                        )),
                        attempt_started_at,
                        model.as_deref(),
                    );
                    refreshed_request_body = Some(refreshed);
                    tracing::warn!(
                        request_id,
                        credential_id = ctx.id,
                        endpoint = endpoint.name(),
                        region = route_candidates[route_index - 1]
                            .1
                            .unwrap_or(&credential_region),
                        upstream_status = status.as_u16(),
                        next_endpoint,
                        next_region,
                        "Kiro endpoint rejected the request; retrying the same credential on the next endpoint"
                    );
                    continue;
                }
            }
            if status.is_success() {
                let failure_kind = Self::classify_non_eventstream_body(&body, content_kind);
                let body_kind = if serde_json::from_str::<serde_json::Value>(&body).is_ok() {
                    "json_unexpected_body"
                } else if body.trim().is_empty() {
                    "empty"
                } else {
                    "non_eventstream_success_body"
                };
                let error_metadata = Self::upstream_body_diagnostics_metadata(
                    "provider_2xx_non_eventstream",
                    content_kind,
                    &body,
                    body_kind,
                );
                let message = Self::api_failure_diagnostic(
                    failure_kind,
                    status,
                    Some(body_bytes),
                    retry_after,
                    Some(content_kind),
                    Some("non_eventstream"),
                );
                let mut can_retry = failure_kind.is_retryable() && attempt + 1 < max_retries;
                tracing::warn!(
                    credential_id = ctx.id,
                    credential_label = %credential_label,
                    failure_class = failure_kind.as_error_type(),
                    upstream_status = status.as_u16(),
                    body_bytes,
                    content_type = content_kind.as_str(),
                    attempt = attempt + 1,
                    max_retries,
                    "Kiro API returned a non-eventstream success response"
                );
                Self::push_attempt(
                    &mut attempts,
                    attempt,
                    ctx.id,
                    &credential_label,
                    Some(status),
                    if can_retry { "retry" } else { "fail" },
                    Some(failure_kind.as_error_type()),
                    Some(message.clone()),
                    attempt_started_at,
                    model.as_deref(),
                );
                Self::attach_raw_upstream_error(&mut attempts, status, content_kind, &body);
                let cools_down = self.cools_down_for(ctx.id, failure_kind, &ctx.credentials);
                if !cools_down {
                    Self::log_upstream_fault_without_cooldown(
                        ctx.id,
                        &credential_label,
                        failure_kind,
                    );
                }
                if let Some(transient_kind) =
                    failure_kind.transient_failure_kind().filter(|_| cools_down)
                    && let Err(err) = self.token_manager.report_transient_failure_kind(
                        ctx.id,
                        model.as_deref(),
                        transient_kind,
                        retry_after,
                        failure_kind.scheduler_reason(),
                    )
                {
                    let final_message = format!(
                        "{} API 非 eventstream 响应（{}，调度状态写入失败）: {}",
                        api_type, credential_context, err
                    );
                    if let Some(last) = attempts.last_mut() {
                        last.action = "fail".to_string();
                        last.error_type = Some("scheduler_state_error".to_string());
                        last.error_message = Some(final_message.clone());
                    }
                    Self::log_attempt_chain(request_id, api_type, &attempts, "fail");
                    self.finish_attempt(&mut ctx);
                    return Err(Self::traced_error(final_message, &attempts));
                }
                self.finish_attempt(&mut ctx);
                if can_retry {
                    self.maybe_exclude_after_soft_failure(
                        conversation_id.as_deref(),
                        model.as_deref(),
                        ctx.id,
                        &credential_label,
                        &mut excluded_ids,
                    );
                    let retry_target_available = self.maybe_exclude_after_transient_failure(
                        model.as_deref(),
                        ctx.id,
                        &credential_label,
                        &mut excluded_ids,
                        acquire_mode.waits_for_capacity(),
                    );
                    can_retry &= retry_target_available;
                    last_error = Some(anyhow::anyhow!(message.clone()));
                    if can_retry {
                        Self::wait_before_retry(attempt, inference_attempt_budget, &attempts)
                            .await?;
                        continue;
                    }
                    if let Some(last) = attempts.last_mut() {
                        last.action = "fail".to_string();
                    }
                }
                Self::log_attempt_chain(request_id, api_type, &attempts, "fail");
                return Err(Self::traced_error_with_metadata(
                    message,
                    &attempts,
                    error_metadata,
                ));
            }

            if let Some(risk_reason) = Self::detect_risk_control_error(status, &body) {
                let risk_reason_token = Self::risk_control_reason_token(risk_reason);
                if Self::should_downgrade_rate_limit_risk_to_cooldown(
                    status,
                    risk_reason,
                    &ctx.credentials,
                ) {
                    let message = Self::api_failure_diagnostic(
                        ApiUpstreamFailureKind::RateLimit,
                        status,
                        Some(body_bytes),
                        retry_after,
                        Some(content_kind),
                        Some("rate_limit_risk_control"),
                    );
                    tracing::warn!(
                        credential_id = ctx.id,
                        credential_label = %credential_label,
                        risk_reason = risk_reason_token,
                        upstream_status = status.as_u16(),
                        body_bytes,
                        attempt = attempt + 1,
                        max_retries,
                        "Kiro API rate-limit risk control entered credential cooldown"
                    );
                    Self::push_attempt(
                        &mut attempts,
                        attempt,
                        ctx.id,
                        &credential_label,
                        Some(status),
                        "rate_limit_cooldown_retry",
                        Some("rate_limit_risk_control"),
                        Some(message.clone()),
                        attempt_started_at,
                        model.as_deref(),
                    );
                    Self::attach_raw_upstream_error(&mut attempts, status, content_kind, &body);
                    last_error = Some(anyhow::anyhow!(message.clone()));
                    if let Err(err) = self.token_manager.report_transient_failure_kind(
                        ctx.id,
                        model.as_deref(),
                        TransientFailureKind::RateLimit,
                        retry_after,
                        "api_rate_limit_risk_control",
                    ) {
                        let final_message = format!(
                            "{} API 请求失败（{}，调度状态写入失败）: {}",
                            api_type, credential_context, err
                        );
                        if let Some(last) = attempts.last_mut() {
                            last.action = "fail".to_string();
                            last.error_type = Some("scheduler_state_error".to_string());
                            last.error_message = Some(final_message.clone());
                        }
                        Self::log_attempt_chain(request_id, api_type, &attempts, "fail");
                        self.finish_attempt(&mut ctx);
                        return Err(Self::traced_error(final_message, &attempts));
                    }
                    self.maybe_exclude_after_soft_failure(
                        conversation_id.as_deref(),
                        model.as_deref(),
                        ctx.id,
                        &credential_label,
                        &mut excluded_ids,
                    );
                    let retry_target_available = self.maybe_exclude_after_transient_failure(
                        model.as_deref(),
                        ctx.id,
                        &credential_label,
                        &mut excluded_ids,
                        acquire_mode.waits_for_capacity(),
                    );
                    self.finish_attempt(&mut ctx);
                    if attempt + 1 < max_retries && retry_target_available {
                        Self::wait_before_retry(attempt, inference_attempt_budget, &attempts)
                            .await?;
                        continue;
                    }
                    if let Some(last) = attempts.last_mut() {
                        last.action = "fail".to_string();
                    }
                    Self::log_attempt_chain(request_id, api_type, &attempts, "fail");
                    return Err(Self::traced_error(message, &attempts));
                }

                let message = Self::api_failure_diagnostic(
                    ApiUpstreamFailureKind::RiskControl,
                    status,
                    Some(body_bytes),
                    retry_after,
                    Some(content_kind),
                    Some(risk_reason_token),
                );
                tracing::error!(
                    credential_id = ctx.id,
                    credential_label = %credential_label,
                    risk_reason = risk_reason_token,
                    upstream_status = status.as_u16(),
                    body_bytes,
                    attempt = attempt + 1,
                    max_retries,
                    "Kiro API credential entered a terminal risk-control state"
                );
                let risk_outcome = self.token_manager.report_risk_controlled_outcome_deferred(
                    ctx.id,
                    risk_reason,
                    message.clone(),
                );
                if let Some(session_id) = conversation_id.as_deref() {
                    self.token_manager
                        .unbind_session_if_bound_to_deferred(session_id, ctx.id);
                }
                if !risk_outcome.can_retry_local() {
                    let final_message = if risk_outcome.circuit_open {
                        format!(
                            "{} local_pool_risk_circuit_open=true retry_after_secs={} 本地账号池风险保护已打开",
                            message,
                            risk_outcome.retry_after_secs.unwrap_or(1)
                        )
                    } else {
                        format!("{} all_credentials_exhausted=true 所有账号已用尽", message)
                    };
                    Self::push_attempt(
                        &mut attempts,
                        attempt,
                        ctx.id,
                        &credential_label,
                        Some(status),
                        "fail",
                        Some("risk_control"),
                        Some(final_message.clone()),
                        attempt_started_at,
                        model.as_deref(),
                    );
                    Self::attach_raw_upstream_error(&mut attempts, status, content_kind, &body);
                    Self::log_attempt_chain(request_id, api_type, &attempts, "fail");
                    self.finish_attempt(&mut ctx);
                    return if risk_outcome.circuit_open {
                        Err(Self::traced_error_with_failure_kind(
                            final_message,
                            &attempts,
                            KiroCallFailureKind::LocalPoolRiskCircuitOpen,
                        ))
                    } else {
                        Err(Self::traced_error(final_message, &attempts))
                    };
                }
                Self::push_attempt(
                    &mut attempts,
                    attempt,
                    ctx.id,
                    &credential_label,
                    Some(status),
                    "disable_and_retry",
                    Some("risk_control"),
                    Some(message.clone()),
                    attempt_started_at,
                    model.as_deref(),
                );
                Self::attach_raw_upstream_error(&mut attempts, status, content_kind, &body);
                last_error = Some(anyhow::anyhow!(message.clone()));
                let retry_target_available = self.maybe_exclude_after_transient_failure(
                    model.as_deref(),
                    ctx.id,
                    &credential_label,
                    &mut excluded_ids,
                    acquire_mode.waits_for_capacity(),
                );
                self.finish_attempt(&mut ctx);
                if attempt + 1 < max_retries && retry_target_available {
                    continue;
                }
                if let Some(last) = attempts.last_mut() {
                    last.action = "fail".to_string();
                }
                Self::log_attempt_chain(request_id, api_type, &attempts, "fail");
                return Err(Self::traced_error(message, &attempts));
            }

            // 额度用尽：禁用凭据并故障转移。一般是 402；cli 端点（api_key 账号）返回 400
            // ServiceQuotaExceededException + reason=MONTHLY_REQUEST_COUNT，必须同样禁用，
            // 否则账号保持可调度，高 Fast 档会把流量一直钉在它上面（59138 2026-11-08）。
            if Self::is_quota_exhausted_response(endpoint.as_ref(), status, &body) {
                let message = Self::api_failure_diagnostic(
                    ApiUpstreamFailureKind::Quota,
                    status,
                    Some(body_bytes),
                    retry_after,
                    Some(content_kind),
                    None,
                );
                tracing::warn!(
                    credential_id = ctx.id,
                    credential_label = %credential_label,
                    upstream_status = status.as_u16(),
                    body_bytes,
                    attempt = attempt + 1,
                    max_retries,
                    "Kiro API credential quota is exhausted"
                );

                let has_available = self
                    .token_manager
                    .report_quota_exhausted_deferred_with_account_info_refresh(ctx.id);
                if let Some(session_id) = conversation_id.as_deref() {
                    self.token_manager
                        .unbind_session_if_bound_to_deferred(session_id, ctx.id);
                }
                if !has_available {
                    let final_message =
                        format!("{} all_credentials_exhausted=true 所有账号已用尽", message);
                    Self::push_attempt(
                        &mut attempts,
                        attempt,
                        ctx.id,
                        &credential_label,
                        Some(status),
                        "fail",
                        Some("quota_exhausted"),
                        Some(final_message.clone()),
                        attempt_started_at,
                        model.as_deref(),
                    );
                    Self::attach_raw_upstream_error(&mut attempts, status, content_kind, &body);
                    Self::log_attempt_chain(request_id, api_type, &attempts, "fail");
                    self.finish_attempt(&mut ctx);
                    return Err(Self::traced_error(final_message, &attempts));
                }

                Self::push_attempt(
                    &mut attempts,
                    attempt,
                    ctx.id,
                    &credential_label,
                    Some(status),
                    "disable_and_retry",
                    Some("quota_exhausted"),
                    Some(message.clone()),
                    attempt_started_at,
                    model.as_deref(),
                );
                Self::attach_raw_upstream_error(&mut attempts, status, content_kind, &body);
                last_error = Some(anyhow::anyhow!(message.clone()));
                self.maybe_exclude_after_soft_failure(
                    conversation_id.as_deref(),
                    model.as_deref(),
                    ctx.id,
                    &credential_label,
                    &mut excluded_ids,
                );
                self.finish_attempt(&mut ctx);
                continue;
            }

            if status.as_u16() == 402 {
                let message = Self::api_failure_diagnostic(
                    ApiUpstreamFailureKind::RateLimit,
                    status,
                    Some(body_bytes),
                    retry_after,
                    Some(content_kind),
                    Some("payment_required"),
                );
                Self::push_attempt(
                    &mut attempts,
                    attempt,
                    ctx.id,
                    &credential_label,
                    Some(status),
                    "transient_retry",
                    Some("payment_required"),
                    Some(message.clone()),
                    attempt_started_at,
                    model.as_deref(),
                );
                Self::attach_raw_upstream_error(&mut attempts, status, content_kind, &body);
                last_error = Some(anyhow::anyhow!(message.clone()));
                if let Err(err) = self.token_manager.report_transient_failure_kind(
                    ctx.id,
                    model.as_deref(),
                    TransientFailureKind::RateLimit,
                    retry_after,
                    crate::kiro::model::credentials::API_PAYMENT_REQUIRED,
                ) {
                    let final_message = format!(
                        "{} API 请求失败（{}，调度状态写入失败）: {}",
                        api_type, credential_context, err
                    );
                    Self::log_attempt_chain(request_id, api_type, &attempts, "fail");
                    self.finish_attempt(&mut ctx);
                    return Err(Self::traced_error(final_message, &attempts));
                }
                self.token_manager.request_payment_required_review(ctx.id);
                self.finish_attempt(&mut ctx);
                continue;
            }

            if let Some(reasoning_compatibility_reason) =
                Self::reasoning_compatibility_retry_reason(status, &body)
                    .filter(|_| thinking_signature_retry_body_builder.is_some())
            {
                let is_signature_retry =
                    reasoning_compatibility_reason == "THINKING_SIGNATURE_INVALID";
                if is_signature_retry && let Some(conversation_id) = conversation_id.as_deref() {
                    self.rejected_reasoning_signatures.remember(
                        conversation_id,
                        refreshed_request_body.as_deref().unwrap_or(request_body),
                    );
                }
                let first_retry_action = if is_signature_retry {
                    "thinking_signature_retry_same_credential"
                } else {
                    "reasoning_malformed_retry_same_credential"
                };
                let first_retry_error_type = if is_signature_retry {
                    "thinking_signature_invalid"
                } else {
                    "reasoning_malformed_request"
                };
                let retry_success_action = if is_signature_retry {
                    "response_headers_received_after_thinking_signature_retry"
                } else {
                    "response_headers_received_after_reasoning_malformed_retry"
                };
                let first_message = Self::api_failure_diagnostic(
                    ApiUpstreamFailureKind::InvalidRequest,
                    status,
                    Some(body_bytes),
                    retry_after,
                    Some(content_kind),
                    Some(reasoning_compatibility_reason),
                );
                Self::push_attempt(
                    &mut attempts,
                    attempt,
                    ctx.id,
                    &credential_label,
                    Some(status),
                    first_retry_action,
                    Some(first_retry_error_type),
                    Some(first_message),
                    attempt_started_at,
                    model.as_deref(),
                );
                Self::attach_raw_upstream_error(&mut attempts, status, content_kind, &body);

                // An explicit caller send cap remains authoritative. Do not use `max_retries`
                // here: it may have been reduced by `preserve_external_attempt`, while this
                // terminal compatibility retry deliberately reserves with `preserve=0` and
                // cannot subsequently fall back to the external pool.
                if max_sends.is_some_and(|limit| total_send_attempts >= limit) {
                    if let Some(last) = attempts.last_mut() {
                        last.action = "thinking_signature_retry_send_limit_rejected".to_string();
                    }
                    let message = Self::thinking_signature_retry_failure_diagnostic(
                        "thinking_signature_retry_send_limit_exhausted",
                        None,
                        None,
                    );
                    Self::log_attempt_chain(request_id, api_type, &attempts, "fail");
                    self.finish_attempt(&mut ctx);
                    return Err(Self::traced_error_with_failure_kind(
                        message,
                        &attempts,
                        KiroCallFailureKind::ThinkingSignatureRetryFailed,
                    ));
                }

                if let Some(budget) = inference_attempt_budget
                    && budget.available_attempts(0) == 0
                {
                    let snapshot = budget.snapshot();
                    let rejection = if budget.policy_stopped() {
                        InferenceAttemptRejection::PolicyBlocked
                    } else if snapshot.downstream_committed {
                        InferenceAttemptRejection::DownstreamCommitted
                    } else if snapshot.consumed < snapshot.max_attempts {
                        InferenceAttemptRejection::ReservedForFallback
                    } else {
                        InferenceAttemptRejection::Exhausted
                    };
                    if let Some(last) = attempts.last_mut() {
                        last.action = "thinking_signature_retry_budget_rejected".to_string();
                    }
                    let message = Self::thinking_signature_retry_failure_diagnostic(
                        match rejection {
                            InferenceAttemptRejection::PolicyBlocked => "request_screening_blocked",
                            InferenceAttemptRejection::Exhausted => {
                                "thinking_signature_retry_budget_exhausted"
                            }
                            InferenceAttemptRejection::ReservedForFallback => {
                                "thinking_signature_retry_budget_reserved"
                            }
                            InferenceAttemptRejection::DownstreamCommitted => {
                                "thinking_signature_retry_downstream_committed"
                            }
                        },
                        None,
                        None,
                    );
                    Self::log_attempt_chain(request_id, api_type, &attempts, "fail");
                    self.finish_attempt(&mut ctx);
                    return Err(Self::traced_error_with_failure_kind(
                        message,
                        &attempts,
                        KiroCallFailureKind::ThinkingSignatureRetryFailed,
                    ));
                }

                let retry_body_builder = match thinking_signature_retry_body_builder.take() {
                    Some(builder) => builder,
                    None => {
                        let message = Self::thinking_signature_retry_failure_diagnostic(
                            "thinking_signature_retry_builder_unavailable",
                            None,
                            None,
                        );
                        Self::log_attempt_chain(request_id, api_type, &attempts, "fail");
                        self.finish_attempt(&mut ctx);
                        return Err(Self::traced_error_with_failure_kind(
                            message,
                            &attempts,
                            KiroCallFailureKind::ThinkingSignatureRetryFailed,
                        ));
                    }
                };
                let retry_body = match retry_body_builder() {
                    Ok(body) => body,
                    Err(_) => {
                        tracing::warn!(
                            request_id,
                            credential_id = ctx.id,
                            credential_label = %credential_label,
                            "failed to build Kiro request without historical reasoningContent"
                        );
                        if let Some(last) = attempts.last_mut() {
                            last.action = "thinking_signature_retry_build_failed".to_string();
                        }
                        let message = Self::thinking_signature_retry_failure_diagnostic(
                            "thinking_signature_retry_body_build_failed",
                            None,
                            None,
                        );
                        Self::log_attempt_chain(request_id, api_type, &attempts, "fail");
                        self.finish_attempt(&mut ctx);
                        return Err(Self::traced_error_with_failure_kind(
                            message,
                            &attempts,
                            KiroCallFailureKind::ThinkingSignatureRetryFailed,
                        ));
                    }
                };

                if let Err(error) = self.token_manager.validate_selected_dispatch(
                    ctx.id,
                    model.as_deref(),
                    inference_attempt_budget.and_then(|budget| budget.dispatch_route()),
                ) {
                    Self::push_attempt(
                        &mut attempts,
                        attempt,
                        ctx.id,
                        &credential_label,
                        None,
                        "skip",
                        Some("selected_dispatch_revoked"),
                        Some(error.to_string()),
                        attempt_started_at,
                        model.as_deref(),
                    );
                    last_scheduler_error_kind = Some(error.kind());
                    last_error = Some(error.into());
                    excluded_ids.insert(ctx.id);
                    self.finish_attempt(&mut ctx);
                    revoked_selections += 1;
                    if revoked_selections >= total_credentials {
                        break 'credential_attempt;
                    }
                    // The fence consumes no physical send. Reuse the selection slot while
                    // preserving all earlier sends and the original shared budget/deadline.
                    refreshed_request_body =
                        Some(refresh_kiro_request_identity(&retry_body).unwrap_or(retry_body));
                    next_attempt = next_attempt.saturating_sub(1);
                    continue 'credential_attempt;
                }
                if let Some(budget) = inference_attempt_budget
                    && let Err(rejection) = budget.reserve(InferenceAttemptKind::LocalCredential, 0)
                {
                    if let Some(last) = attempts.last_mut() {
                        last.action = "thinking_signature_retry_budget_rejected".to_string();
                    }
                    let message = Self::thinking_signature_retry_failure_diagnostic(
                        match rejection {
                            InferenceAttemptRejection::PolicyBlocked => "request_screening_blocked",
                            InferenceAttemptRejection::Exhausted => {
                                "thinking_signature_retry_budget_exhausted"
                            }
                            InferenceAttemptRejection::ReservedForFallback => {
                                "thinking_signature_retry_budget_reserved"
                            }
                            InferenceAttemptRejection::DownstreamCommitted => {
                                "thinking_signature_retry_downstream_committed"
                            }
                        },
                        None,
                        None,
                    );
                    Self::log_attempt_chain(request_id, api_type, &attempts, "fail");
                    self.finish_attempt(&mut ctx);
                    return Err(Self::traced_error_with_failure_kind(
                        message,
                        &attempts,
                        KiroCallFailureKind::ThinkingSignatureRetryFailed,
                    ));
                }
                total_send_attempts = total_send_attempts.saturating_add(1);

                let retry_started_at = Instant::now();
                let retry_rctx = RequestContext {
                    credentials: &ctx.credentials,
                    token: &ctx.token,
                    machine_id: &machine_id,
                    config: &config,
                    // 同一次尝试内的原地重试必须沿用同一个 region，
                    // 否则重试会打到与首次请求不同的上游地址。
                    region_override: attempt_region_override,
                };
                let retry_upstream_body = crate::http_client::maybe_compress_json_whitespace(
                    endpoint.transform_api_body(&retry_body, &retry_rctx),
                    config.compression.enabled && config.compression.whitespace_compression,
                );
                let retry_base = client
                    .post(endpoint.api_url(&retry_rctx))
                    .body(retry_upstream_body)
                    .header("content-type", endpoint.content_type())
                    .header("Connection", "close");
                let retry_request = endpoint.decorate_api(retry_base, &retry_rctx);
                capture_upstream_request(
                    request_id,
                    "thinking_signature_retry",
                    attempt,
                    ctx.id,
                    endpoint.name(),
                    attempt_region_override.unwrap_or(&credential_region),
                    &config,
                    &retry_request,
                );
                let upstream_header_started_at = Instant::now();
                let retry_response_result = send_with_response_header_timeout(
                    retry_request,
                    config.kiro_upstream_response_timeout_secs,
                )
                .await;
                if let Some(budget) = inference_attempt_budget {
                    budget.record_upstream_header_wait(upstream_header_started_at.elapsed());
                }
                let retry_response = match retry_response_result {
                    Ok(response) => response,
                    Err(error) => {
                        let failure_kind = Self::send_failure_kind(&error);
                        let message = Self::thinking_signature_retry_failure_diagnostic(
                            match failure_kind {
                                ApiUpstreamFailureKind::Timeout => {
                                    "thinking_signature_retry_transport_timeout"
                                }
                                _ => "thinking_signature_retry_transport_failed",
                            },
                            None,
                            None,
                        );
                        Self::push_attempt(
                            &mut attempts,
                            attempt.saturating_add(1),
                            ctx.id,
                            &credential_label,
                            None,
                            "fail",
                            Some("thinking_signature_retry_failed"),
                            Some(message.clone()),
                            retry_started_at,
                            model.as_deref(),
                        );
                        Self::log_attempt_chain(request_id, api_type, &attempts, "fail");
                        self.finish_attempt(&mut ctx);
                        return Err(Self::traced_error_with_failure_kind(
                            message,
                            &attempts,
                            KiroCallFailureKind::ThinkingSignatureRetryFailed,
                        ));
                    }
                };
                capture_upstream_response(
                    request_id,
                    "thinking_signature_retry",
                    attempt,
                    ctx.id,
                    endpoint.name(),
                    attempt_region_override.unwrap_or(&credential_region),
                    &config,
                    &retry_response,
                    upstream_header_started_at.elapsed(),
                );
                let retry_status = retry_response.status();
                let retry_after = Self::retry_after_duration(retry_response.headers());
                let retry_content_kind = Self::upstream_content_kind(&retry_response);
                // Keep the signature-retry success gate aligned with the normal provider
                // success gate above. The legacy Kiro IDE endpoint can return a binary
                // AWS EventStream while labeling the response as application/json; handlers
                // sniff the body and still reject real JSON error envelopes before committing
                // downstream success.
                if retry_status.is_success()
                    && matches!(
                        retry_content_kind,
                        UpstreamContentKind::EventStream
                            | UpstreamContentKind::Sse
                            | UpstreamContentKind::Json
                    )
                {
                    Self::push_attempt(
                        &mut attempts,
                        attempt.saturating_add(1),
                        ctx.id,
                        &credential_label,
                        Some(retry_status),
                        retry_success_action,
                        None::<&str>,
                        None::<String>,
                        retry_started_at,
                        model.as_deref(),
                    );
                    Self::log_attempt_chain(
                        request_id,
                        api_type,
                        &attempts,
                        "response_headers_received",
                    );
                    return Ok(ApiCallResponse {
                        response: retry_response,
                        credential_id: ctx.id,
                        in_flight_lease: ctx.take_in_flight_lease(),
                        session_id: conversation_id.clone(),
                        model: model.clone(),
                        sticky_bound: ctx.sticky_bound,
                        fallback_from_sticky: ctx.fallback_from_sticky,
                        attempts,
                        started_at: attempt_started_at,
                    });
                }

                let retry_body_result = Self::read_upstream_body_strict(
                    retry_response,
                    config.kiro_upstream_response_timeout_secs,
                    PROVIDER_DIAGNOSTIC_BODY_MAX_BYTES,
                )
                .await;
                let retry_upstream_body = match retry_body_result {
                    Ok(body) => {
                        capture_upstream_error_body(
                            request_id,
                            "thinking_signature_retry",
                            attempt,
                            ctx.id,
                            endpoint.name(),
                            attempt_region_override.unwrap_or(&credential_region),
                            &config,
                            retry_status,
                            &body,
                        );
                        body
                    }
                    Err(read_failure) => {
                        let message = Self::thinking_signature_retry_failure_diagnostic(
                            "thinking_signature_retry_response_read_failed",
                            Some(retry_status),
                            read_failure.body_bytes,
                        );
                        Self::push_attempt(
                            &mut attempts,
                            attempt.saturating_add(1),
                            ctx.id,
                            &credential_label,
                            Some(retry_status),
                            "fail",
                            Some("thinking_signature_retry_failed"),
                            Some(message.clone()),
                            retry_started_at,
                            model.as_deref(),
                        );
                        Self::log_attempt_chain(request_id, api_type, &attempts, "fail");
                        self.finish_attempt(&mut ctx);
                        return Err(Self::traced_error_with_failure_kind(
                            message,
                            &attempts,
                            KiroCallFailureKind::ThinkingSignatureRetryFailed,
                        ));
                    }
                };
                if Self::is_thinking_signature_invalid_response(
                    retry_status,
                    &retry_upstream_body.text,
                ) {
                    let message = Self::api_failure_diagnostic(
                        ApiUpstreamFailureKind::InvalidRequest,
                        retry_status,
                        Some(retry_upstream_body.bytes),
                        None,
                        Some(retry_content_kind),
                        Some("THINKING_SIGNATURE_INVALID"),
                    );
                    Self::push_attempt(
                        &mut attempts,
                        attempt.saturating_add(1),
                        ctx.id,
                        &credential_label,
                        Some(retry_status),
                        "fail",
                        Some("thinking_signature_invalid"),
                        Some(message.clone()),
                        retry_started_at,
                        model.as_deref(),
                    );
                    Self::attach_raw_upstream_error(
                        &mut attempts,
                        retry_status,
                        retry_content_kind,
                        &retry_upstream_body.text,
                    );
                    Self::log_attempt_chain(request_id, api_type, &attempts, "fail");
                    self.finish_attempt(&mut ctx);
                    return Err(Self::traced_error_with_failure_kind(
                        message,
                        &attempts,
                        KiroCallFailureKind::ThinkingSignatureInvalid,
                    ));
                }

                // 与主循环相同：5xx 但实为请求体协议校验失败，换号也一样，直接按 400 失败。
                if retry_status.is_server_error()
                    && Self::is_server_error_client_validation(&retry_upstream_body.text)
                {
                    let message = Self::api_failure_diagnostic(
                        ApiUpstreamFailureKind::InvalidRequest,
                        retry_status,
                        Some(retry_upstream_body.bytes),
                        retry_after,
                        Some(retry_content_kind),
                        Some(Self::bad_request_diagnostic_reason(
                            "tool_use_format_bad_request",
                        )),
                    );
                    Self::push_attempt(
                        &mut attempts,
                        attempt.saturating_add(1),
                        ctx.id,
                        &credential_label,
                        Some(retry_status),
                        "fail",
                        Some("tool_use_format_bad_request"),
                        Some(message.clone()),
                        retry_started_at,
                        model.as_deref(),
                    );
                    Self::attach_raw_upstream_error(
                        &mut attempts,
                        retry_status,
                        retry_content_kind,
                        &retry_upstream_body.text,
                    );
                    Self::log_attempt_chain(request_id, api_type, &attempts, "fail");
                    self.finish_attempt(&mut ctx);
                    return Err(Self::traced_error(message, &attempts));
                }

                if Self::is_gateway_timeout(retry_status, &retry_upstream_body.text) {
                    let message = Self::api_failure_diagnostic(
                        ApiUpstreamFailureKind::Timeout,
                        retry_status,
                        Some(retry_upstream_body.bytes),
                        retry_after,
                        Some(retry_content_kind),
                        Some("api_gateway_timeout"),
                    );
                    Self::push_attempt(
                        &mut attempts,
                        attempt.saturating_add(1),
                        ctx.id,
                        &credential_label,
                        Some(retry_status),
                        "fail",
                        Some("gateway_timeout"),
                        Some(message.clone()),
                        retry_started_at,
                        model.as_deref(),
                    );
                    Self::attach_raw_upstream_error(
                        &mut attempts,
                        retry_status,
                        retry_content_kind,
                        &retry_upstream_body.text,
                    );
                    Self::log_attempt_chain(request_id, api_type, &attempts, "fail");
                    self.finish_attempt(&mut ctx);
                    return Err(Self::traced_error(message, &attempts));
                }

                // Compatibility retries receive real account errors too. Charge the extra
                // send to the same budget and never put an exhausted account on cooldown.
                let exhausted = Self::is_quota_exhausted_response(
                    endpoint.as_ref(),
                    retry_status,
                    &retry_upstream_body.text,
                );
                if exhausted
                    || matches!(retry_status.as_u16(), 408 | 429)
                    || retry_status.is_server_error()
                {
                    let failure_kind = match retry_status.as_u16() {
                        _ if exhausted => ApiUpstreamFailureKind::Quota,
                        408 => ApiUpstreamFailureKind::Timeout,
                        429 => ApiUpstreamFailureKind::RateLimit,
                        _ => ApiUpstreamFailureKind::Server,
                    };
                    let message = Self::api_failure_diagnostic(
                        failure_kind,
                        retry_status,
                        Some(retry_upstream_body.bytes),
                        retry_after,
                        Some(retry_content_kind),
                        Some("thinking_signature_retry"),
                    );
                    tracing::warn!(
                        credential_id = ctx.id,
                        credential_label = %credential_label,
                        failure_class = failure_kind.as_error_type(),
                        upstream_status = retry_status.as_u16(),
                        body_bytes = retry_upstream_body.bytes,
                        attempt = attempt + 2,
                        max_retries,
                        "Kiro API thinking-signature retry returned a retryable upstream status"
                    );
                    // 去掉历史 reasoning 的请求体已经通过签名校验；上游此时的 5xx/429/408
                    // 与签名无关（如 MODEL_TEMPORARILY_UNAVAILABLE 容量不足），换号重试时沿用该
                    // 请求体，并刷新会话标识。签名重试本身占用了一次发送。
                    // 签名重试多占用了一次发送：下调循环上限，后续 `attempt + 1 < max_retries`
                    // 判断仍按真实发送次数计算。
                    extra_sends = extra_sends.saturating_add(1);
                    max_retries = max_retries.saturating_sub(1);
                    if Self::is_model_temporarily_unavailable(&retry_upstream_body.text) {
                        max_retries = Self::model_unavailable_retry_limit(
                            max_retries,
                            attempt,
                            extra_sends,
                            inference_attempt_budget,
                            preserve_external_attempt,
                            max_sends,
                        );
                    }
                    let mut can_retry = attempt + 1 < max_retries;
                    if can_retry {
                        refreshed_request_body = Some(retry_body.clone());
                        can_retry = Self::refresh_request_identity_for_retry(
                            &mut refreshed_request_body,
                            &retry_body,
                            request_id,
                        );
                    }
                    Self::push_attempt(
                        &mut attempts,
                        attempt.saturating_add(1),
                        ctx.id,
                        &credential_label,
                        Some(retry_status),
                        if !can_retry {
                            "fail"
                        } else if exhausted {
                            "disable_and_retry"
                        } else {
                            "transient_retry"
                        },
                        Some(failure_kind.as_error_type()),
                        Some(message.clone()),
                        retry_started_at,
                        model.as_deref(),
                    );
                    Self::attach_raw_upstream_error(
                        &mut attempts,
                        retry_status,
                        retry_content_kind,
                        &retry_upstream_body.text,
                    );
                    let cooldown = if exhausted {
                        can_retry &= self
                            .token_manager
                            .report_quota_exhausted_deferred_with_account_info_refresh(ctx.id);
                        Ok(true)
                    } else if self.cools_down_for(ctx.id, failure_kind, &ctx.credentials) {
                        self.token_manager.report_transient_failure_kind(
                            ctx.id,
                            model.as_deref(),
                            failure_kind
                                .transient_failure_kind()
                                .expect("retryable status has a transient failure kind"),
                            retry_after,
                            failure_kind.scheduler_reason(),
                        )
                    } else {
                        Self::log_upstream_fault_without_cooldown(
                            ctx.id,
                            &credential_label,
                            failure_kind,
                        );
                        Ok(true)
                    };
                    if let Err(err) = cooldown {
                        let final_message = format!(
                            "{} API thinking-signature retry 失败（{}，调度状态写入失败）: {}",
                            api_type, credential_context, err
                        );
                        if let Some(last) = attempts.last_mut() {
                            last.action = "fail".to_string();
                            last.error_type = Some("scheduler_state_error".to_string());
                            last.error_message = Some(final_message.clone());
                        }
                        Self::log_attempt_chain(request_id, api_type, &attempts, "fail");
                        self.finish_attempt(&mut ctx);
                        return Err(Self::traced_error(final_message, &attempts));
                    }
                    self.maybe_exclude_after_soft_failure(
                        conversation_id.as_deref(),
                        model.as_deref(),
                        ctx.id,
                        &credential_label,
                        &mut excluded_ids,
                    );
                    let retry_target_available = self.maybe_exclude_after_transient_failure(
                        model.as_deref(),
                        ctx.id,
                        &credential_label,
                        &mut excluded_ids,
                        acquire_mode.waits_for_capacity(),
                    );
                    self.finish_attempt(&mut ctx);
                    if can_retry && retry_target_available {
                        last_error = Some(anyhow::anyhow!(message.clone()));
                        Self::wait_before_retry(attempt, inference_attempt_budget, &attempts)
                            .await?;
                        continue;
                    }
                    if let Some(last) = attempts.last_mut() {
                        last.action = "fail".to_string();
                    }
                    Self::log_attempt_chain(request_id, api_type, &attempts, "fail");
                    return Err(Self::traced_error(message, &attempts));
                }

                if retry_status.is_client_error() {
                    let bad_request_reason =
                        Self::classify_bad_request_reason(&retry_upstream_body.text);
                    if retry_status.as_u16() == 402 {
                        self.token_manager.request_payment_required_review(ctx.id);
                    } else if Self::should_retry_model_rejection(
                        bad_request_reason,
                        model.as_deref(),
                    ) {
                        self.refresh_account_after_model_rejection(ctx.id, model.as_deref());
                    }
                    let message = Self::api_failure_diagnostic(
                        ApiUpstreamFailureKind::InvalidRequest,
                        retry_status,
                        Some(retry_upstream_body.bytes),
                        retry_after,
                        Some(retry_content_kind),
                        Some(Self::bad_request_diagnostic_reason(bad_request_reason)),
                    );
                    Self::push_attempt(
                        &mut attempts,
                        attempt.saturating_add(1),
                        ctx.id,
                        &credential_label,
                        Some(retry_status),
                        "fail",
                        Some(ApiUpstreamFailureKind::InvalidRequest.as_error_type()),
                        Some(message.clone()),
                        retry_started_at,
                        model.as_deref(),
                    );
                    Self::attach_raw_upstream_error(
                        &mut attempts,
                        retry_status,
                        retry_content_kind,
                        &retry_upstream_body.text,
                    );
                    Self::log_attempt_chain(request_id, api_type, &attempts, "fail");
                    self.finish_attempt(&mut ctx);
                    return Err(Self::traced_error(message, &attempts));
                }

                let message = Self::thinking_signature_retry_failure_diagnostic(
                    "thinking_signature_retry_unexpected_response",
                    Some(retry_status),
                    Some(retry_upstream_body.bytes),
                );
                Self::push_attempt(
                    &mut attempts,
                    attempt.saturating_add(1),
                    ctx.id,
                    &credential_label,
                    Some(retry_status),
                    "fail",
                    Some("thinking_signature_retry_failed"),
                    Some(message.clone()),
                    retry_started_at,
                    model.as_deref(),
                );
                Self::attach_raw_upstream_error(
                    &mut attempts,
                    retry_status,
                    retry_content_kind,
                    &retry_upstream_body.text,
                );
                Self::log_attempt_chain(request_id, api_type, &attempts, "fail");
                self.finish_attempt(&mut ctx);
                return Err(Self::traced_error_with_failure_kind(
                    message,
                    &attempts,
                    KiroCallFailureKind::ThinkingSignatureRetryFailed,
                ));
            }

            // 400 Bad Request - 大多数是请求问题；模型/账号能力不匹配时允许换凭据重试。
            if status.as_u16() == 400 {
                let bad_request_reason = Self::classify_bad_request_reason(&body);
                let message = Self::api_failure_diagnostic(
                    ApiUpstreamFailureKind::InvalidRequest,
                    status,
                    Some(body_bytes),
                    retry_after,
                    Some(content_kind),
                    Some(Self::bad_request_diagnostic_reason(bad_request_reason)),
                );
                if matches!(
                    bad_request_reason,
                    "model_unavailable_bad_request"
                        | "model_invalid_bad_request"
                        | "profile_arn_bad_request"
                ) {
                    Self::log_model_region_diagnostic(
                        endpoint.name(),
                        bad_request_reason,
                        ctx.id,
                        &credential_label,
                        model.as_deref(),
                        &ctx.credentials,
                        &config,
                        status,
                        body_bytes,
                        attempt + 1,
                        max_retries,
                    );
                }
                // A fresh account-info quota guard is the only case where an otherwise opaque
                // 400 may be attributed to the selected credential. Generic malformed/tool/image
                // 400s remain fail-fast and never trigger broad fallback.
                if matches!(
                    bad_request_reason,
                    "request_body_invalid_bad_request" | "bad_request"
                ) && self
                    .token_manager
                    .is_credential_account_quota_blocked(ctx.id)
                {
                    let has_available = self
                        .token_manager
                        .report_quota_exhausted_deferred_with_account_info_refresh(ctx.id);
                    let can_retry = has_available && attempt + 1 < max_retries;
                    Self::push_attempt(
                        &mut attempts,
                        attempt,
                        ctx.id,
                        &credential_label,
                        Some(status),
                        if can_retry {
                            "quota_snapshot_retry_next"
                        } else {
                            "quota_snapshot_fail"
                        },
                        Some("credential_quota_exhausted_400"),
                        Some(message.clone()),
                        attempt_started_at,
                        model.as_deref(),
                    );
                    Self::attach_raw_upstream_error(&mut attempts, status, content_kind, &body);
                    if can_retry {
                        if let Some(session_id) = conversation_id.as_deref() {
                            self.token_manager
                                .unbind_session_if_bound_to_deferred(session_id, ctx.id);
                        }
                        excluded_ids.insert(ctx.id);
                        last_error = Some(anyhow::anyhow!(message));
                        self.finish_attempt(&mut ctx);
                        continue;
                    }
                    Self::log_attempt_chain(request_id, api_type, &attempts, "fail");
                    self.finish_attempt(&mut ctx);
                    return Err(Self::traced_error(message, &attempts));
                }
                let retry_model_rejection =
                    Self::should_retry_model_rejection(bad_request_reason, model.as_deref());
                if retry_model_rejection {
                    self.refresh_account_after_model_rejection(ctx.id, model.as_deref());
                    // Model rejections move on through the request's attempt budget, like any
                    // other account-specific failure.
                    max_retries = Self::model_unavailable_retry_limit(
                        max_retries,
                        attempt,
                        extra_sends,
                        inference_attempt_budget,
                        preserve_external_attempt,
                        max_sends,
                    );
                }
                if retry_model_rejection
                    && attempt + 1 < max_retries
                    && self.token_manager.has_alternate_usable_credential_cached(
                        model.as_deref(),
                        &excluded_ids,
                        ctx.id,
                    )
                {
                    Self::push_attempt(
                        &mut attempts,
                        attempt,
                        ctx.id,
                        &credential_label,
                        Some(status),
                        "model_unavailable_retry_next",
                        Some(bad_request_reason),
                        Some(message.clone()),
                        attempt_started_at,
                        model.as_deref(),
                    );
                    Self::attach_raw_upstream_error(&mut attempts, status, content_kind, &body);
                    if let Err(err) = self.token_manager.report_transient_failure_kind(
                        ctx.id,
                        model.as_deref(),
                        TransientFailureKind::Protocol,
                        retry_after,
                        "api_model_unavailable",
                    ) {
                        let final_message = format!(
                            "{} API 请求失败（{}，调度状态写入失败）: {}",
                            api_type, credential_context, err
                        );
                        if let Some(last) = attempts.last_mut() {
                            last.action = "fail".to_string();
                            last.error_type = Some("scheduler_state_error".to_string());
                            last.error_message = Some(final_message.clone());
                        }
                        Self::log_attempt_chain(request_id, api_type, &attempts, "fail");
                        self.finish_attempt(&mut ctx);
                        return Err(Self::traced_error(final_message, &attempts));
                    }
                    if let Some(session_id) = conversation_id.as_deref() {
                        self.token_manager
                            .unbind_session_if_bound_to_deferred(session_id, ctx.id);
                    }
                    excluded_ids.insert(ctx.id);
                    last_error = Some(anyhow::anyhow!(message));
                    self.finish_attempt(&mut ctx);
                    continue;
                }
                if bad_request_reason == "profile_arn_bad_request" {
                    self.clear_profile_arn_discovery_state(&ctx, &config, &machine_id);
                    Self::push_attempt(
                        &mut attempts,
                        attempt,
                        ctx.id,
                        &credential_label,
                        Some(status),
                        "profile_arn_retry",
                        Some(bad_request_reason),
                        Some(message.clone()),
                        attempt_started_at,
                        model.as_deref(),
                    );
                    Self::attach_raw_upstream_error(&mut attempts, status, content_kind, &body);
                    if let Err(err) = self
                        .token_manager
                        .update_credential_profile_arn_deferred(ctx.id, None)
                    {
                        tracing::warn!(
                            credential_id = ctx.id,
                            credential_label = %credential_label,
                            "profileArn 状态本地清理失败，将继续按请求级重试处理: {}",
                            err
                        );
                    }
                    if let Err(err) = self.token_manager.report_transient_failure_kind(
                        ctx.id,
                        model.as_deref(),
                        TransientFailureKind::Protocol,
                        None,
                        "api_profile_arn_invalid",
                    ) {
                        let final_message = format!(
                            "{} API 请求失败（{}，调度状态写入失败）: {}",
                            api_type, credential_context, err
                        );
                        if let Some(last) = attempts.last_mut() {
                            last.action = "fail".to_string();
                            last.error_type = Some("scheduler_state_error".to_string());
                            last.error_message = Some(final_message.clone());
                        }
                        Self::log_attempt_chain(request_id, api_type, &attempts, "fail");
                        self.finish_attempt(&mut ctx);
                        return Err(Self::traced_error(final_message, &attempts));
                    }
                    if let Some(session_id) = conversation_id.as_deref() {
                        self.token_manager
                            .unbind_session_if_bound_to_deferred(session_id, ctx.id);
                    }
                    if self.token_manager.has_alternate_usable_credential(
                        model.as_deref(),
                        &excluded_ids,
                        ctx.id,
                    ) {
                        excluded_ids.insert(ctx.id);
                    }
                    last_error = Some(anyhow::anyhow!(message));
                    self.finish_attempt(&mut ctx);
                    continue;
                }
                self.release_sticky_after_model_rejection(
                    conversation_id.as_deref(),
                    &ctx,
                    model.as_deref(),
                    bad_request_reason,
                );
                Self::push_attempt(
                    &mut attempts,
                    attempt,
                    ctx.id,
                    &credential_label,
                    Some(status),
                    "fail",
                    Some(bad_request_reason),
                    Some(message.clone()),
                    attempt_started_at,
                    model.as_deref(),
                );
                Self::attach_raw_upstream_error(&mut attempts, status, content_kind, &body);
                Self::log_attempt_chain(request_id, api_type, &attempts, "fail");
                self.finish_attempt(&mut ctx);
                return Err(Self::traced_error(message, &attempts));
            }

            // 404 Not Found - 只要 body 明确指向模型不可用/不匹配，也允许切到下一个账号。
            // A structured model rejection on Responses may use 403 or 422. Treat it
            // like a model-specific 404, never as a token failure or a blanket ban.
            if status.as_u16() == 404
                || (matches!(status.as_u16(), 403 | 422)
                    && Self::explicit_model_access_error(&body))
            {
                let bad_request_reason = Self::classify_bad_request_reason(&body);
                let message = Self::api_failure_diagnostic(
                    ApiUpstreamFailureKind::InvalidRequest,
                    status,
                    Some(body_bytes),
                    retry_after,
                    Some(content_kind),
                    Some(Self::bad_request_diagnostic_reason(bad_request_reason)),
                );
                if matches!(
                    bad_request_reason,
                    "model_unavailable_bad_request" | "model_invalid_bad_request"
                ) {
                    Self::log_model_region_diagnostic(
                        endpoint.name(),
                        bad_request_reason,
                        ctx.id,
                        &credential_label,
                        model.as_deref(),
                        &ctx.credentials,
                        &config,
                        status,
                        body_bytes,
                        attempt + 1,
                        max_retries,
                    );
                }
                let retry_model_rejection =
                    Self::should_retry_model_rejection(bad_request_reason, model.as_deref());
                if retry_model_rejection {
                    self.refresh_account_after_model_rejection(ctx.id, model.as_deref());
                    max_retries = Self::model_unavailable_retry_limit(
                        max_retries,
                        attempt,
                        extra_sends,
                        inference_attempt_budget,
                        preserve_external_attempt,
                        max_sends,
                    );
                }
                if retry_model_rejection
                    && attempt + 1 < max_retries
                    && self.token_manager.has_alternate_usable_credential_cached(
                        model.as_deref(),
                        &excluded_ids,
                        ctx.id,
                    )
                {
                    Self::push_attempt(
                        &mut attempts,
                        attempt,
                        ctx.id,
                        &credential_label,
                        Some(status),
                        "model_unavailable_retry_next",
                        Some(bad_request_reason),
                        Some(message.clone()),
                        attempt_started_at,
                        model.as_deref(),
                    );
                    Self::attach_raw_upstream_error(&mut attempts, status, content_kind, &body);
                    if let Err(err) = self.token_manager.report_transient_failure_kind(
                        ctx.id,
                        model.as_deref(),
                        TransientFailureKind::Protocol,
                        retry_after,
                        "api_model_unavailable",
                    ) {
                        let final_message = format!(
                            "{} API 请求失败（{}，调度状态写入失败）: {}",
                            api_type, credential_context, err
                        );
                        if let Some(last) = attempts.last_mut() {
                            last.action = "fail".to_string();
                            last.error_type = Some("scheduler_state_error".to_string());
                            last.error_message = Some(final_message.clone());
                        }
                        Self::log_attempt_chain(request_id, api_type, &attempts, "fail");
                        self.finish_attempt(&mut ctx);
                        return Err(Self::traced_error(final_message, &attempts));
                    }
                    if let Some(session_id) = conversation_id.as_deref() {
                        self.token_manager
                            .unbind_session_if_bound_to_deferred(session_id, ctx.id);
                    }
                    excluded_ids.insert(ctx.id);
                    last_error = Some(anyhow::anyhow!(message));
                    self.finish_attempt(&mut ctx);
                    continue;
                }
                self.release_sticky_after_model_rejection(
                    conversation_id.as_deref(),
                    &ctx,
                    model.as_deref(),
                    bad_request_reason,
                );
                Self::push_attempt(
                    &mut attempts,
                    attempt,
                    ctx.id,
                    &credential_label,
                    Some(status),
                    "fail",
                    Some(bad_request_reason),
                    Some(message.clone()),
                    attempt_started_at,
                    model.as_deref(),
                );
                Self::attach_raw_upstream_error(&mut attempts, status, content_kind, &body);
                Self::log_attempt_chain(request_id, api_type, &attempts, "fail");
                self.finish_attempt(&mut ctx);
                return Err(Self::traced_error(message, &attempts));
            }

            // 401/403 - 更可能是凭据/权限问题：计入失败并允许故障转移
            if matches!(status.as_u16(), 401 | 403) {
                let message = Self::api_failure_diagnostic(
                    ApiUpstreamFailureKind::Auth,
                    status,
                    Some(body_bytes),
                    retry_after,
                    Some(content_kind),
                    None,
                );
                tracing::warn!(
                    credential_id = ctx.id,
                    credential_label = %credential_label,
                    upstream_status = status.as_u16(),
                    body_bytes,
                    attempt = attempt + 1,
                    max_retries,
                    "Kiro API credential authentication failed"
                );
                let decision = match self
                    .handle_credential_auth_failure(
                        api_type,
                        status,
                        &body,
                        "api_auth_error",
                        &ctx,
                        endpoint.as_ref(),
                        &credential_label,
                        model.as_deref(),
                        conversation_id.as_deref(),
                        &request_kiro_version,
                        auxiliary_attempt_budget.clone(),
                        &mut excluded_ids,
                        &mut automatic_recovery_attempted,
                        &mut automatic_recovery_allowed,
                        attempt + 1 < max_retries,
                    )
                    .await
                {
                    Ok(decision) => decision,
                    Err(err) => {
                        let final_message = format!(
                            "{} API 请求失败（{}，调度状态写入失败）: {}",
                            api_type, credential_context, err
                        );
                        Self::push_attempt(
                            &mut attempts,
                            attempt,
                            ctx.id,
                            &credential_label,
                            Some(status),
                            "fail",
                            Some("scheduler_state_error"),
                            Some(final_message.clone()),
                            attempt_started_at,
                            model.as_deref(),
                        );
                        Self::log_attempt_chain(request_id, api_type, &attempts, "fail");
                        self.finish_attempt(&mut ctx);
                        return Err(Self::traced_error(final_message, &attempts));
                    }
                };

                if matches!(decision, CredentialAuthFailureDecision::TokenRecoveryRetry) {
                    Self::push_attempt(
                        &mut attempts,
                        attempt,
                        ctx.id,
                        &credential_label,
                        Some(status),
                        "automatic_token_recovery_and_retry",
                        Some("auth_error"),
                        Some(message.clone()),
                        attempt_started_at,
                        model.as_deref(),
                    );
                    Self::attach_raw_upstream_error(&mut attempts, status, content_kind, &body);
                    self.finish_attempt(&mut ctx);
                    continue;
                }

                if matches!(decision, CredentialAuthFailureDecision::Exhausted) {
                    let final_message =
                        format!("{} all_credentials_exhausted=true 所有账号已用尽", message);
                    Self::push_attempt(
                        &mut attempts,
                        attempt,
                        ctx.id,
                        &credential_label,
                        Some(status),
                        "fail",
                        Some("credential_failure"),
                        Some(final_message.clone()),
                        attempt_started_at,
                        model.as_deref(),
                    );
                    Self::attach_raw_upstream_error(&mut attempts, status, content_kind, &body);
                    Self::log_attempt_chain(request_id, api_type, &attempts, "fail");
                    self.finish_attempt(&mut ctx);
                    return Err(Self::traced_error(final_message, &attempts));
                }

                let action = match decision {
                    CredentialAuthFailureDecision::Retry {
                        excluded_current: true,
                    } => "failure_count_exclude_and_retry",
                    CredentialAuthFailureDecision::Retry {
                        excluded_current: false,
                    } => "failure_count_and_retry",
                    CredentialAuthFailureDecision::TokenRecoveryRetry
                    | CredentialAuthFailureDecision::Exhausted => unreachable!(),
                };

                Self::push_attempt(
                    &mut attempts,
                    attempt,
                    ctx.id,
                    &credential_label,
                    Some(status),
                    action,
                    Some("credential_failure"),
                    Some(message.clone()),
                    attempt_started_at,
                    model.as_deref(),
                );
                Self::attach_raw_upstream_error(&mut attempts, status, content_kind, &body);
                last_error = Some(anyhow::anyhow!(message.clone()));
                self.finish_attempt(&mut ctx);
                continue;
            }

            // 5xx 但报文是消息数组本身的协议校验失败（工具调用与结果配对不上、工具定义不合法）：
            // 根因在请求体，换号重发结果相同，只会把一个坏请求放大成多次上游调用。按 400 工具格式
            // 错误处理：不重试、不换号、不冷却账号，对外返回 400。
            if status.is_server_error() && Self::is_server_error_client_validation(&body) {
                let message = Self::api_failure_diagnostic(
                    ApiUpstreamFailureKind::InvalidRequest,
                    status,
                    Some(body_bytes),
                    retry_after,
                    Some(content_kind),
                    Some(Self::bad_request_diagnostic_reason(
                        "tool_use_format_bad_request",
                    )),
                );
                tracing::warn!(
                    credential_id = ctx.id,
                    credential_label = %credential_label,
                    upstream_status = status.as_u16(),
                    body_bytes,
                    "Kiro API 以 5xx 返回请求格式错误，不重试"
                );
                Self::push_attempt(
                    &mut attempts,
                    attempt,
                    ctx.id,
                    &credential_label,
                    Some(status),
                    "fail",
                    Some("tool_use_format_bad_request"),
                    Some(message.clone()),
                    attempt_started_at,
                    model.as_deref(),
                );
                Self::attach_raw_upstream_error(&mut attempts, status, content_kind, &body);
                Self::log_attempt_chain(request_id, api_type, &attempts, "fail");
                self.finish_attempt(&mut ctx);
                return Err(Self::traced_error(message, &attempts));
            }

            // 524 网关超时：不重试、不换号、不冷却账号，对外返回 504，由客户端决定是否重发。
            if Self::is_gateway_timeout(status, &body) {
                let message = Self::api_failure_diagnostic(
                    ApiUpstreamFailureKind::Timeout,
                    status,
                    Some(body_bytes),
                    retry_after,
                    Some(content_kind),
                    Some("api_gateway_timeout"),
                );
                tracing::warn!(
                    credential_id = ctx.id,
                    credential_label = %credential_label,
                    upstream_status = status.as_u16(),
                    body_bytes,
                    "Kiro API 上游网关超时（524），不重试、不冷却账号"
                );
                Self::push_attempt(
                    &mut attempts,
                    attempt,
                    ctx.id,
                    &credential_label,
                    Some(status),
                    "fail",
                    Some("gateway_timeout"),
                    Some(message.clone()),
                    attempt_started_at,
                    model.as_deref(),
                );
                Self::attach_raw_upstream_error(&mut attempts, status, content_kind, &body);
                Self::log_attempt_chain(request_id, api_type, &attempts, "fail");
                self.finish_attempt(&mut ctx);
                return Err(Self::traced_error(message, &attempts));
            }

            // 429/408/5xx - 瞬态上游错误：不禁用凭据；若本机内存态存在备选，
            // 仅在当前请求内临时排除失败账号，避免重试链反复命中同一账号。
            if matches!(status.as_u16(), 408 | 429) || status.is_server_error() {
                let failure_kind = match status.as_u16() {
                    408 => ApiUpstreamFailureKind::Timeout,
                    429 => ApiUpstreamFailureKind::RateLimit,
                    _ => ApiUpstreamFailureKind::Server,
                };
                let message = Self::api_failure_diagnostic(
                    failure_kind,
                    status,
                    Some(body_bytes),
                    retry_after,
                    Some(content_kind),
                    None,
                );
                tracing::warn!(
                    credential_id = ctx.id,
                    credential_label = %credential_label,
                    failure_class = failure_kind.as_error_type(),
                    upstream_status = status.as_u16(),
                    body_bytes,
                    attempt = attempt + 1,
                    max_retries,
                    "Kiro API returned a retryable upstream status"
                );
                // Capacity 429s (`INSUFFICIENT_MODEL_CAPACITY`, or a 429 carrying
                // `MODEL_TEMPORARILY_UNAVAILABLE`) describe the upstream model, not this account:
                // fail over like a 5xx model-unavailable, but never cool the account down.
                let model_capacity_limited =
                    status.as_u16() == 429 && Self::is_model_capacity_rate_limit(&body);
                if model_capacity_limited
                    || (status.is_server_error() && Self::is_model_temporarily_unavailable(&body))
                {
                    max_retries = Self::model_unavailable_retry_limit(
                        max_retries,
                        attempt,
                        extra_sends,
                        inference_attempt_budget,
                        preserve_external_attempt,
                        max_sends,
                    );
                }
                let mut can_retry = attempt + 1 < max_retries;
                // 5xx/408: the upstream already started processing the turn. 429: production
                // shows the same "Improperly formed request" on every resend with the same ids
                // (169 of 169 in 24h), so every transient retry gets a fresh identity.
                if can_retry {
                    can_retry = Self::refresh_request_identity_for_retry(
                        &mut refreshed_request_body,
                        request_body,
                        request_id,
                    );
                }
                Self::push_attempt(
                    &mut attempts,
                    attempt,
                    ctx.id,
                    &credential_label,
                    Some(status),
                    if can_retry { "transient_retry" } else { "fail" },
                    Some(failure_kind.as_error_type()),
                    Some(message.clone()),
                    attempt_started_at,
                    model.as_deref(),
                );
                Self::attach_raw_upstream_error(&mut attempts, status, content_kind, &body);
                last_error = Some(anyhow::anyhow!(message.clone()));
                // 狂暴模式下的普通 429 属于「换号即可绕开」的瞬态限流，
                // 写入全局冷却会让后续请求也看不到这些账号，与「本次请求内暴力轮换」
                // 的语义冲突；因此仅在狂暴模式关闭时保留既有的全局调度状态写入。
                // kiro-rs-main 三分法的第 ② 类：上游显式给了 Retry-After，说明它已经
                // 告诉我们「多久之后再来」。此时暴力轮换既无意义又会加剧限流，因此
                // 狂暴模式在这种 429 上不生效，回落到既有的冷却 + 故障转移路径。
                let berserk_applies = berserk_plan.active()
                    && failure_kind == ApiUpstreamFailureKind::RateLimit
                    && retry_after.is_none();
                let berserk_skips_cooldown = berserk_applies;
                if model_capacity_limited {
                    tracing::warn!(
                        credential_id = ctx.id,
                        credential_label = %credential_label,
                        "上游模型容量不足（429），换号重试且不写账号冷却"
                    );
                } else if !self.cools_down_for(ctx.id, failure_kind, &ctx.credentials) {
                    Self::log_upstream_fault_without_cooldown(
                        ctx.id,
                        &credential_label,
                        failure_kind,
                    );
                } else if !berserk_skips_cooldown {
                    if let Err(err) = self.token_manager.report_transient_failure_kind(
                        ctx.id,
                        model.as_deref(),
                        failure_kind
                            .transient_failure_kind()
                            .expect("retryable status has a transient failure kind"),
                        retry_after,
                        failure_kind.scheduler_reason(),
                    ) {
                        let final_message = format!(
                            "{} API 请求失败（{}，调度状态写入失败）: {}",
                            api_type, credential_context, err
                        );
                        if let Some(last) = attempts.last_mut() {
                            last.action = "fail".to_string();
                            last.error_type = Some("scheduler_state_error".to_string());
                            last.error_message = Some(final_message.clone());
                        }
                        Self::log_attempt_chain(request_id, api_type, &attempts, "fail");
                        self.finish_attempt(&mut ctx);
                        return Err(Self::traced_error(final_message, &attempts));
                    }
                }
                self.maybe_exclude_after_soft_failure(
                    conversation_id.as_deref(),
                    model.as_deref(),
                    ctx.id,
                    &credential_label,
                    &mut excluded_ids,
                );
                let mut retry_target_available = self.maybe_exclude_after_transient_failure(
                    model.as_deref(),
                    ctx.id,
                    &credential_label,
                    &mut excluded_ids,
                    acquire_mode.waits_for_capacity(),
                );
                // 429 是账号级限流：先换账号，账号池耗尽后进入下一轮，保留主 Region。
                if berserk_applies && !retry_target_available && attempt + 1 < max_retries {
                    match rotation_cursor.advance_after_accounts_exhausted(&berserk_plan) {
                        RotationStep::NextRound { round, delay } => {
                            tracing::warn!(
                                credential_id = ctx.id,
                                credential_label = %credential_label,
                                round,
                                round_delay_ms = delay.as_millis() as u64,
                                "狂暴模式：账号池全部 429，进入下一轮账号重试"
                            );
                            excluded_ids.clone_from(&fixed_exclusions);
                            retry_target_available = true;
                            berserk_round_delay = Some(delay);
                        }
                        RotationStep::Exhausted => {
                            tracing::warn!(
                                credential_id = ctx.id,
                                credential_label = %credential_label,
                                round = rotation_cursor.round(),
                                "狂暴模式：账号 × 轮次已全部耗尽，放弃重试"
                            );
                        }
                    }
                }
                can_retry &= retry_target_available;
                self.finish_attempt(&mut ctx);
                if let Some(error) =
                    Self::retry_handoff_error(inference_attempt_budget, &attempts).await
                {
                    return Err(error);
                }
                if can_retry {
                    // 狂暴模式的核心诉求是「遇 429 立刻换号」，同一轮内不做任何等待；
                    // 只有跨轮次时才按配置的轮次间隔退避一次。
                    if let Some(delay) = berserk_round_delay.take() {
                        if !delay.is_zero() {
                            sleep(delay).await;
                        }
                    } else if !berserk_applies {
                        // 狂暴模式同轮内换号不退避（不同账号不共享配额）；
                        // 其余情况一律保留既有的指数退避。
                        Self::wait_before_retry(attempt, inference_attempt_budget, &attempts)
                            .await?;
                    }
                    continue;
                }
                if let Some(last) = attempts.last_mut() {
                    last.action = "fail".to_string();
                }
                Self::log_attempt_chain(request_id, api_type, &attempts, "fail");
                return Err(Self::traced_error(message, &attempts));
            }

            // 其他 4xx - 通常为请求/配置问题：直接返回，不计入凭据失败
            if status.is_client_error() {
                let message = Self::api_failure_diagnostic(
                    ApiUpstreamFailureKind::InvalidRequest,
                    status,
                    Some(body_bytes),
                    retry_after,
                    Some(content_kind),
                    None,
                );
                Self::push_attempt(
                    &mut attempts,
                    attempt,
                    ctx.id,
                    &credential_label,
                    Some(status),
                    "fail",
                    Some(ApiUpstreamFailureKind::InvalidRequest.as_error_type()),
                    Some(message.clone()),
                    attempt_started_at,
                    model.as_deref(),
                );
                Self::attach_raw_upstream_error(&mut attempts, status, content_kind, &body);
                Self::log_attempt_chain(request_id, api_type, &attempts, "fail");
                self.finish_attempt(&mut ctx);
                return Err(Self::traced_error(message, &attempts));
            }

            // Unknown statuses fail closed. Retrying an unclassified response on another account
            // can replay a deterministic request error and amplify internal RPM.
            let message = Self::api_failure_diagnostic(
                ApiUpstreamFailureKind::Unknown,
                status,
                Some(body_bytes),
                retry_after,
                Some(content_kind),
                None,
            );
            tracing::warn!(
                credential_id = ctx.id,
                credential_label = %credential_label,
                upstream_status = status.as_u16(),
                body_bytes,
                attempt = attempt + 1,
                max_retries,
                "Kiro API returned an unclassified upstream status"
            );
            Self::push_attempt(
                &mut attempts,
                attempt,
                ctx.id,
                &credential_label,
                Some(status),
                "fail",
                Some(ApiUpstreamFailureKind::Unknown.as_error_type()),
                Some(message.clone()),
                attempt_started_at,
                model.as_deref(),
            );
            Self::attach_raw_upstream_error(&mut attempts, status, content_kind, &body);
            Self::log_attempt_chain(request_id, api_type, &attempts, "fail");
            self.finish_attempt(&mut ctx);
            return Err(Self::traced_error(message, &attempts));
        }

        if let Some(error) = Self::retry_handoff_error(inference_attempt_budget, &attempts).await {
            return Err(error);
        }
        // 所有重试都失败
        Self::log_attempt_chain(request_id, api_type, &attempts, "fail");
        let message = last_error.map(|err| err.to_string()).unwrap_or_else(|| {
            format!(
                "{} API 请求失败：已达到最大重试次数（{}次）",
                api_type, max_retries
            )
        });
        Err(
            Self::traced_error_with_selection_failure_and_scheduler_kind(
                message,
                &attempts,
                last_selection_failure,
                last_call_failure_kind,
                last_scheduler_error_kind,
            ),
        )
    }

    /// 从请求体中一次读出调度用的模型（`conversationState.currentMessage.userInputMessage.modelId`）
    /// 和 Kiro conversationId（用于账号粘性调度，空白视为缺失）。不把请求体解析成 DOM。
    fn extract_dispatch_keys_from_request(request_body: &str) -> (Option<String>, Option<String>) {
        let Some(head) = crate::kiro::request_head::KiroRequestHead::parse(request_body) else {
            return (None, None);
        };
        let model = head.model_id.map(std::borrow::Cow::into_owned);
        let conversation_id = head
            .conversation_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        (model, conversation_id)
    }

    /// Replaces the request identity before retrying an attempt the upstream had already
    /// started processing (5xx, timeout, broken response body). Kiro answers every resend of
    /// such a turn with "Improperly formed request" while the same ids are reused; retries
    /// after plain 4xx rejections keep the original identity and succeed.
    fn refresh_request_identity_for_retry(
        refreshed: &mut Option<String>,
        original: &str,
        request_id: Option<&str>,
    ) -> bool {
        let current = refreshed.as_deref().unwrap_or(original);
        match refresh_kiro_request_identity(current) {
            Some(body) => {
                tracing::info!(
                    request_id,
                    "Kiro retry after an upstream-side failure uses a fresh conversation identity"
                );
                *refreshed = Some(body);
                true
            }
            None => {
                tracing::warn!(
                    request_id,
                    "Kiro retry could not refresh the conversation identity; retry is blocked"
                );
                false
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn test_extract_model_from_request(request_body: &str) -> Option<String> {
        Self::extract_dispatch_keys_from_request(request_body).0
    }

    #[cfg(test)]
    pub(crate) fn test_extract_conversation_id_from_request(request_body: &str) -> Option<String> {
        Self::extract_dispatch_keys_from_request(request_body).1
    }

    /// 上游返回 `MODEL_TEMPORARILY_UNAVAILABLE`：模型容量不足（"unexpectedly high load"），
    /// 与账号无关但换号往往能成功。
    fn is_model_temporarily_unavailable(body: &str) -> bool {
        Self::structured_upstream_error_codes(body)
            .iter()
            .any(|code| code.eq_ignore_ascii_case(MODEL_TEMPORARILY_UNAVAILABLE_REASON))
    }

    /// 429 caused by upstream model capacity rather than the account's own quota. Only the
    /// structured reason counts; free-text matches could misclassify account throttling.
    fn is_model_capacity_rate_limit(body: &str) -> bool {
        Self::structured_upstream_error_codes(body)
            .iter()
            .any(|code| {
                code.eq_ignore_ascii_case(INSUFFICIENT_MODEL_CAPACITY_REASON)
                    || code.eq_ignore_ascii_case(MODEL_TEMPORARILY_UNAVAILABLE_REASON)
            })
    }

    /// `MODEL_TEMPORARILY_UNAVAILABLE` 时的换号次数上限（循环计数）。
    ///
    /// 普通瞬态错误沿用 `credentialRetryMaxAttempts` / 默认 3 次；模型容量不足时
    /// 放宽到请求级推理预算允许的全部本地发送（受显式 `max_sends` 约束），只升不降。
    /// `extra_sends` 是同一请求内已额外发生的原地重试次数，不计入循环但占用预算。
    fn model_unavailable_retry_limit(
        current: usize,
        attempt: usize,
        extra_sends: usize,
        budget: Option<&InferenceAttemptBudget>,
        preserve_external_attempt: bool,
        max_sends: Option<usize>,
    ) -> usize {
        let Some(budget) = budget else {
            return current;
        };
        // 已完成的发送 = 本次（attempt 从 0 计）+ 额外原地重试；剩余预算即可继续换号的次数。
        let completed = attempt.saturating_add(1);
        let remaining = budget.available_attempts(u32::from(preserve_external_attempt)) as usize;
        let mut limit = completed.saturating_add(remaining);
        if let Some(max_sends) = max_sends {
            limit = limit.min(max_sends.saturating_sub(extra_sends));
        }
        current.max(limit)
    }

    fn max_retry_attempts(_total_credentials: usize, config: &Config) -> usize {
        let configured = config.credential_retry_max_attempts as usize;
        if configured > 0 {
            return configured.max(1);
        }

        DEFAULT_AUTO_RETRY_ATTEMPTS
    }

    #[cfg(test)]
    pub(crate) fn test_max_retry_attempts(total_credentials: usize, config: &Config) -> usize {
        Self::max_retry_attempts(total_credentials, config)
    }

    /// 指数退避的确定性部分：200ms 起步翻倍、封顶 2s。
    ///
    /// 与抖动拆开是为了让退避曲线可被单测断言 —— `retry_delay` 在 `cfg(test)`
    /// 下被压成 1ms 以免拖慢测试，曲线本身便无从验证。
    fn retry_backoff_ms(attempt: usize) -> u64 {
        const BASE_MS: u64 = 200;
        const MAX_MS: u64 = 2_000;
        let exp = BASE_MS.saturating_mul(2u64.saturating_pow(attempt.min(6) as u32));
        exp.min(MAX_MS)
    }

    /// 抖动上界 = 退避的 1/4，至少 1ms。
    fn retry_jitter_ceiling_ms(backoff_ms: u64) -> u64 {
        (backoff_ms / 4).max(1)
    }

    #[cfg(not(test))]
    fn retry_delay(attempt: usize) -> Duration {
        // 指数退避 + 少量抖动，避免上游抖动时放大故障
        let backoff = Self::retry_backoff_ms(attempt);
        let jitter = fastrand::u64(0..=Self::retry_jitter_ceiling_ms(backoff));
        Duration::from_millis(backoff.saturating_add(jitter))
    }

    #[cfg(test)]
    fn retry_delay(_attempt: usize) -> Duration {
        Duration::from_millis(1)
    }

    #[cfg(test)]
    pub(crate) fn test_retry_backoff_ms(attempt: usize) -> u64 {
        Self::retry_backoff_ms(attempt)
    }

    #[cfg(test)]
    pub(crate) fn test_retry_jitter_ceiling_ms(backoff_ms: u64) -> u64 {
        Self::retry_jitter_ceiling_ms(backoff_ms)
    }

    fn retry_after_duration(headers: &HeaderMap) -> Option<Duration> {
        let value = headers.get("retry-after")?.to_str().ok()?.trim();
        if value.is_empty() {
            return None;
        }

        if let Ok(seconds) = value.parse::<u64>() {
            return Some(Duration::from_secs(seconds));
        }

        let retry_at = chrono::DateTime::parse_from_rfc2822(value)
            .ok()
            .map(|dt| dt.with_timezone(&Utc))?;
        let seconds = retry_at.signed_duration_since(Utc::now()).num_seconds();
        if seconds <= 0 {
            Some(Duration::from_secs(1))
        } else {
            Some(Duration::from_secs(seconds as u64))
        }
    }

    fn should_downgrade_rate_limit_risk_to_cooldown(
        status: reqwest::StatusCode,
        reason: CredentialRiskControlReason,
        credentials: &KiroCredentials,
    ) -> bool {
        status == reqwest::StatusCode::TOO_MANY_REQUESTS
            && reason == CredentialRiskControlReason::TemporarilySuspended
            && !credentials.rate_limit_auto_disable_enabled()
    }

    fn detect_risk_control_error(
        status: reqwest::StatusCode,
        body: &str,
    ) -> Option<CredentialRiskControlReason> {
        let lower = body.to_ascii_lowercase();

        if status.as_u16() == 423 {
            return Some(CredentialRiskControlReason::AccountLocked);
        }

        if body.contains("TEMPORARILY_SUSPENDED")
            || lower.contains("temporarily suspended")
            || lower.contains("temporary suspended")
            || lower.contains("temporarily is suspended")
            || lower.contains("is temporarily suspended")
            || (status.as_u16() == 429
                && lower.contains("suspicious activity")
                && lower.contains("temporary limits"))
        {
            return Some(CredentialRiskControlReason::TemporarilySuspended);
        }

        if body.contains("PERMANENTLY_SUSPENDED")
            || body.contains("ACCOUNT_SUSPENDED")
            || body.contains("AccountSuspendedException")
            || lower.contains("account suspended")
            || lower.contains("permanently suspended")
            || lower.contains("user is suspended")
            || lower.contains("user id is suspended")
        {
            return Some(CredentialRiskControlReason::AccountSuspended);
        }

        if lower.contains("account locked")
            || lower.contains("user locked")
            || lower.contains("locked account")
            || lower.contains("locked your account")
        {
            return Some(CredentialRiskControlReason::AccountLocked);
        }

        let Ok(value) = serde_json::from_str::<serde_json::Value>(body) else {
            return None;
        };
        for pointer in [
            "/reason",
            "/error/reason",
            "/__type",
            "/code",
            "/error/code",
            "/exceptionType",
            "/error/exceptionType",
        ] {
            let Some(text) = value.pointer(pointer).and_then(|v| v.as_str()) else {
                continue;
            };
            match crate::kiro::endpoint::kiro_error_code(text)
                .to_ascii_uppercase()
                .as_str()
            {
                "TEMPORARILY_SUSPENDED" => {
                    return Some(CredentialRiskControlReason::TemporarilySuspended);
                }
                "ACCOUNT_SUSPENDED" | "PERMANENTLY_SUSPENDED" | "ACCOUNTSUSPENDEDEXCEPTION" => {
                    return Some(CredentialRiskControlReason::AccountSuspended);
                }
                "ACCOUNT_LOCKED" | "LOCKED" | "ACCOUNTLOCKEDEXCEPTION" => {
                    return Some(CredentialRiskControlReason::AccountLocked);
                }
                _ => {}
            }
        }

        None
    }

    /// 上游是否在说「这个账号额度用尽了」：402 + 额度字样，或者 400 + 结构化额度 reason。
    fn is_quota_exhausted_response(
        endpoint: &dyn KiroEndpoint,
        status: reqwest::StatusCode,
        body: &str,
    ) -> bool {
        match status.as_u16() {
            402 => endpoint.is_monthly_request_limit(body),
            // A rate limit alone is transient. Only explicit monthly/overage codes are terminal.
            400 | 429 => crate::kiro::endpoint::is_quota_exhausted_bad_request(body),
            _ => false,
        }
    }

    fn explicit_model_access_error(body: &str) -> bool {
        let Ok(error) = serde_json::from_str::<serde_json::Value>(body) else {
            return false;
        };
        [
            "/code",
            "/error/code",
            "/reason",
            "/error/reason",
            "/error/type",
        ]
        .into_iter()
        .filter_map(|path| error.pointer(path)?.as_str())
        .any(|code| {
            matches!(
                crate::kiro::endpoint::kiro_error_code(code)
                    .to_ascii_lowercase()
                    .as_str(),
                "model_access_restricted"
                    | "model_access_denied"
                    | "model_not_entitled"
                    | "model_not_enabled"
                    | "model_not_available"
                    | "model_unavailable"
                    | "model_not_found"
                    | "invalid_model_id"
            )
        })
    }

    fn classify_bad_request_reason(body: &str) -> &'static str {
        let lower = body.to_ascii_lowercase();
        if lower.contains("content_length_exceeds_threshold")
            || lower.contains("input is too long")
            || lower.contains("prompt is too long")
            || lower.contains("payload is too large")
            || lower.contains("request payload is too large")
            || lower.contains("request body is too large")
            || lower.contains("content length exceeded")
            || lower.contains("content length exceeds")
        {
            return "content_length_exceeds_threshold";
        }
        if lower.contains("context window is full") {
            return "context_window_full_bad_request";
        }
        if lower.contains("assistant-prefill")
            || lower.contains("assistant prefill")
            || lower.contains("last message must be user")
        {
            return "assistant_prefill_bad_request";
        }
        if lower.contains("profilearn")
            || lower.contains("profile arn")
            || lower.contains("profile_arn")
        {
            return "profile_arn_bad_request";
        }
        if Self::bad_request_body_indicates_retryable_model_unavailable(&lower) {
            return "model_unavailable_bad_request";
        }
        if Self::bad_request_body_indicates_invalid_model(&lower) {
            return "model_invalid_bad_request";
        }
        if Self::explicit_model_access_error(body) {
            return "model_unavailable_bad_request";
        }
        if Self::bad_request_body_indicates_image_too_large(&lower) {
            return "image_too_large_bad_request";
        }
        if Self::bad_request_body_indicates_image_count_exceeded(&lower) {
            return "image_count_exceeded_bad_request";
        }
        // Image failures can mention tool-result images, so classify them before tool protocol
        // failures. Neither image failures nor a generic REQUEST_BODY_INVALID is account-specific.
        if Self::bad_request_body_indicates_invalid_image(&lower) {
            return "image_invalid_bad_request";
        }
        if Self::bad_request_body_indicates_tool_protocol_error(&lower) {
            return "tool_use_format_bad_request";
        }
        if lower.contains("improperly formed")
            || lower.contains("malformed")
            || lower.contains("invalid request body")
            || lower.contains("invalid json")
            || lower.contains("json is invalid")
            || lower.contains("json parse error")
        {
            return "malformed_request";
        }
        if lower.contains("request_body_invalid")
            || lower.contains("request body invalid")
            || lower.contains("request body is invalid")
        {
            return "request_body_invalid_bad_request";
        }
        "bad_request"
    }

    fn is_thinking_signature_invalid_response(status: reqwest::StatusCode, body: &str) -> bool {
        if status != reqwest::StatusCode::BAD_REQUEST {
            return false;
        }
        let Ok(value) = serde_json::from_str::<serde_json::Value>(body) else {
            return false;
        };
        ["/reason", "/error/reason"].into_iter().any(|pointer| {
            value.pointer(pointer).and_then(serde_json::Value::as_str)
                == Some("THINKING_SIGNATURE_INVALID")
        })
    }

    fn reasoning_compatibility_retry_reason(
        status: reqwest::StatusCode,
        body: &str,
    ) -> Option<&'static str> {
        if Self::is_thinking_signature_invalid_response(status, body) {
            return Some("THINKING_SIGNATURE_INVALID");
        }
        if status == reqwest::StatusCode::BAD_REQUEST
            && Self::classify_bad_request_reason(body) == "malformed_request"
        {
            return Some("malformed_request");
        }
        None
    }

    fn thinking_signature_retry_failure_diagnostic(
        reason: &'static str,
        upstream_status: Option<reqwest::StatusCode>,
        body_bytes: Option<usize>,
    ) -> String {
        format!(
            "upstream_failure class=thinking_signature_retry_failed upstream_status={} public_status=502 body_bytes={} retry_after_secs=unknown content_type=unknown reason={}",
            upstream_status
                .map(|status| status.as_u16().to_string())
                .unwrap_or_else(|| "none".to_string()),
            body_bytes
                .map(|bytes| bytes.to_string())
                .unwrap_or_else(|| "unknown".to_string()),
            reason,
        )
    }

    fn bad_request_body_indicates_retryable_model_unavailable(lower_body: &str) -> bool {
        [
            "requested model is not available",
            "model is not available for this endpoint",
            "model is not available in this region",
            "model is unavailable in this region",
            "model is not supported in this region",
            "model is not available for this account",
            "model is not enabled for this account",
            "\"model_unavailable\"",
            "\"model_not_available\"",
        ]
        .iter()
        .any(|needle| lower_body.contains(needle))
    }

    fn bad_request_body_indicates_invalid_model(lower_body: &str) -> bool {
        [
            "invalid model",
            "invalid_model_id",
            "invalid_model",
            "model not found",
            "model_not_found",
            "unsupported model",
            "unknown model",
        ]
        .iter()
        .any(|needle| lower_body.contains(needle))
    }

    /// Upstream `IMAGE_SIZE_EXCEEDED`, e.g.
    /// `messages.6.content.1.image.source.base64: image exceeds 5 MB maximum: ...`.
    fn bad_request_body_indicates_image_too_large(lower_body: &str) -> bool {
        lower_body.contains("image_size_exceeded") || lower_body.contains("image exceeds")
    }

    /// 上游以 5xx 返回、但实为请求体协议校验失败的报文。只认精确特征：JSON 顶层 `reason` 或
    /// `error.reason` 为 `TOOL_USE_RESULT_MISMATCH` / `TOOL_SCHEMA_INVALID`，或纯文本里出现
    /// `Expected toolResult blocks`。不按 `ValidationException` 之类的宽泛类型匹配，以免把真正
    /// 可重试的上游故障误判为不可重试。
    /// Cloudflare 524：上游边缘层等源站超时。源站这时多半还在处理同一轮，换号重发只会把客户端
    /// 的等待放大好几倍、再占用几个账号；直接失败，让客户端自己重试。
    fn is_gateway_timeout(status: reqwest::StatusCode, body: &str) -> bool {
        if status.as_u16() == 524 {
            return true;
        }
        if !status.is_server_error() || !body.contains("524") {
            return false;
        }
        let lower = body.to_ascii_lowercase();
        lower.contains("a timeout occurred")
            || lower.contains("gateway timeout")
            || lower.contains("error code 524")
    }

    fn is_server_error_client_validation(body: &str) -> bool {
        const REASONS: &[&str] = &["TOOL_USE_RESULT_MISMATCH", "TOOL_SCHEMA_INVALID"];
        let structured_reason = serde_json::from_str::<serde_json::Value>(body)
            .ok()
            .is_some_and(|value| {
                ["/reason", "/error/reason"].into_iter().any(|pointer| {
                    value
                        .pointer(pointer)
                        .and_then(serde_json::Value::as_str)
                        .is_some_and(|reason| REASONS.contains(&reason))
                })
            });
        structured_reason || body.contains("Expected toolResult blocks")
    }

    /// `{"message":"too many inline media segments: 123 exceeds limit 100","reason":"IMAGE_COUNT_EXCEEDED"}`
    fn bad_request_body_indicates_image_count_exceeded(lower_body: &str) -> bool {
        lower_body.contains("image_count_exceeded")
            || lower_body.contains("too many inline media segments")
    }

    fn bad_request_body_indicates_invalid_image(lower_body: &str) -> bool {
        [
            "image_format_unsupported",
            "image format unsupported",
            "unsupported image format",
            "image data cannot be empty",
            "image cannot be empty",
            "image source cannot be empty",
            "could not process image",
            "unable to process image",
            "invalid image",
            "image data is invalid",
            "image source is invalid",
            "invalid base64 image",
            "image_too_large",
            "image is too large",
        ]
        .iter()
        .any(|needle| lower_body.contains(needle))
    }

    fn bad_request_body_indicates_tool_protocol_error(lower_body: &str) -> bool {
        [
            "invalid tool use format",
            "invalid tool-use format",
            "invalid_tool_use_format",
            "tool use format is invalid",
            "tool-use format is invalid",
            "tool_use_format_invalid",
            "invalid tool schema",
            "tool schema is invalid",
            "tool_schema_invalid",
            "tool input schema",
            "tool input_schema",
            "invalid tool-use sequence",
            "invalid tool use sequence",
            "tool_use_invalid",
            // Bedrock/Kiro tool pairing validation (reason code and plain-text message).
            "tool_use_result_mismatch",
            "expected toolresult blocks",
        ]
        .iter()
        .any(|needle| lower_body.contains(needle))
            || (lower_body.contains("tools.") && lower_body.contains("input_schema"))
    }

    /// "Model unavailable" and "invalid model" both depend on the account (subscription, region,
    /// rollout), so either moves to the next credential within the request's attempt budget.
    fn should_retry_model_rejection(reason: &str, model: Option<&str>) -> bool {
        matches!(
            reason,
            "model_unavailable_bad_request" | "model_invalid_bad_request"
        ) && model.map(str::trim).is_some_and(|value| !value.is_empty())
    }

    /// A session stuck to an unknown-catalog credential that just rejected the model would keep
    /// hitting it on every turn. When a credential whose catalog lists the model is available,
    /// drop the binding so the next turn selects (and binds) that credential instead. Sticky
    /// bindings that work, or that point at a catalog-listed credential, stay untouched.
    fn release_sticky_after_model_rejection(
        &self,
        session_id: Option<&str>,
        ctx: &CallContext,
        model: Option<&str>,
        reason: &str,
    ) {
        let Some(session_id) = session_id else {
            return;
        };
        if matches!(
            reason,
            "model_unavailable_bad_request" | "model_invalid_bad_request"
        ) && (ctx.credentials.model_filter_mode
            == crate::model::model_support::ModelFilterMode::Denylist
            || ctx.credentials.supported_models.is_empty())
            && self
                .token_manager
                .has_alternate_catalog_listed_credential_cached(model, &HashSet::new(), ctx.id)
        {
            self.token_manager
                .unbind_session_if_bound_to_deferred(session_id, ctx.id);
        }
    }

    fn bad_request_reason_label(reason: &str) -> &'static str {
        match reason {
            "model_unavailable_bad_request" | "model_invalid_bad_request" => "模型不可用",
            "assistant_prefill_bad_request"
            | "profile_arn_bad_request"
            | "tool_use_format_bad_request"
            | "image_invalid_bad_request"
            | "image_too_large_bad_request"
            | "image_count_exceeded_bad_request"
            | "request_body_invalid_bad_request"
            | "content_length_exceeds_threshold"
            | "context_window_full_bad_request"
            | "malformed_request"
            | "bad_request" => "请求无效",
            _ => "请求无效",
        }
    }

    fn is_event_stream_content_type(content_type: &str) -> bool {
        content_type
            .split(';')
            .next()
            .map(|media_type| {
                let media_type = media_type.trim().to_ascii_lowercase();
                media_type == "application/vnd.amazon.eventstream"
                    || media_type == "application/octet-stream"
            })
            .unwrap_or(false)
    }
}
