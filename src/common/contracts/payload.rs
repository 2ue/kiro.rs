use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PayloadByteBreakdown {
    pub total_bytes: usize,
    pub history_bytes: usize,
    pub current_message_bytes: usize,
    pub current_content_bytes: usize,
    pub current_tools_bytes: usize,
    pub current_tool_results_bytes: usize,
    pub current_images_bytes: usize,
    pub history_tool_results_bytes: usize,
    pub history_images_bytes: usize,
    #[serde(default)]
    pub history_reasoning_content_bytes: usize,
    pub history_entries: usize,
    pub current_tool_count: usize,
    pub current_tool_result_count: usize,
    pub current_image_count: usize,
    pub largest_tool_bytes: usize,
    pub largest_history_tool_result_bytes: usize,
    pub largest_current_tool_result_bytes: usize,
    pub history_tool_use_count: usize,
    pub history_tool_result_count: usize,
    #[serde(default)]
    pub history_reasoning_content_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PayloadGuardReport {
    pub enabled: bool,
    #[serde(default)]
    pub limit_basis: String,
    pub max_bytes: usize,
    pub original_bytes: usize,
    pub final_bytes: usize,
    pub original_history_entries: usize,
    pub final_history_entries: usize,
    pub trimmed_history_entries: usize,
    #[serde(default)]
    pub guard_serializations: usize,
    #[serde(default)]
    pub history_trim_passes: usize,
    pub aligned_leading_entries: usize,
    pub removed_empty_tool_uses: usize,
    #[serde(default)]
    pub removed_duplicate_tool_uses: usize,
    #[serde(default)]
    pub renamed_duplicate_tool_uses: usize,
    pub removed_orphan_tool_results: usize,
    #[serde(default)]
    pub removed_duplicate_tool_results: usize,
    #[serde(default)]
    pub textified_duplicate_tool_results: usize,
    pub textified_orphan_tool_results: usize,
    pub removed_orphan_tool_uses: usize,
    #[serde(default)]
    pub flattened_history_tool_uses: usize,
    #[serde(default)]
    pub textified_history_tool_results: usize,
    #[serde(default)]
    pub removed_history_tools: usize,
    pub truncated_history_tool_results: usize,
    pub truncated_history_tool_result_chars: usize,
    pub removed_history_thinking_blocks: usize,
    pub removed_history_thinking_chars: usize,
    pub trimmed_web_fetch_blocks: usize,
    pub trimmed_web_fetch_chars: usize,
    pub compressed_tool_definitions: usize,
    pub compressed_tool_definition_bytes: usize,
    pub truncated_current_tool_results: usize,
    pub truncated_current_tool_result_chars: usize,
    pub truncated_current_documents: usize,
    pub truncated_current_document_chars: usize,
    pub truncated_current_user_content: usize,
    pub truncated_current_user_content_chars: usize,
    pub dropped_current_images: usize,
    pub dropped_current_image_bytes: usize,
    #[serde(default)]
    pub dropped_historical_images: usize,
    #[serde(default)]
    pub dropped_historical_image_bytes: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body_sha256: Option<String>,
    pub still_oversized: bool,
}
