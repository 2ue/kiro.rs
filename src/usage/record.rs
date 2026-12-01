#[allow(unused_imports)]
use super::*;

pub const REALTIME_USAGE_WINDOW_SECS: u32 = 60;
pub const DEFAULT_USAGE_DASHBOARD_TIMEZONE: &str = "Asia/Shanghai";

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum UsageRecordStatus {
    Success,
    Error,
    StreamError,
    UpstreamTimeout,
    ClientDropped,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum UsageRouteKind {
    Account,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum UsageRouteSubtype {
    Account,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AccountAttempt {
    pub attempt: u32,
    pub pool_id: u64,
    pub pool_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outbound_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    pub action: String,
    pub duration_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_upstream_error: Option<RawUpstreamError>,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AccountUsageSnapshot {
    pub total_input_tokens: i32,
    pub input_tokens: i32,
    pub billable_input_tokens: i32,
    pub output_tokens: i32,
    pub cache_read_input_tokens: i32,
    pub cache_creation_input_tokens: i32,
    pub cache_creation_5m_input_tokens: i32,
    pub cache_creation_1h_input_tokens: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", from = "AccountBillingWire")]
pub struct AccountBilling {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_input_tokens: Option<i32>,
    /// 上游实际返回的模型，只用于写用量记录顶层的 `upstreamResponseModel`，不随计费明细保存。
    #[serde(skip)]
    pub upstream_response_model: Option<String>,
    #[serde(default)]
    pub raw_usage_source: crate::common::upstream_usage::RawUsageSource,
    pub raw_usage: AccountUsageSnapshot,
    pub raw_cost_usage: AccountUsageSnapshot,
    #[serde(default)]
    pub shaped_usage: AccountUsageSnapshot,
    pub reported_usage: AccountUsageSnapshot,
    #[serde(default)]
    pub usage_projection_applied: bool,
    pub raw_cost_usd: f64,
    #[serde(default)]
    pub shaped_cost_usd: f64,
    #[serde(default)]
    pub uplifted_cost_usd: f64,
    #[serde(default)]
    pub profit_usd: f64,
    #[serde(default)]
    pub reported_cost_usd: f64,
    #[serde(default)]
    pub billable_cost_usd: f64,
    #[serde(default)]
    pub cost_floor_delta_usd: f64,
    #[serde(default)]
    pub cost_floor_applied: bool,
    pub pricing_available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pricing_model: Option<String>,
    pub usage_projection_mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream_response_mode: Option<String>,
    #[serde(default)]
    pub usage_estimated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_estimate_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_candidate_path: Option<String>,
    #[serde(default)]
    pub body_usage_projection_applied: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct AccountBillingWire {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_input_tokens: Option<i32>,
    /// 上游实际返回的模型，只用于写用量记录顶层的 `upstreamResponseModel`，不随计费明细保存。
    #[serde(skip)]
    pub upstream_response_model: Option<String>,
    #[serde(default)]
    pub raw_usage_source: crate::common::upstream_usage::RawUsageSource,
    pub raw_usage: AccountUsageSnapshot,
    #[serde(default)]
    pub raw_cost_usage: Option<AccountUsageSnapshot>,
    #[serde(default)]
    pub shaped_usage: AccountUsageSnapshot,
    pub reported_usage: AccountUsageSnapshot,
    #[serde(default)]
    pub usage_projection_applied: bool,
    pub raw_cost_usd: f64,
    #[serde(default)]
    pub shaped_cost_usd: f64,
    #[serde(default)]
    pub uplifted_cost_usd: f64,
    #[serde(default)]
    pub profit_usd: f64,
    #[serde(default)]
    pub reported_cost_usd: f64,
    #[serde(default)]
    pub billable_cost_usd: f64,
    #[serde(default)]
    pub cost_floor_delta_usd: f64,
    #[serde(default)]
    pub cost_floor_applied: bool,
    pub pricing_available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pricing_model: Option<String>,
    pub usage_projection_mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream_response_mode: Option<String>,
    #[serde(default)]
    pub usage_estimated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_estimate_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_candidate_path: Option<String>,
    #[serde(default)]
    pub body_usage_projection_applied: bool,
}

impl From<AccountBillingWire> for AccountBilling {
    fn from(value: AccountBillingWire) -> Self {
        Self {
            request_input_tokens: value.request_input_tokens,
            upstream_response_model: value.upstream_response_model,
            raw_usage_source: value.raw_usage_source,
            raw_usage: value.raw_usage,
            raw_cost_usage: value.raw_cost_usage.unwrap_or(value.raw_usage),
            shaped_usage: value.shaped_usage,
            reported_usage: value.reported_usage,
            usage_projection_applied: value.usage_projection_applied,
            raw_cost_usd: value.raw_cost_usd,
            shaped_cost_usd: value.shaped_cost_usd,
            uplifted_cost_usd: value.uplifted_cost_usd,
            profit_usd: value.profit_usd,
            reported_cost_usd: value.reported_cost_usd,
            billable_cost_usd: value.billable_cost_usd,
            cost_floor_delta_usd: value.cost_floor_delta_usd,
            cost_floor_applied: value.cost_floor_applied,
            pricing_available: value.pricing_available,
            pricing_model: value.pricing_model,
            usage_projection_mode: value.usage_projection_mode,
            stream_response_mode: value.stream_response_mode,
            usage_estimated: value.usage_estimated,
            usage_estimate_reason: value.usage_estimate_reason,
            usage_candidate_path: value.usage_candidate_path,
            body_usage_projection_applied: value.body_usage_projection_applied,
        }
    }
}

impl AccountBilling {
    pub fn effective_shaped_cost_usd(&self) -> f64 {
        if self.pricing_available && self.shaped_cost_usd == 0.0 && self.reported_cost_usd > 0.0 {
            self.reported_cost_usd
        } else {
            self.shaped_cost_usd
        }
    }

    pub fn effective_uplifted_cost_usd(&self) -> f64 {
        if self.pricing_available && self.uplifted_cost_usd == 0.0 && self.reported_cost_usd > 0.0 {
            self.reported_cost_usd
        } else {
            self.uplifted_cost_usd
        }
    }

    pub fn effective_profit_usd(&self) -> f64 {
        self.effective_uplifted_cost_usd() - self.raw_cost_usd
    }
}

impl UsageRecordStatus {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "success" => Some(Self::Success),
            "error" => Some(Self::Error),
            "stream_error" => Some(Self::StreamError),
            "upstream_timeout" => Some(Self::UpstreamTimeout),
            "client_dropped" => Some(Self::ClientDropped),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum UsageSource {
    UpstreamMetadata,
    LocalPromptCache,
    ContextEstimate,
    RequestEstimate,
    None,
}

impl UsageSource {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "upstream_metadata" => Some(Self::UpstreamMetadata),
            "local_prompt_cache" => Some(Self::LocalPromptCache),
            "context_estimate" => Some(Self::ContextEstimate),
            "request_estimate" => Some(Self::RequestEstimate),
            "none" => Some(Self::None),
            _ => None,
        }
    }

    pub fn is_simulated(self) -> bool {
        matches!(self, Self::LocalPromptCache)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageLatencyTrace {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inference_attempts:
        Option<crate::anthropic::inference_attempt_budget::InferenceAttemptSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capacity_weight_units: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimated_input_tokens: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload_guard_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_header_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_dispatch_elapsed_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_header_wait_ms: Option<u64>,
    /// 账号提前提交模式下，下游收到首个字节（message_start）的时间，从请求开始计。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub downstream_first_byte_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_upstream_chunk_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_output_delta_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_thinking_delta_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_visible_text_delta_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream_gap_to_first_output_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chunks_before_first_output: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub events_before_first_output: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_bytes_before_first_output: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_frames_before_first_output: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_events_before_first_output: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_frames_without_downstream_events_before_first_output: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_pending_chunks_before_first_output: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_frame_decode_errors_before_first_output: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_event_parse_errors_before_first_output: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_event_types_before_first_output: Option<HashMap<String, u32>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream_retry_attempts: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream_retry_dispatch_failures: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream_retry_reasons: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_dropped_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_reason: Option<StreamTerminalReason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_message_status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saw_upstream_completed: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_reason_source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suspected_intent_preamble_end_turn: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intent_preamble_risk: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suspected_tool_context_leak_end_turn: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_context_leak_markers: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suppressed_tool_context_leak_blocks: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suppressed_tool_context_leak_chars: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suppressed_tool_context_leak_kinds: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assistant_tail_intent_hint: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_turn_anomaly_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_turn_anomaly_risk: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_eof_without_completed: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_upstream_event_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_upstream_events: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saw_upstream_assistant_response: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saw_upstream_tool_use: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saw_upstream_metadata: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_assistant_content_chars: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filtered_trivial_text_blocks: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filtered_trivial_text_chars: Option<u32>,
    /// 响应未满足 tool_choice any/tool（上游 无法强制工具调用），例如 `any_without_tool_use`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_choice_violation: Option<String>,
    /// 因违反本轮工具约束被丢弃的 tool_use，格式 `reason:tool`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dropped_tool_uses: Option<Vec<String>>,
    /// 原生 WebSearch 请求的处理模式：`template`（模板回答）或 `model_driven`（模型驱动）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub websearch_mode: Option<String>,
    /// 原生 WebSearch 请求成功执行的搜索次数。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web_search_requests: Option<u32>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum StreamTerminalReason {
    Completed,
    UpstreamStatusError,
    UpstreamJsonException,
    UpstreamIdleTimeout,
    /// Upstream sent headers but no content event within the first-output limit.
    FirstOutputTimeout,
    /// The response body ran longer than `streamMaxDurationSecs`.
    UpstreamMaxDuration,
    MalformedSse,
    ProtocolContamination,
    ClientDropped,
    InternalError,
}

impl UsageLatencyTrace {
    pub fn is_empty(&self) -> bool {
        self.inference_attempts.is_none()
            && self.payload_guard_ms.is_none()
            && self.capacity_weight_units.is_none()
            && self.estimated_input_tokens.is_none()
            && self.upstream_header_ms.is_none()
            && self.credential_dispatch_elapsed_ms.is_none()
            && self.upstream_header_wait_ms.is_none()
            && self.downstream_first_byte_ms.is_none()
            && self.first_upstream_chunk_ms.is_none()
            && self.first_output_delta_ms.is_none()
            && self.first_thinking_delta_ms.is_none()
            && self.first_visible_text_delta_ms.is_none()
            && self.stream_gap_to_first_output_ms.is_none()
            && self.chunks_before_first_output.is_none()
            && self.events_before_first_output.is_none()
            && self.upstream_bytes_before_first_output.is_none()
            && self.upstream_frames_before_first_output.is_none()
            && self.upstream_events_before_first_output.is_none()
            && self
                .upstream_frames_without_downstream_events_before_first_output
                .is_none()
            && self.upstream_pending_chunks_before_first_output.is_none()
            && self
                .upstream_frame_decode_errors_before_first_output
                .is_none()
            && self
                .upstream_event_parse_errors_before_first_output
                .is_none()
            && self.upstream_event_types_before_first_output.is_none()
            && self.stream_retry_attempts.is_none()
            && self.stream_retry_dispatch_failures.is_none()
            && self.stream_retry_reasons.is_none()
            && self.client_dropped_ms.is_none()
            && self.terminal_reason.is_none()
            && self.upstream_message_status.is_none()
            && self.saw_upstream_completed.is_none()
            && self.stop_reason_source.is_none()
            && self.suspected_intent_preamble_end_turn.is_none()
            && self.intent_preamble_risk.is_none()
            && self.suspected_tool_context_leak_end_turn.is_none()
            && self.tool_context_leak_markers.is_none()
            && self.suppressed_tool_context_leak_blocks.is_none()
            && self.suppressed_tool_context_leak_chars.is_none()
            && self.suppressed_tool_context_leak_kinds.is_none()
            && self.assistant_tail_intent_hint.is_none()
            && self.end_turn_anomaly_reason.is_none()
            && self.end_turn_anomaly_risk.is_none()
            && self.upstream_eof_without_completed.is_none()
            && self.last_upstream_event_type.is_none()
            && self.last_upstream_events.is_none()
            && self.saw_upstream_assistant_response.is_none()
            && self.saw_upstream_tool_use.is_none()
            && self.saw_upstream_metadata.is_none()
            && self.last_assistant_content_chars.is_none()
            && self.filtered_trivial_text_blocks.is_none()
            && self.filtered_trivial_text_chars.is_none()
            && self.tool_choice_violation.is_none()
            && self.dropped_tool_uses.is_none()
            && self.websearch_mode.is_none()
            && self.web_search_requests.is_none()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct UsagePublicError {
    pub status_code: u16,
    pub error_type: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageRecord {
    #[serde(default)]
    pub account_cost_usd: f64,
    pub id: String,
    pub created_at: String,
    pub endpoint: String,
    pub stream: bool,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_max_tokens: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub downstream_stop_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_outbound_model: Option<String>,
    /// 上游实际返回的模型（流式取 message_start、非流式取响应体顶层）；返回给调用方的是
    /// 调用方请求的模型，这里保留上游原值用于核对。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_response_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_resolution_source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_resolution_note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_api_key_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credential_id: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credential_label: Option<String>,
    pub status: UsageRecordStatus,
    pub usage_source: UsageSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_usage: Option<AccountUsageSnapshot>,
    pub total_input_tokens: i32,
    pub compat_input_tokens: i32,
    pub billable_input_tokens: i32,
    pub output_tokens: i32,
    pub cache_read_input_tokens: i32,
    pub cache_creation_input_tokens: i32,
    pub cache_creation_5m_input_tokens: i32,
    pub cache_creation_1h_input_tokens: i32,
    #[serde(default)]
    pub estimated_cost_usd: f64,
    #[serde(default)]
    pub original_cost_usd: f64,
    #[serde(default)]
    pub pricing_available: bool,
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pricing_model: Option<String>,
    pub duration_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_token_latency_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_latency_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latency_trace: Option<UsageLatencyTrace>,
    pub simulated: bool,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route_kind: Option<UsageRouteKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route_subtype: Option<UsageRouteSubtype>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_name: Option<String>,
    pub external_attempts: Vec<AccountAttempt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_projection_applied: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_billing: Option<AccountBilling>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_status_code: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_metadata: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_upstream_error: Option<RawUpstreamError>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_error_status_code: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_error_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_error_message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload_breakdown: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload_guard_report: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct RequestRejectionUsageContext {
    pub model: Option<String>,
    pub stream: Option<bool>,
    pub requested_max_tokens: Option<i32>,
    pub upstream_model: Option<String>,
    pub model_resolution_source: Option<String>,
    pub model_resolution_note: Option<String>,
}

impl RequestRejectionUsageContext {
    pub(crate) fn is_empty(&self) -> bool {
        self.model.is_none()
            && self.stream.is_none()
            && self.requested_max_tokens.is_none()
            && self.upstream_model.is_none()
            && self.model_resolution_source.is_none()
            && self.model_resolution_note.is_none()
    }
}

/// Builds a bounded diagnostic record for a sampled gateway rejection.
///
/// `observed_count` is the monotonic count observed when the sample was selected. It is not the
/// exact number of rejected requests represented by this record.
#[cfg(test)]
pub(crate) fn sampled_request_rejection_usage_record(
    request_id: &str,
    endpoint: &str,
    request_api_key_id: Option<String>,
    reason: &'static str,
    stage: &'static str,
    status: http::StatusCode,
    observed_count: u64,
) -> UsageRecord {
    sampled_request_rejection_usage_record_with_metadata_and_context(
        request_id,
        endpoint,
        request_api_key_id,
        reason,
        stage,
        status,
        observed_count,
        None,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn sampled_request_rejection_usage_record_with_metadata_and_context(
    request_id: &str,
    endpoint: &str,
    request_api_key_id: Option<String>,
    reason: &'static str,
    stage: &'static str,
    status: http::StatusCode,
    observed_count: u64,
    extra_metadata: Option<serde_json::Value>,
    request_context: Option<RequestRejectionUsageContext>,
) -> UsageRecord {
    let mut error_metadata = serde_json::json!({
        "sampled": true,
        "observedCount": observed_count,
        "observedCountIsExact": false,
        "stage": stage,
        "reason": reason,
    });
    if let Some(extra_metadata) = extra_metadata {
        merge_usage_error_metadata(&mut error_metadata, extra_metadata);
    }
    let error_detail = request_rejection_error_detail(&error_metadata);
    let request_context = request_context.unwrap_or_default();

    UsageRecord {
        account_cost_usd: 0.0,
        id: request_id.to_string(),
        created_at: Utc::now().to_rfc3339(),
        endpoint: endpoint.to_string(),
        stream: request_context.stream.unwrap_or(false),
        model: request_context
            .model
            .unwrap_or_else(|| "unknown".to_string()),
        requested_max_tokens: request_context.requested_max_tokens,
        downstream_stop_reason: None,
        upstream_model: request_context.upstream_model,
        external_outbound_model: None,
        upstream_response_model: None,
        model_resolution_source: request_context.model_resolution_source,
        model_resolution_note: request_context.model_resolution_note,
        conversation_id: None,
        request_api_key_id,
        credential_id: None,
        credential_label: None,
        status: UsageRecordStatus::Error,
        usage_source: UsageSource::None,
        raw_usage: None,
        total_input_tokens: 0,
        compat_input_tokens: 0,
        billable_input_tokens: 0,
        output_tokens: 0,
        cache_read_input_tokens: 0,
        cache_creation_input_tokens: 0,
        cache_creation_5m_input_tokens: 0,
        cache_creation_1h_input_tokens: 0,
        estimated_cost_usd: 0.0,
        original_cost_usd: 0.0,

        pricing_available: false,
        pricing_model: None,
        duration_ms: 0,
        first_token_latency_ms: None,
        response_latency_ms: None,
        latency_trace: None,
        simulated: false,

        route_kind: None,
        route_subtype: None,

        account_id: None,
        account_name: None,
        external_attempts: Vec::new(),
        usage_projection_applied: None,
        account_billing: None,
        error_type: Some(REQUEST_REJECTION_ERROR_TYPE.to_string()),
        error_message: Some(REQUEST_REJECTION_ERROR_MESSAGE.to_string()),
        error_detail: Some(error_detail),
        error_status_code: Some(status.as_u16()),
        error_source: Some(REQUEST_REJECTION_ERROR_TYPE.to_string()),
        error_id: Some(request_id.to_string()),
        error_metadata: Some(error_metadata),
        raw_upstream_error: None,
        public_error_status_code: None,
        public_error_type: None,
        public_error_message: None,
        payload_breakdown: None,
        payload_guard_report: None,
    }
}

/// 一条记录计入请求密钥限额的三个量：计费金额取估算计费，Token 取输入、输出、缓存读写之和，
/// `credits` 槽位在 claude-pool 里没有上游积分，统一按账号成本（上游原始成本 × 账号倍率）
/// 计数，与总览的“账号成本”口径一致。
pub fn key_usage_delta_for_record(record: &UsageRecord) -> KeyUsageDelta {
    let tokens = [
        record.compat_input_tokens,
        record.output_tokens,
        record.cache_read_input_tokens,
        record.cache_creation_input_tokens,
    ]
    .iter()
    .map(|value| i64::from((*value).max(0)))
    .sum::<i64>();
    KeyUsageDelta {
        cost_usd: record.estimated_cost_usd,
        credits: record.account_cost_usd.max(0.0),
        tokens: tokens as f64,
    }
}

/// Metadata keys whose values are closed diagnostic categories set by claude-pool itself. Free
/// text fields (entry messages, conversion diagnostics) are left to `errorMetadata` so the
/// detail line never carries request content.
pub(super) const REQUEST_REJECTION_DETAIL_KEYS: [(&str, &str); 6] = [
    ("stage", "stage"),
    ("reason", "reason"),
    ("entryReason", "entry_reason"),
    ("localBodyPrepareKind", "kind"),
    ("localBodyPrepareCategory", "category"),
    ("preflightStage", "preflight_stage"),
];

pub(super) fn request_rejection_error_detail(metadata: &serde_json::Value) -> String {
    let mut detail = REQUEST_REJECTION_ERROR_TYPE.to_string();
    for (key, label) in REQUEST_REJECTION_DETAIL_KEYS {
        let Some(value) = metadata.get(key).and_then(serde_json::Value::as_str) else {
            continue;
        };
        if is_diagnostic_category(value) {
            detail.push(' ');
            detail.push_str(label);
            detail.push('=');
            detail.push_str(value);
        }
    }
    detail
}

/// Accepts only short identifier-like values so a mislabelled free-text field is dropped.
pub(super) fn is_diagnostic_category(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
}

pub(super) fn merge_usage_error_metadata(target: &mut serde_json::Value, extra: serde_json::Value) {
    let (Some(target), Some(extra)) = (target.as_object_mut(), extra.as_object()) else {
        return;
    };
    for (key, value) in extra {
        if !target.contains_key(key) {
            target.insert(key.clone(), value.clone());
        }
    }
}
