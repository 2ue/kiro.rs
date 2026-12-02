//! Claude SSE 事件语义。

#[cfg(test)]
use bytes::Bytes;
use serde_json::Value;

use crate::common::contracts::stream::{ParsedStreamEvent, StreamEventSemantics};
use crate::platform::stream::StreamSemantics;

use super::errors::external_stream_payload_is_error;
use super::usage::{
    estimate_json_output_fragment_tokens, estimate_openai_choices_output_tokens,
    string_output_tokens,
};

pub(crate) fn inspect_stream_event(event: ParsedStreamEvent<'_>) -> StreamEventSemantics {
    let explicit_terminal = event
        .explicit_event_name
        .is_some_and(|name| name.eq_ignore_ascii_case("message_stop"));
    let explicit_commit = event.explicit_event_name.is_some_and(|name| {
        name.eq_ignore_ascii_case("content_block_start")
            || name.eq_ignore_ascii_case("message_stop")
    });
    let explicit_error = event
        .explicit_event_name
        .is_some_and(|name| name.eq_ignore_ascii_case("error"));
    StreamEventSemantics {
        has_first_output: event.value.is_some_and(external_sse_data_has_first_output),
        is_terminal: explicit_terminal
            || event.done
            || event.value.is_some_and(external_sse_data_is_terminal),
        is_error: event.explicit_error_event
            || explicit_error
            || event
                .value
                .is_some_and(|value| external_stream_payload_is_error(false, value)),
        commits_pre_output: explicit_commit
            || event.done
            || event
                .value
                .is_some_and(external_sse_data_commits_pre_output_stream),
        estimated_output_tokens: event
            .value
            .map(estimate_external_stream_data_output_tokens)
            .unwrap_or(0),
    }
}

pub(crate) fn external_sse_data_is_terminal(value: &Value) -> bool {
    match value.get("type").and_then(|value| value.as_str()) {
        Some("message_stop") => return true,
        Some("message_delta")
            if external_sse_stop_reason_is_set(value.pointer("/delta/stop_reason")) =>
        {
            return true;
        }
        _ => {}
    }
    value
        .get("choices")
        .and_then(|value| value.as_array())
        .is_some_and(|choices| {
            choices
                .iter()
                .any(|choice| external_sse_stop_reason_is_set(choice.get("finish_reason")))
        })
}

#[cfg(test)]
pub(crate) fn external_stream_chunk_has_first_output(chunk: &Bytes) -> bool {
    external_stream_first_output_index(chunk).is_some()
}

