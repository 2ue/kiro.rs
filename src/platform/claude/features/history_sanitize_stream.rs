//! Claude 响应流中的历史污染净化与原子 thinking 缓冲。

use bytes::Bytes;
use serde_json::Value;

use crate::common::contracts::sse::{
    ParsedSseEvent, SseDataLine, SseJoinedValue, SseLine, SseRewriteStyle,
};
use crate::common::public_error as envelope;
use crate::platform::stream::StreamTransform;

use super::history_sanitize::{RESPONSE_PROTOCOL_CONTAMINATION_DETAIL, ToolTranscriptSanitizer};

const ACCOUNT_MAX_SSE_EVENT_BUFFER_BYTES: usize = 1024 * 1024;

#[cfg(test)]
std::thread_local! {
    static LEGACY_JSON_PARSES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[derive(Clone, Copy)]
enum HistoryValueSlot {
    None,
    Line(usize),
    Separate,
}

struct HistoryEvent {
    bytes: Bytes,
    parsed: Option<ParsedSseEvent>,
    value: Option<Value>,
    value_slot: HistoryValueSlot,
    wire_len: usize,
}

impl HistoryEvent {
    #[cfg(test)]
    fn from_bytes(bytes: &[u8]) -> Self {
        Self {
            bytes: Bytes::copy_from_slice(bytes),
            parsed: None,
            value: external_sse_data_value(bytes),
            value_slot: HistoryValueSlot::None,
            wire_len: bytes.len(),
        }
    }

    fn from_parsed(mut event: ParsedSseEvent) -> Self {
        debug_assert!(
            !event.dirty || event.rendered.is_some(),
            "dispatch must cache rewritten bytes before history buffering"
        );
        let bytes = event.rendered.as_ref().unwrap_or(&event.original).clone();
        let wire_len = bytes.len();
        let (value, value_slot) = match &mut event.joined {
            SseJoinedValue::None => (None, HistoryValueSlot::None),
            SseJoinedValue::Pending => {
                unreachable!("history input requires a materialized joined value")
            }
            SseJoinedValue::Line(index) => (
                event.lines[*index]
                    .data
                    .as_mut()
                    .and_then(|data| data.value.take()),
                HistoryValueSlot::Line(*index),
            ),
            SseJoinedValue::Separate(value) => (value.take(), HistoryValueSlot::Separate),
        };
        Self {
            bytes,
            parsed: Some(event),
            value,
            value_slot,
            wire_len,
        }
    }

    fn rewrite(mut self) -> Self {
        let Some(value) = self.value.as_ref() else {
            return self;
        };
        let Some(event) = self.parsed.as_mut() else {
            self.bytes = Bytes::from(rewrite_external_sse_data_value(&self.bytes, value));
            self.wire_len = self.bytes.len();
            return self;
        };
        let Some(first) = event.lines.iter().position(|line| {
            if line.dropped {
                return false;
            }
            let Some(data) = line.data.as_ref() else {
                return false;
            };
            if data.rewrite_style.is_some() {
                return true;
            }
            std::str::from_utf8(&event.original[data.data_range.clone()])
                .is_ok_and(|data| !data.trim().is_empty() && data.trim() != "[DONE]")
        }) else {
            return self;
        };
        let data = event.lines[first]
            .data
            .as_mut()
            .expect("selected data line");
        data.rewrite_style = Some(match data.rewrite_style {
            Some(SseRewriteStyle::FixedSpace) => SseRewriteStyle::FixedSpace,
            _ => SseRewriteStyle::PreserveWhitespace,
        });
        for line in &mut event.lines[first + 1..] {
            if line.data.is_some() {
                line.dropped = true;
            }
        }
        event.joined = SseJoinedValue::Line(first);
        event.dirty = true;
        event.rendered = None;
        self.value_slot = HistoryValueSlot::Line(first);
        self
    }

    fn synthetic(name: &str, value: Value) -> Self {
        let event_line = format!("event: {name}\n");
        let data = value.to_string();
        let data_start = event_line.len() + "data: ".len();
        let data_end = data_start + data.len();
        let bytes = Bytes::from(format!("{event_line}data: {data}\n\n"));
        let event = ParsedSseEvent {
            original: bytes.clone(),
            lines: vec![
                SseLine {
                    original_range: 0..event_line.len(),
                    body_range: 0..event_line.len() - 1,
                    ending_range: event_line.len() - 1..event_line.len(),
                    data: None,
                    dropped: false,
                },
                SseLine {
                    original_range: event_line.len()..data_end + 1,
                    body_range: event_line.len()..data_end,
                    ending_range: data_end..data_end + 1,
                    data: Some(SseDataLine {
                        data_range: data_start - 1..data_end,
                        leading_whitespace_range: data_start - 1..data_start,
                        value: None,
                        rewrite_style: None,
                    }),
                    dropped: false,
                },
                SseLine {
                    original_range: data_end + 1..data_end + 2,
                    body_range: data_end + 1..data_end + 1,
                    ending_range: data_end + 1..data_end + 2,
                    data: None,
                    dropped: false,
                },
            ],
            joined: SseJoinedValue::Line(1),
            event_name_range: Some("event: ".len().."event: ".len() + name.len()),
            valid_utf8: true,
            lossy_diagnostics: None,
            dirty: false,
            rendered: None,
            #[cfg(test)]
            json_parse_count: 0,
        };
        Self {
            wire_len: bytes.len(),
            bytes,
            parsed: Some(event),
            value: Some(value),
            value_slot: HistoryValueSlot::Line(1),
        }
    }

    #[cfg(test)]
    fn into_bytes(self) -> Vec<u8> {
        self.bytes.to_vec()
    }

    fn into_parsed(mut self) -> ParsedSseEvent {
        let mut event = self
            .parsed
            .take()
            .expect("a history stream uses one input representation for its lifetime");
        match self.value_slot {
            HistoryValueSlot::None => {}
            HistoryValueSlot::Line(index) => {
                event.lines[index].data.as_mut().expect("value line").value = self.value;
            }
            HistoryValueSlot::Separate => event.joined = SseJoinedValue::Separate(self.value),
        }
        event
    }
}

pub(crate) struct ExternalAnthropicTranscriptState {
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
    events: Vec<HistoryEvent>,
    content: String,
    integrity_values: Vec<String>,
    buffered_bytes: usize,
    overflow: bool,
}

impl ExternalBufferedThinkingBlock {
    fn new(kind: ExternalBufferedThinkingKind, event: HistoryEvent, content: Option<&str>) -> Self {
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
            || self.buffered_bytes.saturating_add(bytes) > ACCOUNT_MAX_SSE_EVENT_BUFFER_BYTES
        {
            if !self.overflow {
                tracing::warn!(
                    buffered_bytes = self.buffered_bytes.saturating_add(bytes),
                    max_buffered_bytes = ACCOUNT_MAX_SSE_EVENT_BUFFER_BYTES,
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

    fn push_event(&mut self, event: HistoryEvent) {
        if self.reserve(event.wire_len) {
            self.events.push(event);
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
    pub(crate) fn new_with_error_context(
        known_tool_names: impl IntoIterator<Item = String>,
        request_id: Option<String>,
        error_id: Option<String>,
    ) -> Self {
        let known_tool_names = known_tool_names.into_iter().collect::<Vec<_>>();
        Self {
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

    #[cfg(test)]
    pub(crate) fn process(&mut self, event: &[u8]) -> Vec<u8> {
        if self.fatal {
            return Vec::new();
        }
        self.process_event(HistoryEvent::from_bytes(event))
            .into_iter()
            .flat_map(HistoryEvent::into_bytes)
            .collect()
    }

    pub(crate) fn process_parsed(&mut self, event: ParsedSseEvent) -> Vec<ParsedSseEvent> {
        if self.fatal {
            return Vec::new();
        }
        self.process_event(HistoryEvent::from_parsed(event))
            .into_iter()
            .map(HistoryEvent::into_parsed)
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn finish(&mut self) -> Vec<u8> {
        self.finish_events()
            .into_iter()
            .flat_map(HistoryEvent::into_bytes)
            .collect()
    }

    pub(crate) fn finish_parsed(&mut self) -> Vec<ParsedSseEvent> {
        self.finish_events()
            .into_iter()
            .map(HistoryEvent::into_parsed)
            .collect()
    }

    fn process_event(&mut self, mut event: HistoryEvent) -> Vec<HistoryEvent> {
        if self.fatal {
            return Vec::new();
        }
        let Some(value) = event.value.as_ref() else {
            return vec![event];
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
                        .flatten()
                        .map(str::to_string);
                    let integrity = (delta_type == Some("signature_delta"))
                        .then(|| {
                            value
                                .pointer("/delta/signature")
                                .and_then(serde_json::Value::as_str)
                        })
                        .flatten()
                        .map(str::to_string);
                    let overflow = {
                        let block = self
                            .buffered_thinking
                            .as_mut()
                            .expect("buffered thinking exists");
                        block.push_event(event);
                        if let Some(content) = content {
                            block.push_content(&content);
                        }
                        if let Some(integrity) = integrity {
                            block.push_integrity_value(&integrity);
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
                    out.extend(self.process_event(event));
                    return out;
                }
                "ping" => return vec![event],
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
                            event.value.as_mut().expect("history value")["content_block"]["text"] =
                                serde_json::Value::String(safe);
                            out.push(event.rewrite());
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
                    let content = content.map(str::to_string);
                    let signature = value
                        .pointer("/content_block/signature")
                        .and_then(serde_json::Value::as_str)
                        .filter(|signature| !signature.is_empty())
                        .map(str::to_string);
                    let mut buffered =
                        ExternalBufferedThinkingBlock::new(kind, event, content.as_deref());
                    if let Some(signature) = signature {
                        buffered.push_integrity_value(&signature);
                    }
                    if buffered.overflow {
                        return self.fail_atomic_thinking_buffer();
                    }
                    self.buffered_thinking = Some(buffered);
                    return out;
                }
                out.push(event);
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
                    return vec![event];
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
                    return vec![event];
                }
                event.value.as_mut().expect("history value")["delta"]["text"] =
                    serde_json::Value::String(safe);
                vec![event.rewrite()]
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
                            event.value.as_mut().expect("history value")["delta"]["thinking"] =
                                serde_json::Value::String(safe);
                            out.push(event.rewrite());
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
                    _ => out.push(event),
                }
                out
            }
            "content_block_stop" => {
                let mut out = self.flush_segment(false);
                if self.fatal {
                    return out;
                }
                self.reset_text_block();
                out.push(event);
                out
            }
            "message_delta" | "message_stop" | "error" => {
                let mut out = self.flush_segment(true);
                if self.fatal {
                    return out;
                }
                self.reset_text_block();
                out.push(event);
                out
            }
            _ => vec![event],
        }
    }

    fn finish_events(&mut self) -> Vec<HistoryEvent> {
        if self.fatal {
            return Vec::new();
        }
        let mut out = self.finish_buffered_thinking(false);
        out.extend(self.flush_segment(true));
        self.reset_text_block();
        out
    }

    fn finish_buffered_thinking(&mut self, complete: bool) -> Vec<HistoryEvent> {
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
        block.events
    }

    fn fail_atomic_thinking_buffer(&mut self) -> Vec<HistoryEvent> {
        const DETAIL: &str = "external thinking block exceeded bounded atomic buffer";
        self.fail_with_processing_error(DETAIL)
    }

    fn fail_protocol_contamination(&mut self) -> Vec<HistoryEvent> {
        self.fail_with_processing_error(RESPONSE_PROTOCOL_CONTAMINATION_DETAIL)
    }

    fn fail_with_processing_error(&mut self, detail: &str) -> Vec<HistoryEvent> {
        self.buffered_thinking = None;
        self.fatal = true;
        self.pending_fatal_error = Some(detail.to_string());
        vec![external_safe_processing_error_event(
            self.request_id.as_deref(),
            self.error_id.as_deref(),
        )]
    }

    pub(crate) fn take_pending_fatal_error(&mut self) -> Option<String> {
        self.pending_fatal_error.take()
    }

    fn flush_segment(&mut self, finish: bool) -> Vec<HistoryEvent> {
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
            out.push(external_text_delta_event(index, &pending));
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

#[cfg(test)]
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
        .then(|| {
            #[cfg(test)]
            LEGACY_JSON_PARSES.with(|count| count.set(count.get() + 1));
            serde_json::from_str::<serde_json::Value>(data).ok()
        })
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

fn external_text_delta_event(index: u64, text: &str) -> HistoryEvent {
    let value = serde_json::json!({
        "type": "content_block_delta",
        "index": index,
        "delta": {"type": "text_delta", "text": text},
    });
    HistoryEvent::synthetic("content_block_delta", value)
}

fn external_safe_processing_error_event(
    request_id: Option<&str>,
    error_id: Option<&str>,
) -> HistoryEvent {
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
    HistoryEvent::synthetic("error", value)
}

impl StreamTransform for ExternalAnthropicTranscriptState {
    #[cfg(test)]
    fn process(&mut self, event: &[u8]) -> Vec<u8> {
        ExternalAnthropicTranscriptState::process(self, event)
    }

    #[cfg(test)]
    fn finish(&mut self) -> Vec<u8> {
        ExternalAnthropicTranscriptState::finish(self)
    }

    fn process_parsed(&mut self, event: ParsedSseEvent) -> Vec<ParsedSseEvent> {
        ExternalAnthropicTranscriptState::process_parsed(self, event)
    }

    fn finish_parsed(&mut self) -> Vec<ParsedSseEvent> {
        ExternalAnthropicTranscriptState::finish_parsed(self)
    }

    fn take_pending_fatal_error(&mut self) -> Option<String> {
        ExternalAnthropicTranscriptState::take_pending_fatal_error(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dispatch::sse;
    use serde_json::json;

    fn event(kind: &str, value: Value) -> Bytes {
        Bytes::from(format!("event: {kind}\ndata: {value}\n\n"))
    }

    fn state() -> ExternalAnthropicTranscriptState {
        ExternalAnthropicTranscriptState::new_with_error_context(
            ["Bash".to_string()],
            Some("req_history".to_string()),
            Some("err_history".to_string()),
        )
    }

    fn compare_bytes_and_parsed(events: &[Bytes]) -> (Vec<Vec<u8>>, Vec<ParsedSseEvent>) {
        let mut legacy = state();
        let mut parsed = state();
        let mut legacy_outputs = Vec::new();
        let mut parsed_outputs = Vec::new();
        LEGACY_JSON_PARSES.with(|count| count.set(0));
        for bytes in events {
            legacy_outputs.push(legacy.process(bytes));
        }
        legacy_outputs.push(legacy.finish());
        assert!(LEGACY_JSON_PARSES.with(|count| count.get()) > 0);
        LEGACY_JSON_PARSES.with(|count| count.set(0));
        for bytes in events {
            let input = sse::parse(bytes.clone());
            parsed_outputs.extend(parsed.process_parsed(input));
        }
        parsed_outputs.extend(parsed.finish_parsed());
        assert_eq!(LEGACY_JSON_PARSES.with(|count| count.get()), 0);
        let parsed_bytes = parsed_outputs
            .iter_mut()
            .flat_map(|output| sse::render(output).to_vec())
            .collect::<Vec<_>>();
        assert_eq!(legacy_outputs.concat(), parsed_bytes);
        assert_eq!(
            legacy.take_pending_fatal_error(),
            parsed.take_pending_fatal_error()
        );
        (legacy_outputs, parsed_outputs)
    }

    #[test]
    fn parsed_content_reuses_value_storage_without_calling_the_legacy_parser() {
        let bytes = event(
            "content_block_delta",
            json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"visible reply"}}),
        );
        let input = sse::parse(bytes.clone());
        let text_pointer = input.joined_value().unwrap()["delta"]["text"]
            .as_str()
            .unwrap()
            .as_ptr();
        assert_eq!(input.json_parse_count, 1);
        LEGACY_JSON_PARSES.with(|count| count.set(0));
        let mut outputs = state().process_parsed(input);
        assert_eq!(outputs.len(), 1);
        assert_eq!(outputs[0].json_parse_count, 1);
        assert_eq!(
            outputs[0].joined_value().unwrap()["delta"]["text"]
                .as_str()
                .unwrap()
                .as_ptr(),
            text_pointer
        );
        assert_eq!(sse::render(&mut outputs[0]).as_ptr(), bytes.as_ptr());
        assert_eq!(LEGACY_JSON_PARSES.with(|count| count.get()), 0);
    }

    #[test]
    fn parsed_atomic_thinking_keeps_all_cached_events_and_ping_order() {
        let events = vec![
            event(
                "content_block_start",
                json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}),
            ),
            event(
                "content_block_delta",
                json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"clean reasoning"}}),
            ),
            event("ping", json!({"type":"ping"})),
            event(
                "content_block_delta",
                json!({"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"signed-value"}}),
            ),
            event(
                "content_block_stop",
                json!({"type":"content_block_stop","index":0}),
            ),
        ];
        let (_, mut outputs) = compare_bytes_and_parsed(&events);
        assert_eq!(outputs.len(), events.len());
        let expected_order = [2, 0, 1, 3, 4];
        for (output, index) in outputs.iter_mut().zip(expected_order) {
            assert_eq!(output.json_parse_count, 1);
            assert_eq!(sse::render(output).as_ptr(), events[index].as_ptr());
        }
    }

    #[test]
    fn parsed_history_rewrite_preserves_multiline_format_and_fixed_space_style() {
        for bytes in [
            Bytes::from_static(b"event: content_block_delta\r\ndata: \r\ndata:\t{\"type\":\"content_block_delta\",\"index\":0,\r\ndata: \"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"clean\"}}\r\ndata:\r\n: tail\r\n\r\n"),
            event("content_block_delta", json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"clean"}})),
        ] {
            let mut input = sse::parse(bytes);
            if input.data_values().count() == 1 {
                let (index, value) = input.data_values().next().map(|(index, value)| (index, value.clone())).unwrap();
                assert!(sse::write_line_json(&mut input, index, value, SseRewriteStyle::FixedSpace));
            }
            let wire = sse::render(&mut input);
            let mut legacy = state();
            let expected = legacy.process(&wire);
            LEGACY_JSON_PARSES.with(|count| count.set(0));
            let mut actual = state().process_parsed(input);
            assert_eq!(actual.len(), 1);
            assert_eq!(sse::render(&mut actual[0]).as_ref(), expected.as_slice());
            assert_eq!(actual[0].joined_value().unwrap()["delta"]["thinking"], "clean");
            assert_eq!(LEGACY_JSON_PARSES.with(|count| count.get()), 0);
        }
    }

    #[test]
    fn parsed_eof_flush_and_fatal_error_are_synthetic_with_zero_parses() {
        for text in ["user Cont", "user Continue\n\nBa"] {
            let events = vec![
                event(
                    "content_block_start",
                    json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
                ),
                event(
                    "content_block_delta",
                    json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":text}}),
                ),
            ];
            let (_, outputs) = compare_bytes_and_parsed(&events);
            let synthetic = outputs.last().expect("EOF flush or error");
            assert_eq!(synthetic.json_parse_count, 0);
            assert!(synthetic.joined_value().is_some());
            if text.ends_with("Ba") {
                assert_eq!(synthetic.joined_value().unwrap()["type"], "error");
                assert_eq!(
                    synthetic.joined_value().unwrap()["request_id"],
                    "req_history"
                );
            }
        }
    }

    #[test]
    fn parsed_atomic_limit_uses_current_rendered_length_and_exact_legacy_boundary() {
        let mut input = sse::parse(event(
            "content_block_start",
            json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}),
        ));
        let (index, mut value) = input
            .data_values()
            .next()
            .map(|(index, value)| (index, value.clone()))
            .unwrap();
        value["extra"] = Value::String("x".repeat(4096));
        assert!(sse::write_line_json(
            &mut input,
            index,
            value,
            SseRewriteStyle::FixedSpace
        ));
        let wire = sse::render(&mut input);
        assert!(wire.len() > input.original.len());
        let mut legacy = ExternalBufferedThinkingBlock::new(
            ExternalBufferedThinkingKind::Thinking,
            HistoryEvent::from_bytes(&wire),
            None,
        );
        let mut parsed = ExternalBufferedThinkingBlock::new(
            ExternalBufferedThinkingKind::Thinking,
            HistoryEvent::from_parsed(input),
            None,
        );
        let content = "x".repeat(ACCOUNT_MAX_SSE_EVENT_BUFFER_BYTES - wire.len());
        legacy.push_content(&content);
        parsed.push_content(&content);
        assert!(!legacy.overflow);
        assert!(!parsed.overflow);
        assert_eq!(legacy.buffered_bytes, ACCOUNT_MAX_SSE_EVENT_BUFFER_BYTES);
        assert_eq!(parsed.buffered_bytes, legacy.buffered_bytes);
        legacy.push_integrity_value("x");
        parsed.push_integrity_value("x");
        assert!(legacy.overflow);
        assert!(parsed.overflow);
        assert!(legacy.events.is_empty());
        assert!(parsed.events.is_empty());
    }

    #[test]
    fn parsed_atomic_overflow_and_pollution_match_bytes_and_stop_later_output() {
        for text in [
            "x".repeat(ACCOUNT_MAX_SSE_EVENT_BUFFER_BYTES + 1),
            "safe\nuser Continue\n\nBash: hidden".to_string(),
        ] {
            let events = vec![
                event(
                    "content_block_start",
                    json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}),
                ),
                event(
                    "content_block_delta",
                    json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":text}}),
                ),
                event(
                    "content_block_stop",
                    json!({"type":"content_block_stop","index":0}),
                ),
                event("message_stop", json!({"type":"message_stop"})),
            ];
            let (_, outputs) = compare_bytes_and_parsed(&events);
            assert_eq!(outputs.len(), 1);
            assert_eq!(outputs[0].json_parse_count, 0);
            assert_eq!(outputs[0].joined_value().unwrap()["type"], "error");
        }
    }

    #[test]
    fn parsed_incomplete_signed_block_and_invalid_utf8_keep_legacy_behavior() {
        let events = vec![
            event(
                "content_block_start",
                json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":"unfinished","signature":"sig"}}),
            ),
            Bytes::from_static(b"data: \xff\n\n"),
        ];
        let (_, mut outputs) = compare_bytes_and_parsed(&events);
        assert_eq!(outputs.len(), 1);
        assert_eq!(sse::render(&mut outputs[0]).as_ref(), b"data: \xff\n\n");
    }
    #[test]
    fn parsed_empty_and_done_prefixes_match_legacy_join_scope() {
        for prefix in [
            "",
            "data: \r\n",
            "data:\t\r\n",
            "data: [DONE]\r\n",
            "data: \"[DONE]\"\r\n",
        ] {
            for suffix in ["", "data:\r\n", "data: [DONE]\r\n"] {
                let bytes = Bytes::from(format!(
                    "event: content_block_delta\r\n{prefix}data: {{\"type\":\"content_block_delta\",\"index\":0,\"delta\":{{\"type\":\"thinking_delta\",\"thinking\":\"clean\"}}}}\r\n{suffix}\r\n"
                ));
                let (_, mut output) = compare_bytes_and_parsed(std::slice::from_ref(&bytes));
                assert_eq!(output.len(), 1);
                if prefix.contains("[DONE]") || suffix.contains("[DONE]") {
                    assert_eq!(sse::render(&mut output[0]), bytes);
                    assert!(output[0].joined_value().is_none());
                }
            }
        }
    }
}

#[cfg(test)]
mod lossy_diagnostic_cache_tests {
    use super::*;
    use crate::dispatch::sse;
    use std::sync::Arc;

    #[test]
    fn history_passthrough_preserves_the_lossy_diagnostic_cache_and_strict_values() {
        let original = Bytes::from_static(
            b"event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"bad \xff text\"}}\n\n",
        );
        let mut event = sse::parse(original.clone());
        sse::ensure_lossy_diagnostics(&mut event, |data| data == "[DONE]");
        let cache = event.lossy_diagnostics.as_ref().unwrap().clone();
        let mut state = ExternalAnthropicTranscriptState::new_with_error_context(
            Vec::<String>::new(),
            None,
            None,
        );
        let mut outputs = state.process_parsed(event);
        assert_eq!(outputs.len(), 1);
        assert!(Arc::ptr_eq(
            &cache,
            outputs[0].lossy_diagnostics.as_ref().unwrap()
        ));
        assert_eq!(outputs[0].data_values().count(), 0);
        assert!(outputs[0].joined_value().is_none());
        assert_eq!(sse::render(&mut outputs[0]), original);
    }
}
