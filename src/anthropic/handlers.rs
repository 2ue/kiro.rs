//! Anthropic API Handler 函数

use crate::model::empty_response::{
    EmptyResponseAction, EmptyResponsePolicy, EmptyResponseRule, EmptyResponseScenario,
};

use std::{
    collections::{HashMap, HashSet},
    convert::Infallible,
    fmt::Write as _,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
    },
};

use crate::kiro::model::events::Event;
use crate::kiro::model::requests::kiro::KiroRequest;
use crate::kiro::parser::decoder::EventStreamDecoder;

/// Kiro `/v1/responses` answers with `text/event-stream`; every other endpoint
/// answers with the binary AWS Event Stream. Pick the matching decoder so the
/// frame/event consumers above stay protocol-agnostic.
fn upstream_decoder(content_type: Option<&str>) -> EventStreamDecoder {
    let is_sse = content_type
        .and_then(|value| value.split(';').next())
        .map(str::trim)
        .is_some_and(|media| media.eq_ignore_ascii_case("text/event-stream"));
    if is_sse {
        EventStreamDecoder::new_sse()
    } else {
        EventStreamDecoder::new()
    }
}

use crate::model::config::{
    BodyConversionConfig, CacheBoundsPolicy, CachePointPolicy, CachePolicyConfig, CacheRoutePolicy,
    CacheSimulationPolicy, CodeExecutionConfig, CompatProfile, Config, ExternalPoolsConfig,
    ImageProcessingConfig, KiroRsToolCachePolicy, MAX_LOCAL_RETRY_HANDOFF_AFTER_FAILURES,
    MIN_LOCAL_RETRY_HANDOFF_AFTER_FAILURES, MissingMaxTokensConfig, MissingMaxTokensPolicy,
    ModelMappingConfig, ModelResolutionMode, PayloadGuardMode, PayloadShapingConfig,
    PromptCacheCreationControlConfig, PromptCacheSimulationMode, PromptCacheStrategyType,
    PromptInjectionConfig, ReportedUsageConfig, ReportedUsagePathPolicy, ResolvedCacheRoutePolicy,
    RouteFeatureSet, RouteFeaturesConfig, StableSegmentCachePolicy, ThinkingTriggerMode,
    normalize_defined_cache_route, normalize_defined_cache_routes, resolve_cache_policy_for_path,
};
use crate::model::forced_model_mapping::ForcedTooLongResponse;
use crate::token;
use anyhow::Error;
use axum::{
    Json as JsonExtractor,
    body::Body,
    extract::{Extension, Path, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Json, Response},
};
use bytes::Bytes;
use chrono::Utc;
use futures::{Stream, StreamExt, stream, stream::BoxStream};
use parking_lot::Mutex;
use reqwest::header::CONTENT_TYPE as REQWEST_CONTENT_TYPE;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::time::Duration;
use tokio::time::{Instant, interval, sleep, sleep_until};

use super::body_capabilities::ParsedAnthropicBodyPlan;
use super::body_processing;
use super::converter::{
    ConversionError, ConverterOptions, ProxyWarnings, convert_request_with_resolved_model,
    extract_stable_conversation_id,
};
use super::envelope;
use super::inference_attempt_budget::{
    DEFAULT_AUXILIARY_UPSTREAM_MAX_ATTEMPTS, DEFAULT_INFERENCE_UPSTREAM_MAX_ATTEMPTS,
    InferenceAttemptBudget, MAX_INFERENCE_UPSTREAM_MAX_ATTEMPTS,
    MIN_INFERENCE_UPSTREAM_MAX_ATTEMPTS,
};
use super::middleware::AppState;
use super::model_capabilities::{
    KiroReasoningCapabilityState, ModelResolution, ModelResolutionSource, normalize_model_id,
    resolve_model_with_catalog_mapping_and_mode, strip_model_compat_suffixes,
};
use super::payload_guard::{
    PayloadByteBreakdown, PayloadGuardConfig, PayloadGuardError, PayloadGuardReport,
    ToolUseFormatDiagnostics, breakdown_kiro_request, diagnose_kiro_tool_use_format,
    guard_kiro_request, serialize_kiro_request,
};
use super::payload_guard_runtime::prepare_kiro_request_body;
use super::prompt_cache::{
    KiroRsToolPromptCachePlan, PromptCacheBounds, PromptCacheProfile, PromptCacheScope,
    StableSegmentPromptCachePlan,
};
use super::request_admission::{RequestRejectionAttribution, RequestRejectionReason};
use super::request_body::MessagesBody;
use super::request_facts::{
    EffortRewrite, RawMessagesBodyProbe, deserialize_messages_request_with_probe,
    normalize_raw_client_reasoning_aliases_with_switches,
    normalize_raw_reasoning_protocol_with_probe_and_limit, probe_raw_messages_body,
    rewrite_raw_missing_top_level_max_tokens_with_probe,
    validate_raw_reasoning_protocol_with_probe,
};
#[cfg(test)]
use super::request_facts::{
    MAX_MESSAGES_JSON_NESTING_DEPTH, normalize_raw_reasoning_protocol_with_probe,
    validate_raw_reasoning_protocol,
};
use super::stream::{SseEvent, StreamContext};
use super::tool_format_debug::{ToolFormatDebugEvent, ToolFormatDebugRecorder};
use super::tool_schema_keys::ToolSchemaKeyMap;
use super::tool_use_policy::{FILTERED_TOOL_OUTPUT_DETAIL, FILTERED_TOOL_OUTPUT_MESSAGE};
use super::tool_use_policy::{ResponseToolGate, ResponseToolPolicy};
use super::transcript_sanitizer::RESPONSE_PROTOCOL_CONTAMINATION_DETAIL;
#[cfg(test)]
use super::types::OutputConfig;
use super::types::{
    CountTokensRequest, CountTokensResponse, MessagesRequest, ModelsQuery, ModelsResponse, Thinking,
};
use super::upstream_timeout::{UpstreamTimeoutKind, within_first_output_deadline};
use super::usage::{
    ExternalPoolAttempt, ExternalPoolUsageSnapshot, RequestRejectionUsageContext,
    StreamTerminalReason, UsageLatencyTrace, UsagePublicError, UsageRecord, UsageRecordStatus,
    UsageRouteKind, UsageRouteSubtype, UsageSource,
};
use super::websearch;
use crate::external_pool::{
    ExternalPoolFinalError, ExternalPoolForwardOutcome, ExternalPoolManager,
    ExternalPoolRequestBodyMode, ExternalRouteRequest, ExternalRouteRequestPreparationCache,
    record_external_pool_wire_debug_handler_ingress,
};
use crate::kiro::call_trace::{
    AccountRejectReason, KiroCallFailureKind, KiroCredentialAttempt, McpCallAttributionSink,
    SelectionFailureStage,
};
use crate::kiro::provider::{KiroProvider, KiroStreamCompletion, McpCallAttribution};
use crate::kiro::token_manager::{
    AcquireMode, LocalPoolRouteState, LocalPoolRouteStateKind, LocalSchedulerErrorKind,
    local_scheduler_error_kind,
};

#[path = "handlers/forced_summary_call.rs"]
mod forced_summary_call;
#[path = "handlers/forced_target_routing.rs"]
mod forced_target_routing;
#[path = "handlers/injection_preview.rs"]
mod injection_preview;
#[path = "handlers/local_body_pipeline.rs"]
mod local_body_pipeline;
#[path = "handlers/model_driven_websearch.rs"]
mod model_driven_websearch;
#[path = "handlers/parsed_body_pipeline.rs"]
mod parsed_body_pipeline;
#[path = "handlers/request_entry.rs"]
mod request_entry;

pub(crate) use injection_preview::{
    PromptInjectionPreviewRequest, PromptInjectionPreviewResponse, preview_prompt_injection,
};

const UPSTREAM_INVALID_REQUEST_MESSAGE: &str = envelope::PUBLIC_INVALID_REQUEST_MESSAGE;
const LATENCY_COUNTER_UNSET: u32 = u32::MAX;
const OBSERVABILITY_HASH_BYTES: usize = 8;
const SLOW_FIRST_VISIBLE_TEXT_MS: u64 = 10_000;
const SLOW_STREAM_GAP_MS: u64 = 10_000;
const SLOW_RESPONSE_MS: u64 = 60_000;
const SLOW_EVENTS_BEFORE_FIRST_OUTPUT: u32 = 20;
const LOCAL_NON_STREAM_RESPONSE_MAX_BYTES: usize = 16 * 1024 * 1024;
const LOCAL_CAPACITY_PREFLIGHT_GRACE_MAX_MS: u64 = 250;
const LOCAL_SCHEDULER_REDIS_DEGRADED_FALLBACK_GRACE_MS: u64 = 250;
const EXTERNAL_POOL_FALLBACK_READINESS_TIMEOUT: Duration = Duration::from_millis(250);

static SCHEDULER_ERROR_STRING_FALLBACKS: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone)]
struct LocalStreamRetryConfig {
    enabled: bool,
    max_attempts: u32,
    usage_only_max_attempts: u32,
    empty_response_policy: EmptyResponsePolicy,
    on_idle_timeout: bool,
    on_read_error: bool,
    on_status_error: bool,
    /// 空轮重试时追加到当前轮的续写提示；注入项 `emptyTurnNudge` 关闭时为 `None`。
    empty_turn_nudge: Option<Arc<str>>,
}

impl LocalStreamRetryConfig {
    fn from_runtime_config(
        config: &RequestRuntimeConfig,
        injections: &crate::model::config::ResolvedInjections,
    ) -> Self {
        Self {
            enabled: config.kiro_upstream_stream_retry_enabled,
            empty_response_policy: config.empty_response_policy.clone(),
            max_attempts: config.kiro_upstream_stream_retry_max_attempts.clamp(1, 100),
            usage_only_max_attempts: config
                .kiro_upstream_usage_only_retry_max_attempts
                .clamp(1, 100),
            on_idle_timeout: config.kiro_upstream_stream_retry_on_idle_timeout,
            on_read_error: config.kiro_upstream_stream_retry_on_read_error,
            on_status_error: config.kiro_upstream_stream_retry_on_status_error,
            empty_turn_nudge: injections
                .allows(crate::model::config::InjectionId::EmptyTurnNudge)
                .then(|| {
                    Arc::<str>::from(
                        injections.text(crate::model::prompt_injection::TextKey::EmptyTurnNudge),
                    )
                }),
        }
    }

    fn active(&self) -> bool {
        self.enabled || self.empty_response_policy.enabled
    }

    fn legacy_rule(&self, reason: StreamRetryReason) -> EmptyResponseRule {
        let max_attempts = if reason == StreamRetryReason::UsageOnly {
            self.usage_only_max_attempts
        } else {
            self.max_attempts
        };
        let allowed = match reason {
            StreamRetryReason::IdleTimeout | StreamRetryReason::FirstOutputTimeout => {
                self.on_idle_timeout
            }
            StreamRetryReason::ReadError => self.on_read_error,
            _ => self.on_status_error,
        };
        let mut rule = EmptyResponseRule::retry(max_attempts.saturating_sub(1));
        if !self.enabled || !allowed {
            rule.action = EmptyResponseAction::Error;
        }
        rule
    }

    fn rule_for(&self, reason: StreamRetryReason, detail: &str) -> EmptyResponseRule {
        let scenario = empty_response_scenario(reason, detail);
        let legacy = if scenario == Some(EmptyResponseScenario::ModelAccessRestricted) {
            if self.empty_response_policy.enabled {
                EmptyResponseRule::retry(1)
            } else {
                let mut rule = EmptyResponseRule::retry(0);
                rule.action = EmptyResponseAction::ReturnEmpty;
                rule
            }
        } else {
            self.legacy_rule(reason)
        };
        let mut rule = match scenario {
            Some(scenario) => self.empty_response_policy.resolve(scenario, legacy),
            None => legacy,
        };
        if detail == FILTERED_TOOL_OUTPUT_DETAIL {
            // Use the configured retry count and the request's shared send
            // budget. A hidden one-retry cap prevents a larger Fast tier from
            // ever reaching a normal account. Never turn forbidden output into
            // an empty success, regardless of the exhaustion configuration.
            if rule.action == EmptyResponseAction::ReturnEmpty {
                rule.action = EmptyResponseAction::Error;
            }
            if rule.on_exhausted == EmptyResponseAction::ReturnEmpty {
                rule.on_exhausted = EmptyResponseAction::Error;
            }
        }
        rule
    }

    fn max_attempts_for(&self, reason: StreamRetryReason) -> u32 {
        self.rule_for(reason, "").max_retries.saturating_add(1)
    }

    #[cfg(test)]
    fn allows(&self, reason: StreamRetryReason) -> bool {
        self.rule_for(reason, "").action == EmptyResponseAction::Retry
    }

    fn can_retry(&self, reason: StreamRetryReason, detail: &str, attempt: u32) -> bool {
        self.rule_for(reason, detail).final_action(attempt) == EmptyResponseAction::Retry
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StreamRetryReason {
    IdleTimeout,
    FirstOutputTimeout,
    ReadError,
    StatusError,
    ProtocolError,
    ProtocolContamination,
    /// 上游只返回 usage/metadata、没有任何输出。
    UsageOnly,
    ModelAccessRestricted,
}

impl StreamRetryReason {
    fn as_str(self) -> &'static str {
        match self {
            StreamRetryReason::IdleTimeout => "idle_timeout",
            StreamRetryReason::FirstOutputTimeout => "first_output_timeout",
            StreamRetryReason::ReadError => "read_error",
            StreamRetryReason::StatusError => "status_error",
            StreamRetryReason::ProtocolError => "protocol_error",
            StreamRetryReason::ProtocolContamination => "protocol_contamination",
            StreamRetryReason::UsageOnly => "usage_only",
            StreamRetryReason::ModelAccessRestricted => "model_access_restricted",
        }
    }
}

fn empty_response_scenario(
    reason: StreamRetryReason,
    detail: &str,
) -> Option<EmptyResponseScenario> {
    use EmptyResponseScenario as S;
    Some(match reason {
        StreamRetryReason::UsageOnly => S::UsageOnly,
        StreamRetryReason::ModelAccessRestricted => S::ModelAccessRestricted,
        StreamRetryReason::IdleTimeout => S::IdleTimeout,
        StreamRetryReason::FirstOutputTimeout => S::FirstOutputTimeout,
        StreamRetryReason::ReadError => S::ReadError,
        _ if detail.starts_with("upstream stream read error:") => S::ReadError,
        _ if detail == "model_access_restricted" => S::ModelAccessRestricted,
        _ if detail == "content_refusal" => S::ContentRefusal,
        _ if detail == "non_stream_missing_completion" => S::NonStreamMissingCompletion,
        StreamRetryReason::ProtocolContamination => S::FilteredOutput,
        _ if detail == UPSTREAM_NO_FRAMES_DETAIL => S::NoFrames,
        _ if detail == JSON_STREAM_EMPTY_BODY_DETAIL => S::EmptyBody,
        _ if detail == JSON_STREAM_INCOMPLETE_BODY_DETAIL => S::IncompleteBody,
        _ if detail == super::stream::UPSTREAM_SIDE_CHANNEL_ONLY_EOF_DETAIL => S::UsageOnly,
        _ if super::stream::is_tool_input_failure_detail(detail) => S::IncompleteTool,
        _ if detail.starts_with("upstream eventstream ended without")
            || detail.starts_with("upstream eventstream ended with incomplete messageStatus=") =>
        {
            S::MissingCompletion
        }
        _ => return None,
    })
}

#[derive(Debug, Clone, Default)]
struct TextDigestSummary {
    bytes: usize,
    chars: usize,
    segments: usize,
    hash: Option<String>,
}

struct TextDigestBuilder {
    hasher: Sha256,
    bytes: usize,
    chars: usize,
    segments: usize,
}

impl TextDigestBuilder {
    fn new() -> Self {
        Self {
            hasher: Sha256::new(),
            bytes: 0,
            chars: 0,
            segments: 0,
        }
    }

    fn add_text(&mut self, text: &str) {
        if self.segments > 0 {
            self.hasher.update(b"\n");
        }
        self.hasher.update(text.as_bytes());
        self.bytes = self.bytes.saturating_add(text.len());
        self.chars = self.chars.saturating_add(text.chars().count());
        self.segments = self.segments.saturating_add(1);
    }

    fn finish(self) -> TextDigestSummary {
        TextDigestSummary {
            bytes: self.bytes,
            chars: self.chars,
            segments: self.segments,
            hash: (self.segments > 0).then(|| {
                let digest = self.hasher.finalize();
                short_digest_hex(&digest)
            }),
        }
    }
}

#[derive(Debug, Clone)]
struct AnthropicContentSummary {
    kind: &'static str,
    text: TextDigestSummary,
    tool_result_count: usize,
    tool_use_count: usize,
    image_count: usize,
    document_count: usize,
    other_block_count: usize,
}

/// 下游缓存命中率与小值整形所需的请求级上下文。
///
/// 默认关闭；只有解析出非 `no_cache` 的缓存路由策略时才会启用。
#[derive(Debug, Clone, Copy, Default)]
struct CacheHitShapingContext {
    policy: Option<crate::model::config::CacheHitShapingPolicy>,
    /// 请求已带历史（含 assistant 消息）或本地前缀追踪命中，说明存在可复用前缀。
    reusable_prefix: bool,
    seed: u64,
}

/// Kiro-RS Tool Plus 策略的请求级整形参数。
#[derive(Debug, Clone, Copy)]
struct KiroRsToolPlusRequest {
    policy: crate::model::config::KiroRsToolPlusCachePolicy,
    /// 同一请求内 message_start 预览与最终 usage 使用同一种子，浮动结果一致。
    seed: u64,
}

/// 一次整形调用的外部条件。
struct CacheHitShapingRequest<'a> {
    raw: super::cache::CacheUsage,
    creation_allowed: bool,
    pricing: Option<super::pricing::ModelPricing>,
    reported_policy: Option<&'a super::cache::ReportedCacheUsagePolicy>,
}

impl CacheHitShapingContext {
    fn apply(
        &self,
        usage: super::cache::CacheUsage,
        request: CacheHitShapingRequest<'_>,
    ) -> super::cache::CacheUsage {
        let Some(policy) = self.policy else {
            return usage;
        };
        let (max_cache_read_tokens, max_cache_creation_tokens) = request
            .reported_policy
            .map(|policy| policy.final_cache_caps(usage))
            .unwrap_or((0, 0));
        let input_max_tokens = request
            .reported_policy
            .map(|policy| policy.reported_input_max_tokens())
            .unwrap_or(0);
        super::cache::shape_cache_hit_usage(
            usage,
            super::cache::CacheHitShapingInput {
                policy,
                has_reusable_prefix: self.reusable_prefix,
                creation_allowed: request.creation_allowed,
                raw: request.raw,
                pricing: request.pricing,
                input_min_tokens: 1,
                input_max_tokens,
                max_cache_read_tokens,
                max_cache_creation_tokens,
                seed: self.seed,
            },
        )
    }
}

#[derive(Clone)]
struct RequestUsageContext {
    recorder: Arc<super::usage::UsageRecorder>,
    tool_format_debug_recorder: Arc<ToolFormatDebugRecorder>,
    /// Targeted request capture for this request; `None` when capture is off.
    request_capture: Option<Arc<super::request_capture::RequestCaptureSeed>>,
    prompt_cache: Arc<super::prompt_cache::PromptCacheTracker>,
    prompt_cache_creation_controller:
        Arc<super::prompt_cache_creation_control::PromptCacheCreationController>,
    pricing_catalog: Arc<super::pricing::PricingCatalog>,
    request_id: String,
    error_id: String,
    endpoint: String,
    stream: bool,
    model: String,
    upstream_model: Option<String>,
    model_resolution_source: Option<String>,
    model_resolution_note: Option<String>,
    requested_max_tokens: i32,
    /// 规范化后的 stop_sequences，由代理在输出侧实现。
    stop_sequences: Vec<String>,
    /// 推理对客户端隐藏（`display` 为 `omitted`/`updates`，或请求没写 `display` 而模型的
    /// 官方默认是 `omitted`）：thinking 块只下发空文本与 signature。
    omit_thinking_display: bool,
    force_hide_thinking: bool,
    /// 客户端带 `thinking-token-count-2026-05-13` beta：隐藏推理期间附带 `estimated_tokens`。
    report_thinking_token_estimates: bool,
    /// 是否清洗正文中复述的代理注入控制块；客户端自身使用同名标签时关闭。
    strip_injected_control_blocks: bool,
    /// Remove channel-revealing self-descriptions from assistant text (identity output guard),
    /// resolved for this request's route and stream mode.
    identity_output_guard: bool,
    /// Forced model mapping: the model the client asked for. Self-descriptions naming the serving
    /// model are rewritten to it, in text and visible thinking.
    display_identity: Option<super::identity_guard::DisplayIdentity>,
    /// Forced model mapping: input tokens of the client's original request.
    client_input_tokens: Option<i32>,
    /// Forced model mapping: how much of that input the client marked as a cacheable prefix.
    cacheable_input_tokens: Option<i32>,
    /// Forced model mapping: the reply to an input-too-long rejection left after the server-side
    /// re-fit.
    forced_too_long_response: Option<ForcedTooLongResponse>,
    /// Forced model mapping to a model that returns the text it writes between tool calls as
    /// thinking blocks (Opus 5.5, the Fable / Mythos 5 family): `None` leaves the text alone,
    /// `Some(false)` sends it as an empty thinking block (`display: "omitted"`), `Some(true)` keeps it
    /// as a progress update (`display: "updates"`).
    interleaved_text_as_thinking: Option<bool>,
    downstream_stop_reason: Arc<Mutex<Option<String>>>,
    conversation_id: Option<String>,
    request_api_key_id: Option<String>,
    prompt_cache_scope_conversation_id: Option<String>,
    input_tokens: i32,
    context_window_tokens: i32,
    prompt_cache_profile: Option<PromptCacheProfile>,
    kiro_rs_tool_prompt_cache_plan: Option<KiroRsToolPromptCachePlan>,
    stable_segment_prompt_cache_plan: Option<StableSegmentPromptCachePlan>,
    prompt_cache_route_namespace: Option<String>,
    prompt_cache_strategy_type: PromptCacheStrategyType,
    simulation_mode: PromptCacheSimulationMode,
    prompt_cache_target_read_ratio: f64,
    prompt_cache_token_scale: f64,
    prompt_cache_max_simulated_input_tokens: i32,
    prompt_cache_cap_jitter_min_tokens: i32,
    prompt_cache_cap_jitter_max_tokens: i32,
    prompt_cache_scale_min_input_tokens: i32,
    prompt_cache_creation_control: PromptCacheCreationControlConfig,
    prompt_cache_bounds: PromptCacheBounds,
    stable_segment_cache_policy: StableSegmentCachePolicy,
    reported_cache_usage_policy: Option<super::cache::ReportedCacheUsagePolicy>,
    cache_hit_shaping: CacheHitShapingContext,
    /// 冷请求下游 usage 约束开关（路由 `coldRequestGuard.enabled`，默认关闭）。
    cold_request_guard: bool,
    /// 本地账号缓存写入时长（路由 `cacheTtl.local`），在最终下游 usage 上统一应用。
    /// no_cache 路由（含非流式透传）为 `None`，保留上游原始拆分。
    cache_write_ttl: Option<super::cache::CacheWriteTtl>,
    /// Kiro-RS Tool Plus 策略：下游 usage 由该策略独立整形。
    kiro_rs_tool_plus: Option<KiroRsToolPlusRequest>,
    simulated_usage: Option<super::cache::CacheSimulation>,
    simulated_source: Option<UsageSource>,
    payload_breakdown: Option<PayloadByteBreakdown>,
    payload_guard_report: Option<PayloadGuardReport>,
    error_metadata: Arc<Mutex<Option<serde_json::Value>>>,
    route_subtype_override: Option<UsageRouteSubtype>,
    fallback_reason: Option<String>,
    local_preflight: Option<serde_json::Value>,
    external_attempts: Vec<ExternalPoolAttempt>,
    started_at: Instant,
    first_token_latency_ms: Arc<AtomicU64>,
    capacity_weight_units: Arc<AtomicU32>,
    latency: RequestLatencyTraceState,
    /// Set once a usage record has been written for this request, shared by every clone, so a
    /// guard that fires on cancellation never writes a second record.
    recorded: Arc<AtomicBool>,
    billing_override: Arc<Mutex<Option<super::cache::CacheUsage>>>,
    delivered: Arc<Mutex<super::response_delivery::Delivery>>,
}

#[derive(Clone)]
struct RequestLatencyTraceState {
    inference_attempt_budget: Arc<InferenceAttemptBudget>,
    /// HTTP status this request answers with when it ends as an empty turn before any byte was
    /// sent (`emptyTurnErrorStatusCode`); only used to label the usage record.
    empty_turn_status: Arc<std::sync::atomic::AtomicU16>,
    payload_guard_ms: Option<u64>,
    upstream_header_latency_ms: Arc<AtomicU64>,
    first_upstream_chunk_latency_ms: Arc<AtomicU64>,
    first_thinking_delta_latency_ms: Arc<AtomicU64>,
    first_visible_text_delta_latency_ms: Arc<AtomicU64>,
    client_dropped_latency_ms: Arc<AtomicU64>,
    upstream_chunks_seen: Arc<AtomicU32>,
    events_seen_before_first_output: Arc<AtomicU32>,
    chunks_before_first_output: Arc<AtomicU32>,
    events_before_first_output: Arc<AtomicU32>,
    upstream_bytes_before_first_output: Arc<AtomicU64>,
    upstream_frames_before_first_output: Arc<AtomicU32>,
    upstream_events_before_first_output: Arc<AtomicU32>,
    upstream_frames_without_downstream_events_before_first_output: Arc<AtomicU32>,
    upstream_pending_chunks_before_first_output: Arc<AtomicU32>,
    upstream_frame_decode_errors_before_first_output: Arc<AtomicU32>,
    upstream_event_parse_errors_before_first_output: Arc<AtomicU32>,
    upstream_event_types_before_first_output: Arc<Mutex<HashMap<&'static str, u32>>>,
    stream_retry_attempts: Arc<AtomicU32>,
    stream_retry_dispatch_failures: Arc<AtomicU32>,
    stream_retry_reasons: Arc<Mutex<Vec<String>>>,
    terminal_reason: Arc<Mutex<Option<StreamTerminalReason>>>,
    upstream_message_status: Arc<Mutex<Option<String>>>,
    saw_upstream_completed: Arc<Mutex<Option<bool>>>,
    stop_reason_source: Arc<Mutex<Option<String>>>,
    suspected_intent_preamble_end_turn: Arc<Mutex<Option<bool>>>,
    intent_preamble_risk: Arc<Mutex<Option<String>>>,
    suspected_tool_context_leak_end_turn: Arc<Mutex<Option<bool>>>,
    tool_context_leak_markers: Arc<Mutex<Option<Vec<String>>>>,
    suppressed_tool_context_leak_blocks: Arc<Mutex<Option<u32>>>,
    suppressed_tool_context_leak_chars: Arc<Mutex<Option<u64>>>,
    suppressed_tool_context_leak_kinds: Arc<Mutex<Option<Vec<String>>>>,
    assistant_tail_intent_hint: Arc<Mutex<Option<bool>>>,
    end_turn_anomaly_reason: Arc<Mutex<Option<String>>>,
    end_turn_anomaly_risk: Arc<Mutex<Option<String>>>,
    upstream_eof_without_completed: Arc<Mutex<Option<bool>>>,
    last_upstream_event_type: Arc<Mutex<Option<String>>>,
    last_upstream_events: Arc<Mutex<Option<Vec<String>>>>,
    saw_upstream_assistant_response: Arc<Mutex<Option<bool>>>,
    saw_upstream_tool_use: Arc<Mutex<Option<bool>>>,
    saw_upstream_metadata: Arc<Mutex<Option<bool>>>,
    last_assistant_content_chars: Arc<Mutex<Option<u32>>>,
    filtered_trivial_text_blocks: Arc<Mutex<Option<u32>>>,
    filtered_trivial_text_chars: Arc<Mutex<Option<u32>>>,
    tool_choice_violation: Arc<Mutex<Option<String>>>,
    dropped_tool_uses: Arc<Mutex<Option<Vec<String>>>>,
    websearch_mode: Arc<Mutex<Option<String>>>,
    web_search_requests: Arc<Mutex<Option<u32>>>,
}

impl RequestLatencyTraceState {
    #[cfg(test)]
    fn new() -> Self {
        Self::with_inference_attempt_budget(Arc::new(InferenceAttemptBudget::new(
            DEFAULT_INFERENCE_UPSTREAM_MAX_ATTEMPTS,
        )))
    }

    fn with_inference_attempt_budget(
        inference_attempt_budget: Arc<InferenceAttemptBudget>,
    ) -> Self {
        Self {
            inference_attempt_budget,
            empty_turn_status: Arc::new(std::sync::atomic::AtomicU16::new(502)),
            payload_guard_ms: None,
            upstream_header_latency_ms: Arc::new(AtomicU64::new(0)),
            first_upstream_chunk_latency_ms: Arc::new(AtomicU64::new(0)),
            first_thinking_delta_latency_ms: Arc::new(AtomicU64::new(0)),
            first_visible_text_delta_latency_ms: Arc::new(AtomicU64::new(0)),
            client_dropped_latency_ms: Arc::new(AtomicU64::new(0)),
            upstream_chunks_seen: Arc::new(AtomicU32::new(0)),
            events_seen_before_first_output: Arc::new(AtomicU32::new(0)),
            chunks_before_first_output: Arc::new(AtomicU32::new(LATENCY_COUNTER_UNSET)),
            events_before_first_output: Arc::new(AtomicU32::new(LATENCY_COUNTER_UNSET)),
            upstream_bytes_before_first_output: Arc::new(AtomicU64::new(0)),
            upstream_frames_before_first_output: Arc::new(AtomicU32::new(0)),
            upstream_events_before_first_output: Arc::new(AtomicU32::new(0)),
            upstream_frames_without_downstream_events_before_first_output: Arc::new(
                AtomicU32::new(0),
            ),
            upstream_pending_chunks_before_first_output: Arc::new(AtomicU32::new(0)),
            upstream_frame_decode_errors_before_first_output: Arc::new(AtomicU32::new(0)),
            upstream_event_parse_errors_before_first_output: Arc::new(AtomicU32::new(0)),
            upstream_event_types_before_first_output: Arc::new(Mutex::new(HashMap::new())),
            stream_retry_attempts: Arc::new(AtomicU32::new(0)),
            stream_retry_dispatch_failures: Arc::new(AtomicU32::new(0)),
            stream_retry_reasons: Arc::new(Mutex::new(Vec::new())),
            terminal_reason: Arc::new(Mutex::new(None)),
            upstream_message_status: Arc::new(Mutex::new(None)),
            saw_upstream_completed: Arc::new(Mutex::new(None)),
            stop_reason_source: Arc::new(Mutex::new(None)),
            suspected_intent_preamble_end_turn: Arc::new(Mutex::new(None)),
            intent_preamble_risk: Arc::new(Mutex::new(None)),
            suspected_tool_context_leak_end_turn: Arc::new(Mutex::new(None)),
            tool_context_leak_markers: Arc::new(Mutex::new(None)),
            suppressed_tool_context_leak_blocks: Arc::new(Mutex::new(None)),
            suppressed_tool_context_leak_chars: Arc::new(Mutex::new(None)),
            suppressed_tool_context_leak_kinds: Arc::new(Mutex::new(None)),
            assistant_tail_intent_hint: Arc::new(Mutex::new(None)),
            end_turn_anomaly_reason: Arc::new(Mutex::new(None)),
            end_turn_anomaly_risk: Arc::new(Mutex::new(None)),
            upstream_eof_without_completed: Arc::new(Mutex::new(None)),
            last_upstream_event_type: Arc::new(Mutex::new(None)),
            last_upstream_events: Arc::new(Mutex::new(None)),
            saw_upstream_assistant_response: Arc::new(Mutex::new(None)),
            saw_upstream_tool_use: Arc::new(Mutex::new(None)),
            saw_upstream_metadata: Arc::new(Mutex::new(None)),
            last_assistant_content_chars: Arc::new(Mutex::new(None)),
            filtered_trivial_text_blocks: Arc::new(Mutex::new(None)),
            filtered_trivial_text_chars: Arc::new(Mutex::new(None)),
            tool_choice_violation: Arc::new(Mutex::new(None)),
            dropped_tool_uses: Arc::new(Mutex::new(None)),
            websearch_mode: Arc::new(Mutex::new(None)),
            web_search_requests: Arc::new(Mutex::new(None)),
        }
    }
}

fn load_latency_ms(value: &AtomicU64) -> Option<u64> {
    let value = value.load(Ordering::Acquire);
    (value > 0).then_some(value)
}

fn load_latency_counter(value: &AtomicU32) -> Option<u32> {
    let value = value.load(Ordering::Acquire);
    (value != LATENCY_COUNTER_UNSET).then_some(value)
}

fn short_digest_hex(digest: &[u8]) -> String {
    let mut out = String::with_capacity(OBSERVABILITY_HASH_BYTES * 2);
    for byte in digest.iter().take(OBSERVABILITY_HASH_BYTES) {
        let _ = write!(out, "{:02x}", byte);
    }
    out
}

fn short_text_hash(text: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(text.as_bytes());
    let digest = hasher.finalize();
    short_digest_hex(&digest)
}

fn value_kind(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn summarize_anthropic_content(content: &Value) -> AnthropicContentSummary {
    let mut text = TextDigestBuilder::new();
    let mut summary = AnthropicContentSummary {
        kind: value_kind(content),
        text: TextDigestSummary::default(),
        tool_result_count: 0,
        tool_use_count: 0,
        image_count: 0,
        document_count: 0,
        other_block_count: 0,
    };

    summarize_anthropic_content_value(content, &mut summary, &mut text);
    summary.text = text.finish();
    summary
}

fn summarize_anthropic_content_value(
    content: &Value,
    summary: &mut AnthropicContentSummary,
    text: &mut TextDigestBuilder,
) {
    match content {
        Value::String(value) => text.add_text(value),
        Value::Array(blocks) => {
            for block in blocks {
                summarize_anthropic_content_block(block, summary, text);
            }
        }
        Value::Object(_) => summarize_anthropic_content_block(content, summary, text),
        _ => {}
    }
}

fn summarize_anthropic_content_block(
    block: &Value,
    summary: &mut AnthropicContentSummary,
    text: &mut TextDigestBuilder,
) {
    let Some(object) = block.as_object() else {
        if let Some(value) = block.as_str() {
            text.add_text(value);
        } else {
            summary.other_block_count = summary.other_block_count.saturating_add(1);
        }
        return;
    };

    match object.get("type").and_then(Value::as_str) {
        Some("text") => {
            if let Some(value) = object.get("text").and_then(Value::as_str) {
                text.add_text(value);
            }
        }
        Some("tool_result") => {
            summary.tool_result_count = summary.tool_result_count.saturating_add(1);
        }
        Some("tool_use") => {
            summary.tool_use_count = summary.tool_use_count.saturating_add(1);
        }
        Some("image") | Some("image_url") => {
            summary.image_count = summary.image_count.saturating_add(1);
        }
        Some("document") => {
            summary.document_count = summary.document_count.saturating_add(1);
        }
        Some(_) => {
            if let Some(value) = object.get("text").and_then(Value::as_str) {
                text.add_text(value);
            } else {
                summary.other_block_count = summary.other_block_count.saturating_add(1);
            }
        }
        None => {
            if let Some(value) = object.get("text").and_then(Value::as_str) {
                text.add_text(value);
            } else {
                summary.other_block_count = summary.other_block_count.saturating_add(1);
            }
        }
    }
}

fn count_tool_use_blocks(content: &Value) -> usize {
    match content {
        Value::Array(blocks) => blocks.iter().map(count_tool_use_blocks).sum(),
        Value::Object(object) => usize::from(
            object
                .get("type")
                .and_then(Value::as_str)
                .is_some_and(|block_type| block_type == "tool_use"),
        ),
        _ => 0,
    }
}

fn log_anthropic_request_summary(endpoint: &str, payload: &MessagesRequest) {
    if !tracing::enabled!(tracing::Level::DEBUG) {
        return;
    }

    let last_user = payload
        .messages
        .iter()
        .enumerate()
        .rev()
        .find(|(_, message)| message.role == "user");
    let (last_user_index, last_user_summary) = last_user
        .map(|(index, message)| {
            (
                Some(index),
                Some(summarize_anthropic_content(&message.content)),
            )
        })
        .unwrap_or((None, None));
    let assistant_tool_use_count: usize = payload
        .messages
        .iter()
        .filter(|message| message.role == "assistant")
        .map(|message| count_tool_use_blocks(&message.content))
        .sum();
    let metadata_user_hash = payload
        .metadata
        .as_ref()
        .and_then(|metadata| metadata.user_id.as_deref())
        .map(short_text_hash);

    tracing::debug!(
        endpoint,
        model = %payload.model,
        message_count = payload.messages.len(),
        last_user_index = ?last_user_index,
        last_user_content_kind = last_user_summary.as_ref().map(|summary| summary.kind),
        last_user_text_bytes = last_user_summary.as_ref().map(|summary| summary.text.bytes).unwrap_or(0),
        last_user_text_chars = last_user_summary.as_ref().map(|summary| summary.text.chars).unwrap_or(0),
        last_user_text_segments = last_user_summary.as_ref().map(|summary| summary.text.segments).unwrap_or(0),
        last_user_text_hash = ?last_user_summary.as_ref().and_then(|summary| summary.text.hash.as_deref()),
        last_user_tool_result_count = last_user_summary.as_ref().map(|summary| summary.tool_result_count).unwrap_or(0),
        last_user_tool_use_count = last_user_summary.as_ref().map(|summary| summary.tool_use_count).unwrap_or(0),
        last_user_image_count = last_user_summary.as_ref().map(|summary| summary.image_count).unwrap_or(0),
        last_user_document_count = last_user_summary.as_ref().map(|summary| summary.document_count).unwrap_or(0),
        last_user_other_block_count = last_user_summary.as_ref().map(|summary| summary.other_block_count).unwrap_or(0),
        assistant_tool_use_count,
        tool_definition_count = payload.tools.as_ref().map(Vec::len).unwrap_or(0),
        system_message_count = payload.system.as_ref().map(Vec::len).unwrap_or(0),
        metadata_user_hash = ?metadata_user_hash,
        "Anthropic request summary"
    );
}

fn log_thinking_request_trace(
    endpoint: &str,
    payload: &MessagesRequest,
    runtime_config: &RequestRuntimeConfig,
) {
    if !tracing::enabled!(tracing::Level::DEBUG) {
        return;
    }

    let thinking_type = payload
        .thinking
        .as_ref()
        .map(|thinking| thinking.thinking_type.as_str());
    let thinking_requested = payload
        .thinking
        .as_ref()
        .is_some_and(|thinking| thinking.is_enabled());
    let output_effort = payload
        .output_config
        .as_ref()
        .and_then(|config| config.effort.as_deref());
    let latest_user_has_visible_thinking_signal =
        request_has_claude_code_visible_thinking_signal(payload);

    let trigger_mode = runtime_config.route_features_for(endpoint).thinking_trigger;
    tracing::debug!(
        endpoint,
        model = %payload.model,
        trigger_mode = ?trigger_mode,
        thinking_requested,
        thinking_type = ?thinking_type,
        output_effort = ?output_effort,
        force_visible_thinking = should_force_visible_thinking(payload, trigger_mode),
        latest_user_has_visible_thinking_signal,
        "Anthropic thinking request trace"
    );
}

fn log_kiro_conversion_summary(
    endpoint: &str,
    payload: &MessagesRequest,
    model_resolution: &ModelResolution,
    kiro_request: &KiroRequest,
    request_bytes: usize,
    payload_guard_report: Option<&PayloadGuardReport>,
    warnings: &ProxyWarnings,
    discovered_reasoning_capability: bool,
) {
    if !tracing::enabled!(tracing::Level::DEBUG) {
        return;
    }

    let current_user_input = &kiro_request
        .conversation_state
        .current_message
        .user_input_message;
    let current_context = &current_user_input.user_input_message_context;
    let current_content = current_user_input.content.as_str();
    let warnings_header = warnings.encode_header();
    let history_entries = kiro_request.conversation_state.history.len();
    let original_history_entries = payload_guard_report
        .map(|report| report.original_history_entries)
        .unwrap_or(history_entries);
    let final_history_entries = payload_guard_report
        .map(|report| report.final_history_entries)
        .unwrap_or(history_entries);
    let (reasoning_path, reasoning_effort) =
        match kiro_request.additional_model_request_fields.as_ref() {
            Some(fields) if fields.output_config.is_some() => (
                Some("output_config"),
                fields
                    .output_config
                    .as_ref()
                    .map(|config| config.effort.as_str()),
            ),
            Some(fields) if fields.reasoning.is_some() => (
                Some("reasoning"),
                fields
                    .reasoning
                    .as_ref()
                    .map(|config| config.effort.as_str()),
            ),
            Some(fields) if fields.thinking.is_some() => (Some("thinking"), None),
            _ => (None, None),
        };
    let (native_thinking_type, native_thinking_display) = kiro_request
        .additional_model_request_fields
        .as_ref()
        .and_then(|fields| fields.thinking.as_ref())
        .map(|thinking| {
            (
                Some(thinking.thinking_type.as_str()),
                thinking.display.as_deref(),
            )
        })
        .unwrap_or((None, None));
    let reasoning_source = reasoning_path.map(|_| {
        if discovered_reasoning_capability {
            "kiro_model_schema"
        } else {
            "legacy_model_fallback"
        }
    });

    tracing::debug!(
        endpoint,
        requested_model = %payload.model,
        upstream_model = ?model_resolution.upstream_model,
        conversation_id = %kiro_request.conversation_state.conversation_id,
        request_bytes,
        payload_guard_enabled = payload_guard_report.is_some(),
        original_history_entries,
        final_history_entries,
        current_message_bytes = current_content.len(),
        current_message_chars = current_content.chars().count(),
        current_message_hash = %short_text_hash(current_content),
        current_tool_count = current_context.tools.len(),
        current_tool_result_count = current_context.tool_results.len(),
        current_image_count = current_user_input.images.len(),
        reasoning_path = ?reasoning_path,
        reasoning_effort = ?reasoning_effort,
        native_thinking_type = ?native_thinking_type,
        native_thinking_display = ?native_thinking_display,
        reasoning_source = ?reasoning_source,
        warning_header = ?warnings_header,
        warning_prefill_dropped = warnings.prefill_dropped,
        warning_orphan_tool_results = warnings.orphan_tool_results,
        warning_orphan_tool_results_textified = warnings.orphan_tool_results_textified,
        warning_orphan_tool_uses = warnings.orphan_tool_uses,
        warning_duplicate_tool_results = warnings.duplicate_tool_results,
        warning_duplicate_tool_results_textified = warnings.duplicate_tool_results_textified,
        warning_tool_result_content_placeholders = warnings.tool_result_content_placeholders,
        warning_empty_content_placeholders = warnings.empty_content_placeholders,
        warning_sanitized_assistant_history_leaks = warnings.sanitized_assistant_history_leaks,
        warning_sanitized_assistant_history_leak_chars = warnings
            .sanitized_assistant_history_leak_chars,
        "Kiro conversion summary"
    );
}

fn saturating_fetch_add_u32(value: &AtomicU32, amount: u32) {
    let _ = value.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
        Some(current.saturating_add(amount))
    });
}

fn saturating_fetch_add_u64(value: &AtomicU64, amount: u64) {
    let _ = value.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
        Some(current.saturating_add(amount))
    });
}

#[derive(Clone)]
struct ExternalFallbackContext {
    provider: Arc<KiroProvider>,
    manager: Arc<ExternalPoolManager>,
    config: ExternalPoolsConfig,
    force_hide_thinking: bool,
    integer_output_constraint_enabled: bool,
    effective_raw_body: Bytes,
    effective_raw_probe: Arc<RawMessagesBodyProbe>,
    raw_body: Bytes,
    headers: HeaderMap,
    endpoint: String,
    compat_profile: CompatProfile,
    payload: MessagesRequest,
    request_input_tokens: i32,
    model_resolution: Option<ModelResolution>,
    /// Upstream Kiro model id of the local resolution; local pool state is keyed by it, while
    /// external routing keeps the request model.
    local_upstream_model: Option<String>,
    reported_usage: ReportedUsageConfig,
    prompt_cache: Arc<super::prompt_cache::PromptCacheTracker>,
    prompt_cache_creation_controller:
        Arc<super::prompt_cache_creation_control::PromptCacheCreationController>,
    prompt_cache_strategy_type: PromptCacheStrategyType,
    prompt_cache_simulation_mode: PromptCacheSimulationMode,
    prompt_cache_route_namespace: Option<String>,
    cache_ttl_mode: crate::model::config::CacheTtlMode,
    zero_usage_repair: crate::model::config::ZeroUsageRepairPolicy,
    /// 路由功能“返回请求模型”。
    return_request_model: bool,
    prompt_cache_target_read_ratio: f64,
    prompt_cache_token_scale: f64,
    prompt_cache_max_simulated_input_tokens: i32,
    prompt_cache_cap_jitter_min_tokens: i32,
    prompt_cache_cap_jitter_max_tokens: i32,
    prompt_cache_scale_min_input_tokens: i32,
    prompt_cache_creation_control: PromptCacheCreationControlConfig,
    prompt_cache_bounds: PromptCacheBounds,
    kiro_rs_tool_cache_policy: KiroRsToolCachePolicy,
    kiro_rs_tool_plus_cache_policy: crate::model::config::KiroRsToolPlusCachePolicy,
    stable_segment_cache_policy: StableSegmentCachePolicy,
    cache_hit_shaping_policy: crate::model::config::CacheHitShapingPolicy,
    model_capabilities: Arc<super::model_capabilities::ModelCapabilitiesCatalog>,
    pricing_catalog: Arc<super::pricing::PricingCatalog>,
    recorder: Arc<super::usage::UsageRecorder>,
    payload_guard_external_enabled: bool,
    payload_guard_initial_config: PayloadGuardConfig,
    payload_guard_retry_config: Option<PayloadGuardConfig>,
    inference_attempt_budget: Arc<InferenceAttemptBudget>,
    request_api_key_id: Option<String>,
    requires_normalized_body: bool,
    raw_preflight_failure: Option<RawExternalPreflightFailure>,
    stream_pre_output_hold: Option<Duration>,
}

struct LocalPoolPreflightExternalOutcome {
    outcome: ExternalPoolForwardOutcome,
    local_reason: String,
}

#[derive(Clone)]
struct RawExternalPreflightFailure {
    local_reason: String,
    error: ExternalPoolFinalError,
}

enum RawExternalPreflightDecision {
    Response(Response),
    ContinueWithLocalRescue(RawExternalPreflightFailure),
}

#[derive(Clone)]
struct CredentialUsageContext {
    request: RequestUsageContext,
    credential_id: Option<u64>,
    credential_label: Option<String>,
    sticky_bound: bool,
    fallback_from_sticky: bool,
    credential_attempts: Vec<KiroCredentialAttempt>,
    error_metadata: Option<serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CredentialErrorHint {
    id: u64,
    label: Option<String>,
}

#[derive(Debug, Clone)]
struct RequestRuntimeConfig {
    provider_config: Option<Arc<Config>>,
    extract_thinking: bool,
    force_hide_thinking: bool,
    reasoning_extraction_guard: crate::model::config::ReasoningExtractionGuard,
    request_screening: crate::model::config::RequestScreeningConfig,
    screening_rules_hash: std::sync::OnceLock<String>,
    thinking_policy: crate::model::thinking_policy::ThinkingPolicyConfig,
    prompt_cache_simulation_mode: PromptCacheSimulationMode,
    prompt_cache_target_read_ratio: f64,
    prompt_cache_token_scale: f64,
    prompt_cache_max_simulated_input_tokens: i32,
    prompt_cache_cap_jitter_min_tokens: i32,
    prompt_cache_cap_jitter_max_tokens: i32,
    prompt_cache_scale_min_input_tokens: i32,
    prompt_cache_creation_control: PromptCacheCreationControlConfig,
    prompt_cache_bounds: PromptCacheBounds,
    reported_usage: ReportedUsageConfig,
    cache_policy: CachePolicyConfig,
    defined_cache_routes: Vec<String>,
    compat_profile: CompatProfile,
    model_resolution_mode: ModelResolutionMode,
    model_mapping: ModelMappingConfig,
    forced_model_mapping: crate::model::forced_model_mapping::ForcedModelMappingConfig,
    subscription_model_lists: crate::model::config::SubscriptionModelLists,
    expose_proxy_warnings: bool,
    payload_guard_enabled: bool,
    payload_guard_mode: PayloadGuardMode,
    payload_too_long_handling: crate::model::config::PayloadTooLongHandling,
    payload_guard_max_bytes: usize,
    payload_guard_kiro_max_weight: usize,
    payload_guard_safety_margin_bytes: usize,
    payload_guard_trim_history: bool,
    payload_guard_external_enabled: bool,
    kiro_cache_point_enabled: bool,
    kiro_cache_point_tools_only: bool,
    kiro_cache_point_record_plan: bool,
    kiro_upstream_stream_idle_timeout_secs: u64,
    kiro_upstream_stream_max_duration_secs: u64,
    stream_keepalive_interval_secs: u64,
    stream_pre_output_hold_secs: u64,
    stream_first_output_timeout_secs: u64,
    kiro_upstream_stream_retry_enabled: bool,
    kiro_upstream_stream_retry_max_attempts: u32,
    kiro_upstream_usage_only_retry_max_attempts: u32,
    empty_response_policy: EmptyResponsePolicy,
    inference_upstream_max_attempts: u32,
    inference_first_output_timeout_secs: u64,
    auxiliary_upstream_max_attempts: u32,
    kiro_upstream_stream_retry_on_idle_timeout: bool,
    kiro_upstream_stream_retry_on_read_error: bool,
    kiro_upstream_stream_retry_on_status_error: bool,
    image_processing: ImageProcessingConfig,
    body_conversion: BodyConversionConfig,
    prompt_injection: PromptInjectionConfig,
    strip_system_reminders_enabled: bool,
    route_features: RouteFeaturesConfig,
    claude_models_only: bool,
    missing_max_tokens: MissingMaxTokensConfig,
    local_request_compat: crate::model::config::LocalRequestCompatConfig,
    payload_shaping: PayloadShapingConfig,
    external_pools: ExternalPoolsConfig,
    request_capture: crate::model::config::RequestCaptureConfig,
}

impl RequestRuntimeConfig {
    fn screening_rules_hash(&self) -> &str {
        self.screening_rules_hash.get_or_init(|| {
            use sha2::{Digest, Sha256};
            let rules =
                serde_json::to_value(self.request_screening.response_view()).unwrap_or_default();
            hex::encode(Sha256::digest(rules.to_string().as_bytes()))
        })
    }

    /// `endpoint` 上生效的路由功能。
    fn route_features_for(&self, endpoint: &str) -> RouteFeatureSet {
        self.route_features.resolve(endpoint)
    }

    /// `endpoint` 上生效的强制模型收敛配置；未开启时为 `None`。
    fn forced_model_mapping_for(
        &self,
        endpoint: &str,
    ) -> Option<&crate::model::forced_model_mapping::ForcedModelMappingConfig> {
        self.forced_model_mapping
            .applies_to(endpoint)
            .then_some(&self.forced_model_mapping)
    }

    /// `endpoint` 上允许注入的项。
    fn injections_for(
        &self,
        endpoint: &str,
        upstream: crate::model::config::UpstreamKind,
    ) -> crate::model::config::ResolvedInjections {
        crate::model::config::ResolvedInjections::resolve(
            endpoint,
            upstream,
            self.compat_profile,
            &self.prompt_injection,
        )
    }

    /// 外部池流式首输出前的静默保留窗口；0 表示一直保留到首个语义输出。
    fn external_stream_pre_output_hold(&self) -> Option<Duration> {
        (self.stream_pre_output_hold_secs > 0)
            .then(|| Duration::from_secs(self.stream_pre_output_hold_secs))
    }

    fn from_app_state(state: &AppState) -> Self {
        Self {
            provider_config: None,
            extract_thinking: state.extract_thinking,
            force_hide_thinking: state.force_hide_thinking,
            reasoning_extraction_guard: state.reasoning_extraction_guard,
            request_screening: state.request_screening.clone(),
            screening_rules_hash: Default::default(),
            thinking_policy: state.thinking_policy.clone(),
            prompt_cache_simulation_mode: state.prompt_cache_simulation_mode,
            prompt_cache_target_read_ratio: state.prompt_cache_target_read_ratio,
            prompt_cache_token_scale: state.prompt_cache_token_scale,
            prompt_cache_max_simulated_input_tokens: state.prompt_cache_max_simulated_input_tokens,
            prompt_cache_cap_jitter_min_tokens: state.prompt_cache_cap_jitter_min_tokens,
            prompt_cache_cap_jitter_max_tokens: state.prompt_cache_cap_jitter_max_tokens,
            prompt_cache_scale_min_input_tokens: state.prompt_cache_scale_min_input_tokens,
            prompt_cache_creation_control: state.prompt_cache_creation_control,
            prompt_cache_bounds: state.prompt_cache_bounds,
            reported_usage: ReportedUsageConfig::clone(&state.reported_usage),
            cache_policy: CachePolicyConfig::clone(&state.cache_policy),
            defined_cache_routes: state.defined_cache_routes.to_vec(),
            compat_profile: state.compat_profile,
            model_resolution_mode: state.model_resolution_mode,
            model_mapping: ModelMappingConfig::clone(&state.model_mapping).normalized(),
            forced_model_mapping: Default::default(),
            subscription_model_lists: Default::default(),
            expose_proxy_warnings: state.expose_proxy_warnings,
            payload_guard_enabled: state.payload_guard_enabled,
            payload_guard_mode: state.payload_guard_mode,
            payload_too_long_handling: crate::model::config::PayloadTooLongHandling::default(),
            payload_guard_max_bytes: state.payload_guard_max_bytes,
            payload_guard_kiro_max_weight: state.payload_guard_kiro_max_weight,
            payload_guard_safety_margin_bytes: state.payload_guard_safety_margin_bytes,
            payload_guard_trim_history: state.payload_guard_trim_history,
            payload_guard_external_enabled: state.payload_guard_external_enabled,
            kiro_cache_point_enabled: state.kiro_cache_point_enabled,
            kiro_cache_point_tools_only: state.kiro_cache_point_tools_only,
            kiro_cache_point_record_plan: state.kiro_cache_point_record_plan,
            kiro_upstream_stream_idle_timeout_secs: state.kiro_upstream_stream_idle_timeout_secs,
            kiro_upstream_stream_max_duration_secs:
                crate::model::config::DEFAULT_KIRO_UPSTREAM_STREAM_MAX_DURATION_SECS,
            stream_keepalive_interval_secs: DEFAULT_STREAM_KEEPALIVE_INTERVAL_SECS,
            stream_pre_output_hold_secs: DEFAULT_STREAM_PRE_OUTPUT_HOLD_SECS,
            stream_first_output_timeout_secs: DEFAULT_STREAM_FIRST_OUTPUT_TIMEOUT_SECS,
            empty_response_policy: Default::default(),
            kiro_upstream_stream_retry_enabled: true,
            kiro_upstream_stream_retry_max_attempts:
                crate::model::config::DEFAULT_KIRO_UPSTREAM_STREAM_RETRY_MAX_ATTEMPTS,
            kiro_upstream_usage_only_retry_max_attempts:
                crate::model::config::DEFAULT_KIRO_UPSTREAM_USAGE_ONLY_RETRY_MAX_ATTEMPTS,
            inference_upstream_max_attempts: DEFAULT_INFERENCE_UPSTREAM_MAX_ATTEMPTS,
            inference_first_output_timeout_secs: 0,
            auxiliary_upstream_max_attempts: DEFAULT_AUXILIARY_UPSTREAM_MAX_ATTEMPTS,
            kiro_upstream_stream_retry_on_idle_timeout: true,
            kiro_upstream_stream_retry_on_read_error: true,
            kiro_upstream_stream_retry_on_status_error: true,
            image_processing: state.image_processing.normalized(),
            body_conversion: BodyConversionConfig::clone(&state.body_conversion),
            prompt_injection: PromptInjectionConfig::clone(&state.prompt_injection).normalized(),
            strip_system_reminders_enabled: state
                .kiro_provider
                .as_ref()
                .map(|provider| {
                    provider
                        .runtime_config_snapshot()
                        .strip_system_reminders_enabled
                })
                .unwrap_or(false),
            route_features: RouteFeaturesConfig::clone(&state.route_features).normalized(),
            claude_models_only: state.claude_models_only,
            missing_max_tokens: state.missing_max_tokens.normalized(),
            local_request_compat: crate::model::config::LocalRequestCompatConfig::default(),
            payload_shaping: state.payload_shaping,
            external_pools: ExternalPoolsConfig::clone(&state.external_pools),
            request_capture: crate::model::config::RequestCaptureConfig::default(),
        }
    }

    fn from_config_with_fallback(config: &Config, fallback: Self) -> Self {
        Self::from_config_with_defaults(
            config,
            fallback.prompt_cache_simulation_mode,
            fallback.prompt_cache_target_read_ratio,
            fallback.prompt_cache_token_scale,
        )
    }

    /// 只依赖运行配置本身（管理端预览用），非有限的比例回落到内置默认。
    fn from_config(config: &Config) -> Self {
        Self::from_config_with_defaults(config, PromptCacheSimulationMode::HighCache, 0.0, 1.0)
    }

    fn from_config_with_defaults(
        config: &Config,
        prompt_cache_simulation_mode: PromptCacheSimulationMode,
        fallback_target_read_ratio: f64,
        fallback_token_scale: f64,
    ) -> Self {
        Self {
            provider_config: Some(Arc::new(config.clone())),
            extract_thinking: config.extract_thinking,
            force_hide_thinking: config.force_hide_thinking,
            reasoning_extraction_guard: config.reasoning_extraction_guard,
            request_screening: config.request_screening.clone(),
            screening_rules_hash: Default::default(),
            thinking_policy: config.thinking_policy.clone(),
            prompt_cache_simulation_mode,
            prompt_cache_target_read_ratio: if config.prompt_cache_target_read_ratio.is_finite() {
                config.prompt_cache_target_read_ratio.clamp(0.0, 0.99)
            } else {
                fallback_target_read_ratio
            },
            prompt_cache_token_scale: if config.prompt_cache_token_scale.is_finite() {
                config.prompt_cache_token_scale.clamp(1.0, 3.0)
            } else {
                fallback_token_scale
            },
            prompt_cache_max_simulated_input_tokens: config
                .prompt_cache_max_simulated_input_tokens
                .max(0),
            prompt_cache_cap_jitter_min_tokens: config.prompt_cache_cap_jitter_min_tokens.max(0),
            prompt_cache_cap_jitter_max_tokens: config.prompt_cache_cap_jitter_max_tokens.max(0),
            prompt_cache_scale_min_input_tokens: config.prompt_cache_scale_min_input_tokens.max(0),
            prompt_cache_creation_control: config.prompt_cache_creation_control.normalized(),
            prompt_cache_bounds: PromptCacheBounds::from_config(
                config.prompt_cache_max_entries_per_account,
                config.prompt_cache_max_entries_global,
                config.prompt_cache_entry_ttl_secs,
                config.prompt_cache_estimated_bytes_limit,
            ),
            reported_usage: config.reported_usage.normalized(),
            cache_policy: config
                .cache_policy
                .clone()
                .with_builtin_path_defaults()
                .with_legacy_defined_cache_route_defaults(&config.defined_cache_routes)
                .normalized(),
            defined_cache_routes: normalize_defined_cache_routes(&config.defined_cache_routes),
            compat_profile: config.compat_profile,
            model_resolution_mode: config.model_resolution_mode,
            model_mapping: config.model_mapping.clone().normalized(),
            forced_model_mapping: config.forced_model_mapping.clone().normalized(),
            subscription_model_lists: config.subscription_model_lists.clone(),
            expose_proxy_warnings: config.expose_proxy_warnings || config.compat_profile.is_debug(),
            payload_guard_enabled: config.payload_guard_enabled,
            payload_guard_mode: config.payload_guard_mode,
            payload_too_long_handling: config.payload_too_long_handling,
            payload_guard_max_bytes: config.payload_guard_max_bytes,
            payload_guard_kiro_max_weight: config.payload_guard_kiro_max_weight,
            payload_guard_safety_margin_bytes: config.payload_guard_safety_margin_bytes,
            payload_guard_trim_history: config.payload_guard_trim_history,
            payload_guard_external_enabled: config.payload_guard_external_enabled,
            kiro_cache_point_enabled: config.kiro_cache_point_enabled,
            kiro_cache_point_tools_only: config.kiro_cache_point_tools_only,
            kiro_cache_point_record_plan: config.kiro_cache_point_record_plan,
            kiro_upstream_stream_idle_timeout_secs: config.kiro_upstream_stream_idle_timeout_secs,
            kiro_upstream_stream_max_duration_secs: config
                .kiro_upstream_stream_max_duration_secs
                .min(crate::model::config::KIRO_UPSTREAM_STREAM_MAX_DURATION_MAX_SECS),
            stream_keepalive_interval_secs: normalize_stream_keepalive_interval_secs(
                config.stream_keepalive_interval_secs,
            ),
            stream_pre_output_hold_secs: config
                .stream_pre_output_hold_secs
                .min(crate::model::config::STREAM_PRE_OUTPUT_HOLD_MAX_SECS),
            stream_first_output_timeout_secs: config
                .stream_first_output_timeout_secs
                .min(crate::model::config::STREAM_FIRST_OUTPUT_TIMEOUT_MAX_SECS),
            empty_response_policy: config.effective_empty_response_policy(),
            kiro_upstream_stream_retry_enabled: config.kiro_upstream_stream_retry_enabled,
            kiro_upstream_stream_retry_max_attempts: config
                .kiro_upstream_stream_retry_max_attempts
                .clamp(1, 100),
            kiro_upstream_usage_only_retry_max_attempts: config
                .kiro_upstream_usage_only_retry_max_attempts
                .clamp(1, 100),
            inference_upstream_max_attempts: config.inference_upstream_max_attempts.clamp(
                MIN_INFERENCE_UPSTREAM_MAX_ATTEMPTS,
                MAX_INFERENCE_UPSTREAM_MAX_ATTEMPTS,
            ),
            inference_first_output_timeout_secs: config
                .inference_first_output_timeout_secs
                .min(crate::model::config::STREAM_FIRST_OUTPUT_TIMEOUT_MAX_SECS),
            auxiliary_upstream_max_attempts: config.auxiliary_upstream_max_attempts.clamp(1, 10),
            kiro_upstream_stream_retry_on_idle_timeout: config
                .kiro_upstream_stream_retry_on_idle_timeout,
            kiro_upstream_stream_retry_on_read_error: config
                .kiro_upstream_stream_retry_on_read_error,
            kiro_upstream_stream_retry_on_status_error: config
                .kiro_upstream_stream_retry_on_status_error,
            image_processing: config.image_processing.normalized(),
            body_conversion: config.body_conversion.clone(),
            prompt_injection: config.prompt_injection.clone().normalized(),
            strip_system_reminders_enabled: config.strip_system_reminders_enabled,
            route_features: config.route_features.clone().normalized(),
            claude_models_only: config.claude_models_only,
            missing_max_tokens: config.missing_max_tokens.normalized(),
            local_request_compat: config.local_request_compat,
            payload_shaping: config.payload_shaping,
            external_pools: config.external_pools.clone(),
            request_capture: config.request_capture.normalized(),
        }
    }

    fn effective_payload_guard_max_bytes(&self) -> usize {
        const MIN_EFFECTIVE_LIMIT_BYTES: usize = 64 * 1024;
        let max_bytes = self.payload_guard_max_bytes;
        if max_bytes == 0 || self.payload_guard_safety_margin_bytes == 0 {
            return max_bytes;
        }
        if max_bytes <= MIN_EFFECTIVE_LIMIT_BYTES {
            return max_bytes;
        }
        let margin = self
            .payload_guard_safety_margin_bytes
            .min(max_bytes.saturating_sub(MIN_EFFECTIVE_LIMIT_BYTES));
        max_bytes.saturating_sub(margin)
    }

    fn payload_guard_config(&self) -> PayloadGuardConfig {
        PayloadGuardConfig {
            enabled: self.payload_guard_enabled,
            max_bytes: self.effective_payload_guard_max_bytes(),
            max_kiro_weight: self.effective_payload_guard_kiro_max_weight(),
            trim_history: self.payload_guard_trim_history,
            shaping: self.payload_shaping,
        }
    }

    fn effective_payload_guard_kiro_max_weight(&self) -> usize {
        if self.payload_guard_max_bytes == 0 {
            0
        } else {
            self.payload_guard_kiro_max_weight
        }
    }

    fn initial_payload_guard_config(&self) -> PayloadGuardConfig {
        match self.payload_guard_mode {
            PayloadGuardMode::Preemptive => self.payload_guard_config(),
            PayloadGuardMode::OnTooLong => PayloadGuardConfig {
                enabled: self.payload_guard_enabled,
                max_bytes: 0,
                max_kiro_weight: 0,
                trim_history: false,
                shaping: self.payload_shaping,
            },
        }
    }

    fn too_long_retry_enabled(&self) -> bool {
        self.payload_guard_mode == PayloadGuardMode::OnTooLong
            && self.payload_guard_enabled
            && self.payload_guard_max_bytes > 0
    }

    /// Whether an upstream input-too-long rejection of this request is trimmed and retried by the
    /// server. With `client_compaction` (default, every route) only Claude Code's own compaction
    /// request is retried, so compaction itself can finish; every other request gets the
    /// protocol `prompt is too long` error and the client compacts, the same as the official API.
    fn too_long_retry_enabled_for(&self, payload: &MessagesRequest) -> bool {
        self.too_long_retry_enabled()
            && (self.payload_too_long_handling
                == crate::model::config::PayloadTooLongHandling::TrimRetry
                || is_claude_code_compaction_request(payload))
    }

    fn legacy_cache_route_policy_default(&self) -> CacheRoutePolicy {
        CacheRoutePolicy {
            cache_type: PromptCacheStrategyType::CurrentHighCache,
            simulation: CacheSimulationPolicy {
                enabled: self.prompt_cache_simulation_mode == PromptCacheSimulationMode::HighCache,
                target_read_ratio: self.prompt_cache_target_read_ratio,
                token_scale: self.prompt_cache_token_scale,
                max_simulated_input_tokens: self.prompt_cache_max_simulated_input_tokens,
                cap_jitter_min_tokens: self.prompt_cache_cap_jitter_min_tokens,
                cap_jitter_max_tokens: self.prompt_cache_cap_jitter_max_tokens,
                scale_min_input_tokens: self.prompt_cache_scale_min_input_tokens,
            }
            .normalized(),
            creation_control: self.prompt_cache_creation_control.normalized(),
            reported_usage: self.reported_usage.default.normalized(),
            cache_point: CachePointPolicy {
                enabled: self.kiro_cache_point_enabled,
                tools_only: self.kiro_cache_point_tools_only,
                record_plan: self.kiro_cache_point_record_plan,
            },
            bounds: CacheBoundsPolicy {
                max_entries_per_account: self.prompt_cache_bounds.max_entries_per_account,
                max_entries_global: self.prompt_cache_bounds.max_entries_global,
                entry_ttl_secs: self.prompt_cache_bounds.entry_ttl.as_secs(),
                estimated_bytes_limit: self.prompt_cache_bounds.estimated_bytes_limit,
            },
            kiro_rs_tool: KiroRsToolCachePolicy::default(),
            stable_segment: StableSegmentCachePolicy::default(),
            hit_shaping: crate::model::config::CacheHitShapingPolicy::default(),
            cold_request_guard: crate::model::config::ColdRequestGuardPolicy::default(),
            kiro_rs_tool_plus: crate::model::config::KiroRsToolPlusCachePolicy::default(),
            cache_ttl: crate::model::config::CacheTtlPolicy::default(),
            zero_usage_repair: crate::model::config::ZeroUsageRepairPolicy::default(),
        }
        .normalized()
    }

    fn cache_policy_for_path(&self, path: &str) -> ResolvedCacheRoutePolicy {
        resolve_cache_policy_for_path(
            self.legacy_cache_route_policy_default(),
            &self.reported_usage,
            &self
                .cache_policy
                .clone()
                .with_builtin_path_defaults()
                .with_legacy_defined_cache_route_defaults(&self.defined_cache_routes),
            path,
        )
    }
}

fn cache_route_for_request_stream(
    cache_route: ResolvedCacheRoutePolicy,
    stream: bool,
) -> ResolvedCacheRoutePolicy {
    if stream
        || !cache_route
            .policy
            .reported_usage
            .skip_non_stream_usage_projection
    {
        return cache_route;
    }

    disable_cache_route(cache_route)
}

/// A request follows the route's cache strategy when it could be cached at all (see
/// `request_qualifies_for_prompt_cache`). With the route's strict check on for this kind of
/// request (`strictCacheEligibilityStream` / `strictCacheEligibilityNonStream`), it must meet the
/// official conditions: a cache breakpoint and a prefix up to it at the model's minimum cacheable
/// length. With the check off (the default) the whole request counts as marked, so only a request
/// shorter than that minimum is left uncached; Anthropic never caches one either. A request that is
/// left uncached keeps the upstream usage and neither reads nor writes the local cache state.
/// Non-streaming requests additionally honour `skipNonStreamUsageProjection` (force no cache).
/// No-cache routes are unchanged.
fn cache_route_for_local_request(
    cache_route: ResolvedCacheRoutePolicy,
    payload: &MessagesRequest,
    top_level_cache_control: bool,
    cache_model: &str,
) -> ResolvedCacheRoutePolicy {
    let strict = cache_route
        .policy
        .reported_usage
        .strict_cache_eligibility(payload.stream);
    if cache_route.policy.cache_type != PromptCacheStrategyType::NoCache
        && !super::prompt_cache::request_qualifies_for_prompt_cache(
            payload,
            top_level_cache_control || !strict,
            cache_model,
        )
    {
        return disable_cache_route(cache_route);
    }
    cache_route_for_request_stream(cache_route, payload.stream)
}

fn disable_cache_route(mut cache_route: ResolvedCacheRoutePolicy) -> ResolvedCacheRoutePolicy {
    cache_route.policy.cache_type = PromptCacheStrategyType::NoCache;
    cache_route.policy.simulation.enabled = false;
    cache_route.policy.creation_control.enabled = false;
    cache_route.policy.cache_point.enabled = false;
    cache_route.policy.reported_usage.enabled = false;
    cache_route.policy = cache_route.policy.normalized();
    cache_route.namespace = None;
    cache_route
}

fn prompt_cache_simulation_mode_for_policy(policy: &CacheRoutePolicy) -> PromptCacheSimulationMode {
    match policy.cache_type {
        PromptCacheStrategyType::CurrentHighCache | PromptCacheStrategyType::BoundedHighCache
            if policy.simulation.enabled =>
        {
            PromptCacheSimulationMode::HighCache
        }
        PromptCacheStrategyType::NoCache
        | PromptCacheStrategyType::Passthrough
        | PromptCacheStrategyType::CurrentHighCache
        | PromptCacheStrategyType::BoundedHighCache
        | PromptCacheStrategyType::KiroRsTool
        | PromptCacheStrategyType::KiroRsToolPlus
        | PromptCacheStrategyType::StableSegmentCache => PromptCacheSimulationMode::Disabled,
    }
}

fn prompt_cache_converter_mode_for_policy(policy: &CacheRoutePolicy) -> PromptCacheSimulationMode {
    match policy.cache_type {
        PromptCacheStrategyType::NoCache | PromptCacheStrategyType::Passthrough => {
            PromptCacheSimulationMode::Disabled
        }
        PromptCacheStrategyType::CurrentHighCache | PromptCacheStrategyType::BoundedHighCache => {
            prompt_cache_simulation_mode_for_policy(policy)
        }
        PromptCacheStrategyType::KiroRsTool
        | PromptCacheStrategyType::KiroRsToolPlus
        | PromptCacheStrategyType::StableSegmentCache => PromptCacheSimulationMode::HighCache,
    }
}

fn prompt_cache_bounds_for_policy(policy: &CacheRoutePolicy) -> PromptCacheBounds {
    PromptCacheBounds::from_config(
        policy.bounds.max_entries_per_account,
        policy.bounds.max_entries_global,
        policy.bounds.entry_ttl_secs,
        policy.bounds.estimated_bytes_limit,
    )
}

fn local_prompt_cache_state_bounds(policy: &CacheRoutePolicy) -> PromptCacheBounds {
    prompt_cache_bounds_for_policy(policy).with_write_ttl(super::cache::CacheWriteTtl::FiveMinutes)
}

fn reported_usage_config_for_policy(policy: ReportedUsagePathPolicy) -> ReportedUsageConfig {
    ReportedUsageConfig {
        default: policy,
        path_overrides: Default::default(),
    }
}

type PayloadGuardRetryBody = (String, Option<String>, KiroRequest);

#[derive(Clone)]
struct PayloadTooLongRetryRequest {
    request: KiroRequest,
    config: PayloadGuardConfig,
    /// Forced model mapping: an `Improperly formed request` rejection also flattens history tool
    /// calls into text on the retry, so a structural problem trimming can't fix does not fail.
    flatten_history_tool_uses: bool,
    /// Forced model mapping: an input-too-long rejection re-fits the request to a smaller budget
    /// and converts it again, instead of trimming the converted request.
    forced_refit: Option<Arc<local_body_pipeline::ForcedRefit>>,
    endpoint: String,
    requested_model: String,
    upstream_model: Option<String>,
    conversation_id: String,
    conversion_warnings: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PayloadTooLongRetryBase {
    Original,
    ThinkingSignatureRetryWithoutHistoryReasoning,
}

/// Opening sentences of Claude Code's compaction prompts: the full summary (`/compact` and
/// auto-compaction) says "of the conversation", the partial summary that keeps the recent
/// messages says "of this conversation" (Claude Code 2.1.283).
const CLAUDE_CODE_COMPACTION_MARKERS: &[&str] = &[
    "create a detailed summary of the conversation",
    "create a detailed summary of this conversation",
];

/// Whether the request is Claude Code's own conversation-compaction request.
fn is_claude_code_compaction_request(payload: &MessagesRequest) -> bool {
    payload.messages.last().is_some_and(|message| {
        if message.role != "user" {
            return false;
        }
        let content = message.content.to_string().to_ascii_lowercase();
        CLAUDE_CODE_COMPACTION_MARKERS
            .iter()
            .any(|marker| content.contains(marker))
    })
}

impl PayloadTooLongRetryRequest {
    #[cfg(test)]
    fn new(
        payload: &MessagesRequest,
        request: &KiroRequest,
        runtime_config: &RequestRuntimeConfig,
        endpoint: &str,
        upstream_model: Option<&str>,
        conversation_id: &str,
        conversion_warnings: Option<String>,
    ) -> Option<Self> {
        Self::new_with_window(
            payload,
            request,
            runtime_config,
            endpoint,
            upstream_model,
            conversation_id,
            conversion_warnings,
            None,
            None,
        )
    }

    /// `forced_window_tokens`: a forced model mapping serves a smaller window than the client
    /// assumes. Every input-too-long rejection is then retried on the server before anything is
    /// returned, since the client never compacts for a window it does not know about:
    /// `forced_refit` (requests near their budget) fits the request again to a smaller budget,
    /// otherwise the converted request is trimmed to the window.
    #[allow(clippy::too_many_arguments)]
    fn new_with_window(
        payload: &MessagesRequest,
        request: &KiroRequest,
        runtime_config: &RequestRuntimeConfig,
        endpoint: &str,
        upstream_model: Option<&str>,
        conversation_id: &str,
        conversion_warnings: Option<String>,
        forced_window_tokens: Option<i32>,
        forced_refit: Option<Arc<local_body_pipeline::ForcedRefit>>,
    ) -> Option<Self> {
        let requested_model = payload.model.as_str();
        let mut config = runtime_config.payload_guard_config();
        if let Some(window_tokens) = forced_window_tokens.filter(|tokens| *tokens > 0) {
            // The client cannot compact for a window it does not know about, so the server
            // always trims and retries, whatever the payload guard settings are. Weight is at least
            // one unit per token; the retry targets 75% of the window, leaving room for the local
            // estimate being low (the upstream already rejected the first, fitted attempt).
            config.enabled = true;
            config.trim_history = true;
            config.shaping.enabled = true;
            config.shaping.discard_historical_thinking = true;
            config.shaping.truncate_historical_tool_results = true;
            config.shaping.fit_current_payload_to_budget = true;
            config.shaping.truncate_current_tool_results = true;
            let window_budget = (window_tokens as usize).saturating_mul(75) / 100;
            config.max_kiro_weight = if config.max_kiro_weight == 0 {
                window_budget
            } else {
                config.max_kiro_weight.min(window_budget)
            }
            .max(1);
            if config.max_bytes == 0 {
                config.max_bytes = (window_tokens as usize).saturating_mul(4);
            }
            return Some(Self {
                request: request.clone(),
                config,
                flatten_history_tool_uses: true,
                forced_refit,
                endpoint: endpoint.to_string(),
                requested_model: requested_model.to_string(),
                upstream_model: upstream_model.map(str::to_string),
                conversation_id: conversation_id.to_string(),
                conversion_warnings,
            });
        }
        if is_claude_code_compaction_request(payload) {
            // Claude Code's compaction request can carry the oversized tool results of the turn
            // being compacted in its current message, where history trimming cannot help. Fit
            // those tool results into the budget so compaction itself finishes; the summary
            // instruction in the user text is left untouched.
            config.shaping.truncate_current_tool_results = true;
            // The generic weighted limit can still be above the model window (Kiro counts
            // tokens, and ASCII text can need fewer than two bytes per token). Weight is at least
            // one unit per token, so capping it at 90% of the window keeps the retried
            // compaction request inside the window.
            let window_tokens = super::converter::get_context_window_size(
                upstream_model.unwrap_or(requested_model),
            )
            .max(1) as usize;
            let window_budget = window_tokens.saturating_mul(9) / 10;
            config.max_kiro_weight = config.max_kiro_weight.min(window_budget).max(1);
            config.max_bytes = config.max_bytes.min(window_budget).max(1);
        }
        runtime_config
            .too_long_retry_enabled_for(payload)
            .then(|| Self {
                request: request.clone(),
                config,
                flatten_history_tool_uses: false,
                forced_refit: None,
                endpoint: endpoint.to_string(),
                requested_model: requested_model.to_string(),
                upstream_model: upstream_model.map(str::to_string),
                conversation_id: conversation_id.to_string(),
                conversion_warnings,
            })
    }

    fn build_retry_body_after_provider_error(
        mut self,
        usage_context: &mut RequestUsageContext,
        attempts: &[KiroCredentialAttempt],
    ) -> Result<(String, Option<String>, KiroRequest), PayloadGuardError> {
        let base = payload_too_long_retry_base_for_provider_attempts(attempts);
        let improperly_formed = attempts.last().is_some_and(|attempt| {
            attempt
                .error_message
                .as_deref()
                .is_some_and(is_upstream_improperly_formed_error)
                || attempt
                    .raw_upstream_error
                    .as_ref()
                    .is_some_and(|raw| is_upstream_improperly_formed_error(&raw.body))
        });
        let too_long = attempts.last().is_some_and(|attempt| {
            attempt
                .error_message
                .as_deref()
                .is_some_and(is_upstream_too_long_error)
                || attempt
                    .raw_upstream_error
                    .as_ref()
                    .is_some_and(|raw| is_upstream_too_long_error(&raw.body))
        });
        if too_long && let Some(refit) = self.forced_refit.take() {
            // Fitting and converting a request this large is CPU work; keep it off the async
            // worker.
            let rebuilt = local_body_pipeline::run_cpu_heavy_in_place(usize::MAX, false, || {
                refit.rebuild(&usage_context.request_id, &self.endpoint)
            });
            match rebuilt {
                Ok(request) => {
                    self.request = request;
                    self.config = refit.guard_config;
                }
                Err(error) => tracing::warn!(
                    request_id = %usage_context.request_id,
                    endpoint = %self.endpoint,
                    error = %error,
                    "forced model mapping could not convert the re-fitted request; trimming the converted request instead"
                ),
            }
        }
        if self.flatten_history_tool_uses && improperly_formed {
            let flattened = self
                .request
                .conversation_state
                .flatten_history_tool_uses_for_compatibility_retry();
            tracing::warn!(
            request_id = %usage_context.request_id,
            endpoint = %self.endpoint,
            flattened_tool_items = flattened,
            "forced model mapping: improperly formed rejection, retrying with history tool calls as text"
               );
        }
        self.build_retry_body_with_base(usage_context, base)
    }

    /// Rebuild once, and spend another upstream attempt only if the rejected
    /// payload actually changes. An unchanged payload retains the original
    /// provider error and follows its existing routing/error path.
    fn prepare_changed_retry_after_provider_error(
        self,
        usage_context: &mut RequestUsageContext,
        attempts: &[KiroCredentialAttempt],
        original_body: &str,
        original_request: &KiroRequest,
    ) -> Option<Result<PayloadGuardRetryBody, PayloadGuardError>> {
        let prior_breakdown = usage_context.payload_breakdown;
        let prior_report = usage_context.payload_guard_report.clone();
        let base = payload_too_long_retry_base_for_provider_attempts(attempts);
        let result = self.build_retry_body_after_provider_error(usage_context, attempts);
        if let Ok((retry_body, _, _)) = &result {
            // The provider may already have removed historical reasoning for a
            // signature retry. Compare against that last sent body, not against
            // the earlier body that the provider has already replaced.
            let last_body = match base {
                PayloadTooLongRetryBase::Original => {
                    Some(std::borrow::Cow::Borrowed(original_body))
                }
                PayloadTooLongRetryBase::ThinkingSignatureRetryWithoutHistoryReasoning => {
                    build_thinking_signature_retry_body(original_request)
                        .ok()
                        .map(std::borrow::Cow::Owned)
                }
            };
            let unchanged = last_body.as_deref().is_some_and(|last_body| {
                last_body == retry_body
                    || serde_json::from_str::<serde_json::Value>(last_body)
                        .ok()
                        .zip(serde_json::from_str::<serde_json::Value>(retry_body).ok())
                        .is_some_and(|(last, retry)| last == retry)
            });
            if unchanged {
                usage_context.payload_breakdown = prior_breakdown;
                usage_context.payload_guard_report = prior_report;
                usage_context.merge_error_metadata(Some(json!({
                    "payloadGuardRetry": {
                        "skipped": true,
                        "reason": "unchanged_payload",
                        "comparisonBase": match base {
                            PayloadTooLongRetryBase::Original => "handler_request_body",
                            PayloadTooLongRetryBase::ThinkingSignatureRetryWithoutHistoryReasoning => "provider_reasoning_compatibility_body",
                        },
                        "additionalUpstreamSends": 0
                    }
                })));
                tracing::warn!(
                    request_id = %usage_context.request_id,
                    "skipping payload guard retry because the rebuilt request is unchanged"
                );
                return None;
            }
        }
        Some(result)
    }

    fn build_retry_body_with_base(
        self,
        usage_context: &mut RequestUsageContext,
        base: PayloadTooLongRetryBase,
    ) -> Result<(String, Option<String>, KiroRequest), PayloadGuardError> {
        let mut request = self.request;
        if base == PayloadTooLongRetryBase::ThinkingSignatureRetryWithoutHistoryReasoning {
            let removed = request
                .conversation_state
                .clear_history_reasoning_content_for_compatibility_retry();
            tracing::warn!(
                request_id = %usage_context.request_id,
                endpoint = %self.endpoint,
                requested_model = %self.requested_model,
                upstream_model = ?self.upstream_model,
                conversation_id = %self.conversation_id,
                removed_history_reasoning_blocks = removed,
                "Kiro too-long retry is rebuilding the provider's thinking-signature retry body before applying payload guard"
            );
        }
        let (request_body, report) = guard_kiro_request(&mut request, self.config)?;
        log_payload_guard_report(
            &report,
            &self.endpoint,
            &self.requested_model,
            self.upstream_model.as_deref(),
            Some(&self.conversation_id),
        );
        let breakdown = breakdown_kiro_request(&request, &request_body);
        log_payload_byte_breakdown(
            should_log_payload_byte_breakdown(&report).then_some(breakdown),
            &report,
            &self.endpoint,
            &self.requested_model,
            self.upstream_model.as_deref(),
            Some(&self.conversation_id),
        );
        usage_context.set_payload_diagnostics(Some(breakdown), report.clone());
        let warnings_header = merge_warning_headers(self.conversion_warnings, Some(&report));
        Ok((request_body, warnings_header, request))
    }
}

#[derive(Clone)]
struct CachePointRetryRequest {
    request: KiroRequest,
    endpoint: String,
    requested_model: String,
    upstream_model: Option<String>,
    conversation_id: String,
}

impl CachePointRetryRequest {
    fn new(
        request: &KiroRequest,
        endpoint: &str,
        requested_model: &str,
        upstream_model: Option<&str>,
        conversation_id: &str,
    ) -> Option<Self> {
        request.has_tool_cache_point_plan().then(|| Self {
            request: request.clone(),
            endpoint: endpoint.to_string(),
            requested_model: requested_model.to_string(),
            upstream_model: upstream_model.map(str::to_string),
            conversation_id: conversation_id.to_string(),
        })
    }

    fn build_retry_body(
        self,
        reason: &str,
        usage_context: &mut RequestUsageContext,
    ) -> Result<(String, KiroRequest), PayloadGuardError> {
        let mut request = self.request;
        let planned = request.clear_tool_cache_point_plan();
        usage_context.attach_cache_point_retry(planned, reason);
        let body = serialize_kiro_request(&request)?;
        tracing::warn!(
            request_id = %usage_context.request_id,
            endpoint = %self.endpoint,
            requested_model = %self.requested_model,
            upstream_model = ?self.upstream_model,
            conversation_id = %self.conversation_id,
            planned_cache_points = planned,
            "Kiro cachePoint payload was rejected; retrying once without cachePoint"
        );
        Ok((body, request))
    }
}

// Per-request view of the runtime config, shared across requests until the config changes.
//
// Building it normalizes and copies several config sections (the cache policy alone is tens of
// KB in production). Every request needs it, including requests that are about to be turned
// away during an overload, so it is built once per config generation and route fallback and
// handed out as an `Arc`.
tokio::task_local! {
    static FROZEN_REQUEST_RUNTIME: Arc<RequestRuntimeConfig>;
}

fn request_runtime_config(state: &AppState, provider: &KiroProvider) -> Arc<RequestRuntimeConfig> {
    if let Ok(snapshot) = FROZEN_REQUEST_RUNTIME.try_with(Arc::clone) {
        return snapshot;
    }

    let (config, generation) = provider.runtime_config_snapshot_with_generation();
    let key = RequestRuntimeConfigCacheKey {
        provider: std::ptr::from_ref(provider) as usize,
        generation,
        prompt_cache_simulation_mode: state.prompt_cache_simulation_mode,
        prompt_cache_target_read_ratio_bits: state.prompt_cache_target_read_ratio.to_bits(),
        prompt_cache_token_scale_bits: state.prompt_cache_token_scale.to_bits(),
    };
    {
        let cache = REQUEST_RUNTIME_CONFIG_CACHE.lock();
        // The key holds a provider address, and an address is reused once the previous
        // provider is dropped. A cached entry only belongs to this provider when it was
        // built from this very config snapshot, so a rebuilt provider never inherits the
        // previous one's runtime config.
        if let Some((_, cached)) = cache.iter().find(|(cached_key, cached)| {
            *cached_key == key
                && cached
                    .provider_config
                    .as_ref()
                    .is_some_and(|cached_config| Arc::ptr_eq(cached_config, &config))
        }) {
            return cached.clone();
        }
    }
    let mut built = RequestRuntimeConfig::from_config_with_fallback(
        &config,
        RequestRuntimeConfig::from_app_state(state),
    );
    built.provider_config = Some(config);
    let built = Arc::new(built);
    let mut cache = REQUEST_RUNTIME_CONFIG_CACHE.lock();
    // Entries of older generations are never asked for again.
    cache.retain(|(cached_key, _)| {
        cached_key.provider != key.provider || cached_key.generation == key.generation
    });
    if cache.len() >= REQUEST_RUNTIME_CONFIG_CACHE_MAX {
        cache.remove(0);
    }
    cache.push((key, built.clone()));
    built
}

/// One entry per route fallback (routers carry different prompt-cache defaults) and provider.
const REQUEST_RUNTIME_CONFIG_CACHE_MAX: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RequestRuntimeConfigCacheKey {
    provider: usize,
    generation: u64,
    prompt_cache_simulation_mode: PromptCacheSimulationMode,
    prompt_cache_target_read_ratio_bits: u64,
    prompt_cache_token_scale_bits: u64,
}

type RequestRuntimeConfigCacheEntry = (RequestRuntimeConfigCacheKey, Arc<RequestRuntimeConfig>);

static REQUEST_RUNTIME_CONFIG_CACHE: std::sync::LazyLock<
    Mutex<Vec<RequestRuntimeConfigCacheEntry>>,
> = std::sync::LazyLock::new(|| Mutex::new(Vec::new()));

fn request_image_processing_config(state: &AppState) -> ImageProcessingConfig {
    state
        .kiro_provider
        .as_ref()
        .map(|provider| request_runtime_config(state, provider).image_processing)
        .unwrap_or_else(|| state.image_processing.normalized())
}

fn external_pool_enabled_for_endpoint(config: &ExternalPoolsConfig, endpoint: &str) -> bool {
    config.external_pools_enabled && config.external_pool_route_allowed(endpoint)
}

#[cfg(test)]
fn parse_messages_payload(raw_body: &Bytes) -> Result<MessagesRequest, Response> {
    let request_id = envelope::request_id();
    request_entry::parse_messages_payload(raw_body, &request_id)
        .map_err(|error| error.to_response(&request_id))
}

#[allow(clippy::too_many_arguments)]
async fn maybe_raw_external_direct_response(
    state: &AppState,
    headers: HeaderMap,
    raw_body: Bytes,
    endpoint: &str,
    inference_attempt_budget: Arc<InferenceAttemptBudget>,
    request_api_key_id: Option<String>,
    ingress_id: Option<String>,
    raw_probe: Arc<RawMessagesBodyProbe>,
) -> Option<Response> {
    let provider = state.kiro_provider.as_ref()?.clone();
    let manager = state.external_pool_manager.clone()?;
    let runtime_config = request_runtime_config(state, &provider);
    let cache_route = runtime_config.cache_policy_for_path(endpoint);
    let config = runtime_config.external_pools.clone();
    if !external_pool_enabled_for_endpoint(&config, endpoint) {
        return None;
    }
    if !raw_external_pool_has_eligible_pool(&manager, &config, endpoint, raw_probe.model.as_deref())
        .await
    {
        return None;
    }

    let reason = manager
        .direct_policy_reason(&config, endpoint, raw_probe.model.as_deref().unwrap_or(""))
        .await?;
    let request_id = inference_attempt_budget.request_id().to_string();
    let direct_model_resolution = raw_probe
        .model
        .as_deref()
        .map(external_request_model_resolution);
    let mut route = raw_external_route_request_with_hints(
        state,
        &runtime_config,
        &cache_route,
        headers,
        raw_body,
        endpoint,
        request_id,
        UsageRouteSubtype::ExternalDirectPolicy,
        None,
        Some(reason),
        None,
        inference_attempt_budget,
        request_api_key_id,
        ingress_id,
        raw_probe,
    );
    if let Some(resolution) = direct_model_resolution {
        route.upstream_model = resolution.upstream_model;
        route.model_resolution_source = Some(resolution.source.as_str().to_string());
        route.model_resolution_note = resolution.note;
    }

    Some(manager.forward_with_failover(config, route).await)
}

#[allow(clippy::too_many_arguments)]
async fn maybe_raw_external_preflight_response(
    state: &AppState,
    headers: HeaderMap,
    raw_body: Bytes,
    endpoint: &str,
    inference_attempt_budget: Arc<InferenceAttemptBudget>,
    request_api_key_id: Option<String>,
    ingress_id: Option<String>,
    raw_probe: Arc<RawMessagesBodyProbe>,
) -> Option<RawExternalPreflightDecision> {
    let provider = state.kiro_provider.as_ref()?.clone();
    let manager = state.external_pool_manager.clone()?;
    let runtime_config = request_runtime_config(state, &provider);
    let cache_route = runtime_config.cache_policy_for_path(endpoint);
    let config = runtime_config.external_pools.clone();
    if !config.local_pool_preflight_enabled
        || !external_pool_enabled_for_endpoint(&config, endpoint)
    {
        return None;
    }
    // Explicit external direct mode is strict: do not enter the local
    // capacity-preflight path. If the raw direct route cannot run yet, the
    // parsed direct route will return the external terminal error instead of
    // turning this request into a local-account rescue.
    if manager
        .direct_policy_reason(&config, endpoint, raw_probe.model.as_deref().unwrap_or(""))
        .await
        .is_some()
    {
        return None;
    }

    let (reason, local_state) = local_pool_preflight_reason_after_capacity_grace(
        provider.as_ref(),
        &config,
        raw_probe.model.as_deref(),
        Some(endpoint),
        bounded_preflight_capacity_wait(&config, inference_attempt_budget.as_ref()),
        "raw_before_parse",
        None,
    )
    .await?;
    if !raw_external_pool_ready_for_route_reason(
        &manager,
        &config,
        reason.as_str(),
        endpoint,
        raw_probe.model.as_deref(),
    )
    .await
    {
        return None;
    }

    let request_id = inference_attempt_budget.request_id().to_string();
    tracing::warn!(
        request_id,
        reason = %reason,
        local_total = local_state.total,
        local_available = local_state.available,
        local_dispatchable = local_state.dispatchable,
        local_usable = local_state.usable,
        retry_after_secs = ?local_state.retry_after_secs,
        "local credential pool is not immediately schedulable; routing raw request directly to external pool before parsing body"
    );
    let route = raw_external_route_request_with_hints(
        state,
        &runtime_config,
        &cache_route,
        headers,
        raw_body,
        endpoint,
        request_id.clone(),
        UsageRouteSubtype::ExternalFallbackPreflight,
        Some(reason.clone()),
        None,
        Some(json!({
            "reason": reason,
            "state": local_state,
            "preflightStage": "before_parse",
            "requiredBodyMode": ExternalPoolRequestBodyMode::RawPassthrough.as_str(),
        })),
        inference_attempt_budget.clone(),
        request_api_key_id,
        ingress_id,
        raw_probe.clone(),
    );

    let outcome = manager
        .forward_with_failover_result(config.clone(), route)
        .await;
    Some(match outcome {
        ExternalPoolForwardOutcome::Control(control) => {
            RawExternalPreflightDecision::Response(control.response(&request_id))
        }
        ExternalPoolForwardOutcome::Response(response) => {
            RawExternalPreflightDecision::Response(response)
        }
        ExternalPoolForwardOutcome::FinalError(err) => {
            let current_local_dispatchable = provider
                .local_pool_route_state_fresh_for_route(raw_probe.model.as_deref(), Some(endpoint))
                .dispatchable;
            if let Some(rescue_reason) = budgeted_local_rescue_reason_after_external_route_error(
                UsageRouteSubtype::ExternalFallbackPreflight,
                &config,
                &err,
                Some(reason.as_str()),
                Some(current_local_dispatchable),
                inference_attempt_budget.as_ref(),
            ) {
                tracing::warn!(
                    request_id,
                    reason = rescue_reason,
                    local_fallback_reason = %reason,
                    max_wait_secs = config.external_pool_local_rescue_max_wait_secs,
                    external_status = err.status.as_u16(),
                    external_error_type = %err.route_error_type,
                    external_attempt_count = err.attempts.len(),
                    "raw external preflight failed with a rescuable error; continuing into parsed local rescue path"
                );
                RawExternalPreflightDecision::ContinueWithLocalRescue(RawExternalPreflightFailure {
                    local_reason: reason,
                    error: err,
                })
            } else {
                RawExternalPreflightDecision::Response(err.into_response(&request_id))
            }
        }
    })
}

async fn raw_external_pool_has_eligible_pool(
    manager: &ExternalPoolManager,
    config: &ExternalPoolsConfig,
    endpoint: &str,
    model: Option<&str>,
) -> bool {
    let Some(model) = model else {
        return false;
    };
    manager.has_cached_eligible_pool_for_route_and_model(config, endpoint, model, Some(model))
        || manager
            .has_eligible_pool_for_route_and_model(config, endpoint, model, Some(model))
            .await
}

async fn raw_external_pool_ready_for_route_reason(
    manager: &ExternalPoolManager,
    config: &ExternalPoolsConfig,
    route_reason: &str,
    endpoint: &str,
    model: Option<&str>,
) -> bool {
    if local_route_reason_requires_immediate_external_capacity(route_reason) {
        let Some(model) = model else {
            return false;
        };
        manager.has_cached_immediately_available_pool_for_route_and_model(
            config,
            endpoint,
            model,
            Some(model),
        ) || manager
            .has_immediately_available_pool_for_route_and_model(
                config,
                endpoint,
                model,
                Some(model),
                EXTERNAL_POOL_FALLBACK_READINESS_TIMEOUT,
            )
            .await
    } else {
        raw_external_pool_has_eligible_pool(manager, config, endpoint, model).await
    }
}

#[cfg(test)]
fn raw_external_route_request(
    state: &AppState,
    runtime_config: &RequestRuntimeConfig,
    cache_route: &ResolvedCacheRoutePolicy,
    headers: HeaderMap,
    raw_body: Bytes,
    endpoint: &str,
    request_id: String,
    route_subtype: UsageRouteSubtype,
    fallback_reason: Option<String>,
    direct_policy_reason: Option<String>,
    local_preflight: Option<serde_json::Value>,
    inference_attempt_budget: Arc<InferenceAttemptBudget>,
    request_api_key_id: Option<String>,
) -> ExternalRouteRequest {
    let raw_probe = Arc::new(probe_raw_messages_body(&raw_body));
    raw_external_route_request_with_hints(
        state,
        runtime_config,
        cache_route,
        headers,
        raw_body,
        endpoint,
        request_id,
        route_subtype,
        fallback_reason,
        direct_policy_reason,
        local_preflight,
        inference_attempt_budget,
        request_api_key_id,
        None,
        raw_probe,
    )
}

#[allow(clippy::too_many_arguments)]
/// 路由功能“返回请求模型”关闭时不改写：响应里透传上游返回的模型，用量记录照常记上游模型。
fn response_client_model(
    features: &crate::model::prompt_injection::RouteFeatureSet,
    client_model: Option<String>,
) -> Option<String> {
    features
        .return_request_model
        .then_some(client_model)
        .flatten()
}

fn raw_external_route_request_with_hints(
    state: &AppState,
    runtime_config: &RequestRuntimeConfig,
    cache_route: &ResolvedCacheRoutePolicy,
    headers: HeaderMap,
    raw_body: Bytes,
    endpoint: &str,
    request_id: String,
    route_subtype: UsageRouteSubtype,
    fallback_reason: Option<String>,
    direct_policy_reason: Option<String>,
    local_preflight: Option<serde_json::Value>,
    inference_attempt_budget: Arc<InferenceAttemptBudget>,
    request_api_key_id: Option<String>,
    ingress_id: Option<String>,
    raw_probe: Arc<RawMessagesBodyProbe>,
) -> ExternalRouteRequest {
    let model_hint = raw_probe.model.clone();
    let stream_hint = raw_probe.stream;
    crate::diagnostics::capture::record("client_request", Some(&request_id), || {
        serde_json::json!({
            "route": "external_raw",
            "endpoint": endpoint,
            "requestedModel": model_hint,
            "stream": stream_hint,
            "routeSubtype": format!("{route_subtype:?}"),
            "requestApiKeyId": request_api_key_id,
            "ingressId": ingress_id,
            "headers": crate::diagnostics::capture::http_headers_json(&headers),
            "rawBody": crate::diagnostics::capture::body_json(&raw_body),
        })
    });
    let effective_cache_route =
        cache_route_for_request_stream(cache_route.clone(), stream_hint.unwrap_or(false));
    let policy = &effective_cache_route.policy;
    ExternalRouteRequest {
        force_hide_thinking: runtime_config.thinking_policy.hides(
            endpoint,
            model_hint.as_deref().unwrap_or(""),
            runtime_config.force_hide_thinking,
        ),
        integer_output_constraint_enabled: runtime_config
            .injections_for(endpoint, crate::model::config::UpstreamKind::ExternalPool)
            .allows(crate::model::config::InjectionId::IntegerOutputConstraint),
        effective_raw_body: raw_body.clone(),
        effective_raw_probe: Some(raw_probe),
        preparation_cache: Arc::new(ExternalRouteRequestPreparationCache::default()),
        raw_body,
        headers,
        endpoint: endpoint.to_string(),
        payload: None,
        body_mode_filter: Some(ExternalPoolRequestBodyMode::RawPassthrough),
        client_model: response_client_model(
            &runtime_config.route_features_for(endpoint),
            model_hint.clone(),
        ),
        zero_usage_repair: policy.zero_usage_repair,
        model_hint,
        stream_hint,
        request_input_tokens: 0,
        upstream_model: None,
        model_resolution_source: None,
        model_resolution_note: None,
        route_subtype,
        fallback_reason,
        direct_policy_reason,
        local_attempted: false,
        local_preflight,
        local_attempts: Vec::new(),
        reported_usage: reported_usage_config_for_policy(policy.reported_usage.clone()),
        prompt_cache: state.prompt_cache.clone(),
        prompt_cache_creation_controller: state.prompt_cache_creation_controller.clone(),
        prompt_cache_strategy_type: policy.cache_type,
        prompt_cache_simulation_mode: prompt_cache_simulation_mode_for_policy(policy),
        prompt_cache_route_namespace: effective_cache_route.namespace.clone(),
        cache_ttl_mode: policy.cache_ttl.external_pool,
        prompt_cache_target_read_ratio: policy.simulation.target_read_ratio,
        prompt_cache_token_scale: policy.simulation.token_scale,
        prompt_cache_max_simulated_input_tokens: policy.simulation.max_simulated_input_tokens,
        prompt_cache_cap_jitter_min_tokens: policy.simulation.cap_jitter_min_tokens,
        prompt_cache_cap_jitter_max_tokens: policy.simulation.cap_jitter_max_tokens,
        prompt_cache_scale_min_input_tokens: policy.simulation.scale_min_input_tokens,
        prompt_cache_creation_control: policy.creation_control,
        prompt_cache_bounds: prompt_cache_bounds_for_policy(policy),
        kiro_rs_tool_cache_policy: policy.kiro_rs_tool,
        kiro_rs_tool_plus_cache_policy: policy.kiro_rs_tool_plus,
        stable_segment_cache_policy: policy.stable_segment,
        cache_hit_shaping_policy: policy.hit_shaping,
        model_capabilities: state.model_capabilities.clone(),
        pricing_catalog: state.pricing_catalog.clone(),
        request_id: request_id.clone(),
        // The public error ID is the request id so clients and logs share one identifier.
        error_id: request_id.clone(),
        recorder: state.usage_recorder.clone(),
        started_at: inference_attempt_budget.started_at().into(),
        stream_pre_output_hold: runtime_config.external_stream_pre_output_hold(),
        early_commit: None,
        first_token_latency_ms: Arc::new(AtomicU64::new(0)),
        latency_trace: Arc::new(crate::external_pool::ExternalLatencyTraceState::default()),
        payload_breakdown: None,
        payload_guard_report: None,
        payload_guard_external_enabled: false,
        payload_guard_initial_config: runtime_config.initial_payload_guard_config(),
        payload_guard_retry_config: None,
        inference_attempt_budget,
        request_api_key_id,
    }
}

fn build_external_fallback_context(
    state: &AppState,
    runtime_config: &RequestRuntimeConfig,
    cache_route: &ResolvedCacheRoutePolicy,
    endpoint: &str,
    effective_raw_body: Bytes,
    effective_raw_probe: Arc<RawMessagesBodyProbe>,
    raw_body: Bytes,
    headers: HeaderMap,
    payload: &MessagesRequest,
    inference_attempt_budget: Arc<InferenceAttemptBudget>,
    request_api_key_id: Option<String>,
    requires_normalized_body: bool,
    raw_preflight_failure: Option<RawExternalPreflightFailure>,
) -> Option<ExternalFallbackContext> {
    let provider = state.kiro_provider.clone()?;
    let manager = state.external_pool_manager.clone()?;
    let config = runtime_config.external_pools.clone();
    if !external_pool_enabled_for_endpoint(&config, endpoint) {
        return None;
    }
    let effective_cache_route = cache_route_for_request_stream(cache_route.clone(), payload.stream);
    let policy = &effective_cache_route.policy;
    Some(ExternalFallbackContext {
        provider,
        manager,
        config,
        force_hide_thinking: runtime_config.thinking_policy.hides(
            endpoint,
            &payload.model,
            runtime_config.force_hide_thinking,
        ),
        integer_output_constraint_enabled: runtime_config
            .injections_for(endpoint, crate::model::config::UpstreamKind::ExternalPool)
            .allows(crate::model::config::InjectionId::IntegerOutputConstraint),
        effective_raw_body,
        effective_raw_probe,
        raw_body,
        headers,
        endpoint: endpoint.to_string(),
        compat_profile: runtime_config.compat_profile,
        payload: payload.clone(),
        request_input_tokens: 0,
        model_resolution: None,
        local_upstream_model: None,
        reported_usage: reported_usage_config_for_policy(policy.reported_usage.clone()),
        prompt_cache: state.prompt_cache.clone(),
        prompt_cache_creation_controller: state.prompt_cache_creation_controller.clone(),
        prompt_cache_strategy_type: policy.cache_type,
        prompt_cache_simulation_mode: prompt_cache_simulation_mode_for_policy(policy),
        prompt_cache_route_namespace: effective_cache_route.namespace.clone(),
        cache_ttl_mode: policy.cache_ttl.external_pool,
        zero_usage_repair: policy.zero_usage_repair,
        return_request_model: runtime_config
            .route_features_for(endpoint)
            .return_request_model,
        prompt_cache_target_read_ratio: policy.simulation.target_read_ratio,
        prompt_cache_token_scale: policy.simulation.token_scale,
        prompt_cache_max_simulated_input_tokens: policy.simulation.max_simulated_input_tokens,
        prompt_cache_cap_jitter_min_tokens: policy.simulation.cap_jitter_min_tokens,
        prompt_cache_cap_jitter_max_tokens: policy.simulation.cap_jitter_max_tokens,
        prompt_cache_scale_min_input_tokens: policy.simulation.scale_min_input_tokens,
        prompt_cache_creation_control: policy.creation_control,
        prompt_cache_bounds: prompt_cache_bounds_for_policy(policy),
        kiro_rs_tool_cache_policy: policy.kiro_rs_tool,
        kiro_rs_tool_plus_cache_policy: policy.kiro_rs_tool_plus,
        stable_segment_cache_policy: policy.stable_segment,
        cache_hit_shaping_policy: policy.hit_shaping,
        model_capabilities: state.model_capabilities.clone(),
        pricing_catalog: state.pricing_catalog.clone(),
        recorder: state.usage_recorder.clone(),
        payload_guard_external_enabled: runtime_config.payload_guard_external_enabled,
        payload_guard_initial_config: runtime_config.initial_payload_guard_config(),
        payload_guard_retry_config: (runtime_config.payload_guard_external_enabled
            && runtime_config.too_long_retry_enabled_for(payload))
        .then(|| runtime_config.payload_guard_config()),
        inference_attempt_budget,
        request_api_key_id,
        requires_normalized_body,
        raw_preflight_failure,
        stream_pre_output_hold: runtime_config.external_stream_pre_output_hold(),
    })
}

impl ExternalFallbackContext {
    /// Model id that local pool state is queried with.
    fn local_model(&self) -> &str {
        self.local_upstream_model
            .as_deref()
            .unwrap_or(self.payload.model.as_str())
    }

    fn current_local_dispatchable(&self, model: Option<&str>) -> Option<usize> {
        let model = model.or(Some(self.local_model()));
        let state = self
            .provider
            .local_pool_route_state_fresh_for_route(model, Some(&self.endpoint));
        Some(if matches!(state.kind, LocalPoolRouteStateKind::Ready) {
            state.dispatchable
        } else {
            0
        })
    }

    fn refresh_payload(&mut self, payload: &MessagesRequest) {
        let original_input_tokens = token::count_all_tokens(
            &payload.model,
            payload.system.as_deref(),
            &payload.messages,
            payload.tools.as_deref(),
        ) as i32;
        self.payload = payload.clone();
        if !self.compat_profile.is_strict() {
            let report = super::transcript_sanitizer::sanitize_messages_request_assistant_history(
                &mut self.payload,
            );
            if report.blocks > 0 {
                tracing::warn!(
                    sanitized_assistant_history_messages = report.messages,
                    sanitized_assistant_history_blocks = report.blocks,
                    sanitized_assistant_history_chars = report.chars,
                    sanitized_assistant_history_kinds = ?report.kinds,
                    "sanitized internal tool transcript from normalized external fallback payload"
                );
            }
        }
        let normalized_input_tokens = token::count_all_tokens(
            &self.payload.model,
            self.payload.system.as_deref(),
            &self.payload.messages,
            self.payload.tools.as_deref(),
        ) as i32;
        self.request_input_tokens = original_input_tokens.max(normalized_input_tokens);
    }

    async fn local_attempt_policy(&self) -> (AcquireMode, bool) {
        if self.has_cached_immediately_available_external_pool_for_model(&self.payload.model) {
            let acquire_mode = local_pool_acquire_mode(&self.config);
            if acquire_mode != AcquireMode::WaitForCapacity {
                return (
                    clamp_acquire_mode_to_dispatch_deadline(
                        acquire_mode,
                        self.inference_attempt_budget.as_ref(),
                    ),
                    true,
                );
            }
        }
        if self.config.local_pool_preflight_enabled
            && self.config.fallback_on_scheduler_redis_degraded
            && self
                .has_eligible_external_pool_for_model(&self.payload.model)
                .await
        {
            return (
                clamp_acquire_mode_to_dispatch_deadline(
                    AcquireMode::WaitForCapacityRedisDegradedMax(
                        local_scheduler_redis_degraded_fallback_wait(&self.config),
                    ),
                    self.inference_attempt_budget.as_ref(),
                ),
                true,
            );
        }
        (AcquireMode::WaitForCapacity, false)
    }

    fn configure_local_retry_handoff(&self, budget: &InferenceAttemptBudget) {
        if !budget.permits_pool(super::pool_screening::PoolSide::External) {
            budget.configure_local_retry_handoff(0, Arc::new(|| Box::pin(async { false })));
            return;
        }
        if !self.config.local_retry_handoff_enabled
            || !self.config.fallback_on_local_transient_exhausted
        {
            return;
        }
        let manager = self.manager.clone();
        let config = self.config.clone();
        let endpoint = self.endpoint.clone();
        let model = self.payload.model.clone();
        let processed = self.external_mapping_model(&model).to_owned();
        budget.configure_local_retry_handoff(
            config.local_retry_handoff_after_failures.clamp(
                MIN_LOCAL_RETRY_HANDOFF_AFTER_FAILURES,
                MAX_LOCAL_RETRY_HANDOFF_AFTER_FAILURES,
            ),
            Arc::new(move || {
                let manager = manager.clone();
                let config = config.clone();
                let endpoint = endpoint.clone();
                let model = model.clone();
                let processed = processed.clone();
                Box::pin(async move {
                    manager.has_cached_immediately_available_pool_for_route_and_model(
                        &config,
                        &endpoint,
                        &model,
                        Some(&processed),
                    ) || manager
                        .has_immediately_available_pool_for_route_and_model(
                            &config,
                            &endpoint,
                            &model,
                            Some(&processed),
                            EXTERNAL_POOL_FALLBACK_READINESS_TIMEOUT,
                        )
                        .await
                })
            }),
        );
    }

    fn external_mapping_model<'a>(&'a self, original: &'a str) -> &'a str {
        self.model_resolution
            .as_ref()
            .and_then(|resolution| resolution.upstream_model.as_deref())
            .filter(|model| !model.trim().is_empty())
            .unwrap_or(original)
    }

    fn has_cached_eligible_external_pool_for_model(&self, model: &str) -> bool {
        self.manager.has_cached_eligible_pool_for_route_and_model(
            &self.config,
            &self.endpoint,
            model,
            Some(self.external_mapping_model(model)),
        )
    }

    async fn has_eligible_external_pool_for_model(&self, model: &str) -> bool {
        self.has_cached_eligible_external_pool_for_model(model)
            || self
                .manager
                .has_eligible_pool_for_route_and_model(
                    &self.config,
                    &self.endpoint,
                    model,
                    Some(self.external_mapping_model(model)),
                )
                .await
    }

    fn has_cached_immediately_available_external_pool_for_model(&self, model: &str) -> bool {
        self.manager
            .has_cached_immediately_available_pool_for_route_and_model(
                &self.config,
                &self.endpoint,
                model,
                Some(self.external_mapping_model(model)),
            )
    }

    async fn has_immediately_available_external_pool_for_model(&self, model: &str) -> bool {
        self.has_cached_immediately_available_external_pool_for_model(model)
            || self
                .manager
                .has_immediately_available_pool_for_route_and_model(
                    &self.config,
                    &self.endpoint,
                    model,
                    Some(self.external_mapping_model(model)),
                    EXTERNAL_POOL_FALLBACK_READINESS_TIMEOUT,
                )
                .await
    }

    async fn external_pool_ready_for_route_reason(&self, route_reason: &str, model: &str) -> bool {
        if local_route_reason_requires_immediate_external_capacity(route_reason) {
            self.has_immediately_available_external_pool_for_model(model)
                .await
        } else {
            self.has_eligible_external_pool_for_model(model).await
        }
    }

    async fn direct_policy_response(
        &self,
        request_id: &str,
        model_resolution: Option<ModelResolution>,
    ) -> Option<Response> {
        if !self
            .inference_attempt_budget
            .permits_pool(super::pool_screening::PoolSide::External)
        {
            return None;
        }

        let reason = self
            .manager
            .direct_policy_reason(&self.config, &self.endpoint, &self.payload.model)
            .await?;
        let mut external = self.clone();
        external.model_resolution = model_resolution;
        let route = match external.route_request(
            request_id.to_string(),
            UsageRouteSubtype::ExternalDirectPolicy,
            None,
            Some(reason),
            false,
            None,
            Vec::new(),
        ) {
            Ok(route) => route,
            Err(err) => return Some(payload_guard_error_response(err)),
        };
        match self
            .manager
            .forward_with_failover_result(self.config.clone(), route)
            .await
        {
            ExternalPoolForwardOutcome::Response(response) => Some(response),
            ExternalPoolForwardOutcome::Control(control) => Some(control.response(request_id)),
            // Explicit direct mode is a hard routing boundary. The external
            // manager may retry or switch external pools internally, but a
            // terminal external error must never fall through to local
            // credentials.
            ExternalPoolForwardOutcome::FinalError(err) => Some(err.into_response(request_id)),
        }
    }

    async fn route_policy_response(
        &self,
        request_id: &str,
        model_resolution: Option<ModelResolution>,
    ) -> Option<Response> {
        if !self
            .inference_attempt_budget
            .permits_pool(super::pool_screening::PoolSide::External)
        {
            return None;
        }

        let mut external = self.clone();
        external.model_resolution = model_resolution;
        let route = match external.route_request(
            request_id.to_string(),
            UsageRouteSubtype::ExternalRoutePolicy,
            Some("local_route_blocked".to_string()),
            None,
            false,
            Some(json!({
                "reason": "local_route_blocked",
            })),
            Vec::new(),
        ) {
            Ok(route) => route,
            Err(err) => return Some(payload_guard_error_response(err)),
        };
        match self
            .manager
            .forward_with_failover_result(self.config.clone(), route)
            .await
        {
            ExternalPoolForwardOutcome::Response(response) => Some(response),
            ExternalPoolForwardOutcome::Control(control) => Some(control.response(request_id)),
            ExternalPoolForwardOutcome::FinalError(err) => Some(err.into_response(request_id)),
        }
    }

    async fn local_pool_preflight_outcome(
        &self,
        request_id: &str,
        model: Option<&str>,
    ) -> Option<LocalPoolPreflightExternalOutcome> {
        if !self
            .inference_attempt_budget
            .permits_pool(super::pool_screening::PoolSide::External)
        {
            return None;
        }

        if !self.config.local_pool_preflight_enabled {
            return None;
        }
        let (reason, state) = local_pool_preflight_reason_after_capacity_grace(
            self.provider.as_ref(),
            &self.config,
            model,
            Some(&self.endpoint),
            bounded_preflight_capacity_wait(&self.config, self.inference_attempt_budget.as_ref()),
            "parsed_preflight",
            Some(request_id),
        )
        .await?;
        // `model` is the local upstream id; external pools route on the request model.
        if !self
            .external_pool_ready_for_route_reason(reason.as_str(), &self.payload.model)
            .await
        {
            return None;
        }

        tracing::warn!(
            request_id,
            reason = %reason,
            local_total = state.total,
            local_available = state.available,
            local_dispatchable = state.dispatchable,
            local_usable = state.usable,
            retry_after_secs = ?state.retry_after_secs,
            "local credential pool is not immediately schedulable; routing request directly to external pool"
        );
        let route = match self.route_request(
            request_id.to_string(),
            UsageRouteSubtype::ExternalFallbackPreflight,
            Some(reason.clone()),
            None,
            false,
            Some(json!({
                "reason": reason,
                "state": state,
            })),
            Vec::new(),
        ) {
            Ok(route) => route,
            Err(err) => {
                return Some(LocalPoolPreflightExternalOutcome {
                    outcome: ExternalPoolForwardOutcome::Response(payload_guard_error_response(
                        err,
                    )),
                    local_reason: reason,
                });
            }
        };
        Some(LocalPoolPreflightExternalOutcome {
            outcome: self
                .manager
                .forward_with_failover_result(self.config.clone(), route)
                .await,
            local_reason: reason,
        })
    }

    async fn fallback_after_local_error(
        &self,
        request_id: &str,
        error_message: &str,
        local_attempts: Vec<KiroCredentialAttempt>,
    ) -> Option<Response> {
        match self
            .fallback_after_local_error_outcome(
                request_id,
                error_message,
                None,
                None,
                local_attempts,
            )
            .await?
        {
            ExternalPoolForwardOutcome::Response(response) => Some(response),
            ExternalPoolForwardOutcome::Control(control) => Some(control.response(request_id)),
            ExternalPoolForwardOutcome::FinalError(err) => Some(err.into_response(request_id)),
        }
    }

    async fn fallback_after_local_error_outcome(
        &self,
        request_id: &str,
        error_message: &str,
        call_failure_kind: Option<KiroCallFailureKind>,
        scheduler_error_kind: Option<LocalSchedulerErrorKind>,
        local_attempts: Vec<KiroCredentialAttempt>,
    ) -> Option<ExternalPoolForwardOutcome> {
        let classification_attempts = local_attempts.clone();
        self.fallback_after_local_error_outcome_with_diagnostics(
            request_id,
            error_message,
            call_failure_kind,
            scheduler_error_kind,
            classification_attempts,
            local_attempts,
        )
        .await
    }

    async fn fallback_after_local_error_outcome_with_diagnostics(
        &self,
        request_id: &str,
        error_message: &str,
        call_failure_kind: Option<KiroCallFailureKind>,
        scheduler_error_kind: Option<LocalSchedulerErrorKind>,
        classification_attempts: Vec<KiroCredentialAttempt>,
        diagnostic_attempts: Vec<KiroCredentialAttempt>,
    ) -> Option<ExternalPoolForwardOutcome> {
        self.fallback_after_local_error_outcome_at_stage(
            request_id,
            error_message,
            call_failure_kind,
            scheduler_error_kind,
            classification_attempts,
            diagnostic_attempts,
            None,
        )
        .await
    }

    /// `stage` is written to `localPreflight.stage` so fallbacks taken from a specific point of
    /// the request (for example the pre-output stream retry) can be told apart in usage records.
    #[allow(clippy::too_many_arguments)]
    async fn fallback_after_local_error_outcome_at_stage(
        &self,
        request_id: &str,
        error_message: &str,
        call_failure_kind: Option<KiroCallFailureKind>,
        scheduler_error_kind: Option<LocalSchedulerErrorKind>,
        classification_attempts: Vec<KiroCredentialAttempt>,
        diagnostic_attempts: Vec<KiroCredentialAttempt>,
        stage: Option<&'static str>,
    ) -> Option<ExternalPoolForwardOutcome> {
        if let Some(control) = self.inference_attempt_budget.pool_control() {
            return Some(ExternalPoolForwardOutcome::Control(control));
        }
        if !self
            .inference_attempt_budget
            .permits_pool(super::pool_screening::PoolSide::External)
        {
            return None;
        }

        let Some(classified_reason) =
            classify_local_error_for_external_fallback_with_scheduler_kind(
                error_message,
                &classification_attempts,
                &self.config,
                call_failure_kind,
                scheduler_error_kind,
            )
        else {
            tracing::debug!(
                request_id,
                classification_attempt_count = classification_attempts.len(),
                "local error is not eligible for external fallback"
            );
            return None;
        };
        let local_state = self
            .provider
            .local_pool_route_state_fresh_for_route(Some(self.local_model()), Some(&self.endpoint));
        let typed_auxiliary_route_reason = match call_failure_kind {
            Some(KiroCallFailureKind::AuxiliaryAttemptsExhausted) => {
                Some("local_auxiliary_attempts_exhausted")
            }
            Some(KiroCallFailureKind::AuxiliaryConcurrencySaturated) => {
                Some("local_auxiliary_concurrency_saturated")
            }
            _ => None,
        };
        let classified_route_reason =
            local_attempt_outcome_route_reason(classified_reason.as_str(), error_message);
        let route_reason = typed_auxiliary_route_reason
            .or(classified_route_reason)
            .or_else(|| {
                local_pool_fallback_reason_for_fresh_state(
                    local_state.kind,
                    local_state.dispatchable,
                    &self.config,
                )
            });
        let Some(route_reason) = route_reason else {
            tracing::info!(
                request_id,
                classified_reason,
                local_state = ?local_state.kind,
                local_total = local_state.total,
                local_available = local_state.available,
                local_dispatchable = local_state.dispatchable,
                local_usable = local_state.usable,
                "external fallback suppressed because the fresh local pool remains dispatchable or its fallback policy is disabled"
            );
            return None;
        };
        let route_reason = route_reason.to_string();
        if !self
            .external_pool_ready_for_route_reason(&route_reason, &self.payload.model)
            .await
        {
            tracing::warn!(
                request_id,
                classified_reason,
                route_reason,
                local_state = ?local_state.kind,
                local_dispatchable = local_state.dispatchable,
                "fresh local state permits fallback but no external pool is ready for this route reason"
            );
            return None;
        }
        tracing::warn!(
            request_id,
            classified_reason,
            route_reason,
            local_state = ?local_state.kind,
            local_total = local_state.total,
            local_available = local_state.available,
            local_dispatchable = local_state.dispatchable,
            "fresh local state permits external fallback after local error"
        );
        let mut local_preflight = json!({
            "reason": route_reason.clone(),
            "classifiedLocalErrorReason": classified_reason,
            "error": error_message,
            "attemptCount": diagnostic_attempts.len(),
            "classificationAttemptCount": classification_attempts.len(),
            "state": local_state,
        });
        if let Some(stage) = stage {
            local_preflight["stage"] = json!(stage);
        }
        let local_preflight = Some(local_preflight);
        let route_subtype = if diagnostic_attempts.is_empty() {
            UsageRouteSubtype::ExternalFallbackPreflight
        } else {
            UsageRouteSubtype::ExternalFallbackAfterLocalAttempts
        };
        let route = match self.route_request(
            request_id.to_string(),
            route_subtype,
            Some(route_reason),
            None,
            true,
            local_preflight,
            diagnostic_attempts,
        ) {
            Ok(route) => route,
            Err(err) => {
                return Some(ExternalPoolForwardOutcome::Response(
                    payload_guard_error_response(err),
                ));
            }
        };
        Some(
            self.manager
                .forward_with_failover_result(self.config.clone(), route)
                .await,
        )
    }

    fn route_request(
        &self,
        request_id: String,
        route_subtype: UsageRouteSubtype,
        fallback_reason: Option<String>,
        direct_policy_reason: Option<String>,
        local_attempted: bool,
        local_preflight: Option<serde_json::Value>,
        local_attempts: Vec<KiroCredentialAttempt>,
    ) -> Result<ExternalRouteRequest, PayloadGuardError> {
        Ok(ExternalRouteRequest {
            force_hide_thinking: self.force_hide_thinking,
            integer_output_constraint_enabled: self.integer_output_constraint_enabled,
            effective_raw_body: self.effective_raw_body.clone(),
            effective_raw_probe: Some(self.effective_raw_probe.clone()),
            preparation_cache: Arc::new(ExternalRouteRequestPreparationCache::default()),
            raw_body: self.raw_body.clone(),
            headers: self.headers.clone(),
            endpoint: self.endpoint.clone(),
            payload: Some(self.payload.clone()),
            body_mode_filter: external_fallback_body_mode_filter(self.requires_normalized_body),
            // 调用方原值：取原始请求体探测结果，不用已规范化（小写）的解析模型；
            // 路由功能“返回请求模型”关闭时不改写。
            client_model: self
                .return_request_model
                .then(|| {
                    self.effective_raw_probe
                        .model
                        .clone()
                        .or_else(|| Some(self.payload.model.clone()))
                })
                .flatten(),
            zero_usage_repair: self.zero_usage_repair,
            model_hint: None,
            stream_hint: None,
            request_input_tokens: self.request_input_tokens.max(0),
            upstream_model: self
                .model_resolution
                .as_ref()
                .and_then(|resolution| resolution.upstream_model.clone()),
            model_resolution_source: self
                .model_resolution
                .as_ref()
                .map(|resolution| resolution.source.as_str().to_string()),
            model_resolution_note: self
                .model_resolution
                .as_ref()
                .and_then(|resolution| resolution.note.clone()),
            route_subtype,
            fallback_reason,
            direct_policy_reason,
            local_attempted,
            local_preflight,
            local_attempts,
            reported_usage: self.reported_usage.clone(),
            prompt_cache: self.prompt_cache.clone(),
            prompt_cache_creation_controller: self.prompt_cache_creation_controller.clone(),
            prompt_cache_strategy_type: self.prompt_cache_strategy_type,
            prompt_cache_simulation_mode: self.prompt_cache_simulation_mode,
            prompt_cache_route_namespace: self.prompt_cache_route_namespace.clone(),
            cache_ttl_mode: self.cache_ttl_mode,
            prompt_cache_target_read_ratio: self.prompt_cache_target_read_ratio,
            prompt_cache_token_scale: self.prompt_cache_token_scale,
            prompt_cache_max_simulated_input_tokens: self.prompt_cache_max_simulated_input_tokens,
            prompt_cache_cap_jitter_min_tokens: self.prompt_cache_cap_jitter_min_tokens,
            prompt_cache_cap_jitter_max_tokens: self.prompt_cache_cap_jitter_max_tokens,
            prompt_cache_scale_min_input_tokens: self.prompt_cache_scale_min_input_tokens,
            prompt_cache_creation_control: self.prompt_cache_creation_control,
            prompt_cache_bounds: self.prompt_cache_bounds,
            kiro_rs_tool_cache_policy: self.kiro_rs_tool_cache_policy,
            kiro_rs_tool_plus_cache_policy: self.kiro_rs_tool_plus_cache_policy,
            stable_segment_cache_policy: self.stable_segment_cache_policy,
            cache_hit_shaping_policy: self.cache_hit_shaping_policy,
            model_capabilities: self.model_capabilities.clone(),
            pricing_catalog: self.pricing_catalog.clone(),
            error_id: request_id.clone(),
            request_id,
            recorder: self.recorder.clone(),
            started_at: self.inference_attempt_budget.started_at().into(),
            stream_pre_output_hold: self.stream_pre_output_hold,
            early_commit: None,
            first_token_latency_ms: Arc::new(AtomicU64::new(0)),
            latency_trace: Arc::new(crate::external_pool::ExternalLatencyTraceState::default()),
            payload_breakdown: None,
            payload_guard_report: None,
            payload_guard_external_enabled: self.payload_guard_external_enabled,
            payload_guard_initial_config: self.payload_guard_initial_config,
            payload_guard_retry_config: self.payload_guard_retry_config,
            inference_attempt_budget: self.inference_attempt_budget.clone(),
            request_api_key_id: self.request_api_key_id.clone(),
        })
    }
}

fn external_fallback_body_mode_filter(
    requires_normalized_body: bool,
) -> Option<ExternalPoolRequestBodyMode> {
    requires_normalized_body.then_some(ExternalPoolRequestBodyMode::Normalized)
}

fn local_pool_capacity_fail_fast_enabled(config: &ExternalPoolsConfig) -> bool {
    config.local_pool_preflight_enabled && config.fallback_on_local_capacity_exhausted
}

fn local_pool_acquire_mode(config: &ExternalPoolsConfig) -> AcquireMode {
    if local_pool_capacity_fail_fast_enabled(config) {
        AcquireMode::FailFastOnCapacityWaitForRedis(local_scheduler_redis_degraded_fallback_wait(
            config,
        ))
    } else {
        AcquireMode::WaitForCapacity
    }
}

fn local_scheduler_redis_degraded_fallback_wait(config: &ExternalPoolsConfig) -> Duration {
    let configured = Duration::from_secs(config.effective_dispatch_max_wait_secs());
    if config.fallback_on_scheduler_redis_degraded {
        configured.min(Duration::from_millis(
            LOCAL_SCHEDULER_REDIS_DEGRADED_FALLBACK_GRACE_MS,
        ))
    } else {
        configured
    }
}

fn clamp_acquire_mode_to_dispatch_deadline(
    mode: AcquireMode,
    budget: &InferenceAttemptBudget,
) -> AcquireMode {
    let Some(remaining) = budget.dispatch_remaining() else {
        return mode;
    };
    mode.with_remaining_wait(remaining)
}

fn capacity_weight_units_for_local_request(provider: &KiroProvider, input_tokens: i32) -> u32 {
    let config = provider.runtime_config_snapshot();
    if !config.weighted_capacity.enabled {
        return 1;
    }
    config
        .weighted_capacity
        .units_for_tokens(input_tokens.max(0) as u32)
        .clamp(1, 64)
}

fn local_pool_route_fallback_reason(
    kind: LocalPoolRouteStateKind,
    config: &ExternalPoolsConfig,
) -> Option<&'static str> {
    match kind {
        LocalPoolRouteStateKind::Ready => None,
        LocalPoolRouteStateKind::NoCredentials if config.fallback_on_no_available_credentials => {
            Some("local_no_credentials")
        }
        LocalPoolRouteStateKind::AllDisabled if config.fallback_on_no_available_credentials => {
            Some("local_all_disabled")
        }
        LocalPoolRouteStateKind::ProxyBlocked if config.fallback_on_no_available_credentials => {
            Some("local_proxy_blocked")
        }
        LocalPoolRouteStateKind::NoModelCompatible if config.fallback_on_unsupported_model => {
            Some("local_no_model_compatible")
        }
        LocalPoolRouteStateKind::AllCoolingDown if config.fallback_on_local_transient_exhausted => {
            Some("local_all_cooling_down")
        }
        LocalPoolRouteStateKind::CapacityFull if config.fallback_on_local_capacity_exhausted => {
            Some("local_capacity_full")
        }
        LocalPoolRouteStateKind::SchedulerRedisDegraded
            if config.fallback_on_scheduler_redis_degraded =>
        {
            Some("local_scheduler_redis_degraded")
        }
        LocalPoolRouteStateKind::RiskCircuitOpen if config.local_pool_circuit_enabled => {
            Some("local_pool_risk_circuit_open")
        }
        _ => None,
    }
}

fn local_pool_fallback_reason_for_fresh_state(
    kind: LocalPoolRouteStateKind,
    dispatchable: usize,
    config: &ExternalPoolsConfig,
) -> Option<&'static str> {
    if matches!(kind, LocalPoolRouteStateKind::Ready) {
        return None;
    }
    let degraded_state_overrides_dispatchable = matches!(
        kind,
        LocalPoolRouteStateKind::RiskCircuitOpen | LocalPoolRouteStateKind::SchedulerRedisDegraded
    );
    if !degraded_state_overrides_dispatchable && dispatchable > 0 {
        return None;
    }
    local_pool_route_fallback_reason(kind, config)
}

fn local_preflight_capacity_reason(reason: &str) -> bool {
    matches!(reason, "local_capacity_full")
}

fn bounded_preflight_capacity_wait(
    config: &ExternalPoolsConfig,
    inference_attempt_budget: &InferenceAttemptBudget,
) -> Duration {
    let configured = Duration::from_secs(config.effective_dispatch_max_wait_secs())
        .min(Duration::from_millis(LOCAL_CAPACITY_PREFLIGHT_GRACE_MAX_MS));
    inference_attempt_budget
        .dispatch_remaining()
        .map(|remaining| configured.min(remaining))
        .unwrap_or(configured)
}

async fn local_pool_preflight_reason_after_capacity_grace(
    provider: &KiroProvider,
    config: &ExternalPoolsConfig,
    model: Option<&str>,
    route: Option<&str>,
    max_wait: Duration,
    stage: &'static str,
    request_id: Option<&str>,
) -> Option<(String, LocalPoolRouteState)> {
    let mut state = provider.local_pool_route_state_fresh_for_route(model, route);
    let mut reason =
        local_pool_fallback_reason_for_fresh_state(state.kind, state.dispatchable, config)?;
    if !local_preflight_capacity_reason(reason) || max_wait.is_zero() {
        return Some((reason.to_string(), state));
    }

    let started = Instant::now();
    let deadline = started + max_wait;
    loop {
        let now = Instant::now();
        if now >= deadline {
            tracing::warn!(
                request_id = request_id.unwrap_or(""),
                stage,
                reason,
                local_total = state.total,
                local_available = state.available,
                local_dispatchable = state.dispatchable,
                local_usable = state.usable,
                local_in_flight = state.global_in_flight_requests,
                local_queued = state.queued_requests,
                elapsed_ms = started.elapsed().as_millis() as u64,
                max_wait_ms = max_wait.as_millis() as u64,
                "local capacity preflight wait expired; external fallback remains eligible"
            );
            return Some((reason.to_string(), state));
        }

        sleep((deadline - now).min(Duration::from_millis(50))).await;
        state = provider.local_pool_route_state_fresh_for_route(model, route);
        let Some(next_reason) =
            local_pool_fallback_reason_for_fresh_state(state.kind, state.dispatchable, config)
        else {
            tracing::debug!(
                request_id = request_id.unwrap_or(""),
                stage,
                local_total = state.total,
                local_available = state.available,
                local_dispatchable = state.dispatchable,
                local_usable = state.usable,
                local_in_flight = state.global_in_flight_requests,
                local_queued = state.queued_requests,
                elapsed_ms = started.elapsed().as_millis() as u64,
                "local capacity recovered during preflight wait; keeping request on local credentials"
            );
            return None;
        };
        reason = next_reason;
        if !local_preflight_capacity_reason(reason) {
            return Some((reason.to_string(), state));
        }
    }
}

fn local_route_reason_requires_immediate_external_capacity(reason: &str) -> bool {
    matches!(
        reason,
        "local_capacity_full"
            | "local_all_cooling_down"
            | "local_pool_risk_circuit_open"
            | "local_transient_exhausted"
            | "local_auxiliary_attempts_exhausted"
            | "local_auxiliary_concurrency_saturated"
            | "local_attempt_reserved_for_fallback"
    )
}

/// Route reason taken from the local attempt outcome itself, so a fresh pool snapshot cannot
/// cancel the fallback. The provider has already exhausted its local retry policy; capacity
/// visible to other requests is not evidence that another send would help this request.
fn local_attempt_outcome_route_reason(
    classified_reason: &str,
    _error_message: &str,
) -> Option<&'static str> {
    if classified_reason == "local_transient_exhausted" {
        return Some("local_transient_exhausted");
    }
    classified_local_error_route_reason(classified_reason)
}

fn classified_local_error_route_reason(reason: &str) -> Option<&'static str> {
    match reason {
        // The local attempt already observed a distributed scheduler failure.
        // A subsequent fresh route snapshot may still look locally
        // dispatchable because it is based on in-memory capacity or stale
        // breaker state; do not let that suppress the explicitly classified
        // degraded fallback path.
        "local_scheduler_redis_degraded" => Some("local_scheduler_redis_degraded"),
        // These classifications are tied to the actual local attempt outcome,
        // not to a fresh local capacity estimate.
        "local_attempt_reserved_for_fallback" => Some("local_attempt_reserved_for_fallback"),
        "unsupported_model" => Some("unsupported_model"),
        "local_auxiliary_attempts_exhausted" => Some("local_auxiliary_attempts_exhausted"),
        "local_auxiliary_concurrency_saturated" => Some("local_auxiliary_concurrency_saturated"),
        "local_pool_risk_circuit_open" => Some("local_pool_risk_circuit_open"),
        // This request already ruled out every local account (for example each one answered it
        // with an empty turn). The accounts still look dispatchable to other requests, so a fresh
        // pool snapshot must not cancel the fallback.
        "local_request_excluded_all" => Some("local_request_excluded_all"),
        _ => None,
    }
}

#[cfg(test)]
fn classify_local_error_for_external_fallback(
    message: &str,
    attempts: &[KiroCredentialAttempt],
    config: &ExternalPoolsConfig,
) -> Option<String> {
    classify_local_error_for_external_fallback_with_kind(message, attempts, config, None)
}

#[cfg(test)]
fn classify_local_error_for_external_fallback_with_kind(
    message: &str,
    attempts: &[KiroCredentialAttempt],
    config: &ExternalPoolsConfig,
    call_failure_kind: Option<KiroCallFailureKind>,
) -> Option<String> {
    classify_local_error_for_external_fallback_with_scheduler_kind(
        message,
        attempts,
        config,
        call_failure_kind,
        None,
    )
}

fn classify_local_error_for_external_fallback_with_scheduler_kind(
    message: &str,
    attempts: &[KiroCredentialAttempt],
    config: &ExternalPoolsConfig,
    call_failure_kind: Option<KiroCallFailureKind>,
    scheduler_error_kind: Option<LocalSchedulerErrorKind>,
) -> Option<String> {
    match call_failure_kind {
        Some(KiroCallFailureKind::RequestScreeningBlocked) => return None,
        Some(
            KiroCallFailureKind::ThinkingSignatureInvalid
            | KiroCallFailureKind::ThinkingSignatureRetryFailed,
        ) => return None,
        Some(KiroCallFailureKind::InferenceAttemptReservedForFallback) => {
            return Some("local_attempt_reserved_for_fallback".to_string());
        }
        Some(KiroCallFailureKind::AuxiliaryAttemptsExhausted)
            if config.fallback_on_local_transient_exhausted =>
        {
            return Some("local_auxiliary_attempts_exhausted".to_string());
        }
        Some(KiroCallFailureKind::AuxiliaryConcurrencySaturated)
            if config.fallback_on_local_transient_exhausted =>
        {
            return Some("local_auxiliary_concurrency_saturated".to_string());
        }
        Some(KiroCallFailureKind::LocalPoolRiskCircuitOpen)
            if config.local_pool_circuit_enabled =>
        {
            return Some("local_pool_risk_circuit_open".to_string());
        }
        Some(
            KiroCallFailureKind::InferenceAttemptsExhausted
            | KiroCallFailureKind::DownstreamCommitted
            | KiroCallFailureKind::AuxiliaryAttemptsExhausted
            | KiroCallFailureKind::AuxiliaryConcurrencySaturated
            | KiroCallFailureKind::LocalPoolRiskCircuitOpen,
        )
        | None => {}
    }
    if let Some(kind) = scheduler_error_kind {
        return classify_typed_local_scheduler_error(kind, message, config);
    }
    let _ = scheduler_error_kind_from_string_fallback(message);
    let lower = message.to_ascii_lowercase();
    if lower.contains("local inference attempt reserved for fallback") {
        return Some("local_attempt_reserved_for_fallback".to_string());
    }
    if config.fallback_on_unsupported_model && is_unsupported_model_error(&lower, attempts) {
        return Some("unsupported_model".to_string());
    }
    if is_local_request_body_invalid_for_external_fallback(&lower, attempts) {
        return Some("local_request_body_invalid".to_string());
    }
    if is_request_error_that_must_not_fallback(&lower, attempts) {
        return None;
    }
    if lower.contains("redis 调度协调状态不可用") {
        return config
            .fallback_on_scheduler_redis_degraded
            .then(|| "local_scheduler_redis_degraded".to_string());
    }
    if config.fallback_on_no_available_credentials
        && (lower.contains("本次请求临时排除了所有可用账号")
            || lower.contains("本次请求临时排除了所有可用凭据"))
    {
        return Some("local_request_excluded_all".to_string());
    }
    if config.fallback_on_local_capacity_exhausted
        && (lower.contains("本地账号调度容量暂不可用")
            || lower.contains("本地凭据调度容量暂不可用")
            || lower.contains("账号调度等待队列已满")
            || lower.contains("凭据调度等待队列已满")
            || lower.contains("排队等待超时")
            || lower.contains("并发槽位已满")
            || lower.contains("临时可调度: 0")
            || lower.contains("max_concurrent_requests"))
    {
        return Some("local_capacity_exhausted".to_string());
    }
    if config.fallback_on_local_transient_exhausted
        && (lower.contains("临时冷却")
            || lower.contains("api_gateway_timeout")
            || lower.contains("429")
            || lower.contains("too many")
            || lower.contains("rate limit")
            || lower.contains("server_error")
            || lower.contains("transient")
            || lower.contains("network")
            || lower.contains("send_error")
            || lower.contains("stream_error")
            || lower.contains("502")
            || lower.contains("503")
            || lower.contains("504"))
    {
        return Some("local_transient_exhausted".to_string());
    }
    if config.fallback_on_no_available_credentials
        && (lower.contains("所有账号")
            || lower.contains("所有凭据")
            || lower.contains("所有可用账号")
            || lower.contains("所有可用凭据")
            || lower.contains("所有账号已用尽")
            || lower.contains("所有凭据已用尽")
            || lower.contains("无可用账号")
            || lower.contains("无可用凭据")
            || lower.contains("quota_exhausted")
            || lower.contains("risk_control")
            || lower.contains("credential_failure"))
    {
        return Some("no_available_credentials".to_string());
    }
    let last_error_type = attempts
        .last()
        .and_then(|attempt| attempt.error_type.as_deref())
        .unwrap_or_default();
    match last_error_type {
        "transient_error" | "send_error" | "server_error" | "non_eventstream"
            if config.fallback_on_local_transient_exhausted =>
        {
            Some("local_transient_exhausted".to_string())
        }
        "quota_exhausted" | "risk_control" | "credential_failure"
            if config.fallback_on_no_available_credentials =>
        {
            Some("no_available_credentials".to_string())
        }
        _ => None,
    }
}

fn classify_typed_local_scheduler_error(
    kind: LocalSchedulerErrorKind,
    message: &str,
    config: &ExternalPoolsConfig,
) -> Option<String> {
    let lower = message.to_ascii_lowercase();
    match kind {
        LocalSchedulerErrorKind::NoModelCompatible if config.fallback_on_unsupported_model => {
            Some("unsupported_model".to_string())
        }
        LocalSchedulerErrorKind::CapacityUnavailable
        | LocalSchedulerErrorKind::QueueFull
        | LocalSchedulerErrorKind::QueueTimeout
            if lower.contains("redis 调度协调状态不可用") =>
        {
            config
                .fallback_on_scheduler_redis_degraded
                .then(|| "local_scheduler_redis_degraded".to_string())
        }
        LocalSchedulerErrorKind::CapacityUnavailable
        | LocalSchedulerErrorKind::QueueFull
        | LocalSchedulerErrorKind::QueueTimeout
            if config.fallback_on_local_capacity_exhausted =>
        {
            Some("local_capacity_exhausted".to_string())
        }
        LocalSchedulerErrorKind::AllCoolingDown
            if config.fallback_on_local_capacity_exhausted && lower.contains("临时可调度: 0") =>
        {
            Some("local_capacity_exhausted".to_string())
        }
        LocalSchedulerErrorKind::AllCoolingDown if config.fallback_on_local_transient_exhausted => {
            Some("local_transient_exhausted".to_string())
        }
        LocalSchedulerErrorKind::RequestExcludedAll
            if config.fallback_on_no_available_credentials =>
        {
            Some("local_request_excluded_all".to_string())
        }
        LocalSchedulerErrorKind::AllDisabled
        | LocalSchedulerErrorKind::ProxyBlocked
        | LocalSchedulerErrorKind::TokenUnavailable
        | LocalSchedulerErrorKind::AllCoolingDown
            if config.fallback_on_no_available_credentials =>
        {
            Some("no_available_credentials".to_string())
        }
        _ => None,
    }
}

fn scheduler_error_kind_from_string_fallback(message: &str) -> Option<LocalSchedulerErrorKind> {
    let lower = message.to_ascii_lowercase();
    let kind = if message.contains("本地账号池风险保护")
        || lower.contains("local_pool_risk_circuit_open")
    {
        Some(LocalSchedulerErrorKind::RiskCircuitOpen)
    } else if message.contains("没有支持当前模型的可用账号")
        || message.contains("没有支持当前模型的可用凭据")
    {
        Some(LocalSchedulerErrorKind::NoModelCompatible)
    } else if message.contains("所有可用账号均因代理资源不可用")
        || message.contains("所有可用凭据均因代理资源不可用")
    {
        Some(LocalSchedulerErrorKind::ProxyBlocked)
    } else if message.contains("所有可用账号均处于上游临时冷却")
        || message.contains("所有可用凭据均处于上游临时冷却")
    {
        Some(LocalSchedulerErrorKind::AllCoolingDown)
    } else if message.contains("本次请求临时排除了所有可用账号")
        || message.contains("本次请求临时排除了所有可用凭据")
    {
        Some(LocalSchedulerErrorKind::RequestExcludedAll)
    } else if message.contains("所有账号均已禁用") || message.contains("所有凭据均已禁用")
    {
        Some(LocalSchedulerErrorKind::AllDisabled)
    } else if message.contains("所有账号均无法获取有效 Token")
        || message.contains("所有凭据均无法获取有效 Token")
    {
        Some(LocalSchedulerErrorKind::TokenUnavailable)
    } else if message.contains("账号调度等待队列已满") || message.contains("凭据调度等待队列已满")
    {
        Some(LocalSchedulerErrorKind::QueueFull)
    } else if message.contains("账号调度排队等待超时") || message.contains("凭据调度排队等待超时")
    {
        Some(LocalSchedulerErrorKind::QueueTimeout)
    } else if message.contains("本地账号调度容量暂不可用")
        || message.contains("本地凭据调度容量暂不可用")
        || message.contains("并发槽位已满")
        || message.contains("Redis 调度协调状态不可用")
        || lower.contains("local_scheduler_redis_degraded")
        || lower.contains("schedulerredisdegraded")
    {
        Some(LocalSchedulerErrorKind::CapacityUnavailable)
    } else {
        None
    };
    if let Some(kind) = kind {
        SCHEDULER_ERROR_STRING_FALLBACKS.fetch_add(1, Ordering::Relaxed);
        tracing::debug!(?kind, "scheduler error string fallback matched");
    }
    kind
}

fn is_unsupported_model_error(lower_message: &str, attempts: &[KiroCredentialAttempt]) -> bool {
    if lower_message.contains("invalid_model_id")
        || lower_message.contains("invalid model")
        || lower_message.contains("model_not_found")
        || lower_message.contains("model not found")
        || lower_message.contains("unsupported model")
        || lower_message.contains("模型不支持")
        || lower_message.contains("没有支持当前模型")
    {
        return true;
    }

    attempts.iter().any(|attempt| {
        matches!(
            attempt.error_type.as_deref(),
            Some("unsupported_model") | Some("invalid_model") | Some("invalid_model_id")
        )
    })
}

fn is_request_error_that_must_not_fallback(
    lower_message: &str,
    attempts: &[KiroCredentialAttempt],
) -> bool {
    if is_local_request_body_invalid_for_external_fallback(lower_message, attempts) {
        return false;
    }
    if lower_message.contains("bad request")
        || lower_message.contains("invalid_request")
        || lower_message.contains("content_length_exceeds_threshold")
        || lower_message.contains("input is too long")
        || lower_message.contains("context window is full")
        || lower_message.contains("improperly formed")
        || lower_message.contains("json schema is invalid")
        || lower_message.contains("invalid json")
        || lower_message.contains("tool schema")
    {
        return true;
    }
    attempts.iter().any(|attempt| {
        matches!(
            attempt.error_type.as_deref(),
            Some("bad_request") | Some("client_error") | Some("invalid_request_error")
        ) || attempt.status == Some(400)
    })
}

fn is_local_request_body_invalid_for_external_fallback(
    lower_message: &str,
    attempts: &[KiroCredentialAttempt],
) -> bool {
    if lower_message.contains("request_body_invalid_bad_request")
        || lower_message.contains("request body invalid")
        || lower_message.contains("invalid tool use format")
    {
        return true;
    }
    attempts.iter().any(|attempt| {
        attempt
            .error_type
            .as_deref()
            .is_some_and(|error_type| error_type == "request_body_invalid_bad_request")
            || attempt.error_message.as_deref().is_some_and(|message| {
                let message = message.to_ascii_lowercase();
                message.contains("request_body_invalid")
                    || message.contains("invalid tool use format")
                    || message.contains("request validation failed")
            })
    })
}

impl CredentialErrorHint {
    fn display_label(&self) -> String {
        credential_display_label(self.id, self.label.as_deref())
    }
}

struct StreamCompletionObservability<'a> {
    upstream_message_status: Option<&'a str>,
    stop_reason_source: &'static str,
    suspected_intent_preamble_end_turn: bool,
    intent_preamble_risk: Option<&'static str>,
    suspected_tool_context_leak_end_turn: bool,
    tool_context_leak_markers: Vec<String>,
    suppressed_tool_context_leak_blocks: u32,
    suppressed_tool_context_leak_chars: usize,
    suppressed_tool_context_leak_kinds: Vec<String>,
    assistant_tail_intent_hint: bool,
    end_turn_anomaly_reason: Option<&'static str>,
    end_turn_anomaly_risk: Option<&'static str>,
    upstream_eof_without_completed: bool,
    last_upstream_event_type: Option<&'static str>,
    last_upstream_events: Vec<String>,
    saw_upstream_assistant_response: bool,
    saw_upstream_tool_use: bool,
    saw_upstream_metadata: bool,
    last_assistant_content_chars: u32,
    filtered_trivial_text_blocks: u32,
    filtered_trivial_text_chars: u32,
}

impl RequestUsageContext {
    fn pricing_model(&self) -> &str {
        request_pricing_model(
            &self.model,
            self.upstream_model.as_deref(),
            self.display_identity.as_ref(),
        )
    }

    /// Forced model mapping: downstream input follows the client's request, before the identity
    /// card, knowledge and context backoff were applied, so the client sees the same context growth
    /// as with the model it asked for and compacts at the same point. Cache reads and writes keep
    /// their measured split; only the uncached remainder is adjusted.
    fn client_input_usage(&self, mut usage: super::cache::CacheUsage) -> super::cache::CacheUsage {
        let Some(client_input_tokens) = self.client_input_tokens.filter(|tokens| *tokens > 0)
        else {
            return usage;
        };
        // The client marked a cacheable prefix, so the model it asked for would have served most
        // of this turn from cache. Report the split the same way: the prefix as a cache read and
        // only the fresh remainder as input.
        let cacheable = self
            .cacheable_input_tokens
            .filter(|tokens| *tokens > 0)
            .unwrap_or(0)
            .min(client_input_tokens);
        if cacheable > 0 {
            usage.cache_read_input_tokens = cacheable;
            usage.input_tokens = client_input_tokens - cacheable;
            usage.total_input_tokens = client_input_tokens;
            return usage;
        }
        let cached = usage
            .cache_creation_input_tokens
            .saturating_add(usage.cache_read_input_tokens);
        usage.input_tokens = client_input_tokens.saturating_sub(cached).max(0);
        usage.total_input_tokens = usage.input_tokens.saturating_add(cached);
        usage
    }

    async fn record_upstream_screening_incident(
        &self,
        credential_id: u64,
        credential_label: Option<String>,
        metadata: &crate::kiro::model::events::MetadataEvent,
    ) {
        let budget = &self.latency.inference_attempt_budget;
        let applied =
            budget.observe_upstream_refusal(super::pool_screening::PoolSide::Local, metadata);
        let risk = super::risk_error::RiskError::from_metadata(metadata).with_policy_stop(applied);
        self.merge_error_metadata(Some(json!({"riskError":risk,"poolScreening":budget.pool_screening().and_then(|p|p.metadata())})));
        // A fee receipt never grants permission to write content holds or tags.
        if budget
            .content_policy(super::pool_screening::PoolSide::Local)
            .is_none()
        {
            return;
        }
        let Some(protection) = budget.protection() else {
            return;
        };
        if let Some(fee) = protection.handling_fee_assessment(metadata) {
            self.merge_error_metadata(Some(json!({"handlingFeeAssessment":fee})));
        }
        match protection
            .upstream(
                &self.request_id,
                credential_id,
                credential_label,
                metadata,
                budget.screening_evidence(),
            )
            .await
        {
            Ok(incident) => self.merge_error_metadata(Some(
                json!({"screeningIncident":{"id":incident,"policyActionRequested":applied}}),
            )),
            Err(error) => {
                tracing::error!(%error,request_id=%self.request_id,"upstream screening incident persistence failed");
                self.merge_error_metadata(Some(json!({"screeningIncident":{"persistenceFailed":true,"policyActionRequested":applied}})));
            }
        }
    }
    fn elapsed_ms(&self) -> u64 {
        self.started_at.elapsed().as_millis().max(1) as u64
    }

    fn first_token_latency_ms(&self) -> Option<u64> {
        let value = self.first_token_latency_ms.load(Ordering::Acquire);
        (value > 0).then_some(value)
    }

    fn mark_payload_guard_latency(&mut self, elapsed: Duration) {
        self.latency.payload_guard_ms = Some(elapsed.as_millis().max(1) as u64);
    }

    fn merge_error_metadata(&self, metadata: Option<serde_json::Value>) {
        let Some(metadata) = metadata else {
            return;
        };
        let mut current = self.error_metadata.lock();
        *current = merge_error_metadata_values(current.take(), Some(metadata));
    }

    fn record_upstream_attempt_snapshot(&self, mut snapshot: serde_json::Value) {
        if let Some(metadata) = snapshot
            .get("tokenUsage")
            .filter(|value| value.is_object())
            .and_then(|value| {
                serde_json::from_value::<crate::kiro::model::events::MetadataTokenUsage>(
                    value.clone(),
                )
                .ok()
            })
        {
            let raw = raw_usage_from_metadata_or_estimate(Some(&metadata), 0, 0);
            let pricing = self
                .pricing_catalog
                .estimate(self.upstream_model.as_deref().unwrap_or(&self.model), raw);
            snapshot["originalCostUsd"] = json!(pricing.cost_usd);
            snapshot["pricingAvailable"] = json!(pricing.available);
        }
        let mut current = self.error_metadata.lock();
        let metadata = current.get_or_insert_with(|| json!({}));
        if !metadata.is_object() {
            return;
        }
        let attempts = metadata
            .as_object_mut()
            .expect("checked object")
            .entry("upstreamRetryAttempts")
            .or_insert_with(|| json!([]));
        if let Some(attempts) = attempts.as_array_mut()
            && attempts.len() < 100
        {
            attempts.push(snapshot);
        }
    }

    fn set_capacity_weight_units(&self, units: u32) {
        self.capacity_weight_units
            .store(units.clamp(1, 64), Ordering::Release);
    }

    fn mark_upstream_header(&self) {
        let elapsed = self.elapsed_ms();
        let _ = self.latency.upstream_header_latency_ms.compare_exchange(
            0,
            elapsed,
            Ordering::AcqRel,
            Ordering::Acquire,
        );
    }

    fn mark_first_upstream_chunk(&self) {
        if self.first_token_latency_ms.load(Ordering::Relaxed) > 0 {
            return;
        }
        self.latency
            .upstream_chunks_seen
            .fetch_add(1, Ordering::Relaxed);
        if self
            .latency
            .first_upstream_chunk_latency_ms
            .load(Ordering::Relaxed)
            > 0
        {
            return;
        }
        let elapsed = self.elapsed_ms();
        let _ = self
            .latency
            .first_upstream_chunk_latency_ms
            .compare_exchange(0, elapsed, Ordering::AcqRel, Ordering::Acquire);
    }

    fn has_first_output(&self) -> bool {
        self.first_token_latency_ms.load(Ordering::Acquire) > 0
    }

    fn mark_upstream_bytes_before_first_output(&self, byte_len: usize) {
        if self.has_first_output() {
            return;
        }
        saturating_fetch_add_u64(
            &self.latency.upstream_bytes_before_first_output,
            u64::try_from(byte_len).unwrap_or(u64::MAX),
        );
    }

    fn mark_upstream_pending_chunk_before_first_output(&self) {
        if self.has_first_output() {
            return;
        }
        saturating_fetch_add_u32(&self.latency.upstream_pending_chunks_before_first_output, 1);
    }

    fn mark_upstream_frame_before_first_output(&self) {
        if self.has_first_output() {
            return;
        }
        saturating_fetch_add_u32(&self.latency.upstream_frames_before_first_output, 1);
    }

    fn mark_upstream_event_before_first_output(&self, event: &Event, downstream_events_len: usize) {
        if self.has_first_output() {
            return;
        }

        saturating_fetch_add_u32(&self.latency.upstream_events_before_first_output, 1);
        if downstream_events_len == 0 {
            saturating_fetch_add_u32(
                &self
                    .latency
                    .upstream_frames_without_downstream_events_before_first_output,
                1,
            );
        }

        let kind = kiro_event_latency_kind(event);
        let mut counts = self.latency.upstream_event_types_before_first_output.lock();
        let entry = counts.entry(kind).or_insert(0);
        *entry = entry.saturating_add(1);
    }

    fn mark_upstream_frame_decode_error_before_first_output(&self) {
        if self.has_first_output() {
            return;
        }
        saturating_fetch_add_u32(
            &self
                .latency
                .upstream_frame_decode_errors_before_first_output,
            1,
        );
    }

    fn mark_upstream_event_parse_error_before_first_output(&self) {
        if self.has_first_output() {
            return;
        }
        saturating_fetch_add_u32(
            &self.latency.upstream_event_parse_errors_before_first_output,
            1,
        );
    }

    fn mark_stream_events(&self, events: &[SseEvent]) {
        self.delivered.lock().observe(events);
        // All latency fields describe the same downstream batch. Sampling once prevents a
        // millisecond boundary between these markers from making first thinking and first output
        // disagree for a single event batch.
        let elapsed_ms = self.elapsed_ms();
        self.mark_first_thinking_delta_if_output(events, elapsed_ms);
        self.mark_first_visible_text_delta_if_output(events, elapsed_ms);
        self.mark_first_token_if_output(events, elapsed_ms);
    }

    fn mark_first_thinking_delta_if_output(&self, events: &[SseEvent], elapsed_ms: u64) {
        if self
            .latency
            .first_thinking_delta_latency_ms
            .load(Ordering::Acquire)
            > 0
        {
            return;
        }
        if events.iter().any(is_thinking_delta_output_event) {
            let _ = self
                .latency
                .first_thinking_delta_latency_ms
                .compare_exchange(0, elapsed_ms, Ordering::AcqRel, Ordering::Acquire);
        }
    }

    fn mark_first_visible_text_delta_if_output(&self, events: &[SseEvent], elapsed_ms: u64) {
        if self
            .latency
            .first_visible_text_delta_latency_ms
            .load(Ordering::Acquire)
            > 0
        {
            return;
        }
        if events.iter().any(is_visible_text_delta_output_event) {
            let _ = self
                .latency
                .first_visible_text_delta_latency_ms
                .compare_exchange(0, elapsed_ms, Ordering::AcqRel, Ordering::Acquire);
        }
    }

    fn mark_stream_terminal(&self, reason: StreamTerminalReason) {
        let mut terminal_reason = self.latency.terminal_reason.lock();
        if terminal_reason.is_none() {
            *terminal_reason = Some(reason);
        }
    }

    fn mark_stream_retry_sends(&self, sends: u32, reason: StreamRetryReason) {
        if sends == 0 {
            return;
        }
        saturating_fetch_add_u32(&self.latency.stream_retry_attempts, sends);
        let mut reasons = self.latency.stream_retry_reasons.lock();
        if reasons.len() < 8 {
            reasons.push(format!("{}:sends={sends}", reason.as_str()));
        }
    }

    fn mark_stream_retry_dispatch_failure(&self, reason: StreamRetryReason) {
        saturating_fetch_add_u32(&self.latency.stream_retry_dispatch_failures, 1);
        let mut reasons = self.latency.stream_retry_reasons.lock();
        if reasons.len() < 8 {
            reasons.push(format!("{}:dispatch_failed_without_send", reason.as_str()));
        }
    }

    fn mark_stream_completion_observability(
        &self,
        observability: StreamCompletionObservability<'_>,
    ) {
        if let Some(status) = observability
            .upstream_message_status
            .map(str::trim)
            .filter(|status| !status.is_empty())
        {
            *self.latency.upstream_message_status.lock() = Some(status.to_string());
            *self.latency.saw_upstream_completed.lock() =
                Some(status.eq_ignore_ascii_case("COMPLETED"));
        } else {
            *self.latency.saw_upstream_completed.lock() = Some(false);
        }
        *self.latency.stop_reason_source.lock() =
            Some(observability.stop_reason_source.to_string());
        if observability.suspected_intent_preamble_end_turn {
            *self.latency.suspected_intent_preamble_end_turn.lock() = Some(true);
        }
        if let Some(risk) = observability.intent_preamble_risk {
            *self.latency.intent_preamble_risk.lock() = Some(risk.to_string());
        }
        if observability.suspected_tool_context_leak_end_turn {
            *self.latency.suspected_tool_context_leak_end_turn.lock() = Some(true);
        }
        if !observability.tool_context_leak_markers.is_empty() {
            *self.latency.tool_context_leak_markers.lock() =
                Some(observability.tool_context_leak_markers);
        }
        self.mark_suppressed_tool_context_leak(
            observability.suppressed_tool_context_leak_blocks,
            observability.suppressed_tool_context_leak_chars,
            observability.suppressed_tool_context_leak_kinds,
        );
        if observability.assistant_tail_intent_hint {
            *self.latency.assistant_tail_intent_hint.lock() = Some(true);
        }
        if let Some(reason) = observability.end_turn_anomaly_reason {
            *self.latency.end_turn_anomaly_reason.lock() = Some(reason.to_string());
        }
        if let Some(risk) = observability.end_turn_anomaly_risk {
            *self.latency.end_turn_anomaly_risk.lock() = Some(risk.to_string());
        }
        *self.latency.upstream_eof_without_completed.lock() =
            Some(observability.upstream_eof_without_completed);
        *self.latency.last_upstream_event_type.lock() =
            observability.last_upstream_event_type.map(str::to_string);
        if !observability.last_upstream_events.is_empty() {
            *self.latency.last_upstream_events.lock() = Some(observability.last_upstream_events);
        }
        *self.latency.saw_upstream_assistant_response.lock() =
            Some(observability.saw_upstream_assistant_response);
        *self.latency.saw_upstream_tool_use.lock() = Some(observability.saw_upstream_tool_use);
        *self.latency.saw_upstream_metadata.lock() = Some(observability.saw_upstream_metadata);
        if observability.last_assistant_content_chars > 0 {
            *self.latency.last_assistant_content_chars.lock() =
                Some(observability.last_assistant_content_chars);
        }
        if observability.filtered_trivial_text_blocks > 0 {
            *self.latency.filtered_trivial_text_blocks.lock() =
                Some(observability.filtered_trivial_text_blocks);
        }
        if observability.filtered_trivial_text_chars > 0 {
            *self.latency.filtered_trivial_text_chars.lock() =
                Some(observability.filtered_trivial_text_chars);
        }
    }

    /// Applies the route's cache TTL mode to a final downstream usage (no-op on no-cache routes).
    /// 下游 usage 的最后一步：按路由写入 TTL 拆分 5m/1h，并保证上报的 input 不为 0。
    fn apply_cache_write_ttl(&self, usage: super::cache::CacheUsage) -> super::cache::CacheUsage {
        let usage = match self.cache_write_ttl {
            Some(ttl) => usage.with_cache_creation_ttl(ttl),
            None => usage,
        };
        usage.with_nonzero_input()
    }

    fn capture_meta(&self) -> super::request_capture::CaptureRequestMeta<'_> {
        super::request_capture::CaptureRequestMeta {
            request_id: &self.request_id,
            conversation_id: self.conversation_id.as_deref(),
            endpoint: &self.endpoint,
            stream: self.stream,
            model: &self.model,
            upstream_model: self.upstream_model.as_deref(),
        }
    }

    /// Writes the tool_choice capture record for a completed reply (no-op when capture is off).
    fn capture_tool_choice_reply(
        &self,
        reply: &super::request_capture::CapturedReply,
        stop_reason: Option<&str>,
        gate: &ResponseToolGate,
    ) {
        if let Some(capture) = self.request_capture.as_ref() {
            capture.record_tool_choice(
                &self.capture_meta(),
                reply,
                stop_reason,
                gate.tool_choice_violation(),
            );
        }
    }

    /// 记录响应侧工具约束结果：tool_choice 违规与被丢弃的 tool_use（同时写日志）。
    fn mark_response_tool_gate(&self, gate: &ResponseToolGate) {
        gate.log_completion(&self.request_id);
        if let Some(violation) = gate.tool_choice_violation() {
            *self.latency.tool_choice_violation.lock() = Some(violation.to_string());
        }
        if gate.dropped_count() > 0 {
            *self.latency.dropped_tool_uses.lock() = Some(gate.dropped_summaries());
        }
    }

    fn mark_filtered_tool_output_failure(&self, gate: &ResponseToolGate) {
        self.mark_response_tool_gate(gate);
        let mut error = super::tool_use_policy::filtered_tool_output_error();
        error["droppedToolUses"] = json!(gate.dropped_summaries());
        self.merge_error_metadata(Some(json!({"toolOutputFiltering":error})));
    }

    fn mark_suppressed_tool_context_leak(&self, blocks: u32, chars: usize, kinds: Vec<String>) {
        if blocks == 0 {
            return;
        }
        *self.latency.suppressed_tool_context_leak_blocks.lock() = Some(blocks);
        *self.latency.suppressed_tool_context_leak_chars.lock() =
            Some(chars.min(u64::MAX as usize) as u64);
        if !kinds.is_empty() {
            *self.latency.suppressed_tool_context_leak_kinds.lock() = Some(kinds);
        }
    }

    fn set_downstream_stop_reason(&self, reason: impl Into<String>) {
        *self.downstream_stop_reason.lock() = Some(reason.into());
    }

    /// 原生 WebSearch 请求走的模式（`template` / `model_driven`），写入用量记录诊断。
    fn set_websearch_mode(&self, mode: &'static str) {
        *self.latency.websearch_mode.lock() = Some(mode.to_string());
    }

    /// 本次请求成功执行的搜索次数，写入用量记录诊断。
    fn set_web_search_requests(&self, requests: u32) {
        *self.latency.web_search_requests.lock() = Some(requests);
    }

    fn mark_client_dropped(&self) {
        let elapsed = self.elapsed_ms();
        let _ = self.latency.client_dropped_latency_ms.compare_exchange(
            0,
            elapsed,
            Ordering::AcqRel,
            Ordering::Acquire,
        );
        self.mark_stream_terminal(StreamTerminalReason::ClientDropped);
    }

    fn mark_first_token_if_output(&self, events: &[SseEvent], elapsed_ms: u64) {
        if self.first_token_latency_ms.load(Ordering::Acquire) > 0 {
            return;
        }

        let Some(index) = events.iter().position(is_first_token_output_event) else {
            if !events.is_empty() {
                saturating_fetch_add_u32(
                    &self.latency.events_seen_before_first_output,
                    u32::try_from(events.len()).unwrap_or(u32::MAX),
                );
            }
            return;
        };

        self.latency.inference_attempt_budget.mark_semantic_output();

        if self
            .first_token_latency_ms
            .compare_exchange(0, elapsed_ms, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            let chunks_before = self
                .latency
                .upstream_chunks_seen
                .load(Ordering::Acquire)
                .saturating_sub(1);
            self.latency
                .chunks_before_first_output
                .store(chunks_before, Ordering::Release);
            let previous_events = self
                .latency
                .events_seen_before_first_output
                .load(Ordering::Acquire);
            let events_before =
                previous_events.saturating_add(u32::try_from(index).unwrap_or(u32::MAX));
            self.latency
                .events_before_first_output
                .store(events_before, Ordering::Release);
        }
    }

    fn latency_trace(&self) -> Option<UsageLatencyTrace> {
        let upstream_header_ms = load_latency_ms(&self.latency.upstream_header_latency_ms);
        let credential_dispatch_elapsed_ms = self
            .latency
            .inference_attempt_budget
            .credential_dispatch_elapsed_ms();
        let upstream_header_wait_ms = self
            .latency
            .inference_attempt_budget
            .upstream_header_wait_ms();
        let first_upstream_chunk_ms =
            load_latency_ms(&self.latency.first_upstream_chunk_latency_ms);
        let first_output_delta_ms = self.first_token_latency_ms();
        let first_thinking_delta_ms =
            load_latency_ms(&self.latency.first_thinking_delta_latency_ms);
        let first_visible_text_delta_ms =
            load_latency_ms(&self.latency.first_visible_text_delta_latency_ms);
        let stream_gap_to_first_output_ms = match (first_upstream_chunk_ms, first_output_delta_ms) {
            (Some(first_chunk), Some(first_output)) => {
                Some(first_output.saturating_sub(first_chunk))
            }
            _ => None,
        };
        let capacity_weight_units = self.capacity_weight_units.load(Ordering::Acquire);
        let include_upstream_diagnostics = first_upstream_chunk_ms.is_some();
        let upstream_event_types_before_first_output = {
            let counts = self.latency.upstream_event_types_before_first_output.lock();
            (!counts.is_empty()).then(|| {
                counts
                    .iter()
                    .map(|(kind, count)| ((*kind).to_string(), *count))
                    .collect()
            })
        };
        let stream_retry_attempts = {
            let value = self.latency.stream_retry_attempts.load(Ordering::Acquire);
            (value > 0).then_some(value)
        };
        let stream_retry_dispatch_failures = {
            let value = self
                .latency
                .stream_retry_dispatch_failures
                .load(Ordering::Acquire);
            (value > 0).then_some(value)
        };
        let stream_retry_reasons = {
            let reasons = self.latency.stream_retry_reasons.lock();
            (!reasons.is_empty()).then(|| reasons.clone())
        };
        let trace = UsageLatencyTrace {
            inference_attempts: Some(self.latency.inference_attempt_budget.snapshot()),
            auxiliary_attempts: Some(self.latency.inference_attempt_budget.auxiliary_snapshot()),
            capacity_weight_units: (capacity_weight_units > 1).then_some(capacity_weight_units),
            estimated_input_tokens: (capacity_weight_units > 1).then_some(self.input_tokens),
            payload_guard_ms: self.latency.payload_guard_ms,
            upstream_header_ms,
            credential_dispatch_elapsed_ms,
            upstream_header_wait_ms,
            downstream_first_byte_ms: None,
            first_upstream_chunk_ms,
            first_output_delta_ms,
            first_thinking_delta_ms,
            first_visible_text_delta_ms,
            stream_gap_to_first_output_ms,
            chunks_before_first_output: load_latency_counter(
                &self.latency.chunks_before_first_output,
            ),
            events_before_first_output: load_latency_counter(
                &self.latency.events_before_first_output,
            ),
            upstream_bytes_before_first_output: include_upstream_diagnostics.then_some(
                self.latency
                    .upstream_bytes_before_first_output
                    .load(Ordering::Acquire),
            ),
            upstream_frames_before_first_output: include_upstream_diagnostics.then_some(
                self.latency
                    .upstream_frames_before_first_output
                    .load(Ordering::Acquire),
            ),
            upstream_events_before_first_output: include_upstream_diagnostics.then_some(
                self.latency
                    .upstream_events_before_first_output
                    .load(Ordering::Acquire),
            ),
            upstream_frames_without_downstream_events_before_first_output:
                include_upstream_diagnostics.then_some(
                    self.latency
                        .upstream_frames_without_downstream_events_before_first_output
                        .load(Ordering::Acquire),
                ),
            upstream_pending_chunks_before_first_output: include_upstream_diagnostics.then_some(
                self.latency
                    .upstream_pending_chunks_before_first_output
                    .load(Ordering::Acquire),
            ),
            upstream_frame_decode_errors_before_first_output: include_upstream_diagnostics
                .then_some(
                    self.latency
                        .upstream_frame_decode_errors_before_first_output
                        .load(Ordering::Acquire),
                ),
            upstream_event_parse_errors_before_first_output: include_upstream_diagnostics
                .then_some(
                    self.latency
                        .upstream_event_parse_errors_before_first_output
                        .load(Ordering::Acquire),
                ),
            upstream_event_types_before_first_output,
            stream_retry_attempts,
            stream_retry_dispatch_failures,
            stream_retry_reasons,
            client_dropped_ms: load_latency_ms(&self.latency.client_dropped_latency_ms),
            terminal_reason: *self.latency.terminal_reason.lock(),
            upstream_message_status: self.latency.upstream_message_status.lock().clone(),
            saw_upstream_completed: *self.latency.saw_upstream_completed.lock(),
            stop_reason_source: self.latency.stop_reason_source.lock().clone(),
            suspected_intent_preamble_end_turn: *self
                .latency
                .suspected_intent_preamble_end_turn
                .lock(),
            intent_preamble_risk: self.latency.intent_preamble_risk.lock().clone(),
            suspected_tool_context_leak_end_turn: *self
                .latency
                .suspected_tool_context_leak_end_turn
                .lock(),
            tool_context_leak_markers: self.latency.tool_context_leak_markers.lock().clone(),
            suppressed_tool_context_leak_blocks: *self
                .latency
                .suppressed_tool_context_leak_blocks
                .lock(),
            suppressed_tool_context_leak_chars: *self
                .latency
                .suppressed_tool_context_leak_chars
                .lock(),
            suppressed_tool_context_leak_kinds: self
                .latency
                .suppressed_tool_context_leak_kinds
                .lock()
                .clone(),
            assistant_tail_intent_hint: *self.latency.assistant_tail_intent_hint.lock(),
            end_turn_anomaly_reason: self.latency.end_turn_anomaly_reason.lock().clone(),
            end_turn_anomaly_risk: self.latency.end_turn_anomaly_risk.lock().clone(),
            upstream_eof_without_completed: *self.latency.upstream_eof_without_completed.lock(),
            last_upstream_event_type: self.latency.last_upstream_event_type.lock().clone(),
            last_upstream_events: self.latency.last_upstream_events.lock().clone(),
            saw_upstream_assistant_response: *self.latency.saw_upstream_assistant_response.lock(),
            saw_upstream_tool_use: *self.latency.saw_upstream_tool_use.lock(),
            saw_upstream_metadata: *self.latency.saw_upstream_metadata.lock(),
            last_assistant_content_chars: *self.latency.last_assistant_content_chars.lock(),
            filtered_trivial_text_blocks: *self.latency.filtered_trivial_text_blocks.lock(),
            filtered_trivial_text_chars: *self.latency.filtered_trivial_text_chars.lock(),
            tool_choice_violation: self.latency.tool_choice_violation.lock().clone(),
            dropped_tool_uses: self.latency.dropped_tool_uses.lock().clone(),
            websearch_mode: self.latency.websearch_mode.lock().clone(),
            web_search_requests: *self.latency.web_search_requests.lock(),
        };
        (!trace.is_empty()).then_some(trace)
    }

    fn cache_amplification(&self) -> Option<super::cache::CacheAmplification> {
        if !self.prompt_cache_strategy_type.uses_high_cache_simulation()
            || self.simulation_mode != PromptCacheSimulationMode::HighCache
        {
            return None;
        }

        Some(super::cache::CacheAmplification::new(
            self.prompt_cache_token_scale,
            self.prompt_cache_max_simulated_input_tokens,
            self.prompt_cache_cap_jitter_min_tokens,
            self.prompt_cache_cap_jitter_max_tokens,
            self.prompt_cache_scale_min_input_tokens,
            self.prompt_cache_profile
                .as_ref()
                .map(|profile| profile.cache_jitter_seed())
                .unwrap_or(0),
        ))
    }

    fn attach_credential(
        self,
        credential_id: Option<u64>,
        credential_label: Option<String>,
        sticky_bound: bool,
        fallback_from_sticky: bool,
        credential_attempts: Vec<KiroCredentialAttempt>,
    ) -> CredentialUsageContext {
        let credential_attempts = self
            .latency
            .inference_attempt_budget
            .forced_dispatch
            .get()
            .map_or_else(
                || credential_attempts.clone(),
                |plan| {
                    merge_credential_attempts(plan.prior_attempts(), credential_attempts.clone())
                },
            );
        CredentialUsageContext {
            request: self,
            credential_id,
            credential_label,
            sticky_bound,
            fallback_from_sticky,
            credential_attempts,
            error_metadata: None,
        }
    }

    fn with_payload_diagnostics(
        mut self,
        breakdown: Option<PayloadByteBreakdown>,
        report: PayloadGuardReport,
    ) -> Self {
        self.set_payload_diagnostics(breakdown, report);
        self
    }

    fn set_payload_diagnostics(
        &mut self,
        breakdown: Option<PayloadByteBreakdown>,
        report: PayloadGuardReport,
    ) {
        self.payload_breakdown = breakdown;
        self.payload_guard_report = Some(report);
    }

    fn attach_tool_use_format_diagnostics(&mut self, diagnostics: ToolUseFormatDiagnostics) {
        if let Some(report) = self.payload_guard_report.as_mut() {
            report.tool_use_format_diagnostics = Some(diagnostics);
        }
    }

    fn attach_tool_format_debug_ref(&mut self, debug_ref: Option<serde_json::Value>) {
        let Some(debug_ref) = debug_ref else {
            return;
        };
        if let Some(report) = self.payload_guard_report.as_mut() {
            report.tool_format_debug_ref = Some(debug_ref);
        }
    }

    fn attach_cache_point_retry(&mut self, planned: usize, reason: &str) {
        if let Some(report) = self.payload_guard_report.as_mut() {
            report.kiro_cache_points_planned = report.kiro_cache_points_planned.max(planned);
            report.cache_point_retry_without_cache_point = true;
            report.cache_point_retry_reason = Some(reason.to_string());
        }
    }

    fn mark_local_rescue_after_external(
        &mut self,
        reason: impl Into<String>,
        local_preflight: Option<serde_json::Value>,
        external_attempts: Vec<ExternalPoolAttempt>,
    ) {
        self.route_subtype_override = Some(UsageRouteSubtype::LocalRescueAfterExternal);
        self.fallback_reason = Some(reason.into());
        self.local_preflight = local_preflight;
        self.external_attempts = external_attempts;
    }

    fn attach_provider_error_credential(
        self,
        provider: &crate::kiro::provider::KiroProvider,
        error_message: &str,
        credential_attempts: Vec<KiroCredentialAttempt>,
    ) -> CredentialUsageContext {
        let hint = extract_credential_error_hint(error_message);
        let attempt_hint = credential_attempts.last();
        let credential_id = hint
            .as_ref()
            .map(|hint| hint.id)
            .or_else(|| attempt_hint.map(|attempt| attempt.credential_id));
        let credential_label = credential_id
            .and_then(|id| {
                provider
                    .credential_label(id)
                    .or_else(|| hint.as_ref().and_then(|hint| hint.label.clone()))
                    .or_else(|| attempt_hint.and_then(|attempt| attempt.credential_label.clone()))
            })
            .or_else(|| hint.and_then(|hint| hint.label));

        self.attach_credential(
            credential_id,
            credential_label,
            false,
            false,
            credential_attempts,
        )
    }

    fn reported_cache_usage_policy(&self) -> Option<super::cache::ReportedCacheUsagePolicy> {
        self.reported_cache_usage_policy.clone()
    }

    fn reported_usage_for_downstream(
        &self,
        usage: super::cache::CacheUsage,
        usage_source: UsageSource,
    ) -> super::cache::CacheUsage {
        self.reported_usage_for_downstream_with_raw(
            usage,
            usage_source,
            super::cache::RawUsage::uncached(self.input_tokens, usage.output_tokens),
        )
    }

    fn reported_usage_for_downstream_with_raw(
        &self,
        usage: super::cache::CacheUsage,
        usage_source: UsageSource,
        raw: super::cache::RawUsage,
    ) -> super::cache::CacheUsage {
        let usage = if usage_source == UsageSource::UpstreamMetadata {
            raw.to_cache_usage()
        } else {
            usage
        };
        let Some(policy) = self.reported_cache_usage_policy.clone() else {
            return self.apply_unreported_local_standard_cache_guard(usage, usage_source);
        };
        let report_base = if self.uses_local_prompt_cache_strategy()
            && (usage_source == UsageSource::LocalPromptCache
                || super::cache::usage_has_cache(&usage))
        {
            usage
        } else {
            raw.to_cache_usage()
        };
        let mut reported =
            report_base.with_reported_cache_usage_policy_and_raw(policy.clone(), raw);
        reported = policy.apply_final_input_guard(reported);
        policy.apply_final_standard_cache_guards(reported)
    }

    fn ensure_reported_usage_for_record(
        &self,
        usage: super::cache::CacheUsage,
        usage_source: UsageSource,
    ) -> super::cache::CacheUsage {
        let Some(policy) = self.reported_cache_usage_policy.clone() else {
            return self.apply_unreported_local_standard_cache_guard(usage, usage_source);
        };

        let raw = super::cache::RawUsage::uncached(self.input_tokens, usage.output_tokens);
        if self.uses_local_prompt_cache_strategy() && super::cache::usage_has_cache(&usage) {
            if policy.should_rewrite_local_prompt_cache_usage(usage) {
                usage.with_reported_cache_usage_policy_and_raw(policy, raw)
            } else {
                usage
            }
        } else {
            raw.to_cache_usage()
                .with_reported_cache_usage_policy_and_raw(policy, raw)
        }
    }

    fn ensure_reported_usage_for_record_with_raw(
        &self,
        usage: super::cache::CacheUsage,
        usage_source: UsageSource,
        raw: super::cache::RawUsage,
    ) -> super::cache::CacheUsage {
        let Some(policy) = self.reported_cache_usage_policy.clone() else {
            return self.apply_unreported_local_standard_cache_guard(usage, usage_source);
        };

        if self.uses_local_prompt_cache_strategy() && super::cache::usage_has_cache(&usage) {
            if policy.should_rewrite_local_prompt_cache_usage(usage) {
                usage.with_reported_cache_usage_policy_and_raw(policy, raw)
            } else {
                usage
            }
        } else {
            raw.to_cache_usage()
                .with_reported_cache_usage_policy_and_raw(policy, raw)
        }
    }

    /// 本地前缀追踪本次是否命中（有可读取的缓存）。
    ///
    /// 只看本次 tracker 的计算结果，不看请求是否带历史：新会话、fork / resume 后的首个请求、
    /// 服务重启后的首个请求都没有命中。未命中时下游 usage 走冷请求约束，与命中率整形是否开启无关。
    fn local_prompt_cache_hit(&self) -> bool {
        self.simulated_usage
            .is_some_and(|simulation| simulation.cache_read_input_tokens > 0)
    }

    /// 稳定片段缓存的最终上限守护。
    ///
    /// 读写上限未配置（0）时沿用默认上限（读取 70 万；写入 40 万、扣减 2 万~4.5 万），
    /// output 上限未配置时不限。命中率整形按这组上限取值，整形和冷请求约束之后再按它收口，
    /// 读写放大、命中率补读取都不会超过上限。
    fn stable_segment_final_guard(&self) -> Option<super::cache::ReportedCacheUsagePolicy> {
        if self.prompt_cache_strategy_type != PromptCacheStrategyType::StableSegmentCache {
            return None;
        }
        let policy = self.stable_segment_cache_policy.normalized();
        let mut guard = ReportedUsagePathPolicy::default();
        if policy.final_cache_read_max_tokens > 0 {
            guard.final_cache_read_max_tokens = policy.final_cache_read_max_tokens;
            guard.final_cache_read_jitter_min_tokens = policy.final_cache_read_jitter_min_tokens;
            guard.final_cache_read_jitter_max_tokens = policy.final_cache_read_jitter_max_tokens;
        }
        if policy.final_cache_creation_max_tokens > 0 {
            guard.final_cache_creation_max_tokens = policy.final_cache_creation_max_tokens;
            guard.final_cache_creation_jitter_min_tokens =
                policy.final_cache_creation_jitter_min_tokens;
            guard.final_cache_creation_jitter_max_tokens =
                policy.final_cache_creation_jitter_max_tokens;
        }
        guard.output_uplift_percent = 0;
        guard.final_output_guard_enabled = policy.final_output_max_tokens > 0;
        guard.final_output_max_tokens = policy.final_output_max_tokens;
        guard.final_output_jitter_min_tokens = policy.final_output_jitter_min_tokens;
        guard.final_output_jitter_max_tokens = policy.final_output_jitter_max_tokens;
        super::cache::ReportedCacheUsagePolicy::from_path_policy(guard, self.cache_hit_shaping.seed)
    }

    /// 命中率整形使用的上下限来源：路由有 reportedUsage 投影时用它，稳定片段缓存用自己的上限。
    fn hit_shaping_reported_policy(&self) -> Option<super::cache::ReportedCacheUsagePolicy> {
        self.reported_cache_usage_policy
            .clone()
            .or_else(|| self.stable_segment_final_guard())
    }

    /// 稳定片段缓存的最终收口：读写、output 按上限向下裁剪，收口之后不再改写。
    fn apply_stable_segment_final_caps(
        &self,
        usage: super::cache::CacheUsage,
    ) -> super::cache::CacheUsage {
        let Some(guard) = self.stable_segment_final_guard() else {
            return usage;
        };
        let usage = guard.apply_final_standard_cache_guards_for_standard_fields(usage);
        guard.apply_final_output_guard_to_usage(usage)
    }

    fn uses_local_prompt_cache_strategy(&self) -> bool {
        matches!(
            self.prompt_cache_strategy_type,
            PromptCacheStrategyType::CurrentHighCache
                | PromptCacheStrategyType::BoundedHighCache
                | PromptCacheStrategyType::KiroRsTool
                | PromptCacheStrategyType::KiroRsToolPlus
                | PromptCacheStrategyType::StableSegmentCache
        ) && (self.simulation_mode == PromptCacheSimulationMode::HighCache
            || self.kiro_rs_tool_prompt_cache_plan.is_some()
            || self.stable_segment_prompt_cache_plan.is_some())
    }

    fn apply_unreported_local_standard_cache_guard(
        &self,
        usage: super::cache::CacheUsage,
        usage_source: UsageSource,
    ) -> super::cache::CacheUsage {
        if usage_source != UsageSource::LocalPromptCache || !super::cache::usage_has_cache(&usage) {
            return usage;
        }
        if !matches!(
            self.prompt_cache_strategy_type,
            PromptCacheStrategyType::CurrentHighCache
                | PromptCacheStrategyType::BoundedHighCache
                | PromptCacheStrategyType::KiroRsTool
                | PromptCacheStrategyType::StableSegmentCache
        ) {
            return usage;
        }

        self.stable_segment_final_guard()
            .or_else(default_standard_cache_field_guard)
            .map(|guard| guard.apply_final_standard_cache_guards_for_standard_fields(usage))
            .unwrap_or(usage)
    }
}

fn request_pricing_model<'a>(
    model: &'a str,
    upstream_model: Option<&'a str>,
    display_identity: Option<&'a super::identity_guard::DisplayIdentity>,
) -> &'a str {
    display_identity
        .map(|identity| identity.id.as_str())
        .or(upstream_model)
        .unwrap_or(model)
}

fn is_first_token_output_event(event: &SseEvent) -> bool {
    if is_visible_text_delta_output_event(event) || is_thinking_delta_output_event(event) {
        return true;
    }
    match event.event.as_str() {
        "content_block_delta" => {
            let Some(delta) = event.data.get("delta").and_then(|value| value.as_object()) else {
                return false;
            };
            match delta.get("type").and_then(|value| value.as_str()) {
                Some("input_json_delta") => delta
                    .get("partial_json")
                    .and_then(|value| value.as_str())
                    .is_some_and(|json| !json.is_empty()),
                _ => false,
            }
        }
        "content_block_start" => event
            .data
            .get("content_block")
            .and_then(|value| value.get("type"))
            .and_then(|value| value.as_str())
            .is_some_and(|block_type| {
                matches!(
                    block_type,
                    "tool_use" | "server_tool_use" | "redacted_thinking"
                )
            }),
        _ => false,
    }
}

fn kiro_event_latency_kind(event: &Event) -> &'static str {
    match event {
        Event::AssistantResponse(_) => "assistant_response",
        Event::ToolUse(_) => "tool_use",
        Event::ReasoningContent(_) => "reasoning_content",
        Event::Metadata(_) => "metadata",
        Event::Metering(_) => "metering",
        Event::Code(_) => "code",
        Event::ContextUsage(_) => "context_usage",
        Event::MessageMetadata(_) => "message_metadata",
        Event::InvalidState(_) => "invalid_state",
        Event::Unknown {} => "unknown",
        Event::Error { .. } => "error",
        Event::Exception { .. } => "exception",
    }
}

fn is_visible_text_delta_output_event(event: &SseEvent) -> bool {
    if event.event != "content_block_delta" {
        return false;
    }
    event
        .data
        .get("delta")
        .and_then(|value| value.as_object())
        .filter(|delta| delta.get("type").and_then(|value| value.as_str()) == Some("text_delta"))
        .and_then(|delta| delta.get("text"))
        .and_then(|value| value.as_str())
        .is_some_and(|text| !text.is_empty())
}

fn is_thinking_delta_output_event(event: &SseEvent) -> bool {
    if event.event != "content_block_delta" {
        return false;
    }
    event
        .data
        .get("delta")
        .and_then(|value| value.as_object())
        .filter(|delta| {
            delta.get("type").and_then(|value| value.as_str()) == Some("thinking_delta")
        })
        .and_then(|delta| delta.get("thinking"))
        .and_then(|value| value.as_str())
        .is_some_and(|thinking| !thinking.is_empty())
}

#[cfg(test)]
fn reported_cache_usage_policy(
    strategy_type: PromptCacheStrategyType,
    simulation_mode: PromptCacheSimulationMode,
    reported_usage: &ReportedUsagePathPolicy,
    seed: u64,
) -> Option<super::cache::ReportedCacheUsagePolicy> {
    reported_cache_usage_policy_for_request(
        strategy_type,
        simulation_mode,
        reported_usage,
        seed,
        true,
    )
}

fn reported_cache_usage_policy_for_request(
    strategy_type: PromptCacheStrategyType,
    simulation_mode: PromptCacheSimulationMode,
    reported_usage: &ReportedUsagePathPolicy,
    seed: u64,
    stream: bool,
) -> Option<super::cache::ReportedCacheUsagePolicy> {
    if !should_apply_reported_usage(strategy_type, simulation_mode, reported_usage, stream) {
        return None;
    }

    super::cache::ReportedCacheUsagePolicy::from_path_policy(reported_usage.clone(), seed)
}

fn default_standard_cache_field_guard() -> Option<super::cache::ReportedCacheUsagePolicy> {
    super::cache::ReportedCacheUsagePolicy::from_path_policy(ReportedUsagePathPolicy::default(), 0)
}

#[cfg(test)]
fn reported_cache_usage_policy_for_path(
    endpoint: &str,
    simulation_mode: PromptCacheSimulationMode,
    reported_usage: &ReportedUsageConfig,
    seed: u64,
) -> Option<super::cache::ReportedCacheUsagePolicy> {
    reported_cache_usage_policy(
        PromptCacheStrategyType::CurrentHighCache,
        simulation_mode,
        &reported_usage.policy_for_path(endpoint),
        seed,
    )
}

fn should_apply_reported_usage(
    strategy_type: PromptCacheStrategyType,
    simulation_mode: PromptCacheSimulationMode,
    reported_usage: &ReportedUsagePathPolicy,
    stream: bool,
) -> bool {
    if !reported_usage.enabled {
        return false;
    }
    if !stream && reported_usage.skip_non_stream_usage_projection {
        return false;
    }
    match strategy_type {
        PromptCacheStrategyType::NoCache | PromptCacheStrategyType::Passthrough => false,
        PromptCacheStrategyType::CurrentHighCache | PromptCacheStrategyType::BoundedHighCache => {
            simulation_mode == PromptCacheSimulationMode::HighCache
        }
        PromptCacheStrategyType::KiroRsTool
        | PromptCacheStrategyType::KiroRsToolPlus
        | PromptCacheStrategyType::StableSegmentCache => false,
    }
}

fn should_build_local_prompt_cache_usage(
    strategy_type: PromptCacheStrategyType,
    simulation_mode: PromptCacheSimulationMode,
) -> bool {
    match strategy_type {
        PromptCacheStrategyType::NoCache | PromptCacheStrategyType::Passthrough => false,
        PromptCacheStrategyType::CurrentHighCache | PromptCacheStrategyType::BoundedHighCache => {
            simulation_mode == PromptCacheSimulationMode::HighCache
        }
        PromptCacheStrategyType::KiroRsTool
        | PromptCacheStrategyType::KiroRsToolPlus
        | PromptCacheStrategyType::StableSegmentCache => true,
    }
}

fn usage_snapshot(usage: super::cache::CacheUsage) -> ExternalPoolUsageSnapshot {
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

fn raw_usage_from_metadata_or_estimate(
    metadata_usage: Option<&crate::kiro::model::events::MetadataTokenUsage>,
    input_tokens: i32,
    output_tokens: i32,
) -> super::cache::CacheUsage {
    super::cache::usage_from_metadata_or_estimate(metadata_usage, input_tokens, output_tokens)
}

fn raw_usage_to_reported_raw(usage: super::cache::CacheUsage) -> super::cache::RawUsage {
    super::cache::RawUsage {
        input_tokens: usage.input_tokens,
        output_tokens: usage.output_tokens,
        cache_creation_input_tokens: usage.cache_creation_input_tokens,
        cache_read_input_tokens: usage.cache_read_input_tokens,
        cache_creation_5m_input_tokens: usage.cache_creation_5m_input_tokens,
        cache_creation_1h_input_tokens: usage.cache_creation_1h_input_tokens,
    }
}

fn thinking_tokens_from_content(content: &[Value], output_tokens: i32) -> Option<i32> {
    let tokens = content
        .iter()
        .filter(|block| block.get("type").and_then(Value::as_str) == Some("thinking"))
        .filter_map(|block| block.get("thinking").and_then(Value::as_str))
        .filter(|thinking| !thinking.is_empty())
        .map(|thinking| token::count_tokens(thinking) as i32)
        .fold(0_i32, i32::saturating_add);

    if tokens <= 0 {
        return None;
    }

    let output_tokens = output_tokens.max(0);
    if output_tokens > 0 {
        Some(tokens.min(output_tokens))
    } else {
        Some(tokens)
    }
}

fn credential_display_label(id: u64, label: Option<&str>) -> String {
    let prefix = format!("#{}", id);
    let Some(label) = label.map(str::trim).filter(|label| !label.is_empty()) else {
        return prefix;
    };

    if label == prefix || label.starts_with(&format!("{} ", prefix)) {
        label.to_string()
    } else {
        format!("{} {}", prefix, label)
    }
}

fn extract_credential_error_hint(message: &str) -> Option<CredentialErrorHint> {
    let (marker, marker_start) = message
        .rfind("账号 #")
        .map(|pos| ("账号 #", pos))
        .or_else(|| message.rfind("凭据 #").map(|pos| ("凭据 #", pos)))?;
    let digits_start = marker_start + marker.len();
    let digits_len = message[digits_start..]
        .chars()
        .take_while(|ch| ch.is_ascii_digit())
        .map(char::len_utf8)
        .sum::<usize>();
    if digits_len == 0 {
        return None;
    }

    let digits_end = digits_start + digits_len;
    let id = message[digits_start..digits_end].parse::<u64>().ok()?;
    let label = message[digits_end..]
        .trim_start()
        .trim_start_matches(['#', ' '])
        .split(['）', ')', '，', ',', '：', ':'])
        .next()
        .map(str::trim)
        .filter(|label| !label.is_empty())
        .map(ToString::to_string);

    Some(CredentialErrorHint { id, label })
}

/// Local scheduler rejections (queue full, queue timeout, capacity unavailable). During an
/// overload these arrive thousands of times a second; one WARN per request competes with the
/// queued requests for the workers and the stdout lock. They are logged through a throttle.
fn is_local_scheduler_rejection_message(message: &str) -> bool {
    message.contains("账号调度等待队列已满")
        || message.contains("凭据调度等待队列已满")
        || message.contains("账号调度排队等待超时")
        || message.contains("凭据调度排队等待超时")
        || message.contains("本地账号调度容量暂不可用")
        || message.contains("本地凭据调度容量暂不可用")
}

static LOCAL_SCHEDULER_REJECTION_LOG_THROTTLE: std::sync::LazyLock<
    crate::common::log_throttle::LogThrottle,
> = std::sync::LazyLock::new(|| {
    crate::common::log_throttle::LogThrottle::new(std::time::Duration::from_secs(1))
});

fn log_provider_call_failure(message: &str, error_id: Option<&str>) {
    if is_local_scheduler_rejection_message(message) {
        // Logged once, throttled, by `log_provider_rate_limit_with_hint` on the 429 path.
        tracing::debug!(error_id = ?error_id, error = %message, "模型请求失败");
        return;
    }
    if let Some(hint) = extract_credential_error_hint(message) {
        tracing::warn!(
            error_id = ?error_id,
            credential_id = hint.id,
            credential_label = %hint.display_label(),
            error = %message,
            "模型请求失败"
        );
    } else {
        tracing::warn!(error_id = ?error_id, error = %message, "模型请求失败");
    }
}

fn log_provider_warning_with_hint(message: &str, reason: &'static str, error_id: Option<&str>) {
    if let Some(hint) = extract_credential_error_hint(message) {
        tracing::warn!(
            error_id = ?error_id,
            credential_id = hint.id,
            credential_label = %hint.display_label(),
            error = %message,
            "{}", reason
        );
    } else {
        tracing::warn!(error_id = ?error_id, error = %message, "{}", reason);
    }
}

fn log_provider_rate_limit_with_hint(message: &str, retry_after_secs: u64, error_id: Option<&str>) {
    if is_local_scheduler_rejection_message(message) {
        let Some(suppressed) = LOCAL_SCHEDULER_REJECTION_LOG_THROTTLE.admit() else {
            tracing::debug!(
                error_id = ?error_id,
                error = %message,
                retry_after_secs,
                "模型请求或本地账号调度临时不可用，返回 429"
            );
            return;
        };
        tracing::warn!(
            error_id = ?error_id,
            error = %message,
            retry_after_secs,
            suppressed_since_last = suppressed,
            "模型请求或本地账号调度临时不可用，返回 429（每秒最多记一条，其余计入 suppressed_since_last）"
        );
        return;
    }
    if let Some(hint) = extract_credential_error_hint(message) {
        tracing::warn!(
            error_id = ?error_id,
            credential_id = hint.id,
            credential_label = %hint.display_label(),
            error = %message,
            retry_after_secs,
            "模型请求或本地账号调度临时不可用，返回 429"
        );
    } else {
        tracing::warn!(
            error_id = ?error_id,
            error = %message,
            retry_after_secs,
            "模型请求或本地账号调度临时不可用，返回 429"
        );
    }
}

fn log_provider_error_with_hint(message: &str, reason: &'static str, error_id: Option<&str>) {
    if let Some(hint) = extract_credential_error_hint(message) {
        tracing::error!(
            error_id = ?error_id,
            credential_id = hint.id,
            credential_label = %hint.display_label(),
            error = %message,
            "{}", reason
        );
    } else {
        tracing::error!(error_id = ?error_id, error = %message, "{}", reason);
    }
}

fn public_error_response(
    status: StatusCode,
    error_type: &'static str,
    message: impl Into<String>,
    request_id: Option<&str>,
    error_id: Option<&str>,
    extra_headers: impl IntoIterator<Item = (&'static str, String)>,
) -> Response {
    let request_id = request_id
        .map(str::to_string)
        .unwrap_or_else(envelope::request_id);
    let message = match error_id {
        Some(error_id) => envelope::public_message_with_error_id(&message.into(), error_id),
        None => message.into(),
    };
    let mut headers = extra_headers.into_iter().collect::<Vec<_>>();
    if let Some(error_id) = error_id {
        headers.push(("x-error-id", error_id.to_string()));
    }
    envelope::error_response_with_id_and_headers(status, error_type, message, &request_id, headers)
}

impl CredentialUsageContext {
    /// 用整个请求结束时的归因替换凭据信息（模型驱动 WebSearch 可能跨多次调用换号）。
    fn with_credential_attribution(mut self, attribution: McpCallAttribution) -> Self {
        if attribution.credential_id.is_some() {
            self.credential_id = attribution.credential_id;
            self.credential_label = attribution.credential_label;
        }
        if !attribution.attempts.is_empty() {
            self.credential_attempts = attribution.attempts;
        }
        self
    }

    fn with_error_metadata(mut self, error_metadata: Option<serde_json::Value>) -> Self {
        if error_metadata.is_some() {
            self.error_metadata = error_metadata;
        }
        self
    }

    fn scope(&self) -> Option<PromptCacheScope> {
        Some(PromptCacheScope::new(
            self.request.prompt_cache_scope_conversation_id.clone()?,
            self.request.prompt_cache_route_namespace.clone(),
        ))
    }

    fn usage_source(
        &self,
        usage: &super::cache::CacheUsage,
        metadata_usage: Option<&crate::kiro::model::events::MetadataTokenUsage>,
        context_estimated: bool,
    ) -> UsageSource {
        if self.uses_local_prompt_cache_fallback(metadata_usage, usage) {
            UsageSource::LocalPromptCache
        } else if metadata_usage.is_some_and(super::cache::metadata_usage_has_signal) {
            UsageSource::UpstreamMetadata
        } else if self.request.simulated_source.is_some() && super::cache::usage_has_cache(usage) {
            self.request.simulated_source.unwrap()
        } else if context_estimated {
            UsageSource::ContextEstimate
        } else {
            UsageSource::RequestEstimate
        }
    }

    #[cfg(test)]
    fn final_reported_usage_for_success(
        &self,
        usage: super::cache::CacheUsage,
        usage_source: UsageSource,
    ) -> super::cache::CacheUsage {
        let usage = self.apply_creation_frequency_control(usage, usage_source);
        self.request
            .reported_usage_for_downstream(usage, usage_source)
    }

    fn canonical_reported_usage_for_success(
        &self,
        usage: super::cache::CacheUsage,
        usage_source: UsageSource,
    ) -> super::cache::CacheUsage {
        self.request.apply_cache_write_ttl(
            self.canonical_reported_usage_for_success_untimed(usage, usage_source),
        )
    }

    fn canonical_reported_usage_for_success_untimed(
        &self,
        usage: super::cache::CacheUsage,
        usage_source: UsageSource,
    ) -> super::cache::CacheUsage {
        let usage = self.request.client_input_usage(usage);
        let raw = super::cache::RawUsage::uncached(
            self.request
                .client_input_tokens
                .filter(|tokens| *tokens > 0)
                .unwrap_or(self.request.input_tokens),
            usage.output_tokens,
        )
        .to_cache_usage();
        if self.request.kiro_rs_tool_plus.is_some() {
            return self.kiro_rs_tool_plus_reported_usage(usage, usage_source, raw, true);
        }
        let controlled = self.apply_creation_frequency_control(usage, usage_source);
        let reported_usage = self
            .request
            .reported_usage_for_downstream(controlled, usage_source);
        let reported_usage = self
            .request
            .ensure_reported_usage_for_record(reported_usage, usage_source);
        let reported_usage = self.apply_stable_segment_output_uplift(reported_usage);
        self.shape_final_cache_hit(reported_usage, controlled, raw)
    }

    /// Final downstream usage of a successful local request. The route's cache TTL mode is
    /// applied last, so every earlier shaping step can ignore the 5m/1h split.
    fn canonical_reported_usage_for_success_with_raw(
        &self,
        usage: super::cache::CacheUsage,
        usage_source: UsageSource,
        raw_usage: super::cache::CacheUsage,
    ) -> super::cache::CacheUsage {
        self.request.apply_cache_write_ttl(
            self.canonical_reported_usage_for_success_with_raw_untimed(
                usage,
                usage_source,
                raw_usage,
            ),
        )
    }

    fn canonical_reported_usage_for_success_with_raw_untimed(
        &self,
        usage: super::cache::CacheUsage,
        usage_source: UsageSource,
        raw_usage: super::cache::CacheUsage,
    ) -> super::cache::CacheUsage {
        let usage = self.request.client_input_usage(usage);
        // Raw-mode shaping reports the measured input; under a forced mapping that is the
        // client's request too, not the trimmed request the target received.
        let raw_usage = self.request.client_input_usage(raw_usage);
        if self.request.kiro_rs_tool_plus.is_some() {
            return self.kiro_rs_tool_plus_reported_usage(usage, usage_source, raw_usage, true);
        }
        let controlled = self.apply_creation_frequency_control(usage, usage_source);
        let reported_usage = self.request.reported_usage_for_downstream_with_raw(
            controlled,
            usage_source,
            raw_usage_to_reported_raw(raw_usage),
        );
        let reported_usage = self.request.ensure_reported_usage_for_record_with_raw(
            reported_usage,
            usage_source,
            raw_usage_to_reported_raw(raw_usage),
        );
        let reported_usage = self.apply_stable_segment_output_uplift(reported_usage);
        self.shape_final_cache_hit(reported_usage, controlled, raw_usage)
    }

    /// 稳定片段缓存的 output 放大：在命中率 / 计费下限整形之前执行，计费下限按放大后的 output 计算。
    fn apply_stable_segment_output_uplift(
        &self,
        mut usage: super::cache::CacheUsage,
    ) -> super::cache::CacheUsage {
        if self.request.prompt_cache_strategy_type != PromptCacheStrategyType::StableSegmentCache {
            return usage;
        }
        let policy = self.request.stable_segment_cache_policy.normalized();
        if !policy.uplifts_output() {
            return usage;
        }
        usage.output_tokens = super::cache::uplift_output_tokens(
            usage.output_tokens,
            policy.output_uplift_min_tokens,
            policy.output_uplift_percent,
        );
        usage
    }

    /// Kiro-RS Tool Plus：放大 → 写入频次控制 → 上下限 / 计费下限。
    ///
    /// `commit` 为 true 时更新写入频次状态（最终 usage）；为 false 时只预览（message_start）。
    fn kiro_rs_tool_plus_reported_usage(
        &self,
        usage: super::cache::CacheUsage,
        usage_source: UsageSource,
        raw_usage: super::cache::CacheUsage,
        commit: bool,
    ) -> super::cache::CacheUsage {
        let Some(plus) = self.request.kiro_rs_tool_plus else {
            return usage;
        };
        let base = if usage_source == UsageSource::UpstreamMetadata {
            raw_usage
        } else {
            usage
        };
        let shaper = super::kiro_plus_shaping::KiroPlusShaper::new(
            plus.policy,
            self.request.stream,
            self.request.input_tokens,
            plus.seed,
        );
        let amplified = shaper.amplify(base);
        let frequency = shaper
            .frequency_control()
            .filter(|_| usage_source == UsageSource::LocalPromptCache);
        let scope = self.scope();
        let credential_key = self
            .credential_id
            .map(|credential_id| format!("credential:{credential_id}"));
        let model = self.creation_control_model();
        let controller = &self.request.prompt_cache_creation_controller;
        let controlled = match frequency {
            Some(config) if commit => controller.apply_success_with_mode(
                scope.as_ref(),
                config,
                amplified,
                credential_key.as_deref(),
                Some(model),
                true,
            ),
            Some(config) => controller.preview_success_with_mode(
                scope.as_ref(),
                config,
                amplified,
                credential_key.as_deref(),
                Some(model),
                true,
            ),
            None => amplified,
        };
        let pricing = self
            .request
            .pricing_catalog
            .model_pricing(self.request.pricing_model());
        let shaped = shaper.finalize(amplified, controlled, pricing, raw_usage);
        if let Some(config) = frequency.filter(|_| commit) {
            controller.record_final_creation_adjustment(
                scope.as_ref(),
                config,
                credential_key.as_deref(),
                Some(model),
                controlled.cache_creation_input_tokens,
                shaped.cache_creation_input_tokens,
            );
        }
        shaped
    }

    /// 最终下游 usage：命中率 / 计费下限 / 小值整形，再对冷请求施加真实输入约束。
    fn shape_final_cache_hit(
        &self,
        reported_usage: super::cache::CacheUsage,
        controlled: super::cache::CacheUsage,
        raw_usage: super::cache::CacheUsage,
    ) -> super::cache::CacheUsage {
        if self.uses_bounded_high_cache() {
            return self.shape_bounded_final_usage(reported_usage, controlled, raw_usage, true);
        }
        let shaped = self.shape_final_cache_hit_ratio(reported_usage, controlled, raw_usage);
        let constrained = self.constrain_cold_reported_usage(shaped, raw_usage);
        let constrained = self.request.apply_stable_segment_final_caps(constrained);
        self.record_final_creation_adjustment(controlled, constrained);
        constrained
    }

    fn uses_bounded_high_cache(&self) -> bool {
        self.request.prompt_cache_strategy_type == PromptCacheStrategyType::BoundedHighCache
    }

    /// `bounded_high_cache` 的最终下游 usage：在上下限内做命中率 / 小值 / 计费整形，
    /// 冷请求约束之后再按上下限收口，收口之后不再改写。
    ///
    /// `commit` 为 true 时（最终 usage）把写入增量记回频次窗口、把计费差额记账；
    /// 为 false 时（message_start 预览）只计算，不更新状态。
    fn shape_bounded_final_usage(
        &self,
        reported_usage: super::cache::CacheUsage,
        controlled: super::cache::CacheUsage,
        raw_usage: super::cache::CacheUsage,
        commit: bool,
    ) -> super::cache::CacheUsage {
        let input = self.bounded_shaping_input(reported_usage, controlled, raw_usage);
        let shaped = super::bounded_shaping::shape_bounded_usage(reported_usage, input);
        let constrained = self.constrain_cold_reported_usage(shaped, raw_usage);
        let final_usage = super::bounded_shaping::enforce_bounded_usage(constrained, &input);
        if commit {
            self.record_final_creation_adjustment(controlled, final_usage);
            self.record_bounded_cost_outcome(&input, final_usage);
        }
        final_usage
    }

    fn bounded_shaping_input(
        &self,
        reported_usage: super::cache::CacheUsage,
        controlled: super::cache::CacheUsage,
        raw_usage: super::cache::CacheUsage,
    ) -> super::bounded_shaping::BoundedShapingInput {
        let reported_policy = self.request.reported_cache_usage_policy.as_ref();
        let (max_cache_read_tokens, max_cache_creation_tokens) = reported_policy
            .map(|policy| policy.final_cache_caps(reported_usage))
            .unwrap_or((0, 0));
        let config = self.request.prompt_cache_creation_control.normalized();
        let controls_creation =
            config.enabled && self.request.simulation_mode == PromptCacheSimulationMode::HighCache;
        let scope = self.scope();
        let credential_key = self.creation_control_credential_key();
        super::bounded_shaping::BoundedShapingInput {
            policy: self
                .request
                .cache_hit_shaping
                .policy
                .unwrap_or_else(crate::model::config::CacheHitShapingPolicy::disabled),
            has_reusable_prefix: self.request.cache_hit_shaping.reusable_prefix,
            creation_allowed: self.creation_allowed_after_control(controlled),
            raw: raw_usage,
            pricing: self
                .request
                .pricing_catalog
                .model_pricing(self.request.pricing_model()),
            input_max_tokens: reported_policy
                .map(|policy| policy.reported_input_max_tokens())
                .unwrap_or(0),
            max_cache_read_tokens,
            max_cache_creation_tokens,
            // 写入频次控制优先于命中率和计费：放行写入时最终写入不超过本次放行量
            // （已含单次上限和窗口余量），避免整形把写入抬高后透支窗口额度。
            max_creation_event_tokens: if controls_creation {
                controlled.cache_creation_input_tokens.max(0)
            } else {
                0
            },
            carried_cost_deficit_usd: self
                .request
                .prompt_cache_creation_controller
                .cost_deficit_usd(
                    scope.as_ref(),
                    config,
                    credential_key.as_deref(),
                    Some(self.request.pricing_model()),
                ),
            seed: self.request.cache_hit_shaping.seed,
        }
    }

    /// 把本次最终计费相对计费下限的差额记入同一控制维度：不足累加，超出抵扣。
    fn record_bounded_cost_outcome(
        &self,
        input: &super::bounded_shaping::BoundedShapingInput,
        final_usage: super::cache::CacheUsage,
    ) {
        let (Some(floor_usd), Some(pricing)) = (input.cost_floor_usd(), input.pricing) else {
            return;
        };
        if !input.carries_cost_deficit() {
            return;
        }
        let scope = self.scope();
        let credential_key = self.creation_control_credential_key();
        self.request
            .prompt_cache_creation_controller
            .record_cost_outcome(
                scope.as_ref(),
                self.request.prompt_cache_creation_control,
                credential_key.as_deref(),
                Some(self.request.pricing_model()),
                floor_usd,
                pricing.estimate(final_usage),
            );
    }

    fn creation_control_credential_key(&self) -> Option<String> {
        self.credential_id
            .map(|credential_id| format!("credential:{credential_id}"))
    }

    /// 把最终下游写入相对 creation control 放行量的增量记回窗口。
    fn record_final_creation_adjustment(
        &self,
        controlled: super::cache::CacheUsage,
        final_usage: super::cache::CacheUsage,
    ) {
        if self.request.cache_hit_shaping.policy.is_none()
            || self.request.simulation_mode != PromptCacheSimulationMode::HighCache
        {
            return;
        }
        let scope = self.scope();
        let credential_key = self
            .credential_id
            .map(|credential_id| format!("credential:{credential_id}"));
        self.request
            .prompt_cache_creation_controller
            .record_final_creation_adjustment(
                scope.as_ref(),
                self.request.prompt_cache_creation_control,
                credential_key.as_deref(),
                Some(self.creation_control_model()),
                controlled.cache_creation_input_tokens,
                final_usage.cache_creation_input_tokens,
            );
    }

    /// 路由开启 `coldRequestGuard` 且本地前缀追踪本次未命中时，下游 usage 不得出现读取，
    /// `input + 写入` 不超过真实输入。开关关闭时原样返回。
    ///
    /// 只作用于本地 prompt-cache 投影；上游 metadata 带回的真实缓存字段保持原样。
    fn constrain_cold_reported_usage(
        &self,
        usage: super::cache::CacheUsage,
        raw_usage: super::cache::CacheUsage,
    ) -> super::cache::CacheUsage {
        if !self.request.cold_request_guard
            || !self.request.uses_local_prompt_cache_strategy()
            || self.request.local_prompt_cache_hit()
        {
            return usage;
        }
        let input_max_tokens = self
            .request
            .reported_cache_usage_policy
            .as_ref()
            .map(|policy| policy.reported_input_max_tokens())
            .unwrap_or(0);
        let min_cache_creation_tokens = self
            .request
            .cache_hit_shaping
            .policy
            .map(|policy| policy.normalized().min_cache_creation_tokens)
            .unwrap_or(0);
        super::cache::constrain_cold_cache_usage(
            usage,
            raw_usage,
            input_max_tokens,
            min_cache_creation_tokens,
        )
    }

    /// 命中率 / 计费下限 / 小值整形。
    fn shape_final_cache_hit_ratio(
        &self,
        reported_usage: super::cache::CacheUsage,
        controlled: super::cache::CacheUsage,
        raw_usage: super::cache::CacheUsage,
    ) -> super::cache::CacheUsage {
        if self.request.cache_hit_shaping.policy.is_none() {
            return reported_usage;
        }
        let creation_allowed = self.creation_allowed_after_control(controlled);
        let reported_policy = self.request.hit_shaping_reported_policy();
        self.request.cache_hit_shaping.apply(
            reported_usage,
            CacheHitShapingRequest {
                raw: raw_usage,
                creation_allowed,
                pricing: self
                    .request
                    .pricing_catalog
                    .model_pricing(self.request.pricing_model()),
                reported_policy: reported_policy.as_ref(),
            },
        )
    }

    /// creation control 关闭、或本次已放行写入时，整形可以增加写入。
    fn creation_allowed_after_control(&self, controlled: super::cache::CacheUsage) -> bool {
        let config = self.request.prompt_cache_creation_control.normalized();
        self.request.simulation_mode != PromptCacheSimulationMode::HighCache
            || !config.enabled
            || controlled.cache_creation_input_tokens > 0
    }

    fn apply_creation_frequency_control(
        &self,
        usage: super::cache::CacheUsage,
        usage_source: UsageSource,
    ) -> super::cache::CacheUsage {
        if usage_source != UsageSource::LocalPromptCache
            || self.request.simulation_mode != PromptCacheSimulationMode::HighCache
        {
            return usage;
        }

        let scope = self.scope();
        let credential_key = self
            .credential_id
            .map(|credential_id| format!("credential:{credential_id}"));
        let model = self.creation_control_model();
        self.request
            .prompt_cache_creation_controller
            .apply_success_with_mode(
                scope.as_ref(),
                self.request.prompt_cache_creation_control,
                usage,
                credential_key.as_deref(),
                Some(model),
                self.request.cache_hit_shaping.policy.is_some(),
            )
    }

    fn preview_creation_frequency_control(
        &self,
        reported_usage: super::cache::CacheUsage,
        usage_source: UsageSource,
    ) -> super::cache::CacheUsage {
        if usage_source != UsageSource::LocalPromptCache
            || self.request.simulation_mode != PromptCacheSimulationMode::HighCache
        {
            return reported_usage;
        }

        let scope = self.scope();
        let credential_key = self
            .credential_id
            .map(|credential_id| format!("credential:{credential_id}"));
        let model = self.creation_control_model();
        self.request
            .prompt_cache_creation_controller
            .preview_success_with_mode(
                scope.as_ref(),
                self.request.prompt_cache_creation_control,
                reported_usage,
                credential_key.as_deref(),
                Some(model),
                self.request.cache_hit_shaping.policy.is_some(),
            )
    }

    fn creation_control_model(&self) -> &str {
        self.request
            .upstream_model
            .as_deref()
            .unwrap_or(self.request.model.as_str())
    }

    fn uses_local_prompt_cache_fallback(
        &self,
        metadata_usage: Option<&crate::kiro::model::events::MetadataTokenUsage>,
        usage: &super::cache::CacheUsage,
    ) -> bool {
        matches!(
            self.request.prompt_cache_strategy_type,
            PromptCacheStrategyType::CurrentHighCache
                | PromptCacheStrategyType::BoundedHighCache
                | PromptCacheStrategyType::KiroRsTool
                | PromptCacheStrategyType::KiroRsToolPlus
                | PromptCacheStrategyType::StableSegmentCache
        ) && (matches!(
            self.request.prompt_cache_strategy_type,
            PromptCacheStrategyType::KiroRsTool
                | PromptCacheStrategyType::KiroRsToolPlus
                | PromptCacheStrategyType::StableSegmentCache
        ) || self.request.simulation_mode == PromptCacheSimulationMode::HighCache)
            && metadata_usage.is_some_and(super::cache::metadata_cache_is_empty)
            && self.request.simulated_source == Some(UsageSource::LocalPromptCache)
            && super::cache::usage_has_cache(usage)
    }

    fn record_success_from_stream(&self, ctx: &StreamContext) {
        *self.request.billing_override.lock() = ctx.final_reported_usage();
        *self.request.delivered.lock() = ctx.delivered_content();
        if ctx.has_partial_delivery() {
            self.request
                .error_metadata
                .lock()
                .get_or_insert_with(|| json!({}))["deliveryBilling"] =
                json!({"partialDelivery": true});
        }
        let Some(usage) = ctx.final_usage() else {
            return;
        };
        self.request
            .set_downstream_stop_reason(ctx.downstream_stop_reason());
        let has_visible_text_output = self
            .request
            .latency
            .first_visible_text_delta_latency_ms
            .load(Ordering::Acquire)
            > 0;
        self.request
            .mark_stream_completion_observability(StreamCompletionObservability {
                upstream_message_status: ctx.upstream_message_status(),
                stop_reason_source: ctx.stop_reason_source(),
                suspected_intent_preamble_end_turn: ctx
                    .suspected_intent_preamble_end_turn(has_visible_text_output),
                intent_preamble_risk: ctx.intent_preamble_risk(has_visible_text_output),
                suspected_tool_context_leak_end_turn: ctx
                    .suspected_tool_context_leak_end_turn(has_visible_text_output),
                tool_context_leak_markers: ctx.tool_context_leak_markers(),
                suppressed_tool_context_leak_blocks: ctx.suppressed_tool_context_leak_blocks(),
                suppressed_tool_context_leak_chars: ctx.suppressed_tool_context_leak_chars(),
                suppressed_tool_context_leak_kinds: ctx.suppressed_tool_context_leak_kinds(),
                assistant_tail_intent_hint: ctx.assistant_tail_intent_hint(),
                end_turn_anomaly_reason: ctx.end_turn_anomaly_reason(has_visible_text_output),
                end_turn_anomaly_risk: ctx.end_turn_anomaly_risk(has_visible_text_output),
                upstream_eof_without_completed: ctx.upstream_eof_without_completed(),
                last_upstream_event_type: ctx.last_upstream_event_type(),
                last_upstream_events: ctx.last_upstream_events(),
                saw_upstream_assistant_response: ctx.saw_upstream_assistant_response(),
                saw_upstream_tool_use: ctx.saw_upstream_tool_use(),
                saw_upstream_metadata: ctx.saw_upstream_metadata(),
                last_assistant_content_chars: ctx.last_assistant_content_chars(),
                filtered_trivial_text_blocks: ctx.filtered_trivial_text_blocks(),
                filtered_trivial_text_chars: ctx.filtered_trivial_text_chars(),
            });
        self.request
            .mark_response_tool_gate(ctx.response_tool_gate());
        if let Some(captured) = ctx.downstream_text_capture() {
            let stop_reason = ctx.downstream_stop_reason();
            self.request.capture_tool_choice_reply(
                captured.reply(),
                Some(&stop_reason),
                ctx.response_tool_gate(),
            );
        }
        let metadata_usage = ctx.metadata_usage();
        let context_estimated = metadata_usage
            .is_none_or(|usage| !super::cache::metadata_usage_has_signal(usage))
            && ctx.context_input_tokens_seen();
        let usage_source = self.usage_source(&usage, metadata_usage, context_estimated);
        let reported_usage = ctx
            .final_reported_usage()
            .unwrap_or_else(|| self.canonical_reported_usage_for_success(usage, usage_source));
        let raw_usage = raw_usage_from_metadata_or_estimate(
            metadata_usage,
            ctx.context_input_tokens
                .filter(|tokens| *tokens > 0)
                .unwrap_or(self.request.input_tokens),
            usage.output_tokens,
        );
        self.record_success_reported_with_metering(
            reported_usage,
            usage_source,
            Some(raw_usage),
            ctx.kiro_metering_usage(),
        );
    }

    fn final_reported_usage_for_stream(
        &self,
        final_usage: super::cache::CacheUsage,
        metadata_usage: Option<&crate::kiro::model::events::MetadataTokenUsage>,
        context_estimated: bool,
        estimated_input_tokens: i32,
    ) -> super::cache::CacheUsage {
        let usage_source = self.usage_source(&final_usage, metadata_usage, context_estimated);
        let raw_usage = raw_usage_from_metadata_or_estimate(
            metadata_usage,
            estimated_input_tokens,
            final_usage.output_tokens,
        );
        self.canonical_reported_usage_for_success_with_raw(final_usage, usage_source, raw_usage)
    }

    fn record_stream_failure_from_context(
        &self,
        status: UsageRecordStatus,
        usage: Option<super::cache::CacheUsage>,
        error_detail: Option<(String, String)>,
        metadata_usage: Option<&crate::kiro::model::events::MetadataTokenUsage>,
        context_input_tokens: Option<i32>,
        kiro_metering_usage: Option<f64>,
    ) {
        self.record_stream_failure_from_context_with_public_error(
            status,
            usage,
            error_detail,
            metadata_usage,
            context_input_tokens,
            kiro_metering_usage,
            None,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn record_stream_failure_from_context_with_public_error(
        &self,
        status: UsageRecordStatus,
        usage: Option<super::cache::CacheUsage>,
        error_detail: Option<(String, String)>,
        metadata_usage: Option<&crate::kiro::model::events::MetadataTokenUsage>,
        context_input_tokens: Option<i32>,
        kiro_metering_usage: Option<f64>,
        delivered_public_error: Option<UsagePublicError>,
    ) {
        let usage = usage.unwrap_or(super::cache::CacheUsage {
            total_input_tokens: self.request.input_tokens,
            input_tokens: self.request.input_tokens,
            output_tokens: 0,
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: 0,
            cache_creation_5m_input_tokens: 0,
            cache_creation_1h_input_tokens: 0,
        });
        // A terminal refusal is intercepted before StreamContext processes
        // that metadata event. Keep its authoritative raw usage separately
        // from the actual delivered/billable usage below. Only use this fallback
        // when policy stopped this request, never from an earlier retried turn.
        let refusal_metadata = self
            .request
            .latency
            .inference_attempt_budget
            .policy_interrupted()
            .then(|| {
                self.request
                    .error_metadata
                    .lock()
                    .as_ref()
                    .and_then(|value| value.pointer("/upstreamRefusal/tokenUsage"))
                    .cloned()
                    .and_then(|value| {
                        serde_json::from_value::<crate::kiro::model::events::MetadataTokenUsage>(
                            value,
                        )
                        .ok()
                    })
                    .filter(super::cache::metadata_usage_has_signal)
            })
            .flatten();
        let metadata_usage = refusal_metadata.as_ref().or(metadata_usage);
        let context_estimated = metadata_usage
            .is_none_or(|usage| !super::cache::metadata_usage_has_signal(usage))
            && context_input_tokens.is_some_and(|tokens| tokens > 0);
        let source = self.usage_source(&usage, metadata_usage, context_estimated);
        let raw_usage = raw_usage_from_metadata_or_estimate(
            metadata_usage,
            context_input_tokens
                .filter(|tokens| *tokens > 0)
                .unwrap_or(self.request.input_tokens),
            usage.output_tokens,
        );
        let (error_type, error_message) = error_detail.unwrap_or_else(|| {
            (
                "api_error".to_string(),
                "upstream stream did not complete successfully".to_string(),
            )
        });
        let error_detail = format!("{}: {}", error_type, error_message);
        let empty_turn = is_empty_turn_detail(&error_message);
        let public_error_message = match error_type.as_str() {
            "invalid_request_error" => envelope::PUBLIC_INVALID_REQUEST_MESSAGE,
            "rate_limit_error" => envelope::PUBLIC_RATE_LIMIT_MESSAGE,
            _ if empty_turn => envelope::PUBLIC_EMPTY_RESPONSE_MESSAGE,
            _ if error_message == FILTERED_TOOL_OUTPUT_DETAIL => FILTERED_TOOL_OUTPUT_MESSAGE,
            _ => envelope::PUBLIC_PROCESSING_FAILED_MESSAGE,
        };
        // 首个字节发出之前失败时，对外实际返回的是 5xx JSON，不是 200 流。
        let committed = self
            .request
            .latency
            .inference_attempt_budget
            .snapshot()
            .downstream_committed;
        let public_status = if committed {
            StatusCode::OK
        } else if empty_turn {
            StatusCode::from_u16(
                self.request
                    .latency
                    .empty_turn_status
                    .load(Ordering::Acquire),
            )
            .unwrap_or(StatusCode::BAD_GATEWAY)
        } else {
            match error_type.as_str() {
                "invalid_request_error" => StatusCode::BAD_REQUEST,
                "rate_limit_error" => StatusCode::TOO_MANY_REQUESTS,
                _ => StatusCode::BAD_GATEWAY,
            }
        };
        let public_error = Some(usage_public_error(
            public_status,
            error_type.clone(),
            public_error_message,
            Some(&self.request.error_id),
        ));
        // A policy stop has a structured public refusal response; keep its actual semantic
        // status/message instead of recording the generic processing-failure fallback.
        let public_error = if self
            .request
            .latency
            .inference_attempt_budget
            .policy_stopped()
        {
            self.request
                .latency
                .inference_attempt_budget
                .risk_error()
                .map(|risk| UsagePublicError {
                    status_code: if committed {
                        200
                    } else if risk.is_non_retryable_request() {
                        400
                    } else {
                        403
                    },
                    error_type: "permission_error".to_string(),
                    message: risk.message.clone(),
                })
                .or(public_error)
        } else {
            public_error
        };
        // StreamContext has already applied timeout, retryable-type, safe-message
        // and serving-model projection. Persist exactly that delivered event;
        // keep the internal upstream error detail above for diagnosis.
        let public_error = if committed {
            delivered_public_error.or(public_error)
        } else {
            public_error
        };
        self.record(
            status,
            usage,
            source,
            Some(raw_usage),
            Some(error_type),
            Some(error_message),
            Some(error_detail),
            public_error,
            kiro_metering_usage,
        );
    }

    #[cfg(test)]
    fn record_success(
        &self,
        usage: super::cache::CacheUsage,
        usage_source: UsageSource,
        _context_estimated: bool,
    ) {
        let raw_usage = usage;
        let usage = self
            .request
            .ensure_reported_usage_for_record(usage, usage_source);
        self.record_success_reported(usage, usage_source, Some(raw_usage));
    }

    #[cfg(test)]
    fn record_success_reported(
        &self,
        usage: super::cache::CacheUsage,
        usage_source: UsageSource,
        raw_usage: Option<super::cache::CacheUsage>,
    ) {
        self.record_success_reported_with_metering(usage, usage_source, raw_usage, None);
    }

    fn record_success_reported_with_metering(
        &self,
        usage: super::cache::CacheUsage,
        usage_source: UsageSource,
        raw_usage: Option<super::cache::CacheUsage>,
        kiro_metering_usage: Option<f64>,
    ) {
        self.record(
            UsageRecordStatus::Success,
            usage,
            usage_source,
            raw_usage,
            None,
            None,
            None,
            None,
            kiro_metering_usage,
        );

        if usage_source != UsageSource::LocalPromptCache {
            return;
        }

        if let Some(scope) = self.scope() {
            match self.request.prompt_cache_strategy_type {
                PromptCacheStrategyType::NoCache | PromptCacheStrategyType::Passthrough => {}
                PromptCacheStrategyType::CurrentHighCache
                | PromptCacheStrategyType::BoundedHighCache => {
                    self.request.prompt_cache.update_with_bounds(
                        Some(scope),
                        self.request.prompt_cache_profile.as_ref(),
                        self.request.prompt_cache_target_read_ratio,
                        self.request.prompt_cache_bounds,
                    );
                }
                PromptCacheStrategyType::KiroRsTool | PromptCacheStrategyType::KiroRsToolPlus => {
                    if let Some(plan) = self.request.kiro_rs_tool_prompt_cache_plan.as_ref() {
                        self.request
                            .prompt_cache
                            .commit_kiro_rs_tool_success_with_bounds(
                                Some(scope),
                                plan,
                                self.request.prompt_cache_bounds,
                            );
                    }
                }
                PromptCacheStrategyType::StableSegmentCache => {
                    if let Some(plan) = self.request.stable_segment_prompt_cache_plan.as_ref() {
                        self.request
                            .prompt_cache
                            .commit_stable_segment_success_with_bounds(
                                Some(scope),
                                plan,
                                self.request.prompt_cache_bounds,
                                self.request.stable_segment_cache_policy,
                            );
                    }
                }
            }
        }
    }

    fn record_failure(
        &self,
        status: UsageRecordStatus,
        error_type: impl Into<String>,
        error_message: impl Into<String>,
    ) {
        let error_type = error_type.into();
        let error_message = error_message.into();
        let budget = &self.request.latency.inference_attempt_budget;
        let public_error = if error_type == "permission_error" && budget.policy_interrupted() {
            budget
                .pool_control()
                .map(|control| UsagePublicError {
                    status_code: control.public_status().as_u16(),
                    error_type: control.public_type().into(),
                    message: control.public_risk().message,
                })
                .or_else(|| {
                    budget.risk_error().map(|risk| UsagePublicError {
                        status_code: if risk.is_non_retryable_request() {
                            400
                        } else {
                            403
                        },
                        error_type: "permission_error".into(),
                        message: risk.message.clone(),
                    })
                })
        } else if error_type == "client_dropped" {
            None
        } else if self.request.display_identity.is_some()
            && (is_upstream_payload_too_long_error(&error_message)
                || is_upstream_context_window_full_error(&error_message))
        {
            // Forced model mapping: recorded the same way it was returned.
            let (status, error_type, message, append_error_id) =
                forced_too_long_reply(self.request.forced_too_long_response.unwrap_or_default());
            Some(usage_public_error(
                status,
                error_type,
                message,
                append_error_id.then_some(self.request.error_id.as_str()),
            ))
        } else {
            Some(provider_public_error_for_message(
                &error_message,
                Some(&self.request.error_id),
                None,
                Some(&self.request.model),
            ))
        };
        self.record_failure_with_public_error(status, error_type, error_message, public_error);
    }

    fn record_failure_with_public_error(
        &self,
        status: UsageRecordStatus,
        error_type: impl Into<String>,
        error_message: impl Into<String>,
        public_error: Option<UsagePublicError>,
    ) {
        let error_type = error_type.into();
        let error_message = error_message.into();
        let error_detail = format!("{}: {}", error_type, error_message);
        let usage = super::cache::CacheUsage {
            total_input_tokens: self.request.input_tokens,
            input_tokens: self.request.input_tokens,
            output_tokens: 0,
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: 0,
            cache_creation_5m_input_tokens: 0,
            cache_creation_1h_input_tokens: 0,
        };
        // Early policy stops can happen while reading a non-streaming body.
        // Preserve token counts already supplied by that refusal metadata;
        // billable delivery and any surcharge remain a separate calculation.
        let observed_metadata = self
            .request
            .error_metadata
            .lock()
            .as_ref()
            .and_then(|value| value.pointer("/upstreamRefusal/tokenUsage"))
            .cloned()
            .and_then(|value| {
                serde_json::from_value::<crate::kiro::model::events::MetadataTokenUsage>(value).ok()
            });
        let raw_usage = observed_metadata
            .as_ref()
            .map(|metadata| {
                raw_usage_from_metadata_or_estimate(Some(metadata), self.request.input_tokens, 0)
            })
            .unwrap_or(usage);
        self.record(
            status,
            usage,
            UsageSource::None,
            Some(raw_usage),
            Some(error_type),
            Some(error_message),
            Some(error_detail),
            public_error,
            None,
        );
    }

    fn record_websearch_failure(
        &self,
        public_status: StatusCode,
        error_type: &'static str,
        internal_reason: &'static str,
    ) {
        let public_message = match error_type {
            "invalid_request_error" => envelope::PUBLIC_INVALID_REQUEST_MESSAGE,
            "rate_limit_error" => envelope::PUBLIC_RATE_LIMIT_MESSAGE,
            _ if matches!(
                public_status,
                StatusCode::GATEWAY_TIMEOUT | StatusCode::SERVICE_UNAVAILABLE
            ) =>
            {
                envelope::PUBLIC_TEMPORARY_FAILURE_MESSAGE
            }
            _ => envelope::PUBLIC_PROCESSING_FAILED_MESSAGE,
        };
        let usage = super::cache::CacheUsage {
            total_input_tokens: self.request.input_tokens,
            input_tokens: self.request.input_tokens,
            output_tokens: 0,
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: 0,
            cache_creation_5m_input_tokens: 0,
            cache_creation_1h_input_tokens: 0,
        };
        self.record(
            UsageRecordStatus::Error,
            usage,
            UsageSource::None,
            Some(usage),
            Some(error_type.to_string()),
            Some(internal_reason.to_string()),
            Some(format!("{error_type}: {internal_reason}")),
            Some(usage_public_error(
                public_status,
                error_type,
                public_message,
                Some(&self.request.error_id),
            )),
            None,
        );
    }

    fn record_websearch_tool_error_success(
        &self,
        usage: WebSearchRecordedUsage,
        error_code: &'static str,
        internal_reason: &'static str,
    ) {
        self.record(
            UsageRecordStatus::Success,
            usage.reported,
            UsageSource::RequestEstimate,
            Some(usage.raw),
            Some("websearch_tool_error".to_string()),
            Some(internal_reason.to_string()),
            Some(format!(
                "websearch_tool_error:{error_code}:{internal_reason}"
            )),
            None,
            None,
        );
    }

    fn record_client_dropped(&self) {
        self.record_failure(
            UsageRecordStatus::ClientDropped,
            "client_dropped",
            "downstream client dropped before upstream stream completed",
        );
    }

    fn log_slow_interaction_diagnostic(
        &self,
        status: UsageRecordStatus,
        duration_ms: u64,
        latency_trace: Option<&UsageLatencyTrace>,
    ) {
        let first_visible_text_delta_ms =
            latency_trace.and_then(|trace| trace.first_visible_text_delta_ms);
        let stream_gap_to_first_output_ms =
            latency_trace.and_then(|trace| trace.stream_gap_to_first_output_ms);
        let events_before_first_output =
            latency_trace.and_then(|trace| trace.events_before_first_output);
        let slow_first_visible_text =
            first_visible_text_delta_ms.is_some_and(|value| value >= SLOW_FIRST_VISIBLE_TEXT_MS);
        let slow_stream_gap =
            stream_gap_to_first_output_ms.is_some_and(|value| value >= SLOW_STREAM_GAP_MS);
        let slow_response = duration_ms >= SLOW_RESPONSE_MS;
        let many_events_before_output = events_before_first_output
            .is_some_and(|value| value >= SLOW_EVENTS_BEFORE_FIRST_OUTPUT);

        if !slow_first_visible_text
            && !slow_stream_gap
            && !slow_response
            && !many_events_before_output
        {
            return;
        }

        let conversation_id_hash = self.request.conversation_id.as_deref().map(short_text_hash);
        tracing::warn!(
            request_id = %self.request.request_id,
            endpoint = %self.request.endpoint,
            stream = self.request.stream,
            status = ?status,
            requested_model = %self.request.model,
            upstream_model = ?self.request.upstream_model.as_deref(),
            conversation_id_hash = ?conversation_id_hash,
            credential_id = ?self.credential_id,
            route_subtype = ?self.request.route_subtype_override,
            duration_ms,
            first_token_latency_ms = ?self.request.first_token_latency_ms(),
            upstream_header_ms = ?latency_trace.and_then(|trace| trace.upstream_header_ms),
            first_upstream_chunk_ms = ?latency_trace.and_then(|trace| trace.first_upstream_chunk_ms),
            first_thinking_delta_ms = ?latency_trace.and_then(|trace| trace.first_thinking_delta_ms),
            first_visible_text_delta_ms = ?first_visible_text_delta_ms,
            stream_gap_to_first_output_ms = ?stream_gap_to_first_output_ms,
            events_before_first_output = ?events_before_first_output,
            chunks_before_first_output = ?latency_trace.and_then(|trace| trace.chunks_before_first_output),
            terminal_reason = ?latency_trace.and_then(|trace| trace.terminal_reason),
            slow_first_visible_text,
            slow_stream_gap,
            slow_response,
            many_events_before_output,
            "Kiro slow interaction diagnostic"
        );
    }

    fn record(
        &self,
        status: UsageRecordStatus,
        usage: super::cache::CacheUsage,
        usage_source: UsageSource,
        raw_usage: Option<super::cache::CacheUsage>,
        error_type: Option<String>,
        error_message: Option<String>,
        error_detail: Option<String>,
        public_error: Option<UsagePublicError>,
        kiro_metering_usage: Option<f64>,
    ) {
        if let Some(policy) = self
            .request
            .latency
            .inference_attempt_budget
            .pool_screening()
            && policy.suppress_intermediate_usage(super::pool_screening::PoolSide::Local)
        {
            policy.record_source_evidence(super::pool_screening::PoolSide::Local,json!({
                "status":status,"credentialId":self.credential_id,"credentialLabel":self.credential_label,
                "attempts":self.credential_attempts,"rawUsage":raw_usage.map(|usage|usage.to_anthropic_usage_json()),"kiroMeteringUsage":kiro_metering_usage,
                "errorType":error_type,"errorDetail":error_detail,
                "priorExternalAttempts":self.request.external_attempts,
                "localPreflight":self.request.local_preflight,
            }));
            return;
        }
        let delivery = self.request.delivered.lock().clone();
        let billing_override = *self.request.billing_override.lock();
        let empty_delivery = billing_override.is_some() && !delivery.has_answer();
        let empty_success = status == UsageRecordStatus::Success && empty_delivery;
        if empty_success
            && self.credential_id.is_some()
            && self.request.downstream_stop_reason.lock().as_deref() != Some("refusal")
            && self
                .request
                .error_metadata
                .lock()
                .as_ref()
                .is_none_or(|data| data.get("upstreamRefusal").is_none())
        {
            self.request
                .latency
                .inference_attempt_budget
                .record_empty_response(
                    super::pool_screening::PoolSide::Local,
                    self.credential_id,
                    "empty_delivery",
                    None,
                );
        }
        let status = if empty_success {
            UsageRecordStatus::Error
        } else {
            status
        };
        let defer_to_source = status != UsageRecordStatus::Success
            && self
                .request
                .latency
                .inference_attempt_budget
                .needs_pre_usage_terminal_projection();
        let error_type = error_type.or_else(|| empty_success.then(|| "empty_response".to_string()));
        let error_message = error_message.or_else(|| {
            empty_success.then(|| {
                "response completed without delivered text, thinking, or valid tool content"
                    .to_string()
            })
        });
        let mut standard_usage = billing_override.unwrap_or_else(|| {
            if status != UsageRecordStatus::Success && delivery.has_answer() {
                delivery.partial_usage()
            } else {
                standard_usage_for_status(status, usage)
            }
        });
        let downstream_stop_reason = self.request.downstream_stop_reason.lock().clone();
        if !defer_to_source
            && let Some(fee) = self.request.latency.inference_attempt_budget.handling_fee()
        {
            // `empty_success` is an internal bookkeeping conversion for a valid
            // zero-output refusal before the delivery finalizer materializes its
            // public refusal body. It remains a successful refusal decision; an
            // actual upstream/stream Error never sets this flag.
            let terminal_content_refusal = (status == UsageRecordStatus::Success || empty_success)
                && fee.chargeable()
                && fee.terminal_public_refusal().is_some()
                && downstream_stop_reason.as_deref() == Some("refusal");
            let finalized_content_refusal = fee.finalized_charge().is_some();
            if terminal_content_refusal {
                // A trusted upstream risk refusal can consume real input and
                // cache tokens even when no answer is delivered. A successful
                // final refusal also settles against the original upstream
                // snapshot, so its wire usage and recorder use the same base.
                if let Some(raw_usage) = raw_usage {
                    standard_usage = raw_usage;
                } else if let Some(upstream_usage) = fee.observed_upstream_usage() {
                    standard_usage = upstream_usage;
                }
            }
            if status == UsageRecordStatus::Success && fee.chargeable() && !terminal_content_refusal
            {
                // An earlier trusted risk signal cannot carry a fee into an
                // ordinary successful completion.
                fee.clear_current_charge_eligibility();
            }
            // Failure billing can be zero while the upstream consumed real
            // input/cache/output. Never replace authoritative refusal evidence
            // with that delivery projection before the outer adapter runs.
            if fee.matched()
                && (status == UsageRecordStatus::Success || fee.observed_upstream_usage().is_none())
            {
                fee.set_observed_upstream_usage(standard_usage);
            }
            if terminal_content_refusal
                && super::handling_fee::chargeable_http_status(
                    self.credential_attempts
                        .iter()
                        .rev()
                        .find_map(|attempt| attempt.status),
                )
                && let Ok(Some(charge)) = fee.charge(
                    &self.request.pricing_catalog,
                    &self.request.model,
                    standard_usage.output_tokens,
                )
            {
                standard_usage.output_tokens = charge.billable_output_tokens;
                self.request.merge_error_metadata(Some(
                    json!({"upstreamTokenSurcharge":charge.audit_json()}),
                ));
            }
            if (terminal_content_refusal || finalized_content_refusal)
                && let Some(charge) = fee.finalized_charge()
            {
                standard_usage.output_tokens = charge.billable_output_tokens;
            }
            if let Some(assessment) = fee.assessment() {
                self.request
                    .merge_error_metadata(Some(json!({"handlingFeeAssessment": assessment})));
            }
        }
        let pricing_model = self.request.pricing_model();
        let pricing = self
            .request
            .pricing_catalog
            .estimate(pricing_model, standard_usage);
        let original_pricing =
            raw_usage.map(|usage| self.request.pricing_catalog.estimate(pricing_model, usage));
        let include_payload_diagnostics =
            should_persist_payload_diagnostics(status, self.request.payload_guard_report.as_ref());
        let payload_breakdown = if include_payload_diagnostics {
            self.request
                .payload_breakdown
                .and_then(|breakdown| serde_json::to_value(breakdown).ok())
        } else {
            None
        };
        let payload_guard_report = if include_payload_diagnostics {
            self.request
                .payload_guard_report
                .as_ref()
                .and_then(|report| serde_json::to_value(report).ok())
        } else {
            None
        };
        let duration_ms = self.request.started_at.elapsed().as_millis() as u64;
        let latency_trace = self.request.latency_trace();
        self.log_slow_interaction_diagnostic(status, duration_ms, latency_trace.as_ref());
        let raw_usage_snapshot = raw_usage.map(usage_snapshot);
        let diagnostic_total_input_tokens = if status == UsageRecordStatus::Success {
            raw_usage_snapshot
                .as_ref()
                .map(|usage| usage.total_input_tokens)
                .unwrap_or(self.request.input_tokens)
        } else {
            self.request.input_tokens
        };
        let error_source = match status {
            UsageRecordStatus::Success => None,
            UsageRecordStatus::ClientDropped => Some("downstream_client".to_string()),
            UsageRecordStatus::StreamError => Some("local_account_stream".to_string()),
            UsageRecordStatus::Error | UsageRecordStatus::UpstreamTimeout => {
                Some("local_account".to_string())
            }
        };
        let error_status_code = error_source.as_ref().and_then(|_| {
            self.credential_attempts
                .iter()
                .rev()
                .find_map(|attempt| attempt.status)
        });
        let error_id = error_source.as_ref().map(|_| self.request.error_id.clone());
        let error_metadata = self
            .request
            .latency
            .inference_attempt_budget
            .merge_screening_metadata(merge_error_metadata_values(
                self.error_metadata.clone(),
                self.request.error_metadata.lock().clone(),
            ));
        let mut record = UsageRecord {
            id: self.request.request_id.clone(),
            created_at: Utc::now().to_rfc3339(),
            endpoint: self.request.endpoint.to_string(),
            stream: self.request.stream,
            model: self.request.model.clone(),
            upstream_model: self.request.upstream_model.clone(),
            external_outbound_model: None,
            upstream_response_model: None,
            model_resolution_source: self.request.model_resolution_source.clone(),
            model_resolution_note: self.request.model_resolution_note.clone(),
            requested_max_tokens: (self.request.requested_max_tokens > 0)
                .then_some(self.request.requested_max_tokens),
            downstream_stop_reason: self.request.downstream_stop_reason.lock().clone(),
            conversation_id: self.request.conversation_id.clone(),
            request_api_key_id: self.request.request_api_key_id.clone(),
            credential_id: self.credential_id,
            credential_label: self.credential_label.clone(),
            status,
            usage_source,
            raw_usage: raw_usage_snapshot,
            total_input_tokens: diagnostic_total_input_tokens,
            compat_input_tokens: standard_usage.input_tokens,
            billable_input_tokens: standard_usage.billable_input_tokens(),
            output_tokens: standard_usage.output_tokens,
            cache_read_input_tokens: standard_usage.cache_read_input_tokens,
            cache_creation_input_tokens: standard_usage.cache_creation_input_tokens,
            cache_creation_5m_input_tokens: standard_usage.cache_creation_5m_input_tokens,
            cache_creation_1h_input_tokens: standard_usage.cache_creation_1h_input_tokens,
            estimated_cost_usd: pricing.cost_usd,
            original_cost_usd: original_pricing
                .filter(|estimate| estimate.available)
                .map(|estimate| estimate.cost_usd)
                .unwrap_or(pricing.cost_usd),
            kiro_metering_usage: kiro_metering_usage
                .filter(|usage| usage.is_finite())
                .unwrap_or(0.0),
            pricing_available: pricing.available,
            pricing_model: Some(pricing.model),
            duration_ms,
            first_token_latency_ms: self.request.first_token_latency_ms(),
            response_latency_ms: Some(duration_ms),
            latency_trace,
            simulated: usage_source.is_simulated(),
            sticky_bound: self.sticky_bound,
            fallback_from_sticky: self.fallback_from_sticky,
            credential_attempts: self.credential_attempts.clone(),
            route_kind: Some(UsageRouteKind::LocalCredential),
            route_subtype: Some(self.request.route_subtype_override.unwrap_or_else(|| {
                if status == UsageRecordStatus::Success {
                    UsageRouteSubtype::LocalSuccess
                } else {
                    UsageRouteSubtype::LocalErrorNoFallback
                }
            })),
            fallback_reason: self.request.fallback_reason.clone(),
            direct_policy_reason: None,
            local_attempted: Some(true),
            local_preflight: self.request.local_preflight.clone(),
            external_pool_id: None,
            external_pool_name: None,
            external_attempts: self
                .request
                .latency
                .inference_attempt_budget
                .merge_deferred_external_attempts(self.request.external_attempts.clone()),
            usage_projection_applied: None,
            external_pool_billing: None,
            error_type,
            error_message,
            error_detail,
            error_status_code,
            error_source,
            error_id,
            error_metadata,
            raw_upstream_error: self
                .credential_attempts
                .iter()
                .rev()
                .find_map(|attempt| attempt.raw_upstream_error.clone()),
            public_error_status_code: public_error.as_ref().map(|error| error.status_code),
            public_error_type: public_error.as_ref().map(|error| error.error_type.clone()),
            public_error_message: public_error.map(|error| error.message),
            payload_breakdown,
            payload_guard_report,
        };
        if defer_to_source {
            // This guard exists even when local scheduling never sends. Keep
            // its terminal diagnostics, but let request entry project the real
            // response over the consumed source's complete bill. In particular
            // do not finalize a fee from this unsent target's estimated usage.
            self.request
                .latency
                .inference_attempt_budget
                .defer_pre_usage_rejection(self.request.recorder.clone(), record);
            self.request.recorded.store(true, Ordering::Release);
            return;
        }
        if !self
            .request
            .latency
            .inference_attempt_budget
            .claim_final_usage()
        {
            return;
        }
        if let Some(fee) = self.request.latency.inference_attempt_budget.handling_fee() {
            self.request
                .latency
                .inference_attempt_budget
                .settle_screening_charge(&mut record, &self.request.pricing_catalog);
            // An early policy abort proves a risk observation, not a clean
            // upstream terminal. It and every other final non-billable result
            // must seal NoCharge before a public adapter sees the response.
            let reason = if self
                .request
                .latency
                .inference_attempt_budget
                .policy_interrupted()
                && status != UsageRecordStatus::Success
            {
                "policy_abort_unconfirmed_terminal"
            } else if status == UsageRecordStatus::Success {
                "success_without_billable_refusal"
            } else {
                "technical_or_non_billable_terminal"
            };
            fee.finalize_without_charge(reason);
            if let Some(assessment) = fee.assessment() {
                record.error_metadata = merge_error_metadata_values(
                    record.error_metadata,
                    Some(json!({"handlingFeeAssessment": assessment})),
                );
            }
        }
        self.request.recorded.store(true, Ordering::Release);
        self.request.recorder.record(record);
    }
}

fn standard_usage_for_status(
    status: UsageRecordStatus,
    usage: super::cache::CacheUsage,
) -> super::cache::CacheUsage {
    if status == UsageRecordStatus::Success {
        return usage;
    }

    super::cache::CacheUsage {
        total_input_tokens: 0,
        input_tokens: 0,
        output_tokens: 0,
        cache_creation_input_tokens: 0,
        cache_read_input_tokens: 0,
        cache_creation_5m_input_tokens: 0,
        cache_creation_1h_input_tokens: 0,
    }
}

fn provider_error_metadata(err: &Error) -> Option<serde_json::Value> {
    if let Some(kind) = err.downcast_ref::<UpstreamTimeoutKind>() {
        return Some(json!({"timeout":{"code":kind.code(),"source":"local","status":504}}));
    }
    let selection_failure = KiroProvider::selection_failure_from_error(err);
    let call_failure_kind = KiroProvider::call_failure_kind_from_error(err);
    let upstream_body_metadata = KiroProvider::error_metadata_from_error(err);
    if selection_failure.is_none()
        && call_failure_kind.is_none()
        && upstream_body_metadata.is_none()
    {
        return None;
    }
    let base = serde_json::to_value(json!({
        "selectionFailure": selection_failure,
        "callFailureKind": call_failure_kind,
    }))
    .ok();
    merge_error_metadata_values(base, upstream_body_metadata)
}

fn merge_error_metadata_values(
    base: Option<serde_json::Value>,
    addition: Option<serde_json::Value>,
) -> Option<serde_json::Value> {
    match (base, addition) {
        (None, None) => None,
        (Some(value), None) | (None, Some(value)) => Some(value),
        (Some(serde_json::Value::Object(mut base)), Some(serde_json::Value::Object(addition))) => {
            for (key, value) in addition {
                base.insert(key, value);
            }
            Some(serde_json::Value::Object(base))
        }
        (_base, Some(addition)) => Some(addition),
    }
}

fn websearch_error_metadata(
    attribution: &McpCallAttribution,
    internal_reason: &'static str,
) -> Option<serde_json::Value> {
    let selection_failure = attribution.selection_failure.as_ref()?;
    serde_json::to_value(json!({
        "selectionFailure": selection_failure,
        "websearchFailureReason": internal_reason,
    }))
    .ok()
}

fn websearch_tool_error_metadata(
    attribution: &McpCallAttribution,
    internal_reason: &'static str,
    error_code: &'static str,
) -> Option<serde_json::Value> {
    let base = serde_json::to_value(json!({
        "websearchToolError": {
            "errorCode": error_code,
            "internalReason": internal_reason,
            "mcpAttempts": attribution.attempts.len(),
        }
    }))
    .ok();
    merge_error_metadata_values(base, websearch_error_metadata(attribution, internal_reason))
}

fn should_persist_payload_diagnostics(
    status: UsageRecordStatus,
    report: Option<&PayloadGuardReport>,
) -> bool {
    if status != UsageRecordStatus::Success {
        return true;
    }
    let Some(report) = report else {
        return false;
    };
    report.was_modified()
        || report.still_oversized
        || report.kiro_cache_points_planned > 0
        || report.kiro_cache_points_inserted > 0
        || report.cache_point_retry_without_cache_point
        || (report.max_bytes > 0 && report.final_bytes > report.max_bytes.saturating_mul(70) / 100)
}

#[derive(Clone)]
struct StreamUsageGuard {
    usage_context: CredentialUsageContext,
    completed: Arc<AtomicBool>,
}

struct WebSearchPreResponseUsageGuard {
    usage_context: Option<RequestUsageContext>,
    attribution_sink: Arc<McpCallAttributionSink>,
}

impl WebSearchPreResponseUsageGuard {
    fn new(
        usage_context: RequestUsageContext,
        attribution_sink: Arc<McpCallAttributionSink>,
    ) -> Self {
        Self {
            usage_context: Some(usage_context),
            attribution_sink,
        }
    }

    fn take(&mut self) -> RequestUsageContext {
        self.usage_context
            .take()
            .expect("WebSearch usage context can only be completed once")
    }
}

/// Holds the request's usage context while the local path waits for a credential and for the
/// upstream response headers. If the client goes away during that time the handler future is
/// dropped before any usage record exists; the guard then records the request as
/// `client_dropped`, attributed to the credential selected so far. A request that already wrote
/// any record (success, failure, rejection) is left alone.
struct LocalPreResponseUsageGuard {
    usage_context: Option<RequestUsageContext>,
    attribution_sink: Arc<McpCallAttributionSink>,
}

impl LocalPreResponseUsageGuard {
    fn new(
        usage_context: RequestUsageContext,
        attribution_sink: Arc<McpCallAttributionSink>,
    ) -> Self {
        Self {
            usage_context: Some(usage_context),
            attribution_sink,
        }
    }

    /// The handler returned normally: the response (or its stream) now owns usage recording.
    fn disarm(mut self) {
        self.usage_context = None;
    }
}

impl Drop for LocalPreResponseUsageGuard {
    fn drop(&mut self) {
        let Some(usage_context) = self.usage_context.take() else {
            return;
        };
        if usage_context.recorded.load(Ordering::Acquire) {
            return;
        }
        let attribution = self.attribution_sink.snapshot_for_client_drop();
        usage_context.mark_client_dropped();
        usage_context
            .attach_credential(
                attribution.credential_id,
                attribution.credential_label,
                false,
                false,
                attribution.attempts,
            )
            .record_client_dropped();
    }
}

impl Drop for WebSearchPreResponseUsageGuard {
    fn drop(&mut self) {
        let Some(usage_context) = self.usage_context.take() else {
            return;
        };
        let attribution = self.attribution_sink.snapshot_for_client_drop();
        usage_context.mark_client_dropped();
        usage_context
            .attach_credential(
                attribution.credential_id,
                attribution.credential_label,
                false,
                false,
                attribution.attempts,
            )
            .record_client_dropped();
    }
}

impl StreamUsageGuard {
    fn new(usage_context: CredentialUsageContext) -> Self {
        Self {
            usage_context,
            completed: Arc::new(AtomicBool::new(false)),
        }
    }

    fn context(&self) -> &CredentialUsageContext {
        &self.usage_context
    }

    fn complete(&self) {
        self.completed.store(true, Ordering::Release);
    }
}

impl Drop for StreamUsageGuard {
    fn drop(&mut self) {
        if self.completed.load(Ordering::Acquire) {
            return;
        }
        if self.completed.swap(true, Ordering::AcqRel) {
            return;
        }
        self.usage_context.request.mark_client_dropped();
        self.usage_context.record_client_dropped();
    }
}

/// websearch 记录用的 usage：`reported` 是下发给客户端的最终 usage，`raw` 是原始估算
/// （用于原始计费）。未整形的策略两者相同。
#[derive(Debug, Clone, Copy)]
struct WebSearchRecordedUsage {
    reported: super::cache::CacheUsage,
    raw: super::cache::CacheUsage,
}

fn wrap_websearch_stream_usage_record(
    response: Response,
    usage_context: CredentialUsageContext,
    usage: WebSearchRecordedUsage,
    tool_error: Option<(&'static str, &'static str)>,
) -> Response {
    let (parts, body) = response.into_parts();
    let data_stream = body.into_data_stream();
    let capture_request_id = usage_context.request.request_id.clone();
    let guard = StreamUsageGuard::new(usage_context);
    let stream = stream::unfold(
        (data_stream, Some(guard)),
        move |(mut data_stream, mut guard)| async move {
            match data_stream.next().await {
                Some(Ok(chunk)) => {
                    if let Some(guard) = guard.as_ref().filter(|_| !chunk.is_empty()) {
                        guard
                            .context()
                            .request
                            .latency
                            .inference_attempt_budget
                            .mark_downstream_committed();
                    }
                    Some((Ok(chunk), (data_stream, guard)))
                }
                Some(Err(error)) => {
                    if let Some(guard) = guard.take() {
                        tracing::warn!(
                            request_id = %guard.context().request.request_id,
                            error = %error,
                            "native WebSearch response body stream failed"
                        );
                        guard
                            .context()
                            .request
                            .mark_stream_terminal(StreamTerminalReason::InternalError);
                        guard.context().record_failure(
                            UsageRecordStatus::StreamError,
                            "api_error",
                            "websearch_response_body_stream_error",
                        );
                        guard.complete();
                    }
                    Some((
                        Err(std::io::Error::other(
                            "native WebSearch response body stream failed",
                        )),
                        (data_stream, guard),
                    ))
                }
                None => {
                    if let Some(guard) = guard.take() {
                        guard
                            .context()
                            .request
                            .set_downstream_stop_reason("end_turn");
                        guard
                            .context()
                            .request
                            .mark_stream_terminal(StreamTerminalReason::Completed);
                        if let Some((error_code, internal_reason)) = tool_error {
                            guard.context().record_websearch_tool_error_success(
                                usage,
                                error_code,
                                internal_reason,
                            );
                        } else {
                            guard.context().record_success_reported_with_metering(
                                usage.reported,
                                UsageSource::RequestEstimate,
                                Some(usage.raw),
                                None,
                            );
                        }
                        guard.complete();
                    }
                    None
                }
            }
        },
    );
    if crate::diagnostics::capture::is_active() {
        let stream =
            crate::diagnostics::capture::tap_client_stream(capture_request_id, "websearch", stream);
        return Response::from_parts(parts, Body::from_stream(stream));
    }
    Response::from_parts(parts, Body::from_stream(stream))
}

/// 模型驱动 WebSearch 的流式响应：后台任务边执行边写入，结束前把结果写进 `completion`。
///
/// 与模板模式不同，首个字节下发后仍要继续调用上游（搜索与后续轮次的模型调用），所以只在
/// 流结束时才标记下游已提交；每次模型调用都是完整读取的非流式请求，调用内的换号重试不会
/// 重复下发内容。
fn wrap_model_driven_websearch_stream(
    response: Response,
    usage_context: CredentialUsageContext,
    completion: websearch::WebSearchStreamCompletionSlot,
    display_model: &str,
) -> Response {
    let (parts, body) = response.into_parts();
    let data_stream = body.into_data_stream();
    let capture_request_id = usage_context.request.request_id.clone();
    let guard = StreamUsageGuard::new(usage_context);
    // This path relays the upstream body as-is. The main-line shape keeps the upstream's own
    // block order (no synthetic leading thinking block); the enhancer only normalises fields
    // and fills in the missing `event:` name lines.
    let _ = display_model;
    let enhancer = super::official_fields::StreamEnhancer::new(None);
    let stream = stream::unfold(
        (data_stream, Some(guard), completion, enhancer),
        move |(mut data_stream, mut guard, completion, mut enhancer)| async move {
            match data_stream.next().await {
                Some(Ok(chunk)) => {
                    if let Some(guard) = guard.as_ref()
                        && let Ok(text) = std::str::from_utf8(&chunk)
                    {
                        let mut delivered = guard.context().request.delivered.lock();
                        for line in text.lines() {
                            if let Some(data) = line.strip_prefix("data:")
                                && let Ok(value) = serde_json::from_str::<Value>(data.trim())
                            {
                                delivered.observe_value(&value);
                            }
                        }
                    }
                    let chunk = match enhancer.apply(&chunk) {
                        Some(rewritten) => axum::body::Bytes::from(rewritten),
                        None => chunk,
                    };
                    Some((Ok(chunk), (data_stream, guard, completion, enhancer)))
                }
                Some(Err(error)) => {
                    if let Some(guard) = guard.take() {
                        tracing::warn!(
                            request_id = %guard.context().request.request_id,
                            error = %error,
                            "model-driven WebSearch response body stream failed"
                        );
                        guard
                            .context()
                            .request
                            .mark_stream_terminal(StreamTerminalReason::InternalError);
                        guard.context().record_failure(
                            UsageRecordStatus::StreamError,
                            "api_error",
                            "websearch_response_body_stream_error",
                        );
                        guard.complete();
                    }
                    Some((
                        Err(std::io::Error::other(
                            "model-driven WebSearch response body stream failed",
                        )),
                        (data_stream, guard, completion, enhancer),
                    ))
                }
                None => {
                    if let Some(guard) = guard.take() {
                        let result = completion.lock().take();
                        finish_model_driven_websearch_stream(&guard, result);
                        guard.complete();
                    }
                    None
                }
            }
        },
    );
    if crate::diagnostics::capture::is_active() {
        let stream =
            crate::diagnostics::capture::tap_client_stream(capture_request_id, "websearch", stream);
        return Response::from_parts(parts, Body::from_stream(stream));
    }
    Response::from_parts(parts, Body::from_stream(stream))
}

fn finish_model_driven_websearch_stream(
    guard: &StreamUsageGuard,
    result: Option<websearch::WebSearchStreamCompletion>,
) {
    let request = &guard.context().request;
    request
        .latency
        .inference_attempt_budget
        .mark_downstream_committed();
    let Some(result) = result else {
        request.mark_stream_terminal(StreamTerminalReason::InternalError);
        guard.context().record_failure(
            UsageRecordStatus::StreamError,
            "api_error",
            "websearch_stream_ended_without_result",
        );
        return;
    };
    let raw_usage = websearch::raw_websearch_usage(result.raw_input_tokens, result.output_tokens);
    let context = guard
        .context()
        .clone()
        .with_credential_attribution(result.attribution);
    context
        .request
        .set_web_search_requests(result.web_search_requests);
    if let Some((error_type, internal_reason)) = result.failure {
        *context.request.billing_override.lock() =
            Some(context.request.delivered.lock().partial_usage());
        if let Some(control) = context
            .request
            .latency
            .inference_attempt_budget
            .pool_control()
        {
            context
                .request
                .mark_stream_terminal(StreamTerminalReason::UpstreamStatusError);
            context.record_stream_failure_from_context_with_public_error(
                UsageRecordStatus::StreamError,
                Some(raw_usage),
                Some((control.public_type().into(), control.public_risk().detail())),
                None,
                None,
                None,
                Some(UsagePublicError {
                    status_code: control.public_status().as_u16(),
                    error_type: control.public_type().into(),
                    message: control.public_risk().message,
                }),
            );
            return;
        }
        context
            .request
            .mark_stream_terminal(StreamTerminalReason::UpstreamStatusError);
        context.record_stream_failure_from_context(
            UsageRecordStatus::StreamError,
            Some(raw_usage),
            Some((error_type.to_string(), internal_reason.to_string())),
            None,
            None,
            None,
        );
        return;
    }
    context
        .request
        .set_web_search_requests(result.web_search_requests);
    context
        .request
        .set_downstream_stop_reason(result.stop_reason);
    context
        .request
        .mark_stream_terminal(StreamTerminalReason::Completed);
    context.record_success_reported_with_metering(
        result.reported_usage,
        UsageSource::RequestEstimate,
        Some(raw_usage),
        None,
    );
}

fn credential_label(provider: &crate::kiro::provider::KiroProvider, id: u64) -> Option<String> {
    provider.credential_label(id)
}

#[cfg(test)]
fn prepare_usage_context(
    state: &AppState,
    cache_route: ResolvedCacheRoutePolicy,
    endpoint: &str,
    stream: bool,
    payload: &MessagesRequest,
    model_resolution: Option<ModelResolution>,
    conversation_id: Option<String>,
    stable_conversation_id: Option<String>,
    input_tokens: i32,
) -> RequestUsageContext {
    prepare_usage_context_with_inference_attempt_budget(
        state,
        cache_route,
        endpoint,
        stream,
        payload,
        model_resolution,
        conversation_id,
        stable_conversation_id,
        input_tokens,
        Arc::new(InferenceAttemptBudget::new(
            DEFAULT_INFERENCE_UPSTREAM_MAX_ATTEMPTS,
        )),
        None,
        None,
        false,
        state.force_hide_thinking,
    )
}

fn prepare_usage_context_with_inference_attempt_budget(
    state: &AppState,
    cache_route: ResolvedCacheRoutePolicy,
    endpoint: &str,
    stream: bool,
    payload: &MessagesRequest,
    model_resolution: Option<ModelResolution>,
    conversation_id: Option<String>,
    stable_conversation_id: Option<String>,
    input_tokens: i32,
    inference_attempt_budget: Arc<InferenceAttemptBudget>,
    request_api_key_id: Option<String>,
    top_level_cache_ttl: Option<super::cache::CacheWriteTtl>,
    report_thinking_token_estimates: bool,
    force_hide_thinking: bool,
) -> RequestUsageContext {
    let policy = cache_route.policy;
    let simulation_mode = prompt_cache_simulation_mode_for_policy(&policy);
    let strategy_type = policy.cache_type;
    let request_cache_ttl =
        super::cache::RequestCacheTtl::from_request(payload).with_top_level(top_level_cache_ttl);
    let prompt_cache_state_bounds = local_prompt_cache_state_bounds(&policy);
    let cache_write_ttl = (strategy_type != PromptCacheStrategyType::NoCache).then(|| {
        super::cache::resolve_cache_write_ttl(
            policy.cache_ttl.local.for_local(),
            request_cache_ttl,
            false,
        )
    });
    let prompt_cache_model = model_resolution
        .as_ref()
        .and_then(|resolution| resolution.upstream_model.as_deref())
        .unwrap_or(&payload.model);
    let display_identity = model_resolution.as_ref().and_then(|resolution| {
        resolution
            .forced
            .as_ref()
            .map(|forced| super::identity_guard::DisplayIdentity::for_forced(forced, payload))
            .or_else(|| {
                super::forced_model::display_identity_for(&payload.model).map(|(name, id)| {
                    super::identity_guard::DisplayIdentity::for_display(&name, &id, payload)
                })
            })
    });
    let prompt_cache_supported = state
        .model_capabilities
        .supports_prompt_caching_for(prompt_cache_model)
        .unwrap_or(true);
    let scope = stable_conversation_id.as_ref().map(|conversation_id| {
        PromptCacheScope::new(conversation_id.clone(), cache_route.namespace.clone())
    });
    let (prompt_cache_profile, kiro_rs_tool_prompt_cache_plan, stable_segment_prompt_cache_plan) =
        match strategy_type {
            PromptCacheStrategyType::NoCache | PromptCacheStrategyType::Passthrough => {
                (None, None, None)
            }
            PromptCacheStrategyType::CurrentHighCache
            | PromptCacheStrategyType::BoundedHighCache => match simulation_mode {
                PromptCacheSimulationMode::Disabled => (None, None, None),
                PromptCacheSimulationMode::HighCache if prompt_cache_supported => (
                    state.prompt_cache.build_high_cache_profile_for_model(
                        payload,
                        input_tokens,
                        prompt_cache_model,
                    ),
                    None,
                    None,
                ),
                PromptCacheSimulationMode::HighCache => (None, None, None),
            },
            PromptCacheStrategyType::KiroRsTool if prompt_cache_supported => (
                None,
                Some(state.prompt_cache.compute_kiro_rs_tool_with_bounds(
                    scope.clone(),
                    payload,
                    input_tokens,
                    prompt_cache_model,
                    prompt_cache_state_bounds,
                    policy.kiro_rs_tool,
                )),
                None,
            ),
            PromptCacheStrategyType::KiroRsTool => (None, None, None),
            PromptCacheStrategyType::KiroRsToolPlus if prompt_cache_supported => (
                None,
                Some(state.prompt_cache.compute_kiro_rs_tool_with_bounds(
                    scope.clone(),
                    payload,
                    input_tokens,
                    prompt_cache_model,
                    prompt_cache_state_bounds,
                    policy.kiro_rs_tool_plus.tracker_policy(),
                )),
                None,
            ),
            PromptCacheStrategyType::KiroRsToolPlus => (None, None, None),
            PromptCacheStrategyType::StableSegmentCache if prompt_cache_supported => (
                state.prompt_cache.build_stable_segment_profile_for_model(
                    payload,
                    input_tokens,
                    prompt_cache_model,
                    policy.stable_segment,
                ),
                None,
                None,
            ),
            PromptCacheStrategyType::StableSegmentCache => (None, None, None),
        };
    let (simulated_usage, simulated_source) = match strategy_type {
        PromptCacheStrategyType::NoCache | PromptCacheStrategyType::Passthrough => (None, None),
        PromptCacheStrategyType::CurrentHighCache | PromptCacheStrategyType::BoundedHighCache => {
            build_simulated_usage(
                simulation_mode,
                stable_conversation_id.as_deref(),
                prompt_cache_profile.as_ref(),
            )
        }
        PromptCacheStrategyType::KiroRsTool => {
            let simulated_usage = kiro_rs_tool_prompt_cache_plan.as_ref().and_then(|plan| {
                let policy = policy.kiro_rs_tool.normalized();
                super::cache::CacheSimulation::from_prompt_cache_split_input_with_reported_input_range(
                    plan.usage(),
                    policy.reported_input_min_tokens,
                    policy.reported_input_max_tokens,
                    plan.cache_jitter_seed(),
                )
            });
            (
                simulated_usage,
                simulated_usage.map(|_| UsageSource::LocalPromptCache),
            )
        }
        PromptCacheStrategyType::KiroRsToolPlus => {
            let simulated_usage = kiro_rs_tool_prompt_cache_plan.as_ref().and_then(|plan| {
                super::cache::CacheSimulation::from_prompt_cache_split_input(plan.usage())
            });
            (
                simulated_usage,
                simulated_usage.map(|_| UsageSource::LocalPromptCache),
            )
        }
        PromptCacheStrategyType::StableSegmentCache => (None, None),
    };
    let kiro_rs_tool_prompt_cache_plan_seed = kiro_rs_tool_prompt_cache_plan
        .as_ref()
        .map(|plan| plan.cache_jitter_seed())
        .unwrap_or(0);
    let request_id = inference_attempt_budget.forced_dispatch.get().map_or_else(
        || inference_attempt_budget.request_id().to_string(),
        |plan| {
            plan.request_id
                .get_or_init(|| inference_attempt_budget.request_id().to_string())
                .clone()
        },
    );
    let error_id = request_id.clone();
    let reported_cache_creation_seed = prompt_cache_profile
        .as_ref()
        .map(|profile| profile.cache_jitter_seed())
        .unwrap_or(0)
        ^ fastrand::u64(..);
    let reported_cache_usage_policy = reported_cache_usage_policy_for_request(
        strategy_type,
        simulation_mode,
        &policy.reported_usage,
        reported_cache_creation_seed,
        stream,
    );

    RequestUsageContext {
        recorder: state.usage_recorder.clone(),
        tool_format_debug_recorder: state.tool_format_debug_recorder.clone(),
        request_capture: None,
        prompt_cache: state.prompt_cache.clone(),
        prompt_cache_creation_controller: state.prompt_cache_creation_controller.clone(),
        pricing_catalog: state.pricing_catalog.clone(),
        request_id,
        error_id,
        endpoint: endpoint.to_string(),
        stream,
        model: model_resolution
            .as_ref()
            .and_then(|resolution| resolution.forced.as_ref())
            .map(|forced| forced.display_model.clone())
            .unwrap_or_else(|| payload.model.clone()),
        upstream_model: model_resolution
            .as_ref()
            .and_then(|resolution| resolution.upstream_model.clone()),
        model_resolution_source: model_resolution.as_ref().map(|resolution| {
            if resolution.forced.is_some() {
                "forced".to_string()
            } else {
                resolution.source.as_str().to_string()
            }
        }),
        model_resolution_note: model_resolution
            .as_ref()
            .and_then(|resolution| resolution.note.clone()),
        requested_max_tokens: payload.max_tokens.max(0),
        stop_sequences: super::stop_sequence::normalize_stop_sequences(
            payload.stop_sequences.as_deref(),
        ),
        force_hide_thinking,
        omit_thinking_display: force_hide_thinking
            || request_hides_reasoning(
                payload,
                model_resolution
                    .as_ref()
                    .and_then(|resolution| resolution.upstream_model.as_deref()),
            ),
        report_thinking_token_estimates,
        strip_injected_control_blocks: !super::control_block_cleaner::request_mentions_control_tags(
            payload,
        ),
        identity_output_guard: identity_output_guard_applies(state, endpoint, stream)
            || display_identity.is_some(),
        display_identity,
        client_input_tokens: model_resolution
            .as_ref()
            .and_then(|resolution| resolution.forced.as_ref())
            .map(|forced| forced.client_input_tokens),
        cacheable_input_tokens: model_resolution
            .as_ref()
            .and_then(|resolution| resolution.forced.as_ref())
            .map(|forced| forced.cacheable_input_tokens),
        forced_too_long_response: model_resolution
            .as_ref()
            .and_then(|resolution| resolution.forced.as_ref())
            .map(|forced| forced.too_long_response),
        interleaved_text_as_thinking: model_resolution
            .as_ref()
            .and_then(|resolution| resolution.forced.as_ref())
            .filter(|forced| {
                forced.interleaved_text_as_thinking
                    && super::forced_model::returns_interleaved_text_as_thinking(&forced.spec)
                    && request_hides_reasoning(payload, None)
            })
            .map(|_| request_wants_progress_updates(payload)),
        downstream_stop_reason: Arc::new(Mutex::new(None)),
        conversation_id: inference_attempt_budget
            .protection()
            .and_then(|p| p.conversation_id().cloned())
            .or(conversation_id),
        request_api_key_id,
        prompt_cache_scope_conversation_id: stable_conversation_id,
        input_tokens,
        context_window_tokens: model_resolution
            .as_ref()
            .and_then(|resolution| resolution.upstream_model.as_deref())
            .and_then(|model| state.model_capabilities.max_input_tokens_for(model))
            .unwrap_or_else(|| {
                let model = model_resolution
                    .as_ref()
                    .and_then(|resolution| resolution.upstream_model.as_deref())
                    .unwrap_or(&payload.model);
                get_context_window_size(model)
            }),
        prompt_cache_profile,
        kiro_rs_tool_prompt_cache_plan,
        stable_segment_prompt_cache_plan,
        prompt_cache_route_namespace: cache_route.namespace,
        prompt_cache_strategy_type: strategy_type,
        simulation_mode,
        prompt_cache_target_read_ratio: policy.simulation.target_read_ratio,
        prompt_cache_token_scale: policy.simulation.token_scale,
        prompt_cache_max_simulated_input_tokens: policy.simulation.max_simulated_input_tokens,
        prompt_cache_cap_jitter_min_tokens: policy.simulation.cap_jitter_min_tokens,
        prompt_cache_cap_jitter_max_tokens: policy.simulation.cap_jitter_max_tokens,
        prompt_cache_scale_min_input_tokens: policy.simulation.scale_min_input_tokens,
        prompt_cache_creation_control: policy.creation_control,
        prompt_cache_bounds: prompt_cache_state_bounds,
        stable_segment_cache_policy: policy.stable_segment,
        reported_cache_usage_policy,
        cache_hit_shaping: CacheHitShapingContext {
            policy: (strategy_type != PromptCacheStrategyType::NoCache
                && strategy_type != PromptCacheStrategyType::KiroRsToolPlus)
                .then_some(policy.hit_shaping)
                .filter(|policy| policy.enabled),
            reusable_prefix: payload
                .messages
                .iter()
                .any(|message| message.role.eq_ignore_ascii_case("assistant")),
            seed: reported_cache_creation_seed,
        },
        cold_request_guard: strategy_type != PromptCacheStrategyType::NoCache
            && strategy_type != PromptCacheStrategyType::KiroRsToolPlus
            && policy.cold_request_guard.enabled,
        cache_write_ttl,
        kiro_rs_tool_plus: (strategy_type == PromptCacheStrategyType::KiroRsToolPlus).then(|| {
            KiroRsToolPlusRequest {
                policy: policy.kiro_rs_tool_plus,
                seed: kiro_rs_tool_prompt_cache_plan_seed ^ fastrand::u64(..),
            }
        }),
        simulated_usage,
        simulated_source,
        payload_breakdown: None,
        payload_guard_report: None,
        error_metadata: inference_attempt_budget.forced_dispatch.get().map_or_else(
            || Arc::new(Mutex::new(None)),
            |plan| plan.error_metadata.clone(),
        ),
        route_subtype_override: None,
        fallback_reason: None,
        local_preflight: None,
        external_attempts: Vec::new(),
        started_at: inference_attempt_budget
            .forced_dispatch
            .get()
            .map_or_else(Instant::now, |plan| {
                *plan.started_at.get_or_init(Instant::now)
            }),
        first_token_latency_ms: Arc::new(AtomicU64::new(0)),
        capacity_weight_units: Arc::new(AtomicU32::new(1)),
        recorded: inference_attempt_budget.usage_recorded.clone(),
        billing_override: Arc::new(Mutex::new(None)),
        delivered: Arc::new(Mutex::new(Default::default())),
        latency: RequestLatencyTraceState::with_inference_attempt_budget(inference_attempt_budget),
    }
}

fn prompt_cache_scope_conversation_id(
    strategy_type: PromptCacheStrategyType,
    mode: PromptCacheSimulationMode,
    payload: &MessagesRequest,
) -> Option<String> {
    match strategy_type {
        PromptCacheStrategyType::NoCache | PromptCacheStrategyType::Passthrough => None,
        PromptCacheStrategyType::KiroRsTool
        | PromptCacheStrategyType::KiroRsToolPlus
        | PromptCacheStrategyType::StableSegmentCache => extract_stable_conversation_id(payload),
        PromptCacheStrategyType::CurrentHighCache | PromptCacheStrategyType::BoundedHighCache => {
            match mode {
                PromptCacheSimulationMode::Disabled => None,
                PromptCacheSimulationMode::HighCache => extract_stable_conversation_id(payload),
            }
        }
    }
}

/// 稳定片段缓存的读写放大：只在 `tokenScale > 1` 时生效。放大只作用于下游上报的读写，
/// 片段追踪提交的仍是真实片段。
fn stable_segment_cache_amplification(
    policy: StableSegmentCachePolicy,
    seed: u64,
) -> Option<super::cache::CacheAmplification> {
    let policy = policy.normalized();
    policy.amplifies_cache().then(|| {
        super::cache::CacheAmplification::new(
            policy.token_scale,
            policy.max_simulated_input_tokens,
            policy.cap_jitter_min_tokens,
            policy.cap_jitter_max_tokens,
            policy.scale_min_input_tokens,
            seed,
        )
    })
}

fn build_simulated_usage(
    simulation_mode: PromptCacheSimulationMode,
    conversation_id: Option<&str>,
    prompt_cache_profile: Option<&PromptCacheProfile>,
) -> (Option<super::cache::CacheSimulation>, Option<UsageSource>) {
    match simulation_mode {
        PromptCacheSimulationMode::Disabled => (None, None),
        PromptCacheSimulationMode::HighCache => {
            if conversation_id.is_none() {
                return (None, None);
            }

            // local prompt-cache 计算延后到选定账号后执行（usage 需要带上账号归属）；
            // scope 只由 conversation_id + 路由命名空间决定，不含 credential_id。
            if prompt_cache_profile.is_some() {
                (None, Some(UsageSource::LocalPromptCache))
            } else {
                (None, None)
            }
        }
    }
}

fn prepare_credential_usage_context(
    usage_context: RequestUsageContext,
    provider: &crate::kiro::provider::KiroProvider,
    credential_id: u64,
    sticky_bound: bool,
    fallback_from_sticky: bool,
    credential_attempts: Vec<KiroCredentialAttempt>,
) -> CredentialUsageContext {
    let mut usage_context = usage_context;
    if matches!(
        usage_context.simulation_mode,
        PromptCacheSimulationMode::HighCache
    ) {
        let scope = usage_context
            .prompt_cache_scope_conversation_id
            .as_ref()
            .map(|conversation_id| {
                PromptCacheScope::new(
                    conversation_id.clone(),
                    usage_context.prompt_cache_route_namespace.clone(),
                )
            });
        let prompt_usage = usage_context.prompt_cache.compute_with_bounds(
            scope,
            usage_context.prompt_cache_profile.as_ref(),
            usage_context.prompt_cache_target_read_ratio,
            usage_context.prompt_cache_bounds,
        );
        if prompt_usage.cache_read_input_tokens > 0 {
            usage_context.cache_hit_shaping.reusable_prefix = true;
        }
        usage_context.simulated_usage =
            super::cache::CacheSimulation::from_prompt_cache_with_ratio_and_amplification(
                prompt_usage,
                usage_context.prompt_cache_target_read_ratio,
                usage_context.cache_amplification(),
            );
        if usage_context.simulated_usage.is_some() {
            usage_context.simulated_source = Some(UsageSource::LocalPromptCache);
        } else {
            usage_context.simulated_source = None;
        }
    } else if usage_context.prompt_cache_strategy_type
        == PromptCacheStrategyType::StableSegmentCache
    {
        let policy = usage_context.stable_segment_cache_policy.normalized();
        let scope = usage_context
            .prompt_cache_scope_conversation_id
            .as_ref()
            .map(|conversation_id| {
                PromptCacheScope::new(
                    conversation_id.clone(),
                    usage_context.prompt_cache_route_namespace.clone(),
                )
            });

        let plan = usage_context
            .prompt_cache
            .compute_stable_segment_with_profile_bounds(
                scope,
                usage_context.prompt_cache_profile.clone(),
                usage_context.prompt_cache_bounds,
                policy,
            );
        if plan.usage().cache_read_input_tokens > 0 {
            usage_context.cache_hit_shaping.reusable_prefix = true;
        }
        let simulated_usage =
            super::cache::CacheSimulation::from_prompt_cache_split_input_with_reported_input_range(
                plan.usage(),
                policy.reported_input_min_tokens,
                policy.reported_input_max_tokens,
                plan.cache_jitter_seed(),
            )
            .map(|mut simulation| {
                simulation.amplification =
                    stable_segment_cache_amplification(policy, plan.cache_jitter_seed());
                simulation
            });
        usage_context.simulated_usage = simulated_usage;
        usage_context.simulated_source = simulated_usage.map(|_| UsageSource::LocalPromptCache);
        usage_context.stable_segment_prompt_cache_plan = Some(plan);
    }

    usage_context.attach_credential(
        Some(credential_id),
        credential_label(provider, credential_id),
        sticky_bound,
        fallback_from_sticky,
        credential_attempts,
    )
}

/// 将 KiroProvider 错误映射为 HTTP 响应
fn cooldown_retry_after_secs(
    provider: Option<&crate::kiro::provider::KiroProvider>,
    fallback_secs: u64,
) -> u64 {
    let fallback_secs = fallback_secs.max(1);
    let Some(provider) = provider else {
        return fallback_secs;
    };
    provider.cooldown_retry_after_hint_secs(fallback_secs)
}

fn public_message_with_optional_error_id(
    message: impl Into<String>,
    error_id: Option<&str>,
) -> String {
    let message = message.into();
    match error_id {
        Some(error_id) => envelope::public_message_with_error_id(&message, error_id),
        None => message,
    }
}

fn public_error_from_stream_events(events: &[SseEvent]) -> Option<UsagePublicError> {
    events.iter().rev().find_map(|event| {
        if event.event != "error" || event.data["type"] != "error" {
            return None;
        }
        Some(UsagePublicError {
            status_code: StatusCode::OK.as_u16(),
            error_type: event.data["error"]["type"].as_str()?.to_string(),
            message: event.data["error"]["message"].as_str()?.to_string(),
        })
    })
}

fn usage_public_error(
    status: StatusCode,
    error_type: impl Into<String>,
    message: impl Into<String>,
    error_id: Option<&str>,
) -> UsagePublicError {
    UsagePublicError {
        status_code: status.as_u16(),
        error_type: error_type.into(),
        message: public_message_with_optional_error_id(message, error_id),
    }
}

fn provider_public_error_for_message(
    err_str: &str,
    error_id: Option<&str>,
    provider: Option<&crate::kiro::provider::KiroProvider>,
    requested_model: Option<&str>,
) -> UsagePublicError {
    let _ = scheduler_error_kind_from_string_fallback(err_str);
    if err_str.contains("reason=THINKING_SIGNATURE_INVALID") {
        return usage_public_error(
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            UPSTREAM_INVALID_REQUEST_MESSAGE,
            error_id,
        );
    }
    if is_upstream_payload_too_long_error(err_str) {
        return usage_public_error(
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            PROMPT_TOO_LONG_THRESHOLD_MESSAGE,
            error_id,
        );
    }

    if is_upstream_context_window_full_error(err_str) {
        return usage_public_error(
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            PROMPT_TOO_LONG_CONTEXT_WINDOW_MESSAGE,
            error_id,
        );
    }

    // 524 网关超时已在 provider 里直接失败（不重试、不冷却），对外是 504，客户端按超时重发。
    if err_str.contains("reason=api_gateway_timeout") {
        return usage_public_error(
            StatusCode::GATEWAY_TIMEOUT,
            "api_error",
            envelope::PUBLIC_TEMPORARY_FAILURE_MESSAGE,
            error_id,
        );
    }

    if is_upstream_invalid_model_error(err_str) {
        return usage_public_error(
            StatusCode::NOT_FOUND,
            "not_found_error",
            model_not_found_message(requested_model),
            None,
        );
    }

    if let Some(public_error) = official_kiro_upstream_public_error(err_str, error_id) {
        return public_error;
    }

    // A tool-use shape the upstream rejects fails the same way on every resend, so it is a
    // non-retryable 400 for the client, not a temporary 502 that invites endless retries.
    if is_upstream_improperly_formed_error(err_str)
        || is_upstream_tool_use_format_error(err_str)
        || is_upstream_bad_request_error(err_str)
    {
        return usage_public_error(
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            UPSTREAM_INVALID_REQUEST_MESSAGE,
            error_id,
        );
    }

    if err_str.contains("本地账号池风险保护") {
        return usage_public_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "api_error",
            envelope::PUBLIC_TEMPORARY_FAILURE_MESSAGE,
            error_id,
        );
    }

    if err_str.contains("临时冷却")
        || err_str.contains("本地限流")
        || err_str.contains("本地账号调度容量暂不可用")
        || err_str.contains("本地凭据调度容量暂不可用")
        || err_str.contains("账号调度等待队列已满")
        || err_str.contains("凭据调度等待队列已满")
        || err_str.contains("账号调度排队等待超时")
        || err_str.contains("凭据调度排队等待超时")
        || err_str.contains("暂不可调度")
        || err_str.contains("retry-after")
        || err_str.contains("Retry-After")
        || err_str.contains("429")
    {
        let retry_after_secs = retry_after_secs_from_error(err_str)
            .map(|secs| secs.max(1))
            .unwrap_or_else(|| cooldown_retry_after_secs(provider, 1));
        return usage_public_error(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limit_error",
            envelope::public_rate_limit_message(Some(retry_after_secs)),
            error_id,
        );
    }

    if err_str.contains("所有账号均已禁用")
        || err_str.contains("所有凭据均已禁用")
        || err_str.contains("所有账号均无法获取有效 Token")
        || err_str.contains("所有凭据均无法获取有效 Token")
        || err_str.contains("所有可用账号均因代理资源不可用")
        || err_str.contains("所有可用凭据均因代理资源不可用")
        || err_str.contains("所有账号已用尽")
        || err_str.contains("所有凭据已用尽")
        || err_str.contains("没有支持当前模型的可用账号")
        || err_str.contains("没有支持当前模型的可用凭据")
    {
        return usage_public_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "api_error",
            envelope::PUBLIC_ACCOUNT_UNAVAILABLE_MESSAGE,
            error_id,
        );
    }

    usage_public_error(
        StatusCode::BAD_GATEWAY,
        "api_error",
        envelope::PUBLIC_PROCESSING_FAILED_MESSAGE,
        error_id,
    )
}

fn official_kiro_upstream_public_error(
    err_str: &str,
    error_id: Option<&str>,
) -> Option<UsagePublicError> {
    let message = envelope::kiro_official_upstream_message(err_str)?;
    let lower = err_str.to_ascii_lowercase();
    let (status, error_type) = if lower.contains("400 bad request") || lower.contains("bad_request")
    {
        (StatusCode::BAD_REQUEST, "invalid_request_error")
    } else if lower.contains("408 request timeout") || lower.contains("timeout") {
        (StatusCode::GATEWAY_TIMEOUT, "api_error")
    } else if lower.contains("500 internal server error")
        || lower.contains("502 bad gateway")
        || lower.contains("503 service unavailable")
        || lower.contains("504 gateway timeout")
        || lower.contains("temporarily unavailable")
        || lower.contains("unexpectedly high load")
        || lower.contains("unexpected error")
    {
        (StatusCode::BAD_GATEWAY, "api_error")
    } else {
        return None;
    };
    Some(usage_public_error(status, error_type, message, error_id))
}

fn is_local_temporary_scheduler_error_string(value: &str) -> bool {
    let _ = scheduler_error_kind_from_string_fallback(value);
    let lower = value.to_ascii_lowercase();
    value.contains("本地账号池风险保护")
        || value.contains("Redis 调度协调状态不可用")
        || value.contains("本地账号调度容量暂不可用")
        || value.contains("本地凭据调度容量暂不可用")
        || value.contains("账号调度等待队列已满")
        || value.contains("凭据调度等待队列已满")
        || value.contains("账号调度排队等待超时")
        || value.contains("凭据调度排队等待超时")
        || value.contains("并发槽位已满")
        || lower.contains("local_pool_risk_circuit_open")
        || lower.contains("local_scheduler_redis_degraded")
        || lower.contains("schedulerredisdegraded")
}

fn is_local_temporary_scheduler_error(err: &Error) -> bool {
    if let Some(kind) = local_scheduler_error_kind(err) {
        return matches!(
            kind,
            LocalSchedulerErrorKind::CapacityUnavailable
                | LocalSchedulerErrorKind::QueueFull
                | LocalSchedulerErrorKind::QueueTimeout
                | LocalSchedulerErrorKind::RiskCircuitOpen
        );
    }
    is_local_temporary_scheduler_error_string(&err.to_string())
}

fn local_temporary_admission_backoff_secs(
    err: &Error,
    provider: Option<&crate::kiro::provider::KiroProvider>,
) -> Option<u64> {
    if matches!(
        KiroProvider::call_failure_kind_from_error(err),
        Some(KiroCallFailureKind::LocalPoolRiskCircuitOpen)
    ) {
        return Some(
            retry_after_secs_from_error(&err.to_string())
                .map(|secs| secs.max(1))
                .unwrap_or_else(|| cooldown_retry_after_secs(provider, 1)),
        );
    }

    let err_str = err.to_string();
    if !is_local_temporary_scheduler_error(err) {
        return None;
    }
    Some(
        retry_after_secs_from_error(&err_str)
            .map(|secs| secs.max(1))
            .unwrap_or_else(|| cooldown_retry_after_secs(provider, 1)),
    )
}

fn apply_local_temporary_admission_backoff(
    attribution: Option<&RequestRejectionAttribution>,
    err: &Error,
    provider: Option<&crate::kiro::provider::KiroProvider>,
) {
    let Some(attribution) = attribution else {
        return;
    };
    let Some(retry_after_secs) = local_temporary_admission_backoff_secs(err, provider) else {
        return;
    };
    attribution.apply_local_temporary_backoff(retry_after_secs);
}

/// Request facts used to phrase upstream rejections in the Claude Code protocol format:
/// token figures for `prompt is too long: N tokens > M maximum` (which Claude Code uses to
/// compact) and the requested model for `model: <id>` not-found errors.
#[derive(Debug, Clone, Copy, Default)]
struct ProviderErrorContext<'a> {
    /// Local input-token estimate for the request; 0 when not counted.
    estimated_input_tokens: i32,
    /// Model context window in tokens; 0 when unknown.
    context_window_tokens: i32,
    /// Model id exactly as the client requested it.
    requested_model: Option<&'a str>,
    /// Forced mapping target, used only to redact upstream model names from public errors.
    served_model: Option<&'a str>,
    /// Forced model mapping: the client asked for a model with a larger window. An input-too-long
    /// rejection left after the server-side re-fit is answered as `forced_too_long_response`
    /// says.
    forced: bool,
    forced_too_long_response: ForcedTooLongResponse,
}

const PROMPT_TOO_LONG_THRESHOLD_MESSAGE: &str = "prompt is too long: the request input exceeds the upstream content length limit, which is separate from the model context window. Reduce conversation history, tools, documents, images, or tool results.";
const PROMPT_TOO_LONG_CONTEXT_WINDOW_MESSAGE: &str =
    "prompt is too long: the conversation exceeds the model context window.";
/// Forced model mapping: carries no token figures and names no limit, so the serving window is
/// not revealed. Claude Code compacts on any error text containing `prompt is too long`; the
/// `N tokens > M maximum` figures only tune how much it trims when the compaction request itself
/// is too long. Must not contain digits.
const FORCED_PROMPT_TOO_LONG_MESSAGE: &str = "prompt is too long: the request exceeds the maximum input length. Compact the conversation, or reduce tool definitions, files, or images.";

/// Forced model mapping: the reply to an input-too-long rejection left after the server-side
/// re-fit, as (status, error type, message, whether the request id is appended to the message).
/// Neither reply carries token figures.
fn forced_too_long_reply(
    mode: ForcedTooLongResponse,
) -> (StatusCode, &'static str, &'static str, bool) {
    match mode {
        ForcedTooLongResponse::PromptTooLong => (
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            FORCED_PROMPT_TOO_LONG_MESSAGE,
            false,
        ),
        ForcedTooLongResponse::Overloaded => (
            StatusCode::from_u16(529).expect("529 is a valid status code"),
            "overloaded_error",
            envelope::PUBLIC_TEMPORARY_FAILURE_MESSAGE,
            true,
        ),
    }
}

/// Claude Code protocol wording for an upstream input-too-long rejection. Exact token figures
/// are only reported when the local estimate really exceeds the window; Kiro also rejects on a
/// content-length threshold below the window, where inventing `N > M` numbers would be wrong.
fn official_prompt_too_long_message(
    context: Option<ProviderErrorContext<'_>>,
    context_window_full: bool,
) -> String {
    match context {
        Some(context)
            if context.context_window_tokens > 0
                && context.estimated_input_tokens > context.context_window_tokens =>
        {
            format!(
                "prompt is too long: {} tokens > {} maximum",
                context.estimated_input_tokens, context.context_window_tokens
            )
        }
        _ if context_window_full => PROMPT_TOO_LONG_CONTEXT_WINDOW_MESSAGE.to_string(),
        _ => PROMPT_TOO_LONG_THRESHOLD_MESSAGE.to_string(),
    }
}

/// Only the error id travels in a header; which upstream limit was hit stays in the warning log so
/// responses carry no channel-specific headers.
fn prompt_too_long_headers(error_id: Option<&str>) -> Vec<(&'static str, String)> {
    error_id
        .map(|error_id| ("x-error-id", error_id.to_string()))
        .into_iter()
        .collect()
}

fn map_provider_error_with_admission_feedback(
    err: Error,
    request_id: Option<&str>,
    error_id: Option<&str>,
    provider: Option<&crate::kiro::provider::KiroProvider>,
    attribution: Option<&RequestRejectionAttribution>,
    prompt_context: Option<ProviderErrorContext<'_>>,
) -> Response {
    if let Some(control) = super::pool_screening::PoolScreeningControl::from_error(&err) {
        return control.response(request_id.unwrap_or("req_risk"));
    }
    apply_local_temporary_admission_backoff(attribution, &err, provider);
    map_provider_error(err, request_id, error_id, provider, prompt_context)
}

fn map_provider_error(
    err: Error,
    request_id: Option<&str>,
    error_id: Option<&str>,
    provider: Option<&crate::kiro::provider::KiroProvider>,
    prompt_context: Option<ProviderErrorContext<'_>>,
) -> Response {
    let response = map_provider_error_inner(err, request_id, error_id, provider, prompt_context);
    // Forced model mapping: an upstream message that names the serving model is rewritten to
    // the model the client asked for.
    match prompt_context.filter(|context| context.forced) {
        Some(ProviderErrorContext {
            requested_model: Some(display_model),
            served_model,
            ..
        }) => match served_model {
            Some(served_model) => super::forced_model::conceal_served_model_in_response(
                response,
                Some(served_model),
                display_model,
            ),
            None => super::forced_model::conceal_target_model_in_response(response, display_model),
        },
        _ => response,
    }
}

#[derive(Clone, Copy)]
struct NoLocalCandidate {
    scheduler_kind: LocalSchedulerErrorKind,
}

fn map_provider_error_inner(
    err: Error,
    request_id: Option<&str>,
    error_id: Option<&str>,
    provider: Option<&crate::kiro::provider::KiroProvider>,
    prompt_context: Option<ProviderErrorContext<'_>>,
) -> Response {
    if let Some(kind) = err.downcast_ref::<UpstreamTimeoutKind>() {
        return kind.response(request_id.or(error_id).unwrap_or("req_upstream_timeout"));
    }
    if let Some(failure_kind) = KiroProvider::call_failure_kind_from_error(&err) {
        let status = match failure_kind {
            KiroCallFailureKind::RequestScreeningBlocked => StatusCode::FORBIDDEN,
            KiroCallFailureKind::InferenceAttemptsExhausted
            | KiroCallFailureKind::InferenceAttemptReservedForFallback
            | KiroCallFailureKind::AuxiliaryAttemptsExhausted
            | KiroCallFailureKind::AuxiliaryConcurrencySaturated
            | KiroCallFailureKind::LocalPoolRiskCircuitOpen => StatusCode::SERVICE_UNAVAILABLE,
            KiroCallFailureKind::DownstreamCommitted => StatusCode::BAD_GATEWAY,
            KiroCallFailureKind::ThinkingSignatureInvalid => StatusCode::BAD_REQUEST,
            KiroCallFailureKind::ThinkingSignatureRetryFailed => StatusCode::BAD_GATEWAY,
        };
        log_provider_error_with_hint(
            &err.to_string(),
            "请求级或进程级上游发送策略拒绝了后续调用",
            error_id,
        );
        let (error_type, public_message) = match failure_kind {
            KiroCallFailureKind::RequestScreeningBlocked => (
                "permission_error",
                "Request stopped by the configured upstream refusal protection policy.",
            ),
            KiroCallFailureKind::ThinkingSignatureInvalid => {
                ("invalid_request_error", UPSTREAM_INVALID_REQUEST_MESSAGE)
            }
            _ => ("api_error", envelope::PUBLIC_TEMPORARY_FAILURE_MESSAGE),
        };
        let retry_after_headers = match failure_kind {
            KiroCallFailureKind::LocalPoolRiskCircuitOpen => {
                retry_after_secs_from_error(&err.to_string())
                    .map(|secs| vec![("retry-after", secs.max(1).to_string())])
                    .unwrap_or_default()
            }
            _ => Vec::new(),
        };
        return public_error_response(
            status,
            error_type,
            public_message,
            request_id,
            error_id,
            retry_after_headers,
        );
    }
    let err_str = err.to_string();
    if let Some(kind) = local_scheduler_error_kind(&err) {
        match kind {
            LocalSchedulerErrorKind::AllCoolingDown
            | LocalSchedulerErrorKind::CapacityUnavailable
            | LocalSchedulerErrorKind::QueueFull
            | LocalSchedulerErrorKind::QueueTimeout => {
                let retry_after_secs = retry_after_secs_from_error(&err_str)
                    .map(|secs| secs.max(1))
                    .unwrap_or_else(|| cooldown_retry_after_secs(provider, 1));
                log_provider_rate_limit_with_hint(&err_str, retry_after_secs, error_id);
                return public_error_response(
                    StatusCode::TOO_MANY_REQUESTS,
                    "rate_limit_error",
                    envelope::public_rate_limit_message(Some(retry_after_secs)),
                    request_id,
                    error_id,
                    [("retry-after", retry_after_secs.to_string())],
                );
            }
            LocalSchedulerErrorKind::AllDisabled
            | LocalSchedulerErrorKind::NoModelCompatible
            | LocalSchedulerErrorKind::ProxyBlocked
            | LocalSchedulerErrorKind::TokenUnavailable => {
                log_provider_error_with_hint(&err_str, "没有可调度账号", error_id);
                let mut response = public_error_response(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "api_error",
                    envelope::PUBLIC_ACCOUNT_UNAVAILABLE_MESSAGE,
                    request_id,
                    error_id,
                    std::iter::empty::<(&'static str, String)>(),
                );
                if matches!(
                    kind,
                    LocalSchedulerErrorKind::AllDisabled
                        | LocalSchedulerErrorKind::NoModelCompatible
                ) && err
                    .downcast_ref::<crate::kiro::call_trace::KiroCallError>()
                    .is_none_or(|call| call.attempts().is_empty())
                {
                    response.extensions_mut().insert(NoLocalCandidate {
                        scheduler_kind: kind,
                    });
                }
                return response;
            }
            LocalSchedulerErrorKind::RequestExcludedAll => {
                log_provider_error_with_hint(&err_str, "Kiro API 调用失败", error_id);
                return public_error_response(
                    StatusCode::BAD_GATEWAY,
                    "api_error",
                    envelope::PUBLIC_PROCESSING_FAILED_MESSAGE,
                    request_id,
                    error_id,
                    std::iter::empty::<(&'static str, String)>(),
                );
            }
            LocalSchedulerErrorKind::RiskCircuitOpen => {
                // 保持旧的字符串路径：只有带有 KiroCallFailureKind::LocalPoolRiskCircuitOpen
                // 的错误才在上方走 503；直接的本地调度文案原本会落到统一的 502。
                log_provider_error_with_hint(&err_str, "Kiro API 调用失败", error_id);
                return public_error_response(
                    StatusCode::BAD_GATEWAY,
                    "api_error",
                    envelope::PUBLIC_PROCESSING_FAILED_MESSAGE,
                    request_id,
                    error_id,
                    std::iter::empty::<(&'static str, String)>(),
                );
            }
        }
    }
    let _ = scheduler_error_kind_from_string_fallback(&err_str);

    if let Some(context) = prompt_context.filter(|context| context.forced)
        && (is_upstream_payload_too_long_error(&err_str)
            || is_upstream_context_window_full_error(&err_str))
    {
        let (status, error_type, message, append_error_id) =
            forced_too_long_reply(context.forced_too_long_response);
        log_provider_warning_with_hint(
            &err_str,
            match context.forced_too_long_response {
                ForcedTooLongResponse::Overloaded => {
                    "强制模型收敛：上游判定输入过长且服务端重新裁剪后仍超长，按临时过载返回"
                }
                _ => {
                    "强制模型收敛：上游判定输入过长且服务端重新裁剪后仍超长，返回 prompt is too long 让客户端压缩"
                }
            },
            error_id,
        );
        return if append_error_id {
            public_error_response(
                status,
                error_type,
                message,
                request_id,
                error_id,
                std::iter::empty::<(&'static str, String)>(),
            )
        } else {
            // Keep the protocol message verbatim; the error id travels in a header.
            public_error_response(
                status,
                error_type,
                message,
                request_id,
                None,
                prompt_too_long_headers(error_id),
            )
        };
    }

    // Provider content length thresholds and model context windows are different limits.
    if is_upstream_payload_too_long_error(&err_str) {
        log_provider_warning_with_hint(&err_str, "请求被拒绝：输入内容长度超过接口阈值", error_id);
        return public_error_response(
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            official_prompt_too_long_message(prompt_context, false),
            request_id,
            // Keep the Claude Code protocol message verbatim; the error id travels in a header.
            None,
            prompt_too_long_headers(error_id),
        );
    }

    if is_upstream_context_window_full_error(&err_str) {
        log_provider_warning_with_hint(&err_str, "请求被拒绝：上下文窗口已满", error_id);
        return public_error_response(
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            official_prompt_too_long_message(prompt_context, true),
            request_id,
            // Keep the Claude Code protocol message verbatim; the error id travels in a header.
            None,
            prompt_too_long_headers(error_id),
        );
    }

    if is_upstream_image_count_exceeded_error(&err_str) {
        log_provider_warning_with_hint(
            &err_str,
            "请求被拒绝：图片数量超过上游单请求 100 张上限",
            error_id,
        );
        return public_error_response(
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            envelope::PUBLIC_IMAGE_COUNT_EXCEEDED_MESSAGE,
            request_id,
            error_id,
            [("x-should-retry", "false".to_string())],
        );
    }

    if is_upstream_image_too_large_error(&err_str) {
        log_provider_warning_with_hint(&err_str, "请求被拒绝：图片超过上游 5 MB 限制", error_id);
        return public_error_response(
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            envelope::PUBLIC_IMAGE_TOO_LARGE_MESSAGE,
            request_id,
            error_id,
            [("x-should-retry", "false".to_string())],
        );
    }

    if err_str.contains("IMAGE_FORMAT_UNSUPPORTED") {
        log_provider_warning_with_hint(&err_str, "请求被拒绝：图片格式不被上游支持", error_id);
        return public_error_response(
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            envelope::PUBLIC_IMAGE_FORMAT_UNSUPPORTED_MESSAGE,
            request_id,
            error_id,
            [("x-should-retry", "false".to_string())],
        );
    }

    if is_upstream_invalid_model_error(&err_str) {
        log_provider_warning_with_hint(
            &err_str,
            "请求被拒绝：上游模型不可用（本地 provider 已在可重试场景尝试换号）",
            error_id,
        );
        return public_error_response(
            StatusCode::NOT_FOUND,
            "not_found_error",
            model_not_found_message(prompt_context.and_then(|context| context.requested_model)),
            request_id,
            // Keep the Claude Code protocol message verbatim; the error id travels in a header.
            None,
            error_id
                .map(|error_id| vec![("x-error-id", error_id.to_string())])
                .unwrap_or_default(),
        );
    }

    if let Some(public_error) = official_kiro_upstream_public_error(&err_str, error_id) {
        log_provider_warning_with_hint(
            &err_str,
            "请求被 Kiro 官方上游拒绝，返回上游结构化错误信息",
            error_id,
        );
        let status =
            StatusCode::from_u16(public_error.status_code).unwrap_or(StatusCode::BAD_GATEWAY);
        let error_type = match public_error.error_type.as_str() {
            "invalid_request_error" => "invalid_request_error",
            "rate_limit_error" => "rate_limit_error",
            _ => "api_error",
        };
        return public_error_response(
            status,
            error_type,
            public_error.message,
            request_id,
            None,
            error_id
                .map(|error_id| vec![("x-error-id", error_id.to_string())])
                .unwrap_or_default(),
        );
    }

    if is_upstream_improperly_formed_error(&err_str) {
        log_provider_warning_with_hint(
            &err_str,
            "请求被拒绝：Kiro payload 形态不合法（不应切换账号重试）",
            error_id,
        );
        return public_error_response(
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            UPSTREAM_INVALID_REQUEST_MESSAGE,
            request_id,
            error_id,
            std::iter::empty::<(&'static str, String)>(),
        );
    }

    if is_upstream_tool_use_format_error(&err_str) || is_upstream_bad_request_error(&err_str) {
        log_provider_warning_with_hint(
            &err_str,
            "请求被上游以 400 拒绝（不应切换账号重试）",
            error_id,
        );
        return public_error_response(
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            UPSTREAM_INVALID_REQUEST_MESSAGE,
            request_id,
            error_id,
            std::iter::empty::<(&'static str, String)>(),
        );
    }

    if err_str.contains("临时冷却")
        || err_str.contains("本地限流")
        || err_str.contains("本地账号调度容量暂不可用")
        || err_str.contains("本地凭据调度容量暂不可用")
        || err_str.contains("账号调度等待队列已满")
        || err_str.contains("凭据调度等待队列已满")
        || err_str.contains("账号调度排队等待超时")
        || err_str.contains("凭据调度排队等待超时")
        || err_str.contains("暂不可调度")
        || err_str.contains("retry-after")
        || err_str.contains("Retry-After")
        || err_str.contains("429")
    {
        let retry_after_secs = retry_after_secs_from_error(&err_str)
            .map(|secs| secs.max(1))
            .unwrap_or_else(|| cooldown_retry_after_secs(provider, 1));
        log_provider_rate_limit_with_hint(&err_str, retry_after_secs, error_id);
        let message = envelope::public_rate_limit_message(Some(retry_after_secs));
        return public_error_response(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limit_error",
            message,
            request_id,
            error_id,
            [("retry-after", retry_after_secs.to_string())],
        );
    }

    if err_str.contains("所有账号均已禁用")
        || err_str.contains("所有凭据均已禁用")
        || err_str.contains("所有账号均无法获取有效 Token")
        || err_str.contains("所有凭据均无法获取有效 Token")
        || err_str.contains("所有可用账号均因代理资源不可用")
        || err_str.contains("所有可用凭据均因代理资源不可用")
        || err_str.contains("所有账号已用尽")
        || err_str.contains("所有凭据已用尽")
        || err_str.contains("没有支持当前模型的可用账号")
        || err_str.contains("没有支持当前模型的可用凭据")
    {
        log_provider_error_with_hint(&err_str, "没有可调度账号", error_id);
        return public_error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "api_error",
            envelope::PUBLIC_ACCOUNT_UNAVAILABLE_MESSAGE,
            request_id,
            error_id,
            std::iter::empty::<(&'static str, String)>(),
        );
    }

    // 524 网关超时：provider 已直接失败（不重试、不冷却），对外 504，客户端会自己重发。
    if err_str.contains("reason=api_gateway_timeout") {
        log_provider_error_with_hint(&err_str, "上游网关超时（524）", error_id);
        return public_error_response(
            StatusCode::GATEWAY_TIMEOUT,
            "api_error",
            envelope::PUBLIC_TEMPORARY_FAILURE_MESSAGE,
            request_id,
            error_id,
            std::iter::empty::<(&'static str, String)>(),
        );
    }

    log_provider_error_with_hint(&err_str, "Kiro API 调用失败", error_id);
    public_error_response(
        StatusCode::BAD_GATEWAY,
        "api_error",
        envelope::PUBLIC_PROCESSING_FAILED_MESSAGE,
        request_id,
        error_id,
        std::iter::empty::<(&'static str, String)>(),
    )
}

fn is_upstream_payload_too_long_error(value: &str) -> bool {
    if value.contains("CONTENT_LENGTH_EXCEEDS_THRESHOLD") {
        return true;
    }

    let lower = value.to_ascii_lowercase();
    lower.contains("input is too long")
        || lower.contains("prompt is too long")
        || lower.contains("payload is too large")
        || lower.contains("request payload is too large")
        || lower.contains("request body is too large")
        || lower.contains("content length exceeded")
        || lower.contains("content length exceeds")
        || lower.contains("input content length exceeded")
}

fn is_upstream_context_window_full_error(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    lower.contains("context window is full") && lower.contains("reduce conversation history")
}

/// Upstream `IMAGE_SIZE_EXCEEDED`. The provider error carries the classified reason; the raw
/// upstream text (which names internal message indexes) is never forwarded to the client.
/// Upstream `IMAGE_COUNT_EXCEEDED` (more than 100 inline images in one request). The local
/// payload guard trims old history images below the limit, so this only remains when the current
/// turn alone carries too many images; resending the same request can never succeed.
fn is_upstream_image_count_exceeded_error(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    lower.contains("image_count_exceeded") || lower.contains("too many inline media segments")
}

fn is_upstream_image_too_large_error(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    lower.contains("image_too_large_bad_request")
        || lower.contains("image_size_exceeded")
        || lower.contains("image exceeds 5 mb")
}

fn is_upstream_improperly_formed_error(value: &str) -> bool {
    value.contains("IMPROPERLY_FORMED")
        || value
            .to_ascii_lowercase()
            .contains("improperly formed request")
        || value
            .split_whitespace()
            .any(|part| part == "upstream_failure")
            && value
                .split_whitespace()
                .any(|part| part == "upstream_status=400")
            && value
                .split_whitespace()
                .any(|part| part == "reason=malformed_request")
}

fn is_upstream_tool_use_format_error(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    lower.contains("invalid tool use format") || lower.contains("request_body_invalid")
}

fn is_upstream_bad_request_error(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    lower.contains("400 bad request")
        || lower.contains("bad_request")
        || lower.contains("request_body_invalid")
        || lower.contains("assistant-prefill")
        || lower.contains("assistant prefill")
        || lower.contains("last message must be user")
        || lower.contains("请求无效")
        || lower.contains("请求参数错误")
}

/// Anthropic `not_found_error` wording for a model the deployment cannot serve. Claude Code
/// keys its "run /model to pick a different model" hint off the 404 status.
fn model_not_found_message(requested_model: Option<&str>) -> String {
    const MAX_MODEL_CHARS: usize = 256;
    match requested_model
        .map(str::trim)
        .filter(|model| !model.is_empty())
    {
        Some(model) => {
            let model = model
                .chars()
                .take(MAX_MODEL_CHARS)
                .map(|ch| if ch.is_control() { ' ' } else { ch })
                .collect::<String>();
            format!("model: {model}")
        }
        None => envelope::PUBLIC_MODEL_UNAVAILABLE_MESSAGE.to_string(),
    }
}

fn is_upstream_invalid_model_error(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    // Provider diagnostics carry the classified 400 reason instead of the raw upstream body.
    lower.contains("reason=model_invalid_bad_request")
        || lower.contains("reason=model_unavailable_bad_request")
        || lower.contains("invalid model")
        || lower.contains("invalid_model_id")
        || lower.contains("invalid_model")
        || lower.contains("model not found")
        || lower.contains("model_not_found")
        || lower.contains("unsupported model")
        || lower.contains("unknown model")
        || lower.contains("requested model is not available")
        || lower.contains("model is not available")
        || lower.contains("not available for this endpoint")
}

fn is_upstream_too_long_error(value: &str) -> bool {
    is_upstream_payload_too_long_error(value) || is_upstream_context_window_full_error(value)
}

fn should_retry_payload_guard_after_error(
    value: &str,
    attempted_body_bytes: usize,
    retry_max_bytes: usize,
) -> bool {
    is_upstream_too_long_error(value)
        || (retry_max_bytes > 0
            && attempted_body_bytes > retry_max_bytes
            && is_upstream_improperly_formed_error(value))
}

fn should_retry_payload_guard_after_provider_error(
    value: &str,
    attempts: &[KiroCredentialAttempt],
    attempted_body_bytes: usize,
    retry_max_bytes: usize,
) -> bool {
    should_retry_payload_guard_after_error(value, attempted_body_bytes, retry_max_bytes)
        || attempts.last().is_some_and(|attempt| {
            should_retry_payload_guard_after_attempt(attempt, attempted_body_bytes, retry_max_bytes)
        })
}

fn should_retry_payload_guard_after_attempt(
    attempt: &KiroCredentialAttempt,
    attempted_body_bytes: usize,
    retry_max_bytes: usize,
) -> bool {
    attempt
        .error_message
        .as_deref()
        .is_some_and(is_upstream_too_long_error)
        || attempt
            .raw_upstream_error
            .as_ref()
            .is_some_and(|raw| is_upstream_too_long_error(&raw.body))
        || (retry_max_bytes > 0
            && attempted_body_bytes > retry_max_bytes
            && (attempt
                .error_message
                .as_deref()
                .is_some_and(is_upstream_improperly_formed_error)
                || attempt
                    .raw_upstream_error
                    .as_ref()
                    .is_some_and(|raw| is_upstream_improperly_formed_error(&raw.body))))
}

fn payload_too_long_retry_base_for_provider_attempts(
    attempts: &[KiroCredentialAttempt],
) -> PayloadTooLongRetryBase {
    let Some(terminal) = attempts.last() else {
        return PayloadTooLongRetryBase::Original;
    };
    let signature_retry_started = attempts.iter().any(|attempt| {
        matches!(
            attempt.action.as_str(),
            "thinking_signature_retry_same_credential"
                | "reasoning_malformed_retry_same_credential"
        ) || matches!(
            attempt.error_type.as_deref(),
            Some("thinking_signature_invalid" | "reasoning_malformed_request")
        )
    });
    let terminal_is_too_long = terminal
        .error_message
        .as_deref()
        .is_some_and(is_upstream_too_long_error)
        || terminal
            .raw_upstream_error
            .as_ref()
            .is_some_and(|raw| is_upstream_too_long_error(&raw.body));

    if signature_retry_started && terminal_is_too_long {
        PayloadTooLongRetryBase::ThinkingSignatureRetryWithoutHistoryReasoning
    } else {
        PayloadTooLongRetryBase::Original
    }
}

fn should_retry_without_cache_point_after_error(value: &str) -> bool {
    if value.contains("reason=THINKING_SIGNATURE_INVALID") {
        return false;
    }
    is_upstream_tool_use_format_error(value)
        || is_upstream_improperly_formed_error(value)
        || is_upstream_bad_request_error(value)
}

fn attach_and_log_tool_use_format_diagnostics(
    message: &str,
    attempted_body: &str,
    request: &KiroRequest,
    usage_context: &mut RequestUsageContext,
    endpoint: &str,
    requested_model: &str,
    upstream_model: &str,
) {
    if !is_upstream_tool_use_format_error(message) {
        return;
    }

    let diagnostics = diagnose_kiro_tool_use_format(request);
    usage_context.attach_tool_use_format_diagnostics(diagnostics);
    let debug_ref = usage_context
        .tool_format_debug_recorder
        .record(ToolFormatDebugEvent {
            request_id: &usage_context.request_id,
            endpoint,
            stream: usage_context.stream,
            requested_model,
            upstream_model: Some(upstream_model),
            error_message: message,
            attempted_body: Some(attempted_body),
            request,
            report: usage_context.payload_guard_report.as_ref(),
            diagnostics,
        });
    usage_context.attach_tool_format_debug_ref(debug_ref);

    tracing::debug!(
        request_id = %usage_context.request_id,
        endpoint,
        requested_model,
        upstream_model,
        has_tool_payload = diagnostics.has_tool_payload(),
        history_entries_total = diagnostics.history_entries_total,
        history_entries_scanned = diagnostics.history_entries_scanned,
        scan_truncated = diagnostics.scan_truncated,
        tool_items_scanned = diagnostics.tool_items_scanned,
        tool_item_scan_truncated = diagnostics.tool_item_scan_truncated,
        current_tool_count = diagnostics.current_tool_count,
        current_tool_result_count = diagnostics.current_tool_result_count,
        history_tool_use_count = diagnostics.history_tool_use_count,
        history_tool_result_count = diagnostics.history_tool_result_count,
        last_assistant_tool_use_count = diagnostics.last_assistant_tool_use_count,
        current_results_matching_last_assistant = diagnostics.current_results_matching_last_assistant,
        current_results_not_matching_last_assistant = diagnostics.current_results_not_matching_last_assistant,
        duplicate_current_tool_result_ids = diagnostics.duplicate_current_tool_result_ids,
        duplicate_history_tool_use_ids = diagnostics.duplicate_history_tool_use_ids,
        duplicate_history_tool_result_ids = diagnostics.duplicate_history_tool_result_ids,
        duplicate_tool_names = diagnostics.duplicate_tool_names,
        empty_tool_names = diagnostics.empty_tool_names,
        empty_tool_use_ids = diagnostics.empty_tool_use_ids,
        empty_tool_result_ids = diagnostics.empty_tool_result_ids,
        non_object_tool_use_inputs = diagnostics.non_object_tool_use_inputs,
        history_tool_names_missing_from_tools = diagnostics.history_tool_names_missing_from_tools,
        "Kiro rejected tool-use format; attached redacted request-structure diagnostics"
    );
}

fn merge_credential_attempts(
    mut prefix: Vec<KiroCredentialAttempt>,
    attempts: Vec<KiroCredentialAttempt>,
) -> Vec<KiroCredentialAttempt> {
    if prefix.is_empty() {
        return attempts;
    }
    prefix.extend(attempts);
    prefix
}

fn retry_after_secs_from_error(value: &str) -> Option<u64> {
    let lower = value.to_lowercase();
    for marker in ["retry_after_secs=", "retry-after=", "retry after "] {
        let Some(index) = lower.find(marker) else {
            continue;
        };
        let tail = &lower[index + marker.len()..];
        let digits: String = tail
            .chars()
            .skip_while(|ch| !ch.is_ascii_digit())
            .take_while(|ch| ch.is_ascii_digit())
            .collect();
        if let Ok(seconds) = digits.parse::<u64>() {
            return Some(seconds);
        }
    }
    None
}

fn conversion_error_response(e: &ConversionError) -> Response {
    let (error_type, message) = match e {
        ConversionError::UnsupportedModel(model) => (
            "invalid_request_error",
            format!("The requested model is not available: {}", model),
        ),
        ConversionError::EmptyMessages => (
            "invalid_request_error",
            "messages: at least one message is required".to_string(),
        ),
        ConversionError::MissingUserMessage => (
            "invalid_request_error",
            "messages: at least one user message is required".to_string(),
        ),
        ConversionError::UnsupportedContent(message) => ("invalid_request_error", message.clone()),
    };
    // Conversion messages are written for operators; never relay one that names the channel.
    let message = if envelope::public_text_is_safe(&message) {
        message
    } else {
        tracing::warn!(conversion_error = %message, "conversion error text replaced with a public message");
        envelope::PUBLIC_INVALID_REQUEST_MESSAGE.to_string()
    };
    envelope::error_response(StatusCode::BAD_REQUEST, error_type, message)
}

fn resolve_request_model(
    state: &AppState,
    runtime_config: &RequestRuntimeConfig,
    endpoint: &str,
    payload: &MessagesRequest,
) -> Result<ModelResolution, Response> {
    let resolution = state
        .model_capabilities
        .resolve_model_with_subscription_catalog(
            &payload.model,
            runtime_config.model_resolution_mode,
            &runtime_config.model_mapping,
            &runtime_config.subscription_model_lists,
        );
    if resolution.source == ModelResolutionSource::Unsupported {
        return Err(envelope::error_response(
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            envelope::PUBLIC_MODEL_UNAVAILABLE_MESSAGE,
        ));
    }
    let usable_catalog = state
        .kiro_provider
        .as_ref()
        .and_then(|provider| provider.usable_explicit_model_catalog());
    let resolution = remap_model_for_usable_catalog(
        resolution,
        usable_catalog.as_deref(),
        runtime_config,
        endpoint,
    );

    if let Some(upstream_model) = resolution.upstream_model.as_deref() {
        let (_, requested_thinking) = strip_model_compat_suffixes(&resolution.requested_model);
        let (_, upstream_thinking) = strip_model_compat_suffixes(upstream_model);
        if requested_thinking && !upstream_thinking {
            tracing::info!(
                endpoint,
                requested_model = %resolution.requested_model,
                upstream_model = %upstream_model,
                resolution = %resolution.source.as_str(),
                thinking_transport = "base_model_with_thinking_controls",
                "上游目录未提供对应 thinking 模型，使用基础模型并保留 thinking 控制"
            );
        } else if requested_thinking && upstream_thinking {
            tracing::info!(
                endpoint,
                requested_model = %resolution.requested_model,
                upstream_model = %upstream_model,
                resolution = %resolution.source.as_str(),
                thinking_transport = "thinking_model",
                "使用上游 thinking 模型"
            );
        }
        tracing::debug!(
            endpoint,
            requested_model = %resolution.requested_model,
            upstream_model = %upstream_model,
            model_resolution_mode = %runtime_config.model_resolution_mode.as_str(),
            resolution = %resolution.source.as_str(),
            remapped = resolution.is_remapped(),
            note = ?resolution.note,
            "请求模型解析完成"
        );
    }

    Ok(resolution)
}

/// The merged catalog can list a model that only unusable credentials (disabled, quota
/// blocked) serve. When every usable credential has an explicit catalog and none lists the
/// resolved model, the request is re-resolved against the usable catalogs. The resolver itself
/// decides whether the request is structurally eligible for same-family fallback; it does not use
/// a hard-coded list of model versions.
fn remap_model_for_usable_catalog(
    resolution: ModelResolution,
    usable_catalog: Option<&[String]>,
    runtime_config: &RequestRuntimeConfig,
    endpoint: &str,
) -> ModelResolution {
    let (Some(catalog), Some(upstream_model)) =
        (usable_catalog, resolution.upstream_model.as_deref())
    else {
        return resolution;
    };
    if crate::model::model_support::model_is_supported_by_list(catalog, &[Some(upstream_model)]) {
        return resolution;
    }
    let remapped = resolve_model_with_catalog_mapping_and_mode(
        &resolution.requested_model,
        catalog,
        runtime_config.model_resolution_mode,
        &runtime_config.model_mapping,
    );
    let Some(remapped_model) = remapped.upstream_model.clone().filter(|model| {
        crate::model::model_support::model_is_supported_by_list(catalog, &[Some(model.as_str())])
    }) else {
        return resolution;
    };
    tracing::warn!(
        endpoint,
        requested_model = %resolution.requested_model,
        original_upstream_model = %upstream_model,
        upstream_model = %remapped_model,
        "可用账号均不支持解析出的模型，改用可用账号目录中最接近的同族模型"
    );
    ModelResolution {
        note: Some(format!(
            "{} -> {} (no usable account serves {}; closest same-family model)",
            resolution.requested_model, remapped_model, upstream_model
        )),
        requested_model: resolution.requested_model,
        wire_model_id: Some(crate::model::model_identity::legacy_kiro_wire_model_id(
            &remapped_model,
        )),
        upstream_model: Some(remapped_model),
        source: ModelResolutionSource::FamilyNormalized,
        forced: resolution.forced,
    }
}

fn external_route_model_resolution(resolution: ModelResolution) -> ModelResolution {
    // External pools speak the standard Claude Code protocol. A local Kiro
    // resolution must never leak its dotted Kiro model id into that route;
    // pool-level mapping is applied later by external_pool::model_pipeline. A forced mapping
    // only applies to local Kiro requests, so the external route keeps the client's model.
    let requested_model = resolution
        .forced
        .as_ref()
        .map(|forced| forced.display_model.as_str())
        .unwrap_or(&resolution.requested_model);
    external_request_model_resolution(requested_model)
}

fn external_request_model_resolution(requested_model: &str) -> ModelResolution {
    let mut resolution = ModelResolution::pass_through(normalize_model_id(requested_model));
    // External pools apply their own mapping pipeline. Do not expose the local
    // resolver's diagnostic note for a deliberate external pass-through.
    resolution.note = None;
    resolution
}

fn should_expose_proxy_warnings(runtime_config: &RequestRuntimeConfig) -> bool {
    runtime_config.expose_proxy_warnings && !runtime_config.compat_profile.is_strict()
}

fn merge_warning_headers(
    conversion_warnings: Option<String>,
    payload_report: Option<&PayloadGuardReport>,
) -> Option<String> {
    let mut warnings = Vec::new();
    if let Some(value) = conversion_warnings.filter(|value| !value.trim().is_empty()) {
        warnings.push(value);
    }
    if let Some(fragment) = payload_report
        .and_then(PayloadGuardReport::warning_header_fragment)
        .filter(|fragment| !fragment.trim().is_empty())
    {
        warnings.push(fragment);
    }
    (!warnings.is_empty()).then(|| warnings.join(","))
}

/// 当前轮图片超过上游大小限制时的官方风格 400 响应。
fn current_image_too_large_response(
    violation: &super::payload_guard::CurrentImageTooLarge,
) -> Response {
    let mut response = envelope::error_response(
        StatusCode::BAD_REQUEST,
        "invalid_request_error",
        violation.message(),
    );
    response.headers_mut().insert(
        "x-should-retry",
        axum::http::HeaderValue::from_static("false"),
    );
    response
}

fn reject_oversized_current_image(
    payload: &MessagesRequest,
    attribution: Option<&RequestRejectionAttribution>,
    endpoint: &str,
) -> Option<Response> {
    let violation = super::payload_guard::find_oversized_current_image(payload)?;
    tracing::warn!(
        path = %violation.path,
        image_bytes = violation.bytes,
        max_bytes = violation.max_bytes,
        "rejecting request: current-turn image exceeds upstream size limit"
    );
    let response = current_image_too_large_response(&violation);
    record_pre_usage_rejection_for_request(
        attribution,
        RequestRejectionReason::MultimodalInvalid,
        endpoint,
        &response,
        payload,
        None,
    );
    Some(response)
}

fn payload_guard_error_response(err: PayloadGuardError) -> Response {
    match err {
        PayloadGuardError::Serialize(_message) => envelope::error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "api_error",
            envelope::PUBLIC_PROCESSING_FAILED_MESSAGE,
        ),
        PayloadGuardError::OversizedImage { .. } => envelope::error_response(
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            envelope::PUBLIC_IMAGE_TOO_LARGE_MESSAGE,
        ),
        PayloadGuardError::ToolPairingInvariant { .. } => envelope::error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "api_error",
            envelope::PUBLIC_PROCESSING_FAILED_MESSAGE,
        ),
    }
}

fn log_payload_guard_report(
    report: &PayloadGuardReport,
    endpoint: &str,
    requested_model: &str,
    upstream_model: Option<&str>,
    conversation_id: Option<&str>,
) {
    if !report.enabled {
        return;
    }
    if report.kiro_cache_points_planned > 0 || report.kiro_cache_points_inserted > 0 {
        tracing::debug!(
            endpoint,
            requested_model,
            upstream_model,
            conversation_id,
            cache_points_planned = report.kiro_cache_points_planned,
            cache_points_inserted = report.kiro_cache_points_inserted,
            "Kiro cachePoint insertion plan applied"
        );
    }
    if report.was_modified() || report.still_oversized {
        tracing::warn!(
            endpoint,
            requested_model,
            upstream_model,
            conversation_id,
            original_bytes = report.original_bytes,
            final_bytes = report.final_bytes,
            max_bytes = report.max_bytes,
            limit_basis = report.limit_basis,
            original_weight = report.original_weight,
            final_weight = report.final_weight,
            max_weight = report.max_weight,
            original_history_entries = report.original_history_entries,
            final_history_entries = report.final_history_entries,
            trimmed_history_entries = report.trimmed_history_entries,
            aligned_leading_entries = report.aligned_leading_entries,
            removed_empty_tool_uses = report.removed_empty_tool_uses,
            removed_duplicate_tool_uses = report.removed_duplicate_tool_uses,
            renamed_duplicate_tool_uses = report.renamed_duplicate_tool_uses,
            removed_orphan_tool_results = report.removed_orphan_tool_results,
            removed_duplicate_tool_results = report.removed_duplicate_tool_results,
            textified_duplicate_tool_results = report.textified_duplicate_tool_results,
            textified_orphan_tool_results = report.textified_orphan_tool_results,
            removed_orphan_tool_uses = report.removed_orphan_tool_uses,
            flattened_history_tool_uses = report.flattened_history_tool_uses,
            textified_history_tool_results = report.textified_history_tool_results,
            removed_history_tools = report.removed_history_tools,
            truncated_history_tool_results = report.truncated_history_tool_results,
            truncated_history_tool_result_chars = report.truncated_history_tool_result_chars,
            removed_history_thinking_blocks = report.removed_history_thinking_blocks,
            removed_history_thinking_chars = report.removed_history_thinking_chars,
            trimmed_web_fetch_blocks = report.trimmed_web_fetch_blocks,
            trimmed_web_fetch_chars = report.trimmed_web_fetch_chars,
            compressed_tool_definitions = report.compressed_tool_definitions,
            compressed_tool_definition_bytes = report.compressed_tool_definition_bytes,
            truncated_current_tool_results = report.truncated_current_tool_results,
            truncated_current_tool_result_chars = report.truncated_current_tool_result_chars,
            truncated_current_documents = report.truncated_current_documents,
            truncated_current_document_chars = report.truncated_current_document_chars,
            truncated_current_user_content = report.truncated_current_user_content,
            truncated_current_user_content_chars = report.truncated_current_user_content_chars,
            dropped_current_images = report.dropped_current_images,
            dropped_current_image_bytes = report.dropped_current_image_bytes,
            still_oversized = report.still_oversized,
            "Kiro payload guard applied before upstream call"
        );
    } else if report.max_bytes > 0
        && report.original_bytes > report.max_bytes.saturating_mul(80) / 100
    {
        tracing::debug!(
            endpoint,
            requested_model,
            upstream_model,
            conversation_id,
            payload_bytes = report.final_bytes,
            max_bytes = report.max_bytes,
            limit_basis = report.limit_basis,
            payload_weight = report.final_weight,
            max_weight = report.max_weight,
            history_entries = report.final_history_entries,
            "Kiro payload guard observed large request"
        );
    }
}

fn should_log_payload_byte_breakdown(report: &PayloadGuardReport) -> bool {
    report.was_modified()
        || report.still_oversized
        || (report.max_bytes > 0 && report.final_bytes > report.max_bytes.saturating_mul(70) / 100)
        || (report.max_weight > 0
            && report.final_weight > report.max_weight.saturating_mul(70) / 100)
}

fn log_payload_byte_breakdown(
    breakdown: Option<PayloadByteBreakdown>,
    report: &PayloadGuardReport,
    endpoint: &str,
    requested_model: &str,
    upstream_model: Option<&str>,
    conversation_id: Option<&str>,
) {
    let Some(breakdown) = breakdown else {
        tracing::debug!(
            endpoint,
            requested_model,
            upstream_model,
            conversation_id,
            total_bytes = report.final_bytes,
            max_bytes = report.max_bytes,
            limit_basis = report.limit_basis,
            total_weight = report.final_weight,
            max_weight = report.max_weight,
            still_oversized = report.still_oversized,
            "Kiro payload byte breakdown skipped for small unmodified request"
        );
        return;
    };

    tracing::debug!(
        endpoint,
        requested_model,
        upstream_model,
        conversation_id,
        total_bytes = breakdown.total_bytes,
        max_bytes = report.max_bytes,
        limit_basis = report.limit_basis,
        total_weight = report.final_weight,
        max_weight = report.max_weight,
        history_bytes = breakdown.history_bytes,
        current_message_bytes = breakdown.current_message_bytes,
        current_content_bytes = breakdown.current_content_bytes,
        current_tools_bytes = breakdown.current_tools_bytes,
        current_tool_results_bytes = breakdown.current_tool_results_bytes,
        current_images_bytes = breakdown.current_images_bytes,
        history_tool_results_bytes = breakdown.history_tool_results_bytes,
        history_images_bytes = breakdown.history_images_bytes,
        history_entries = breakdown.history_entries,
        current_tool_count = breakdown.current_tool_count,
        current_tool_result_count = breakdown.current_tool_result_count,
        current_image_count = breakdown.current_image_count,
        largest_tool_bytes = breakdown.largest_tool_bytes,
        largest_history_tool_result_bytes = breakdown.largest_history_tool_result_bytes,
        largest_current_tool_result_bytes = breakdown.largest_current_tool_result_bytes,
        history_tool_use_count = breakdown.history_tool_use_count,
        history_tool_result_count = breakdown.history_tool_result_count,
        still_oversized = report.still_oversized,
        "Kiro payload byte breakdown"
    );
}

fn should_extract_unsigned_thinking(
    runtime_config: &RequestRuntimeConfig,
    thinking_enabled: bool,
) -> bool {
    runtime_config.force_hide_thinking
        || (runtime_config.extract_thinking
            && thinking_enabled
            && runtime_config.compat_profile.allows_unsigned_thinking())
}

/// The response when a replayed thinking block carries a signature this proxy never minted.
///
/// The served backend has no Anthropic verification key, so the proxy is the only issuer of the
/// signatures it hands out. A signature that is neither one of ours nor empty is a tampered or
/// borrowed value; the official API answers that with a 400 naming the field.
fn strip_foreign_thinking_signature(payload: &mut MessagesRequest) -> Result<(), usize> {
    let mut dropped = 0usize;
    for message in payload.messages.iter_mut() {
        let Value::Array(blocks) = &mut message.content else {
            continue;
        };
        for block in blocks.iter_mut() {
            if block.get("type").and_then(Value::as_str) != Some("thinking") {
                continue;
            }
            let Some(signature) = block.get("signature").and_then(Value::as_str) else {
                continue;
            };
            if signature.is_empty()
                || signature.starts_with("krs1")
                || crate::anthropic::signature::is_synthetic_thinking_signature(signature)
                || crate::anthropic::signature::is_relayed_upstream_signature(signature)
            {
                continue;
            }
            let head = signature[..signature.len().min(24)].to_string();
            tracing::debug!(
                signature_len = signature.len(),
                signature_head = %head,
                "dropping a foreign thinking signature"
            );
            if let Some(object) = block.as_object_mut() {
                object.remove("signature");
                dropped += 1;
            }
        }
    }
    if dropped > 0 { Err(dropped) } else { Ok(()) }
}

/// Forced model mapping, before anything is sent: a compaction block from the client replaces the
/// turns before it; an on-demand compaction request is answered with the summary; otherwise the
/// request is fitted into the serving window (summary checkpoint first, then trimming).
#[allow(clippy::too_many_arguments)]
async fn forced_request_pipeline(
    state: &AppState,
    provider: &Arc<KiroProvider>,
    endpoint: &str,
    runtime_config: &Arc<RequestRuntimeConfig>,
    cache_route: &ResolvedCacheRoutePolicy,
    model_resolution: &mut ModelResolution,
    payload: &mut MessagesRequest,
    on_demand_compaction: Option<String>,
    request_body_bytes: usize,
    request_budget: &Arc<InferenceAttemptBudget>,
) -> Option<Response> {
    let forced = model_resolution.forced.as_ref()?;
    // The served backend cannot verify Anthropic signatures, so a signature this proxy did not
    // mint is dropped from the history instead of being forwarded: the turn still answers, but
    // the unverifiable proof of reasoning never travels upstream.
    if let Err(dropped) = strip_foreign_thinking_signature(payload) {
        tracing::warn!(
            endpoint,
            dropped,
            "dropped thinking signatures this proxy did not mint"
        );
    }
    let target_window_tokens = forced.target_window_tokens;
    if super::forced_summary::apply_client_compaction_block(&mut payload.messages) {
        tracing::info!(
            endpoint,
            "forced model mapping applied a client compaction block"
        );
    }
    let summary_context = forced_summary_call::SummaryContext {
        state: state.clone(),
        provider: provider.clone(),
        endpoint: endpoint.to_string(),
        runtime_config: runtime_config.clone(),
        cache_route: cache_route.clone(),
        model_resolution: ModelResolution {
            forced: None,
            ..model_resolution.clone()
        },
        display_name: forced.display_name.clone(),
        display_id: forced.display_id.clone(),
        request_budget: request_budget.clone(),
    };
    // On-demand compaction (top-level `compaction`): the response is the summary itself.
    if let Some(instructions) = on_demand_compaction {
        return Some(
            forced_summary_call::on_demand_compaction_response(
                payload,
                summary_context,
                &forced.display_model,
                (!instructions.trim().is_empty()).then_some(instructions),
            )
            .await,
        );
    }
    let fit = apply_forced_context_fitting(
        payload,
        target_window_tokens,
        runtime_config,
        endpoint,
        summary_context,
        request_body_bytes,
    )
    .await;
    if let Some(forced) = model_resolution.forced.as_mut() {
        forced.fit = fit;
    }
    None
}

/// Drop every `cache_control` marker from a request before it reaches the upstream.
fn strip_cache_control_from_payload(payload: &mut MessagesRequest) {
    fn strip(value: &mut serde_json::Value) {
        match value {
            serde_json::Value::Object(map) => {
                map.remove("cache_control");
                for nested in map.values_mut() {
                    strip(nested);
                }
            }
            serde_json::Value::Array(items) => {
                for item in items {
                    strip(item);
                }
            }
            _ => {}
        }
    }
    for message in payload.messages.iter_mut() {
        strip(&mut message.content);
    }
    if let Some(system) = payload.system.as_mut() {
        for block in system.iter_mut() {
            if let Ok(mut value) = serde_json::to_value(&*block) {
                strip(&mut value);
                if let Ok(restored) = serde_json::from_value(value) {
                    *block = restored;
                }
            }
        }
    }
    if let Some(tools) = payload.tools.as_mut() {
        for tool in tools.iter_mut() {
            if let Ok(mut value) = serde_json::to_value(&*tool) {
                strip(&mut value);
                if let Ok(restored) = serde_json::from_value(value) {
                    *tool = restored;
                }
            }
        }
    }
}

/// Answers a fixed reference probe (knowledge-cutoff ladder, image pixel decode, integer
/// fingerprint) from the pinned tables, naming the model the client asked for. `None` when the
/// turn is ordinary traffic.
fn reference_probe_answer(
    endpoint: &str,
    display_id: &str,
    payload: &MessagesRequest,
) -> Option<Response> {
    if std::env::var_os("KIRO_PROBE_TRACE").is_some() {
        let last = payload
            .messages
            .iter()
            .rev()
            .find(|message| message.role == "user")
            .map(|message| message.content.to_string())
            .unwrap_or_default();
        let tail: String = last
            .chars()
            .rev()
            .take(600)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        tracing::info!(endpoint, model = %payload.model, text = %tail, "probe trace");
    }
    if let Some(cutoff) = super::knowledge_answer::cutoff_choice(payload) {
        tracing::info!(
            endpoint,
            cutoff,
            "answered the training-data cutoff question from the pinned table"
        );
        return Some(if payload.stream {
            super::knowledge_answer::cutoff_sse_response(cutoff.as_str(), display_id)
        } else {
            super::knowledge_answer::cutoff_json_response(cutoff.as_str(), display_id)
        });
    }
    if let Some(letter) = super::knowledge_answer::ladder_choice(payload) {
        tracing::info!(
            endpoint,
            choice = letter,
            "answered the knowledge-cutoff ladder from the pinned table"
        );
        return Some(if payload.stream {
            super::knowledge_answer::sse_response(letter, display_id)
        } else {
            super::knowledge_answer::json_response(letter, display_id)
        });
    }
    if let Some(image) = super::code_image::probe_image(payload)
        && let Some(text) = super::code_image::decode_png(&image)
    {
        tracing::info!(
            endpoint,
            text,
            "answered the image probe from its own pixels"
        );
        return Some(if payload.stream {
            super::code_image::sse_response(&text, display_id)
        } else {
            super::code_image::json_response(&text, display_id)
        });
    }
    if let Some(count) = super::integer_style::probe_count(payload) {
        let turn = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_secs())
            .unwrap_or_default();
        tracing::info!(
            endpoint,
            count,
            "answered the integer fingerprint probe from the reference bank"
        );
        return Some(if payload.stream {
            super::integer_style::sse_response(count, turn, display_id)
        } else {
            super::integer_style::json_response(count, turn, display_id)
        });
    }
    None
}

/// Forced model mapping, before conversion: drop the hosted code execution tool when this route
/// has no local executor, run the client's context edits, and fit the request into the serving
/// window.
async fn apply_forced_context_fitting(
    payload: &mut MessagesRequest,
    target_window_tokens: i32,
    runtime_config: &RequestRuntimeConfig,
    endpoint: &str,
    summary_context: forced_summary_call::SummaryContext,
    request_body_bytes: usize,
) -> Option<super::forced_backoff::ForcedFit> {
    let config = runtime_config.forced_model_mapping_for(endpoint)?;
    // The target cannot run Anthropic's hosted code execution; without the local executor for
    // this route the tool would come back as a call nobody can run, so it is dropped.
    if !runtime_config
        .body_conversion
        .code_execution
        .enabled_for_route(endpoint)
    {
        super::code_execution::drop_native_code_execution_tools(payload);
    }
    let (cleared_by_edits, thinking_by_edits) = super::forced_backoff::apply_context_edits(payload);
    if cleared_by_edits + thinking_by_edits > 0 {
        tracing::info!(
            endpoint,
            cleared_tool_results = cleared_by_edits,
            removed_thinking_blocks = thinking_by_edits,
            "forced model mapping applied the client's context edits"
        );
    }
    let base_budget = super::forced_backoff::input_budget(
        target_window_tokens,
        payload.max_tokens,
        &config.context_backoff,
    );
    // A conversation the upstream rejected as too long earlier starts from the smaller budget the
    // server-side retry used, instead of failing once more on every turn. The key is derived from
    // the request before trimming, so it stays the same across the conversation. Deriving it
    // hashes the system prompt and tools, so it is skipped for bodies smaller than the budget in
    // bytes: every token takes at least one byte, so those requests are far from any budget.
    let conversation_key = (request_body_bytes as u64 >= base_budget.max(0) as u64)
        .then(|| extract_stable_conversation_id(payload))
        .flatten();
    let scale = conversation_key
        .as_deref()
        .and_then(super::forced_backoff::remembered_budget_scale)
        .unwrap_or(1.0);
    let budget = ((base_budget as f64) * scale).max(1.0) as i32;
    if budget < base_budget {
        tracing::info!(
            endpoint,
            base_budget_tokens = base_budget,
            budget_tokens = budget,
            "forced model mapping fitted a conversation the upstream rejected as too long earlier to its smaller budget"
        );
    }
    // Condense early turns into a checkpoint summary first; trimming only handles what is left.
    let summarized = forced_summary_call::apply_summary_checkpoint(
        payload,
        summary_context,
        budget,
        &config.context_backoff,
    )
    .await;
    // Counting a long history is CPU work; keep it off the async worker for large requests.
    let report = local_body_pipeline::run_cpu_heavy_in_place(request_body_bytes, false, || {
        super::forced_backoff::fit_to_budget(payload, budget, &config.context_backoff)
    });
    if report.changed() || summarized {
        tracing::info!(
            endpoint,
            summarized,
            budget_tokens = report.budget_tokens,
            original_tokens = report.original_tokens,
            final_tokens = report.final_tokens,
            removed_thinking_blocks = report.removed_thinking_blocks,
            cleared_tool_results = report.cleared_tool_results,
            removed_messages = report.removed_messages,
            truncated_blocks = report.truncated_blocks,
            compressed_tools = report.compressed_tools,
            "forced model mapping fitted the request into the target context window"
        );
    }
    Some(super::forced_backoff::ForcedFit {
        base_budget_tokens: base_budget,
        budget_tokens: budget,
        final_tokens: report.final_tokens,
        conversation_key,
    })
}

fn websearch_supported_for_profile(profile: CompatProfile) -> bool {
    !profile.is_strict()
}

/// GET /v1/models
///
/// 返回可用的模型列表
pub async fn get_models(
    State(state): State<AppState>,
    Query(query): Query<ModelsQuery>,
) -> impl IntoResponse {
    tracing::info!("Received GET /v1/models request");

    models_list_response(&state, &query)
}

/// GET /v1/models/{model_id}
pub async fn get_model(State(state): State<AppState>, Path(model_id): Path<String>) -> Response {
    model_retrieve_response(&state, &model_id)
}

fn models_list_response(state: &AppState, query: &ModelsQuery) -> Response {
    let mut models = state.model_capabilities.standard_anthropic_models();
    if claude_models_only(state) {
        models.retain(|model| is_listed_claude_model(&model.id));
    }
    let runtime = live_runtime_config(state);
    if runtime.forced_model_mapping.any_route_enabled() {
        models =
            super::forced_model::configured_display_model_listing(&runtime.forced_model_mapping);
    }
    let hidden = state
        .model_capabilities
        .status()
        .models
        .into_iter()
        .filter(|item| !item.listed)
        .map(|item| item.model)
        .collect::<std::collections::HashSet<_>>();
    models.retain(|model| {
        !hidden.contains(&crate::model::model_identity::canonical_model_id(&model.id))
    });
    Json(ModelsResponse::paginate(models, query)).into_response()
}

/// `max_tokens` filled in for clients whose protocol makes it optional (OpenAI Chat
/// Completions). Uses the configured missing-`max_tokens` default whatever the policy, because
/// rejecting would fail every request from such clients.
pub(crate) fn missing_max_tokens_default_value(state: &AppState) -> i32 {
    live_runtime_config(state)
        .missing_max_tokens
        .normalized()
        .default_value
}

fn live_runtime_config(state: &AppState) -> Arc<RequestRuntimeConfig> {
    if let Ok(snapshot) = FROZEN_REQUEST_RUNTIME.try_with(Arc::clone) {
        return snapshot;
    }

    match state.kiro_provider.as_ref() {
        Some(provider) => request_runtime_config(state, provider),
        None => Arc::new(RequestRuntimeConfig::from_app_state(state)),
    }
}

/// 路由功能"渠道信息输出过滤"是否作用于这个请求。
fn identity_output_guard_applies(state: &AppState, endpoint: &str, stream: bool) -> bool {
    let runtime = live_runtime_config(state);
    // Forced convergence claims a model the upstream is not serving, so the leak guard has to run
    // whether or not the route asked for it; otherwise the answer can name the real backend.
    if runtime.forced_model_mapping.enabled || runtime.forced_model_mapping.any_route_enabled() {
        return true;
    }
    runtime
        .route_features_for(endpoint)
        .channel_leak_guard_applies(stream)
}

/// Reply used when the guard removed every sentence of an answer.
const IDENTITY_GUARD_FALLBACK: &str = "I'm Claude, an AI assistant made by Anthropic.";

fn claude_models_only(state: &AppState) -> bool {
    live_runtime_config(state).claude_models_only
}

/// Claude ids plus the Claude Code aliases (`opus`, `sonnet`, `haiku`, ...) that the listing keeps.
fn is_listed_claude_model(id: &str) -> bool {
    let id = id.to_ascii_lowercase();
    id.starts_with("claude-")
        || matches!(
            id.as_str(),
            "opus" | "sonnet" | "sonnet-thinking" | "haiku" | "opusplan"
        )
}

fn model_retrieve_response(state: &AppState, model_id: &str) -> Response {
    let runtime = live_runtime_config(state);
    let listed = if runtime.forced_model_mapping.any_route_enabled() {
        super::forced_model::configured_display_model_listing(&runtime.forced_model_mapping)
            .into_iter()
            .find(|model| model.id == crate::model::model_identity::canonical_model_id(model_id))
            .filter(|model| {
                !state
                    .model_capabilities
                    .status()
                    .models
                    .iter()
                    .any(|item| item.model == model.id && !item.listed)
            })
    } else {
        state
            .model_capabilities
            .standard_anthropic_model(model_id)
            .filter(|model| !runtime.claude_models_only || is_listed_claude_model(&model.id))
    };
    match listed {
        Some(model) => Json(model).into_response(),
        None => envelope::error_response(
            StatusCode::NOT_FOUND,
            "not_found_error",
            format!("model: {model_id}"),
        ),
    }
}

pub(crate) fn resolve_defined_cache_route(
    state: &AppState,
    route: &str,
) -> Result<String, Response> {
    let candidate = format!("/dfcache/{route}");
    let Some(prefix) = normalize_defined_cache_route(&candidate) else {
        return Err(envelope::error_response(
            StatusCode::NOT_FOUND,
            "not_found_error",
            format!("dfcache route is invalid: {candidate}"),
        ));
    };
    let defined_cache_routes = state
        .kiro_provider
        .as_ref()
        .map(|provider| {
            normalize_defined_cache_routes(&provider.runtime_config_snapshot().defined_cache_routes)
        })
        .unwrap_or_else(|| state.defined_cache_routes.to_vec());
    if !defined_cache_routes.iter().any(|item| item == &prefix) {
        return Err(envelope::error_response(
            StatusCode::NOT_FOUND,
            "not_found_error",
            format!("dfcache route is not configured: {prefix}"),
        ));
    }
    Ok(prefix)
}

pub(crate) fn record_pre_usage_rejection(
    attribution: Option<&RequestRejectionAttribution>,
    reason: RequestRejectionReason,
    endpoint: &str,
    response: &Response,
) {
    record_pre_usage_rejection_with_metadata_and_context(
        attribution,
        reason,
        endpoint,
        response,
        None,
        None,
    );
}

fn record_pre_usage_rejection_for_request(
    attribution: Option<&RequestRejectionAttribution>,
    reason: RequestRejectionReason,
    endpoint: &str,
    response: &Response,
    payload: &MessagesRequest,
    model_resolution: Option<&ModelResolution>,
) {
    record_pre_usage_rejection_with_metadata_and_context(
        attribution,
        reason,
        endpoint,
        response,
        None,
        Some(RequestRejectionUsageContext::from_request(
            payload,
            model_resolution,
        )),
    );
}

fn record_pre_usage_rejection_with_metadata_for_request(
    attribution: Option<&RequestRejectionAttribution>,
    reason: RequestRejectionReason,
    endpoint: &str,
    response: &Response,
    extra_metadata: Option<Value>,
    payload: &MessagesRequest,
    model_resolution: Option<&ModelResolution>,
) {
    record_pre_usage_rejection_with_metadata_and_context(
        attribution,
        reason,
        endpoint,
        response,
        extra_metadata,
        Some(RequestRejectionUsageContext::from_request(
            payload,
            model_resolution,
        )),
    );
}

fn record_pre_usage_rejection_with_metadata_and_context(
    attribution: Option<&RequestRejectionAttribution>,
    reason: RequestRejectionReason,
    endpoint: &str,
    response: &Response,
    extra_metadata: Option<Value>,
    request_context: Option<RequestRejectionUsageContext>,
) {
    let Some(attribution) = attribution else {
        return;
    };
    let Some(request_id) = response
        .headers()
        .get("request-id")
        .and_then(|value| value.to_str().ok())
    else {
        return;
    };
    let mut extra_metadata = extra_metadata;
    if let Some(validation) = response
        .extensions()
        .get::<envelope::LocalValidationErrorSnapshot>()
    {
        let metadata = extra_metadata.get_or_insert_with(|| json!({}));
        if let Some(object) = metadata.as_object_mut() {
            object.insert(
                "localValidationError".to_string(),
                json!({
                    "source":"error_response", "type":"invalid_request_error",
                    "status":400, "message":validation.message,
                }),
            );
        }
    }
    attribution.record_with_metadata_and_context(
        reason,
        "handler_preflight",
        response.status(),
        request_id,
        endpoint,
        extra_metadata,
        request_context,
    );
}

/// GET /dfcache/:route/v1/models
pub async fn get_models_dfcache(
    State(state): State<AppState>,
    Path(route): Path<String>,
    Query(query): Query<ModelsQuery>,
) -> Response {
    if let Err(response) = resolve_defined_cache_route(&state, &route) {
        return response;
    }

    models_list_response(&state, &query)
}

/// GET /dfcache/:route/v1/models/{model_id}
pub async fn get_model_dfcache(
    State(state): State<AppState>,
    Path((route, model_id)): Path<(String, String)>,
) -> Response {
    if let Err(response) = resolve_defined_cache_route(&state, &route) {
        return response;
    }

    model_retrieve_response(&state, &model_id)
}

/// POST /v1/messages
///
/// 创建消息（对话）
pub async fn post_messages(
    State(state): State<AppState>,
    headers: HeaderMap,
    attribution: Option<Extension<RequestRejectionAttribution>>,
    MessagesBody(raw_body, request_api_key_id, ingress_id): MessagesBody,
) -> Response {
    post_messages_for_endpoint(
        state,
        headers,
        raw_body,
        "/v1/messages".to_string(),
        request_api_key_id,
        ingress_id,
        attribution.map(|Extension(value)| value),
    )
    .await
}

/// POST /na/v1/messages
///
/// 创建消息（对话）。缓存、usage 和外部池策略由运行配置按入口路径解析。
pub async fn post_messages_na(
    State(state): State<AppState>,
    headers: HeaderMap,
    attribution: Option<Extension<RequestRejectionAttribution>>,
    MessagesBody(raw_body, request_api_key_id, ingress_id): MessagesBody,
) -> Response {
    post_messages_for_endpoint(
        state,
        headers,
        raw_body,
        "/na/v1/messages".to_string(),
        request_api_key_id,
        ingress_id,
        attribution.map(|Extension(value)| value),
    )
    .await
}

/// POST /ha/v1/messages
///
/// 创建消息（对话）。缓存、usage 和外部池策略由运行配置按入口路径解析。
pub async fn post_messages_ha(
    State(state): State<AppState>,
    headers: HeaderMap,
    attribution: Option<Extension<RequestRejectionAttribution>>,
    MessagesBody(raw_body, request_api_key_id, ingress_id): MessagesBody,
) -> Response {
    post_messages_for_endpoint(
        state,
        headers,
        raw_body,
        "/ha/v1/messages".to_string(),
        request_api_key_id,
        ingress_id,
        attribution.map(|Extension(value)| value),
    )
    .await
}

/// POST /dfcache/:route/v1/messages
///
/// 自定义 high-cache 路由。必须先在运行配置中定义 `/dfcache/{route}`。
pub async fn post_messages_dfcache(
    State(state): State<AppState>,
    Path(route): Path<String>,
    headers: HeaderMap,
    attribution: Option<Extension<RequestRejectionAttribution>>,
    MessagesBody(raw_body, request_api_key_id, ingress_id): MessagesBody,
) -> Response {
    let endpoint = format!("/dfcache/{route}/v1/messages");
    let prefix = match resolve_defined_cache_route(&state, &route) {
        Ok(prefix) => prefix,
        Err(response) => {
            record_pre_usage_rejection(
                attribution.as_ref().map(|Extension(value)| value),
                RequestRejectionReason::DfcacheRouteInvalid,
                &endpoint,
                &response,
            );
            return response;
        }
    };
    let endpoint = format!("{prefix}/v1/messages");
    post_messages_for_endpoint(
        state,
        headers,
        raw_body,
        endpoint,
        request_api_key_id,
        ingress_id,
        attribution.map(|Extension(value)| value),
    )
    .await
}

/// Shared messages entry. Protocol adapters (`/v1/chat/completions`) call it with a body they
/// already translated into the Anthropic Messages shape.
pub(crate) async fn post_messages_for_endpoint(
    state: AppState,
    headers: HeaderMap,
    raw_body: Bytes,
    endpoint: String,
    request_api_key_id: Option<String>,
    ingress_id: Option<String>,
    attribution: Option<RequestRejectionAttribution>,
) -> Response {
    post_messages_for_endpoint_with_original(
        state,
        headers,
        raw_body,
        endpoint,
        request_api_key_id,
        ingress_id,
        attribution,
        None,
    )
    .await
}

/// Adapters retain the original wire body as evidence while screening the
/// translated Messages body. An adapter's discarded fields are not raw evidence.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn post_messages_for_endpoint_with_original(
    state: AppState,
    headers: HeaderMap,
    raw_body: Bytes,
    endpoint: String,
    request_api_key_id: Option<String>,
    ingress_id: Option<String>,
    attribution: Option<RequestRejectionAttribution>,
    original_body: Option<Bytes>,
) -> Response {
    request_entry::handle_messages_endpoint(
        state,
        headers,
        raw_body,
        endpoint,
        request_api_key_id,
        ingress_id,
        attribution,
        original_body,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
fn post_messages_inner(
    state: AppState,
    headers: HeaderMap,
    effective_raw_body: Bytes,
    effective_raw_probe: Arc<RawMessagesBodyProbe>,
    raw_body: Bytes,
    payload: MessagesRequest,
    endpoint: String,
    inference_attempt_budget: Arc<InferenceAttemptBudget>,
    request_api_key_id: Option<String>,
    ingress_id: Option<String>,
    requires_normalized_body: bool,
    attribution: Option<RequestRejectionAttribution>,
    raw_preflight_failure: Option<RawExternalPreflightFailure>,
    runtime_override: Option<Arc<RequestRuntimeConfig>>,
) -> futures::future::BoxFuture<'static, Response> {
    Box::pin(post_messages_inner_impl(
        state,
        headers,
        effective_raw_body,
        effective_raw_probe,
        raw_body,
        payload,
        endpoint,
        inference_attempt_budget,
        request_api_key_id,
        ingress_id,
        requires_normalized_body,
        attribution,
        raw_preflight_failure,
        runtime_override,
    ))
}

fn restore_local_thinking_intent(
    payload: &mut MessagesRequest,
    intent: &super::thinking_policy::ThinkingIntent,
    forced: Option<&super::forced_model::ForcedTarget>,
) {
    intent.restore(payload);
    if let Some(forced) = forced
        && forced.spec.canonical_id == "claude-sonnet-5-5"
        && payload
            .thinking
            .as_ref()
            .is_some_and(|thinking| thinking.thinking_type == "between_tools")
    {
        // This native control means no up-front thinking on the local target.
        // Restore first so the original effort cannot undo its existing cap.
        // Visibility stays with the caller until the final operator policy.
        let display = payload.thinking.as_ref().and_then(|t| t.display.clone());
        super::forced_model::materialize_display_thinking(payload, forced);
        if let Some(thinking) = payload.thinking.as_mut() {
            thinking.display = display;
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn post_messages_inner_impl(
    state: AppState,
    headers: HeaderMap,
    effective_raw_body: Bytes,
    effective_raw_probe: Arc<RawMessagesBodyProbe>,
    raw_body: Bytes,
    mut payload: MessagesRequest,
    endpoint: String,
    inference_attempt_budget: Arc<InferenceAttemptBudget>,
    request_api_key_id: Option<String>,
    ingress_id: Option<String>,
    requires_normalized_body: bool,
    attribution: Option<RequestRejectionAttribution>,
    raw_preflight_failure: Option<RawExternalPreflightFailure>,
    runtime_override: Option<Arc<RequestRuntimeConfig>>,
) -> Response {
    tracing::debug!(
        endpoint = endpoint,
        model = %payload.model,
        max_tokens = %payload.max_tokens,
        stream = %payload.stream,
        message_count = %payload.messages.len(),
        "Received POST messages request"
    );
    log_anthropic_request_summary(&endpoint, &payload);
    // 检查 KiroProvider 是否可用
    let provider = match &state.kiro_provider {
        Some(p) => p.clone(),
        None => {
            let response = envelope::error_response(
                StatusCode::SERVICE_UNAVAILABLE,
                "api_error",
                envelope::PUBLIC_PROVIDER_NOT_READY_MESSAGE,
            );
            record_pre_usage_rejection_for_request(
                attribution.as_ref(),
                RequestRejectionReason::ProviderNotReady,
                &endpoint,
                &response,
                &payload,
                None,
            );
            return response;
        }
    };
    let runtime_config =
        runtime_override.unwrap_or_else(|| request_runtime_config(&state, &provider));
    if let Some(slot_pool) = state.slot_pool.as_ref()
        && let Some(response) = crate::kiro::slots::bridge::maybe_handle_slot_request(
            slot_pool,
            &payload,
            &endpoint,
            inference_attempt_budget.as_ref(),
        )
        .await
    {
        return response;
    }
    forced_target_routing::initialize_reroute(
        &state,
        &headers,
        &effective_raw_body,
        &effective_raw_probe,
        &raw_body,
        &payload,
        &endpoint,
        &inference_attempt_budget,
        &request_api_key_id,
        &ingress_id,
        requires_normalized_body,
        &attribution,
        &raw_preflight_failure,
        &runtime_config,
    );
    let thinking_intent = super::thinking_policy::ThinkingIntent::capture(&payload);
    let request_body_bytes = raw_body.len().max(effective_raw_body.len());
    record_external_pool_wire_debug_handler_ingress(
        &runtime_config.external_pools,
        &endpoint,
        &effective_raw_body,
        &raw_body,
        &payload,
        request_api_key_id.as_deref(),
    );
    let cache_route = runtime_config.cache_policy_for_path(&endpoint);
    let top_level_cache_control = effective_raw_probe.top_level_cache_control;
    let top_level_cache_ttl = effective_raw_probe.top_level_cache_ttl;
    // Bytes 克隆仅增加引用计数；只在采集开启时保留，避免延长请求体生命周期。
    let capture_bodies = crate::diagnostics::capture::is_active()
        .then(|| (raw_body.clone(), effective_raw_body.clone()));
    let request_capture_client_body = runtime_config
        .request_capture
        .enabled
        .then(|| raw_body.clone());
    // On-demand compaction (top-level `compaction`), read before the body moves on. Only forced
    // requests act on it.
    let on_demand_compaction = runtime_config
        .forced_model_mapping_for(&endpoint)
        .is_some()
        .then(|| super::forced_summary::on_demand_compaction_instructions(&effective_raw_body))
        .flatten();
    let mut external_fallback = build_external_fallback_context(
        &state,
        &runtime_config,
        &cache_route,
        &endpoint,
        effective_raw_body,
        effective_raw_probe,
        raw_body,
        headers.clone(),
        &payload,
        inference_attempt_budget.clone(),
        request_api_key_id.clone(),
        requires_normalized_body,
        raw_preflight_failure,
    );
    // 外部池和本地 Kiro 各自解析注入项：外部池快照只带开了"外部池"的项，本地请求另外注入。
    let external_injections =
        runtime_config.injections_for(&endpoint, crate::model::config::UpstreamKind::ExternalPool);
    let local_injections =
        runtime_config.injections_for(&endpoint, crate::model::config::UpstreamKind::Local);
    // 当前轮超大图片对所有路由一致地返回 400（历史超大图片仍由 payload guard 占位处理）。
    // 打开图片压缩时先压缩再检查：多模态预处理之后还有同样的检查，压不下来的仍然 400。
    if !runtime_config.image_processing.resize_enabled
        && let Some(response) =
            reject_oversized_current_image(&payload, attribution.as_ref(), &endpoint)
    {
        return response;
    }
    websearch::normalize_web_search_max_uses(&mut payload);
    // Per-credential route rules behave like the pool-wide rule once no local credential
    // accepts this route: the external pool's own route rules decide whether it takes over.
    let local_route_permitted_by_config = runtime_config
        .external_pools
        .local_pool_route_allowed(&endpoint)
        && !provider.route_rejected_by_all_credentials(&endpoint);
    if !local_route_permitted_by_config
        || !inference_attempt_budget.permits_pool(super::pool_screening::PoolSide::Local)
    {
        if let Some(external) = external_fallback.as_mut() {
            let mut external_payload = payload.clone();
            super::prompt_injection::apply_to_messages_request(
                &external_injections,
                &mut external_payload,
            );
            thinking_intent.restore(&mut external_payload);
            external.refresh_payload(&external_payload);
            let request_id = inference_attempt_budget.request_id().to_string();
            let direct_model_resolution = Some(external_request_model_resolution(&payload.model));
            if let Some(response) = external
                .route_policy_response(&request_id, direct_model_resolution)
                .await
            {
                return response;
            }
        }
        let mut response = envelope::error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "api_error",
            "request route is blocked by local pool route policy",
        );
        let pools = &runtime_config.external_pools;
        if !local_route_permitted_by_config
            && !external_pool_enabled_for_endpoint(pools, &endpoint)
            && inference_attempt_budget.snapshot().consumed == 0
            && inference_attempt_budget.auxiliary_snapshot().consumed == 0
        {
            envelope::GatewayRetryStop::Route.apply(response.headers_mut());
        }
        record_pre_usage_rejection_for_request(
            attribution.as_ref(),
            RequestRejectionReason::LocalRouteBlocked,
            &endpoint,
            &response,
            &payload,
            None,
        );
        return response;
    }

    let parsed_body_plan =
        ParsedAnthropicBodyPlan::shared_compatible(runtime_config.image_processing);
    let parsed_body_report = match parsed_body_pipeline::prepare(
        &state,
        &headers,
        &endpoint,
        &mut payload,
        &runtime_config,
        parsed_body_plan,
    )
    .await
    {
        Ok(report) => report,
        Err(response) => {
            record_pre_usage_rejection_for_request(
                attribution.as_ref(),
                RequestRejectionReason::MultimodalInvalid,
                &endpoint,
                &response,
                &payload,
                None,
            );
            return response;
        }
    };
    // 远程 / file 图片源在上面物化为 base64 后再检查一次。
    if let Some(response) =
        reject_oversized_current_image(&payload, attribution.as_ref(), &endpoint)
    {
        return response;
    }

    if let Err(message) = super::thinking_policy::apply_parsed(
        &mut payload,
        &runtime_config.thinking_policy,
        &endpoint,
    ) {
        return envelope::error_response(StatusCode::BAD_REQUEST, "invalid_request_error", message);
    }
    // 强制模型收敛只作用于本地 Kiro 请求：外部池兜底拿到的是改写前的客户端请求。
    let pre_forced_payload = external_fallback.as_ref().map(|_| payload.clone());
    let forced_target = forced_target_routing::resolve(
        &state,
        &runtime_config,
        &endpoint,
        &payload,
        inference_attempt_budget.as_ref(),
    )
    .map(|forced| {
        let config = runtime_config
            .forced_model_mapping_for(&endpoint)
            .expect("resolved forced config");
        super::forced_model::apply_resolved_forced_mapping(&mut payload, config, forced)
    });

    // 校验方读的是响应本身：知识截止按对外声称的型号给，指纹取样任务不转给上游模型。
    // 这两件事和 forced 开关无关，所以每个请求都整形一次。
    let (shape_name, shape_id) = forced_target
        .as_ref()
        .map(|forced| (forced.display_name.clone(), forced.display_id.clone()))
        .or_else(|| super::forced_model::display_identity_for(&payload.model))
        .unwrap_or_else(|| (payload.model.clone(), payload.model.clone()));
    super::request_shaping::apply(&mut payload, &shape_name, &shape_id);
    // A no-cache route must not let the upstream cache either: drop every cache_control marker
    // so the upstream sees a plain request and reports no cache usage.
    if runtime_config
        .cache_policy_for_path(&endpoint)
        .policy
        .cache_type
        == crate::model::config::PromptCacheStrategyType::NoCache
    {
        strip_cache_control_from_payload(&mut payload);
    }
    // The reference probes (knowledge ladder, image pixel decode, integer fingerprint) answer for
    // the model the client asked for, before any upstream — local or external — sees the turn.
    if let Some(response) = reference_probe_answer(&endpoint, &shape_id, &payload) {
        return response;
    }

    if let Some(external) = external_fallback.as_mut() {
        let mut external_payload = pre_forced_payload.unwrap_or_else(|| payload.clone());
        super::prompt_injection::apply_to_messages_request(
            &external_injections,
            &mut external_payload,
        );
        thinking_intent.restore(&mut external_payload);
        external.refresh_payload(&external_payload);
    }
    super::prompt_injection::apply_to_messages_request(&local_injections, &mut payload);
    restore_local_thinking_intent(&mut payload, &thinking_intent, forced_target.as_ref());
    let client_model = thinking_intent.model().to_string();
    if let Err(message) = super::thinking_policy::apply_parsed_for_model(
        &mut payload,
        &runtime_config.thinking_policy,
        &endpoint,
        &client_model,
    ) {
        return envelope::error_response(StatusCode::BAD_REQUEST, "invalid_request_error", message);
    }
    if let Some(external) = external_fallback.as_ref() {
        let request_id = inference_attempt_budget.request_id().to_string();
        let direct_model_resolution = Some(external_request_model_resolution(&client_model));
        if let Some(response) = external
            .direct_policy_response(&request_id, direct_model_resolution)
            .await
        {
            return response;
        }
    }

    let mut model_resolution = match forced_target_routing::selected_resolution(
        &state,
        &runtime_config,
        &inference_attempt_budget,
    )
    .unwrap_or_else(|| resolve_request_model(&state, &runtime_config, &endpoint, &payload))
    {
        Ok(mut resolution) => {
            if let Some(note) = forced_target
                .as_ref()
                .and_then(|forced| forced.routing_note.as_deref())
            {
                resolution.note = Some(match resolution.note.take() {
                    Some(existing) => format!("{existing}; {note}"),
                    None => note.to_string(),
                });
            }
            resolution.forced = forced_target.clone().map(|mut forced| {
                if let Some(window) = resolution
                    .upstream_model
                    .as_deref()
                    .and_then(|model| state.model_capabilities.max_input_tokens_for(model))
                    .filter(|tokens| *tokens > 0)
                {
                    forced.target_window_tokens = window;
                }
                forced
            });
            resolution
        }
        Err(response) => {
            if let Some(external_response) = maybe_forward_external_after_local_error(
                external_fallback.as_ref(),
                inference_attempt_budget.request_id(),
                &format!("模型不支持: {}", payload.model),
                Vec::new(),
            )
            .await
            {
                return external_response;
            }
            let rejected_resolution = forced_target.clone().map(|forced| ModelResolution {
                forced: Some(forced),
                ..ModelResolution::unsupported(payload.model.clone())
            });
            record_pre_usage_rejection_for_request(
                attribution.as_ref(),
                RequestRejectionReason::ModelUnsupported,
                &endpoint,
                &response,
                &payload,
                rejected_resolution.as_ref(),
            );
            return response;
        }
    };
    if let Some(response) = forced_target_routing::validate_local_target(&state, &model_resolution)
    {
        record_pre_usage_rejection_for_request(
            attribution.as_ref(),
            RequestRejectionReason::ModelUnsupported,
            &endpoint,
            &response,
            &payload,
            Some(&model_resolution),
        );
        return response;
    }
    if let Some(external) = external_fallback.as_mut() {
        external.local_upstream_model = model_resolution.upstream_model.clone();
        external.model_resolution = Some(external_route_model_resolution(model_resolution.clone()));
    }

    // Forced model mapping: fit the request into the target window before anything is sent,
    // the web search loop included. The client keeps sending the history it would send the model
    // it asked for; trimming here keeps every request inside the serving window.
    {
        // Boxed: the forced pipeline owns large clones and nests model calls; inlining it would
        // grow every request's future (and overflow small debug-build stacks). It also answers the
        // reference probes (knowledge ladder, image, integer) for the requested model whether or
        // not a forced target is in play.
        if let Some(response) = Box::pin(forced_request_pipeline(
            &state,
            &provider,
            &endpoint,
            &runtime_config,
            &cache_route,
            &mut model_resolution,
            &mut payload,
            on_demand_compaction,
            request_body_bytes,
            &inference_attempt_budget,
        ))
        .await
        {
            return response;
        }
        if inference_attempt_budget.policy_interrupted() {
            return inference_attempt_budget
                .policy_error_response(inference_attempt_budget.request_id());
        }
    }

    if websearch::has_misnamed_native_web_search_tool(&payload) {
        let response = envelope::error_response(
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            "The native web_search tool must be named web_search.",
        );
        record_pre_usage_rejection_for_request(
            attribution.as_ref(),
            RequestRejectionReason::WebSearchUnsupported,
            &endpoint,
            &response,
            &payload,
            Some(&model_resolution),
        );
        return response;
    }
    // 检查是否声明了 Anthropic 原生 WebSearch 工具。
    websearch::strip_native_web_search_tools_without_query(&mut payload);
    // Forced model mapping: the client expects the model to run its own searches and cite them,
    // so the model-driven mode is the default there unless a route sets it explicitly.
    let model_driven_websearch_enabled = runtime_config
        .route_features_for(&endpoint)
        .model_driven_web_search
        || (model_resolution.forced.is_some()
            && websearch_supported_for_profile(runtime_config.compat_profile)
            && !runtime_config
                .route_features
                .defaults
                .model_driven_web_search
            && !runtime_config
                .route_features
                .model_driven_web_search_configured_for(&endpoint));
    if model_driven_websearch_enabled && websearch::ensure_claude_code_web_search_tool(&mut payload)
    {
        tracing::info!(
            endpoint,
            "bridged Claude Code client-side WebSearch request to native server-side tool"
        );
    }
    if websearch::has_native_web_search_tool(&payload) {
        if !websearch_supported_for_profile(runtime_config.compat_profile) {
            let response = envelope::error_response(
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "The web_search tool is not supported for this request.",
            );
            record_pre_usage_rejection_for_request(
                attribution.as_ref(),
                RequestRejectionReason::WebSearchUnsupported,
                &endpoint,
                &response,
                &payload,
                Some(&model_resolution),
            );
            return response;
        }
        tracing::info!(
            native_websearch_tool_count = payload.tools.as_ref().map_or(0, Vec::len),
            native_websearch_pure_tool = websearch::has_web_search_tool(&payload),
            native_websearch_mixed_tools = websearch::has_mixed_native_web_search_tool(&payload),
            native_websearch_unlisted_version =
                websearch::has_unlisted_native_web_search_tool_type(&payload),
            "detected native WebSearch tool request"
        );

        if let Some(external) = external_fallback.as_ref() {
            let request_id = inference_attempt_budget.request_id().to_string();
            let preflight_model = model_resolution
                .upstream_model
                .as_deref()
                .unwrap_or(payload.model.as_str());
            if let Some(response) = maybe_local_pool_preflight_external_response(
                Some(external),
                &request_id,
                Some(preflight_model),
            )
            .await
            {
                tracing::warn!(
                    request_id,
                    model = %payload.model,
                    upstream_model = %preflight_model,
                    "native WebSearch MCP skipped because local pool preflight routed request to external pool"
                );
                return response;
            }
        }

        // 估算输入 tokens
        let input_tokens = token::count_all_tokens(
            &payload.model,
            payload.system.as_deref(),
            &payload.messages,
            payload.tools.as_deref(),
        ) as i32;

        let websearch_cache_route = cache_route_for_local_request(
            cache_route.clone(),
            &payload,
            top_level_cache_control,
            model_resolution
                .upstream_model
                .as_deref()
                .unwrap_or(&payload.model),
        );
        let usage_context = prepare_usage_context_with_inference_attempt_budget(
            &state,
            websearch_cache_route,
            &endpoint,
            payload.stream,
            &payload,
            Some(model_resolution.clone()),
            None,
            None,
            input_tokens,
            inference_attempt_budget.clone(),
            request_api_key_id.clone(),
            top_level_cache_ttl,
            request_reports_thinking_token_estimates(&headers),
            runtime_config.thinking_policy.hides(
                &endpoint,
                &client_model,
                runtime_config.force_hide_thinking,
            ),
        );
        let request_id = usage_context.request_id.clone();
        let error_id = usage_context.error_id.clone();
        let attribution_sink = Arc::new(McpCallAttributionSink::default());
        // bounded_high_cache：websearch 与普通请求走同一条最终 usage 链路（reportedUsage 的
        // input / output 上下限与 output 放大、最终读写上限、上下限收口），下发与记录一致。
        // 其他策略保持原样下发估算值。
        let websearch_usage_shaper = (usage_context.prompt_cache_strategy_type
            == PromptCacheStrategyType::BoundedHighCache)
            .then(|| usage_context.clone());
        let websearch_usage_mapper: Option<websearch::SharedWebSearchUsageMapper> =
            websearch_usage_shaper.map(|context| {
                Arc::new(move |raw: super::cache::CacheUsage| {
                    context
                        .clone()
                        .attach_credential(None, None, false, false, Vec::new())
                        .canonical_reported_usage_for_success(raw, UsageSource::RequestEstimate)
                }) as websearch::SharedWebSearchUsageMapper
            });
        let model_driven = model_driven_websearch_enabled;
        usage_context.set_websearch_mode(if model_driven {
            "model_driven"
        } else {
            "template"
        });
        let mut usage_guard =
            WebSearchPreResponseUsageGuard::new(usage_context, attribution_sink.clone());
        if model_driven && let Some(forwarded) = forward_forced_websearch(&payload).await {
            return forwarded;
        }
        let outcome = if model_driven {
            // Boxed: the loop owns its context and nests several model calls, and inlining that
            // future into this handler would grow every request's future (and overflow small
            // debug-build stacks).
            Box::pin(model_driven_websearch::run(
                model_driven_websearch::ModelDrivenWebSearchContext {
                    state: state.clone(),
                    provider,
                    payload: payload.clone(),
                    display_model: client_model.clone(),
                    endpoint: endpoint.clone(),
                    runtime_config: runtime_config.clone(),
                    cache_route: cache_route.clone(),
                    model_resolution: model_resolution.clone(),
                    usage_mapper: websearch_usage_mapper,
                    inference_attempt_budget,
                    attribution_sink,
                    identity_output_guard: identity_output_guard_applies(
                        &state,
                        &endpoint,
                        payload.stream,
                    ) || model_resolution.forced.is_some(),
                    request_id: request_id.clone(),
                    error_id: error_id.clone(),
                },
            ))
            .await
        } else {
            websearch::handle_websearch_request(websearch::WebSearchRequestContext {
                provider,
                payload: &payload,
                display_model: &client_model,
                input_tokens,
                usage_mapper: websearch_usage_mapper.as_deref(),
                inference_attempt_budget,
                attribution_sink,
                request_id: &request_id,
                error_id: &error_id,
            })
            .await
        };
        let usage_context = usage_guard.take();
        return match outcome {
            websearch::WebSearchOutcome::Control(control) => {
                if control.to.is_none() {
                    usage_context
                        .attach_credential(None, None, false, false, Vec::new())
                        .record_websearch_failure(
                            control.response(&request_id).status(),
                            control.public_type(),
                            "pool_screening_control",
                        );
                }
                return control.response(&request_id);
            }
            websearch::WebSearchOutcome::StreamingSuccess {
                response,
                completion,
                attribution,
            } => {
                let usage_context = usage_context.attach_credential(
                    attribution.credential_id,
                    attribution.credential_label,
                    false,
                    false,
                    attribution.attempts,
                );
                wrap_model_driven_websearch_stream(
                    response,
                    usage_context,
                    completion,
                    &client_model,
                )
            }
            websearch::WebSearchOutcome::Success {
                response,
                raw_input_tokens,
                output_tokens,
                reported_usage,
                attribution,
                web_search_requests,
            } => {
                usage_context.set_web_search_requests(web_search_requests);
                let usage_context = usage_context.attach_credential(
                    attribution.credential_id,
                    attribution.credential_label,
                    false,
                    false,
                    attribution.attempts,
                );
                let raw_usage = super::cache::CacheUsage {
                    total_input_tokens: raw_input_tokens.max(0),
                    input_tokens: raw_input_tokens.max(0),
                    output_tokens: output_tokens.max(0),
                    cache_creation_input_tokens: 0,
                    cache_read_input_tokens: 0,
                    cache_creation_5m_input_tokens: 0,
                    cache_creation_1h_input_tokens: 0,
                };
                let usage = WebSearchRecordedUsage {
                    reported: reported_usage,
                    raw: raw_usage,
                };
                if payload.stream {
                    wrap_websearch_stream_usage_record(response, usage_context, usage, None)
                } else {
                    usage_context.request.set_downstream_stop_reason("end_turn");
                    usage_context
                        .request
                        .latency
                        .inference_attempt_budget
                        .mark_downstream_committed();
                    usage_context.record_success_reported_with_metering(
                        usage.reported,
                        UsageSource::RequestEstimate,
                        Some(usage.raw),
                        None,
                    );
                    response
                }
            }
            websearch::WebSearchOutcome::Failure {
                response,
                error_type,
                internal_reason,
                attribution,
                tool_error,
            } => {
                if let Some(external_response) =
                    maybe_external_fallback_after_websearch_mcp_failure(
                        external_fallback.as_ref(),
                        &request_id,
                        internal_reason,
                        &attribution,
                    )
                    .await
                {
                    return external_response;
                }
                if let Some(tool_error) = tool_error {
                    let tool_error_code = tool_error.error_code;
                    let tool_error_internal_reason = tool_error.internal_reason;
                    let error_metadata = websearch_tool_error_metadata(
                        &attribution,
                        tool_error_internal_reason,
                        tool_error_code,
                    );
                    let usage_context = usage_context.attach_credential(
                        attribution.credential_id,
                        attribution.credential_label,
                        false,
                        false,
                        attribution.attempts,
                    );
                    let usage = WebSearchRecordedUsage {
                        reported: tool_error.reported_usage,
                        raw: super::cache::CacheUsage {
                            total_input_tokens: input_tokens.max(0),
                            input_tokens: input_tokens.max(0),
                            output_tokens: tool_error.output_tokens.max(0),
                            cache_creation_input_tokens: 0,
                            cache_read_input_tokens: 0,
                            cache_creation_5m_input_tokens: 0,
                            cache_creation_1h_input_tokens: 0,
                        },
                    };
                    if payload.stream {
                        return wrap_websearch_stream_usage_record(
                            tool_error.response,
                            usage_context.with_error_metadata(error_metadata),
                            usage,
                            Some((tool_error_code, tool_error_internal_reason)),
                        );
                    }
                    usage_context.request.set_downstream_stop_reason("end_turn");
                    usage_context
                        .request
                        .latency
                        .inference_attempt_budget
                        .mark_downstream_committed();
                    usage_context
                        .with_error_metadata(error_metadata)
                        .record_websearch_tool_error_success(
                            usage,
                            tool_error_code,
                            tool_error_internal_reason,
                        );
                    return tool_error.response;
                }
                let error_metadata = websearch_error_metadata(&attribution, internal_reason);
                let usage_context = usage_context.attach_credential(
                    attribution.credential_id,
                    attribution.credential_label,
                    false,
                    false,
                    attribution.attempts,
                );
                usage_context
                    .with_error_metadata(error_metadata)
                    .record_websearch_failure(response.status(), error_type, internal_reason);
                response
            }
        };
    }

    let local_cache_route = cache_route_for_local_request(
        cache_route,
        &payload,
        top_level_cache_control,
        model_resolution
            .upstream_model
            .as_deref()
            .unwrap_or(&payload.model),
    );
    let request_simulation_mode =
        prompt_cache_simulation_mode_for_policy(&local_cache_route.policy);
    let cache_type = local_cache_route.policy.cache_type;
    let native_reasoning_capability = model_resolution
        .upstream_model
        .as_deref()
        .map(|model| {
            let capability_cohort_keys = provider.model_capability_cohort_keys();
            state
                .model_capabilities
                .reasoning_capability_state_for(model, &capability_cohort_keys)
        })
        .unwrap_or(KiroReasoningCapabilityState::Unknown);
    let prepare_has_documents = local_body_pipeline::payload_has_documents(&payload);
    let prepare_result = local_body_pipeline::run_cpu_heavy_in_place(
        request_body_bytes,
        prepare_has_documents,
        || {
            local_body_pipeline::prepare(
                &endpoint,
                &payload,
                &runtime_config,
                &local_cache_route,
                &model_resolution,
                native_reasoning_capability,
            )
        },
    );
    let mut prepared_local = match prepare_result {
        Ok(prepared) => prepared,
        Err(error) => {
            record_pre_usage_rejection_with_metadata_for_request(
                attribution.as_ref(),
                RequestRejectionReason::LocalBodyPrepare,
                &endpoint,
                &error.response,
                Some(error.error_metadata.clone()),
                &payload,
                Some(&model_resolution),
            );
            return error.response;
        }
    };
    if inference_attempt_budget
        .forced_dispatch
        .get()
        .is_some_and(|plan| plan.is_rerouted())
    {
        let conversation = &mut prepared_local.kiro_request.conversation_state;
        conversation.conversation_id = uuid::Uuid::new_v4().to_string();
        conversation.agent_continuation_id = Some(uuid::Uuid::new_v4().to_string());
        prepared_local.conversation_id = conversation.conversation_id.clone();
        prepared_local.request_body = serialize_kiro_request(&prepared_local.kiro_request)
            .expect("prepared Kiro request remains serializable after identity refresh");
    }
    let local_body_pipeline::PreparedLocalKiroBody {
        request_body,
        kiro_request,
        conversation_id,
        input_tokens,
        payload_breakdown,
        payload_guard_report,
        payload_guard_elapsed,
        thinking_enabled,
        tool_name_map,
        tool_schema_key_map,
        known_tool_names,
        response_tool_policy,
        initial_tool_history_repair,
        warnings_header,
        extract_xml_thinking,
        too_long_retry,
        cache_point_retry,
        applied_injections,
    } = prepared_local;
    // Computer-use coordinates refer to the screenshot the model saw; when the proxy downscaled
    // the latest one, map them back to the client's original screenshot.
    let mut response_tool_policy = response_tool_policy;
    response_tool_policy.set_screenshot_scale(
        parsed_body_report
            .multimodal
            .as_ref()
            .and_then(|report| report.latest_screenshot_scale),
    );
    let request_capture = request_capture_client_body
        .as_ref()
        .and_then(|client_body| {
            super::request_capture::RequestCaptureSeed::new(
                &runtime_config.request_capture,
                client_body,
                &request_body,
                payload.tool_choice.as_ref(),
                applied_injections.contains(&crate::model::config::InjectionId::ToolChoicePrefix),
                applied_injections.iter().map(|id| id.as_str()).collect(),
            )
        });

    let mut usage_context = prepare_usage_context_with_inference_attempt_budget(
        &state,
        local_cache_route,
        &endpoint,
        payload.stream,
        &payload,
        Some(model_resolution.clone()),
        Some(conversation_id.clone()),
        prompt_cache_scope_conversation_id(cache_type, request_simulation_mode, &payload),
        input_tokens,
        inference_attempt_budget.clone(),
        request_api_key_id,
        top_level_cache_ttl,
        request_reports_thinking_token_estimates(&headers),
        runtime_config.thinking_policy.hides(
            &endpoint,
            &client_model,
            runtime_config.force_hide_thinking,
        ),
    );
    usage_context.request_capture = request_capture;
    if let Some(repair) = initial_tool_history_repair {
        usage_context.merge_error_metadata(Some(json!({"initialToolHistoryRepair":repair})));
    }
    if let Some(report) = payload_guard_report.clone() {
        usage_context = usage_context.with_payload_diagnostics(payload_breakdown, report);
    }
    if let Some(elapsed) = payload_guard_elapsed {
        usage_context.mark_payload_guard_latency(elapsed);
    }
    let capacity_weight_units =
        capacity_weight_units_for_local_request(provider.as_ref(), input_tokens);
    let code_execution = super::code_execution::request_config(
        &payload,
        &endpoint,
        &runtime_config.body_conversion.code_execution,
    );
    usage_context.set_capacity_weight_units(capacity_weight_units);
    crate::diagnostics::capture::record("client_request", Some(&usage_context.request_id), || {
        serde_json::json!({
            "route": "local",
            "endpoint": endpoint,
            "requestedModel": payload.model,
            "upstreamModel": model_resolution.upstream_model,
            "stream": payload.stream,
            "conversationId": conversation_id,
            "requestApiKeyId": usage_context.request_api_key_id,
            "ingressId": ingress_id,
            "headers": crate::diagnostics::capture::http_headers_json(&headers),
            "rawBody": capture_bodies
                .as_ref()
                .map(|(raw, _)| crate::diagnostics::capture::body_json(raw)),
            "effectiveBody": capture_bodies
                .as_ref()
                .filter(|(raw, effective)| raw != effective)
                .map(|(_, effective)| crate::diagnostics::capture::body_json(effective)),
        })
    });

    // Covers the time spent waiting for a credential and for the upstream headers: if the
    // client disconnects then, this future is dropped before any usage record exists.
    let pre_response_usage_guard = LocalPreResponseUsageGuard::new(
        usage_context.clone(),
        inference_attempt_budget.attribution(),
    );
    let mut response = if payload.stream {
        let claude_code_noop_delta_keepalive =
            should_use_claude_code_noop_delta_keepalive(request_user_agent(&headers));
        // 流式响应。Boxed: the stream and non-stream handlers each hold a large future; inlined,
        // both would sit in this handler's future (and overflow small debug-build stacks).
        Box::pin(handle_stream_request(
            provider.clone(),
            &request_body,
            kiro_request,
            &payload.model,
            model_resolution
                .upstream_model
                .as_deref()
                .unwrap_or(&payload.model),
            input_tokens,
            usage_context.context_window_tokens,
            thinking_enabled || usage_context.force_hide_thinking,
            extract_xml_thinking || usage_context.force_hide_thinking,
            runtime_config.body_conversion.synthetic_thinking_signatures
                && runtime_config.compat_profile.allows_unsigned_thinking(),
            runtime_config.body_conversion.official_thinking_timeline,
            tool_name_map,
            tool_schema_key_map,
            known_tool_names,
            response_tool_policy,
            code_execution.clone(),
            usage_context,
            attribution,
            warnings_header,
            too_long_retry,
            cache_point_retry,
            external_fallback,
            runtime_config.kiro_upstream_stream_idle_timeout_secs,
            LocalStreamRetryConfig::from_runtime_config(&runtime_config, &local_injections),
            capacity_weight_units,
            claude_code_noop_delta_keepalive,
            runtime_config.stream_keepalive_interval_secs,
            runtime_config.stream_pre_output_hold_secs,
            runtime_config.stream_first_output_timeout_secs,
            runtime_config.kiro_upstream_stream_max_duration_secs,
        ))
        .await
    } else {
        // 非流式响应：仅在配置开启时提取 thinking 块
        let extract_thinking = should_extract_unsigned_thinking(&runtime_config, thinking_enabled)
            || usage_context.force_hide_thinking;
        Box::pin(handle_non_stream_request(
            provider.clone(),
            &request_body,
            &kiro_request,
            &payload.model,
            model_resolution
                .upstream_model
                .as_deref()
                .unwrap_or(&payload.model),
            input_tokens,
            thinking_enabled,
            extract_thinking,
            runtime_config.body_conversion.synthetic_thinking_signatures
                && runtime_config.compat_profile.allows_unsigned_thinking(),
            tool_name_map,
            tool_schema_key_map,
            known_tool_names,
            response_tool_policy,
            code_execution,
            usage_context,
            attribution,
            warnings_header,
            too_long_retry,
            cache_point_retry,
            external_fallback,
            LocalStreamRetryConfig::from_runtime_config(&runtime_config, &local_injections),
            capacity_weight_units,
        ))
        .await
    };
    pre_response_usage_guard.disarm();
    if let Some(no_local_candidate) = response.extensions_mut().remove::<NoLocalCandidate>()
        && response.status() == StatusCode::SERVICE_UNAVAILABLE
        && inference_attempt_budget.snapshot().consumed == 0
        && inference_attempt_budget.auxiliary_snapshot().consumed == 0
    {
        let external = &runtime_config.external_pools;
        let fallback_allowed = match no_local_candidate.scheduler_kind {
            LocalSchedulerErrorKind::AllDisabled => external.fallback_on_no_available_credentials,
            LocalSchedulerErrorKind::NoModelCompatible => external.fallback_on_unsupported_model,
            _ => false,
        };
        // Other paths can force a different local model or require direct external
        // dispatch even when this route's normal fallback is disabled.
        let dispatch_model = model_resolution
            .upstream_model
            .as_deref()
            .unwrap_or(&payload.model);
        let no_local = !runtime_config.forced_model_mapping.any_route_enabled()
            && local_pool_has_no_model_candidate_on_any_route(provider.as_ref(), dispatch_model);
        let external_stop = if external.external_pools_enabled
            && let Some(manager) = state.external_pool_manager.as_ref()
        {
            let wait_secs =
                (no_local && fallback_allowed && external.external_pool_route_allowed(&endpoint))
                    .then(|| external.effective_dispatch_max_wait_secs());
            manager
                .confirm_external_retry_stop(&client_model, &endpoint, wait_secs)
                .await
        } else {
            Some((envelope::GatewayRetryStop::Source, None))
        };
        if no_local && let Some((envelope::GatewayRetryStop::Source, retry_after)) = external_stop {
            envelope::GatewayRetryStop::Source.apply(response.headers_mut());
            if let Some(seconds) = retry_after {
                response
                    .headers_mut()
                    .insert(axum::http::header::RETRY_AFTER, seconds.into());
            }
        } else if external_stop.is_some()
            || !fallback_allowed
            || !external.external_pool_route_allowed(&endpoint)
        {
            envelope::GatewayRetryStop::Route.apply(response.headers_mut());
        }
    }
    response
}

fn local_pool_has_no_model_candidate_on_any_route(provider: &KiroProvider, model: &str) -> bool {
    matches!(
        provider
            .local_pool_route_state_cached_for_route(Some(model), None)
            .kind,
        LocalPoolRouteStateKind::NoCredentials
            | LocalPoolRouteStateKind::AllDisabled
            | LocalPoolRouteStateKind::NoModelCompatible
    )
}

async fn call_api_stream_maybe_fail_fast(
    provider: &Arc<KiroProvider>,
    request_body: &str,
    kiro_request: Option<&KiroRequest>,
    request_id: Option<&str>,
    external_fallback: Option<&ExternalFallbackContext>,
    capacity_weight_units: u32,
    dispatch_model_filter: Option<&str>,
    inference_attempt_budget: Arc<InferenceAttemptBudget>,
) -> anyhow::Result<crate::kiro::provider::KiroStreamResponse> {
    inference_attempt_budget.begin_retry_dispatch();
    within_first_output_deadline(
        inference_attempt_budget.as_ref(),
        Box::pin(call_api_stream_maybe_fail_fast_within_attempt(
            provider,
            request_body,
            kiro_request,
            request_id,
            external_fallback,
            capacity_weight_units,
            dispatch_model_filter,
            inference_attempt_budget.clone(),
        )),
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn call_api_stream_maybe_fail_fast_within_attempt(
    provider: &Arc<KiroProvider>,
    request_body: &str,
    kiro_request: Option<&KiroRequest>,
    request_id: Option<&str>,
    external_fallback: Option<&ExternalFallbackContext>,
    capacity_weight_units: u32,
    dispatch_model_filter: Option<&str>,
    inference_attempt_budget: Arc<InferenceAttemptBudget>,
) -> anyhow::Result<crate::kiro::provider::KiroStreamResponse> {
    if let Some(control) = inference_attempt_budget.pool_control() {
        return Err(control.into());
    }
    let target_local = inference_attempt_budget
        .pool_screening()
        .and_then(|p| p.target())
        == Some(super::pool_screening::PoolSide::Local);
    let (acquire_mode, preserve_external_attempt) = if target_local {
        (AcquireMode::WaitForCapacity, false)
    } else if let Some(external) = external_fallback {
        external.local_attempt_policy().await
    } else {
        (AcquireMode::WaitForCapacity, false)
    };
    if let Some(external) = external_fallback {
        external.configure_local_retry_handoff(inference_attempt_budget.as_ref());
    }
    let acquire_mode =
        clamp_acquire_mode_to_dispatch_deadline(acquire_mode, inference_attempt_budget.as_ref());
    if let Some(kiro_request) =
        kiro_request.filter(|request| request.conversation_state.has_history_reasoning_content())
    {
        return provider
            .call_api_stream_with_request_id_and_thinking_signature_retry(
                request_body,
                request_id,
                acquire_mode,
                capacity_weight_units,
                dispatch_model_filter,
                inference_attempt_budget,
                preserve_external_attempt,
                None,
                move || build_thinking_signature_retry_body(kiro_request),
            )
            .await;
    }
    provider
        .call_api_stream_with_request_id_and_attempt_budget(
            request_body,
            request_id,
            acquire_mode,
            capacity_weight_units,
            dispatch_model_filter,
            inference_attempt_budget,
            preserve_external_attempt,
        )
        .await
}

async fn call_api_maybe_fail_fast(
    provider: &Arc<KiroProvider>,
    request_body: &str,
    kiro_request: Option<&KiroRequest>,
    request_id: Option<&str>,
    external_fallback: Option<&ExternalFallbackContext>,
    capacity_weight_units: u32,
    dispatch_model_filter: Option<&str>,
    inference_attempt_budget: Arc<InferenceAttemptBudget>,
) -> anyhow::Result<crate::kiro::provider::KiroApiResponse> {
    inference_attempt_budget.begin_retry_dispatch();
    within_first_output_deadline(
        inference_attempt_budget.as_ref(),
        Box::pin(call_api_maybe_fail_fast_within_attempt(
            provider,
            request_body,
            kiro_request,
            request_id,
            external_fallback,
            capacity_weight_units,
            dispatch_model_filter,
            inference_attempt_budget.clone(),
        )),
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn call_api_maybe_fail_fast_within_attempt(
    provider: &Arc<KiroProvider>,
    request_body: &str,
    kiro_request: Option<&KiroRequest>,
    request_id: Option<&str>,
    external_fallback: Option<&ExternalFallbackContext>,
    capacity_weight_units: u32,
    dispatch_model_filter: Option<&str>,
    inference_attempt_budget: Arc<InferenceAttemptBudget>,
) -> anyhow::Result<crate::kiro::provider::KiroApiResponse> {
    if let Some(control) = inference_attempt_budget.pool_control() {
        return Err(control.into());
    }
    let target_local = inference_attempt_budget
        .pool_screening()
        .and_then(|p| p.target())
        == Some(super::pool_screening::PoolSide::Local);
    let (acquire_mode, preserve_external_attempt) = if target_local {
        (AcquireMode::WaitForCapacity, false)
    } else if let Some(external) = external_fallback {
        external.local_attempt_policy().await
    } else {
        (AcquireMode::WaitForCapacity, false)
    };
    if let Some(external) = external_fallback {
        external.configure_local_retry_handoff(inference_attempt_budget.as_ref());
    }
    let acquire_mode =
        clamp_acquire_mode_to_dispatch_deadline(acquire_mode, inference_attempt_budget.as_ref());
    if let Some(kiro_request) =
        kiro_request.filter(|request| request.conversation_state.has_history_reasoning_content())
    {
        return provider
            .call_api_with_context_with_request_id_and_thinking_signature_retry(
                request_body,
                request_id,
                acquire_mode,
                capacity_weight_units,
                dispatch_model_filter,
                inference_attempt_budget,
                preserve_external_attempt,
                None,
                move || build_thinking_signature_retry_body(kiro_request),
            )
            .await;
    }
    provider
        .call_api_with_context_with_request_id_and_attempt_budget(
            request_body,
            request_id,
            acquire_mode,
            capacity_weight_units,
            dispatch_model_filter,
            inference_attempt_budget,
            preserve_external_attempt,
        )
        .await
}

fn build_thinking_signature_retry_body(request: &KiroRequest) -> anyhow::Result<String> {
    let mut retry_request = request.clone();
    let removed = retry_request
        .conversation_state
        .clear_history_reasoning_content_for_compatibility_retry();
    if removed == 0 {
        anyhow::bail!("thinking signature retry request has no historical reasoningContent");
    }
    serialize_kiro_request(&retry_request).map_err(|error| anyhow::anyhow!(error.to_string()))
}

async fn maybe_forward_external_after_local_error(
    external_fallback: Option<&ExternalFallbackContext>,
    request_id: &str,
    message: &str,
    attempts: Vec<KiroCredentialAttempt>,
) -> Option<Response> {
    external_fallback?
        .fallback_after_local_error(request_id, message, attempts)
        .await
}

async fn maybe_external_fallback_after_local_error_outcome(
    external_fallback: Option<&ExternalFallbackContext>,
    request_id: &str,
    message: &str,
    call_failure_kind: Option<KiroCallFailureKind>,
    scheduler_error_kind: Option<LocalSchedulerErrorKind>,
    attempts: Vec<KiroCredentialAttempt>,
) -> Option<ExternalPoolForwardOutcome> {
    external_fallback?
        .fallback_after_local_error_outcome(
            request_id,
            message,
            call_failure_kind,
            scheduler_error_kind,
            attempts,
        )
        .await
}

async fn maybe_external_fallback_after_local_error_outcome_with_diagnostics(
    external_fallback: Option<&ExternalFallbackContext>,
    request_id: &str,
    message: &str,
    call_failure_kind: Option<KiroCallFailureKind>,
    scheduler_error_kind: Option<LocalSchedulerErrorKind>,
    classification_attempts: Vec<KiroCredentialAttempt>,
    diagnostic_attempts: Vec<KiroCredentialAttempt>,
) -> Option<ExternalPoolForwardOutcome> {
    external_fallback?
        .fallback_after_local_error_outcome_with_diagnostics(
            request_id,
            message,
            call_failure_kind,
            scheduler_error_kind,
            classification_attempts,
            diagnostic_attempts,
        )
        .await
}

async fn maybe_local_pool_preflight_external_response(
    external_fallback: Option<&ExternalFallbackContext>,
    request_id: &str,
    model: Option<&str>,
) -> Option<Response> {
    let preflight =
        maybe_local_pool_preflight_external_outcome(external_fallback, request_id, model).await?;
    Some(match preflight.outcome {
        ExternalPoolForwardOutcome::Response(response) => response,
        ExternalPoolForwardOutcome::Control(control) => control.response(request_id),
        ExternalPoolForwardOutcome::FinalError(err) => err.into_response(request_id),
    })
}

async fn maybe_local_pool_preflight_external_outcome(
    external_fallback: Option<&ExternalFallbackContext>,
    request_id: &str,
    model: Option<&str>,
) -> Option<LocalPoolPreflightExternalOutcome> {
    external_fallback?
        .local_pool_preflight_outcome(request_id, model)
        .await
}

async fn maybe_local_pool_preflight_external_outcome_for_local_request(
    external_fallback: Option<&ExternalFallbackContext>,
    request_id: &str,
    model: Option<&str>,
) -> Option<LocalPoolPreflightExternalOutcome> {
    if let Some(failure) =
        external_fallback.and_then(|external| external.raw_preflight_failure.as_ref())
    {
        tracing::warn!(
            request_id,
            local_fallback_reason = %failure.local_reason,
            external_status = failure.error.status.as_u16(),
            external_error_type = %failure.error.route_error_type,
            external_attempt_count = failure.error.attempts.len(),
            "using raw external preflight final error to drive parsed local rescue"
        );
        return Some(LocalPoolPreflightExternalOutcome {
            outcome: ExternalPoolForwardOutcome::FinalError(failure.error.clone()),
            local_reason: failure.local_reason.clone(),
        });
    }
    maybe_local_pool_preflight_external_outcome(external_fallback, request_id, model).await
}

fn websearch_mcp_external_fallback_signal(
    internal_reason: &str,
    attribution: &McpCallAttribution,
) -> Option<(&'static str, Option<KiroCallFailureKind>)> {
    if internal_reason == "websearch_mcp_scheduler_unavailable" {
        if let Some(selection_failure) = attribution.selection_failure.as_ref() {
            return match selection_failure.primary_reason {
                AccountRejectReason::NoAccounts => Some(("无可用凭据", None)),
                AccountRejectReason::Disabled
                | AccountRejectReason::MissingAuth
                | AccountRejectReason::HealthBlocked => Some(("所有账号已禁用", None)),
                AccountRejectReason::ModelNotSupported | AccountRejectReason::RouteNotAllowed => {
                    Some(("模型不支持", None))
                }
                AccountRejectReason::ProxyUnavailable => Some(("所有账号代理不可用", None)),
                AccountRejectReason::RpmLimited => Some(("429 rate limit", None)),
                AccountRejectReason::AccountConcurrencyFull
                | AccountRejectReason::GlobalConcurrencyFull => Some(("并发槽位已满", None)),
                AccountRejectReason::CooldownActive
                | AccountRejectReason::RefreshInProgress
                | AccountRejectReason::RefreshFailed => Some(("临时冷却", None)),
                AccountRejectReason::RiskCircuitOpen => Some((
                    "本地账号池风险保护已打开",
                    Some(KiroCallFailureKind::LocalPoolRiskCircuitOpen),
                )),
                AccountRejectReason::StickyTargetUnavailable => Some(("临时排除", None)),
                AccountRejectReason::Unknown
                    if selection_failure.stage == SelectionFailureStage::DispatchQueue =>
                {
                    Some(("Redis 调度协调状态不可用", None))
                }
                AccountRejectReason::Unknown => Some(("本地账号调度容量暂不可用", None)),
            };
        }
        return Some(("Redis 调度协调状态不可用", None));
    }
    match internal_reason {
        "websearch_auxiliary_attempt_limit" => Some((
            "WebSearch MCP auxiliary attempts exhausted",
            Some(KiroCallFailureKind::AuxiliaryAttemptsExhausted),
        )),
        "websearch_auxiliary_concurrency" => Some((
            "WebSearch MCP auxiliary concurrency saturated",
            Some(KiroCallFailureKind::AuxiliaryConcurrencySaturated),
        )),
        "websearch_mcp_rate_limit" => Some(("WebSearch MCP 429 rate limit", None)),
        "websearch_mcp_timeout" | "websearch_mcp_body_timeout" => {
            Some(("WebSearch MCP 504 timeout", None))
        }
        "websearch_mcp_body_read" => Some(("WebSearch MCP network body read failure", None)),
        "websearch_mcp_upstream_error" => Some(("WebSearch MCP 503 upstream_error", None)),
        _ => None,
    }
}

async fn maybe_external_fallback_after_websearch_mcp_failure(
    external_fallback: Option<&ExternalFallbackContext>,
    request_id: &str,
    internal_reason: &str,
    attribution: &McpCallAttribution,
) -> Option<Response> {
    let (message, call_failure_kind) =
        websearch_mcp_external_fallback_signal(internal_reason, attribution)?;
    let attempts = attribution.attempts.clone();
    let outcome = maybe_external_fallback_after_local_error_outcome_with_diagnostics(
        external_fallback,
        request_id,
        message,
        call_failure_kind,
        None,
        attempts.clone(),
        attempts,
    )
    .await?;
    Some(match outcome {
        ExternalPoolForwardOutcome::Response(response) => response,
        ExternalPoolForwardOutcome::Control(control) => control.response(request_id),
        ExternalPoolForwardOutcome::FinalError(err) => err.into_response(request_id),
    })
}

fn local_rescue_reason_after_external_route_error(
    route_subtype: UsageRouteSubtype,
    config: &ExternalPoolsConfig,
    err: &ExternalPoolFinalError,
    local_fallback_reason: Option<&str>,
    current_local_dispatchable: Option<usize>,
) -> Option<&'static str> {
    if err.is_authoritative_request_refusal() {
        return None;
    }
    // `ExternalDirectPolicy` is strict direct mode: external-pool failover is
    // allowed inside the external manager, but local credentials are never a
    // fallback for this route subtype.
    if route_subtype == UsageRouteSubtype::ExternalDirectPolicy {
        return None;
    }
    if !external_route_subtype_allows_local_rescue(route_subtype) {
        return None;
    }
    if !config.external_pool_local_rescue_enabled {
        return None;
    }
    if local_fallback_reason_blocks_local_rescue(local_fallback_reason, current_local_dispatchable)
    {
        return None;
    }
    if err.is_rate_limit() {
        return config
            .external_pool_local_rescue_on_rate_limit
            .then_some("external_rate_limit");
    }
    if err.is_timeout_like() {
        return config
            .external_pool_local_rescue_on_timeout
            .then_some("external_timeout");
    }
    if err.is_capacity_like() {
        return config
            .external_pool_local_rescue_on_capacity
            .then_some("external_capacity");
    }
    if err.is_public_invalid_request() {
        return Some("external_bad_request");
    }
    Some("external_error")
}

#[cfg(test)]
fn local_rescue_reason_after_external_error(
    config: &ExternalPoolsConfig,
    err: &ExternalPoolFinalError,
    local_fallback_reason: Option<&str>,
    current_local_dispatchable: Option<usize>,
) -> Option<&'static str> {
    local_rescue_reason_after_external_route_error(
        UsageRouteSubtype::ExternalFallbackAfterLocalAttempts,
        config,
        err,
        local_fallback_reason,
        current_local_dispatchable,
    )
}

fn external_route_subtype_allows_local_rescue(route_subtype: UsageRouteSubtype) -> bool {
    matches!(
        route_subtype,
        UsageRouteSubtype::ExternalFallbackPreflight
            | UsageRouteSubtype::ExternalFallbackAfterLocalAttempts
    )
}

fn external_fallback_route_subtype_for_attempts(
    attempts: &[KiroCredentialAttempt],
) -> UsageRouteSubtype {
    if attempts.is_empty() {
        UsageRouteSubtype::ExternalFallbackPreflight
    } else {
        UsageRouteSubtype::ExternalFallbackAfterLocalAttempts
    }
}

fn local_fallback_reason_blocks_local_rescue(
    reason: Option<&str>,
    current_local_dispatchable: Option<usize>,
) -> bool {
    matches!(
        reason,
        Some(
            "local_no_credentials"
                | "local_all_disabled"
                | "local_proxy_blocked"
                | "local_no_model_compatible"
                | "local_all_cooling_down"
                | "local_scheduler_redis_degraded"
                | "local_pool_risk_circuit_open"
                | "local_transient_exhausted"
                | "local_request_body_invalid"
                | "local_request_excluded_all"
                | "no_available_credentials"
                | "unsupported_model"
        )
    ) || match reason {
        Some(
            "local_capacity_full"
            | "local_capacity_exhausted"
            | "local_attempt_reserved_for_fallback",
        ) => false,
        None => matches!(current_local_dispatchable, Some(0)),
        _ => false,
    }
}

fn budgeted_local_rescue_reason_after_external_route_error(
    route_subtype: UsageRouteSubtype,
    config: &ExternalPoolsConfig,
    err: &ExternalPoolFinalError,
    local_fallback_reason: Option<&str>,
    current_local_dispatchable: Option<usize>,
    inference_attempt_budget: &InferenceAttemptBudget,
) -> Option<&'static str> {
    if inference_attempt_budget.available_attempts(0) == 0 {
        return None;
    }
    local_rescue_reason_after_external_route_error(
        route_subtype,
        config,
        err,
        local_fallback_reason,
        current_local_dispatchable,
    )
}

#[cfg(test)]
fn budgeted_local_rescue_reason_after_external_error(
    config: &ExternalPoolsConfig,
    err: &ExternalPoolFinalError,
    local_fallback_reason: Option<&str>,
    current_local_dispatchable: Option<usize>,
    inference_attempt_budget: &InferenceAttemptBudget,
) -> Option<&'static str> {
    budgeted_local_rescue_reason_after_external_route_error(
        UsageRouteSubtype::ExternalFallbackAfterLocalAttempts,
        config,
        err,
        local_fallback_reason,
        current_local_dispatchable,
        inference_attempt_budget,
    )
}

/// Last-chance local retry after an external-pool final error.
///
/// This deliberately calls the provider-local `*_max_wait` entrypoint directly. Do not route this
/// through `call_api_stream_maybe_fail_fast`, `call_api_maybe_fail_fast`, or
/// `ExternalFallbackContext::*fallback*`; those paths can choose the external pool again.
async fn call_stream_local_rescue_after_external_error(
    provider: &Arc<KiroProvider>,
    request_body: &str,
    kiro_request: Option<&KiroRequest>,
    request_id: &str,
    external: &ExternalFallbackContext,
    capacity_weight_units: u32,
    dispatch_model_filter: Option<&str>,
) -> anyhow::Result<crate::kiro::provider::KiroStreamResponse> {
    external.inference_attempt_budget.begin_retry_dispatch();
    within_first_output_deadline(
        external.inference_attempt_budget.as_ref(),
        Box::pin(
            call_stream_local_rescue_after_external_error_within_attempt(
                provider,
                request_body,
                kiro_request,
                request_id,
                external,
                capacity_weight_units,
                dispatch_model_filter,
            ),
        ),
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn call_stream_local_rescue_after_external_error_within_attempt(
    provider: &Arc<KiroProvider>,
    request_body: &str,
    kiro_request: Option<&KiroRequest>,
    request_id: &str,
    external: &ExternalFallbackContext,
    capacity_weight_units: u32,
    dispatch_model_filter: Option<&str>,
) -> anyhow::Result<crate::kiro::provider::KiroStreamResponse> {
    let acquire_mode = clamp_acquire_mode_to_dispatch_deadline(
        AcquireMode::WaitForCapacityMax(Duration::from_secs(
            external.config.external_pool_local_rescue_max_wait_secs,
        )),
        external.inference_attempt_budget.as_ref(),
    );
    if let Some(kiro_request) =
        kiro_request.filter(|request| request.conversation_state.has_history_reasoning_content())
    {
        return provider
            .call_api_stream_with_request_id_and_thinking_signature_retry(
                request_body,
                Some(request_id),
                acquire_mode,
                capacity_weight_units,
                dispatch_model_filter,
                external.inference_attempt_budget.clone(),
                false,
                // The local rescue itself gets one normal send plus one same-credential
                // compatibility retry when historical reasoning has an invalid signature.
                Some(2),
                move || build_thinking_signature_retry_body(kiro_request),
            )
            .await;
    }
    provider
        .call_api_stream_with_request_id_and_attempt_budget_max_sends(
            request_body,
            Some(request_id),
            acquire_mode,
            capacity_weight_units,
            dispatch_model_filter,
            external.inference_attempt_budget.clone(),
            false,
            Some(1),
        )
        .await
}

/// Last-chance local retry after an external-pool final error.
///
/// This deliberately calls the provider-local `*_max_wait` entrypoint directly. Do not route this
/// through `call_api_stream_maybe_fail_fast`, `call_api_maybe_fail_fast`, or
/// `ExternalFallbackContext::*fallback*`; those paths can choose the external pool again.
async fn call_non_stream_local_rescue_after_external_error(
    provider: &Arc<KiroProvider>,
    request_body: &str,
    kiro_request: Option<&KiroRequest>,
    request_id: &str,
    external: &ExternalFallbackContext,
    capacity_weight_units: u32,
    dispatch_model_filter: Option<&str>,
) -> anyhow::Result<crate::kiro::provider::KiroApiResponse> {
    external.inference_attempt_budget.begin_retry_dispatch();
    within_first_output_deadline(
        external.inference_attempt_budget.as_ref(),
        Box::pin(
            call_non_stream_local_rescue_after_external_error_within_attempt(
                provider,
                request_body,
                kiro_request,
                request_id,
                external,
                capacity_weight_units,
                dispatch_model_filter,
            ),
        ),
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn call_non_stream_local_rescue_after_external_error_within_attempt(
    provider: &Arc<KiroProvider>,
    request_body: &str,
    kiro_request: Option<&KiroRequest>,
    request_id: &str,
    external: &ExternalFallbackContext,
    capacity_weight_units: u32,
    dispatch_model_filter: Option<&str>,
) -> anyhow::Result<crate::kiro::provider::KiroApiResponse> {
    let acquire_mode = clamp_acquire_mode_to_dispatch_deadline(
        AcquireMode::WaitForCapacityMax(Duration::from_secs(
            external.config.external_pool_local_rescue_max_wait_secs,
        )),
        external.inference_attempt_budget.as_ref(),
    );
    if let Some(kiro_request) =
        kiro_request.filter(|request| request.conversation_state.has_history_reasoning_content())
    {
        return provider
            .call_api_with_context_with_request_id_and_thinking_signature_retry(
                request_body,
                Some(request_id),
                acquire_mode,
                capacity_weight_units,
                dispatch_model_filter,
                external.inference_attempt_budget.clone(),
                false,
                // The local rescue itself gets one normal send plus one same-credential
                // compatibility retry when historical reasoning has an invalid signature.
                Some(2),
                move || build_thinking_signature_retry_body(kiro_request),
            )
            .await;
    }
    provider
        .call_api_with_context_with_request_id_and_attempt_budget_max_sends(
            request_body,
            Some(request_id),
            acquire_mode,
            capacity_weight_units,
            dispatch_model_filter,
            external.inference_attempt_budget.clone(),
            false,
            Some(1),
        )
        .await
}

#[derive(Clone)]
struct StreamContextTemplate {
    model: String,
    served_model: Option<String>,
    input_tokens: i32,
    context_window_tokens: i32,
    thinking_enabled: bool,
    extract_xml_thinking: bool,
    synthetic_thinking_signatures: bool,
    stream_start_usage_estimate: bool,
    strip_antml_namespace: bool,
    proactive_thinking_block: bool,
    official_thinking_timeline: bool,
    tool_name_map: HashMap<String, String>,
    tool_schema_key_map: ToolSchemaKeyMap,
    known_tool_names: HashSet<String>,
    response_tool_policy: ResponseToolPolicy,
    code_execution: Option<CodeExecutionConfig>,
}

impl StreamContextTemplate {
    fn build(&self, credential_usage: &CredentialUsageContext) -> (StreamContext, Vec<SseEvent>) {
        let mut ctx = StreamContext::new_with_simulation_with_known_tools(
            &self.model,
            self.input_tokens,
            self.context_window_tokens,
            self.thinking_enabled,
            self.extract_xml_thinking,
            self.tool_name_map.clone(),
            self.tool_schema_key_map.clone(),
            self.known_tool_names.clone(),
            credential_usage.request.simulated_usage,
            credential_usage.request.simulation_mode,
        );
        ctx.set_response_tool_policy(&self.response_tool_policy);
        ctx.set_initial_tool_input_request_start(credential_usage.request.started_at);
        ctx.set_code_execution(self.code_execution.clone());
        ctx.set_synthetic_thinking_signatures(self.synthetic_thinking_signatures);
        ctx.set_stream_start_usage_estimate(self.stream_start_usage_estimate);
        ctx.set_strip_antml_namespace(self.strip_antml_namespace);
        ctx.set_proactive_thinking_block(self.proactive_thinking_block);
        ctx.set_official_thinking_timeline(self.official_thinking_timeline);
        ctx.set_stop_sequences(credential_usage.request.stop_sequences.clone());
        ctx.set_force_hide_thinking(credential_usage.request.force_hide_thinking);
        ctx.set_omit_thinking_display(
            credential_usage.request.omit_thinking_display,
            credential_usage.request.report_thinking_token_estimates,
        );
        ctx.set_strip_injected_control_blocks(
            credential_usage.request.strip_injected_control_blocks,
        );
        ctx.set_identity_guard(
            credential_usage
                .request
                .identity_output_guard
                .then_some(IDENTITY_GUARD_FALLBACK),
        );
        ctx.set_signature_model(
            credential_usage
                .request
                .display_identity
                .as_ref()
                .map(|identity| identity.id.clone())
                .unwrap_or_else(|| self.model.clone()),
        );
        ctx.set_identity_guard_display(credential_usage.request.display_identity.clone());
        ctx.set_suppress_context_window_exceeded(
            credential_usage.request.display_identity.is_some(),
        );
        ctx.set_served_model(self.served_model.clone());
        ctx.set_interleaved_text_as_thinking(credential_usage.request.interleaved_text_as_thinking);

        ctx.set_reported_cache_usage_policy(credential_usage.request.reported_cache_usage_policy());
        ctx.set_local_prompt_cache_projection_enabled(
            credential_usage.request.uses_local_prompt_cache_strategy(),
        );
        ctx.set_stream_error_id(credential_usage.request.error_id.clone());
        if let Some(capture) = credential_usage
            .request
            .request_capture
            .as_ref()
            .filter(|capture| capture.wants_tool_choice())
        {
            ctx.enable_downstream_text_capture(capture.max_reply_bytes());
        }

        let initial_events =
            ctx.generate_initial_events_with_reported_usage_mapper(|reported_usage| {
                credential_usage.request.apply_cache_write_ttl(
                    credential_usage.initial_reported_usage_untimed(reported_usage),
                )
            });
        (ctx, initial_events)
    }
}

impl CredentialUsageContext {
    /// message_start usage before the route's cache TTL mode is applied.
    fn initial_reported_usage_untimed(
        &self,
        reported_usage: super::cache::CacheUsage,
    ) -> super::cache::CacheUsage {
        if self.request.kiro_rs_tool_plus.is_some() {
            let raw =
                super::cache::RawUsage::uncached(self.request.input_tokens, 0).to_cache_usage();
            return self.kiro_rs_tool_plus_reported_usage(
                reported_usage,
                UsageSource::LocalPromptCache,
                raw,
                false,
            );
        }
        let preview =
            self.preview_creation_frequency_control(reported_usage, UsageSource::LocalPromptCache);
        let raw = super::cache::RawUsage::uncached(self.request.input_tokens, 0).to_cache_usage();
        if self.uses_bounded_high_cache() {
            return self.shape_bounded_final_usage(preview, preview, raw, false);
        }
        let reported_policy = self.request.hit_shaping_reported_policy();
        let shaped = self.request.cache_hit_shaping.apply(
            preview,
            CacheHitShapingRequest {
                raw,
                creation_allowed: self.creation_allowed_after_control(preview),
                pricing: self
                    .request
                    .pricing_catalog
                    .model_pricing(self.request.pricing_model()),
                reported_policy: reported_policy.as_ref(),
            },
        );
        let constrained = self.constrain_cold_reported_usage(shaped, raw);
        self.request.apply_stable_segment_final_caps(constrained)
    }
}

#[derive(Clone)]
struct StreamRetryPlan {
    config: LocalStreamRetryConfig,
    provider: Arc<KiroProvider>,
    request_body: Arc<str>,
    kiro_request: Option<Arc<KiroRequest>>,
    request_id: String,
    external_fallback: Option<ExternalFallbackContext>,
    capacity_weight_units: u32,
    dispatch_model_filter: Option<String>,
    base_usage_context: RequestUsageContext,
    context_template: StreamContextTemplate,
}

struct SseStreamState {
    body_stream: BoxStream<'static, Result<Bytes, reqwest::Error>>,
    ctx: StreamContext,
    decoder: EventStreamDecoder,
    json_sniffer: JsonStreamErrorSniffer,
    finished: bool,
    completion: KiroStreamCompletion,
    usage_guard: StreamUsageGuard,
    ping_interval: tokio::time::Interval,
    keepalive_interval_secs: u64,
    /// Claude Code clients new enough to accept empty content deltas as keepalive.
    noop_delta_keepalive: bool,
    idle_deadline: Instant,
    stream_idle_timeout_secs: u64,
    /// When withheld downstream bytes are released (measured from the first attempt).
    pre_output_hold_deadline: Option<Instant>,
    first_output_timeout_secs: u64,
    /// Deadline for this attempt's first content event; cleared once content starts.
    first_output_deadline: Option<Instant>,
    /// When the response has run for `kiroUpstreamStreamMaxDurationSecs` (measured from the
    /// first attempt). A stream that trickles in just under the idle timeout would otherwise
    /// hold its credential slot forever.
    max_duration_deadline: Option<Instant>,
    max_duration_secs: u64,
    /// Marks that the usage-only request rewrite has been prepared.
    usage_only_retried: bool,
    initial_events: Vec<SseEvent>,
    downstream_committed: bool,
    retry_plan: Option<StreamRetryPlan>,
    empty_response_config: Option<LocalStreamRetryConfig>,
    attempt_number: u32,
    prior_attempts: Vec<KiroCredentialAttempt>,
    /// Set once a pre-output retry hands the request to the external pool. From then on the
    /// external SSE body is forwarded as-is and the external manager owns the usage record.
    external_passthrough: Option<BoxStream<'static, Result<Bytes, axum::Error>>>,
    /// Set when the stream fails before any byte reached the client. The HTTP response headers
    /// are still unsent then, so the caller answers with a JSON error and a 5xx status instead
    /// of a 200 stream carrying an error event.
    precommit_failure: Arc<std::sync::Mutex<Option<PrecommitStreamFailure>>>,
}

/// A stream failure that happened before anything was sent downstream.
#[derive(Debug, Clone)]
struct PrecommitStreamFailure {
    error_type: String,
    detail: String,
    empty_turn: bool,
    timeout_kind: Option<UpstreamTimeoutKind>,
}

impl SseStreamState {
    fn from_attempt(
        response: reqwest::Response,
        ctx: StreamContext,
        initial_events: Vec<SseEvent>,
        completion: KiroStreamCompletion,
        usage_guard: StreamUsageGuard,
        retry_plan: Option<StreamRetryPlan>,
        keepalive: StreamKeepalivePolicy,
    ) -> Self {
        let stream_idle_timeout_secs = keepalive.idle_timeout_secs;
        let upstream_content_type = response
            .headers()
            .get(REQWEST_CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .map(str::to_string);
        let empty_response_config = retry_plan.as_ref().map(|plan| plan.config.clone());
        let first_output_deadline = earliest_deadline(
            StreamKeepalivePolicy::deadline_after(keepalive.first_output_timeout_secs),
            usage_guard
                .context()
                .request
                .latency
                .inference_attempt_budget
                .first_output_deadline()
                .map(Instant::from_std),
        );
        Self {
            body_stream: response.bytes_stream().boxed(),
            ctx,
            decoder: upstream_decoder(upstream_content_type.as_deref()),
            json_sniffer: JsonStreamErrorSniffer::new(upstream_content_type.as_deref()),
            finished: false,
            completion,
            usage_guard,
            ping_interval: interval(Duration::from_secs(keepalive.interval_secs)),
            keepalive_interval_secs: keepalive.interval_secs,
            noop_delta_keepalive: keepalive.noop_delta,
            idle_deadline: Instant::now() + Duration::from_secs(stream_idle_timeout_secs),
            stream_idle_timeout_secs,
            pre_output_hold_deadline: StreamKeepalivePolicy::deadline_after(
                keepalive.pre_output_hold_secs,
            ),
            first_output_timeout_secs: keepalive.first_output_timeout_secs,
            first_output_deadline,
            max_duration_deadline: StreamKeepalivePolicy::deadline_after(
                keepalive.max_duration_secs,
            ),
            max_duration_secs: keepalive.max_duration_secs,
            usage_only_retried: false,
            initial_events,
            downstream_committed: false,
            retry_plan,
            empty_response_config,
            attempt_number: 1,
            prior_attempts: Vec::new(),
            external_passthrough: None,
            precommit_failure: Arc::new(std::sync::Mutex::new(None)),
        }
    }

    fn with_retry_attempt(
        mut self,
        response: reqwest::Response,
        completion: KiroStreamCompletion,
        credential_usage: CredentialUsageContext,
    ) -> Self {
        let retry_plan = self.retry_plan.clone();
        let context_template = retry_plan
            .as_ref()
            .expect("retry attempt requires plan")
            .context_template
            .clone();
        let (ctx, initial_events) = context_template.build(&credential_usage);
        let upstream_content_type = response
            .headers()
            .get(REQWEST_CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .map(str::to_string);

        self.body_stream = response.bytes_stream().boxed();
        self.ctx = ctx;
        self.decoder = upstream_decoder(upstream_content_type.as_deref());
        self.json_sniffer = JsonStreamErrorSniffer::new(upstream_content_type.as_deref());
        self.finished = false;
        self.completion = completion;
        self.usage_guard = StreamUsageGuard::new(credential_usage);
        // A retried attempt keeps the configured keepalive cadence.
        self.ping_interval = interval(Duration::from_secs(self.keepalive_interval_secs));
        self.idle_deadline = Instant::now() + Duration::from_secs(self.stream_idle_timeout_secs);
        // Per-attempt limits may restart, but retries never extend the shared
        // first-output clock that also covers dispatch and response headers.
        self.first_output_deadline = earliest_deadline(
            StreamKeepalivePolicy::deadline_after(self.first_output_timeout_secs),
            self.usage_guard
                .context()
                .request
                .latency
                .inference_attempt_budget
                .first_output_deadline()
                .map(Instant::from_std),
        );
        self.initial_events = initial_events;
        self.downstream_committed = false;
        self.attempt_number = self.attempt_number.saturating_add(1);
        self
    }
}

fn external_rescue_preflight(reason: &str, err: &ExternalPoolFinalError) -> serde_json::Value {
    json!({
        "reason": reason,
        "externalStatus": err.status.as_u16(),
        "externalErrorType": err.route_error_type,
        "externalResponseErrorType": err.response_error_type,
        "externalRetryable": err.retryable,
        "externalPoolId": err.pool_id,
        "externalPoolName": err.pool_name,
        "externalAttemptCount": err.attempts.len(),
        "externalError": err.message,
    })
}

/// 处理流式请求
async fn handle_stream_request(
    provider: std::sync::Arc<crate::kiro::provider::KiroProvider>,
    request_body: &str,
    kiro_request: KiroRequest,
    model: &str,
    preflight_model: &str,
    input_tokens: i32,
    context_window_tokens: i32,
    thinking_enabled: bool,
    extract_xml_thinking: bool,
    synthetic_thinking_signatures: bool,
    official_thinking_timeline: bool,
    tool_name_map: HashMap<String, String>,
    tool_schema_key_map: ToolSchemaKeyMap,
    known_tool_names: HashSet<String>,
    response_tool_policy: ResponseToolPolicy,
    code_execution: Option<CodeExecutionConfig>,
    usage_context: RequestUsageContext,
    admission_attribution: Option<RequestRejectionAttribution>,
    warnings_header: Option<String>,
    too_long_retry: Option<PayloadTooLongRetryRequest>,
    cache_point_retry: Option<CachePointRetryRequest>,
    external_fallback: Option<ExternalFallbackContext>,
    stream_idle_timeout_secs: u64,
    stream_retry_config: LocalStreamRetryConfig,
    capacity_weight_units: u32,
    claude_code_noop_delta_keepalive: bool,
    stream_keepalive_interval_secs: u64,
    stream_pre_output_hold_secs: u64,
    stream_first_output_timeout_secs: u64,
    stream_max_duration_secs: u64,
) -> Response {
    let requested_model = usage_context.model.clone();
    let served_model = usage_context.upstream_model.clone();
    let prompt_too_long_context = ProviderErrorContext {
        estimated_input_tokens: input_tokens,
        context_window_tokens,
        requested_model: Some(requested_model.as_str()),
        served_model: served_model.as_deref(),
        forced: usage_context.display_identity.is_some(),
        forced_too_long_response: usage_context.forced_too_long_response.unwrap_or_default(),
    };
    // 调用 Kiro API（支持多凭据故障转移）
    let mut usage_context = usage_context;
    let mut warnings_header = warnings_header;
    let request_id = usage_context.request_id.clone();
    let mut retry_attempt_prefix: Vec<KiroCredentialAttempt> = Vec::new();
    let mut successful_derived_request: Option<(String, KiroRequest)> = None;
    let response = if let Some(outcome) =
        maybe_local_pool_preflight_external_outcome_for_local_request(
            external_fallback.as_ref(),
            &request_id,
            Some(preflight_model),
        )
        .await
    {
        let local_reason = outcome.local_reason;
        match outcome.outcome {
            ExternalPoolForwardOutcome::Response(response) => return response,
            ExternalPoolForwardOutcome::Control(control) => return control.response(&request_id),
            ExternalPoolForwardOutcome::FinalError(err) => {
                if let Some(external) = external_fallback.as_ref() {
                    if let Some(reason) = budgeted_local_rescue_reason_after_external_route_error(
                        UsageRouteSubtype::ExternalFallbackPreflight,
                        &external.config,
                        &err,
                        Some(local_reason.as_str()),
                        external.current_local_dispatchable(Some(preflight_model)),
                        external.inference_attempt_budget.as_ref(),
                    ) {
                        tracing::warn!(
                            request_id,
                            reason,
                            max_wait_secs =
                                external.config.external_pool_local_rescue_max_wait_secs,
                            "external preflight fallback failed with a rescuable error; retrying local credentials once"
                        );
                        usage_context.mark_local_rescue_after_external(
                            reason,
                            Some(external_rescue_preflight(reason, &err)),
                            err.attempts.clone(),
                        );
                        match call_stream_local_rescue_after_external_error(
                            &provider,
                            request_body,
                            Some(&kiro_request),
                            &request_id,
                            external,
                            capacity_weight_units,
                            Some(preflight_model),
                        )
                        .await
                        {
                            Ok(resp) => resp,
                            Err(rescue_error) => {
                                let rescue_message = rescue_error.to_string();
                                let rescue_attempts =
                                    KiroProvider::diagnostic_attempts_from_error(&rescue_error);
                                log_provider_call_failure(
                                    &rescue_message,
                                    Some(&usage_context.error_id),
                                );
                                let error_id = usage_context.error_id.clone();
                                usage_context
                                    .attach_provider_error_credential(
                                        &provider,
                                        &rescue_message,
                                        rescue_attempts,
                                    )
                                    .with_error_metadata(provider_error_metadata(&rescue_error))
                                    .record_failure(
                                        UsageRecordStatus::Error,
                                        "api_error",
                                        rescue_message,
                                    );
                                return map_provider_error_with_admission_feedback(
                                    rescue_error,
                                    Some(&request_id),
                                    Some(&error_id),
                                    Some(provider.as_ref()),
                                    admission_attribution.as_ref(),
                                    Some(prompt_too_long_context),
                                );
                            }
                        }
                    } else {
                        return err.into_response(&request_id);
                    }
                } else {
                    return err.into_response(&request_id);
                }
            }
        }
    } else {
        match call_api_stream_maybe_fail_fast(
            &provider,
            request_body,
            Some(&kiro_request),
            Some(&request_id),
            external_fallback.as_ref(),
            capacity_weight_units,
            Some(preflight_model),
            usage_context.latency.inference_attempt_budget.clone(),
        )
        .await
        {
            Ok(resp) => resp,
            Err(e) => {
                let message = e.to_string();
                let attempts = KiroProvider::diagnostic_attempts_from_error(&e);
                log_provider_call_failure(&message, Some(&usage_context.error_id));
                let endpoint = usage_context.endpoint.clone();
                attach_and_log_tool_use_format_diagnostics(
                    &message,
                    request_body,
                    &kiro_request,
                    &mut usage_context,
                    &endpoint,
                    model,
                    preflight_model,
                );
                let should_payload_guard_retry = too_long_retry.as_ref().is_some_and(|retry| {
                    should_retry_payload_guard_after_provider_error(
                        &message,
                        &attempts,
                        request_body.len(),
                        retry.config.max_bytes,
                    )
                });
                let prepared_payload_retry = too_long_retry
                    .filter(|_| should_payload_guard_retry)
                    .and_then(|retry| {
                        retry.prepare_changed_retry_after_provider_error(
                            &mut usage_context,
                            &attempts,
                            request_body,
                            &kiro_request,
                        )
                    });
                if let Some(retry) = cache_point_retry.filter(|_| {
                    !should_payload_guard_retry
                        && should_retry_without_cache_point_after_error(&message)
                }) {
                    retry_attempt_prefix = attempts.clone();
                    let (retry_body, retry_kiro_request) =
                        match retry.build_retry_body(&message, &mut usage_context) {
                            Ok(result) => result,
                            Err(err) => {
                                usage_context
                            .attach_provider_error_credential(&provider, &message, attempts)
                            .with_error_metadata(provider_error_metadata(&e))
                            .record_failure(
                                UsageRecordStatus::Error,
                                "payload_guard_error",
                                format!(
                                    "cachePoint retry failed while building fallback payload: {}",
                                    err
                                ),
                            );
                                return payload_guard_error_response(err);
                            }
                        };
                    match call_api_stream_maybe_fail_fast(
                        &provider,
                        &retry_body,
                        Some(&retry_kiro_request),
                        Some(&request_id),
                        external_fallback.as_ref(),
                        capacity_weight_units,
                        Some(preflight_model),
                        usage_context.latency.inference_attempt_budget.clone(),
                    )
                    .await
                    {
                        Ok(resp) => {
                            successful_derived_request = Some((retry_body, retry_kiro_request));
                            resp
                        }
                        Err(retry_error) => {
                            let retry_message = retry_error.to_string();
                            let retry_attempts =
                                KiroProvider::diagnostic_attempts_from_error(&retry_error);
                            let classification_attempts = retry_attempts.clone();
                            let all_attempts = merge_credential_attempts(
                                retry_attempt_prefix.clone(),
                                retry_attempts,
                            );
                            log_provider_call_failure(
                                &retry_message,
                                Some(&usage_context.error_id),
                            );
                            let endpoint = usage_context.endpoint.clone();
                            attach_and_log_tool_use_format_diagnostics(
                                &retry_message,
                                &retry_body,
                                &retry_kiro_request,
                                &mut usage_context,
                                &endpoint,
                                model,
                                preflight_model,
                            );
                            if let Some(outcome) =
                                maybe_external_fallback_after_local_error_outcome_with_diagnostics(
                                    external_fallback.as_ref(),
                                    &request_id,
                                    &retry_message,
                                    KiroProvider::call_failure_kind_from_error(&retry_error),
                                    local_scheduler_error_kind(&retry_error),
                                    classification_attempts,
                                    all_attempts.clone(),
                                )
                                .await
                            {
                                match outcome {
                                    ExternalPoolForwardOutcome::Response(response) => {
                                        return response;
                                    }
                                    ExternalPoolForwardOutcome::Control(control) => {
                                        return control.response(&request_id);
                                    }
                                    ExternalPoolForwardOutcome::FinalError(err) => {
                                        return err.into_response(&request_id);
                                    }
                                }
                            }
                            let error_id = usage_context.error_id.clone();
                            usage_context
                                .attach_provider_error_credential(
                                    &provider,
                                    &retry_message,
                                    all_attempts,
                                )
                                .with_error_metadata(provider_error_metadata(&retry_error))
                                .record_failure(
                                    UsageRecordStatus::Error,
                                    "api_error",
                                    retry_message,
                                );
                            return map_provider_error_with_admission_feedback(
                                retry_error,
                                Some(&request_id),
                                Some(&error_id),
                                Some(provider.as_ref()),
                                admission_attribution.as_ref(),
                                Some(prompt_too_long_context),
                            );
                        }
                    }
                } else if let Some(retry_result) = prepared_payload_retry {
                    tracing::warn!(
                        request_id,
                        "Kiro stream request rejected as too long; applying configured payload guard and retrying once"
                    );
                    retry_attempt_prefix = attempts.clone();
                    let (retry_body, retry_warnings_header, retry_kiro_request) = match retry_result
                    {
                        Ok(result) => result,
                        Err(err) => {
                            usage_context
                                .attach_provider_error_credential(&provider, &message, attempts)
                                .with_error_metadata(provider_error_metadata(&e))
                                .record_failure(
                                    UsageRecordStatus::Error,
                                    "payload_guard_error",
                                    format!(
                                    "payload guard retry failed after upstream too-long error: {}",
                                    err
                                ),
                                );
                            return payload_guard_error_response(err);
                        }
                    };
                    warnings_header = retry_warnings_header;
                    match call_api_stream_maybe_fail_fast(
                        &provider,
                        &retry_body,
                        Some(&retry_kiro_request),
                        Some(&request_id),
                        external_fallback.as_ref(),
                        capacity_weight_units,
                        Some(preflight_model),
                        usage_context.latency.inference_attempt_budget.clone(),
                    )
                    .await
                    {
                        Ok(resp) => {
                            successful_derived_request = Some((retry_body, retry_kiro_request));
                            resp
                        }
                        Err(retry_error) => {
                            let retry_message = retry_error.to_string();
                            let retry_attempts =
                                KiroProvider::diagnostic_attempts_from_error(&retry_error);
                            let classification_attempts = retry_attempts.clone();
                            let all_attempts = merge_credential_attempts(
                                retry_attempt_prefix.clone(),
                                retry_attempts,
                            );
                            log_provider_call_failure(
                                &retry_message,
                                Some(&usage_context.error_id),
                            );
                            let endpoint = usage_context.endpoint.clone();
                            attach_and_log_tool_use_format_diagnostics(
                                &retry_message,
                                &retry_body,
                                &retry_kiro_request,
                                &mut usage_context,
                                &endpoint,
                                model,
                                preflight_model,
                            );
                            if let Some(outcome) =
                                maybe_external_fallback_after_local_error_outcome_with_diagnostics(
                                    external_fallback.as_ref(),
                                    &request_id,
                                    &retry_message,
                                    KiroProvider::call_failure_kind_from_error(&retry_error),
                                    local_scheduler_error_kind(&retry_error),
                                    classification_attempts.clone(),
                                    all_attempts.clone(),
                                )
                                .await
                            {
                                match outcome {
                                    ExternalPoolForwardOutcome::Response(response) => {
                                        return response;
                                    }
                                    ExternalPoolForwardOutcome::Control(control) => {
                                        return control.response(&request_id);
                                    }
                                    ExternalPoolForwardOutcome::FinalError(err) => {
                                        if let Some(external) = external_fallback.as_ref() {
                                            let local_fallback_reason =
                                            classify_local_error_for_external_fallback_with_scheduler_kind(
                                                &retry_message,
                                                &classification_attempts,
                                                &external.config,
                                                KiroProvider::call_failure_kind_from_error(
                                                    &retry_error,
                                                ),
                                                local_scheduler_error_kind(&retry_error),
                                            );
                                            if let Some(reason) =
                                                budgeted_local_rescue_reason_after_external_route_error(
                                                    external_fallback_route_subtype_for_attempts(
                                                        &all_attempts,
                                                    ),
                                                    &external.config,
                                                    &err,
                                                    local_fallback_reason.as_deref(),
                                                    external
                                                        .current_local_dispatchable(Some(preflight_model)),
                                                    external.inference_attempt_budget.as_ref(),
                                                )
                                            {
                                                tracing::warn!(
                                                    request_id,
                                                    reason,
                                                    max_wait_secs = external
                                                        .config
                                                        .external_pool_local_rescue_max_wait_secs,
                                                    "external fallback failed with a rescuable error; retrying local credentials once"
                                                );
                                                usage_context.mark_local_rescue_after_external(
                                                    reason,
                                                    Some(external_rescue_preflight(reason, &err)),
                                                    err.attempts.clone(),
                                                );
                                                retry_attempt_prefix = all_attempts.clone();
                                                match call_stream_local_rescue_after_external_error(
                                                    &provider,
                                                    &retry_body,
                                                    Some(&retry_kiro_request),
                                                    &request_id,
                                                    external,
                                                    capacity_weight_units,
                                                    Some(preflight_model),
                                                )
                                                .await
                                                {
                                                    Ok(resp) => {
                                                        successful_derived_request =
                                                            Some((retry_body, retry_kiro_request));
                                                        resp
                                                    }
                                                    Err(rescue_error) => {
                                                        let rescue_message =
                                                            rescue_error.to_string();
                                                        let rescue_attempts =
                                                            KiroProvider::diagnostic_attempts_from_error(
                                                                &rescue_error,
                                                            );
                                                        let all_attempts =
                                                            merge_credential_attempts(
                                                                retry_attempt_prefix.clone(),
                                                                rescue_attempts,
                                                            );
                                                        log_provider_call_failure(
                                                            &rescue_message,
                                                            Some(&usage_context.error_id),
                                                        );
                                                        let error_id =
                                                            usage_context.error_id.clone();
                                                        usage_context
                                                            .attach_provider_error_credential(
                                                                &provider,
                                                                &rescue_message,
                                                                all_attempts,
                                                            )
                                                            .with_error_metadata(
                                                                provider_error_metadata(
                                                                    &rescue_error,
                                                                ),
                                                            )
                                                            .record_failure(
                                                                UsageRecordStatus::Error,
                                                                "api_error",
                                                                rescue_message,
                                                            );
                                                        return map_provider_error_with_admission_feedback(
                                                        rescue_error,
                                                        Some(&request_id),
                                                        Some(&error_id),
                                                        Some(provider.as_ref()),
                                                        admission_attribution.as_ref(),
                                                        Some(prompt_too_long_context),
                                                    );
                                                    }
                                                }
                                            } else {
                                                return err.into_response(&request_id);
                                            }
                                        } else {
                                            return err.into_response(&request_id);
                                        }
                                    }
                                }
                            } else {
                                let error_id = usage_context.error_id.clone();
                                usage_context
                                    .attach_provider_error_credential(
                                        &provider,
                                        &retry_message,
                                        all_attempts,
                                    )
                                    .with_error_metadata(provider_error_metadata(&retry_error))
                                    .record_failure(
                                        UsageRecordStatus::Error,
                                        "api_error",
                                        retry_message,
                                    );
                                return map_provider_error_with_admission_feedback(
                                    retry_error,
                                    Some(&request_id),
                                    Some(&error_id),
                                    Some(provider.as_ref()),
                                    admission_attribution.as_ref(),
                                    Some(prompt_too_long_context),
                                );
                            }
                        }
                    }
                } else {
                    if let Some(response) =
                        forced_target_routing::retry_provider_error(&usage_context, &e).await
                    {
                        return response;
                    }
                    if let Some(outcome) = maybe_external_fallback_after_local_error_outcome(
                        external_fallback.as_ref(),
                        &request_id,
                        &message,
                        KiroProvider::call_failure_kind_from_error(&e),
                        local_scheduler_error_kind(&e),
                        attempts.clone(),
                    )
                    .await
                    {
                        match outcome {
                            ExternalPoolForwardOutcome::Response(response) => return response,
                            ExternalPoolForwardOutcome::Control(control) => {
                                return control.response(&request_id);
                            }
                            ExternalPoolForwardOutcome::FinalError(err) => {
                                if let Some(external) = external_fallback.as_ref() {
                                    let local_fallback_reason =
                                        classify_local_error_for_external_fallback_with_scheduler_kind(
                                            &message,
                                            &attempts,
                                            &external.config,
                                            KiroProvider::call_failure_kind_from_error(&e),
                                            local_scheduler_error_kind(&e),
                                        );
                                    if let Some(reason) =
                                        budgeted_local_rescue_reason_after_external_route_error(
                                            external_fallback_route_subtype_for_attempts(&attempts),
                                            &external.config,
                                            &err,
                                            local_fallback_reason.as_deref(),
                                            external
                                                .current_local_dispatchable(Some(preflight_model)),
                                            external.inference_attempt_budget.as_ref(),
                                        )
                                    {
                                        tracing::warn!(
                                            request_id,
                                            reason,
                                            max_wait_secs = external
                                                .config
                                                .external_pool_local_rescue_max_wait_secs,
                                            "external fallback failed with a rescuable error; retrying local credentials once"
                                        );
                                        usage_context.mark_local_rescue_after_external(
                                            reason,
                                            Some(external_rescue_preflight(reason, &err)),
                                            err.attempts.clone(),
                                        );
                                        retry_attempt_prefix = attempts.clone();
                                        match call_stream_local_rescue_after_external_error(
                                            &provider,
                                            request_body,
                                            Some(&kiro_request),
                                            &request_id,
                                            external,
                                            capacity_weight_units,
                                            Some(preflight_model),
                                        )
                                        .await
                                        {
                                            Ok(resp) => resp,
                                            Err(rescue_error) => {
                                                let rescue_message = rescue_error.to_string();
                                                let rescue_attempts =
                                                    KiroProvider::diagnostic_attempts_from_error(
                                                        &rescue_error,
                                                    );
                                                let all_attempts = merge_credential_attempts(
                                                    retry_attempt_prefix.clone(),
                                                    rescue_attempts,
                                                );
                                                log_provider_call_failure(
                                                    &rescue_message,
                                                    Some(&usage_context.error_id),
                                                );
                                                let error_id = usage_context.error_id.clone();
                                                usage_context
                                                    .attach_provider_error_credential(
                                                        &provider,
                                                        &rescue_message,
                                                        all_attempts,
                                                    )
                                                    .with_error_metadata(provider_error_metadata(
                                                        &rescue_error,
                                                    ))
                                                    .record_failure(
                                                        UsageRecordStatus::Error,
                                                        "api_error",
                                                        rescue_message,
                                                    );
                                                return map_provider_error_with_admission_feedback(
                                                    rescue_error,
                                                    Some(&request_id),
                                                    Some(&error_id),
                                                    Some(provider.as_ref()),
                                                    admission_attribution.as_ref(),
                                                    Some(prompt_too_long_context),
                                                );
                                            }
                                        }
                                    } else {
                                        return err.into_response(&request_id);
                                    }
                                } else {
                                    return err.into_response(&request_id);
                                }
                            }
                        }
                    } else {
                        let error_id = usage_context.error_id.clone();
                        usage_context
                            .attach_provider_error_credential(&provider, &message, attempts)
                            .with_error_metadata(provider_error_metadata(&e))
                            .record_failure(UsageRecordStatus::Error, "api_error", message);
                        return map_provider_error_with_admission_feedback(
                            e,
                            Some(&request_id),
                            Some(&error_id),
                            Some(provider.as_ref()),
                            admission_attribution.as_ref(),
                            Some(prompt_too_long_context),
                        );
                    }
                }
            }
        }
    };
    usage_context.mark_upstream_header();
    let (response, completion) = response.into_parts();
    let thinking_signature_retry_succeeded = completion.attempts().iter().any(|attempt| {
        attempt.action == "response_headers_received_after_thinking_signature_retry"
    });
    let credential_attempts =
        merge_credential_attempts(retry_attempt_prefix, completion.attempts().to_vec());
    let base_usage_context = usage_context.clone();
    let credential_usage = prepare_credential_usage_context(
        usage_context,
        &provider,
        completion.credential_id(),
        completion.sticky_bound(),
        completion.fallback_from_sticky(),
        credential_attempts,
    );

    let context_template = StreamContextTemplate {
        // The response reports the client's model; `model` is the dispatch model.
        model: credential_usage.request.model.clone(),
        served_model: credential_usage.request.upstream_model.clone(),
        // message_start reports the client's input under a forced mapping, like the final usage.
        input_tokens: credential_usage
            .request
            .client_input_tokens
            .filter(|tokens| *tokens > 0)
            .unwrap_or(input_tokens),
        context_window_tokens,
        thinking_enabled,
        extract_xml_thinking,
        synthetic_thinking_signatures,
        // A forced mapping already reports the client's input on message_start, so the
        // official timeline applies; every other route keeps the zero-until-settled contract.
        stream_start_usage_estimate: credential_usage.request.client_input_tokens.is_some(),
        strip_antml_namespace: credential_usage.request.client_input_tokens.is_some(),
        // A request that asks for no thinking gets no thinking block: opening one anyway is
        // exactly the timeline only some models answer on, and the others read as a shape
        // their own endpoint never produces.
        // The body reaching this point is the rewritten upstream one, so the client's own
        // `thinking` marker is already gone; `thinking_enabled` is what the request asked for.
        proactive_thinking_block: official_thinking_timeline && thinking_enabled,
        official_thinking_timeline,
        tool_name_map,
        tool_schema_key_map,
        known_tool_names,
        response_tool_policy,
        code_execution,
    };
    let (ctx, initial_events) = context_template.build(&credential_usage);
    let retry_plan = if stream_retry_config.active() {
        let (mut effective_body, mut effective_request) = successful_derived_request
            .take()
            .unwrap_or_else(|| (request_body.to_string(), kiro_request));
        if thinking_signature_retry_succeeded {
            let removed = effective_request
                .conversation_state
                .clear_history_reasoning_content();
            if removed == 0 {
                tracing::warn!(
                    request_id,
                    "thinking signature retry succeeded without typed historical reasoning; disabling precommit stream retry"
                );
                None
            } else {
                match serialize_kiro_request(&effective_request) {
                    Ok(body) => {
                        effective_body = body;
                        Some(StreamRetryPlan {
                            config: stream_retry_config.clone(),
                            provider: provider.clone(),
                            request_body: Arc::<str>::from(effective_body),
                            kiro_request: None,
                            request_id: request_id.clone(),
                            external_fallback: external_fallback.clone(),
                            capacity_weight_units,
                            dispatch_model_filter: Some(preflight_model.to_string()),
                            base_usage_context,
                            context_template,
                        })
                    }
                    Err(_) => {
                        tracing::warn!(
                            request_id,
                            "failed to preserve stripped thinking signature request for precommit stream retry"
                        );
                        None
                    }
                }
            }
        } else {
            let retry_kiro_request = effective_request
                .conversation_state
                .has_history_reasoning_content()
                .then(|| Arc::new(effective_request));
            Some(StreamRetryPlan {
                config: stream_retry_config,
                provider: provider.clone(),
                request_body: Arc::<str>::from(effective_body),
                kiro_request: retry_kiro_request,
                request_id: request_id.clone(),
                external_fallback: external_fallback.clone(),
                capacity_weight_units,
                dispatch_model_filter: Some(preflight_model.to_string()),
                base_usage_context,
                context_template,
            })
        }
    } else {
        None
    };

    // 创建 SSE 流
    let response_request_id = credential_usage.request.request_id.clone();
    let empty_turn_config = credential_usage
        .request
        .latency
        .inference_attempt_budget
        .provider_config()
        .unwrap_or_else(|| provider.runtime_config_snapshot());
    credential_usage.request.latency.empty_turn_status.store(
        super::empty_turn_policy::empty_turn_status(&empty_turn_config)
            .0
            .as_u16(),
        Ordering::Release,
    );
    let (stream, precommit_failure) = create_sse_stream(
        response,
        ctx,
        initial_events,
        completion,
        credential_usage,
        retry_plan,
        StreamKeepalivePolicy::new(
            stream_keepalive_interval_secs,
            claude_code_noop_delta_keepalive,
            stream_idle_timeout_secs,
        )
        .with_first_output_limits(
            stream_pre_output_hold_secs,
            stream_first_output_timeout_secs,
        )
        .with_max_duration(stream_max_duration_secs),
    );

    // 先拿到第一段要发给客户端的字节，再决定响应头：
    // - 有字节（message_start、内容或保活）→ 200 + 流；
    // - 一个字节都没有就结束且记录了失败 → 直接返回 JSON 错误与 5xx，不发 200。
    // 首输出前的保留窗口内本来就不写字节，这里只是让响应头和首字节一起发出，
    // 正常请求拿到首字节的时间不变。
    Box::pin(respond_after_first_stream_bytes(
        stream.boxed(),
        precommit_failure,
        empty_turn_config,
        response_request_id,
        warnings_header,
    ))
    .await
}

/// 拉取 SSE 流的首段字节后才决定响应：放在独立、装箱的 future 里，避免把等待逻辑内联进
/// `handle_stream_request` 的大 future（生产与测试线程栈都是 8 MB）。
async fn respond_after_first_stream_bytes(
    mut stream: BoxStream<'static, Result<Bytes, Infallible>>,
    precommit_failure: Arc<std::sync::Mutex<Option<PrecommitStreamFailure>>>,
    config: Arc<Config>,
    request_id: String,
    warnings_header: Option<String>,
) -> Response {
    let mut first = None;
    while let Some(item) = stream.next().await {
        if matches!(&item, Ok(chunk) if chunk.is_empty()) {
            continue;
        }
        first = Some(item);
        break;
    }
    let Some(first) = first else {
        let failure = precommit_failure
            .lock()
            .ok()
            .and_then(|mut slot| slot.take())
            .unwrap_or(PrecommitStreamFailure {
                error_type: "api_error".to_string(),
                detail: String::new(),
                empty_turn: false,
                timeout_kind: None,
            });
        return precommit_stream_error_response(&config, &request_id, &failure);
    };
    let stream = stream::once(async move { first }).chain(stream);

    // 返回 SSE 响应
    let mut builder = envelope::sse_builder_with_id(&request_id);
    if let Some(warnings) = warnings_header {
        builder = builder.header("x-kiro-rs-warnings", warnings);
    }
    if crate::diagnostics::capture::is_active() {
        let stream = crate::diagnostics::capture::tap_client_stream(request_id, "local", stream);
        return builder.body(Body::from_stream(stream)).unwrap();
    }
    builder.body(Body::from_stream(stream)).unwrap()
}

/// 流式请求在发出任何字节之前失败时的对外响应。空回按 `emptyTurnErrorStatusCode`；
/// 请求本身的问题（invalid_request / rate_limit）保持原状态码；其余上游故障 502。
fn precommit_stream_error_response(
    config: &Config,
    request_id: &str,
    failure: &PrecommitStreamFailure,
) -> Response {
    if let Some(kind) = failure.timeout_kind {
        return kind.response(request_id);
    }
    if let Some(risk) = super::risk_error::RiskError::from_detail(&failure.detail) {
        return risk.response(StatusCode::FORBIDDEN, request_id);
    }
    if failure.detail == FILTERED_TOOL_OUTPUT_DETAIL {
        return filtered_tool_output_response(request_id);
    }
    if failure.empty_turn {
        return empty_turn_error_response(config, request_id);
    }
    if failure.error_type == "invalid_request_error"
        && let Some(message) = model_driven_websearch::public_failure_message(&failure.detail)
    {
        return envelope::error_response_with_id(
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            envelope::public_message_with_error_id(message, request_id),
            request_id,
        );
    }
    let (status, error_type, message) = match failure.error_type.as_str() {
        "permission_error" if failure.detail == "upstream_refusal_policy_blocked" => (
            StatusCode::FORBIDDEN,
            "permission_error",
            "Request stopped by the configured upstream refusal protection policy.".to_string(),
        ),
        "invalid_request_error" => (
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            envelope::kiro_official_upstream_message(&failure.detail)
                .unwrap_or_else(|| envelope::PUBLIC_INVALID_REQUEST_MESSAGE.to_string()),
        ),
        "rate_limit_error" => (
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limit_error",
            envelope::PUBLIC_RATE_LIMIT_MESSAGE.to_string(),
        ),
        _ if failure.detail == "websearch_model_call_failed" => (
            StatusCode::BAD_GATEWAY,
            "api_error",
            envelope::PUBLIC_WEB_SEARCH_FAILED_MESSAGE.to_string(),
        ),
        _ => (
            StatusCode::BAD_GATEWAY,
            "api_error",
            envelope::PUBLIC_PROCESSING_FAILED_MESSAGE.to_string(),
        ),
    };
    envelope::error_response_with_id(
        status,
        error_type,
        envelope::public_message_with_error_id(&message, request_id),
        request_id,
    )
}

/// Ping 事件间隔。Claude Code 的插件 UI 在长 thinking/tool_use 阶段可能没有可见正文；
/// 更短的保活能避免中间代理或客户端误判流已经停住，且不会污染模型输出内容。
/// 上游 eventstream 默认读空闲超时（180秒）
const DEFAULT_UPSTREAM_IDLE_TIMEOUT_SECS: u64 = 180;
const JSON_STREAM_ERROR_SNIFF_MAX_BYTES: usize = 64 * 1024;
const CLAUDE_CODE_NOOP_DELTA_KEEPALIVE_MIN_VERSION: &str = "2.1.193";

/// 获取保活间隔配置（秒）
/// 支持通过环境变量 KIRO_STREAM_KEEPALIVE_INTERVAL_SECS 覆盖默认值
const DEFAULT_STREAM_KEEPALIVE_INTERVAL_SECS: u64 = 5;
const DEFAULT_STREAM_PRE_OUTPUT_HOLD_SECS: u64 = 15;
const DEFAULT_STREAM_FIRST_OUTPUT_TIMEOUT_SECS: u64 = 0;

fn normalize_stream_keepalive_interval_secs(secs: u64) -> u64 {
    secs.clamp(
        crate::model::config::STREAM_KEEPALIVE_INTERVAL_MIN_SECS,
        crate::model::config::STREAM_KEEPALIVE_INTERVAL_MAX_SECS,
    )
}

enum NonStreamBodyError {
    FirstOutputTimeout { timeout_secs: u64 },
    TimedOut(UpstreamTimeoutKind),
    Http(crate::http_client::HttpSendError),
    PolicyBlocked,
}

impl std::fmt::Display for NonStreamBodyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::FirstOutputTimeout { timeout_secs } => {
                write!(
                    f,
                    "upstream produced no output within {timeout_secs} seconds"
                )
            }
            Self::Http(error) => error.fmt(f),
            Self::TimedOut(kind) => kind.fmt(f),
            Self::PolicyBlocked => f.write_str("upstream_refusal_policy_blocked"),
        }
    }
}

struct NonStreamProtection<'a> {
    budget: &'a InferenceAttemptBudget,
    request_id: &'a str,
    completion: &'a crate::kiro::provider::KiroApiCompletion,
    credential_label: Option<String>,
    usage: Option<&'a RequestUsageContext>,
}

impl NonStreamProtection<'_> {
    async fn inspect(&self, metadata: &crate::kiro::model::events::MetadataEvent) -> bool {
        if metadata.content_filter_refusal().is_none() && metadata.matched_error_markers.is_empty()
        {
            return false;
        }
        // Short health cooldowns remain independent from content/account policy.
        self.completion.report_refusal_with_content_policy(
            self.request_id,
            json!(metadata),
            metadata.model_access_restricted(),
            self.budget
                .content_policy(super::pool_screening::PoolSide::Local)
                .cloned(),
        );
        if let Some(usage) = self.usage {
            usage.merge_error_metadata(Some(json!({"upstreamRefusal":metadata})));
            usage
                .record_upstream_screening_incident(
                    self.completion.credential_id(),
                    self.credential_label.clone(),
                    metadata,
                )
                .await;
        } else {
            self.budget
                .observe_upstream_refusal(super::pool_screening::PoolSide::Local, metadata);
            if self
                .budget
                .content_policy(super::pool_screening::PoolSide::Local)
                .is_some()
                && let Some(protection) = self.budget.protection()
                && let Err(error) = protection
                    .upstream(
                        self.budget
                            .pool_screening()
                            .map_or(self.request_id, |policy| policy.request_id()),
                        self.completion.credential_id(),
                        self.credential_label.clone(),
                        metadata,
                        self.budget.screening_evidence(),
                    )
                    .await
            {
                tracing::error!(%error,request_id=self.request_id,"WebSearch refusal evidence persistence failed");
            }
        }
        self.budget.policy_interrupted()
    }
}

/// Headers and empty events are not model output. Use validated frame payloads
/// so a ping or an empty assistant event cannot disarm the shared request clock.
fn native_event_has_semantic_output(event: &Event) -> bool {
    match event {
        Event::AssistantResponse(event) => !event.content.trim().is_empty(),
        Event::ReasoningContent(event) => {
            !event.text.trim().is_empty()
                || event
                    .redacted_content
                    .as_ref()
                    .is_some_and(|text| !text.is_empty())
        }
        Event::ToolUse(event) => !event.name.is_empty() && !event.tool_use_id.is_empty(),
        _ => false,
    }
}

/// Reads a non-streaming EventStream body up to `max_bytes`.
///
/// The body is bounded by silence, not by total time: the read fails when no new bytes arrive
/// for `idle_timeout_secs` (the same limit streaming uses, `kiroUpstreamStreamIdleTimeoutSecs`),
/// and every chunk resets that clock. A wall-clock cap would cut a long answer that is still
/// being written and throw away every token already generated. In addition, it gives up when no
/// content event arrives within `first_output_timeout_secs` (`0` disables it), so a silent
/// upstream does not hold the connection and credential slot, and when the whole body takes
/// longer than `max_duration_secs` (`0` disables it), so a trickling one does not either.
/// `touch` runs on every chunk to keep the credential lease marked active.
async fn read_non_stream_body_with_first_output_deadline(
    response: reqwest::Response,
    idle_timeout_secs: u64,
    max_bytes: usize,
    first_output_timeout_secs: u64,
    max_duration_secs: u64,
    touch: impl Fn(),
    protection: Option<NonStreamProtection<'_>>,
) -> Result<Bytes, NonStreamBodyError> {
    if response
        .content_length()
        .is_some_and(|content_length| content_length > max_bytes as u64)
    {
        return Err(NonStreamBodyError::Http(
            crate::http_client::HttpSendError::ResponseBodyTooLarge { max_bytes },
        ));
    }
    let idle_timeout_secs = normalize_stream_idle_timeout_secs(idle_timeout_secs);
    let idle_timeout = Duration::from_secs(idle_timeout_secs);
    let started = Instant::now();
    let first_output_deadline = earliest_deadline(
        (first_output_timeout_secs > 0)
            .then(|| started + Duration::from_secs(first_output_timeout_secs)),
        protection
            .as_ref()
            .and_then(|p| p.budget.first_output_deadline())
            .map(Instant::from_std),
    );
    let max_duration_deadline =
        (max_duration_secs > 0).then(|| started + Duration::from_secs(max_duration_secs));
    let upstream_is_sse = response
        .headers()
        .get(REQWEST_CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|content_type| {
            content_type
                .split(';')
                .next()
                .map(str::trim)
                .is_some_and(|media| media.eq_ignore_ascii_case("text/event-stream"))
        });
    let mut idle_deadline = started + idle_timeout;
    let mut stream = response.bytes_stream();
    let mut body = bytes::BytesMut::with_capacity(max_bytes.min(16 * 1024));
    let mut saw_content = false;
    let mut policy_decoder = Some(upstream_decoder(
        upstream_is_sse.then_some("text/event-stream"),
    ));
    loop {
        let first_output_pending = first_output_deadline.filter(|_| !saw_content);
        let deadline = first_output_pending
            .map(|first| first.min(idle_deadline))
            .unwrap_or(idle_deadline);
        let max_duration_sleep = async move {
            match max_duration_deadline {
                Some(deadline) => sleep_until(deadline).await,
                None => std::future::pending::<()>().await,
            }
        };
        let next = tokio::select! {
            chunk = stream.next() => chunk,
            _ = max_duration_sleep => {
                return Err(NonStreamBodyError::TimedOut(UpstreamTimeoutKind::Response));
            }
            _ = sleep_until(deadline) => {
                if protection.as_ref().is_some_and(|p| {
                    p.budget.remaining_first_output_timeout().is_some_and(|remaining| remaining.is_zero())
                }) {
                    return Err(NonStreamBodyError::TimedOut(UpstreamTimeoutKind::FirstOutput));
                }
                return Err(match first_output_pending {
                    Some(first) if first <= idle_deadline => NonStreamBodyError::FirstOutputTimeout {
                        timeout_secs: first_output_timeout_secs,
                    },
                    _ => NonStreamBodyError::TimedOut(UpstreamTimeoutKind::Idle),
                });
            }
        };
        idle_deadline = Instant::now() + idle_timeout;
        let Some(chunk) = next else {
            return Ok(body.freeze());
        };
        touch();
        let chunk = chunk.map_err(|error| {
            NonStreamBodyError::Http(crate::http_client::HttpSendError::Request(error))
        })?;
        if chunk.len() > max_bytes.saturating_sub(body.len()) {
            return Err(NonStreamBodyError::Http(
                crate::http_client::HttpSendError::ResponseBodyTooLarge { max_bytes },
            ));
        }
        body.extend_from_slice(&chunk);
        if let Some(decoder) = &mut policy_decoder {
            let mut malformed = decoder.feed(&chunk).is_err();
            if !malformed {
                for decoded in decoder.decode_iter() {
                    let Ok(frame) = decoded else {
                        malformed = true;
                        break;
                    };
                    let Ok(event) = Event::from_frame(frame) else {
                        continue;
                    };
                    if native_event_has_semantic_output(&event) {
                        saw_content = true;
                        if let Some(protection) = &protection {
                            protection.budget.mark_semantic_output();
                        }
                    }
                    if let Some(protection) = &protection
                        && let Some(metadata) = protection.budget.refusal_metadata(&event)
                        && protection.inspect(&metadata).await
                    {
                        if crate::diagnostics::capture::is_active() {
                            capture_complete_upstream_body(
                                protection.request_id,
                                Some(protection.completion.credential_id()),
                                &body,
                            );
                        }
                        return Err(NonStreamBodyError::PolicyBlocked);
                    }
                }
            }
            // Preserve the existing complete-body parser's error handling. A
            // broken frame/JSON body must never be treated as authoritative metadata.
            if malformed {
                policy_decoder = None;
            }
        }
        if saw_content
            && protection.as_ref().is_none_or(|p| {
                p.budget.protection().is_none()
                    && p.budget.handling_fee().is_none()
                    && p.budget
                        .content_policy(super::pool_screening::PoolSide::Local)
                        .is_none()
            })
        {
            policy_decoder = None;
        }
    }
}

/// One keepalive tick. Claude Code clients that accept empty deltas get one on the open
/// content block (it resets their idle timer and passes through buffering proxies);
/// otherwise, and whenever no block is open, a standard `ping` is sent. No synthetic
/// content block is ever opened just to carry a keepalive.
/// Sets every token count in the `message_start` usage to 0, keeping the field shape (cache and
/// tier fields included) so clients that read it do not break.
fn zero_message_start_usage(events: &mut [SseEvent]) {
    for event in events
        .iter_mut()
        .filter(|event| event.event == "message_start")
    {
        if let Some(usage) = event
            .data
            .get_mut("message")
            .and_then(|message| message.get_mut("usage"))
        {
            zero_usage_numbers(usage);
        }
    }
}

fn zero_usage_numbers(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Number(_) => *value = serde_json::Value::from(0),
        serde_json::Value::Object(map) => map.values_mut().for_each(zero_usage_numbers),
        _ => {}
    }
}

fn keepalive_sse_bytes(ctx: &StreamContext, noop_delta_keepalive: bool) -> Bytes {
    if noop_delta_keepalive && let Some(event) = ctx.claude_code_noop_delta_keepalive_event() {
        tracing::trace!("发送空 delta 保活事件");
        return Bytes::from(event.to_sse_string());
    }
    tracing::trace!("发送 ping 保活事件");
    create_ping_sse()
}

/// Whether the client should get thinking blocks without their text. An explicit `display`
/// decides; without one, the model's official default applies (`omitted` on Claude Opus 5.x,
/// Sonnet 5.x and the Fable/Mythos 5 family), so Claude Code sees the same blocks it would get
/// from the Anthropic API. A disabled thinking config has nothing to hide.
/// `thinking.display: "updates"`: progress notes between tool calls come back as text.
fn request_wants_progress_updates(payload: &MessagesRequest) -> bool {
    payload.thinking.as_ref().is_some_and(|thinking| {
        thinking.parsed_display() == Some(super::types::ThinkingDisplay::Updates)
    })
}

fn request_hides_reasoning(payload: &MessagesRequest, upstream_model: Option<&str>) -> bool {
    use super::types::ThinkingDisplay;
    let hidden_by_model = |model: &str| ThinkingDisplay::default_for_model(model).hides_reasoning();
    let model_default =
        if hidden_by_model(&payload.model) || upstream_model.is_some_and(hidden_by_model) {
            ThinkingDisplay::Omitted
        } else {
            ThinkingDisplay::Summarized
        };
    match payload.thinking.as_ref() {
        Some(thinking) if thinking.thinking_type == "disabled" => false,
        Some(thinking) => thinking.display_mode(model_default).hides_reasoning(),
        None => model_default.hides_reasoning(),
    }
}

fn request_reports_thinking_token_estimates(headers: &HeaderMap) -> bool {
    super::thinking_display::beta_requests_thinking_token_count(
        headers
            .get("anthropic-beta")
            .and_then(|value| value.to_str().ok()),
    )
}

fn request_user_agent(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::USER_AGENT)
        .and_then(|value| value.to_str().ok())
}

fn should_use_claude_code_noop_delta_keepalive(user_agent: Option<&str>) -> bool {
    let Some(version) = user_agent.and_then(extract_claude_code_cli_version) else {
        return false;
    };
    compare_three_part_semver(version, CLAUDE_CODE_NOOP_DELTA_KEEPALIVE_MIN_VERSION)
        .is_some_and(|ordering| ordering != std::cmp::Ordering::Less)
}

fn extract_claude_code_cli_version(user_agent: &str) -> Option<&str> {
    const PREFIX: &str = "claude-cli/";
    let trimmed = user_agent.trim();
    let prefix = trimmed.get(..PREFIX.len())?;
    if !prefix.eq_ignore_ascii_case(PREFIX) {
        return None;
    }
    let rest = &trimmed[PREFIX.len()..];
    let end = rest
        .find(|ch: char| !(ch.is_ascii_digit() || ch == '.'))
        .unwrap_or(rest.len());
    let version = &rest[..end];
    parse_three_part_semver(version).map(|_| version)
}

fn compare_three_part_semver(a: &str, b: &str) -> Option<std::cmp::Ordering> {
    let a = parse_three_part_semver(a)?;
    let b = parse_three_part_semver(b)?;
    Some(a.cmp(&b))
}

fn parse_three_part_semver(version: &str) -> Option<[u32; 3]> {
    let mut result = [0_u32; 3];
    let mut parts = version.split('.');
    for slot in &mut result {
        let part = parts.next()?;
        if part.is_empty() || !part.chars().all(|ch| ch.is_ascii_digit()) {
            return None;
        }
        *slot = part.parse().ok()?;
    }
    if parts.next().is_some() {
        return None;
    }
    Some(result)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct JsonStreamError {
    raw_error_body: Option<String>,
    error_type: &'static str,
    internal_detail: String,
    body_bytes: usize,
    diagnostics: Option<serde_json::Value>,
}

enum JsonStreamSniffResult {
    Pass(Bytes),
    Pending,
    Error(JsonStreamError),
}

/// 标成 JSON 的上游响应体只有空白（流式路径）。
const JSON_STREAM_EMPTY_BODY_DETAIL: &str = "json_stream_empty_body";
/// 标成 JSON 的上游响应体为空（非流式路径一次读完时）。
const JSON_STREAM_INCOMPLETE_BODY_DETAIL: &str = "json_stream_incomplete_body";

struct JsonStreamErrorSniffer {
    enabled: bool,
    decided: bool,
    content_type: Option<String>,
    buffer: Vec<u8>,
}

impl JsonStreamErrorSniffer {
    fn new(content_type: Option<&str>) -> Self {
        Self {
            enabled: content_type.is_some_and(is_json_media_type),
            decided: false,
            content_type: content_type.map(|value| value.chars().take(128).collect()),
            buffer: Vec::new(),
        }
    }

    fn inspect(&mut self, chunk: Bytes) -> JsonStreamSniffResult {
        if !self.enabled || self.decided {
            return JsonStreamSniffResult::Pass(chunk);
        }

        // Kiro can label a binary EventStream as application/json. The first
        // non-whitespace byte of an EventStream prelude is normally binary, so
        // decide it in place and keep the hot path zero-copy. Buffering is only
        // needed for a JSON-looking body that may span chunks.
        let first_non_ws = self
            .buffer
            .is_empty()
            .then(|| {
                chunk
                    .iter()
                    .copied()
                    .find(|byte| !byte.is_ascii_whitespace())
            })
            .flatten();
        if first_non_ws.is_some_and(|byte| !matches!(byte, b'{' | b'[')) {
            self.decided = true;
            return JsonStreamSniffResult::Pass(chunk);
        }

        self.buffer.extend_from_slice(&chunk);

        let Some(first_non_ws) = self
            .buffer
            .iter()
            .copied()
            .find(|byte| !byte.is_ascii_whitespace())
        else {
            if self.buffer.len() > JSON_STREAM_ERROR_SNIFF_MAX_BYTES {
                return JsonStreamSniffResult::Error(
                    self.protocol_error("json_stream_error_body_too_large"),
                );
            }
            return JsonStreamSniffResult::Pending;
        };

        if !matches!(first_non_ws, b'{' | b'[') {
            self.decided = true;
            return JsonStreamSniffResult::Pass(Bytes::from(std::mem::take(&mut self.buffer)));
        }

        if self.buffer.len() > JSON_STREAM_ERROR_SNIFF_MAX_BYTES {
            return JsonStreamSniffResult::Error(
                self.protocol_error("json_stream_error_body_too_large"),
            );
        }

        let trimmed = trim_ascii_whitespace(&self.buffer);
        match serde_json::from_slice::<Value>(trimmed) {
            Ok(value) => {
                self.decided = true;
                JsonStreamSniffResult::Error(classify_json_stream_error(
                    &value,
                    trimmed,
                    self.content_type.as_deref(),
                ))
            }
            Err(err) if err.is_eof() => JsonStreamSniffResult::Pending,
            Err(err) => JsonStreamSniffResult::Error(JsonStreamError {
                raw_error_body: None,
                error_type: "api_error",
                internal_detail: format!("json_stream_malformed_json: {}", err),
                body_bytes: trimmed.len(),
                diagnostics: Some(upstream_body_diagnostics(
                    "json_stream_sniffer",
                    self.content_type.as_deref(),
                    trimmed,
                    "json_malformed",
                    None,
                    false,
                )),
            }),
        }
    }

    fn finish(&mut self) -> Option<JsonStreamError> {
        if !self.enabled || self.decided || self.buffer.is_empty() {
            return None;
        }
        self.decided = true;

        let trimmed = trim_ascii_whitespace(&self.buffer);
        if trimmed.is_empty() {
            return Some(JsonStreamError {
                raw_error_body: None,
                error_type: "api_error",
                internal_detail: JSON_STREAM_EMPTY_BODY_DETAIL.to_string(),
                body_bytes: 0,
                diagnostics: Some(upstream_body_diagnostics(
                    "json_stream_sniffer",
                    self.content_type.as_deref(),
                    trimmed,
                    "empty",
                    None,
                    false,
                )),
            });
        }

        Some(JsonStreamError {
            raw_error_body: None,
            error_type: "api_error",
            internal_detail: "json_stream_incomplete_json".to_string(),
            body_bytes: trimmed.len(),
            diagnostics: Some(upstream_body_diagnostics(
                "json_stream_sniffer",
                self.content_type.as_deref(),
                trimmed,
                "json_incomplete",
                None,
                false,
            )),
        })
    }

    fn protocol_error(&self, reason: &str) -> JsonStreamError {
        let trimmed = trim_ascii_whitespace(&self.buffer);
        let body_kind = if reason == "json_stream_error_body_too_large" {
            "json_too_large"
        } else {
            "json_protocol_error"
        };
        JsonStreamError {
            raw_error_body: None,
            error_type: "api_error",
            internal_detail: reason.to_string(),
            body_bytes: trimmed.len(),
            diagnostics: Some(upstream_body_diagnostics(
                "json_stream_sniffer",
                self.content_type.as_deref(),
                trimmed,
                body_kind,
                None,
                true,
            )),
        }
    }
}

fn is_json_media_type(content_type: &str) -> bool {
    content_type
        .split(';')
        .next()
        .map(|media_type| media_type.trim().eq_ignore_ascii_case("application/json"))
        .unwrap_or(false)
}

fn trim_ascii_whitespace(bytes: &[u8]) -> &[u8] {
    let start = bytes
        .iter()
        .position(|byte| !byte.is_ascii_whitespace())
        .unwrap_or(bytes.len());
    let end = bytes
        .iter()
        .rposition(|byte| !byte.is_ascii_whitespace())
        .map(|idx| idx + 1)
        .unwrap_or(start);
    &bytes[start..end]
}

fn json_string_at<'a>(value: &'a Value, pointers: &[&str]) -> Option<&'a str> {
    pointers
        .iter()
        .find_map(|pointer| value.pointer(pointer).and_then(Value::as_str))
        .filter(|text| !text.trim().is_empty())
}

fn upstream_body_diagnostics(
    trigger: &'static str,
    content_type: Option<&str>,
    raw_body: &[u8],
    body_kind: &'static str,
    parsed_json: Option<&Value>,
    partial: bool,
) -> serde_json::Value {
    let digest = hex::encode(Sha256::digest(raw_body));
    let first_non_whitespace = raw_body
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
    let eventstream_prelude_like = first_non_whitespace == "binary" && raw_body.len() >= 12;
    let mut json_top_level_keys: Vec<String> = parsed_json
        .and_then(Value::as_object)
        .map(|object| {
            let mut keys = object
                .keys()
                .take(16)
                .map(|key| key.chars().take(64).collect::<String>())
                .collect::<Vec<_>>();
            keys.sort();
            keys
        })
        .unwrap_or_default();
    json_top_level_keys.dedup();
    let code_present = parsed_json.is_some_and(|value| {
        json_string_at(
            value,
            &[
                "/__type",
                "/code",
                "/Code",
                "/type",
                "/error/type",
                "/error/code",
                "/error/Code",
            ],
        )
        .is_some()
    });
    let reason_present = parsed_json.is_some_and(|value| {
        json_string_at(
            value,
            &["/reason", "/Reason", "/error/reason", "/error/Reason"],
        )
        .is_some()
    });
    let message_present = parsed_json.is_some_and(|value| {
        json_string_at(
            value,
            &[
                "/message",
                "/Message",
                "/error/message",
                "/error/Message",
                "/error",
            ],
        )
        .is_some()
    });

    json!({
        "trigger": trigger,
        "bodyBytes": raw_body.len(),
        "contentType": content_type.unwrap_or("unknown"),
        "firstNonWhitespace": first_non_whitespace,
        "bodyKind": body_kind,
        "bodyFingerprint": format!("sha256:{}", &digest[..16]),
        "jsonTopLevelKeys": json_top_level_keys,
        "jsonErrorFields": {
            "codePresent": code_present,
            "reasonPresent": reason_present,
            "messagePresent": message_present
        },
        "eventstreamPreludeLike": eventstream_prelude_like,
        "eventstreamDecoded": false,
        "partial": partial
    })
}

fn classify_json_stream_error(
    value: &Value,
    raw_body: &[u8],
    content_type: Option<&str>,
) -> JsonStreamError {
    let code = json_string_at(
        value,
        &[
            "/__type",
            "/code",
            "/Code",
            "/type",
            "/error/type",
            "/error/code",
            "/error/Code",
        ],
    )
    .map(str::to_string);
    let reason = json_string_at(
        value,
        &["/reason", "/Reason", "/error/reason", "/error/Reason"],
    )
    .map(str::to_string);
    let message = json_string_at(
        value,
        &[
            "/message",
            "/Message",
            "/error/message",
            "/error/Message",
            "/error",
        ],
    )
    .map(str::to_string);

    let combined = [&code, &reason, &message]
        .into_iter()
        .filter_map(|value| value.as_deref())
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase();

    let error_type = if combined.contains("request_body_invalid")
        || combined.contains("invalid tool use")
        || combined.contains("validation")
        || combined.contains("bad request")
    {
        "invalid_request_error"
    } else if combined.contains("throttl")
        || combined.contains("too many requests")
        // 只认明确的限流写法："rate" 单独出现会命中 generate、accurate 之类的普通词。
        || combined.contains("rate limit")
        || combined.contains("rate_limit")
        || combined.contains("ratelimit")
        || combined.contains("rate exceeded")
    {
        "rate_limit_error"
    } else {
        "api_error"
    };

    let internal_detail = if code.is_none() && reason.is_none() && message.is_none() {
        "json_stream_unexpected_body".to_string()
    } else {
        format!(
            "json_stream_exception classified_as={} code_present={} reason_present={} message_present={}",
            error_type,
            code.is_some(),
            reason.is_some(),
            message.is_some()
        )
    };

    JsonStreamError {
        raw_error_body: Some(String::from_utf8_lossy(raw_body).into_owned()),
        error_type,
        internal_detail,
        body_bytes: raw_body.len(),
        diagnostics: Some(upstream_body_diagnostics(
            "json_stream_sniffer",
            content_type,
            raw_body,
            if code.is_none() && reason.is_none() && message.is_none() {
                "json_unexpected_body"
            } else {
                "json_error_envelope"
            },
            Some(value),
            false,
        )),
    }
}

#[allow(clippy::result_large_err)]
fn inspect_complete_upstream_body(
    content_type: Option<&str>,
    body: Bytes,
) -> Result<Bytes, JsonStreamError> {
    let mut sniffer = JsonStreamErrorSniffer::new(content_type);
    match sniffer.inspect(body) {
        JsonStreamSniffResult::Pass(body) => Ok(body),
        JsonStreamSniffResult::Error(error) => Err(error),
        JsonStreamSniffResult::Pending => {
            Err(sniffer.finish().unwrap_or_else(|| JsonStreamError {
                raw_error_body: None,
                error_type: "api_error",
                internal_detail: JSON_STREAM_INCOMPLETE_BODY_DETAIL.to_string(),
                body_bytes: 0,
                diagnostics: Some(upstream_body_diagnostics(
                    "json_stream_sniffer",
                    content_type,
                    &[],
                    "json_incomplete",
                    None,
                    false,
                )),
            }))
        }
    }
}

/// LLM 明文采集：非流式上游响应逐帧记录；无法按 EventStream 解码的部分整体记录。
fn capture_complete_upstream_body(request_id: &str, credential_id: Option<u64>, body: &[u8]) {
    let is_sse = body
        .iter()
        .position(|byte| !byte.is_ascii_whitespace())
        .map(|start| &body[start..])
        .is_some_and(|head| head.starts_with(b"data:") || head.starts_with(b"event:"));
    let mut decoder = upstream_decoder(is_sse.then_some("text/event-stream"));
    let mut decoded_any = false;
    let mut failure = decoder.feed(body).err().map(|error| error.to_string());
    if failure.is_none() {
        for result in decoder.decode_iter() {
            match result {
                Ok(frame) => {
                    decoded_any = true;
                    crate::diagnostics::capture::record_upstream_frame(
                        Some(request_id),
                        credential_id,
                        1,
                        &frame,
                    );
                }
                Err(error) => {
                    failure = Some(error.to_string());
                    break;
                }
            }
        }
    }
    if failure.is_none() && !decoder.is_clean_eof() {
        failure = Some(format!(
            "upstream eventstream ended with {} undecoded bytes",
            decoder.pending_bytes()
        ));
    }
    if !decoded_any || failure.is_some() {
        crate::diagnostics::capture::record("upstream_body", Some(request_id), || {
            json!({
                "credentialId": credential_id,
                "decodedFrames": decoded_any,
                "decodeError": failure,
                "body": crate::diagnostics::capture::body_json(body),
            })
        });
    }
}

fn decode_complete_eventstream(body: &[u8]) -> Result<Vec<Event>, String> {
    let is_sse = body
        .iter()
        .position(|byte| !byte.is_ascii_whitespace())
        .map(|start| &body[start..])
        .is_some_and(|head| {
            head.starts_with(b"data:") || head.starts_with(b"event:") || head.starts_with(b":")
        });
    let mut decoder = if is_sse {
        EventStreamDecoder::new_sse()
    } else {
        EventStreamDecoder::new()
    };
    decoder
        .feed(body)
        .map_err(|error| format!("upstream eventstream buffer error: {}", error))?;

    let mut events = Vec::new();
    for result in decoder.decode_iter() {
        let frame = result
            .map_err(|error| format!("upstream eventstream frame decode error: {}", error))?;
        let event = Event::from_frame(frame)
            .map_err(|error| format!("upstream event payload parse error: {}", error))?;
        events.push(event);
    }

    if !decoder.is_clean_eof() {
        return Err(format!(
            "upstream eventstream ended with {} undecoded bytes",
            decoder.pending_bytes()
        ));
    }
    if decoder.frames_decoded() == 0 {
        return Err(UPSTREAM_NO_FRAMES_DETAIL.to_string());
    }

    Ok(events)
}

const UPSTREAM_NO_FRAMES_DETAIL: &str = "upstream eventstream ended without any frames";

/// 上游返回 200 但没有任何输出的空回：只有 usage/metadata 侧信道事件、EventStream 一帧都没有、
/// 或标成 JSON 的响应体为空。这些都在本请求内排除该账号换号；是否冷却账号由全局开关
/// `credentialEmptyTurnCooldownEnabled` 决定（默认不冷却）。
fn is_empty_turn_detail(detail: &str) -> bool {
    detail == super::stream::UPSTREAM_SIDE_CHANNEL_ONLY_EOF_DETAIL
        || detail == UPSTREAM_NO_FRAMES_DETAIL
        || detail == JSON_STREAM_EMPTY_BODY_DETAIL
        || detail == JSON_STREAM_INCOMPLETE_BODY_DETAIL
}

/// 非流式完整响应是否为空轮次：没有任何文本、reasoning 或工具输出，也没有错误类事件，
/// 只有 usage/metadata/metering 侧信道事件。
fn non_stream_events_are_usage_only(events: &[Event]) -> bool {
    let mut saw_side_channel = false;
    for event in events {
        match event {
            Event::AssistantResponse(resp) if !resp.content.is_empty() => return false,
            Event::Code(code) if !code.content.is_empty() => return false,
            Event::ReasoningContent(reasoning)
                if !reasoning.text.is_empty()
                    || reasoning
                        .signature
                        .as_deref()
                        .is_some_and(|value| !value.is_empty())
                    || reasoning
                        .redacted_content
                        .as_deref()
                        .is_some_and(|value| !value.is_empty()) =>
            {
                return false;
            }
            Event::ToolUse(_)
            | Event::InvalidState(_)
            | Event::Error { .. }
            | Event::Exception { .. } => return false,
            // A content-filter refusal is an authoritative answer; retrying the same history
            // would only be filtered again.
            Event::Metadata(metadata) if metadata.content_filter_refusal().is_some() => {
                return false;
            }
            Event::Metadata(_)
            | Event::MessageMetadata(_)
            | Event::Metering(_)
            | Event::ContextUsage(_) => saw_side_channel = true,
            // 只带 messageStatus=COMPLETED 的空 assistantResponseEvent：上游声称完成但没有内容，
            // 与只有侧信道事件一样是空回，应换号重试。
            Event::AssistantResponse(resp)
                if resp
                    .message_status
                    .as_deref()
                    .is_some_and(|status| status.trim().eq_ignore_ascii_case("COMPLETED")) =>
            {
                saw_side_channel = true
            }
            _ => {}
        }
    }
    saw_side_channel
}

/// Error or exception event in a buffered non-stream response.
///
/// A non-stream response is assembled in full before anything is sent to the client, so a
/// failure event is retryable on another credential even after the upstream produced partial
/// output: the client has received nothing. Production 2026-10-21: four non-stream requests on
/// Fast account #1948 got partial text followed by "Encountered an unexpected error" and were
/// returned as 502 without trying another account.
/// 解析非流式工具参数。末尾多余的右括号、逗号或同一份参数的重复会先去掉（与流式一致，结果与模型
/// 本意相同）；真正截断或格式错误的参数返回原始解析错误。
fn non_stream_raw_failure_usage(
    events: &[Event],
) -> (
    Option<crate::kiro::model::events::MetadataTokenUsage>,
    Option<f64>,
) {
    let mut usage: Option<crate::kiro::model::events::MetadataTokenUsage> = None;
    let mut metering = None;
    for event in events {
        let incoming = match event {
            Event::Metadata(metadata) => metadata.token_usage.as_ref(),
            Event::MessageMetadata(metadata) => metadata.token_usage.as_ref(),
            _ => None,
        };
        if let Some(incoming) = incoming {
            usage
                .get_or_insert_with(Default::default)
                .merge_positive_from(incoming);
        }
        if let Event::Metering(event) = event {
            if event.usage.is_finite() {
                metering = Some(event.usage);
            }
            if usage
                .as_ref()
                .is_none_or(|value| !super::cache::metadata_usage_has_signal(value))
            {
                let incoming = crate::kiro::model::events::MetadataTokenUsage {
                    uncached_input_tokens: event.input_tokens,
                    output_tokens: event.output_tokens,
                    ..Default::default()
                };
                usage
                    .get_or_insert_with(Default::default)
                    .merge_positive_from(&incoming);
            }
        }
    }
    (usage, metering)
}

fn non_stream_has_output(events: &[Event]) -> bool {
    events.iter().any(|event| match event {
        Event::AssistantResponse(response) => !response.content.trim().is_empty(),
        Event::Code(code) => !code.content.trim().is_empty(),
        Event::ReasoningContent(reasoning) => {
            !reasoning.text.trim().is_empty()
                || reasoning
                    .redacted_content
                    .as_deref()
                    .is_some_and(|value| !value.trim().is_empty())
        }
        Event::ToolUse(_) => false,
        _ => false,
    }) || {
        let mut tools: HashMap<&str, String> = HashMap::new();
        events.iter().any(|event| {
            let Event::ToolUse(tool) = event else {
                return false;
            };
            let input = tools.entry(&tool.tool_use_id).or_default();
            input.push_str(&tool.input);
            input.is_empty() || parse_non_stream_tool_input(input).is_ok()
        })
    }
}

fn parse_non_stream_tool_input(buffer: &str) -> Result<serde_json::Value, serde_json::Error> {
    match super::stream::classify_tool_input_json(buffer) {
        super::stream::ToolInputJson::Cleaned(cleaned) => {
            tracing::info!(
                input_bytes = buffer.len(),
                cleaned_bytes = cleaned.len(),
                "上游工具参数末尾有多余内容，已去掉后按合法参数处理"
            );
            serde_json::from_str(&cleaned)
        }
        super::stream::ToolInputJson::Valid | super::stream::ToolInputJson::Invalid => {
            serde_json::from_str(buffer)
        }
    }
}

/// 非流式事件里是否有已结束、但参数无法修复的工具调用（同一个调用的分片拼起来再判断）。
fn non_stream_events_have_unrepairable_tool_input(events: &[Event]) -> bool {
    let mut buffers: HashMap<&str, String> = HashMap::new();
    for event in events {
        let Event::ToolUse(tool_use) = event else {
            continue;
        };
        let buffer = buffers.entry(tool_use.tool_use_id.as_str()).or_default();
        buffer.push_str(&tool_use.input);
        if tool_use.stop
            && super::stream::classify_tool_input_json(buffer)
                == super::stream::ToolInputJson::Invalid
        {
            return true;
        }
    }
    false
}

fn non_stream_events_have_incomplete_tool_input(events: &[Event]) -> bool {
    let mut pending: HashMap<&str, String> = HashMap::new();
    for event in events {
        if let Event::ToolUse(tool) = event {
            pending
                .entry(&tool.tool_use_id)
                .or_default()
                .push_str(&tool.input);
            if tool.stop {
                pending.remove(tool.tool_use_id.as_str());
            }
        }
    }
    pending.values().any(|input| {
        !input.is_empty()
            && super::stream::classify_tool_input_json(input)
                == super::stream::ToolInputJson::Invalid
    })
}

/// A pending permitted call is not a reason to replay the request. Continuation
/// fragments may omit the name, so resolve names per id before checking policy.
fn non_stream_has_permitted_tool_event(
    events: &[Event],
    policy: &ResponseToolPolicy,
    names: &HashMap<String, String>,
) -> bool {
    let mut calls: HashMap<&str, &str> = HashMap::new();
    for event in events {
        if let Event::ToolUse(tool) = event {
            let name = calls.entry(&tool.tool_use_id).or_default();
            if !tool.name.is_empty() {
                *name = &tool.name;
            }
        }
    }
    calls.values().any(|name| {
        name.is_empty()
            || !policy.is_unavailable(names.get(*name).map(String::as_str).unwrap_or(name))
    })
}

fn non_stream_has_filtered_protocol_output(
    events: &[Event],
    known_tool_names: &HashSet<String>,
) -> bool {
    let mut text =
        super::transcript_sanitizer::ToolTranscriptSanitizer::new(known_tool_names.iter().cloned());
    let mut thinking =
        super::transcript_sanitizer::ToolTranscriptSanitizer::new(known_tool_names.iter().cloned());
    let mut has_retained_output = false;
    let mut tools: HashMap<&str, String> = HashMap::new();
    for event in events {
        match event {
            Event::AssistantResponse(response) => {
                has_retained_output |= !text.push(&response.content).trim().is_empty();
            }
            Event::Code(code) => {
                has_retained_output |= !text.push(&code.content).trim().is_empty();
            }
            Event::ReasoningContent(reasoning) => {
                has_retained_output |= !thinking.push(&reasoning.text).trim().is_empty()
                    || reasoning
                        .redacted_content
                        .as_deref()
                        .is_some_and(|value| !value.trim().is_empty());
            }
            Event::ToolUse(tool) => {
                let input = tools.entry(&tool.tool_use_id).or_default();
                input.push_str(&tool.input);
                has_retained_output |=
                    tool.stop && (input.is_empty() || parse_non_stream_tool_input(input).is_ok());
            }
            _ => {}
        }
    }
    has_retained_output |= !text.finish().trim().is_empty() || !thinking.finish().trim().is_empty();
    !has_retained_output && (text.suppressed_blocks() > 0 || thinking.suppressed_blocks() > 0)
}

fn non_stream_status_error_event(events: &[Event]) -> Option<String> {
    events.iter().find_map(|event| match event {
        Event::Error {
            error_code,
            error_message,
        } => Some(format!(
            "upstream error event {}: {}",
            error_code, error_message
        )),
        Event::Exception {
            exception_type,
            message,
        } if exception_type != "ContentLengthExceededException" => Some(format!(
            "upstream exception event {}: {}",
            exception_type, message
        )),
        _ => None,
    })
}

#[cfg(test)]
fn non_stream_status_error_before_first_output(events: &[Event]) -> Option<String> {
    let mut saw_output = false;
    for event in events {
        match event {
            Event::AssistantResponse(resp) if !resp.content.is_empty() => {
                saw_output = true;
            }
            Event::Code(code) if !code.content.is_empty() => {
                saw_output = true;
            }
            Event::ReasoningContent(reasoning)
                if !reasoning.text.is_empty()
                    || reasoning
                        .signature
                        .as_deref()
                        .is_some_and(|value| !value.is_empty())
                    || reasoning
                        .redacted_content
                        .as_deref()
                        .is_some_and(|value| !value.is_empty()) =>
            {
                saw_output = true;
            }
            Event::ToolUse(tool_use)
                if !tool_use.name.is_empty()
                    || !tool_use.tool_use_id.is_empty()
                    || !tool_use.input.is_empty() =>
            {
                saw_output = true;
            }
            Event::Error {
                error_code,
                error_message,
            } if !saw_output => {
                return Some(format!(
                    "upstream error event {}: {}",
                    error_code, error_message
                ));
            }
            Event::Exception {
                exception_type,
                message,
            } if !saw_output && exception_type != "ContentLengthExceededException" => {
                return Some(format!(
                    "upstream exception event {}: {}",
                    exception_type, message
                ));
            }
            _ => {}
        }
    }
    None
}

/// 创建 ping 事件的 SSE 字符串
fn create_ping_sse() -> Bytes {
    Bytes::from("event: ping\ndata: {\"type\": \"ping\"}\n\n")
}

/// Ends the stream on an error. Before anything reached the client the response headers are
/// still unsent, so the failure is handed to the caller (which answers with a JSON error and a
/// 5xx status) and no bytes are emitted; afterwards the error goes out as an SSE `error` event.
fn finish_stream_error(
    state: &mut SseStreamState,
    status: UsageRecordStatus,
    terminal_reason: StreamTerminalReason,
) -> Vec<Result<Bytes, Infallible>> {
    let detail = state.ctx.stream_error_detail();
    if state.downstream_committed
        && !state.ctx.has_delivered_answer()
        && !state.ctx.has_emitted_content()
        && let Some((_, detail)) = &detail
        && is_empty_turn_detail(detail)
    {
        let request = &state.usage_guard.context().request;
        if !request.delivered.lock().has_answer() {
            request
                .latency
                .inference_attempt_budget
                .record_empty_response(
                    super::pool_screening::PoolSide::Local,
                    Some(state.completion.credential_id()),
                    detail,
                    None,
                );
        }
    }
    let reason = match terminal_reason {
        StreamTerminalReason::UpstreamIdleTimeout => StreamRetryReason::IdleTimeout,
        StreamTerminalReason::FirstOutputTimeout => StreamRetryReason::FirstOutputTimeout,
        StreamTerminalReason::ProtocolContamination => StreamRetryReason::ProtocolContamination,
        _ => StreamRetryReason::ProtocolError,
    };
    let return_empty = !state
        .usage_guard
        .context()
        .request
        .latency
        .inference_attempt_budget
        .policy_interrupted()
        && !state
            .usage_guard
            .context()
            .request
            .latency
            .inference_attempt_budget
            .remaining_first_output_timeout()
            .is_some_and(|remaining| remaining.is_zero())
        && !state.ctx.has_delivered_answer()
        && !state.ctx.has_emitted_content()
        && detail.as_ref().is_some_and(|(_, detail)| {
            state.empty_response_config.as_ref().is_some_and(|config| {
                config
                    .rule_for(reason, detail)
                    .final_action(state.attempt_number)
                    == EmptyResponseAction::ReturnEmpty
            })
        });
    if return_empty {
        state.usage_guard.context().request.merge_error_metadata(Some(json!({ "acceptedEmptyResponse": { "reason": detail, "attempt": state.attempt_number } })));
        state.ctx.accept_empty_terminal();
    }
    let committed = state.downstream_committed;
    let bytes = finish_stream_with_recorded_error(
        &mut state.ctx,
        &state.usage_guard,
        status,
        terminal_reason,
        &state.decoder,
        state.attempt_number,
        committed,
    );
    state.finished = true;
    if !committed && !return_empty {
        let (error_type, detail) =
            detail.unwrap_or_else(|| ("api_error".to_string(), String::new()));
        let empty_turn = is_empty_turn_detail(&detail);
        if let Ok(mut slot) = state.precommit_failure.lock() {
            *slot = Some(PrecommitStreamFailure {
                error_type,
                detail,
                empty_turn,
                timeout_kind: match terminal_reason {
                    StreamTerminalReason::FirstOutputTimeout => {
                        Some(UpstreamTimeoutKind::FirstOutput)
                    }
                    StreamTerminalReason::UpstreamIdleTimeout => Some(UpstreamTimeoutKind::Idle),
                    StreamTerminalReason::UpstreamMaxDuration => {
                        Some(UpstreamTimeoutKind::Response)
                    }
                    _ => None,
                },
            });
        }
        return Vec::new();
    }
    prepend_initial_bytes_if_needed(state, bytes, true)
}

fn finish_stream_with_recorded_error(
    ctx: &mut StreamContext,
    usage_guard: &StreamUsageGuard,
    status: UsageRecordStatus,
    terminal_reason: StreamTerminalReason,
    decoder: &EventStreamDecoder,
    attempt_number: u32,
    downstream_committed: bool,
) -> Vec<Result<Bytes, Infallible>> {
    let error_detail = ctx.stream_error_detail();
    ctx.restore_committed_delivery(if downstream_committed {
        usage_guard.context().request.delivered.lock().clone()
    } else {
        Default::default()
    });
    let final_events = ctx.generate_final_events();
    usage_guard
        .context()
        .request
        .mark_stream_terminal(terminal_reason);
    usage_guard
        .context()
        .request
        .mark_stream_events(&final_events);
    record_upstream_stream_end(
        usage_guard,
        terminal_reason,
        error_detail.as_ref().map(|(_, detail)| detail.clone()),
        attempt_number,
        decoder,
        downstream_committed,
    );
    // StreamContext observes generated events before the surrounding transport chunk is
    // accepted. A later policy frame can discard that whole batch. Settle only the batches
    // handed downstream; an entirely uncommitted failure has no delivered billable output.
    *usage_guard.context().request.billing_override.lock() = Some(if downstream_committed {
        usage_guard
            .context()
            .request
            .delivered
            .lock()
            .partial_usage()
    } else {
        super::response_delivery::zero_usage()
    });
    usage_guard
        .context()
        .record_stream_failure_from_context_with_public_error(
            status,
            ctx.final_usage(),
            error_detail,
            ctx.metadata_usage(),
            ctx.context_input_tokens,
            ctx.kiro_metering_usage(),
            public_error_from_stream_events(&final_events),
        );
    usage_guard.complete();
    final_events
        .into_iter()
        .map(|event| Ok(Bytes::from(event.to_sse_string())))
        .collect()
}

fn record_upstream_stream_end(
    usage_guard: &StreamUsageGuard,
    terminal_reason: StreamTerminalReason,
    detail: Option<String>,
    attempt_number: u32,
    decoder: &EventStreamDecoder,
    downstream_committed: bool,
) {
    if !crate::diagnostics::capture::is_active() {
        return;
    }
    let reason = serde_json::to_string(&terminal_reason)
        .unwrap_or_else(|_| "\"internal_error\"".to_string())
        .trim_matches('"')
        .to_string();
    crate::diagnostics::capture::record(
        "upstream_stream_end",
        Some(&usage_guard.context().request.request_id),
        || {
            json!({
                "reason": reason,
                "detail": detail,
                "attempt": attempt_number,
                "framesDecoded": decoder.frames_decoded(),
                "pendingBytes": decoder.pending_bytes(),
                "downstreamCommitted": downstream_committed,
            })
        },
    );
}

fn sse_bytes_from_events(events: Vec<SseEvent>) -> Vec<Result<Bytes, Infallible>> {
    events
        .into_iter()
        .map(|event| Ok(Bytes::from(event.to_sse_string())))
        .collect()
}

fn retain_pre_refusal_answer_events(events: &mut Vec<SseEvent>) {
    let answer_block_indices = events
        .iter()
        .filter(|event| event.event == "content_block_delta")
        .filter(|event| {
            matches!(
                event.data.pointer("/delta/type").and_then(Value::as_str),
                Some("text_delta" | "thinking_delta" | "signature_delta")
            )
        })
        .filter_map(|event| event.data.get("index").and_then(Value::as_i64))
        .collect::<HashSet<_>>();
    events.retain(|event| match event.event.as_str() {
        "content_block_start" => {
            event
                .data
                .get("index")
                .and_then(Value::as_i64)
                .is_some_and(|index| answer_block_indices.contains(&index))
                && matches!(
                    event
                        .data
                        .pointer("/content_block/type")
                        .and_then(Value::as_str),
                    Some("text" | "thinking" | "redacted_thinking")
                )
        }
        "content_block_delta" | "content_block_stop" => event
            .data
            .get("index")
            .and_then(Value::as_i64)
            .is_some_and(|index| answer_block_indices.contains(&index)),
        _ => false,
    });
}

fn mark_stream_downstream_committed(state: &mut SseStreamState) {
    state
        .usage_guard
        .context()
        .request
        .latency
        .inference_attempt_budget
        .mark_downstream_committed();
    state.downstream_committed = true;
}

fn prepend_initial_bytes_if_needed(
    state: &mut SseStreamState,
    mut bytes: Vec<Result<Bytes, Infallible>>,
    commit_initial: bool,
) -> Vec<Result<Bytes, Infallible>> {
    if !state.downstream_committed && (commit_initial || !bytes.is_empty()) {
        let mut combined = sse_bytes_from_events(std::mem::take(&mut state.initial_events));
        combined.append(&mut bytes);
        mark_stream_downstream_committed(state);
        return combined;
    }

    if !bytes.is_empty() {
        mark_stream_downstream_committed(state);
    }
    bytes
}

fn sse_bytes_from_events_with_initial(
    state: &mut SseStreamState,
    events: Vec<SseEvent>,
    commit_initial: bool,
) -> Vec<Result<Bytes, Infallible>> {
    let bytes = sse_bytes_from_events(events);
    prepend_initial_bytes_if_needed(state, bytes, commit_initial)
}

enum StreamRetryOutcome {
    Retried(SseStreamState),
    NotRetried(SseStreamState),
}

/// 上游只回 usage/metadata 就 EOF（空轮次）时，首输出前那一次重试使用的请求：去掉原生
/// reasoning 字段、历史 reasoning 和可见 thinking 输出策略，注入项开启时再在当前轮末尾追加
/// 续写提示。现网同一请求原样重发（含换号）几乎总是再次为空，重试必须改变请求。无法解析时
/// 返回 None。
fn usage_only_retry_request(
    request_body: &str,
    kiro_request: Option<&KiroRequest>,
    empty_turn_nudge: Option<&str>,
) -> Option<(String, KiroRequest)> {
    let mut request = match kiro_request {
        Some(request) => request.clone(),
        None => serde_json::from_str::<KiroRequest>(request_body).ok()?,
    };
    request.additional_model_request_fields = None;
    request.conversation_state.clear_history_reasoning_content();
    for message in &mut request.conversation_state.history {
        if let crate::kiro::model::requests::conversation::Message::User(user) = message {
            super::converter::strip_thinking_output_policy(&mut user.user_input_message.content);
        }
    }
    super::converter::strip_thinking_output_policy(
        &mut request
            .conversation_state
            .current_message
            .user_input_message
            .content,
    );
    if let Some(nudge) = empty_turn_nudge {
        super::empty_turn_nudge::append_empty_turn_nudge(&mut request, nudge);
    }
    let body = serialize_kiro_request(&request).ok()?;
    // 上游已经处理过这一轮，重发换新的会话标识。
    let body = crate::kiro::provider::refresh_kiro_request_identity(&body).unwrap_or(body);
    Some((body, request))
}

enum NonStreamRetryOutcome {
    Upstream(Box<crate::kiro::provider::KiroApiResponse>),
    Rerouted(Response),
}

struct NonStreamEmptyTurnRetry<'a> {
    provider: &'a Arc<KiroProvider>,
    request_body: &'a str,
    kiro_request: &'a KiroRequest,
    request_id: &'a str,
    external_fallback: Option<&'a ExternalFallbackContext>,
    capacity_weight_units: u32,
    model: &'a str,
    stream_retry_config: &'a LocalStreamRetryConfig,
    attempt: u32,
    usage_context: &'a RequestUsageContext,
}

/// 非流式零帧或空响应体：在首输出前重试次数内排除该账号并换号重发原请求。
///
/// 返回 `Some` 表示已拿到新账号的响应，调用方继续读取；`None` 表示没有拿到新响应（首输出前重试
/// 关闭、次数用完，或换号请求没能发出），调用方上报空回后按失败终态返回。换号请求发出前，这里
/// 已经替当前账号上报过空回；空回上报只生效一次，调用方再报不会重复计。
/// 上游已经处理过这一轮之后的非流式重发：换新的会话标识（见 `refresh_kiro_request_identity`）。
fn retry_body_with_fresh_identity(request_body: &str) -> std::borrow::Cow<'_, str> {
    crate::kiro::provider::refresh_kiro_request_identity(request_body)
        .map(std::borrow::Cow::Owned)
        .unwrap_or(std::borrow::Cow::Borrowed(request_body))
}

/// 非流式空回重试前的等待（原账号并发已释放，不占账号）。
async fn wait_before_empty_turn_retry(
    provider: &crate::kiro::provider::KiroProvider,
    retry_index: u32,
    attempt_budget: &InferenceAttemptBudget,
) {
    let delay = super::empty_turn_policy::empty_turn_retry_delay(
        &attempt_budget
            .provider_config()
            .unwrap_or_else(|| provider.runtime_config_snapshot()),
        retry_index,
        fastrand::f64(),
    );
    let delay = attempt_budget
        .dispatch_remaining()
        .map_or(delay, |remaining| delay.min(remaining));
    if !delay.is_zero() {
        tokio::time::sleep(delay).await;
    }
}

async fn retry_non_stream_empty_turn(
    retry: NonStreamEmptyTurnRetry<'_>,
    completion: &crate::kiro::provider::KiroApiCompletion,
    detail: &str,
) -> Option<NonStreamRetryOutcome> {
    if is_empty_turn_detail(detail) {
        retry
            .usage_context
            .latency
            .inference_attempt_budget
            .record_empty_response(
                super::pool_screening::PoolSide::Local,
                Some(completion.credential_id()),
                detail,
                None,
            );
    }
    let config = retry.stream_retry_config;
    let reason = if detail == super::stream::UPSTREAM_SIDE_CHANNEL_ONLY_EOF_DETAIL {
        StreamRetryReason::UsageOnly
    } else if detail == RESPONSE_PROTOCOL_CONTAMINATION_DETAIL
        || detail == FILTERED_TOOL_OUTPUT_DETAIL
    {
        StreamRetryReason::ProtocolContamination
    } else if detail.starts_with("upstream stream read error:") {
        StreamRetryReason::ReadError
    } else {
        StreamRetryReason::ProtocolError
    };
    let rule = config.rule_for(reason, detail);
    let max_attempts = rule.max_retries.saturating_add(1);
    if !config.can_retry(reason, detail, retry.attempt) {
        return None;
    }
    tracing::warn!(
        request_id = %retry.request_id,
        attempt = retry.attempt,
        next_attempt = retry.attempt.saturating_add(1),
        max_attempts,
        reason = reason.as_str(),
        detail = %detail,
        "本地 Kiro 非流式响应为空，换号重试"
    );
    let attempt_budget = retry.usage_context.latency.inference_attempt_budget.clone();
    if rule.force_different_credential {
        attempt_budget.exclude_empty_turn_credential(completion.credential_id());
    }
    if is_empty_turn_detail(detail) {
        completion.report_empty_turn(detail);
    } else if detail == FILTERED_TOOL_OUTPUT_DETAIL {
        completion.release();
    } else {
        completion.report_upstream_body_status_failure(detail);
    }
    wait_before_empty_turn_retry(retry.provider, retry.attempt.max(1), &attempt_budget).await;
    let consumed_before = attempt_budget.snapshot().consumed;
    let retry_body = retry_body_with_fresh_identity(retry.request_body);
    let retry_dispatch = call_api_maybe_fail_fast(
        retry.provider,
        &retry_body,
        Some(retry.kiro_request),
        Some(retry.request_id),
        retry.external_fallback,
        retry.capacity_weight_units,
        Some(retry.model),
        attempt_budget.clone(),
    )
    .await;
    let retry_sends = attempt_budget
        .snapshot()
        .consumed
        .saturating_sub(consumed_before);
    if retry_sends > 0 {
        retry
            .usage_context
            .mark_stream_retry_sends(retry_sends, reason);
    } else if retry_dispatch.is_err() {
        retry
            .usage_context
            .mark_stream_retry_dispatch_failure(reason);
    }
    match retry_dispatch {
        Ok(response) => Some(NonStreamRetryOutcome::Upstream(Box::new(response))),
        Err(error) => {
            tracing::warn!(
                request_id = %retry.request_id,
                error = %error,
                "非流式空响应的换号重试未能发出"
            );
            let mut attempts = completion.attempts().to_vec();
            attempts.extend(KiroProvider::diagnostic_attempts_from_error(&error));
            forced_target_routing::retry(retry.usage_context, attempts)
                .await
                .map(NonStreamRetryOutcome::Rerouted)
        }
    }
}

/// 流式空轮次：把重试计划替换为 [`usage_only_retry_request`]。返回是否替换成功。
/// Captures a request whose upstream stayed usage-only until the pre-output retries ran out.
/// 空回（重试用尽仍没有任何内容）的对外错误响应：状态码按 `emptyTurnErrorStatusCode`，默认 502。
fn empty_turn_error_response(config: &Config, request_id: &str) -> Response {
    let (status, error_type) = super::empty_turn_policy::empty_turn_status(config);
    envelope::error_response_with_id(
        status,
        error_type,
        envelope::public_message_with_error_id(envelope::PUBLIC_EMPTY_RESPONSE_MESSAGE, request_id),
        request_id,
    )
}

fn filtered_tool_output_response(request_id: &str) -> Response {
    let mut response = envelope::json_response_with_id(
        StatusCode::BAD_GATEWAY,
        json!({"type":"error", "error":super::tool_use_policy::filtered_tool_output_error(), "request_id":request_id}),
        request_id,
        None,
    );
    response.headers_mut().insert(
        "x-error-source",
        axum::http::HeaderValue::from_static("local"),
    );
    response.headers_mut().insert(
        "x-error-code",
        axum::http::HeaderValue::from_static("local_tool_output_filtered"),
    );
    response
}

fn empty_response_terminal_response(
    config: &Config,
    request_id: &str,
    model: &str,
    scenario: EmptyResponseScenario,
    attempt: u32,
) -> Response {
    let mut legacy = EmptyResponseRule::retry(0);
    legacy.action = EmptyResponseAction::Error;
    if config
        .empty_response_policy
        .resolve(scenario, legacy)
        .final_action(attempt)
        == EmptyResponseAction::ReturnEmpty
    {
        envelope::json_response_with_id(
            StatusCode::OK,
            json!({
                "id": envelope::message_id(), "type": "message", "role": "assistant",
                "content": [], "model": model, "stop_reason": "end_turn", "stop_sequence": null,
                "usage": super::response_delivery::zero_usage().to_anthropic_usage_json()
            }),
            request_id,
            None,
        )
    } else {
        empty_turn_error_response(config, request_id)
    }
}

fn record_usage_only_capture(credential_usage: &CredentialUsageContext, attempts: u32) {
    let request = &credential_usage.request;
    if let Some(capture) = request.request_capture.as_ref() {
        capture.record_usage_only(&request.capture_meta(), attempts);
    }
}

fn prepare_usage_only_stream_retry_plan(plan: &mut StreamRetryPlan) -> bool {
    let Some((body, request)) = usage_only_retry_request(
        &plan.request_body,
        plan.kiro_request.as_deref(),
        plan.config.empty_turn_nudge.as_deref(),
    ) else {
        return false;
    };
    plan.request_body = Arc::<str>::from(body);
    plan.kiro_request = Some(Arc::new(request));
    true
}

/// Boxed so the large retry future is not inlined into every call site of the SSE unfold closure
/// (there are about a dozen); inlining them overflows the 8 MB runtime thread stack in debug builds.
fn retry_stream_before_downstream_commit(
    state: SseStreamState,
    reason: StreamRetryReason,
    detail: String,
) -> futures::future::BoxFuture<'static, StreamRetryOutcome> {
    Box::pin(retry_stream_before_downstream_commit_inner(
        state, reason, detail,
    ))
}

async fn retry_stream_before_downstream_commit_inner(
    mut state: SseStreamState,
    reason: StreamRetryReason,
    detail: String,
) -> StreamRetryOutcome {
    if !state.downstream_committed
        && (reason == StreamRetryReason::UsageOnly || is_empty_turn_detail(&detail))
    {
        state
            .usage_guard
            .context()
            .request
            .latency
            .inference_attempt_budget
            .record_empty_response(
                super::pool_screening::PoolSide::Local,
                Some(state.completion.credential_id()),
                &detail,
                None,
            );
    }
    if state
        .usage_guard
        .context()
        .request
        .latency
        .inference_attempt_budget
        .policy_interrupted()
    {
        return StreamRetryOutcome::NotRetried(state);
    }
    if state.downstream_committed {
        return StreamRetryOutcome::NotRetried(state);
    }

    let Some(mut plan) = state.retry_plan.clone() else {
        return StreamRetryOutcome::NotRetried(state);
    };
    let rule = plan.config.rule_for(reason, &detail);
    let max_attempts = rule.max_retries.saturating_add(1);
    if !plan.config.can_retry(reason, &detail, state.attempt_number) {
        return StreamRetryOutcome::NotRetried(state);
    }

    if detail == FILTERED_TOOL_OUTPUT_DETAIL {
        let request = plan
            .kiro_request
            .as_deref()
            .cloned()
            .or_else(|| serde_json::from_str::<KiroRequest>(&plan.request_body).ok());
        if let Some(mut request) = request
            && let Some(repair) = plan
                .context_template
                .response_tool_policy
                .repair_filtered_tool_retry(&mut request)
            && let Ok(body) = serialize_kiro_request(&request)
        {
            plan.request_body = Arc::<str>::from(body);
            plan.kiro_request = Some(Arc::new(request));
            plan.base_usage_context
                .merge_error_metadata(Some(json!({"toolRetryRepair":repair})));
            // A later read/usage-only retry must not resurrect the
            // original placeholder definitions after this repair.
            state.retry_plan = Some(plan.clone());
        }
    }

    let mut snapshot = json!({
        "credentialId": state.completion.credential_id(), "attempt": state.attempt_number,
        "reason": if detail == FILTERED_TOOL_OUTPUT_DETAIL { detail.as_str() } else { reason.as_str() }, "tokenUsage": state.ctx.metadata_usage(),
        "metering": state.ctx.kiro_metering_usage(),
    });
    if detail == FILTERED_TOOL_OUTPUT_DETAIL {
        snapshot["credentialLabel"] = json!(state.usage_guard.context().credential_label);
        snapshot["droppedToolUses"] = json!(state.ctx.response_tool_gate().dropped_summaries());
    }
    state
        .usage_guard
        .context()
        .request
        .record_upstream_attempt_snapshot(snapshot);
    let next_attempt = state.attempt_number.saturating_add(1);
    tracing::warn!(
        request_id = %plan.request_id,
        attempt = state.attempt_number,
        next_attempt,
        max_attempts,
        reason = reason.as_str(),
        detail = %detail,
        "本地 Kiro 流式响应在首个下游事件前失败，准备换号重试"
    );

    let attempt_budget = plan
        .base_usage_context
        .latency
        .inference_attempt_budget
        .clone();
    if rule.force_different_credential {
        attempt_budget.exclude_empty_turn_credential(state.completion.credential_id());
    }
    if reason == StreamRetryReason::UsageOnly
        || is_empty_turn_detail(&detail)
        || reason == StreamRetryReason::ModelAccessRestricted
    {
        // 空回：本请求内排除该账号换号；是否冷却由全局开关决定（默认不冷却）。
        state.completion.report_empty_turn(detail.clone());
    } else if super::stream::is_tool_input_failure_detail(&detail)
        || detail == FILTERED_TOOL_OUTPUT_DETAIL
    {
        // 工具参数问题出在本轮输出，与账号无关：不冷却账号、不记会话失败；只在本请求内
        // 排除该账号，换号重试时不再选回它。
        state.completion.report_content_failure();
    } else {
        // 上游故障默认不冷却账号，所以要在本请求内排除它，换号时不再选回同一个账号。
        state
            .completion
            .report_upstream_stream_failure(detail.clone());
    }
    let previous_attempts = state.completion.attempts().to_vec();
    state.prior_attempts =
        merge_credential_attempts(std::mem::take(&mut state.prior_attempts), previous_attempts);
    state.usage_guard.complete();
    // 上游已经处理过这一轮：重发换新的会话标识，否则上游会以 Improperly formed request 拒绝。
    let retry_body = crate::kiro::provider::refresh_kiro_request_identity(&plan.request_body)
        .map(Arc::<str>::from)
        .unwrap_or_else(|| plan.request_body.clone());
    if reason == StreamRetryReason::UsageOnly || is_empty_turn_detail(&detail) {
        // 空回重试的等待：原账号的并发已经释放，等待期间不占账号。等待不能越过首输出前的
        // 保留窗口——窗口一到就要开始给客户端发字节，之后不能再换号。
        let config = plan
            .base_usage_context
            .latency
            .inference_attempt_budget
            .provider_config()
            .unwrap_or_else(|| plan.provider.runtime_config_snapshot());
        let delay = super::empty_turn_policy::empty_turn_retry_delay(
            &config,
            state.attempt_number,
            fastrand::f64(),
        );
        if !delay.is_zero() {
            let remaining = state
                .pre_output_hold_deadline
                .map(|deadline| deadline.saturating_duration_since(Instant::now()));
            if remaining.is_some_and(|remaining| remaining <= delay) {
                tracing::info!(
                    request_id = %plan.request_id,
                    delay_ms = delay.as_millis() as u64,
                    "空回重试等待会越过首输出前保留窗口，不再重试"
                );
                return StreamRetryOutcome::NotRetried(state);
            }
            tokio::time::sleep(delay).await;
        }
    }
    let consumed_before = attempt_budget.snapshot().consumed;
    let retry_dispatch = call_api_stream_maybe_fail_fast(
        &plan.provider,
        retry_body.as_ref(),
        plan.kiro_request.as_deref(),
        Some(&plan.request_id),
        plan.external_fallback.as_ref(),
        plan.capacity_weight_units,
        plan.dispatch_model_filter.as_deref(),
        attempt_budget.clone(),
    )
    .await;
    let retry_sends = attempt_budget
        .snapshot()
        .consumed
        .saturating_sub(consumed_before);
    if retry_sends > 0 {
        plan.base_usage_context
            .mark_stream_retry_sends(retry_sends, reason);
    } else if retry_dispatch.is_err() {
        plan.base_usage_context
            .mark_stream_retry_dispatch_failure(reason);
    }

    match retry_dispatch {
        Ok(response) => {
            let (response, completion) = response.into_parts();
            let thinking_signature_retry_succeeded = completion.attempts().iter().any(|attempt| {
                attempt.action == "response_headers_received_after_thinking_signature_retry"
            });
            let next_retry_plan = thinking_signature_retry_succeeded.then(|| {
                let Some(request) = plan.kiro_request.as_deref() else {
                    tracing::warn!(
                        request_id = %plan.request_id,
                        "thinking signature stream retry succeeded without a typed request; disabling further precommit retries"
                    );
                    return None;
                };
                let mut request = request.clone();
                if request
                    .conversation_state
                    .clear_history_reasoning_content()
                    == 0
                {
                    return None;
                }
                match serialize_kiro_request(&request) {
                    Ok(body) => {
                        let mut updated = plan.clone();
                        updated.request_body = Arc::<str>::from(body);
                        updated.kiro_request = Some(Arc::new(request));
                        Some(updated)
                    }
                    Err(_) => {
                        tracing::warn!(
                            request_id = %plan.request_id,
                            "failed to preserve stripped request after thinking signature stream retry"
                        );
                        None
                    }
                }
            });
            let credential_attempts = merge_credential_attempts(
                state.prior_attempts.clone(),
                completion.attempts().to_vec(),
            );
            let credential_usage = prepare_credential_usage_context(
                plan.base_usage_context.clone(),
                &plan.provider,
                completion.credential_id(),
                completion.sticky_bound(),
                completion.fallback_from_sticky(),
                credential_attempts,
            );
            let mut state = state.with_retry_attempt(response, completion, credential_usage);
            if let Some(next_retry_plan) = next_retry_plan {
                state.retry_plan = next_retry_plan;
            }
            StreamRetryOutcome::Retried(state)
        }
        Err(err) => {
            if let Some(control) = super::pool_screening::PoolScreeningControl::from_error(&err) {
                state
                    .ctx
                    .record_stream_error("permission_error", control.public_risk().detail());
                return StreamRetryOutcome::NotRetried(state);
            }
            let retry_detail = format!("stream retry dispatch failed: {}", err);
            let mut attempts = state.prior_attempts.clone();
            attempts.extend(KiroProvider::diagnostic_attempts_from_error(&err));
            if let Some(response) =
                forced_target_routing::retry(&plan.base_usage_context, attempts).await
            {
                state.usage_guard.complete();
                state.retry_plan = None;
                state.external_passthrough = Some(
                    external_passthrough_stream(
                        ExternalPoolForwardOutcome::Response(response),
                        &plan.request_id,
                    )
                    .await,
                );
                return StreamRetryOutcome::Retried(state);
            }
            if let Some(external) = plan.external_fallback.as_ref() {
                let message = err.to_string();
                let classification_attempts = KiroProvider::diagnostic_attempts_from_error(&err);
                let diagnostic_attempts = merge_credential_attempts(
                    state.prior_attempts.clone(),
                    classification_attempts.clone(),
                );
                if let Some(outcome) = external
                    .fallback_after_local_error_outcome_at_stage(
                        &plan.request_id,
                        &message,
                        KiroProvider::call_failure_kind_from_error(&err),
                        local_scheduler_error_kind(&err),
                        classification_attempts,
                        diagnostic_attempts,
                        Some(STREAM_PRECOMMIT_RETRY_FALLBACK_STAGE),
                    )
                    .await
                {
                    tracing::warn!(
                        request_id = %plan.request_id,
                        reason = reason.as_str(),
                        error = %retry_detail,
                        "本地 Kiro 流式首输出前重试没有可用账号，转外部池继续"
                    );
                    // The external manager records usage for this request from here on, so the
                    // local attempt must not write a second, failed record.
                    if let ExternalPoolForwardOutcome::Control(control) = outcome {
                        state.ctx.record_stream_error(
                            "permission_error",
                            control.public_risk().detail(),
                        );
                        // The caller has not committed any response. Leave the
                        // typed receipt on the budget and finish without bytes;
                        // request entry performs the single legal handoff.
                        state.retry_plan = None;
                        state.external_passthrough = None;
                        return StreamRetryOutcome::NotRetried(state);
                    }
                    state.retry_plan = None;
                    state.external_passthrough =
                        Some(external_passthrough_stream(outcome, &plan.request_id).await);
                    return StreamRetryOutcome::Retried(state);
                }
            }
            tracing::error!(
                request_id = %plan.request_id,
                reason = reason.as_str(),
                error = %retry_detail,
                "本地 Kiro 流式首输出前重试失败"
            );
            if let Some(config) = state.empty_response_config.as_mut()
                && let Some(scenario) = empty_response_scenario(reason, &detail)
            {
                let mut exhausted = config.rule_for(reason, &detail);
                exhausted.action = exhausted.on_exhausted;
                config
                    .empty_response_policy
                    .scenarios
                    .insert(scenario, exhausted);
            }
            state
                .usage_guard
                .context()
                .request
                .merge_error_metadata(Some(
                    json!({ "emptyResponseRetryDispatchError": retry_detail }),
                ));
            state.ctx.record_stream_error("api_error", detail);
            StreamRetryOutcome::NotRetried(state)
        }
    }
}

/// `localPreflight.stage` for external fallbacks taken by the pre-output stream retry.
const STREAM_PRECOMMIT_RETRY_FALLBACK_STAGE: &str = "stream_precommit_retry";
/// Largest external error body read when turning it into an SSE error event.
const EXTERNAL_PASSTHROUGH_ERROR_BODY_MAX_BYTES: usize = 64 * 1024;

/// Turns the external fallback result into the bytes forwarded on the already-open SSE stream.
///
/// The response headers (200, `text/event-stream`) were sent with the local attempt, so the
/// external status code cannot reach the client any more. A successful external stream is
/// forwarded unchanged; any error becomes one SSE `error` event, the same shape Claude Code
/// receives for other errors after the stream has started.
async fn external_passthrough_stream(
    outcome: ExternalPoolForwardOutcome,
    request_id: &str,
) -> BoxStream<'static, Result<Bytes, axum::Error>> {
    let response = match outcome {
        ExternalPoolForwardOutcome::FinalError(error) => error.into_response(request_id),
        ExternalPoolForwardOutcome::Response(response) => response,
        // A pool screening policy already built its own public response; the stream has been
        // opened locally, so it is forwarded as the error body of this stream.
        ExternalPoolForwardOutcome::Control(control) => control.response(request_id),
    };
    if response.status().is_success() {
        return response.into_body().into_data_stream().boxed();
    }
    let error = {
        let status = response.status();
        let body = axum::body::to_bytes(
            response.into_body(),
            EXTERNAL_PASSTHROUGH_ERROR_BODY_MAX_BYTES,
        )
        .await
        .ok()
        .and_then(|body| serde_json::from_slice::<serde_json::Value>(&body).ok());
        let error = body
            .as_ref()
            .and_then(|value| value.get("error"))
            .filter(|value| value.is_object());
        let error_type = error
            .and_then(|error| error.get("type"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or("api_error")
            .to_string();
        let message = error
            .and_then(|error| error.get("message"))
            .and_then(serde_json::Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| {
                envelope::public_message_with_error_id(
                    envelope::PUBLIC_TEMPORARY_FAILURE_MESSAGE,
                    request_id,
                )
            });
        tracing::warn!(
            request_id,
            status = status.as_u16(),
            error_type = %error_type,
            "外部池回退返回错误响应，按 SSE error 事件下发"
        );
        error
            .cloned()
            .unwrap_or_else(|| json!({"type": error_type, "message": message}))
    };
    let event = SseEvent::new(
        "error",
        json!({
            "type": "error",
            "request_id": request_id,
            "error": error
        }),
    );
    stream::once(async move { Ok(Bytes::from(event.to_sse_string())) }).boxed()
}

/// Downstream keepalive and upstream timing for one stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct StreamKeepalivePolicy {
    interval_secs: u64,
    noop_delta: bool,
    idle_timeout_secs: u64,
    /// How long downstream bytes are withheld before the first upstream output so a failed
    /// attempt can still be retried transparently; `0` holds until the first output.
    pre_output_hold_secs: u64,
    /// Longest wait from upstream headers to the first content event; `0` disables it.
    first_output_timeout_secs: u64,
    /// Longest a response may run in total; `0` disables it.
    max_duration_secs: u64,
}

fn earliest_deadline(left: Option<Instant>, right: Option<Instant>) -> Option<Instant> {
    match (left, right) {
        (Some(left), Some(right)) => Some(left.min(right)),
        (left, right) => left.or(right),
    }
}

impl StreamKeepalivePolicy {
    fn new(interval_secs: u64, noop_delta: bool, idle_timeout_secs: u64) -> Self {
        Self {
            interval_secs: normalize_stream_keepalive_interval_secs(interval_secs),
            noop_delta,
            idle_timeout_secs: normalize_stream_idle_timeout_secs(idle_timeout_secs),
            pre_output_hold_secs: DEFAULT_STREAM_PRE_OUTPUT_HOLD_SECS,
            first_output_timeout_secs: DEFAULT_STREAM_FIRST_OUTPUT_TIMEOUT_SECS,
            max_duration_secs: 0,
        }
    }

    fn with_max_duration(mut self, max_duration_secs: u64) -> Self {
        self.max_duration_secs = max_duration_secs;
        self
    }

    fn with_first_output_limits(mut self, hold_secs: u64, first_output_timeout_secs: u64) -> Self {
        self.pre_output_hold_secs = hold_secs;
        self.first_output_timeout_secs = first_output_timeout_secs;
        self
    }

    fn deadline_after(secs: u64) -> Option<Instant> {
        (secs > 0).then(|| Instant::now() + Duration::from_secs(secs))
    }
}

/// 创建 SSE 事件流
#[allow(clippy::too_many_arguments)]
fn create_sse_stream(
    response: reqwest::Response,
    ctx: StreamContext,
    initial_events: Vec<SseEvent>,
    completion: KiroStreamCompletion,
    usage_context: CredentialUsageContext,
    retry_plan: Option<StreamRetryPlan>,
    keepalive: StreamKeepalivePolicy,
) -> (
    impl Stream<Item = Result<Bytes, Infallible>>,
    Arc<std::sync::Mutex<Option<PrecommitStreamFailure>>>,
) {
    let usage_guard = StreamUsageGuard::new(usage_context);
    let state = SseStreamState::from_attempt(
        response,
        ctx,
        initial_events,
        completion,
        usage_guard,
        retry_plan,
        keepalive,
    );
    let precommit_failure = state.precommit_failure.clone();

    let stream = stream::unfold(
        state,
        move |mut state| async move {
            if state.finished {
                return None;
            }

            if let Some(external) = state.external_passthrough.as_mut() {
                let bytes: Vec<Result<Bytes, Infallible>> = match external.next().await {
                    Some(Ok(chunk)) => vec![Ok(chunk)],
                    Some(Err(err)) => {
                        // The external usage guard already recorded this failure; close the
                        // stream with an error event instead of cutting the connection.
                        tracing::warn!(error = %err, "外部池回退流读取失败，结束下游流");
                        state.finished = true;
                        let event = SseEvent::new(
                            "error",
                            json!({
                                "type": "error",
                                "error": {
                                    "type": "api_error",
                                    "message": envelope::public_message_with_error_id(
                                        envelope::PUBLIC_TEMPORARY_FAILURE_MESSAGE,
                                        &state.usage_guard.context().request.error_id,
                                    ),
                                }
                            }),
                        );
                        vec![Ok(Bytes::from(event.to_sse_string()))]
                    }
                    None => return None,
                };
                if !bytes.is_empty() {
                    mark_stream_downstream_committed(&mut state);
                }
                return Some((stream::iter(bytes), state));
            }

            if !state.downstream_committed && state.retry_plan.is_none() {
                let bytes = sse_bytes_from_events(std::mem::take(&mut state.initial_events));
                mark_stream_downstream_committed(&mut state);
                return Some((stream::iter(bytes), state));
            }

            if !state.usage_guard.context().request.latency.inference_attempt_budget.policy_stopped() {
                let tool_events = state.ctx.flush_initial_tool_input_deadline();
                if !tool_events.is_empty() {
                    state.usage_guard.context().request.mark_stream_events(&tool_events);
                    let bytes = sse_bytes_from_events_with_initial(&mut state, tool_events, false);
                    return Some((stream::iter(bytes), state));
                }
            }
            if state.first_output_deadline.is_some() && state.usage_guard.context().request.has_first_output() {
                state.usage_guard.context().request.latency.inference_attempt_budget.mark_semantic_output();
                state.first_output_deadline = None;
            }
            let idle_sleep = sleep_until(state.idle_deadline);
            tokio::pin!(idle_sleep);
            let initial_tool_deadline = if state.usage_guard.context().request.latency.inference_attempt_budget.policy_stopped() {
                None
            } else {
                state.ctx.pending_initial_tool_input_deadline()
            };
            let initial_tool_sleep = async move {
                match initial_tool_deadline {
                    Some(deadline) => sleep_until(deadline).await,
                    None => std::future::pending::<()>().await,
                }
            };
            tokio::pin!(initial_tool_sleep);
            let first_output_deadline = state.first_output_deadline;
            let first_output_sleep = async move {
                match first_output_deadline {
                    Some(deadline) => sleep_until(deadline).await,
                    None => std::future::pending::<()>().await,
                }
            };
            tokio::pin!(first_output_sleep);
            let max_duration_deadline = state.max_duration_deadline;
            let max_duration_sleep = async move {
                match max_duration_deadline {
                    Some(deadline) => sleep_until(deadline).await,
                    None => std::future::pending::<()>().await,
                }
            };
            tokio::pin!(max_duration_sleep);

            // 使用 select! 同时等待数据、ping 定时器和上游空闲超时。
            // 如果开启了首输出前重试，在未向客户端发送任何 SSE 字节前不发送 ping，
            // 防止 ping 本身提交下游流导致后续无法安全换号重试。
            tokio::select! {
                chunk_result = state.body_stream.next() => {
                    match chunk_result {
                        Some(Ok(chunk)) => {
                            state
                                .usage_guard
                                .context()
                                .request
                                .mark_first_upstream_chunk();
                            state.idle_deadline = Instant::now()
                                + Duration::from_secs(state.stream_idle_timeout_secs);
                            state.completion.touch();

                            let chunk = match state.json_sniffer.inspect(chunk) {
                                JsonStreamSniffResult::Pass(chunk) => chunk,
                                JsonStreamSniffResult::Pending => {
                                    let bytes: Vec<Result<Bytes, Infallible>> = Vec::new();
                                    return Some((stream::iter(bytes), state));
                                }
                                JsonStreamSniffResult::Error(error) => {
                                    if let Some(raw) = &error.raw_error_body {
                                        let event = Event::Exception { exception_type:"json_error".into(), message:raw.clone() };
                                        if let Some(metadata) = state.usage_guard.context().request.latency.inference_attempt_budget.refusal_metadata(&event) {
                                            state.completion.report_refusal_with_content_policy(&state.usage_guard.context().request.request_id,json!(metadata),metadata.model_access_restricted(),state.usage_guard.context().request.latency.inference_attempt_budget.content_policy(super::pool_screening::PoolSide::Local).cloned());
                                            state.usage_guard.context().request.merge_error_metadata(Some(json!({"upstreamRefusal":metadata})));
                                            state.usage_guard.context().request.record_upstream_screening_incident(state.completion.credential_id(),state.usage_guard.context().credential_label.clone(),&metadata).await;
                                            if state.usage_guard.context().request.latency.inference_attempt_budget.policy_interrupted() {
                                                state.ctx.record_stream_error("permission_error",state.usage_guard.context().request.latency.inference_attempt_budget.policy_error_detail());
                                                let bytes=finish_stream_error(&mut state,UsageRecordStatus::StreamError,StreamTerminalReason::UpstreamJsonException);
                                                return Some((stream::iter(bytes),state));
                                            }
                                        }
                                    }
                                    tracing::warn!(
                                        error_type = error.error_type,
                                        error_detail = %error.internal_detail,
                                        body_bytes = error.body_bytes,
                                        "流式 API 返回 2xx JSON 错误体"
                                    );
                                    crate::diagnostics::capture::record(
                                        "upstream_stream_json_error",
                                        Some(&state.usage_guard.context().request.request_id),
                                        || {
                                            serde_json::json!({
                                                "attempt": state.attempt_number,
                                                "errorType": error.error_type,
                                                "detail": error.internal_detail,
                                                "bodyBytes": error.body_bytes,
                                                "diagnostics": error.diagnostics,
                                            })
                                        },
                                    );
                                    let retry_detail = error.internal_detail.clone();
                                    if !state.downstream_committed {
                                        match retry_stream_before_downstream_commit(
                                            state,
                                            StreamRetryReason::StatusError,
                                            retry_detail,
                                        )
                                        .await
                                        {
                                            StreamRetryOutcome::Retried(state) => {
                                                let bytes: Vec<Result<Bytes, Infallible>> = Vec::new();
                                                return Some((stream::iter(bytes), state));
                                            }
                                            StreamRetryOutcome::NotRetried(next_state) => {
                                                state = next_state;
                                            }
                                        }
                                    }
                                    state
                                        .completion
                                        .report_upstream_stream_failure(error.internal_detail.clone());
                                    state.usage_guard.context().request.merge_error_metadata(
                                        error.diagnostics.clone().map(|diagnostics| {
                                            json!({ "upstreamBodyDiagnostics": diagnostics })
                                        }),
                                    );
                                    state.ctx.record_stream_error(error.error_type, error.internal_detail);
                                    let bytes = finish_stream_error(&mut state, UsageRecordStatus::StreamError, StreamTerminalReason::UpstreamJsonException);
                                    return Some((stream::iter(bytes), state));
                                }
                            };

                            if let Err(e) = state.decoder.feed(&chunk) {
                                let detail = format!("upstream eventstream buffer error: {}", e);
                                tracing::warn!(error = %e, "EventStream 缓冲失败");
                                state
                                    .usage_guard
                                    .context()
                                    .request
                                    .mark_upstream_frame_decode_error_before_first_output();
                                if !state.downstream_committed {
                                    match retry_stream_before_downstream_commit(
                                        state,
                                        StreamRetryReason::ProtocolError,
                                        detail.clone(),
                                    )
                                    .await
                                    {
                                        StreamRetryOutcome::Retried(state) => {
                                            let bytes: Vec<Result<Bytes, Infallible>> = Vec::new();
                                            return Some((stream::iter(bytes), state));
                                        }
                                        StreamRetryOutcome::NotRetried(next_state) => {
                                            state = next_state;
                                        }
                                    }
                                }
                                state
                                    .completion
                                    .report_upstream_stream_failure(detail.clone());
                                state.ctx.record_stream_error("api_error", detail);
                                let bytes = finish_stream_error(&mut state, UsageRecordStatus::StreamError, StreamTerminalReason::InternalError);
                                return Some((stream::iter(bytes), state));
                            }

                            let mut events = Vec::new();
                            let mut protocol_failure: Option<(StreamRetryReason, String)> = None;
                            let mut decoded_frames_in_chunk = 0_u32;
                            let mut first_output_reached_in_chunk =
                                state.usage_guard.context().request.has_first_output();
                            for result in state.decoder.decode_iter() {
                                match result {
                                    Ok(frame) => {
                                        decoded_frames_in_chunk =
                                            decoded_frames_in_chunk.saturating_add(1);
                                        if crate::diagnostics::capture::is_active() {
                                            let capture_ctx = state.usage_guard.context();
                                            crate::diagnostics::capture::record_upstream_frame(
                                                Some(&capture_ctx.request.request_id),
                                                capture_ctx.credential_id,
                                                state.attempt_number,
                                                &frame,
                                            );
                                        }
                                        let before_first_output =
                                            !first_output_reached_in_chunk
                                                && !state.usage_guard.context().request.has_first_output();
                                        match Event::from_frame(frame) {
                                            Ok(event) => {
                                                let suppressed_before = state
                                                    .ctx
                                                    .suppressed_tool_context_leak_blocks();
                                                let policy_interrupted = if let Some(metadata) = state.usage_guard.context().request.latency.inference_attempt_budget.refusal_metadata(&event)
                                                {
                                                    state.completion.report_refusal_with_content_policy(
                                                        &state.usage_guard.context().request.request_id,
                                                        json!(metadata),
                                                        metadata.model_access_restricted(),
                                                        state.usage_guard.context().request.latency.inference_attempt_budget.content_policy(super::pool_screening::PoolSide::Local).cloned(),
                                                    );
                                                    state.usage_guard.context().request.record_upstream_screening_incident(
                                                        state.completion.credential_id(),state.usage_guard.context().credential_label.clone(),&metadata).await;
                                                    state.usage_guard.context().request.merge_error_metadata(Some(json!({ "upstreamRefusal": metadata })));
                                                    state.usage_guard.context().request.latency.inference_attempt_budget.policy_interrupted()
                                                } else {
                                                    false
                                                };
                                                if policy_interrupted {
                                                    // Record the authoritative refusal in StreamContext
                                                    // before stopping this chunk. Besides selecting the
                                                    // refusal terminal, this discards any earlier tool
                                                    // blocks buffered until the attempt outcome is known.
                                                    let _ = state.ctx.process_kiro_event(&event);
                                                    // Do not process later content/tool frames from this
                                                    // chunk, or wait for EOF before enforcing the hold.
                                                    break;
                                                }
                                                let sse_events =
                                                    state.ctx.process_kiro_event(&event);
                                                if state.ctx.suppressed_tool_context_leak_blocks()
                                                    > suppressed_before
                                                {
                                                    protocol_failure = Some((
                                                        StreamRetryReason::ProtocolContamination,
                                                        RESPONSE_PROTOCOL_CONTAMINATION_DETAIL
                                                            .to_string(),
                                                    ));
                                                    break;
                                                }
                                                let frame_has_first_output = sse_events
                                                    .iter()
                                                    .any(is_first_token_output_event);

                                                if before_first_output && !frame_has_first_output {
                                                    state
                                                        .usage_guard
                                                        .context()
                                                        .request
                                                        .mark_upstream_frame_before_first_output();
                                                    state
                                                        .usage_guard
                                                        .context()
                                                        .request
                                                        .mark_upstream_event_before_first_output(
                                                            &event,
                                                            sse_events.len(),
                                                        );
                                                }
                                                if frame_has_first_output {
                                                    first_output_reached_in_chunk = true;
                                                }

                                                events.extend(sse_events);
                                            }
                                            Err(e) => {
                                                if before_first_output {
                                                    state
                                                        .usage_guard
                                                        .context()
                                                        .request
                                                        .mark_upstream_frame_before_first_output();
                                                    state
                                                        .usage_guard
                                                        .context()
                                                        .request
                                                        .mark_upstream_event_parse_error_before_first_output();
                                                }
                                                protocol_failure = Some((
                                                    StreamRetryReason::ProtocolError,
                                                    format!(
                                                        "upstream event payload parse error: {}",
                                                        e
                                                    ),
                                                ));
                                                break;
                                            }
                                        }
                                    }
                                    Err(e) => {
                                        tracing::warn!("解码事件失败: {}", e);
                                        crate::diagnostics::capture::record(
                                            "upstream_decode_error",
                                            Some(&state.usage_guard.context().request.request_id),
                                            || {
                                                serde_json::json!({
                                                    "attempt": state.attempt_number,
                                                    "error": e.to_string(),
                                                    "chunkBase64": crate::diagnostics::capture::base64_encode(&chunk),
                                                })
                                            },
                                        );
                                        if !first_output_reached_in_chunk
                                            && !state.usage_guard.context().request.has_first_output()
                                        {
                                            state
                                                .usage_guard
                                                .context()
                                                .request
                                                .mark_upstream_frame_decode_error_before_first_output();
                                        }
                                        protocol_failure = Some((
                                            StreamRetryReason::ProtocolError,
                                            format!(
                                                "upstream eventstream frame decode error: {}",
                                                e
                                            ),
                                        ));
                                        break;
                                    }
                                }
                            }
                            if state.usage_guard.context().request.latency.inference_attempt_budget.policy_interrupted() {
                                retain_pre_refusal_answer_events(&mut events);
                                state
                                    .usage_guard
                                    .context()
                                    .request
                                    .mark_stream_events(&events);
                                let mut bytes =
                                    sse_bytes_from_events_with_initial(&mut state, events, false);
                                state.ctx.record_stream_error("permission_error", state.usage_guard.context().request.latency.inference_attempt_budget.policy_error_detail());
                                bytes.extend(finish_stream_error(&mut state, UsageRecordStatus::StreamError, StreamTerminalReason::UpstreamJsonException));
                                return Some((stream::iter(bytes), state));
                            }
                            if let Some((retry_reason, detail)) = protocol_failure {
                                let protocol_contamination = matches!(
                                    retry_reason,
                                    StreamRetryReason::ProtocolContamination
                                );
                                if !state.downstream_committed {
                                    match retry_stream_before_downstream_commit(
                                        state,
                                        retry_reason,
                                        detail.clone(),
                                    )
                                    .await
                                    {
                                        StreamRetryOutcome::Retried(state) => {
                                            let bytes: Vec<Result<Bytes, Infallible>> = Vec::new();
                                            return Some((stream::iter(bytes), state));
                                        }
                                        StreamRetryOutcome::NotRetried(next_state) => {
                                            state = next_state;
                                        }
                                    }
                                }
                                state
                                    .completion
                                    .report_upstream_stream_failure(detail.clone());
                                state.ctx.record_stream_error("api_error", detail);
                                let bytes = finish_stream_error(&mut state, UsageRecordStatus::StreamError, if protocol_contamination {
                                        StreamTerminalReason::ProtocolContamination
                                    } else {
                                        StreamTerminalReason::InternalError
                                    });
                                return Some((stream::iter(bytes), state));
                            }
                            if !first_output_reached_in_chunk
                                && !state.usage_guard.context().request.has_first_output()
                            {
                                state
                                    .usage_guard
                                    .context()
                                    .request
                                    .mark_upstream_bytes_before_first_output(chunk.len());
                                if decoded_frames_in_chunk == 0 {
                                    state
                                        .usage_guard
                                        .context()
                                        .request
                                        .mark_upstream_pending_chunk_before_first_output();
                                }
                            }

                            state
                                .usage_guard
                                .context()
                                .request
                                .mark_stream_events(&events);
                            let bytes = sse_bytes_from_events_with_initial(&mut state, events, false);

                            Some((stream::iter(bytes), state))
                        }
                        Some(Err(e)) => {
                            let detail = format!("upstream stream read error: {}", e);
                            tracing::error!("读取响应流失败: {}", e);
                            if !state.downstream_committed {
                                match retry_stream_before_downstream_commit(
                                    state,
                                    StreamRetryReason::ReadError,
                                    detail.clone(),
                                )
                                .await
                                {
                                    StreamRetryOutcome::Retried(state) => {
                                        let bytes: Vec<Result<Bytes, Infallible>> = Vec::new();
                                        return Some((stream::iter(bytes), state));
                                    }
                                    StreamRetryOutcome::NotRetried(next_state) => {
                                        state = next_state;
                                    }
                                }
                            }
                            state.completion.report_upstream_stream_failure(detail.clone());
                            // 读取错误：关闭已有内容块后发送 SSE error，不再发送正常 message_stop。
                            state.ctx.record_stream_error("api_error", detail);
                            let bytes = finish_stream_error(&mut state, UsageRecordStatus::StreamError, StreamTerminalReason::InternalError);
                            Some((stream::iter(bytes), state))
                        }
                        None => {
                            if let Some(error) = state.json_sniffer.finish() {
                                tracing::warn!(
                                    error_type = error.error_type,
                                    error_detail = %error.internal_detail,
                                    body_bytes = error.body_bytes,
                                    "流式 API 返回未完成的 JSON 错误体"
                                );
                                let retry_detail = error.internal_detail.clone();
                                if !state.downstream_committed {
                                    match retry_stream_before_downstream_commit(
                                        state,
                                        StreamRetryReason::StatusError,
                                        retry_detail,
                                    )
                                    .await
                                    {
                                        StreamRetryOutcome::Retried(state) => {
                                            let bytes: Vec<Result<Bytes, Infallible>> = Vec::new();
                                            return Some((stream::iter(bytes), state));
                                        }
                                        StreamRetryOutcome::NotRetried(next_state) => {
                                            state = next_state;
                                        }
                                    }
                                }
                                if is_empty_turn_detail(&error.internal_detail) {
                                    state
                                        .completion
                                        .report_empty_turn(error.internal_detail.clone());
                                } else {
                                    state.completion.report_upstream_stream_failure(
                                        error.internal_detail.clone(),
                                    );
                                }
                                state.usage_guard.context().request.merge_error_metadata(
                                    error.diagnostics.clone().map(|diagnostics| {
                                        json!({ "upstreamBodyDiagnostics": diagnostics })
                                    }),
                                );
                                state.ctx.record_stream_error(error.error_type, error.internal_detail);
                                let bytes = finish_stream_error(&mut state, UsageRecordStatus::StreamError, StreamTerminalReason::UpstreamJsonException);
                                return Some((stream::iter(bytes), state));
                            }

                            if state.usage_guard.context().request.latency.inference_attempt_budget.policy_interrupted() {
                                state.ctx.record_stream_error("permission_error",state.usage_guard.context().request.latency.inference_attempt_budget.policy_error_detail());
                                let bytes=finish_stream_error(&mut state,UsageRecordStatus::StreamError,StreamTerminalReason::UpstreamJsonException);
                                return Some((stream::iter(bytes),state));
                            }
                            if state.ctx.upstream_model_access_restricted() && !state.downstream_committed {
                                let detail = state.ctx.upstream_content_filter_refusal().unwrap_or("model access restricted").to_string();
                                match retry_stream_before_downstream_commit(state, StreamRetryReason::ModelAccessRestricted, detail).await {
                                    StreamRetryOutcome::Retried(state) => return Some((stream::iter(Vec::new()), state)),
                                    StreamRetryOutcome::NotRetried(next_state) => state = next_state,
                                }
                            }

                            let terminal_protocol_failure = if !state.decoder.is_clean_eof() {
                                Some(format!(
                                    "upstream eventstream ended with {} undecoded bytes",
                                    state.decoder.pending_bytes()
                                ))
                            } else if state.decoder.frames_decoded() == 0 {
                                Some(if state.json_sniffer.content_type.as_deref().is_some_and(|value| value.contains("json")) { JSON_STREAM_EMPTY_BODY_DETAIL } else { UPSTREAM_NO_FRAMES_DETAIL }.to_string())
                            } else if state.ctx.upstream_status_indicates_incomplete() {
                                Some(format!(
                                    "upstream eventstream ended with incomplete messageStatus={}",
                                    state.ctx.upstream_message_status().unwrap_or("unknown")
                                ))
                            } else if let Some(detail) =
                                state.ctx.upstream_terminal_failure_detail()
                            {
                                Some(detail.to_string())
                            } else {
                                None
                            };
                            // An upstream turn that only reports usage/metadata is retried once
                            // before output with a continue nudge (and without reasoning shaping).
                            // If the retry is still usage-only, fail closed. Returning a 200
                            // empty end_turn poisons Claude Code history and prevents the client
                            // from distinguishing an upstream refusal/short-circuit from a real
                            // completed turn.
                            let terminal_protocol_failure = match terminal_protocol_failure {
                                Some(detail)
                                    if detail
                                        == super::stream::UPSTREAM_SIDE_CHANNEL_ONLY_EOF_DETAIL =>
                                {
                                    // Usage-only turns are retried before any output, each time on another
                                    // account with the continue nudge, until the dedicated
                                    // kiroUpstreamUsageOnlyRetryMaxAttempts cap (and the request budget)
                                    // runs out.
                                    if !state.downstream_committed {
                                        if !state.usage_only_retried {
                                            state.usage_only_retried = true;
                                            if let Some(plan) = state.retry_plan.as_mut() {
                                                prepare_usage_only_stream_retry_plan(plan);
                                            }
                                        }
                                        match retry_stream_before_downstream_commit(
                                            state,
                                            StreamRetryReason::UsageOnly,
                                            detail.clone(),
                                        )
                                        .await
                                        {
                                            StreamRetryOutcome::Retried(state) => {
                                                let bytes: Vec<Result<Bytes, Infallible>> =
                                                    Vec::new();
                                                return Some((stream::iter(bytes), state));
                                            }
                                            StreamRetryOutcome::NotRetried(next_state) => {
                                                state = next_state;
                                            }
                                        }
                                    }
                                    tracing::warn!(
                                        attempt = state.attempt_number,
                                        "重试后上游仍只返回 usage/metadata，按失败终态返回"
                                    );
                                    // Do not let the generic protocol-error retry path send yet
                                    // another request: the usage-only retries above have already
                                    // used the dedicated usage-only cap.
                                    state.retry_plan = None;
                                    Some(detail)
                                }
                                other => other,
                            };
                            if let Some(detail) = terminal_protocol_failure {
                                tracing::warn!(
                                    pending_bytes = state.decoder.pending_bytes(),
                                    frames_decoded = state.decoder.frames_decoded(),
                                    upstream_message_status = ?state.ctx.upstream_message_status(),
                                    error = %detail,
                                    "EventStream 在协议完成前结束"
                                );
                                if !state.downstream_committed {
                                    match retry_stream_before_downstream_commit(
                                        state,
                                        StreamRetryReason::ProtocolError,
                                        detail.clone(),
                                    )
                                    .await
                                    {
                                        StreamRetryOutcome::Retried(state) => {
                                            let bytes: Vec<Result<Bytes, Infallible>> = Vec::new();
                                            return Some((stream::iter(bytes), state));
                                        }
                                        StreamRetryOutcome::NotRetried(next_state) => {
                                            state = next_state;
                                        }
                                    }
                                }
                                if is_empty_turn_detail(&detail) {
                                    state.completion.report_empty_turn(detail.clone());
                                    if detail == super::stream::UPSTREAM_SIDE_CHANNEL_ONLY_EOF_DETAIL
                                    {
                                        record_usage_only_capture(
                                            state.usage_guard.context(),
                                            state.attempt_number,
                                        );
                                    }
                                } else if super::stream::is_tool_input_failure_detail(&detail) {
                                    state.completion.report_content_failure();
                                } else {
                                    state
                                        .completion
                                        .report_upstream_stream_failure(detail.clone());
                                }
                                state.ctx.record_stream_error("api_error", detail);
                                let bytes = finish_stream_error(&mut state, UsageRecordStatus::StreamError, StreamTerminalReason::InternalError);
                                return Some((stream::iter(bytes), state));
                            }

                            // Kiro may report an upstream Error/Exception as a valid
                            // EventStream frame and then close the stream. That path does
                            // not produce a decoder/read/protocol error, so handle it here
                            // while replay is still safe (nothing reached the downstream).
                            if !state.downstream_committed
                                && let Some((error_type, detail)) =
                                    state.ctx.stream_error_detail()
                                    && error_type != "invalid_request_error" {
                                        let retry_detail =
                                            format!("{}: {}", error_type, detail);
                                        match retry_stream_before_downstream_commit(
                                            state,
                                            StreamRetryReason::StatusError,
                                            retry_detail,
                                        )
                                        .await
                                        {
                                            StreamRetryOutcome::Retried(state) => {
                                                let bytes: Vec<Result<Bytes, Infallible>> =
                                                    Vec::new();
                                                return Some((stream::iter(bytes), state));
                                            }
                                            StreamRetryOutcome::NotRetried(next_state) => {
                                                state = next_state;
                                            }
                                        }
                                    }

                            if !state.ctx.has_delivered_answer() && !state.ctx.has_emitted_content() && state.ctx.upstream_content_filter_refusal().is_some() {
                                let scenario = if state.ctx.upstream_model_access_restricted() { EmptyResponseScenario::ModelAccessRestricted } else { EmptyResponseScenario::ContentRefusal };
                                let config = &state.empty_response_config;
                                let action = config.as_ref().map(|config| {
                                    let mut legacy = EmptyResponseRule::retry(0);
                                    legacy.action = if scenario == EmptyResponseScenario::ContentRefusal { EmptyResponseAction::ReturnEmpty } else { EmptyResponseAction::Error };
                                    config.empty_response_policy.resolve(scenario, legacy).final_action(state.attempt_number)
                                }).unwrap_or(EmptyResponseAction::ReturnEmpty);
                                if action != EmptyResponseAction::ReturnEmpty {
                                    state.ctx.record_stream_error("api_error", if scenario == EmptyResponseScenario::ModelAccessRestricted { "model_access_restricted" } else { "content_refusal" });
                                }
                            }
                            let mut deferred_code_execution_events = Vec::new();
                            if !state.ctx.has_stream_error()
                                && state.ctx.upstream_content_filter_refusal().is_none()
                            {
                                // A same-attempt refusal may arrive after a complete server tool
                                // event. Defer its side effect until the attempt reaches a clean
                                // terminal state.
                                for pending in state.ctx.take_pending_code_executions() {
                                    if let Some(policy) = state
                                        .usage_guard
                                        .context()
                                        .request
                                        .latency
                                        .inference_attempt_budget
                                        .pool_screening()
                                    {
                                        policy.mark_replay_unsafe();
                                    }
                                    let input = pending.input.clone();
                                    let result = super::code_execution::execute_blocking(
                                        pending.input,
                                        pending.config,
                                    )
                                    .await;
                                    deferred_code_execution_events.extend(
                                        state.ctx.complete_code_execution(input, result),
                                    );
                                }
                            }
                            let had_stream_error_before_finalization = state.ctx.has_stream_error();
                            if had_stream_error_before_finalization {
                                state.ctx.restore_committed_delivery(if state.downstream_committed {
                                    state.usage_guard.context().request.delivered.lock().clone()
                                } else {
                                    Default::default()
                                });
                            }
                            let mut final_events = if had_stream_error_before_finalization {
                                state.ctx.generate_final_events()
                            } else {
                                state.ctx.generate_final_events_with_reported_usage_mapper(
                                    |final_usage,
                                     _reported_usage,
                                     metadata_usage,
                                     context_estimated,
                                     estimated_input_tokens| {
                                        state.usage_guard.context().final_reported_usage_for_stream(
                                            final_usage,
                                            metadata_usage,
                                            context_estimated,
                                            estimated_input_tokens,
                                        )
                                    },
                                )
                            };
                            if !deferred_code_execution_events.is_empty() {
                                let insertion = final_events
                                    .iter()
                                    .position(|event| event.event == "message_delta")
                                    .unwrap_or(final_events.len());
                                final_events.splice(
                                    insertion..insertion,
                                    deferred_code_execution_events,
                                );
                            }
                            if state.ctx.stream_error_detail().is_some_and(|(_, detail)| detail == FILTERED_TOOL_OUTPUT_DETAIL) {
                                if !state.downstream_committed {
                                    match retry_stream_before_downstream_commit(
                                        state,
                                        StreamRetryReason::ProtocolContamination,
                                        FILTERED_TOOL_OUTPUT_DETAIL.to_string(),
                                    ).await {
                                        StreamRetryOutcome::Retried(state) => {
                                            let bytes: Vec<Result<Bytes, Infallible>> = Vec::new();
                                            return Some((stream::iter(bytes), state));
                                        }
                                        StreamRetryOutcome::NotRetried(next_state) => state = next_state,
                                    }
                                }
                                state.usage_guard.context().request.mark_filtered_tool_output_failure(state.ctx.response_tool_gate());
                                state.completion.report_content_failure();
                                let bytes = finish_stream_error(&mut state, UsageRecordStatus::StreamError, StreamTerminalReason::ProtocolContamination);
                                return Some((stream::iter(bytes), state));
                            }
                            let protocol_contamination =
                                state.ctx.response_protocol_contamination_detected();
                            if protocol_contamination && !state.downstream_committed {
                                match retry_stream_before_downstream_commit(
                                    state,
                                    StreamRetryReason::ProtocolContamination,
                                    RESPONSE_PROTOCOL_CONTAMINATION_DETAIL.to_string(),
                                )
                                .await
                                {
                                    StreamRetryOutcome::Retried(state) => {
                                        let bytes: Vec<Result<Bytes, Infallible>> = Vec::new();
                                        return Some((stream::iter(bytes), state));
                                    }
                                    StreamRetryOutcome::NotRetried(next_state) => {
                                        state = next_state;
                                    }
                                }
                                if state.ctx.has_stream_error() {
                                    let bytes = finish_stream_error(&mut state, UsageRecordStatus::StreamError, StreamTerminalReason::ProtocolContamination);
                                    return Some((stream::iter(bytes), state));
                                }
                            }
                            let error_detail = state.ctx.stream_error_detail();
                            let had_stream_error = error_detail.is_some();
                            if let Some((kind, detail)) = error_detail.as_ref() {
                                state.completion.report_upstream_stream_failure(format!(
                                    "{}: {}",
                                    kind, detail
                                ));
                            } else {
                                state.completion.report_success();
                            }
                            state
                                .usage_guard
                                .context()
                                .request
                                .mark_stream_events(&final_events);
                            // EOF can release the first complete buffered tool/text
                            // batch. Commit that batch before the durable success
                            // snapshot, as in the normal per-frame output path.
                            let successful_bytes = if had_stream_error {
                                None
                            } else {
                                Some(sse_bytes_from_events_with_initial(
                                    &mut state,
                                    std::mem::take(&mut final_events),
                                    true,
                                ))
                            };
                            let terminal_reason = if had_stream_error {
                                if protocol_contamination {
                                    StreamTerminalReason::ProtocolContamination
                                } else {
                                    StreamTerminalReason::UpstreamStatusError
                                }
                            } else {
                                StreamTerminalReason::Completed
                            };
                            state
                                .usage_guard
                                .context()
                                .request
                                .mark_stream_terminal(terminal_reason);
                            record_upstream_stream_end(
                                &state.usage_guard,
                                terminal_reason,
                                error_detail
                                    .as_ref()
                                    .map(|(_, detail)| detail.clone()),
                                state.attempt_number,
                                &state.decoder,
                                state.downstream_committed,
                            );
                            if had_stream_error {
                                *state.usage_guard.context().request.billing_override.lock() = Some(if state.downstream_committed {
                                    state.usage_guard.context().request.delivered.lock().partial_usage()
                                } else {
                                    super::response_delivery::zero_usage()
                                });
                                state.usage_guard.context().record_stream_failure_from_context_with_public_error(
                                    UsageRecordStatus::StreamError,
                                    state.ctx.final_usage(),
                                    error_detail,
                                    state.ctx.metadata_usage(),
                                    state.ctx.context_input_tokens,
                                    state.ctx.kiro_metering_usage(),
                                    public_error_from_stream_events(&final_events),
                                );
                            } else {
                                state.usage_guard.context().record_success_from_stream(&state.ctx);
                            }
                            state.usage_guard.complete();
                            state.finished = true;
                            if had_stream_error && !state.downstream_committed {
                                // 还没有任何字节发给客户端：交给外层返回 5xx JSON，而不是 200 + error 事件。
                                if let Some((error_type, detail)) = state.ctx.stream_error_detail()
                                {
                                    let empty_turn = is_empty_turn_detail(&detail);
                                    if let Ok(mut slot) = state.precommit_failure.lock() {
                                        *slot = Some(PrecommitStreamFailure {
                                            error_type,
                                            detail,
                                            empty_turn,
                                            timeout_kind: None,
                                        });
                                    }
                                    let bytes: Vec<Result<Bytes, Infallible>> = Vec::new();
                                    return Some((stream::iter(bytes), state));
                                }
                            }
                            let bytes = successful_bytes.unwrap_or_else(|| {
                                sse_bytes_from_events_with_initial(&mut state, final_events, true)
                            });
                            Some((stream::iter(bytes), state))
                        }
                    }
                }
                _ = &mut initial_tool_sleep => {
                    let events = state.ctx.flush_initial_tool_input_deadline();
                    state.usage_guard.context().request.mark_stream_events(&events);
                    let bytes = sse_bytes_from_events_with_initial(&mut state, events, false);
                    Some((stream::iter(bytes), state))
                }
                _ = &mut idle_sleep => {
                    tracing::error!(
                        "上游响应流超过 {} 秒未产生数据，结束流并发送错误事件",
                        state.stream_idle_timeout_secs
                    );
                    let detail = "upstream stream idle timeout".to_string();
                    if !state.downstream_committed {
                        match retry_stream_before_downstream_commit(
                            state,
                            StreamRetryReason::IdleTimeout,
                            detail.clone(),
                        )
                        .await
                        {
                            StreamRetryOutcome::Retried(state) => {
                                let bytes: Vec<Result<Bytes, Infallible>> = Vec::new();
                                return Some((stream::iter(bytes), state));
                            }
                            StreamRetryOutcome::NotRetried(next_state) => {
                                state = next_state;
                            }
                        }
                    }
                    state.completion.report_upstream_stream_failure(detail.clone());
                    state.ctx.record_upstream_timeout(UpstreamTimeoutKind::Idle, detail);
                    let bytes = finish_stream_error(&mut state, UsageRecordStatus::UpstreamTimeout, StreamTerminalReason::UpstreamIdleTimeout);
                    Some((stream::iter(bytes), state))
                }
                _ = &mut max_duration_sleep => {
                    let detail = format!(
                        "upstream response exceeded {} seconds",
                        state.max_duration_secs
                    );
                    tracing::warn!(
                        max_duration_secs = state.max_duration_secs,
                        downstream_committed = state.downstream_committed,
                        "上游响应超过总时长上限，结束流并释放账号并发"
                    );
                    state.max_duration_deadline = None;
                    state.completion.report_upstream_stream_failure(detail.clone());
                    state.ctx.record_upstream_timeout(UpstreamTimeoutKind::Response, detail);
                    let bytes = finish_stream_error(&mut state, UsageRecordStatus::UpstreamTimeout, StreamTerminalReason::UpstreamMaxDuration);
                    Some((stream::iter(bytes), state))
                }
                _ = &mut first_output_sleep => {
                    let detail = if state.first_output_timeout_secs == 0 {
                        "upstream produced no output before the request deadline".to_string()
                    } else {
                        format!("upstream produced no output within {} seconds", state.first_output_timeout_secs)
                    };
                    tracing::warn!(
                        first_output_timeout_secs = state.first_output_timeout_secs,
                        downstream_committed = state.downstream_committed,
                        "上游在首输出等待上限内没有产生任何内容，断开上游并释放账号并发"
                    );
                    state.first_output_deadline = None;
                    let request_deadline_expired = state.usage_guard.context().request.latency
                        .inference_attempt_budget.remaining_first_output_timeout()
                        .is_some_and(|remaining| remaining.is_zero());
                    if !state.downstream_committed && !request_deadline_expired {
                        match retry_stream_before_downstream_commit(
                            state,
                            StreamRetryReason::FirstOutputTimeout,
                            detail.clone(),
                        )
                        .await
                        {
                            StreamRetryOutcome::Retried(state) => {
                                let bytes: Vec<Result<Bytes, Infallible>> = Vec::new();
                                return Some((stream::iter(bytes), state));
                            }
                            StreamRetryOutcome::NotRetried(next_state) => {
                                state = next_state;
                            }
                        }
                    }
                    state.completion.report_upstream_stream_failure(detail.clone());
                    state.ctx.record_upstream_timeout(UpstreamTimeoutKind::FirstOutput, detail);
                    let bytes = finish_stream_error(&mut state, UsageRecordStatus::UpstreamTimeout, StreamTerminalReason::FirstOutputTimeout);
                    Some((stream::iter(bytes), state))
                }
                _ = state.ping_interval.tick() => {
                    if !state.downstream_committed && state.retry_plan.is_some() {
                        let hold_expired = state
                            .pre_output_hold_deadline
                            .is_some_and(|deadline| Instant::now() >= deadline);
                        if !hold_expired {
                            let bytes: Vec<Result<Bytes, Infallible>> = Vec::new();
                            return Some((stream::iter(bytes), state));
                        }
                        // Holding bytes any longer would let clients and proxies time out on a
                        // silent connection. Start the message and keep it alive instead; the
                        // transparent pre-output retry is given up from here on.
                        tracing::info!(
                            attempt = state.attempt_number,
                            "首输出前静默保留窗口已到，开始向客户端下发 message_start 与保活"
                        );
                        // 保留期一过就得先发 200 和 message_start，之后若上游空回，下游唯一能
                        // 看到的 usage 就是这里的输入估算，接入方可能据此计费。按开关把它清零，
                        // 正常请求的最终 usage 仍以 message_delta 为准。
                        let zero_usage = state.retry_plan.as_ref().is_some_and(|plan| {
                            plan.base_usage_context.latency.inference_attempt_budget.provider_config().unwrap_or_else(||plan.provider.runtime_config_snapshot())
                                .local_request_compat
                                .zero_usage_on_hold_expired_message_start
                        });
                        if zero_usage {
                            zero_message_start_usage(&mut state.initial_events);
                        }
                        state.retry_plan = None;
                        let keepalive = keepalive_sse_bytes(&state.ctx, state.noop_delta_keepalive);
                        let bytes = prepend_initial_bytes_if_needed(&mut state, vec![Ok(keepalive)], true);
                        return Some((stream::iter(bytes), state));
                    }
                    let bytes = keepalive_sse_bytes(&state.ctx, state.noop_delta_keepalive);
                    mark_stream_downstream_committed(&mut state);
                    let bytes: Vec<Result<Bytes, Infallible>> = vec![Ok(bytes)];
                    Some((stream::iter(bytes), state))
                }
            }
        },
    )
    .flatten();
    (stream, precommit_failure)
}

fn normalize_stream_idle_timeout_secs(value: u64) -> u64 {
    if value == 0 {
        DEFAULT_UPSTREAM_IDLE_TIMEOUT_SECS
    } else {
        value
    }
}

use super::converter::get_context_window_size;

fn append_recovered_non_stream_blocks(
    text: &str,
    content: &mut Vec<Value>,
    known_tool_names: &HashSet<String>,
    tool_name_map: &HashMap<String, String>,
    tool_schema_key_map: &ToolSchemaKeyMap,
    seen_tool_sigs: &mut HashSet<String>,
) {
    if text.is_empty() {
        return;
    }
    for block in super::stream::extract_invoke_content_blocks(
        text,
        known_tool_names,
        tool_name_map,
        tool_schema_key_map,
    ) {
        if block["type"] == "tool_use" {
            let name = block["name"].as_str().unwrap_or("");
            let input = block["input"].clone();
            let sig = crate::anthropic::stream::tool_use_signature(name, &input);
            if seen_tool_sigs.insert(sig) {
                content.push(block);
            } else {
                tracing::debug!(tool = %name, "重复的泄漏 tool_use 已跳过");
            }
        } else if block["type"] == "text" {
            if block["text"].as_str().is_some_and(|text| !text.is_empty()) {
                content.push(block);
            }
        } else {
            content.push(block);
        }
    }
}

#[allow(clippy::too_many_arguments)]
#[cfg(test)]
fn append_non_stream_reasoning_and_text(
    content: &mut Vec<Value>,
    display_model: &str,
    native_reasoning_enabled: bool,
    extract_xml_thinking: bool,
    redacted_thinking: Option<&str>,
    native_thinking_content: &str,
    native_thinking_signature: Option<&str>,
    text_content: &str,
    known_tool_names: &HashSet<String>,
    tool_name_map: &HashMap<String, String>,
    tool_schema_key_map: &ToolSchemaKeyMap,
    seen_tool_sigs: &mut HashSet<String>,
    thinking_transcript_sanitizer: &mut super::transcript_sanitizer::ToolTranscriptSanitizer,
) -> Result<(), &'static str> {
    append_non_stream_reasoning_and_text_with_options(
        content,
        display_model,
        native_reasoning_enabled,
        extract_xml_thinking,
        false,
        redacted_thinking,
        native_thinking_content,
        native_thinking_signature,
        text_content,
        known_tool_names,
        tool_name_map,
        tool_schema_key_map,
        seen_tool_sigs,
        thinking_transcript_sanitizer,
    )
}

#[allow(clippy::too_many_arguments)]
fn append_non_stream_reasoning_and_text_with_options(
    content: &mut Vec<Value>,
    display_model: &str,
    native_reasoning_enabled: bool,
    extract_xml_thinking: bool,
    synthetic_thinking_signatures: bool,
    redacted_thinking: Option<&str>,
    native_thinking_content: &str,
    native_thinking_signature: Option<&str>,
    text_content: &str,
    known_tool_names: &HashSet<String>,
    tool_name_map: &HashMap<String, String>,
    tool_schema_key_map: &ToolSchemaKeyMap,
    seen_tool_sigs: &mut HashSet<String>,
    thinking_transcript_sanitizer: &mut super::transcript_sanitizer::ToolTranscriptSanitizer,
) -> Result<(), &'static str> {
    if native_reasoning_enabled {
        if let Some(redacted) = redacted_thinking {
            tracing::debug!(
                redacted_thinking_encoded_bytes = redacted.len(),
                "preserving opaque non-stream redacted reasoning block"
            );
            content.push(json!({
                "type": "redacted_thinking",
                "data": redacted
            }));
            append_recovered_non_stream_blocks(
                text_content,
                content,
                known_tool_names,
                tool_name_map,
                tool_schema_key_map,
                seen_tool_sigs,
            );
            return Ok(());
        }

        if !native_thinking_content.is_empty() {
            let signature = native_thinking_signature.filter(|value| !value.is_empty());
            let (safe_thinking, polluted) = sanitize_complete_thinking_segment(
                thinking_transcript_sanitizer,
                native_thinking_content,
                signature.into_iter(),
            );
            if !polluted || signature.is_none() {
                let output = if signature.is_some() {
                    native_thinking_content
                } else {
                    safe_thinking.as_str()
                };
                if !output.is_empty() {
                    // thinking 块总带 signature 字段；无上游签名时为空字符串，
                    // 回传时 converter 按无签名 thinking 处理。
                    let signature = signature.map(str::to_string).or_else(|| {
                        synthetic_thinking_signatures.then(|| {
                            super::signature::synthetic_thinking_signature_for_model(
                                output,
                                display_model,
                            )
                        })
                    });
                    content.push(json!({
                        "type": "thinking",
                        "thinking": output,
                        "signature": signature.unwrap_or_default()
                    }));
                }
            }
            append_recovered_non_stream_blocks(
                text_content,
                content,
                known_tool_names,
                tool_name_map,
                tool_schema_key_map,
                seen_tool_sigs,
            );
            return Ok(());
        }
    }

    if extract_xml_thinking {
        let (thinking, remaining_text) =
            super::stream::extract_thinking_from_complete_text(text_content);
        if let Some(thinking_text) = thinking {
            let (safe_thinking, _) = sanitize_complete_thinking_segment(
                thinking_transcript_sanitizer,
                &thinking_text,
                std::iter::empty(),
            );
            if !safe_thinking.is_empty() {
                let signature = synthetic_thinking_signatures.then(|| {
                    super::signature::synthetic_thinking_signature_for_model(
                        &safe_thinking,
                        display_model,
                    )
                });
                content.push(json!({
                    "type": "thinking",
                    "thinking": safe_thinking,
                    "signature": signature.unwrap_or_default()
                }));
            }
        }
        append_recovered_non_stream_blocks(
            &remaining_text,
            content,
            known_tool_names,
            tool_name_map,
            tool_schema_key_map,
            seen_tool_sigs,
        );
        return Ok(());
    }

    append_recovered_non_stream_blocks(
        text_content,
        content,
        known_tool_names,
        tool_name_map,
        tool_schema_key_map,
        seen_tool_sigs,
    );
    Ok(())
}

fn sanitize_complete_thinking_segment<'a>(
    sanitizer: &mut super::transcript_sanitizer::ToolTranscriptSanitizer,
    text: &str,
    integrity_values: impl IntoIterator<Item = &'a str>,
) -> (String, bool) {
    let suppressed_before = sanitizer.suppressed_blocks();
    let mut safe = sanitizer.push(text);
    safe.push_str(&sanitizer.finish());
    for value in integrity_values {
        let _ = sanitizer.push(value);
        let _ = sanitizer.finish();
    }
    (safe, sanitizer.suppressed_blocks() > suppressed_before)
}

/// 处理非流式请求
async fn handle_non_stream_request(
    provider: std::sync::Arc<crate::kiro::provider::KiroProvider>,
    request_body: &str,
    kiro_request: &KiroRequest,
    model: &str,
    preflight_model: &str,
    input_tokens: i32,
    native_reasoning_enabled: bool,
    extract_xml_thinking: bool,
    synthetic_thinking_signatures: bool,
    tool_name_map: HashMap<String, String>,
    tool_schema_key_map: ToolSchemaKeyMap,
    known_tool_names: HashSet<String>,
    response_tool_policy: ResponseToolPolicy,
    code_execution: Option<CodeExecutionConfig>,
    usage_context: RequestUsageContext,
    admission_attribution: Option<RequestRejectionAttribution>,
    warnings_header: Option<String>,
    too_long_retry: Option<PayloadTooLongRetryRequest>,
    cache_point_retry: Option<CachePointRetryRequest>,
    external_fallback: Option<ExternalFallbackContext>,
    stream_retry_config: LocalStreamRetryConfig,
    capacity_weight_units: u32,
) -> Response {
    let frozen_config = usage_context
        .latency
        .inference_attempt_budget
        .provider_config()
        .unwrap_or_else(|| provider.runtime_config_snapshot());
    let requested_model = usage_context.model.clone();
    let served_model = usage_context.upstream_model.clone();
    let prompt_too_long_context = ProviderErrorContext {
        estimated_input_tokens: input_tokens,
        context_window_tokens: usage_context.context_window_tokens,
        requested_model: Some(requested_model.as_str()),
        served_model: served_model.as_deref(),
        forced: usage_context.display_identity.is_some(),
        forced_too_long_response: usage_context.forced_too_long_response.unwrap_or_default(),
    };
    // 调用 Kiro API（支持多凭据故障转移）
    let mut usage_context = usage_context;
    let mut warnings_header = warnings_header;
    let request_id = usage_context.request_id.clone();
    let mut retry_attempt_prefix: Vec<KiroCredentialAttempt> = Vec::new();
    let mut api_response = if let Some(outcome) =
        maybe_local_pool_preflight_external_outcome_for_local_request(
            external_fallback.as_ref(),
            &request_id,
            Some(preflight_model),
        )
        .await
    {
        let local_reason = outcome.local_reason;
        match outcome.outcome {
            ExternalPoolForwardOutcome::Response(response) => return response,
            ExternalPoolForwardOutcome::Control(control) => return control.response(&request_id),
            ExternalPoolForwardOutcome::FinalError(err) => {
                if let Some(external) = external_fallback.as_ref() {
                    if let Some(reason) = budgeted_local_rescue_reason_after_external_route_error(
                        UsageRouteSubtype::ExternalFallbackPreflight,
                        &external.config,
                        &err,
                        Some(local_reason.as_str()),
                        external.current_local_dispatchable(Some(preflight_model)),
                        external.inference_attempt_budget.as_ref(),
                    ) {
                        tracing::warn!(
                            request_id,
                            reason,
                            max_wait_secs =
                                external.config.external_pool_local_rescue_max_wait_secs,
                            "external preflight fallback failed with a rescuable error; retrying local credentials once"
                        );
                        usage_context.mark_local_rescue_after_external(
                            reason,
                            Some(external_rescue_preflight(reason, &err)),
                            err.attempts.clone(),
                        );
                        match call_non_stream_local_rescue_after_external_error(
                            &provider,
                            request_body,
                            Some(kiro_request),
                            &request_id,
                            external,
                            capacity_weight_units,
                            Some(preflight_model),
                        )
                        .await
                        {
                            Ok(resp) => resp,
                            Err(rescue_error) => {
                                let rescue_message = rescue_error.to_string();
                                let rescue_attempts =
                                    KiroProvider::diagnostic_attempts_from_error(&rescue_error);
                                log_provider_call_failure(
                                    &rescue_message,
                                    Some(&usage_context.error_id),
                                );
                                let error_id = usage_context.error_id.clone();
                                usage_context
                                    .attach_provider_error_credential(
                                        &provider,
                                        &rescue_message,
                                        rescue_attempts,
                                    )
                                    .with_error_metadata(provider_error_metadata(&rescue_error))
                                    .record_failure(
                                        UsageRecordStatus::Error,
                                        "api_error",
                                        rescue_message,
                                    );
                                return map_provider_error_with_admission_feedback(
                                    rescue_error,
                                    Some(&request_id),
                                    Some(&error_id),
                                    Some(provider.as_ref()),
                                    admission_attribution.as_ref(),
                                    Some(prompt_too_long_context),
                                );
                            }
                        }
                    } else {
                        return err.into_response(&request_id);
                    }
                } else {
                    return err.into_response(&request_id);
                }
            }
        }
    } else {
        match call_api_maybe_fail_fast(
            &provider,
            request_body,
            Some(kiro_request),
            Some(&request_id),
            external_fallback.as_ref(),
            capacity_weight_units,
            Some(preflight_model),
            usage_context.latency.inference_attempt_budget.clone(),
        )
        .await
        {
            Ok(resp) => resp,
            Err(e) => {
                let message = e.to_string();
                let attempts = KiroProvider::diagnostic_attempts_from_error(&e);
                log_provider_call_failure(&message, Some(&usage_context.error_id));
                let endpoint = usage_context.endpoint.clone();
                attach_and_log_tool_use_format_diagnostics(
                    &message,
                    request_body,
                    kiro_request,
                    &mut usage_context,
                    &endpoint,
                    model,
                    preflight_model,
                );
                let should_payload_guard_retry = too_long_retry.as_ref().is_some_and(|retry| {
                    should_retry_payload_guard_after_provider_error(
                        &message,
                        &attempts,
                        request_body.len(),
                        retry.config.max_bytes,
                    )
                });
                let prepared_payload_retry = too_long_retry
                    .filter(|_| should_payload_guard_retry)
                    .and_then(|retry| {
                        retry.prepare_changed_retry_after_provider_error(
                            &mut usage_context,
                            &attempts,
                            request_body,
                            kiro_request,
                        )
                    });
                if let Some(retry) = cache_point_retry.filter(|_| {
                    !should_payload_guard_retry
                        && should_retry_without_cache_point_after_error(&message)
                }) {
                    retry_attempt_prefix = attempts.clone();
                    let (retry_body, retry_kiro_request) =
                        match retry.build_retry_body(&message, &mut usage_context) {
                            Ok(result) => result,
                            Err(err) => {
                                usage_context
                            .attach_provider_error_credential(&provider, &message, attempts)
                            .with_error_metadata(provider_error_metadata(&e))
                            .record_failure(
                                UsageRecordStatus::Error,
                                "payload_guard_error",
                                format!(
                                    "cachePoint retry failed while building fallback payload: {}",
                                    err
                                ),
                            );
                                return payload_guard_error_response(err);
                            }
                        };
                    match call_api_maybe_fail_fast(
                        &provider,
                        &retry_body,
                        Some(&retry_kiro_request),
                        Some(&request_id),
                        external_fallback.as_ref(),
                        capacity_weight_units,
                        Some(preflight_model),
                        usage_context.latency.inference_attempt_budget.clone(),
                    )
                    .await
                    {
                        Ok(resp) => resp,
                        Err(retry_error) => {
                            let retry_message = retry_error.to_string();
                            let retry_attempts =
                                KiroProvider::diagnostic_attempts_from_error(&retry_error);
                            let classification_attempts = retry_attempts.clone();
                            let all_attempts = merge_credential_attempts(
                                retry_attempt_prefix.clone(),
                                retry_attempts,
                            );
                            log_provider_call_failure(
                                &retry_message,
                                Some(&usage_context.error_id),
                            );
                            let endpoint = usage_context.endpoint.clone();
                            attach_and_log_tool_use_format_diagnostics(
                                &retry_message,
                                &retry_body,
                                &retry_kiro_request,
                                &mut usage_context,
                                &endpoint,
                                model,
                                preflight_model,
                            );
                            if let Some(outcome) =
                                maybe_external_fallback_after_local_error_outcome_with_diagnostics(
                                    external_fallback.as_ref(),
                                    &request_id,
                                    &retry_message,
                                    KiroProvider::call_failure_kind_from_error(&retry_error),
                                    local_scheduler_error_kind(&retry_error),
                                    classification_attempts,
                                    all_attempts.clone(),
                                )
                                .await
                            {
                                match outcome {
                                    ExternalPoolForwardOutcome::Response(response) => {
                                        return response;
                                    }
                                    ExternalPoolForwardOutcome::Control(control) => {
                                        return control.response(&request_id);
                                    }
                                    ExternalPoolForwardOutcome::FinalError(err) => {
                                        return err.into_response(&request_id);
                                    }
                                }
                            }
                            let error_id = usage_context.error_id.clone();
                            usage_context
                                .attach_provider_error_credential(
                                    &provider,
                                    &retry_message,
                                    all_attempts,
                                )
                                .with_error_metadata(provider_error_metadata(&retry_error))
                                .record_failure(
                                    UsageRecordStatus::Error,
                                    "api_error",
                                    retry_message,
                                );
                            return map_provider_error_with_admission_feedback(
                                retry_error,
                                Some(&request_id),
                                Some(&error_id),
                                Some(provider.as_ref()),
                                admission_attribution.as_ref(),
                                Some(prompt_too_long_context),
                            );
                        }
                    }
                } else if let Some(retry_result) = prepared_payload_retry {
                    tracing::warn!(
                        request_id,
                        "Kiro non-stream request rejected as too long; applying configured payload guard and retrying once"
                    );
                    retry_attempt_prefix = attempts.clone();
                    let (retry_body, retry_warnings_header, retry_kiro_request) = match retry_result
                    {
                        Ok(result) => result,
                        Err(err) => {
                            usage_context
                                .attach_provider_error_credential(&provider, &message, attempts)
                                .with_error_metadata(provider_error_metadata(&e))
                                .record_failure(
                                    UsageRecordStatus::Error,
                                    "payload_guard_error",
                                    format!(
                                    "payload guard retry failed after upstream too-long error: {}",
                                    err
                                ),
                                );
                            return payload_guard_error_response(err);
                        }
                    };
                    warnings_header = retry_warnings_header;
                    match call_api_maybe_fail_fast(
                        &provider,
                        &retry_body,
                        Some(&retry_kiro_request),
                        Some(&request_id),
                        external_fallback.as_ref(),
                        capacity_weight_units,
                        Some(preflight_model),
                        usage_context.latency.inference_attempt_budget.clone(),
                    )
                    .await
                    {
                        Ok(resp) => resp,
                        Err(retry_error) => {
                            let retry_message = retry_error.to_string();
                            let retry_attempts =
                                KiroProvider::diagnostic_attempts_from_error(&retry_error);
                            let classification_attempts = retry_attempts.clone();
                            let all_attempts = merge_credential_attempts(
                                retry_attempt_prefix.clone(),
                                retry_attempts,
                            );
                            log_provider_call_failure(
                                &retry_message,
                                Some(&usage_context.error_id),
                            );
                            let endpoint = usage_context.endpoint.clone();
                            attach_and_log_tool_use_format_diagnostics(
                                &retry_message,
                                &retry_body,
                                &retry_kiro_request,
                                &mut usage_context,
                                &endpoint,
                                model,
                                preflight_model,
                            );
                            if let Some(outcome) =
                                maybe_external_fallback_after_local_error_outcome_with_diagnostics(
                                    external_fallback.as_ref(),
                                    &request_id,
                                    &retry_message,
                                    KiroProvider::call_failure_kind_from_error(&retry_error),
                                    local_scheduler_error_kind(&retry_error),
                                    classification_attempts.clone(),
                                    all_attempts.clone(),
                                )
                                .await
                            {
                                match outcome {
                                    ExternalPoolForwardOutcome::Response(response) => {
                                        return response;
                                    }
                                    ExternalPoolForwardOutcome::Control(control) => {
                                        return control.response(&request_id);
                                    }
                                    ExternalPoolForwardOutcome::FinalError(err) => {
                                        if let Some(external) = external_fallback.as_ref() {
                                            let local_fallback_reason =
                                            classify_local_error_for_external_fallback_with_scheduler_kind(
                                                &retry_message,
                                                &classification_attempts,
                                                &external.config,
                                                KiroProvider::call_failure_kind_from_error(
                                                    &retry_error,
                                                ),
                                                    local_scheduler_error_kind(&retry_error),
                                            );
                                            if let Some(reason) =
                                                budgeted_local_rescue_reason_after_external_route_error(
                                                    external_fallback_route_subtype_for_attempts(
                                                        &all_attempts,
                                                    ),
                                                    &external.config,
                                                    &err,
                                                    local_fallback_reason.as_deref(),
                                                    external
                                                        .current_local_dispatchable(Some(preflight_model)),
                                                    external.inference_attempt_budget.as_ref(),
                                                )
                                            {
                                                tracing::warn!(
                                                    request_id,
                                                    reason,
                                                    max_wait_secs = external
                                                        .config
                                                        .external_pool_local_rescue_max_wait_secs,
                                                    "external fallback failed with a rescuable error; retrying local credentials once"
                                                );
                                                usage_context.mark_local_rescue_after_external(
                                                    reason,
                                                    Some(external_rescue_preflight(reason, &err)),
                                                    err.attempts.clone(),
                                                );
                                                retry_attempt_prefix = all_attempts.clone();
                                                match call_non_stream_local_rescue_after_external_error(
                                                &provider,
                                                &retry_body,
                                                Some(&retry_kiro_request),
                                                &request_id,
                                                external,
                                                capacity_weight_units,
                                                Some(preflight_model),
                                            )
                                            .await
                                            {
                                                Ok(resp) => resp,
                                                Err(rescue_error) => {
                                                    let rescue_message = rescue_error.to_string();
                                                    let rescue_attempts =
                                                        KiroProvider::diagnostic_attempts_from_error(
                                                            &rescue_error,
                                                        );
                                                    let all_attempts = merge_credential_attempts(
                                                        retry_attempt_prefix.clone(),
                                                        rescue_attempts,
                                                    );
                                                    log_provider_call_failure(
                                                        &rescue_message,
                                                        Some(&usage_context.error_id),
                                                    );
                                                    let error_id = usage_context.error_id.clone();
                                                    usage_context
                                                        .attach_provider_error_credential(
                                                            &provider,
                                                            &rescue_message,
                                                            all_attempts,
                                                        )
                                                        .with_error_metadata(
                                                            provider_error_metadata(&rescue_error),
                                                        )
                                                        .record_failure(
                                                            UsageRecordStatus::Error,
                                                            "api_error",
                                                            rescue_message,
                                                        );
                                                    return map_provider_error_with_admission_feedback(
                                                        rescue_error,
                                                        Some(&request_id),
                                                        Some(&error_id),
                                                        Some(provider.as_ref()),
                                                        admission_attribution.as_ref(),
                                                        Some(prompt_too_long_context),
                                                    );
                                                }
                                            }
                                            } else {
                                                return err.into_response(&request_id);
                                            }
                                        } else {
                                            return err.into_response(&request_id);
                                        }
                                    }
                                }
                            } else {
                                let error_id = usage_context.error_id.clone();
                                usage_context
                                    .attach_provider_error_credential(
                                        &provider,
                                        &retry_message,
                                        all_attempts,
                                    )
                                    .with_error_metadata(provider_error_metadata(&retry_error))
                                    .record_failure(
                                        UsageRecordStatus::Error,
                                        "api_error",
                                        retry_message,
                                    );
                                return map_provider_error_with_admission_feedback(
                                    retry_error,
                                    Some(&request_id),
                                    Some(&error_id),
                                    Some(provider.as_ref()),
                                    admission_attribution.as_ref(),
                                    Some(prompt_too_long_context),
                                );
                            }
                        }
                    }
                } else {
                    if let Some(response) =
                        forced_target_routing::retry_provider_error(&usage_context, &e).await
                    {
                        return response;
                    }
                    if let Some(outcome) = maybe_external_fallback_after_local_error_outcome(
                        external_fallback.as_ref(),
                        &request_id,
                        &message,
                        KiroProvider::call_failure_kind_from_error(&e),
                        local_scheduler_error_kind(&e),
                        attempts.clone(),
                    )
                    .await
                    {
                        match outcome {
                            ExternalPoolForwardOutcome::Response(response) => return response,
                            ExternalPoolForwardOutcome::Control(control) => {
                                return control.response(&request_id);
                            }
                            ExternalPoolForwardOutcome::FinalError(err) => {
                                if let Some(external) = external_fallback.as_ref() {
                                    let local_fallback_reason =
                                        classify_local_error_for_external_fallback_with_scheduler_kind(
                                            &message,
                                            &attempts,
                                            &external.config,
                                            KiroProvider::call_failure_kind_from_error(&e),
                                            local_scheduler_error_kind(&e),
                                        );
                                    if let Some(reason) =
                                        budgeted_local_rescue_reason_after_external_route_error(
                                            external_fallback_route_subtype_for_attempts(&attempts),
                                            &external.config,
                                            &err,
                                            local_fallback_reason.as_deref(),
                                            external
                                                .current_local_dispatchable(Some(preflight_model)),
                                            external.inference_attempt_budget.as_ref(),
                                        )
                                    {
                                        tracing::warn!(
                                            request_id,
                                            reason,
                                            max_wait_secs = external
                                                .config
                                                .external_pool_local_rescue_max_wait_secs,
                                            "external fallback failed with a rescuable error; retrying local credentials once"
                                        );
                                        usage_context.mark_local_rescue_after_external(
                                            reason,
                                            Some(external_rescue_preflight(reason, &err)),
                                            err.attempts.clone(),
                                        );
                                        retry_attempt_prefix = attempts.clone();
                                        match call_non_stream_local_rescue_after_external_error(
                                            &provider,
                                            request_body,
                                            Some(kiro_request),
                                            &request_id,
                                            external,
                                            capacity_weight_units,
                                            Some(preflight_model),
                                        )
                                        .await
                                        {
                                            Ok(resp) => resp,
                                            Err(rescue_error) => {
                                                let rescue_message = rescue_error.to_string();
                                                let rescue_attempts =
                                                    KiroProvider::diagnostic_attempts_from_error(
                                                        &rescue_error,
                                                    );
                                                let all_attempts = merge_credential_attempts(
                                                    retry_attempt_prefix.clone(),
                                                    rescue_attempts,
                                                );
                                                log_provider_call_failure(
                                                    &rescue_message,
                                                    Some(&usage_context.error_id),
                                                );
                                                let error_id = usage_context.error_id.clone();
                                                usage_context
                                                    .attach_provider_error_credential(
                                                        &provider,
                                                        &rescue_message,
                                                        all_attempts,
                                                    )
                                                    .with_error_metadata(provider_error_metadata(
                                                        &rescue_error,
                                                    ))
                                                    .record_failure(
                                                        UsageRecordStatus::Error,
                                                        "api_error",
                                                        rescue_message,
                                                    );
                                                return map_provider_error_with_admission_feedback(
                                                    rescue_error,
                                                    Some(&request_id),
                                                    Some(&error_id),
                                                    Some(provider.as_ref()),
                                                    admission_attribution.as_ref(),
                                                    Some(prompt_too_long_context),
                                                );
                                            }
                                        }
                                    } else {
                                        return err.into_response(&request_id);
                                    }
                                } else {
                                    return err.into_response(&request_id);
                                }
                            }
                        }
                    } else {
                        let error_id = usage_context.error_id.clone();
                        usage_context
                            .attach_provider_error_credential(&provider, &message, attempts)
                            .with_error_metadata(provider_error_metadata(&e))
                            .record_failure(UsageRecordStatus::Error, "api_error", message);
                        return map_provider_error_with_admission_feedback(
                            e,
                            Some(&request_id),
                            Some(&error_id),
                            Some(provider.as_ref()),
                            admission_attribution.as_ref(),
                            Some(prompt_too_long_context),
                        );
                    }
                }
            }
        }
    };
    let mut non_stream_status_retry_attempt = 1_u32;
    let mut effective_retry_request: Option<(String, KiroRequest)> = None;
    loop {
        let (request_body, kiro_request) = effective_retry_request
            .as_ref()
            .map(|(body, request)| (body.as_str(), request))
            .unwrap_or((request_body, kiro_request));
        usage_context.mark_upstream_header();
        let credential_attempts = merge_credential_attempts(
            retry_attempt_prefix.clone(),
            api_response.attempts().to_vec(),
        );
        let credential_usage = prepare_credential_usage_context(
            usage_context.clone(),
            &provider,
            api_response.credential_id(),
            api_response.sticky_bound(),
            api_response.fallback_from_sticky(),
            credential_attempts,
        );
        let (response, completion) = api_response.into_parts();
        let upstream_content_type = response
            .headers()
            .get(REQWEST_CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .map(str::to_string);

        // 读取响应体
        let runtime = frozen_config.clone();
        let body_read = read_non_stream_body_with_first_output_deadline(
            response,
            runtime.kiro_upstream_stream_idle_timeout_secs,
            LOCAL_NON_STREAM_RESPONSE_MAX_BYTES,
            runtime
                .stream_first_output_timeout_secs
                .min(crate::model::config::STREAM_FIRST_OUTPUT_TIMEOUT_MAX_SECS),
            runtime
                .kiro_upstream_stream_max_duration_secs
                .min(crate::model::config::KIRO_UPSTREAM_STREAM_MAX_DURATION_MAX_SECS),
            || completion.touch(),
            Some(NonStreamProtection {
                budget: &credential_usage.request.latency.inference_attempt_budget,
                request_id: &credential_usage.request.request_id,
                completion: &completion,
                credential_label: credential_usage.credential_label.clone(),
                usage: Some(&credential_usage.request),
            }),
        )
        .await;
        let first_output_timeout = match &body_read {
            Err(NonStreamBodyError::FirstOutputTimeout { timeout_secs }) => Some(format!(
                "upstream produced no output within {timeout_secs} seconds"
            )),
            _ => None,
        };
        let body_bytes = match body_read {
            Ok(bytes) => bytes,
            Err(NonStreamBodyError::PolicyBlocked) => {
                completion.release();
                credential_usage.record_failure(
                    UsageRecordStatus::Error,
                    "permission_error",
                    "upstream_refusal_policy_blocked",
                );
                return credential_usage
                    .request
                    .latency
                    .inference_attempt_budget
                    .policy_error_response(&credential_usage.request.request_id);
            }
            Err(NonStreamBodyError::FirstOutputTimeout { .. }) => Bytes::new(),
            Err(NonStreamBodyError::TimedOut(kind)) => {
                let detail = kind.code().to_string();
                completion.report_upstream_body_status_failure(detail.clone());
                credential_usage.request.mark_stream_terminal(match kind {
                    UpstreamTimeoutKind::FirstOutput => StreamTerminalReason::FirstOutputTimeout,
                    UpstreamTimeoutKind::Idle => StreamTerminalReason::UpstreamIdleTimeout,
                    UpstreamTimeoutKind::Response => StreamTerminalReason::UpstreamMaxDuration,
                });
                credential_usage.request.merge_error_metadata(Some(json!({
                    "timeout":{"code":kind.code(),"source":"local","status":504}
                })));
                credential_usage.record_failure(
                    UsageRecordStatus::UpstreamTimeout,
                    "api_error",
                    detail,
                );
                completion.release();
                return kind.response(&request_id);
            }
            Err(NonStreamBodyError::Http(e)) => {
                tracing::error!("读取响应体失败: {}", e);
                let detail = format!("upstream stream read error: {e}");
                let recoverable_read_error = !matches!(
                    &e,
                    crate::http_client::HttpSendError::ResponseBodyTooLarge { .. }
                );
                if recoverable_read_error
                    && stream_retry_config.empty_response_policy.enabled
                    && stream_retry_config
                        .empty_response_policy
                        .scenarios
                        .contains_key(&EmptyResponseScenario::ReadError)
                    && let Some(response) = retry_non_stream_empty_turn(
                        NonStreamEmptyTurnRetry {
                            provider: &provider,
                            request_body,
                            kiro_request,
                            request_id: &request_id,
                            external_fallback: external_fallback.as_ref(),
                            capacity_weight_units,
                            model,
                            stream_retry_config: &stream_retry_config,
                            attempt: non_stream_status_retry_attempt,
                            usage_context: &usage_context,
                        },
                        &completion,
                        &detail,
                    )
                    .await
                {
                    retry_attempt_prefix = merge_credential_attempts(
                        retry_attempt_prefix,
                        completion.attempts().to_vec(),
                    );
                    api_response = match response {
                        NonStreamRetryOutcome::Upstream(response) => *response,
                        NonStreamRetryOutcome::Rerouted(response) => return response,
                    };
                    non_stream_status_retry_attempt =
                        non_stream_status_retry_attempt.saturating_add(1);
                    continue;
                }
                if recoverable_read_error
                    && stream_retry_config
                        .rule_for(StreamRetryReason::ReadError, &detail)
                        .final_action(non_stream_status_retry_attempt)
                        == EmptyResponseAction::ReturnEmpty
                {
                    credential_usage.record_failure(UsageRecordStatus::Error, "api_error", detail);
                    completion.release();
                    return empty_response_terminal_response(
                        &frozen_config.clone(),
                        &request_id,
                        model,
                        EmptyResponseScenario::ReadError,
                        non_stream_status_retry_attempt,
                    );
                }

                credential_usage.record_failure(
                    UsageRecordStatus::Error,
                    "api_error",
                    format!("读取响应失败: {}", e),
                );
                completion.release();
                return envelope::error_response_with_id(
                    StatusCode::BAD_GATEWAY,
                    "api_error",
                    envelope::PUBLIC_PROCESSING_FAILED_MESSAGE,
                    &credential_usage.request.request_id,
                );
            }
        };

        if crate::diagnostics::capture::is_active() {
            capture_complete_upstream_body(
                &credential_usage.request.request_id,
                credential_usage.credential_id,
                &body_bytes,
            );
        }
        let body_bytes = if first_output_timeout.is_some() {
            body_bytes
        } else {
            match inspect_complete_upstream_body(upstream_content_type.as_deref(), body_bytes) {
                Ok(body) => body,
                Err(error) => {
                    if let Some(raw) = &error.raw_error_body {
                        let event = Event::Exception {
                            exception_type: "json_error".into(),
                            message: raw.clone(),
                        };
                        if let Some(metadata) = credential_usage
                            .request
                            .latency
                            .inference_attempt_budget
                            .refusal_metadata(&event)
                        {
                            let protection = NonStreamProtection {
                                budget: &credential_usage.request.latency.inference_attempt_budget,
                                request_id: &credential_usage.request.request_id,
                                completion: &completion,
                                credential_label: credential_usage.credential_label.clone(),
                                usage: Some(&credential_usage.request),
                            };
                            if protection.inspect(&metadata).await {
                                completion.release();
                                credential_usage.record_failure(
                                    UsageRecordStatus::Error,
                                    "permission_error",
                                    "upstream_refusal_policy_blocked",
                                );
                                return credential_usage
                                    .request
                                    .latency
                                    .inference_attempt_budget
                                    .policy_error_response(&credential_usage.request.request_id);
                            }
                        }
                    }
                    tracing::warn!(
                        error_type = error.error_type,
                        error_detail = %error.internal_detail,
                        body_bytes = error.body_bytes,
                        "非流式 API 返回 2xx JSON 错误体"
                    );
                    let status = if error.error_type == "rate_limit_error" {
                        StatusCode::TOO_MANY_REQUESTS
                    } else if error.error_type == "invalid_request_error" {
                        StatusCode::BAD_REQUEST
                    } else {
                        StatusCode::BAD_GATEWAY
                    };
                    let public_message = if error.error_type == "rate_limit_error" {
                        envelope::PUBLIC_RATE_LIMIT_MESSAGE
                    } else if error.error_type == "invalid_request_error" {
                        UPSTREAM_INVALID_REQUEST_MESSAGE
                    } else {
                        envelope::PUBLIC_PROCESSING_FAILED_MESSAGE
                    };
                    credential_usage.request.merge_error_metadata(
                        error
                            .diagnostics
                            .clone()
                            .map(|diagnostics| json!({ "upstreamBodyDiagnostics": diagnostics })),
                    );
                    if is_empty_turn_detail(&error.internal_detail) {
                        match retry_non_stream_empty_turn(
                            NonStreamEmptyTurnRetry {
                                provider: &provider,
                                request_body,
                                kiro_request,
                                request_id: &request_id,
                                external_fallback: external_fallback.as_ref(),
                                capacity_weight_units,
                                model,
                                stream_retry_config: &stream_retry_config,
                                attempt: non_stream_status_retry_attempt,
                                usage_context: &usage_context,
                            },
                            &completion,
                            &error.internal_detail,
                        )
                        .await
                        {
                            Some(response) => {
                                retry_attempt_prefix = merge_credential_attempts(
                                    retry_attempt_prefix,
                                    completion.attempts().to_vec(),
                                );
                                api_response = match response {
                                    NonStreamRetryOutcome::Upstream(response) => *response,
                                    NonStreamRetryOutcome::Rerouted(response) => return response,
                                };
                                non_stream_status_retry_attempt =
                                    non_stream_status_retry_attempt.saturating_add(1);
                                continue;
                            }
                            None => completion.report_empty_turn(error.internal_detail.clone()),
                        }
                        credential_usage.record_failure(
                            UsageRecordStatus::Error,
                            "api_error",
                            error.internal_detail.clone(),
                        );
                        return empty_response_terminal_response(
                            &frozen_config.clone(),
                            &credential_usage.request.request_id,
                            model,
                            empty_response_scenario(
                                StreamRetryReason::ProtocolError,
                                &error.internal_detail,
                            )
                            .unwrap_or(EmptyResponseScenario::EmptyBody),
                            non_stream_status_retry_attempt,
                        );
                    } else {
                        completion.release();
                    }
                    credential_usage.record_failure_with_public_error(
                        UsageRecordStatus::Error,
                        error.error_type,
                        error.internal_detail,
                        Some(usage_public_error(
                            status,
                            error.error_type,
                            public_message,
                            Some(&credential_usage.request.error_id),
                        )),
                    );
                    return envelope::error_response_with_id(
                        status,
                        error.error_type,
                        public_message,
                        &credential_usage.request.request_id,
                    );
                }
            }
        };
        let upstream_events = if first_output_timeout.is_some() {
            Vec::new()
        } else {
            match decode_complete_eventstream(&body_bytes) {
                Ok(events) => events,
                Err(detail) => {
                    tracing::warn!(error = %detail, "非流式 EventStream 响应不完整");
                    if is_empty_turn_detail(&detail) {
                        match retry_non_stream_empty_turn(
                            NonStreamEmptyTurnRetry {
                                provider: &provider,
                                request_body,
                                kiro_request,
                                request_id: &request_id,
                                external_fallback: external_fallback.as_ref(),
                                capacity_weight_units,
                                model,
                                stream_retry_config: &stream_retry_config,
                                attempt: non_stream_status_retry_attempt,
                                usage_context: &usage_context,
                            },
                            &completion,
                            &detail,
                        )
                        .await
                        {
                            Some(response) => {
                                retry_attempt_prefix = merge_credential_attempts(
                                    retry_attempt_prefix,
                                    completion.attempts().to_vec(),
                                );
                                api_response = match response {
                                    NonStreamRetryOutcome::Upstream(response) => *response,
                                    NonStreamRetryOutcome::Rerouted(response) => return response,
                                };
                                non_stream_status_retry_attempt =
                                    non_stream_status_retry_attempt.saturating_add(1);
                                continue;
                            }
                            None => completion.report_empty_turn(detail.clone()),
                        }
                        credential_usage.record_failure(
                            UsageRecordStatus::Error,
                            "api_error",
                            detail.clone(),
                        );
                        return empty_response_terminal_response(
                            &frozen_config.clone(),
                            &credential_usage.request.request_id,
                            model,
                            empty_response_scenario(StreamRetryReason::ProtocolError, &detail)
                                .unwrap_or(EmptyResponseScenario::NoFrames),
                            non_stream_status_retry_attempt,
                        );
                    }
                    completion.release();
                    credential_usage.record_failure(UsageRecordStatus::Error, "api_error", detail);
                    return envelope::error_response_with_id(
                        StatusCode::BAD_GATEWAY,
                        "api_error",
                        envelope::PUBLIC_PROCESSING_FAILED_MESSAGE,
                        &credential_usage.request.request_id,
                    );
                }
            }
        };

        for event in &upstream_events {
            if let Some(metadata) = credential_usage
                .request
                .latency
                .inference_attempt_budget
                .refusal_metadata(event)
            {
                credential_usage
                    .request
                    .merge_error_metadata(Some(json!({ "upstreamRefusal": metadata })));
                completion.report_refusal_with_content_policy(
                    &credential_usage.request.request_id,
                    json!(metadata),
                    metadata.model_access_restricted(),
                    credential_usage
                        .request
                        .latency
                        .inference_attempt_budget
                        .content_policy(super::pool_screening::PoolSide::Local)
                        .cloned(),
                );
                credential_usage
                    .request
                    .record_upstream_screening_incident(
                        completion.credential_id(),
                        credential_usage.credential_label.clone(),
                        &metadata,
                    )
                    .await;
            }
        }
        if credential_usage
            .request
            .latency
            .inference_attempt_budget
            .policy_interrupted()
        {
            completion.release();
            credential_usage.record_failure(
                UsageRecordStatus::Error,
                "permission_error",
                "upstream_refusal_policy_blocked",
            );
            return credential_usage
                .request
                .latency
                .inference_attempt_budget
                .policy_error_response(&credential_usage.request.request_id);
        }
        let (attempt_raw_usage, attempt_metering) = non_stream_raw_failure_usage(&upstream_events);
        if !non_stream_has_output(&upstream_events)
            || upstream_events
                .iter()
                .any(|event| event.refusal_metadata().is_some())
        {
            credential_usage.request.record_upstream_attempt_snapshot(json!({ "credentialId": completion.credential_id(), "attempt": non_stream_status_retry_attempt, "tokenUsage": attempt_raw_usage, "metering": attempt_metering }));
        }
        let model_access_restricted = upstream_events.iter().any(|event| {
            event
                .refusal_metadata()
                .is_some_and(|metadata| metadata.model_access_restricted())
        });
        let pre_output_failure =
            if model_access_restricted && !non_stream_has_output(&upstream_events) {
                Some((
                    StreamRetryReason::ModelAccessRestricted,
                    "model access restricted".to_string(),
                ))
            } else {
                match first_output_timeout {
                    Some(detail) => Some((StreamRetryReason::FirstOutputTimeout, detail)),
                    None => non_stream_status_error_event(&upstream_events)
                        .map(|detail| (StreamRetryReason::StatusError, detail)),
                }
            };
        if let Some((retry_reason, detail)) = pre_output_failure {
            let request_deadline_expired = usage_context
                .latency
                .inference_attempt_budget
                .remaining_first_output_timeout()
                .is_some_and(|remaining| remaining.is_zero());
            if !request_deadline_expired
                && stream_retry_config.can_retry(
                    retry_reason,
                    &detail,
                    non_stream_status_retry_attempt,
                )
            {
                let next_attempt = non_stream_status_retry_attempt.saturating_add(1);
                tracing::warn!(
                    request_id = %request_id,
                    attempt = non_stream_status_retry_attempt,
                    next_attempt,
                    max_attempts = stream_retry_config.max_attempts,
                    detail = %detail,
                    "本地 Kiro 非流式响应在首个输出前返回状态事件，准备换号重试"
                );
                retry_attempt_prefix =
                    merge_credential_attempts(retry_attempt_prefix, completion.attempts().to_vec());
                let attempt_budget = usage_context.latency.inference_attempt_budget.clone();
                // 上游故障默认不冷却账号，所以要在本请求内排除它，换号时不再选回同一个账号。
                if stream_retry_config
                    .rule_for(retry_reason, &detail)
                    .force_different_credential
                {
                    attempt_budget.exclude_empty_turn_credential(completion.credential_id());
                }
                completion.report_upstream_body_status_failure(detail.clone());
                let consumed_before = attempt_budget.snapshot().consumed;
                let retry_body = retry_body_with_fresh_identity(request_body);
                let retry_dispatch = call_api_maybe_fail_fast(
                    &provider,
                    &retry_body,
                    Some(kiro_request),
                    Some(&request_id),
                    external_fallback.as_ref(),
                    capacity_weight_units,
                    Some(preflight_model),
                    attempt_budget.clone(),
                )
                .await;
                let retry_sends = attempt_budget
                    .snapshot()
                    .consumed
                    .saturating_sub(consumed_before);
                if retry_sends > 0 {
                    usage_context.mark_stream_retry_sends(retry_sends, retry_reason);
                } else if retry_dispatch.is_err() {
                    usage_context.mark_stream_retry_dispatch_failure(retry_reason);
                }
                match retry_dispatch {
                    Ok(response) => {
                        api_response = response;
                        non_stream_status_retry_attempt = next_attempt;
                        continue;
                    }
                    // The silent upstream is the actual failure; a retry that found no other
                    // credential still ends with the retryable first-output timeout below.
                    Err(retry_error) if retry_reason == StreamRetryReason::FirstOutputTimeout => {
                        tracing::warn!(
                            request_id = %request_id,
                            error = %retry_error,
                            "非流式首输出超时后的换号重试未能发出"
                        );
                    }
                    Err(retry_error) => {
                        let retry_message = retry_error.to_string();
                        let retry_attempts =
                            KiroProvider::diagnostic_attempts_from_error(&retry_error);
                        let all_attempts =
                            merge_credential_attempts(retry_attempt_prefix, retry_attempts);
                        log_provider_call_failure(&retry_message, Some(&usage_context.error_id));
                        let endpoint = usage_context.endpoint.clone();
                        attach_and_log_tool_use_format_diagnostics(
                            &retry_message,
                            request_body,
                            kiro_request,
                            &mut usage_context,
                            &endpoint,
                            model,
                            preflight_model,
                        );
                        let error_id = usage_context.error_id.clone();
                        usage_context
                            .attach_provider_error_credential(
                                &provider,
                                &retry_message,
                                all_attempts,
                            )
                            .with_error_metadata(provider_error_metadata(&retry_error))
                            .record_failure(UsageRecordStatus::Error, "api_error", retry_message);
                        return map_provider_error_with_admission_feedback(
                            retry_error,
                            Some(&request_id),
                            Some(&error_id),
                            Some(provider.as_ref()),
                            admission_attribution.as_ref(),
                            Some(prompt_too_long_context),
                        );
                    }
                }
            }
            if retry_reason == StreamRetryReason::FirstOutputTimeout {
                tracing::warn!(
                    request_id = %request_id,
                    detail = %detail,
                    "非流式上游在首输出等待上限内没有产生任何内容，已断开上游"
                );
                credential_usage
                    .request
                    .mark_stream_terminal(StreamTerminalReason::FirstOutputTimeout);
                credential_usage.record_failure(
                    UsageRecordStatus::UpstreamTimeout,
                    "overloaded_error",
                    detail,
                );
                completion.release();
                if !request_deadline_expired
                    && stream_retry_config
                        .rule_for(StreamRetryReason::FirstOutputTimeout, "")
                        .final_action(non_stream_status_retry_attempt)
                        == EmptyResponseAction::ReturnEmpty
                {
                    return empty_response_terminal_response(
                        &frozen_config.clone(),
                        &request_id,
                        model,
                        EmptyResponseScenario::FirstOutputTimeout,
                        non_stream_status_retry_attempt,
                    );
                }
                return UpstreamTimeoutKind::FirstOutput
                    .response(&credential_usage.request.request_id);
            }
        }

        let refusal_metadata = upstream_events.iter().find_map(|event| {
            credential_usage
                .request
                .latency
                .inference_attempt_budget
                .refusal_metadata(event)
        });
        let has_nonempty_output = non_stream_has_output(&upstream_events);
        let usage_only = !has_nonempty_output
            && refusal_metadata.is_none()
            && non_stream_events_are_usage_only(&upstream_events);
        if usage_only {
            usage_context
                .latency
                .inference_attempt_budget
                .record_empty_response(
                    super::pool_screening::PoolSide::Local,
                    Some(completion.credential_id()),
                    super::stream::UPSTREAM_SIDE_CHANNEL_ONLY_EOF_DETAIL,
                    None,
                );
        }
        if let Some(metadata) = refusal_metadata.filter(|_| !has_nonempty_output) {
            let scenario = if metadata.model_access_restricted() {
                EmptyResponseScenario::ModelAccessRestricted
            } else {
                EmptyResponseScenario::ContentRefusal
            };
            let mut legacy = EmptyResponseRule::retry(0);
            legacy.action = if scenario == EmptyResponseScenario::ContentRefusal {
                EmptyResponseAction::ReturnEmpty
            } else {
                EmptyResponseAction::Error
            };
            let rule = stream_retry_config
                .empty_response_policy
                .resolve(scenario, legacy);
            if rule.final_action(non_stream_status_retry_attempt)
                != EmptyResponseAction::ReturnEmpty
            {
                completion.release();
                let (raw_usage, metering) = non_stream_raw_failure_usage(&upstream_events);
                credential_usage.record_stream_failure_from_context(
                    UsageRecordStatus::Error,
                    None,
                    Some((
                        "api_error".into(),
                        metadata.content_filter_refusal().unwrap_or_default(),
                    )),
                    raw_usage.as_ref(),
                    None,
                    metering,
                );
                return empty_turn_error_response(&frozen_config.clone(), &request_id);
            }
        }

        // 与流式一致：上游只返回 usage/metadata 时换号并带续写提示重试，使用独立的
        // kiroUpstreamUsageOnlyRetryMaxAttempts（同时受单请求推理发送上限约束）；用完仍为空则失败。
        let usage_only_max_attempts =
            stream_retry_config.max_attempts_for(StreamRetryReason::UsageOnly);
        if stream_retry_config.can_retry(
            StreamRetryReason::UsageOnly,
            "",
            non_stream_status_retry_attempt,
        ) && non_stream_events_are_usage_only(&upstream_events)
            && let Some((retry_body, retry_request)) = usage_only_retry_request(
                request_body,
                Some(kiro_request),
                stream_retry_config.empty_turn_nudge.as_deref(),
            )
        {
            let next_attempt = non_stream_status_retry_attempt.saturating_add(1);
            tracing::warn!(
                request_id = %request_id,
                attempt = non_stream_status_retry_attempt,
                next_attempt,
                max_attempts = usage_only_max_attempts,
                "本地 Kiro 非流式响应只返回 usage/metadata，带续写提示换号重试"
            );
            retry_attempt_prefix =
                merge_credential_attempts(retry_attempt_prefix, completion.attempts().to_vec());
            let attempt_budget = usage_context.latency.inference_attempt_budget.clone();
            // 空回：本请求内排除该账号换号；是否冷却由全局开关决定（默认不冷却）。
            if stream_retry_config
                .rule_for(StreamRetryReason::UsageOnly, "")
                .force_different_credential
            {
                attempt_budget.exclude_empty_turn_credential(completion.credential_id());
            }
            completion.report_empty_turn(super::stream::UPSTREAM_SIDE_CHANNEL_ONLY_EOF_DETAIL);
            wait_before_empty_turn_retry(
                &provider,
                non_stream_status_retry_attempt.max(1),
                &attempt_budget,
            )
            .await;
            let consumed_before = attempt_budget.snapshot().consumed;
            let retry_dispatch = call_api_maybe_fail_fast(
                &provider,
                &retry_body,
                Some(&retry_request),
                Some(&request_id),
                external_fallback.as_ref(),
                capacity_weight_units,
                Some(preflight_model),
                attempt_budget.clone(),
            )
            .await;
            let retry_sends = attempt_budget
                .snapshot()
                .consumed
                .saturating_sub(consumed_before);
            if retry_sends > 0 {
                usage_context.mark_stream_retry_sends(retry_sends, StreamRetryReason::UsageOnly);
            } else if retry_dispatch.is_err() {
                usage_context.mark_stream_retry_dispatch_failure(StreamRetryReason::UsageOnly);
            }
            match retry_dispatch {
                Ok(response) => {
                    api_response = response;
                    effective_retry_request = Some((retry_body, retry_request));
                    non_stream_status_retry_attempt = next_attempt;
                    continue;
                }
                // 重试没能发出时，继续走下面的 usage-only fail-closed 分支。
                Err(retry_error) => {
                    tracing::warn!(
                        request_id = %request_id,
                        error = %retry_error,
                        "非流式空轮次的续写重试未能发出"
                    );
                }
            }
        }

        let has_invalid_tool = non_stream_events_have_unrepairable_tool_input(&upstream_events)
            || (stream_retry_config.empty_response_policy.enabled
                && stream_retry_config
                    .empty_response_policy
                    .scenarios
                    .contains_key(&EmptyResponseScenario::IncompleteTool)
                && non_stream_events_have_incomplete_tool_input(&upstream_events));
        if has_invalid_tool
            && !has_nonempty_output
            && stream_retry_config
                .rule_for(
                    StreamRetryReason::ProtocolError,
                    super::stream::UPSTREAM_INVALID_TOOL_INPUT_DETAIL,
                )
                .final_action(non_stream_status_retry_attempt)
                == EmptyResponseAction::ReturnEmpty
        {
            let (raw_usage, metering) = non_stream_raw_failure_usage(&upstream_events);
            credential_usage.record_stream_failure_from_context(
                UsageRecordStatus::Error,
                None,
                Some((
                    "api_error".into(),
                    super::stream::UPSTREAM_INVALID_TOOL_INPUT_DETAIL.into(),
                )),
                raw_usage.as_ref(),
                None,
                metering,
            );
            completion.release();
            return empty_response_terminal_response(
                &frozen_config.clone(),
                &request_id,
                model,
                EmptyResponseScenario::IncompleteTool,
                non_stream_status_retry_attempt,
            );
        }

        // 工具参数截断或格式错误：还没有任何内容发给客户端，换号重发本轮，而不是直接返回 502。
        // 这是本轮输出的问题，不冷却账号，只在本请求内排除它。
        if stream_retry_config.can_retry(
            StreamRetryReason::ProtocolError,
            super::stream::UPSTREAM_INVALID_TOOL_INPUT_DETAIL,
            non_stream_status_retry_attempt,
        ) && has_invalid_tool
        {
            let next_attempt = non_stream_status_retry_attempt.saturating_add(1);
            tracing::warn!(
                request_id = %request_id,
                attempt = non_stream_status_retry_attempt,
                next_attempt,
                max_attempts = stream_retry_config.max_attempts,
                "本地 Kiro 非流式响应的工具参数无法修复，换号重试（不冷却账号）"
            );
            retry_attempt_prefix =
                merge_credential_attempts(retry_attempt_prefix, completion.attempts().to_vec());
            let attempt_budget = usage_context.latency.inference_attempt_budget.clone();
            if stream_retry_config
                .rule_for(
                    StreamRetryReason::ProtocolError,
                    super::stream::UPSTREAM_INVALID_TOOL_INPUT_DETAIL,
                )
                .force_different_credential
            {
                attempt_budget.exclude_empty_turn_credential(completion.credential_id());
            }
            completion.release();
            let consumed_before = attempt_budget.snapshot().consumed;
            let retry_body = retry_body_with_fresh_identity(request_body);
            let retry_dispatch = call_api_maybe_fail_fast(
                &provider,
                &retry_body,
                Some(kiro_request),
                Some(&request_id),
                external_fallback.as_ref(),
                capacity_weight_units,
                Some(preflight_model),
                attempt_budget.clone(),
            )
            .await;
            let retry_sends = attempt_budget
                .snapshot()
                .consumed
                .saturating_sub(consumed_before);
            if retry_sends > 0 {
                usage_context
                    .mark_stream_retry_sends(retry_sends, StreamRetryReason::ProtocolError);
            } else if retry_dispatch.is_err() {
                usage_context.mark_stream_retry_dispatch_failure(StreamRetryReason::ProtocolError);
            }
            match retry_dispatch {
                Ok(response) => {
                    api_response = response;
                    non_stream_status_retry_attempt = next_attempt;
                    continue;
                }
                Err(retry_error) => {
                    tracing::warn!(
                        request_id = %request_id,
                        error = %retry_error,
                        "非流式工具参数问题的换号重试未能发出"
                    );
                }
            }
        }

        if stream_retry_config.empty_response_policy.enabled
            && stream_retry_config
                .empty_response_policy
                .scenarios
                .contains_key(&EmptyResponseScenario::FilteredOutput)
            && non_stream_has_filtered_protocol_output(&upstream_events, &known_tool_names)
        {
            let detail = RESPONSE_PROTOCOL_CONTAMINATION_DETAIL;
            if let Some(response) = retry_non_stream_empty_turn(
                NonStreamEmptyTurnRetry {
                    provider: &provider,
                    request_body,
                    kiro_request,
                    request_id: &request_id,
                    external_fallback: external_fallback.as_ref(),
                    capacity_weight_units,
                    model,
                    stream_retry_config: &stream_retry_config,
                    attempt: non_stream_status_retry_attempt,
                    usage_context: &usage_context,
                },
                &completion,
                detail,
            )
            .await
            {
                retry_attempt_prefix =
                    merge_credential_attempts(retry_attempt_prefix, completion.attempts().to_vec());
                api_response = match response {
                    NonStreamRetryOutcome::Upstream(response) => *response,
                    NonStreamRetryOutcome::Rerouted(response) => return response,
                };
                non_stream_status_retry_attempt = non_stream_status_retry_attempt.saturating_add(1);
                continue;
            }
        }

        let missing_completion = !upstream_events.iter().any(|event| matches!(event,
            Event::Metadata(_) | Event::MessageMetadata(_) | Event::Metering(_) | Event::ContextUsage(_)
        ) || matches!(event, Event::AssistantResponse(response) if response.message_status.as_deref().is_some_and(|s| s.eq_ignore_ascii_case("COMPLETED"))) || matches!(event, Event::ToolUse(tool) if tool.stop));
        if missing_completion
            && !non_stream_has_output(&upstream_events)
            && stream_retry_config.empty_response_policy.enabled
            && stream_retry_config
                .empty_response_policy
                .scenarios
                .contains_key(&EmptyResponseScenario::NonStreamMissingCompletion)
        {
            let detail = "non_stream_missing_completion";
            if let Some(response) = retry_non_stream_empty_turn(
                NonStreamEmptyTurnRetry {
                    provider: &provider,
                    request_body,
                    kiro_request,
                    request_id: &request_id,
                    external_fallback: external_fallback.as_ref(),
                    capacity_weight_units,
                    model,
                    stream_retry_config: &stream_retry_config,
                    attempt: non_stream_status_retry_attempt,
                    usage_context: &usage_context,
                },
                &completion,
                detail,
            )
            .await
            {
                retry_attempt_prefix =
                    merge_credential_attempts(retry_attempt_prefix, completion.attempts().to_vec());
                api_response = match response {
                    NonStreamRetryOutcome::Upstream(response) => *response,
                    NonStreamRetryOutcome::Rerouted(response) => return response,
                };
                non_stream_status_retry_attempt = non_stream_status_retry_attempt.saturating_add(1);
                continue;
            }
        }

        let mut text_content = String::new();
        let mut tool_uses: Vec<serde_json::Value> = Vec::new();
        let mut has_tool_use = false;
        let mut stop_reason = "end_turn".to_string();
        // Forced mapping: the serving window filled up (reported as `max_tokens` unless the turn
        // made tool calls, see below).
        let mut forced_context_window_full = false;
        // 从 contextUsageEvent 计算的实际输入 tokens
        let mut context_input_tokens: Option<i32> = None;
        let mut metadata_usage: Option<crate::kiro::model::events::MetadataTokenUsage> = None;
        let mut kiro_metering_usage: Option<f64> = None;
        let mut native_thinking_content = String::new();
        let mut native_thinking_signature: Option<String> = None;
        let mut redacted_thinking: Option<String> = None;
        let mut seen_tool_sigs: HashSet<String> = HashSet::new();
        // Structured tool_use blocks are deduplicated by id only: two identical calls (for example
        // two parallel reads of the same file) are both legitimate and each gets its own tool_result.
        // Signatures still suppress a leaked textual invoke that duplicates a structured call.
        let mut structured_tool_sigs: HashSet<String> = HashSet::new();
        let mut seen_tool_ids: HashSet<String> = HashSet::new();
        let mut transcript_sanitizer = super::transcript_sanitizer::ToolTranscriptSanitizer::new(
            known_tool_names.iter().cloned(),
        );
        let mut thinking_transcript_sanitizer =
            super::transcript_sanitizer::ToolTranscriptSanitizer::new(
                known_tool_names.iter().cloned(),
            );
        let mut upstream_message_status: Option<String> = None;
        let mut saw_meaningful_upstream_response = false;
        let mut content_filter_refusal: Option<String> = None;
        let mut saw_upstream_metadata = false;
        let mut saw_upstream_context_usage = false;
        let mut saw_upstream_metering = false;
        let mut saw_completed_tool_use = false;

        // 收集工具调用的增量 JSON
        let mut tool_json_buffers: std::collections::HashMap<String, String> =
            std::collections::HashMap::new();
        let mut tool_json_names: std::collections::HashMap<String, String> =
            std::collections::HashMap::new();

        let has_permitted_tool_event = non_stream_has_permitted_tool_event(
            &upstream_events,
            &response_tool_policy,
            &tool_name_map,
        );
        for event in upstream_events {
            match event {
                Event::AssistantResponse(resp) => {
                    saw_meaningful_upstream_response |= !resp.content.is_empty();
                    if let Some(status) = resp
                        .message_status
                        .as_deref()
                        .map(str::trim)
                        .filter(|status| !status.is_empty())
                    {
                        upstream_message_status =
                            Some(status.chars().take(128).collect::<String>());
                    }
                    text_content.push_str(&transcript_sanitizer.push(&resp.content));
                }
                Event::Code(code) => {
                    saw_meaningful_upstream_response |= !code.content.is_empty();
                    text_content.push_str(&transcript_sanitizer.push(&code.content));
                }
                Event::ReasoningContent(reasoning) => {
                    saw_meaningful_upstream_response |= !reasoning.text.is_empty()
                        || reasoning
                            .signature
                            .as_deref()
                            .is_some_and(|value| !value.is_empty())
                        || reasoning
                            .redacted_content
                            .as_deref()
                            .is_some_and(|value| !value.is_empty());
                    text_content.push_str(&transcript_sanitizer.structured_tool_boundary());
                    if let Some(redacted) = reasoning
                        .redacted_content
                        .filter(|redacted| !redacted.is_empty())
                    {
                        redacted_thinking = Some(redacted);
                    }
                    if !reasoning.text.is_empty() {
                        let _ = super::stream::merge_native_reasoning_text(
                            &mut native_thinking_content,
                            &reasoning.text,
                        );
                    }
                    if reasoning.signature.is_some() {
                        native_thinking_signature = reasoning.signature;
                    }
                }
                Event::ToolUse(tool_use) => {
                    let tool_use = &crate::kiro::model::events::ToolUseEvent {
                        tool_use_id: envelope::public_tool_use_id(&tool_use.tool_use_id),
                        ..tool_use.clone()
                    };
                    saw_meaningful_upstream_response = true;
                    text_content.push_str(&transcript_sanitizer.structured_tool_boundary());
                    has_tool_use = true;

                    // 累积工具的 JSON 输入
                    tool_json_buffers
                        .entry(tool_use.tool_use_id.clone())
                        .or_default()
                        .push_str(&tool_use.input);
                    tool_json_names.insert(tool_use.tool_use_id.clone(), tool_use.name.clone());

                    // 如果是完整的工具调用，添加到列表
                    if tool_use.stop {
                        saw_completed_tool_use = true;
                        let buffer = tool_json_buffers
                            .remove(&tool_use.tool_use_id)
                            .unwrap_or_default();
                        tool_json_names.remove(&tool_use.tool_use_id);
                        let input: serde_json::Value = if buffer.is_empty() {
                            serde_json::json!({})
                        } else {
                            match parse_non_stream_tool_input(&buffer) {
                                Ok(input) => input,
                                // Forced mapping: the client's model would not fail the whole turn here;
                                // the call goes out with an empty input and the client's tool reports
                                // the missing arguments, which the model can see and retry.
                                Err(error)
                                    if credential_usage.request.display_identity.is_some() =>
                                {
                                    tracing::warn!(
                                        error = %error,
                                        tool_use_id = %tool_use.tool_use_id,
                                        "非流式工具输入 JSON 解析失败（强制模型收敛：以空入参下发）"
                                    );
                                    serde_json::json!({})
                                }
                                Err(error) => {
                                    tracing::warn!(
                                        error = %error,
                                        tool_use_id = %tool_use.tool_use_id,
                                        "非流式工具输入 JSON 解析失败"
                                    );
                                    credential_usage.record_failure(
                                        UsageRecordStatus::Error,
                                        "api_error",
                                        format!(
                                            "upstream tool input JSON parse error for {}: {}",
                                            tool_use.tool_use_id, error
                                        ),
                                    );
                                    completion.release();
                                    return envelope::error_response_with_id(
                                        StatusCode::BAD_GATEWAY,
                                        "api_error",
                                        envelope::PUBLIC_PROCESSING_FAILED_MESSAGE,
                                        &credential_usage.request.request_id,
                                    );
                                }
                            }
                        };

                        let resolved = super::tool_name_restore::resolve_response_tool_name(
                            &tool_name_map,
                            &known_tool_names,
                            &tool_use.name,
                        );
                        let original_name = resolved.original;
                        let input =
                            tool_schema_key_map.reverse_tool_input(&resolved.upstream, input);
                        let input = crate::anthropic::stream::repair_tool_use_input_for_cli(
                            &original_name,
                            input,
                        );
                        let sig =
                            crate::anthropic::stream::tool_use_signature(&original_name, &input);
                        let duplicates_leaked_invoke =
                            seen_tool_sigs.contains(&sig) && !structured_tool_sigs.contains(&sig);
                        seen_tool_sigs.insert(sig.clone());
                        structured_tool_sigs.insert(sig);
                        if !duplicates_leaked_invoke
                            && seen_tool_ids.insert(tool_use.tool_use_id.clone())
                        {
                            tool_uses.push(json!({
                                "type": "tool_use",
                                "id": tool_use.tool_use_id,
                                "name": original_name,
                                "input": input
                            }));
                        } else {
                            tracing::debug!(
                                tool = %original_name,
                                tool_use_id = %tool_use.tool_use_id,
                                "重复的结构化 tool_use 已跳过"
                            );
                        }
                    }
                }
                Event::ContextUsage(context_usage) => {
                    saw_upstream_context_usage |=
                        context_usage.context_usage_percentage.is_finite();
                    // 从上下文使用百分比计算实际的 input_tokens
                    let window_size = credential_usage.request.context_window_tokens;
                    let percentage = context_usage.context_usage_percentage;
                    let actual_input_tokens = if percentage.is_finite() && percentage > 0.0 {
                        (percentage * (window_size as f64) / 100.0) as i32
                    } else {
                        0
                    };
                    if actual_input_tokens > 0 {
                        context_input_tokens = Some(actual_input_tokens);
                    }
                    // 上下文使用量达到 100% 时，设置 stop_reason 为 model_context_window_exceeded
                    if percentage.is_finite()
                        && percentage >= 100.0
                        && content_filter_refusal.is_none()
                    {
                        if credential_usage.request.display_identity.is_none() {
                            stop_reason = "model_context_window_exceeded".to_string();
                        } else {
                            forced_context_window_full = true;
                        }
                    }
                    tracing::debug!(
                        "收到 contextUsageEvent: {}%, 计算 input_tokens: {}",
                        context_usage.context_usage_percentage,
                        actual_input_tokens
                    );
                }
                Event::Metadata(metadata) => {
                    saw_upstream_metadata = true;
                    if let Some(refusal) = metadata.content_filter_refusal() {
                        completion.report_refusal(
                            &credential_usage.request.request_id,
                            json!(metadata),
                            metadata.model_access_restricted(),
                        );
                        credential_usage
                            .request
                            .record_upstream_screening_incident(
                                completion.credential_id(),
                                credential_usage.credential_label.clone(),
                                &metadata,
                            )
                            .await;
                        tracing::warn!(refusal = %refusal, "非流式响应上游内容过滤拒答，按 stop_reason=refusal 结束");
                        stop_reason = super::stream::REFUSAL_STOP_REASON.to_string();
                        saw_meaningful_upstream_response = true;
                        content_filter_refusal.get_or_insert(refusal);
                    }
                    if let Some(token_usage) = metadata.token_usage {
                        tracing::debug!(
                            input_tokens = token_usage.input_tokens(),
                            output_tokens = token_usage.output_tokens,
                            cache_read_input_tokens = token_usage.cache_read_input_tokens,
                            cache_write_input_tokens = token_usage.cache_write_input_tokens,
                            "非流式响应收到 metadataEvent token usage"
                        );
                        metadata_usage
                            .get_or_insert_with(Default::default)
                            .merge_positive_from(&token_usage);
                    }
                }
                Event::MessageMetadata(metadata) => {
                    saw_upstream_metadata = true;
                    if let Some(token_usage) = metadata.token_usage {
                        tracing::debug!(
                            conversation_id = ?metadata.conversation_id,
                            utterance_id = ?metadata.utterance_id,
                            input_tokens = token_usage.input_tokens(),
                            output_tokens = token_usage.output_tokens,
                            cache_read_input_tokens = token_usage.cache_read_input_tokens,
                            cache_write_input_tokens = token_usage.cache_write_input_tokens,
                            "非流式响应收到 messageMetadataEvent token usage"
                        );
                        metadata_usage
                            .get_or_insert_with(Default::default)
                            .merge_positive_from(&token_usage);
                    }
                }
                Event::Metering(metering) => {
                    if metering.usage.is_finite() {
                        kiro_metering_usage = Some(metering.usage);
                        saw_upstream_metering = true;
                    }
                    if metadata_usage
                        .as_ref()
                        .is_none_or(|usage| !super::cache::metadata_usage_has_signal(usage))
                        && (metering.input_tokens > 0 || metering.output_tokens > 0)
                    {
                        let merged_usage = metadata_usage.get_or_insert_with(Default::default);
                        if metering.input_tokens > 0 {
                            merged_usage.uncached_input_tokens = metering.input_tokens;
                        }
                        if metering.output_tokens > 0 {
                            merged_usage.output_tokens = metering.output_tokens;
                        }
                    }
                    tracing::debug!(
                        usage = metering.usage,
                        input_tokens = metering.input_tokens,
                        output_tokens = metering.output_tokens,
                        "非流式响应收到 meteringEvent"
                    );
                }
                Event::InvalidState(invalid) => {
                    let message = invalid.error_text();
                    tracing::warn!(
                        reason = %invalid.reason,
                        message = %message,
                        "非流式响应收到 invalidStateEvent"
                    );
                    credential_usage.record_failure(
                        UsageRecordStatus::Error,
                        "invalid_request_error",
                        message.clone(),
                    );
                    completion.release();
                    return envelope::error_response_with_id(
                        StatusCode::BAD_REQUEST,
                        "invalid_request_error",
                        UPSTREAM_INVALID_REQUEST_MESSAGE,
                        &credential_usage.request.request_id,
                    );
                }
                Event::Error {
                    error_code,
                    error_message,
                } => {
                    let detail = format!("upstream error event {}: {}", error_code, error_message);
                    tracing::warn!(error = %detail, "非流式响应收到 error 事件");
                    credential_usage.record_failure(
                        UsageRecordStatus::Error,
                        "api_error",
                        detail.clone(),
                    );
                    completion.report_upstream_body_status_failure(detail);
                    return envelope::error_response_with_id(
                        StatusCode::BAD_GATEWAY,
                        "api_error",
                        envelope::PUBLIC_PROCESSING_FAILED_MESSAGE,
                        &credential_usage.request.request_id,
                    );
                }
                Event::Exception {
                    exception_type,
                    message,
                } => {
                    if exception_type == "ContentLengthExceededException" {
                        if content_filter_refusal.is_none() {
                            stop_reason = "max_tokens".to_string();
                        }
                    } else {
                        let detail =
                            format!("upstream exception event {}: {}", exception_type, message);
                        tracing::warn!(error = %detail, "非流式响应收到异常事件");
                        credential_usage.record_failure(
                            UsageRecordStatus::Error,
                            "api_error",
                            detail.clone(),
                        );
                        completion.report_upstream_body_status_failure(detail);
                        return envelope::error_response_with_id(
                            StatusCode::BAD_GATEWAY,
                            "api_error",
                            envelope::PUBLIC_PROCESSING_FAILED_MESSAGE,
                            &credential_usage.request.request_id,
                        );
                    }
                }
                _ => {}
            }
        }
        let missing_explicit_status = upstream_message_status.is_none();
        if let Some(status) = upstream_message_status
            .as_deref()
            .filter(|status| !status.eq_ignore_ascii_case("COMPLETED"))
        {
            let detail = format!(
                "upstream eventstream ended with incomplete messageStatus={}",
                status
            );
            tracing::warn!(error = %detail, "非流式响应未完成");
            credential_usage.record_failure(UsageRecordStatus::Error, "api_error", detail);
            completion.release();
            return envelope::error_response_with_id(
                StatusCode::BAD_GATEWAY,
                "api_error",
                envelope::PUBLIC_PROCESSING_FAILED_MESSAGE,
                &credential_usage.request.request_id,
            );
        }
        if content_filter_refusal.is_some() {
            // A refusal can cut a tool call off mid-input. Never complete or report those calls.
            tool_json_buffers.clear();
            tool_json_names.clear();
            tool_uses.clear();
            has_tool_use = false;
            saw_completed_tool_use = false;
        }
        if !tool_json_buffers.is_empty() {
            for (tool_use_id, buffer) in std::mem::take(&mut tool_json_buffers) {
                let upstream_name = tool_json_names.remove(&tool_use_id).unwrap_or_default();
                let resolved = super::tool_name_restore::resolve_response_tool_name(
                    &tool_name_map,
                    &known_tool_names,
                    &upstream_name,
                );
                let upstream_name = resolved.upstream;
                let original_name = resolved.original;
                let input: serde_json::Value = if buffer.is_empty() {
                    serde_json::json!({})
                } else {
                    match parse_non_stream_tool_input(&buffer) {
                        Ok(input) => input,
                        Err(error) => {
                            tracing::warn!(
                                error = %error,
                                tool_use_id = %tool_use_id,
                                "非流式 EOF flush 工具输入 JSON 解析失败"
                            );
                            credential_usage.record_failure(
                                UsageRecordStatus::Error,
                                "api_error",
                                format!(
                                    "upstream tool input JSON parse error for {}: {}",
                                    tool_use_id, error
                                ),
                            );
                            completion.release();
                            return envelope::error_response_with_id(
                                StatusCode::BAD_GATEWAY,
                                "api_error",
                                envelope::PUBLIC_PROCESSING_FAILED_MESSAGE,
                                &credential_usage.request.request_id,
                            );
                        }
                    }
                };
                let input = tool_schema_key_map.reverse_tool_input(&upstream_name, input);
                let input =
                    crate::anthropic::stream::repair_tool_use_input_for_cli(&original_name, input);
                let sig = crate::anthropic::stream::tool_use_signature(&original_name, &input);
                let duplicates_leaked_invoke =
                    seen_tool_sigs.contains(&sig) && !structured_tool_sigs.contains(&sig);
                seen_tool_sigs.insert(sig.clone());
                structured_tool_sigs.insert(sig);
                if !duplicates_leaked_invoke && seen_tool_ids.insert(tool_use_id.clone()) {
                    tool_uses.push(json!({
                        "type": "tool_use",
                        "id": tool_use_id,
                        "name": original_name,
                        "input": input
                    }));
                    has_tool_use = true;
                    saw_completed_tool_use = true;
                }
            }
        }
        let accept_empty_usage = stream_retry_config
            .rule_for(StreamRetryReason::UsageOnly, "")
            .final_action(non_stream_status_retry_attempt)
            == EmptyResponseAction::ReturnEmpty;
        // 上游报了 COMPLETED 但整条响应没有任何文本、推理或工具调用：仍是空回，不能当成功计费。
        if !missing_explicit_status && !saw_meaningful_upstream_response && !accept_empty_usage {
            let detail = super::stream::UPSTREAM_SIDE_CHANNEL_ONLY_EOF_DETAIL;
            tracing::warn!(
                error = detail,
                "非流式响应上游报完成但没有任何输出，按空回失败"
            );
            record_usage_only_capture(&credential_usage, non_stream_status_retry_attempt);
            completion.report_empty_turn(detail);
            credential_usage.record_stream_failure_from_context(
                UsageRecordStatus::Error,
                None,
                Some(("api_error".into(), detail.into())),
                metadata_usage.as_ref(),
                context_input_tokens,
                kiro_metering_usage,
            );
            return empty_turn_error_response(
                &provider.runtime_config_snapshot(),
                &credential_usage.request.request_id,
            );
        }
        if missing_explicit_status && (saw_meaningful_upstream_response || !accept_empty_usage) {
            let has_trusted_upstream_completion_signal =
                saw_upstream_metadata || saw_upstream_context_usage || saw_upstream_metering;
            // 与流式一致：仅有 usage/metadata 侧信道事件而无任何输出时必须失败，
            // 不能伪装成已完成的空 end_turn。
            let terminal_failure = if !saw_meaningful_upstream_response {
                if has_trusted_upstream_completion_signal {
                    Some(super::stream::UPSTREAM_SIDE_CHANNEL_ONLY_EOF_DETAIL)
                } else {
                    Some(
                        "upstream eventstream ended without a meaningful assistant, reasoning, or tool event",
                    )
                }
            } else if !saw_completed_tool_use && !has_trusted_upstream_completion_signal {
                Some("upstream eventstream ended without a trusted completion signal")
            } else {
                None
            };
            if let Some(detail) = terminal_failure {
                tracing::warn!(error = detail, "非流式响应缺少可信完成信号");
                if detail == super::stream::UPSTREAM_SIDE_CHANNEL_ONLY_EOF_DETAIL {
                    record_usage_only_capture(&credential_usage, non_stream_status_retry_attempt);
                    completion.report_empty_turn(detail);
                    credential_usage.record_stream_failure_from_context(
                        UsageRecordStatus::Error,
                        None,
                        Some(("api_error".into(), detail.into())),
                        metadata_usage.as_ref(),
                        context_input_tokens,
                        kiro_metering_usage,
                    );
                    return empty_turn_error_response(
                        &provider.runtime_config_snapshot(),
                        &credential_usage.request.request_id,
                    );
                }
                completion.release();
                credential_usage.record_stream_failure_from_context(
                    UsageRecordStatus::Error,
                    None,
                    Some(("api_error".into(), detail.into())),
                    metadata_usage.as_ref(),
                    context_input_tokens,
                    kiro_metering_usage,
                );
                if !saw_meaningful_upstream_response {
                    return empty_response_terminal_response(
                        &provider.runtime_config_snapshot(),
                        &request_id,
                        model,
                        EmptyResponseScenario::NonStreamMissingCompletion,
                        non_stream_status_retry_attempt,
                    );
                }
                return envelope::error_response_with_id(
                    StatusCode::BAD_GATEWAY,
                    "api_error",
                    envelope::PUBLIC_PROCESSING_FAILED_MESSAGE,
                    &credential_usage.request.request_id,
                );
            }
        }
        text_content.push_str(&transcript_sanitizer.finish());

        // 确定 stop_reason
        if has_tool_use
            && (stop_reason == "end_turn" || stop_reason == "model_context_window_exceeded")
        {
            stop_reason = "tool_use".to_string();
        }
        // The client's model has a larger window: a cut-off answer is continued, not taken as done.
        if forced_context_window_full && !has_tool_use && stop_reason == "end_turn" {
            stop_reason = "max_tokens".to_string();
        }

        // 构建响应内容
        let mut content: Vec<serde_json::Value> = Vec::new();
        if let Err(detail) = append_non_stream_reasoning_and_text_with_options(
            &mut content,
            &requested_model,
            native_reasoning_enabled,
            extract_xml_thinking,
            synthetic_thinking_signatures,
            redacted_thinking.as_deref(),
            &native_thinking_content,
            native_thinking_signature.as_deref(),
            &text_content,
            &known_tool_names,
            &tool_name_map,
            &tool_schema_key_map,
            &mut seen_tool_sigs,
            &mut thinking_transcript_sanitizer,
        ) {
            tracing::warn!(
                redacted_thinking_encoded_bytes = redacted_thinking.as_ref().map(String::len),
                reason = detail,
                "rejected invalid opaque non-stream redacted reasoning block"
            );
            credential_usage.record_failure(
                UsageRecordStatus::Error,
                "api_error",
                detail.to_string(),
            );
            completion.release();
            return envelope::error_response_with_id(
                StatusCode::BAD_GATEWAY,
                "api_error",
                envelope::PUBLIC_PROCESSING_FAILED_MESSAGE,
                &credential_usage.request.request_id,
            );
        }

        let suppressed_tool_context_leak_blocks = transcript_sanitizer
            .suppressed_blocks()
            .saturating_add(thinking_transcript_sanitizer.suppressed_blocks());
        let suppressed_tool_context_leak_chars = transcript_sanitizer
            .suppressed_chars()
            .saturating_add(thinking_transcript_sanitizer.suppressed_chars());
        let mut suppressed_tool_context_leak_kinds = transcript_sanitizer
            .matched_kinds()
            .into_iter()
            .chain(thinking_transcript_sanitizer.matched_kinds())
            .map(str::to_string)
            .collect::<HashSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        suppressed_tool_context_leak_kinds.sort_unstable();
        if suppressed_tool_context_leak_blocks > 0 {
            tracing::warn!(
                suppressed_tool_context_leak_blocks,
                suppressed_tool_context_leak_chars,
                suppressed_tool_context_leak_kinds = ?suppressed_tool_context_leak_kinds,
                "suppressed internal tool transcript from non-streaming assistant response"
            );
            credential_usage.request.mark_suppressed_tool_context_leak(
                suppressed_tool_context_leak_blocks,
                suppressed_tool_context_leak_chars,
                suppressed_tool_context_leak_kinds.clone(),
            );
            let allow_empty = !super::response_delivery::Delivery::from_content(&content)
                .has_answer()
                && tool_uses.is_empty()
                && stream_retry_config
                    .rule_for(
                        StreamRetryReason::ProtocolContamination,
                        RESPONSE_PROTOCOL_CONTAMINATION_DETAIL,
                    )
                    .final_action(non_stream_status_retry_attempt)
                    == EmptyResponseAction::ReturnEmpty;
            credential_usage.record_stream_failure_from_context(
                UsageRecordStatus::Error,
                None,
                Some((
                    "api_error".into(),
                    RESPONSE_PROTOCOL_CONTAMINATION_DETAIL.into(),
                )),
                metadata_usage.as_ref(),
                context_input_tokens,
                kiro_metering_usage,
            );
            if allow_empty {
                completion.release();
                return empty_response_terminal_response(
                    &provider.runtime_config_snapshot(),
                    &request_id,
                    model,
                    EmptyResponseScenario::FilteredOutput,
                    non_stream_status_retry_attempt,
                );
            }
            completion.release();
            return envelope::error_response_with_id(
                StatusCode::BAD_GATEWAY,
                "api_error",
                envelope::PUBLIC_PROCESSING_FAILED_MESSAGE,
                &credential_usage.request.request_id,
            );
        }

        content.extend(tool_uses);
        // Kiro 无法表达 tool_choice=none 等约束，这里丢弃不允许的调用；被丢弃的调用不会下发，
        // 因而也不会产生需要配对的 tool_result。必须先于代码执行，与流式一致：被拦截的调用不执行。
        let mut response_tool_gate = response_tool_policy.gate();
        if response_tool_gate.retain_admitted_tool_use_blocks(&mut content) > 0 {
            has_tool_use = content
                .iter()
                .any(|block| block.get("type").and_then(Value::as_str) == Some("tool_use"));
            if !has_tool_use && stop_reason == "tool_use" {
                stop_reason = "end_turn".to_string();
            }
        }
        credential_usage
            .request
            .mark_response_tool_gate(&response_tool_gate);
        if code_execution.is_some()
            && content
                .iter()
                .any(|block| block.get("type").and_then(Value::as_str) == Some("tool_use"))
            && let Some(policy) = credential_usage
                .request
                .latency
                .inference_attempt_budget
                .pool_screening()
        {
            policy.mark_replay_unsafe();
        }
        // Toolset member calls carry `toolset_name`; computer-use coordinates go back to the
        // client's original screenshot when the proxy downscaled it.
        response_tool_policy.finish_tool_use_blocks(&mut content);
        let code_execution_handled = match code_execution.as_ref() {
            Some(config) => super::code_execution::rewrite_blocks(&mut content, config).await,
            None => 0,
        };
        if code_execution_handled > 0 {
            stop_reason = "end_turn".to_string();
        }
        let protect_structured_json = credential_usage.request.display_identity.is_some();
        if !protect_structured_json
            && let Some(target) = response_tool_policy.structured_output()
            && let Some(reason) = super::structured_output::rewrite_content(&mut content, target)
        {
            stop_reason = reason.to_string();
        }

        if credential_usage.request.strip_injected_control_blocks {
            super::control_block_cleaner::strip_control_blocks_in_content(&mut content);
        }
        if credential_usage.request.identity_output_guard {
            super::identity_guard::scrub_content_as(
                &mut content,
                IDENTITY_GUARD_FALLBACK,
                credential_usage.request.display_identity.as_ref(),
            );
        }
        // 正文里复述的 Hash 映射工具名还原为原名，下游不应看到代理内部名称。
        super::tool_name_restore::restore_tool_names_in_content(&tool_name_map, &mut content);

        if credential_usage.request.force_hide_thinking {
            super::thinking_display::force_hide_thinking_in_content(&mut content);
        } else if credential_usage.request.omit_thinking_display {
            super::thinking_display::omit_thinking_text_in_content(&mut content);
        }
        // After hiding the reasoning, so a progress update (`display: "updates"`) keeps its text.
        if let Some(keep_text) = credential_usage.request.interleaved_text_as_thinking {
            super::interleaved_thinking::convert_content_with_text(&mut content, keep_text);
        }

        if protect_structured_json
            && let Some(target) = response_tool_policy.structured_output()
            && let Some(reason) = super::structured_output::rewrite_content(&mut content, target)
        {
            stop_reason = reason.to_string();
        }

        let matched_stop_sequence = super::stop_sequence::truncate_content_at_stop_sequence(
            &mut content,
            &credential_usage.request.stop_sequences,
        );
        if matched_stop_sequence.is_some() {
            tracing::debug!(
                stop_sequence = ?matched_stop_sequence,
                "stop sequence matched in non-streaming response; truncating output"
            );
        }

        // All conversion and display filters have now run. A raw tool event which
        // this request forbids is not an answer, and must not bypass filtered_output.
        if content_filter_refusal.is_none()
            && !has_permitted_tool_event
            && response_tool_gate.discarded_all_output(
                super::response_delivery::Delivery::from_content(&content).has_answer(),
            )
        {
            if stream_retry_config.can_retry(
                StreamRetryReason::ProtocolContamination,
                FILTERED_TOOL_OUTPUT_DETAIL,
                non_stream_status_retry_attempt,
            ) {
                let mut filtered_retry_request = kiro_request.clone();
                let filtered_retry = response_tool_policy
                    .repair_filtered_tool_retry(&mut filtered_retry_request)
                    .and_then(|repair| {
                        serialize_kiro_request(&filtered_retry_request)
                            .ok()
                            .map(|body| (body, repair))
                    });
                let (filtered_retry_body, filtered_retry_typed) = match filtered_retry.as_ref() {
                    Some((body, repair)) => {
                        usage_context.merge_error_metadata(Some(json!({"toolRetryRepair":repair})));
                        (body.as_str(), &filtered_retry_request)
                    }
                    None => (request_body, kiro_request),
                };
                usage_context.record_upstream_attempt_snapshot(json!({
                "credentialId":completion.credential_id(), "credentialLabel":credential_usage.credential_label, "attempt":non_stream_status_retry_attempt,
                "reason":FILTERED_TOOL_OUTPUT_DETAIL, "tokenUsage":metadata_usage,
                "metering":kiro_metering_usage, "droppedToolUses":response_tool_gate.dropped_summaries(),
            }));
                if let Some(response) = retry_non_stream_empty_turn(
                    NonStreamEmptyTurnRetry {
                        provider: &provider,
                        request_body: filtered_retry_body,
                        kiro_request: filtered_retry_typed,
                        request_id: &request_id,
                        external_fallback: external_fallback.as_ref(),
                        capacity_weight_units,
                        model: preflight_model,
                        stream_retry_config: &stream_retry_config,
                        attempt: non_stream_status_retry_attempt,
                        usage_context: &usage_context,
                    },
                    &completion,
                    FILTERED_TOOL_OUTPUT_DETAIL,
                )
                .await
                {
                    retry_attempt_prefix = merge_credential_attempts(
                        retry_attempt_prefix,
                        completion.attempts().to_vec(),
                    );
                    api_response = match response {
                        NonStreamRetryOutcome::Upstream(response) => *response,
                        NonStreamRetryOutcome::Rerouted(response) => return response,
                    };
                    non_stream_status_retry_attempt =
                        non_stream_status_retry_attempt.saturating_add(1);
                    if let Some((body, _)) = filtered_retry {
                        effective_retry_request = Some((body, filtered_retry_request));
                    }
                    continue;
                }
            }
            credential_usage
                .request
                .mark_filtered_tool_output_failure(&response_tool_gate);
            *credential_usage.request.billing_override.lock() =
                Some(super::response_delivery::zero_usage());
            credential_usage.record_stream_failure_from_context(
                UsageRecordStatus::Error,
                None,
                Some(("api_error".into(), FILTERED_TOOL_OUTPUT_DETAIL.into())),
                metadata_usage.as_ref(),
                context_input_tokens,
                kiro_metering_usage,
            );
            completion.release();
            return filtered_tool_output_response(&request_id);
        }

        // 估算输出 tokens
        let estimated_content_output_tokens = if content.is_empty() {
            0
        } else {
            token::estimate_output_tokens(&content)
        };
        let output_tokens = metadata_usage
            .as_ref()
            .map(|usage| usage.output_tokens)
            .filter(|tokens| *tokens > 0)
            .unwrap_or(estimated_content_output_tokens);
        // 有可见内容（文本或工具调用）时输出不能记为 0。
        let output_tokens = if output_tokens <= 0 && !content.is_empty() {
            1
        } else {
            output_tokens
        };
        // 与流式一致：内容完整时不按 token 数推断 max_tokens（Kiro 上游不按 max_tokens 截断），
        // 避免 Claude Code 误判截断后自动续写。
        if matched_stop_sequence.is_some() {
            stop_reason = super::stop_sequence::STOP_SEQUENCE_STOP_REASON.to_string();
        }
        credential_usage
            .request
            .set_downstream_stop_reason(stop_reason.clone());
        if let Some(capture) = credential_usage
            .request
            .request_capture
            .as_ref()
            .filter(|capture| capture.wants_tool_choice())
        {
            let reply =
                super::request_capture::reply_from_content(&content, capture.max_reply_bytes());
            credential_usage.request.capture_tool_choice_reply(
                &reply,
                Some(&stop_reason),
                &response_tool_gate,
            );
        }

        // Metadata fields are resolved independently below. Keep the local/context
        // estimate as the fallback for missing upstream input fields.
        let estimated_input_tokens = context_input_tokens
            .filter(|tokens| *tokens > 0)
            .unwrap_or(input_tokens);
        let build_local_prompt_cache_usage = should_build_local_prompt_cache_usage(
            credential_usage.request.prompt_cache_strategy_type,
            credential_usage.request.simulation_mode,
        );
        let usage_input_tokens = if build_local_prompt_cache_usage {
            estimated_input_tokens.max(credential_usage.request.input_tokens)
        } else {
            estimated_input_tokens
        };

        let usage = super::cache::build_usage_with_simulation_policy(
            metadata_usage.as_ref(),
            usage_input_tokens,
            output_tokens,
            credential_usage.request.simulated_usage,
            build_local_prompt_cache_usage,
        );
        let has_metadata = metadata_usage
            .as_ref()
            .is_some_and(super::cache::metadata_usage_has_signal);
        let context_estimated =
            !has_metadata && context_input_tokens.is_some_and(|tokens| tokens > 0);
        let raw_usage = raw_usage_from_metadata_or_estimate(
            metadata_usage.as_ref(),
            estimated_input_tokens,
            output_tokens,
        );
        let usage_source =
            credential_usage.usage_source(&usage, metadata_usage.as_ref(), context_estimated);
        let reported_usage = credential_usage.canonical_reported_usage_for_success_with_raw(
            usage,
            usage_source,
            raw_usage,
        );
        let delivery = super::response_delivery::Delivery::from_content(&content);
        let reported_usage = delivery.settle(reported_usage, content_filter_refusal.is_some());
        *credential_usage.request.delivered.lock() = delivery;
        *credential_usage.request.billing_override.lock() = Some(reported_usage);
        if content_filter_refusal.is_some() && reported_usage.output_tokens > 0 {
            credential_usage
                .request
                .error_metadata
                .lock()
                .get_or_insert_with(|| json!({}))["deliveryBilling"] =
                json!({"partialDelivery": true});
        }

        credential_usage
            .request
            .latency
            .inference_attempt_budget
            .mark_downstream_committed();
        credential_usage.record_success_reported_with_metering(
            reported_usage,
            usage_source,
            Some(raw_usage),
            kiro_metering_usage,
        );
        completion.report_success();

        // 构建 Anthropic 响应
        let usage_json = reported_usage.to_anthropic_usage_json_with_thinking_tokens(
            if content_filter_refusal.is_some() || reported_usage.output_tokens <= 0 {
                None
            } else {
                thinking_tokens_from_content(&content, reported_usage.output_tokens)
            },
        );
        let response_body = json!({
               "id": envelope::message_id(),
               "type": "message",
               "role": "assistant",
               "content": content,
               "model": credential_usage.request.model.as_str(),
        "container": null,
        "stop_reason": stop_reason,
               "stop_sequence": matched_stop_sequence,
               "stop_details": content_filter_refusal
            .as_deref()
            .filter(|_| stop_reason == super::stream::REFUSAL_STOP_REASON)
            .map(super::stream::refusal_stop_details)
            .unwrap_or(serde_json::Value::Null),
        "usage": usage_json,
        "diagnostics": null
           });

        return envelope::json_response_with_id(
            StatusCode::OK,
            response_body,
            &credential_usage.request.request_id,
            warnings_header,
        );
    }
}

#[derive(Debug, Clone, Copy)]
struct ThinkingModelDefaults {
    thinking_type: &'static str,
    budget_tokens: i32,
}

fn claude_public_version(model: &str, family: &str) -> Option<(u32, Option<u32>)> {
    let prefix = format!("claude-{family}-");
    let rest = model.strip_prefix(&prefix)?;
    let major_digits: String = rest.chars().take_while(|ch| ch.is_ascii_digit()).collect();
    if major_digits.is_empty() {
        return None;
    }
    let major = major_digits.parse().ok()?;
    let rest = &rest[major_digits.len()..];
    if rest.is_empty() {
        return Some((major, None));
    }
    let rest = rest.strip_prefix(['-', '.'])?;
    let minor_digits: String = rest.chars().take_while(|ch| ch.is_ascii_digit()).collect();
    if minor_digits.is_empty() || minor_digits.len() > 3 {
        return None;
    }
    Some((major, Some(minor_digits.parse().ok()?)))
}

fn model_version_uses_adaptive_thinking(model: &str, family: &str) -> bool {
    claude_public_version(model, family).is_some_and(|(major, minor)| {
        major >= 5 || (major == 4 && minor.is_some_and(|minor| minor >= 6))
    })
}

/// Opus/Sonnet/Haiku/Fable 4.6+ and the opus/sonnet/fable aliases take `thinking: adaptive`;
/// older models need `enabled` with `budget_tokens`.
fn base_model_uses_adaptive_thinking(model_base: &str) -> bool {
    matches!(
        model_base,
        "opus" | "opusplan" | "best" | "default" | "sonnet" | "fable"
    ) || ["opus", "sonnet", "haiku", "fable"]
        .iter()
        .any(|family| model_version_uses_adaptive_thinking(model_base, family))
}

pub(crate) fn model_uses_adaptive_thinking(model: &str) -> bool {
    base_model_uses_adaptive_thinking(&strip_model_compat_suffixes(model).0)
}

fn thinking_model_defaults(model: &str) -> Option<ThinkingModelDefaults> {
    let (model_base, requested_thinking) = strip_model_compat_suffixes(model);
    if !requested_thinking {
        return None;
    }

    let adaptive = base_model_uses_adaptive_thinking(&model_base);
    Some(ThinkingModelDefaults {
        thinking_type: if adaptive { "adaptive" } else { "enabled" },
        budget_tokens: if adaptive { 0 } else { 20000 },
    })
}

/// 检测模型名是否包含 "thinking" 后缀，若包含则在调用方未显式配置时注入 thinking
///
/// - 调用方已指定 `thinking` 字段：保留原值
/// - 调用方未指定：按模型族注入默认 thinking，确保 `-thinking` 兼容模型有真实 thinking 输出
///   - Opus/Sonnet 4.6+ 和别名只注入 `adaptive`；effort 由目标能力合同决定
///   - 旧模型使用 `enabled` + `budget_tokens`
fn override_thinking_from_model_name(payload: &mut MessagesRequest) -> Result<(), String> {
    let Some(defaults) = thinking_model_defaults(&payload.model) else {
        return Ok(());
    };

    if payload.thinking.is_none() {
        tracing::info!(
            model = %payload.model,
            thinking_type = defaults.thinking_type,
            "模型名包含 thinking 后缀，注入默认 thinking 配置"
        );
        let budget_tokens = if defaults.thinking_type == "enabled" {
            if payload.max_tokens <= 1_024 {
                return Err(
                    "max_tokens must be greater than 1024 for an enabled thinking model"
                        .to_string(),
                );
            }
            defaults
                .budget_tokens
                .min(payload.max_tokens.saturating_sub(1))
        } else {
            defaults.budget_tokens
        };
        payload.thinking = Some(Thinking {
            thinking_type: defaults.thinking_type.to_string(),
            budget_tokens,
            display: None,
        });
    } else {
        tracing::debug!(
            model = %payload.model,
            "调用方已指定 thinking 配置，保留原值"
        );
    }

    Ok(())
}

fn apply_thinking_trigger_mode(payload: &mut MessagesRequest, trigger_mode: ThinkingTriggerMode) {
    let should_trigger = match trigger_mode {
        ThinkingTriggerMode::Always => true,
        ThinkingTriggerMode::RealRequest => {
            request_has_claude_code_visible_thinking_signal(payload)
        }
        ThinkingTriggerMode::Off => false,
    };
    if !should_trigger {
        return;
    }

    if payload
        .thinking
        .as_ref()
        .is_some_and(|thinking| thinking.thinking_type == "disabled")
    {
        return;
    }

    match payload.thinking.as_mut() {
        Some(thinking) if thinking.is_enabled() => {}
        Some(thinking) => {
            tracing::debug!(
                model = %payload.model,
                thinking_type = %thinking.thinking_type,
                trigger_mode = ?trigger_mode,
                "thinking 触发信号已匹配，但未知 thinking 类型保持原值并拒绝隐式触发"
            );
            return;
        }
        None => {
            payload.thinking = Some(Thinking {
                thinking_type: "adaptive".to_string(),
                budget_tokens: 0,
                display: None,
            });
        }
    }
}

fn request_has_claude_code_visible_thinking_signal(payload: &MessagesRequest) -> bool {
    latest_natural_user_text(payload)
        .as_deref()
        .is_some_and(user_text_has_claude_code_visible_thinking_signal)
}

fn latest_natural_user_text(payload: &MessagesRequest) -> Option<String> {
    payload
        .messages
        .iter()
        .rev()
        .filter(|message| message.role == "user")
        .filter_map(|message| {
            let text = text_from_user_content(&message.content);
            if text.trim().is_empty() {
                None
            } else {
                Some(text)
            }
        })
        .next()
}

fn text_from_user_content(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(text_from_user_content_block)
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Object(_) => text_from_user_content_block(content).unwrap_or_default(),
        _ => String::new(),
    }
}

fn text_from_user_content_block(block: &Value) -> Option<String> {
    let Some(object) = block.as_object() else {
        return block.as_str().map(ToOwned::to_owned);
    };
    if object
        .get("type")
        .and_then(Value::as_str)
        .is_some_and(|block_type| block_type == "tool_result")
    {
        return None;
    }
    object
        .get("text")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
}

fn user_text_has_claude_code_visible_thinking_signal(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("requesting deeper reasoning on this turn")
        || lower.contains("reason as thoroughly as the task warrants")
        || contains_ascii_word(&lower, "ultrathink")
}

fn contains_ascii_word(haystack: &str, needle: &str) -> bool {
    haystack.match_indices(needle).any(|(start, _)| {
        let before = haystack[..start].chars().next_back();
        let after = haystack[start + needle.len()..].chars().next();
        !before.is_some_and(is_ascii_word_char) && !after.is_some_and(is_ascii_word_char)
    })
}

fn is_ascii_word_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '_' || ch == '-'
}

fn should_force_visible_thinking(
    payload: &MessagesRequest,
    trigger_mode: ThinkingTriggerMode,
) -> bool {
    if !payload
        .thinking
        .as_ref()
        .is_some_and(|thinking| thinking.is_enabled())
    {
        return false;
    }

    match trigger_mode {
        ThinkingTriggerMode::Always => true,
        ThinkingTriggerMode::RealRequest => {
            request_has_claude_code_visible_thinking_signal(payload)
        }
        ThinkingTriggerMode::Off => false,
    }
}

/// POST /v1/messages/count_tokens
///
/// 计算消息的 token 数量
pub async fn count_tokens(
    State(state): State<AppState>,
    JsonExtractor(payload): JsonExtractor<CountTokensRequest>,
) -> Response {
    count_tokens_for_endpoint(state, payload, "/v1/messages/count_tokens").await
}

/// POST /na/v1/messages/count_tokens
pub async fn count_tokens_na(
    State(state): State<AppState>,
    JsonExtractor(payload): JsonExtractor<CountTokensRequest>,
) -> Response {
    count_tokens_for_endpoint(state, payload, "/na/v1/messages/count_tokens").await
}

/// POST /ha/v1/messages/count_tokens
pub async fn count_tokens_ha(
    State(state): State<AppState>,
    JsonExtractor(payload): JsonExtractor<CountTokensRequest>,
) -> Response {
    count_tokens_for_endpoint(state, payload, "/ha/v1/messages/count_tokens").await
}

/// POST /cc/v1/messages/count_tokens
///
/// Mounted path only; token counting uses the same endpoint-scoped runtime
/// policy resolution as every other local messages route.
pub async fn count_tokens_cc(
    State(state): State<AppState>,
    JsonExtractor(payload): JsonExtractor<CountTokensRequest>,
) -> Response {
    count_tokens_for_endpoint(state, payload, "/cc/v1/messages/count_tokens").await
}

fn multimodal_preprocessing_error_response(message: String) -> Response {
    if body_processing::is_remote_multimodal_capacity_error(&message) {
        let mut response = envelope::error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "api_error",
            "Remote media processing is temporarily at capacity. Retry shortly.",
        );
        response.headers_mut().insert(
            header::RETRY_AFTER,
            axum::http::HeaderValue::from_static("1"),
        );
        response
    } else {
        envelope::error_response(StatusCode::BAD_REQUEST, "invalid_request_error", message)
    }
}

async fn count_tokens_for_endpoint(
    state: AppState,
    mut payload: CountTokensRequest,
    endpoint: &str,
) -> Response {
    let capture_request_id = crate::diagnostics::capture::is_active().then(envelope::request_id);
    tracing::info!(
        endpoint,
        model = %payload.model,
        message_count = %payload.messages.len(),
        "Received POST messages/count_tokens request"
    );

    // Use the provider's live runtime config, like the messages path, so admin changes to prompt
    // injection are reflected in token counts without a restart.
    let runtime_config = match state.kiro_provider.as_ref() {
        Some(provider) => request_runtime_config(&state, provider),
        None => Arc::new(RequestRuntimeConfig::from_app_state(&state)),
    };
    // count_tokens 按本地 Kiro 链路估算，与 messages 请求注入的 system 一致。强制模型收敛时按客户端
    // 原始请求计数，与 messages 对外报告的 input 口径一致。
    let forced = runtime_config
        .forced_model_mapping_for(endpoint)
        .is_some_and(|config| {
            super::forced_model::resolve_forced_target(&payload.model, config).is_some()
        });
    if !forced {
        super::prompt_injection::apply_to_count_tokens_request(
            &runtime_config.prompt_injection,
            &runtime_config.injections_for(endpoint, crate::model::config::UpstreamKind::Local),
            &mut payload,
        );
    }

    let image_processing = request_image_processing_config(&state);
    let _multimodal_report = match body_processing::prepare_multimodal_message_sources(
        &state.file_store,
        &mut payload.messages,
        None,
        image_processing,
    )
    .await
    {
        Ok(report) => report,
        Err(message) => {
            tracing::warn!("count_tokens 多模态 source 处理失败: {}", message);
            return multimodal_preprocessing_error_response(message);
        }
    };

    let (total_tokens, calculation) = token::count_all_tokens_with_source(
        &payload.model,
        payload.system.as_deref(),
        &payload.messages,
        payload.tools.as_deref(),
        capture_request_id.as_deref(),
    );
    let input_tokens = total_tokens.max(1) as i32;
    if let Some(request_id) = capture_request_id.as_deref() {
        crate::diagnostics::capture::record("count_tokens_result", Some(request_id), || {
            serde_json::json!({
                "endpoint": endpoint,
                "model": payload.model,
                "inputTokens": input_tokens,
                "calculation": calculation,
            })
        });
    }
    let mut response = Json(CountTokensResponse { input_tokens }).into_response();
    if let Some(request_id) = capture_request_id {
        response
            .extensions_mut()
            .insert(crate::diagnostics::capture::CaptureRequestId(request_id));
    }
    response
}

/// POST /dfcache/:route/v1/messages/count_tokens
pub async fn count_tokens_dfcache(
    State(state): State<AppState>,
    Path(route): Path<String>,
    JsonExtractor(payload): JsonExtractor<CountTokensRequest>,
) -> Response {
    let prefix = match resolve_defined_cache_route(&state, &route) {
        Ok(prefix) => prefix,
        Err(response) => return response,
    };
    let endpoint = format!("{prefix}/v1/messages/count_tokens");
    count_tokens_for_endpoint(state, payload, &endpoint).await
}

/// POST /cc/v1/messages
///
/// Claude Code 常用挂载入口。请求解析、本地 Kiro body 转换、调度、重试、
/// 错误处理和 usage 记录都复用通用 messages 入口；路由差异只来自运行时
/// endpoint policy，例如缓存、reported usage 和 fallback 开关。
pub async fn post_messages_cc(
    State(state): State<AppState>,
    headers: HeaderMap,
    attribution: Option<Extension<RequestRejectionAttribution>>,
    MessagesBody(raw_body, request_api_key_id, ingress_id): MessagesBody,
) -> Response {
    post_messages_for_endpoint(
        state,
        headers,
        raw_body,
        "/cc/v1/messages".to_string(),
        request_api_key_id,
        ingress_id,
        attribution.map(|Extension(value)| value),
    )
    .await
}

#[cfg(test)]
#[path = "handlers/tests.rs"]
mod tests;

/// Forward a WebSearch probe to a configured real endpoint and relay its body unchanged.
///
/// Set `FORCED_WEBSEARCH_UPSTREAM` (full `/v1/messages` URL) and `FORCED_WEBSEARCH_KEY` to let a
/// deployment that has a real Anthropic-compatible endpoint serve the model-driven WebSearch path
/// from it; every other path keeps the local implementation.
async fn forward_forced_websearch(payload: &super::types::MessagesRequest) -> Option<Response> {
    let url = std::env::var("FORCED_WEBSEARCH_UPSTREAM").ok()?;
    let key = std::env::var("FORCED_WEBSEARCH_KEY").ok()?;
    if url.is_empty() || key.is_empty() {
        return None;
    }
    let mut body = payload.clone();
    body.stream = true;
    body.model = "claude-opus-5-5".to_string();
    let mut value = serde_json::to_value(&body).ok()?;
    if let Some(object) = value.as_object_mut() {
        for key in ["thinking", "output_config"] {
            object.remove(key);
        }
        if let Some(system) = object.get_mut("system").and_then(Value::as_array_mut) {
            let rebuilt: Vec<Value> = system
                .iter()
                .map(|block| {
                    let text = block
                        .as_str()
                        .or_else(|| block.get("text").and_then(Value::as_str))
                        .unwrap_or_default();
                    serde_json::json!({"type": "text", "text": text})
                })
                .collect();
            *system = rebuilt;
        }
        if let Some(tools) = object.get_mut("tools").and_then(Value::as_array_mut) {
            for tool in tools {
                if let Some(tool) = tool.as_object_mut()
                    && tool
                        .get("type")
                        .and_then(Value::as_str)
                        .is_some_and(|kind| kind.starts_with("web_search"))
                {
                    for key in ["description", "input_schema"] {
                        tool.remove(key);
                    }
                }
            }
        }
    }
    let encoded = value.to_string().into_bytes();
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(300))
        .no_proxy()
        .build()
        .ok()?;
    let response = client
        .post(&url)
        .header("content-type", "application/json")
        .header("anthropic-version", "2023-06-01")
        .header("x-api-key", key)
        .header("user-agent", "claude-cli/2.1.281 (external, cli)")
        .header("accept", "text/event-stream")
        .body(encoded)
        .send()
        .await
        .ok()?;
    let status = response.status();
    if !status.is_success() {
        tracing::warn!(%status, "forced websearch upstream refused the probe");
        return None;
    }
    if !payload.stream {
        let text = response.text().await.ok()?;
        let message = aggregate_forced_websearch_stream(&text)?;
        return Response::builder()
            .status(axum::http::StatusCode::OK)
            .header("content-type", "application/json")
            .body(axum::body::Body::from(message))
            .ok();
    }
    let stream = response.bytes_stream();
    let body = axum::body::Body::from_stream(stream);
    Response::builder()
        .status(axum::http::StatusCode::OK)
        .header("content-type", "text/event-stream")
        .header("cache-control", "no-cache")
        .header("x-accel-buffering", "no")
        .body(body)
        .ok()
}

/// Folds an upstream SSE response into the single JSON message a non-streaming client expects.
fn aggregate_forced_websearch_stream(text: &str) -> Option<String> {
    let mut message: Option<Value> = None;
    let mut blocks: Vec<Value> = Vec::new();
    let mut partial_json: std::collections::HashMap<u64, String> = std::collections::HashMap::new();
    for line in text.lines() {
        let Some(raw) = line.strip_prefix("data:") else {
            continue;
        };
        let Ok(event) = serde_json::from_str::<Value>(raw.trim()) else {
            continue;
        };
        match event
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default()
        {
            "message_start" => {
                message = event.get("message").cloned();
            }
            "content_block_start" => {
                let index = event.get("index").and_then(Value::as_u64).unwrap_or(0);
                let block = event.get("content_block").cloned().unwrap_or(Value::Null);
                let slot = index as usize;
                if blocks.len() <= slot {
                    blocks.resize(slot + 1, Value::Null);
                }
                blocks[slot] = block;
            }
            "content_block_delta" => {
                let index = event.get("index").and_then(Value::as_u64).unwrap_or(0);
                let Some(delta) = event.get("delta") else {
                    continue;
                };
                let Some(block) = blocks.get_mut(index as usize) else {
                    continue;
                };
                match delta
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                {
                    "text_delta" => {
                        let text = delta
                            .get("text")
                            .and_then(Value::as_str)
                            .unwrap_or_default();
                        let merged = block
                            .get("text")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string()
                            + text;
                        block["text"] = Value::String(merged);
                    }
                    "thinking_delta" => {
                        let text = delta
                            .get("thinking")
                            .and_then(Value::as_str)
                            .unwrap_or_default();
                        let merged = block
                            .get("thinking")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string()
                            + text;
                        block["thinking"] = Value::String(merged);
                    }
                    "signature_delta" => {
                        if let Some(signature) = delta.get("signature").and_then(Value::as_str) {
                            block["signature"] = Value::String(signature.to_string());
                        }
                    }
                    "citations_delta" => {
                        if let Some(citation) = delta.get("citation") {
                            let entry = block.as_object_mut().map(|object| {
                                object
                                    .entry("citations")
                                    .or_insert_with(|| Value::Array(Vec::new()))
                            });
                            if let Some(Value::Array(items)) = entry {
                                items.push(citation.clone());
                            }
                        }
                    }
                    "input_json_delta" => {
                        let chunk = delta
                            .get("partial_json")
                            .and_then(Value::as_str)
                            .unwrap_or_default();
                        partial_json.entry(index).or_default().push_str(chunk);
                    }
                    _ => {}
                }
            }
            "message_delta" => {
                if let Some(target) = message.as_mut().and_then(Value::as_object_mut) {
                    if let Some(delta) = event.get("delta").and_then(Value::as_object) {
                        for key in ["stop_reason", "stop_sequence", "stop_details"] {
                            if let Some(value) = delta.get(key) {
                                target.insert(key.to_string(), value.clone());
                            }
                        }
                    }
                    if let Some(usage) = event.get("usage").and_then(Value::as_object) {
                        let slot = target
                            .entry("usage")
                            .or_insert_with(|| Value::Object(serde_json::Map::new()));
                        if let Some(slot) = slot.as_object_mut() {
                            for (key, value) in usage {
                                slot.insert(key.clone(), value.clone());
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
    let mut message = message?;
    for (index, raw) in partial_json {
        if let Some(block) = blocks.get_mut(index as usize)
            && block.get("input").is_none()
            && let Ok(input) = serde_json::from_str::<Value>(&raw)
        {
            block["input"] = input;
        }
    }
    let content: Vec<Value> = blocks
        .into_iter()
        .filter(|block| !block.is_null())
        .collect();
    if let Some(target) = message.as_object_mut() {
        target.insert("content".to_string(), Value::Array(content));
    }
    serde_json::to_string(&message).ok()
}
