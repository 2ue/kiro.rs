//! Claude 请求、响应和 SSE 事件的纯值诊断摘要。

use std::collections::BTreeMap;

use axum::http::HeaderMap;
use bytes::Bytes;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::common::contracts::debug::{
    ExternalUsageDebugUsageCandidate, ExternalWireDebugSseSemanticSummary,
};
use crate::platform::debug::DebugSummarizer;

use super::stream::external_stop_reason_from_value;
use super::usage::cache_usage_from_any_value;

pub(crate) static CLAUDE_DEBUG_SUMMARIZER: ClaudeDebugSummarizer = ClaudeDebugSummarizer;

pub(crate) struct ClaudeDebugSummarizer;

impl DebugSummarizer for ClaudeDebugSummarizer {
    fn payload_type<'a>(&self, value: &'a Value) -> Option<&'a str> {
        value.get("type").and_then(Value::as_str)
    }

    fn upstream_request_id<'a>(&self, headers: &'a HeaderMap) -> Option<&'a str> {
        headers
            .get("request-id")
            .or_else(|| headers.get("x-request-id"))
            .or_else(|| headers.get("anthropic-request-id"))
            .and_then(|value| value.to_str().ok())
    }

    fn request_summary(&self, body: &Bytes) -> Value {
        account_wire_debug_request_summary(body)
    }

    fn response_summary(&self, value: &Value) -> Value {
        response_value_summary(value)
    }

    fn response_bytes_summary(&self, body: &[u8]) -> Value {
        account_wire_debug_response_summary(body)
    }

    fn usage_candidates(&self, value: &Value) -> Vec<ExternalUsageDebugUsageCandidate> {
        collect_account_usage_debug_candidates(value)
    }

    fn record_sse_value(
        &self,
        summary: &mut ExternalWireDebugSseSemanticSummary,
        event_index: u64,
        value: &Value,
    ) {
        account_wire_debug_record_sse_semantic(summary, event_index, value);
    }
}

const ACCOUNT_WIRE_DEBUG_TEXT_PREVIEW_CHARS: usize = 160;
const ACCOUNT_WIRE_DEBUG_LAST_MESSAGE_LIMIT: usize = 8;
const ACCOUNT_WIRE_DEBUG_TEXT_SAMPLE_LIMIT: usize = 4;
const ACCOUNT_USAGE_DEBUG_USAGE_SAMPLE_LIMIT: usize = 20;
const ACCOUNT_USAGE_DEBUG_USAGE_JSON_BYTES: usize = 4 * 1024;

