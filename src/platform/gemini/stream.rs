#[cfg(test)]
use bytes::Bytes;
use serde_json::Value;

use crate::common::contracts::stream::{ParsedStreamEvent, StreamEventSemantics};
use crate::platform::stream::StreamSemantics;

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct GeminiStreamSemantics;

pub(crate) static GEMINI_STREAM_SEMANTICS: GeminiStreamSemantics = GeminiStreamSemantics;

/// Gemini 的响应会内联图片：整张图连同签名是流里的一个事件，也是非流式响应体的主体。
/// 实测一张 1024×1024 的图约 1.5 MB，按像素数估到 4K 是二十几 MB。
/// 单个流事件和非流式响应体都按这个数封顶。
pub(crate) const MAX_RESPONSE_PAYLOAD_BYTES: usize = 32 * 1024 * 1024;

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

fn non_empty(value: Option<&Value>) -> Option<&str> {
    value
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
}

pub(crate) fn stop_reason(value: &Value) -> Option<String> {
    candidates(value)
        .find_map(|candidate| non_empty(candidate.get("finishReason")))
        .or_else(|| non_empty(value.pointer("/promptFeedback/blockReason")))
        .map(str::to_string)
}

pub(crate) fn is_terminal(value: &Value) -> bool {
    stop_reason(value).is_some()
}

fn has_output(value: &Value) -> bool {
    is_terminal(value)
        || parts(value).any(|part| {
            non_empty(part.get("text")).is_some()
                || [
                    "functionCall",
                    "executableCode",
                    "codeExecutionResult",
                    "inlineData",
                    "fileData",
                ]
                .iter()
                .any(|key| part.get(*key).is_some_and(|value| !value.is_null()))
        })
}

pub(crate) fn estimate_output(value: &Value) -> i32 {
    parts(value).fold(0_i32, |sum, part| {
        let text = part.get("text").and_then(Value::as_str).map_or(0, |text| {
            crate::common::tokens::count_tokens(text).min(i32::MAX as u64) as i32
        });
        let call = i32::from(
            part.get("functionCall")
                .is_some_and(|value| !value.is_null()),
        );
        sum.saturating_add(text).saturating_add(call)
    })
}

impl StreamSemantics for GeminiStreamSemantics {
    fn max_event_bytes(&self) -> Option<usize> {
        Some(MAX_RESPONSE_PAYLOAD_BYTES)
    }
    fn downstream_encoder(
        &self,
        facts: &crate::common::contracts::facts::RequestFacts,
    ) -> Option<Box<dyn crate::common::contracts::stream::DownstreamStreamEncoder>> {
        super::request_cache::source(facts.platform_cache.as_ref())
            .filter(|cache| cache.endpoint.stream)
            .map(|cache| {
                if cache.endpoint.downstream_sse {
                    Box::new(super::sse_encoder::GeminiSseEncoder::default())
                        as Box<dyn crate::common::contracts::stream::DownstreamStreamEncoder>
                } else {
                    Box::new(super::array_encoder::GeminiArrayEncoder::default())
                        as Box<dyn crate::common::contracts::stream::DownstreamStreamEncoder>
                }
            })
    }
    fn allows_keepalive(&self, _facts: &crate::common::contracts::facts::RequestFacts) -> bool {
        false
    }
    fn stop_after_error_event(&self) -> bool {
        true
    }
    fn requires_terminal_before_eof(&self) -> bool {
        true
    }
    fn allows_incomplete_eof_event(&self) -> bool {
        false
    }
    fn uses_joined_data(&self) -> bool {
        true
    }
    fn inspect(&self, event: ParsedStreamEvent<'_>) -> StreamEventSemantics {
        let Some(value) = event.value else {
            return StreamEventSemantics::default();
        };
        let first = has_output(value);
        StreamEventSemantics {
            has_first_output: first,
            is_terminal: is_terminal(value),
            is_error: value.get("error").is_some_and(Value::is_object),
            commits_pre_output: first,
            estimated_output_tokens: estimate_output(value),
        }
    }

    fn is_done_data(&self, data: &str) -> bool {
        data.trim() == "[DONE]"
    }

    fn estimate_output_tokens(&self, value: &Value) -> i32 {
        estimate_output(value)
    }
    fn stop_reason(&self, value: &Value) -> Option<String> {
        stop_reason(value)
    }

    #[cfg(test)]
    fn has_first_output_chunk(&self, chunk: &Bytes) -> bool {
        test_events(chunk)
            .into_iter()
            .any(|event| inspect_bytes(event).has_first_output)
    }
    #[cfg(test)]
    fn count_events(&self, chunk: &Bytes) -> u32 {
        test_events(chunk).len().min(u32::MAX as usize) as u32
    }
    #[cfg(test)]
    fn count_events_before_first_output(&self, chunk: &Bytes) -> u32 {
        test_events(chunk)
            .into_iter()
            .take_while(|event| !inspect_bytes(event).has_first_output)
            .count()
            .min(u32::MAX as usize) as u32
    }
    #[cfg(test)]
    fn estimate_output_chunk(&self, chunk: &Bytes) -> i32 {
        test_events(chunk).into_iter().fold(0_i32, |sum, event| {
            sum.saturating_add(inspect_bytes(event).estimated_output_tokens)
        })
    }
    #[cfg(test)]
    fn has_terminal_event_chunk(&self, chunk: &Bytes) -> bool {
        test_events(chunk)
            .into_iter()
            .any(|event| inspect_bytes(event).is_terminal)
    }
    #[cfg(test)]
    fn is_terminal_event(&self, event: &[u8]) -> bool {
        inspect_bytes(event).is_terminal
    }
    #[cfg(test)]
    fn is_error_event(&self, event: &[u8]) -> bool {
        inspect_bytes(event).is_error
    }
    #[cfg(test)]
    fn commits_pre_output_event(&self, event: &[u8]) -> bool {
        inspect_bytes(event).commits_pre_output
    }
}

#[cfg(test)]
fn test_events(mut bytes: &[u8]) -> Vec<&[u8]> {
    let mut events = Vec::new();
    while let Some((index, length)) = crate::dispatch::sse::find_sse_event_delimiter(bytes) {
        let end = index + length;
        events.push(&bytes[..end]);
        bytes = &bytes[end..];
    }
    events
}

#[cfg(test)]
fn inspect_bytes(event: &[u8]) -> StreamEventSemantics {
    let Ok(text) = std::str::from_utf8(event) else {
        return StreamEventSemantics::default();
    };
    let data = text
        .lines()
        .filter_map(|line| {
            let line = line.trim_end_matches('\r');
            if line == "data" {
                Some("")
            } else {
                line.strip_prefix("data:")
                    .map(|data| data.strip_prefix(' ').unwrap_or(data))
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    let value = serde_json::from_str::<Value>(&data).ok();
    GEMINI_STREAM_SEMANTICS.inspect(ParsedStreamEvent {
        explicit_event_name: None,
        explicit_error_event: false,
        value: value.as_ref(),
        done: GEMINI_STREAM_SEMANTICS.is_done_data(&data),
    })
}

#[cfg(test)]
#[path = "tests/stream.rs"]
mod tests;