#[cfg(test)]
pub(crate) fn external_stream_first_output_index(chunk: &Bytes) -> Option<usize> {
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

#[cfg(test)]
pub(crate) fn count_external_stream_events(chunk: &Bytes) -> u32 {
    count_complete_sse_events(chunk.as_ref())
}

#[cfg(test)]
pub(crate) fn count_external_stream_events_before_first_output(chunk: &Bytes) -> u32 {
    let Some(index) = external_stream_first_output_index(chunk) else {
        return count_external_stream_events(chunk);
    };
    count_complete_sse_events(&chunk.as_ref()[..index])
}

#[cfg(test)]
pub(crate) fn estimate_external_stream_output_tokens(chunk: &Bytes) -> i32 {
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

#[cfg(test)]
pub(crate) fn estimate_external_stream_event_output_tokens(event: &str) -> i32 {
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

pub(crate) fn estimate_external_stream_data_output_tokens(value: &serde_json::Value) -> i32 {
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

pub(crate) fn estimate_external_content_block_output_tokens(block: &serde_json::Value) -> i32 {
    match block.get("type").and_then(|value| value.as_str()) {
        Some("text") => string_output_tokens(block.get("text")).unwrap_or(0),
        Some("thinking") => string_output_tokens(block.get("thinking")).unwrap_or(0),
        Some("redacted_thinking") => string_output_tokens(block.get("data")).unwrap_or(0),
        Some("tool_use" | "server_tool_use") => 1,
        _ => 0,
    }
}

pub(crate) fn estimate_external_delta_output_tokens(delta: &serde_json::Value) -> i32 {
    match delta.get("type").and_then(|value| value.as_str()) {
        Some("text_delta") => string_output_tokens(delta.get("text")).unwrap_or(0),
        Some("thinking_delta") => string_output_tokens(delta.get("thinking")).unwrap_or(0),
        Some("input_json_delta") => string_output_tokens(delta.get("partial_json")).unwrap_or(0),
        _ => 0,
    }
}

#[cfg(test)]
pub(crate) fn count_complete_sse_events(bytes: &[u8]) -> u32 {
    let mut count = 0u32;
    let mut offset = 0usize;
    while let Some((idx, delimiter_len)) = find_sse_event_delimiter(&bytes[offset..]) {
        count = count.saturating_add(1);
        offset = offset.saturating_add(idx).saturating_add(delimiter_len);
    }
    count
}

#[cfg(test)]
pub(crate) fn external_sse_event_has_first_output(event: &str) -> bool {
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

pub(crate) fn external_sse_data_has_first_output(value: &serde_json::Value) -> bool {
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
        Some("content_block_start") => value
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

#[cfg(test)]
pub(crate) fn external_stream_chunk_has_terminal_event(chunk: &Bytes) -> bool {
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

#[cfg(test)]
pub(crate) fn external_sse_event_is_terminal(event: &[u8]) -> bool {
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

pub(crate) fn external_sse_stop_reason_is_set(reason: Option<&serde_json::Value>) -> bool {
    reason
        .and_then(serde_json::Value::as_str)
        .is_some_and(|reason| !reason.trim().is_empty())
}

#[cfg(test)]
pub(crate) fn external_sse_event_name(event: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(event).ok()?;
    text.lines().find_map(|line| {
        line.trim_end_matches('\r')
            .strip_prefix("event:")
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(|value| value.to_ascii_lowercase())
    })
}

#[cfg(test)]
pub(crate) fn external_sse_event_is_error_event(event: &[u8]) -> bool {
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

#[cfg(test)]
pub(crate) fn external_sse_event_commits_pre_output_stream(event: &[u8]) -> bool {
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

pub(crate) fn external_sse_data_commits_pre_output_stream(value: &serde_json::Value) -> bool {
    match value.get("type").and_then(|value| value.as_str()) {
        Some("content_block_start" | "message_stop") => return true,
        Some("content_block_delta") if external_sse_data_has_first_output(value) => return true,
        _ => {}
    }
    external_sse_data_has_first_output(value) || openai_stream_data_commits_pre_output(value)
}

pub(crate) fn openai_stream_data_commits_pre_output(value: &serde_json::Value) -> bool {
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

pub(crate) fn external_stop_reason_from_value(value: &serde_json::Value) -> Option<String> {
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

pub(crate) fn normalize_external_stop_reason(reason: &str) -> Option<String> {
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

#[cfg(test)]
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

impl StreamSemantics for super::ClaudeAdapter {
    fn inspect(&self, event: ParsedStreamEvent<'_>) -> StreamEventSemantics {
        inspect_stream_event(event)
    }

    fn is_done_data(&self, data: &str) -> bool {
        data == "[DONE]"
    }

    fn estimate_output_tokens(&self, value: &Value) -> i32 {
        estimate_external_stream_data_output_tokens(value)
    }

    fn stop_reason(&self, value: &Value) -> Option<String> {
        external_stop_reason_from_value(value)
    }

    #[cfg(test)]
    fn has_first_output_chunk(&self, chunk: &Bytes) -> bool {
        external_stream_chunk_has_first_output(chunk)
    }

    #[cfg(test)]
    fn count_events(&self, chunk: &Bytes) -> u32 {
        count_external_stream_events(chunk)
    }

    #[cfg(test)]
    fn count_events_before_first_output(&self, chunk: &Bytes) -> u32 {
        count_external_stream_events_before_first_output(chunk)
    }

    #[cfg(test)]
    fn estimate_output_chunk(&self, chunk: &Bytes) -> i32 {
        estimate_external_stream_output_tokens(chunk)
    }

    #[cfg(test)]
    fn has_terminal_event_chunk(&self, chunk: &Bytes) -> bool {
        external_stream_chunk_has_terminal_event(chunk)
    }

    #[cfg(test)]
    fn is_terminal_event(&self, event: &[u8]) -> bool {
        external_sse_event_is_terminal(event)
    }

    #[cfg(test)]
    fn is_error_event(&self, event: &[u8]) -> bool {
        external_sse_event_is_error_event(event)
    }

    #[cfg(test)]
    fn commits_pre_output_event(&self, event: &[u8]) -> bool {
        external_sse_event_commits_pre_output_stream(event)
    }
}