pub(crate) fn account_wire_debug_request_summary(body: &[u8]) -> serde_json::Value {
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
    let user_message_count = account_wire_debug_message_role_count(messages, "user");
    let assistant_message_count = account_wire_debug_message_role_count(messages, "assistant");
    let last_messages_start = messages
        .len()
        .saturating_sub(ACCOUNT_WIRE_DEBUG_LAST_MESSAGE_LIMIT);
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
                "content": account_wire_debug_content_summary(message.get("content")),
            })
        })
        .collect::<Vec<_>>();
    let last_user_content = messages.iter().rev().find_map(|message| {
        (message.get("role").and_then(serde_json::Value::as_str) == Some("user"))
            .then(|| account_wire_debug_content_summary(message.get("content")))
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

fn account_wire_debug_message_role_count(messages: &[serde_json::Value], role: &str) -> usize {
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

pub(crate) fn account_wire_debug_response_summary(body: &[u8]) -> serde_json::Value {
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
    let summary = CLAUDE_DEBUG_SUMMARIZER.response_summary(&value);
    let mut result = json!({
        "parseOk": true,
        "bodyBytes": body.len(),
        "bodySha256": body_sha256,
    });
    if let (Some(result), Value::Object(summary)) = (result.as_object_mut(), summary) {
        result.extend(summary);
    }
    result
}

fn account_wire_debug_content_summary(content: Option<&serde_json::Value>) -> serde_json::Value {
    let Some(content) = content else {
        return json!({ "kind": "missing" });
    };
    match content {
        serde_json::Value::String(text) => {
            json!({
                "kind": "string",
                "text": account_wire_debug_text_summary(text),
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
                            if text_samples.len() < ACCOUNT_WIRE_DEBUG_TEXT_SAMPLE_LIMIT {
                                text_samples.push(account_wire_debug_text_summary(text));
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

fn account_wire_debug_text_summary(text: &str) -> serde_json::Value {
    let chars = text.chars().count();
    let mut hasher = Sha256::new();
    hasher.update(text.as_bytes());
    let preview = text
        .chars()
        .take(ACCOUNT_WIRE_DEBUG_TEXT_PREVIEW_CHARS)
        .collect::<String>();
    json!({
        "chars": chars,
        "bytes": text.len(),
        "sha256": hex::encode(hasher.finalize()),
        "preview": preview,
        "previewTruncated": chars > ACCOUNT_WIRE_DEBUG_TEXT_PREVIEW_CHARS,
    })
}

pub(crate) fn collect_account_usage_debug_candidates(
    value: &serde_json::Value,
) -> Vec<ExternalUsageDebugUsageCandidate> {
    let mut out = Vec::new();
    collect_account_usage_debug_candidates_inner(value, "$", false, &mut out);
    out
}

fn collect_account_usage_debug_candidates_inner(
    value: &serde_json::Value,
    path: &str,
    key_is_usage: bool,
    out: &mut Vec<ExternalUsageDebugUsageCandidate>,
) {
    if out.len() >= ACCOUNT_USAGE_DEBUG_USAGE_SAMPLE_LIMIT {
        return;
    }
    if (key_is_usage || account_usage_debug_value_has_usage_tokens(value)) && value.is_object() {
        let normalized =
            cache_usage_from_any_value(value).map(|usage| usage.to_anthropic_usage_json());
        let raw_json = serde_json::to_string(value).unwrap_or_else(|_| "null".to_string());
        let (raw_json, raw_json_truncated) =
            truncate_usage_debug_text(&raw_json, ACCOUNT_USAGE_DEBUG_USAGE_JSON_BYTES);
        out.push(ExternalUsageDebugUsageCandidate {
            path: path.to_string(),
            raw_json,
            raw_json_truncated,
            normalized_anthropic_usage: normalized,
        });
    }
    if out.len() >= ACCOUNT_USAGE_DEBUG_USAGE_SAMPLE_LIMIT {
        return;
    }
    match value {
        serde_json::Value::Object(map) => {
            for (key, child) in map {
                if out.len() >= ACCOUNT_USAGE_DEBUG_USAGE_SAMPLE_LIMIT {
                    break;
                }
                let child_path = account_usage_debug_object_path(path, key);
                collect_account_usage_debug_candidates_inner(
                    child,
                    &child_path,
                    key.eq_ignore_ascii_case("usage"),
                    out,
                );
            }
        }
        serde_json::Value::Array(items) => {
            for (idx, child) in items.iter().enumerate() {
                if out.len() >= ACCOUNT_USAGE_DEBUG_USAGE_SAMPLE_LIMIT {
                    break;
                }
                let child_path = format!("{path}[{idx}]");
                collect_account_usage_debug_candidates_inner(child, &child_path, false, out);
            }
        }
        _ => {}
    }
}

fn account_usage_debug_object_path(parent: &str, key: &str) -> String {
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

fn account_usage_debug_value_has_usage_tokens(value: &serde_json::Value) -> bool {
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

pub(crate) fn account_wire_debug_record_sse_semantic(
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
                            account_wire_debug_mark_visible_text(summary, event_index);
                            account_wire_debug_mark_semantic_output(summary, event_index);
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
                            account_wire_debug_mark_semantic_output(summary, event_index);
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
                            account_wire_debug_mark_semantic_output(summary, event_index);
                        }
                    }
                }
                Some("tool_use") => {
                    summary.tool_use_block_start_events =
                        summary.tool_use_block_start_events.saturating_add(1);
                    account_wire_debug_mark_semantic_output(summary, event_index);
                }
                Some("server_tool_use") => {
                    summary.server_tool_use_block_start_events =
                        summary.server_tool_use_block_start_events.saturating_add(1);
                    account_wire_debug_mark_semantic_output(summary, event_index);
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
                            account_wire_debug_mark_visible_text(summary, event_index);
                            account_wire_debug_mark_semantic_output(summary, event_index);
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
                            account_wire_debug_mark_semantic_output(summary, event_index);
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
                            account_wire_debug_mark_semantic_output(summary, event_index);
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

fn account_wire_debug_mark_visible_text(
    summary: &mut ExternalWireDebugSseSemanticSummary,
    event_index: u64,
) {
    if summary.first_visible_text_event_index.is_none() {
        summary.first_visible_text_event_index = Some(event_index);
    }
}

fn account_wire_debug_mark_semantic_output(
    summary: &mut ExternalWireDebugSseSemanticSummary,
    event_index: u64,
) {
    if summary.first_semantic_output_event_index.is_none() {
        summary.first_semantic_output_event_index = Some(event_index);
    }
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

fn response_value_summary(value: &Value) -> Value {
    let content = value
        .get("content")
        .or_else(|| value.pointer("/message/content"));
    json!({
        "type": value.get("type").and_then(serde_json::Value::as_str),
        "id": value.get("id").and_then(serde_json::Value::as_str),
        "model": value.get("model").and_then(serde_json::Value::as_str),
        "stopReason": external_stop_reason_from_value(value),
        "content": account_wire_debug_content_summary(content),
        "usageCandidates": collect_account_usage_debug_candidates(value),
    })
}

#[cfg(test)]
mod response_summary_parity_tests {
    use super::*;

    fn legacy_response_bytes_summary(body: &[u8]) -> serde_json::Value {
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
            "content": account_wire_debug_content_summary(content),
            "usageCandidates": collect_account_usage_debug_candidates(&value),
        })
    }

    #[test]
    fn bytes_response_summary_delegation_keeps_complete_legacy_value() {
        let rich_text = "中文 preview ".repeat(30);
        let fixtures = vec![
            b"not-json\xff".to_vec(),
            b"null".to_vec(),
            br#"{ "type": "message", "id": "m", "model": "model", "content": [] }"#.to_vec(),
            serde_json::to_vec(&json!({
                "type": "message",
                "id": "m_rich",
                "model": "model-rich",
                "stop_reason": "stop",
                "content": [
                    {"type": "text", "text": rich_text},
                    {"type": "thinking", "thinking": "thinking value"},
                    {"type": "tool_use", "id": "tool", "name": "Bash", "input": {}},
                    {"type": "server_tool_use", "name": "web_search"},
                    {"type": "tool_result", "content": "result"}
                ],
                "usage": {"input_tokens": 19, "output_tokens": 7},
                "wrapper": {"provider_usage": {"prompt_tokens": 31, "completion_tokens": 5}}
            }))
            .unwrap(),
            serde_json::to_vec(&json!({
                "delta": {"stop_reason": "length"},
                "stop_reason": "stop",
                "message": {"content": "nested answer", "stop_reason": "tool_calls"},
                "usage": null,
                "data": {"usage": {"input_tokens": 17, "output_tokens": 4}},
                "response": {"usage": {"input_tokens": 21, "output_tokens": 8}}
            }))
            .unwrap(),
        ];
        for body in fixtures {
            let legacy = legacy_response_bytes_summary(&body);
            let current = CLAUDE_DEBUG_SUMMARIZER.response_bytes_summary(&body);
            assert_eq!(current, legacy);
            assert_eq!(
                serde_json::to_vec(&current).unwrap(),
                serde_json::to_vec(&legacy).unwrap(),
            );
        }
    }
}
