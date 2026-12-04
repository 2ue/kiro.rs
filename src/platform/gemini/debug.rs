use axum::http::HeaderMap;
use bytes::Bytes;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::common::contracts::debug::{
    ExternalUsageDebugUsageCandidate, ExternalWireDebugSseSemanticSummary,
};
use crate::platform::debug::DebugSummarizer;
use crate::platform::usage::UsageCodec;

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct GeminiDebugSummarizer;
pub(crate) static GEMINI_DEBUG_SUMMARIZER: GeminiDebugSummarizer = GeminiDebugSummarizer;

fn candidates(value: &Value) -> impl Iterator<Item = &Value> {
    value
        .get("candidates")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}
fn parts(value: &Value) -> impl Iterator<Item = &Value> {
    candidates(value).flat_map(|candidate| {
        candidate
            .pointer("/content/parts")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
    })
}
fn digest(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}
fn chars(text: Option<&Value>) -> u64 {
    text.and_then(Value::as_str)
        .map_or(0, |text| text.chars().count() as u64)
}

impl DebugSummarizer for GeminiDebugSummarizer {
    fn payload_type<'a>(&self, value: &'a Value) -> Option<&'a str> {
        if value.get("error").is_some_and(Value::is_object) {
            Some("error")
        } else if ["candidates", "promptFeedback", "usageMetadata"]
            .iter()
            .any(|field| value.get(*field).is_some())
        {
            Some("generate_content_response")
        } else {
            None
        }
    }
    fn upstream_request_id<'a>(&self, headers: &'a HeaderMap) -> Option<&'a str> {
        [
            "request-id",
            "x-request-id",
            "x-goog-request-id",
            "x-guploader-uploadid",
        ]
        .into_iter()
        .find_map(|name| headers.get(name).and_then(|value| value.to_str().ok()))
    }
    fn request_summary(&self, body: &Bytes) -> Value {
        let mut summary = json!({"bodyBytes":body.len(),"bodySha256":digest(body)});
        let parsed = serde_json::from_slice::<Value>(body).ok();
        summary["parseOk"] = json!(parsed.is_some());
        if let Some(value) = parsed {
            summary["messageCount"] = json!(
                value
                    .get("contents")
                    .and_then(Value::as_array)
                    .map_or(0, Vec::len)
            );
            summary["systemPartCount"] = json!(
                value
                    .pointer("/systemInstruction/parts")
                    .and_then(Value::as_array)
                    .map_or(0, Vec::len)
            );
            summary["toolCount"] = json!(
                value
                    .get("tools")
                    .and_then(Value::as_array)
                    .map_or(0, Vec::len)
            );
            summary["maxOutputTokens"] = value
                .pointer("/generationConfig/maxOutputTokens")
                .and_then(Value::as_i64)
                .map_or(Value::Null, Value::from);
            summary["hasCachedContent"] = json!(value.get("cachedContent").is_some());
        }
        summary
    }
    fn response_summary(&self, value: &Value) -> Value {
        let mut part_count = 0_u64;
        let mut text_chars = 0_u64;
        let mut thought_chars = 0_u64;
        let mut function_calls = 0_u64;
        for part in parts(value) {
            part_count = part_count.saturating_add(1);
            if part.get("thought").and_then(Value::as_bool) == Some(true) {
                thought_chars = thought_chars.saturating_add(chars(part.get("text")));
            } else {
                text_chars = text_chars.saturating_add(chars(part.get("text")));
            }
            function_calls = function_calls.saturating_add(u64::from(
                part.get("functionCall")
                    .is_some_and(|value| !value.is_null()),
            ));
        }
        json!({
            "payloadType": self.payload_type(value),
            "candidateCount": candidates(value).count(),
            "partCount": part_count,
            "textChars": text_chars,
            "thinkingChars": thought_chars,
            "functionCalls": function_calls,
            "modelVersion": value.get("modelVersion").and_then(Value::as_str),
            "responseId": value.get("responseId").and_then(Value::as_str),
            "stopReason": super::stream::stop_reason(value),
            "hasUsageMetadata": value.get("usageMetadata").is_some_and(Value::is_object),
            "errorStatus": value.pointer("/error/status").and_then(Value::as_str),
            "errorCode": value.pointer("/error/code").and_then(Value::as_i64),
        })
    }
    fn response_bytes_summary(&self, body: &[u8]) -> Value {
        let mut summary = json!({"bodyBytes":body.len(),"bodySha256":digest(body)});
        if let Ok(value) = serde_json::from_slice::<Value>(body) {
            summary["parseOk"] = json!(true);
            if let (Some(result), Value::Object(extra)) =
                (summary.as_object_mut(), self.response_summary(&value))
            {
                result.extend(extra);
            }
        } else {
            summary["parseOk"] = json!(false);
        }
        summary
    }
    fn usage_candidates(&self, value: &Value) -> Vec<ExternalUsageDebugUsageCandidate> {
        let Some(usage) = value.get("usageMetadata").filter(|value| value.is_object()) else {
            return Vec::new();
        };
        let mut raw = serde_json::to_string(usage).unwrap_or_default();
        let truncated = raw.len() > 4096;
        if truncated {
            let mut end = 4096;
            while !raw.is_char_boundary(end) {
                end -= 1;
            }
            raw.truncate(end);
        }
        let normalized = super::usage::GEMINI_USAGE_CODEC
            .read_usage_value(usage)
            .map(|usage| {
                json!({
                    "input_tokens": usage.input_tokens,
                    "output_tokens": usage.output_tokens,
                    "cache_read_input_tokens": usage.cache_read_input_tokens,
                    "cache_creation_input_tokens": 0,
                    "cache_creation_5m_input_tokens": 0,
                    "cache_creation_1h_input_tokens": 0,
                    "total_input_tokens": usage.total_input_tokens,
                })
            });
        vec![ExternalUsageDebugUsageCandidate {
            path: "$.usageMetadata".into(),
            raw_json: raw,
            raw_json_truncated: truncated,
            normalized_anthropic_usage: normalized,
        }]
    }
    fn record_sse_value(
        &self,
        summary: &mut ExternalWireDebugSseSemanticSummary,
        event_index: u64,
        value: &Value,
    ) {
        let first = super::stream::is_terminal(value)
            || parts(value).any(|part| {
                part.get("text")
                    .and_then(Value::as_str)
                    .is_some_and(|text| !text.is_empty())
                    || [
                        "functionCall",
                        "executableCode",
                        "codeExecutionResult",
                        "inlineData",
                        "fileData",
                    ]
                    .iter()
                    .any(|key| part.get(*key).is_some_and(|value| !value.is_null()))
            });
        if first && summary.first_semantic_output_event_index.is_none() {
            summary.first_semantic_output_event_index = Some(event_index);
        }
        if value.get("error").is_some_and(Value::is_object) {
            summary.error_events = summary.error_events.saturating_add(1);
        }
        if let Some(reason) = super::stream::stop_reason(value) {
            summary.last_stop_reason = Some(reason);
        }
        for part in parts(value) {
            let text = chars(part.get("text"));
            if text > 0 {
                if part.get("thought").and_then(Value::as_bool) == Some(true) {
                    summary.thinking_delta_events = summary.thinking_delta_events.saturating_add(1);
                    summary.thinking_delta_chars =
                        summary.thinking_delta_chars.saturating_add(text);
                } else {
                    summary.text_delta_events = summary.text_delta_events.saturating_add(1);
                    summary.text_delta_chars = summary.text_delta_chars.saturating_add(text);
                    if summary.first_visible_text_event_index.is_none() {
                        summary.first_visible_text_event_index = Some(event_index);
                    }
                }
            }
            if part
                .get("functionCall")
                .is_some_and(|value| !value.is_null())
            {
                summary.tool_use_block_start_events =
                    summary.tool_use_block_start_events.saturating_add(1);
            }
            if part.get("thoughtSignature").is_some() {
                summary.signature_delta_events = summary.signature_delta_events.saturating_add(1);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn debug_preserves_raw_usage_and_maps_zero_creation_without_logging_request_content() {
        let value = json!({"candidates":[{"content":{"parts":[{"text":"private thought","thought":true},{"functionCall":{"name":"f","args":{}}}]},"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":20,"cachedContentTokenCount":5,"candidatesTokenCount":3,"thoughtsTokenCount":4}});
        let candidates = GEMINI_DEBUG_SUMMARIZER.usage_candidates(&value);
        assert_eq!(candidates.len(), 1);
        assert_eq!(
            serde_json::from_str::<Value>(&candidates[0].raw_json).unwrap(),
            value["usageMetadata"]
        );
        let normalized = candidates[0].normalized_anthropic_usage.as_ref().unwrap();
        assert_eq!(normalized["input_tokens"], 15);
        assert_eq!(normalized["output_tokens"], 7);
        assert_eq!(normalized["cache_creation_input_tokens"], 0);
        let summary = GEMINI_DEBUG_SUMMARIZER.response_summary(&value);
        assert!(!summary.to_string().contains("private thought"));
        let mut stream = ExternalWireDebugSseSemanticSummary::default();
        GEMINI_DEBUG_SUMMARIZER.record_sse_value(&mut stream, 2, &value);
        assert_eq!(stream.first_semantic_output_event_index, Some(2));
        assert_eq!(stream.first_visible_text_event_index, None);
        assert_eq!(stream.tool_use_block_start_events, 1);
        assert_eq!(stream.last_stop_reason.as_deref(), Some("STOP"));
    }

    #[test]
    fn debug_summaries_reject_object_fields_and_truncate_raw_usage_on_utf8_boundaries() {
        let body = Bytes::from_static(br#"{"contents":[{"parts":[{"text":"private text"}]}],"generationConfig":{"maxOutputTokens":{"secret":"private nested"}}}"#);
        let request = GEMINI_DEBUG_SUMMARIZER.request_summary(&body);
        assert_eq!(request["maxOutputTokens"], Value::Null);
        assert_eq!(request["bodyBytes"], body.len());
        assert!(!request.to_string().contains("private"));
        let response = GEMINI_DEBUG_SUMMARIZER.response_summary(&json!({
            "modelVersion":{"secret":"private model"},
            "responseId":{"secret":"private response"},
            "error":{"status":{"secret":"private status"},"code":{"secret":"private code"},"message":"private error"},
        }));
        assert!(!response.to_string().contains("private"));
        let candidates = GEMINI_DEBUG_SUMMARIZER.usage_candidates(&json!({
            "usageMetadata":{"promptTokenCount":1,"opaque":"甲".repeat(2000)}
        }));
        assert_eq!(candidates.len(), 1);
        assert!(candidates[0].raw_json_truncated);
        assert!(candidates[0].raw_json.len() <= 4096);
        assert!(
            candidates[0]
                .raw_json
                .is_char_boundary(candidates[0].raw_json.len())
        );
    }
}
