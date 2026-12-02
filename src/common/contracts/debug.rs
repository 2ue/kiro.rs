//! 诊断记录使用的纯值摘要，不包含采集缓冲区或 IO 状态。

use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalUsageDebugUsageCandidate {
    pub(crate) path: String,
    pub(crate) raw_json: String,
    pub(crate) raw_json_truncated: bool,
    pub(crate) normalized_anthropic_usage: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalWireDebugSseSemanticSummary {
    pub(crate) message_start_events: u64,
    pub(crate) message_delta_events: u64,
    pub(crate) message_stop_events: u64,
    pub(crate) content_block_start_events: u64,
    pub(crate) content_block_delta_events: u64,
    pub(crate) content_block_stop_events: u64,
    pub(crate) text_block_start_events: u64,
    pub(crate) text_block_start_chars: u64,
    pub(crate) text_delta_events: u64,
    pub(crate) text_delta_chars: u64,
    pub(crate) thinking_block_start_events: u64,
    pub(crate) thinking_block_start_chars: u64,
    pub(crate) thinking_delta_events: u64,
    pub(crate) thinking_delta_chars: u64,
    pub(crate) redacted_thinking_block_start_events: u64,
    pub(crate) redacted_thinking_block_start_chars: u64,
    pub(crate) signature_delta_events: u64,
    pub(crate) tool_use_block_start_events: u64,
    pub(crate) server_tool_use_block_start_events: u64,
    pub(crate) input_json_delta_events: u64,
    pub(crate) input_json_delta_chars: u64,
    pub(crate) error_events: u64,
    pub(crate) ping_events: u64,
    pub(crate) first_visible_text_event_index: Option<u64>,
    pub(crate) first_semantic_output_event_index: Option<u64>,
    pub(crate) last_stop_reason: Option<String>,
}
