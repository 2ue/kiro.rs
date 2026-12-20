//! SSE variant of the Kiro upstream stream decoder.
//!
//! Kiro's `POST /v1/responses` endpoint answers with a text/event-stream of
//! OpenAI Responses events instead of the legacy AWS Event Stream. The rest of
//! the crate consumes the legacy high-level events (`assistantResponseEvent`,
//! `toolUseEvent`, `reasoningContentEvent`, `metadataEvent`, `meteringEvent`,
//! `contextUsageEvent`). This module translates one into the other and yields
//! [`Frame`]s so every existing consumer keeps working unchanged.
//!
//! The translation is stateful: tool names arrive on `response.output_item.added`
//! while their argument fragments arrive later, and the encrypted reasoning
//! signature only exists on the finished item.

use std::collections::{HashMap, HashSet, VecDeque};

use bytes::BytesMut;
use serde_json::{Map, Value};

use super::error::ParseResult;
use super::frame::Frame;
use super::header::{HeaderValue, Headers};

const MAX_SSE_LINE_BYTES: usize = 64 * 1024 * 1024;

#[derive(Default)]
struct ToolRef {
    name: String,
    call_id: String,
}

/// Mutable translation state shared across every SSE block of one response.
#[derive(Default)]
pub struct SseState {
    tools: HashMap<i64, ToolRef>,
    stopped: HashSet<i64>,
    emitted_calls: HashSet<i64>,
    sent_arguments: HashMap<i64, String>,
    signed_reasoning: HashSet<String>,
    text_deltas: bool,
    reasoning_deltas: bool,
    completed: bool,
    saw_event: bool,
    /// Frames translated from one SSE block but not yielded yet.
    pending: VecDeque<Frame>,
}

impl SseState {
    pub fn new() -> Self {
        Self::default()
    }
}

/// Parse and translate the next complete SSE block in `buffer`.
///
/// `Ok(None)` means the buffer does not hold a complete block yet.
/// Complete blocks that translate to no legacy event are consumed silently.
pub fn decode_next(buffer: &mut BytesMut, state: &mut SseState) -> ParseResult<Option<Frame>> {
    if let Some(frame) = state.pending.pop_front() {
        return Ok(Some(frame));
    }
    loop {
        let Some((block_len, delimiter_len)) = next_block(buffer) else {
            return Ok(None);
        };
        let block = buffer.split_to(block_len + delimiter_len);
        let text = String::from_utf8_lossy(&block[..block_len]).to_string();
        let mut frames = translate_block(&text, state)?;
        if !frames.is_empty() {
            let first = frames.remove(0);
            state.pending.extend(frames);
            return Ok(Some(first));
        }
        if buffer.is_empty() {
            return Ok(None);
        }
    }
}

/// Length of the next event block plus the blank-line delimiter that follows it.
fn next_block(buffer: &BytesMut) -> Option<(usize, usize)> {
    let bytes = buffer.as_ref();
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'\n' => {
                if index + 1 < bytes.len() && bytes[index + 1] == b'\n' {
                    return Some((index, 2));
                }
                if index + 2 < bytes.len() && bytes[index + 1] == b'\r' && bytes[index + 2] == b'\n'
                {
                    return Some((index, 3));
                }
            }
            _ => {}
        }
        index += 1;
    }
    // A block that never terminates still has to be bounded.
    (bytes.len() > MAX_SSE_LINE_BYTES).then_some((bytes.len(), 0))
}

fn translate_block(block: &str, state: &mut SseState) -> ParseResult<Vec<Frame>> {
    let mut event_name: Option<String> = None;
    let mut data_lines: Vec<&str> = Vec::new();
    for line in block.lines() {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.is_empty() || line.starts_with(':') {
            continue;
        }
        if let Some(rest) = line.strip_prefix("event:") {
            event_name = Some(rest.trim().to_string());
        } else if let Some(rest) = line.strip_prefix("data:") {
            data_lines.push(rest.strip_prefix(' ').unwrap_or(rest));
        }
    }
    if data_lines.is_empty() {
        return Ok(Vec::new());
    }
    let data = data_lines.join("\n");
    if data.trim() == "[DONE]" {
        return Ok(Vec::new());
    }
    let Ok(value) = serde_json::from_str::<Value>(&data) else {
        return Ok(Vec::new());
    };
    let event = value
        .get("type")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or(event_name)
        .unwrap_or_else(|| "message".to_string());
    state.saw_event = true;
    Ok(translate_event(&event, &value, state))
}

fn translate_event(event: &str, value: &Value, state: &mut SseState) -> Vec<Frame> {
    match event {
        "response.output_text.delta" => {
            let delta = value.get("delta").and_then(Value::as_str).unwrap_or("");
            if delta.is_empty() {
                return Vec::new();
            }
            state.text_deltas = true;
            vec![event_frame(
                "assistantResponseEvent",
                Value::Object(Map::from_iter([(
                    "content".to_string(),
                    Value::String(delta.to_string()),
                )])),
            )]
        }
        "response.reasoning_text.delta" => {
            let delta = value.get("delta").and_then(Value::as_str).unwrap_or("");
            if delta.is_empty() {
                return Vec::new();
            }
            state.reasoning_deltas = true;
            vec![event_frame(
                "reasoningContentEvent",
                Value::Object(Map::from_iter([(
                    "text".to_string(),
                    Value::String(delta.to_string()),
                )])),
            )]
        }
        "response.output_item.added" => {
            let Some(item) = value.get("item") else {
                return Vec::new();
            };
            if item.get("type").and_then(Value::as_str) != Some("function_call") {
                return Vec::new();
            }
            let index = value
                .get("output_index")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            let name = item.get("name").and_then(Value::as_str).unwrap_or("");
            let call_id = item
                .get("call_id")
                .and_then(Value::as_str)
                .or_else(|| item.get("id").and_then(Value::as_str))
                .unwrap_or("");
            state.tools.insert(
                index,
                ToolRef {
                    name: name.to_string(),
                    call_id: call_id.to_string(),
                },
            );
            Vec::new()
        }
        "response.function_call_arguments.delta" => {
            let index = value
                .get("output_index")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            let delta = value.get("delta").and_then(Value::as_str).unwrap_or("");
            if delta.is_empty() {
                return Vec::new();
            }
            let Some(tool) = state.tools.get(&index) else {
                return Vec::new();
            };
            let (name, call_id) = (tool.name.clone(), tool.call_id.clone());
            state.emitted_calls.insert(index);
            state
                .sent_arguments
                .entry(index)
                .or_default()
                .push_str(delta);
            vec![tool_use_frame(&name, &call_id, delta, false)]
        }
        "response.function_call_arguments.done" => {
            let index = value
                .get("output_index")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            let Some(tool) = state.tools.get(&index) else {
                return Vec::new();
            };
            let (name, call_id) = (tool.name.clone(), tool.call_id.clone());
            state.stopped.insert(index);
            vec![tool_use_frame(&name, &call_id, "", true)]
        }
        "response.output_item.done" => {
            let Some(item) = value.get("item") else {
                return Vec::new();
            };
            let item_type = item.get("type").and_then(Value::as_str).unwrap_or("");
            let index = value
                .get("output_index")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            if item_type == "function_call" && !state.stopped.contains(&index) {
                let tool = state.tools.get(&index);
                let name = item
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_else(|| tool.map(|tool| tool.name.as_str()).unwrap_or(""));
                let call_id = item
                    .get("call_id")
                    .and_then(Value::as_str)
                    .or_else(|| tool.map(|tool| tool.call_id.as_str()))
                    .unwrap_or("");
                let arguments = item.get("arguments").and_then(Value::as_str).unwrap_or("");
                let mut frames = Vec::new();
                // Upstream sometimes only reports the complete argument string on the
                // finished item. Forward whatever the deltas have not covered yet.
                let sent = state
                    .sent_arguments
                    .get(&index)
                    .cloned()
                    .unwrap_or_default();
                if !arguments.is_empty()
                    && arguments.starts_with(&sent)
                    && arguments.len() > sent.len()
                {
                    frames.push(tool_use_frame(
                        name,
                        call_id,
                        &arguments[sent.len()..],
                        false,
                    ));
                    state.sent_arguments.insert(index, arguments.to_string());
                }
                state.emitted_calls.insert(index);
                state.stopped.insert(index);
                frames.push(tool_use_frame(name, call_id, "", true));
                return frames;
            }
            if item_type == "reasoning"
                && let Some(signature) = reasoning_signature(item, &mut state.signed_reasoning)
            {
                return vec![reasoning_signature_frame(&signature)];
            }
            Vec::new()
        }
        "response.completed" => completed_frames(value, state),
        "error" | "response.failed" => {
            let message = value
                .get("error")
                .and_then(|error| error.get("message"))
                .and_then(Value::as_str)
                .or_else(|| value.get("message").and_then(Value::as_str))
                .unwrap_or("");
            let mut headers = base_headers();
            headers.insert(
                ":event-type".to_string(),
                HeaderValue::String("error".to_string()),
            );
            vec![Frame {
                headers,
                payload: serde_json::to_vec(&Value::String(message.to_string()))
                    .unwrap_or_default(),
            }]
        }
        _ => Vec::new(),
    }
}

fn completed_frames(value: &Value, state: &mut SseState) -> Vec<Frame> {
    if state.completed {
        return Vec::new();
    }
    state.completed = true;
    let Some(response) = value.get("response") else {
        return Vec::new();
    };
    let mut frames = Vec::new();
    if let Some(output) = response.get("output").and_then(Value::as_array) {
        for item in output {
            let item_type = item.get("type").and_then(Value::as_str).unwrap_or("");
            match item_type {
                "message" if !state.text_deltas => {
                    if let Some(text) = output_text(item) {
                        frames.push(event_frame(
                            "assistantResponseEvent",
                            Value::Object(Map::from_iter([(
                                "content".to_string(),
                                Value::String(text),
                            )])),
                        ));
                    }
                }
                "reasoning" => {
                    if !state.reasoning_deltas
                        && let Some(text) = reasoning_text(item)
                    {
                        frames.push(event_frame(
                            "reasoningContentEvent",
                            Value::Object(Map::from_iter([(
                                "text".to_string(),
                                Value::String(text),
                            )])),
                        ));
                    }
                    if let Some(signature) = reasoning_signature(item, &mut state.signed_reasoning)
                    {
                        frames.push(reasoning_signature_frame(&signature));
                    }
                }
                "function_call" => {
                    let call_id = item
                        .get("call_id")
                        .and_then(Value::as_str)
                        .or_else(|| item.get("id").and_then(Value::as_str))
                        .unwrap_or("");
                    let name = item.get("name").and_then(Value::as_str).unwrap_or("");
                    let arguments = item.get("arguments").and_then(Value::as_str).unwrap_or("");
                    let known = state.tools.values().any(|tool| tool.call_id == call_id);
                    if !known && !call_id.is_empty() {
                        if !arguments.is_empty() {
                            frames.push(tool_use_frame(name, call_id, arguments, false));
                        }
                        frames.push(tool_use_frame(name, call_id, "", true));
                    }
                }
                _ => {}
            }
        }
    }
    if let Some(usage) = response.get("usage") {
        if let Some(credits) = usage
            .get("kiro:credits")
            .and_then(|credits| credits.get("value"))
            .and_then(Value::as_f64)
        {
            frames.push(event_frame(
                "meteringEvent",
                serde_json::json!({"usage": credits, "inputTokens": 0, "outputTokens": 0}),
            ));
        }
        if let Some(percentage) = usage
            .get("kiro:context_usage_percentage")
            .and_then(Value::as_f64)
        {
            frames.push(event_frame(
                "contextUsageEvent",
                serde_json::json!({"contextUsagePercentage": percentage}),
            ));
        }
    }
    frames
}

fn output_text(item: &Value) -> Option<String> {
    let parts = item.get("content")?.as_array()?;
    let text = parts
        .iter()
        .filter(|part| part.get("type").and_then(Value::as_str) == Some("output_text"))
        .filter_map(|part| part.get("text").and_then(Value::as_str))
        .collect::<String>();
    (!text.is_empty()).then_some(text)
}

fn reasoning_text(item: &Value) -> Option<String> {
    let parts = item.get("content")?.as_array()?;
    let text = parts
        .iter()
        .filter(|part| part.get("type").and_then(Value::as_str) == Some("reasoning_text"))
        .filter_map(|part| part.get("text").and_then(Value::as_str))
        .collect::<String>();
    (!text.is_empty()).then_some(text)
}

/// Extract the Kiro-native signature from the item's opaque encrypted payload.
///
/// The payload is a serialized `reasoningContentEvent`-shaped union:
/// `{"reasoningText":{"text":"...","signature":".KTR~~..."}}`.
fn reasoning_signature(item: &Value, seen: &mut HashSet<String>) -> Option<String> {
    let id = item.get("id").and_then(Value::as_str).unwrap_or("");
    if !id.is_empty() && !seen.insert(id.to_string()) {
        return None;
    }
    let encrypted = item.get("encrypted_content").and_then(Value::as_str)?;
    if encrypted.is_empty() {
        return None;
    }
    if let Ok(value) = serde_json::from_str::<Value>(encrypted) {
        if let Some(signature) = value
            .pointer("/reasoningText/signature")
            .and_then(Value::as_str)
            .filter(|signature| !signature.is_empty())
        {
            return Some(signature.to_string());
        }
        if let Some(redacted) = value
            .pointer("/redactedContent/redactedContent")
            .and_then(Value::as_str)
        {
            return Some(format!("\u{0}redacted:{redacted}"));
        }
    }
    Some(encrypted.to_string())
}

fn tool_use_frame(name: &str, call_id: &str, input: &str, stop: bool) -> Frame {
    event_frame(
        "toolUseEvent",
        serde_json::json!({
            "name": name,
            "toolUseId": call_id,
            "input": input,
            "stop": stop,
        }),
    )
}

fn reasoning_signature_frame(signature: &str) -> Frame {
    if let Some(redacted) = signature.strip_prefix("\u{0}redacted:") {
        return event_frame(
            "reasoningContentEvent",
            serde_json::json!({"text": "", "redactedContent": redacted}),
        );
    }
    event_frame(
        "reasoningContentEvent",
        serde_json::json!({"text": "", "signature": signature}),
    )
}

fn base_headers() -> Headers {
    let mut headers = Headers::new();
    headers.insert(
        ":message-type".to_string(),
        HeaderValue::String("event".to_string()),
    );
    headers
}

fn event_frame(event_type: &str, payload: Value) -> Frame {
    let mut headers = base_headers();
    headers.insert(
        ":event-type".to_string(),
        HeaderValue::String(event_type.to_string()),
    );
    Frame {
        headers,
        payload: serde_json::to_vec(&payload).unwrap_or_default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed_all(state: &mut SseState, text: &str) -> Vec<Frame> {
        let mut buffer = BytesMut::from(text.as_bytes());
        let mut frames = Vec::new();
        loop {
            match decode_next(&mut buffer, state).expect("decode") {
                Some(frame) => frames.push(frame),
                None => break,
            }
        }
        frames
    }

    #[test]
    fn text_delta_becomes_assistant_response() {
        let mut state = SseState::new();
        let frames = feed_all(
            &mut state,
            "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"hi\"}\n\n",
        );
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].event_type(), Some("assistantResponseEvent"));
        assert_eq!(
            frames[0]
                .payload_as_event_json::<serde_json::Value>("assistantResponseEvent")
                .unwrap()["content"],
            "hi"
        );
    }

    #[test]
    fn function_call_deltas_and_done_keep_call_id() {
        let mut state = SseState::new();
        let frames = feed_all(
            &mut state,
            concat!(
                "event: response.output_item.added\ndata: {\"type\":\"response.output_item.added\",\"output_index\":1,\"item\":{\"type\":\"function_call\",\"name\":\"Bash\",\"call_id\":\"toolu_1\"}}\n\n",
                "event: response.function_call_arguments.delta\ndata: {\"type\":\"response.function_call_arguments.delta\",\"output_index\":1,\"delta\":\"{\\\"command\\\":\"}\n\n",
                "event: response.function_call_arguments.delta\ndata: {\"type\":\"response.function_call_arguments.delta\",\"output_index\":1,\"delta\":\"\\\"pwd\\\"}\"}\n\n",
                "event: response.function_call_arguments.done\ndata: {\"type\":\"response.function_call_arguments.done\",\"output_index\":1}\n\n"
            ),
        );
        assert_eq!(frames.len(), 3);
        let last = frames.last().unwrap();
        let payload: Value = last.payload_as_json().unwrap();
        assert_eq!(payload["name"], "Bash");
        assert_eq!(payload["toolUseId"], "toolu_1");
        assert_eq!(payload["stop"], true);
    }

    #[test]
    fn completed_emits_credits_context_and_signature() {
        let mut state = SseState::new();
        let encrypted = serde_json::to_string(&serde_json::json!({
            "reasoningText": {"text": "t", "signature": ".KTR~sig"}
        }))
        .expect("encrypted reasoning");
        let event = serde_json::json!({
            "type": "response.completed",
            "response": {
                "status": "completed",
                "output": [{
                    "type": "reasoning",
                    "id": "rs_1",
                    "encrypted_content": encrypted,
                }],
                "usage": {
                    "kiro:credits": {"value": 0.5},
                    "kiro:context_usage_percentage": 12.5,
                },
            },
        });
        let text = format!(
            "event: response.completed
data: {event}

"
        );
        let frames = feed_all(&mut state, &text);
        let types: Vec<_> = frames.iter().filter_map(Frame::event_type).collect();
        assert!(types.contains(&"reasoningContentEvent"), "{types:?}");
        assert!(types.contains(&"meteringEvent"), "{types:?}");
        assert!(types.contains(&"contextUsageEvent"), "{types:?}");
        let metering = frames
            .iter()
            .find(|frame| frame.event_type() == Some("meteringEvent"))
            .unwrap();
        assert_eq!(metering.payload_as_json::<Value>().unwrap()["usage"], 0.5);
    }

    #[test]
    fn crlf_and_comment_lines_are_supported() {
        let mut state = SseState::new();
        let frames = feed_all(
            &mut state,
            "event: response.output_text.delta\r\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"hi\"}\r\n\r\n: keepalive\n\n",
        );
        assert_eq!(frames.len(), 1, "{frames:?}");
        assert_eq!(frames[0].event_type(), Some("assistantResponseEvent"));
    }

    #[test]
    fn byte_by_byte_feeds_keep_decoding() {
        let text = concat!(
            "event: response.output_text.delta\n",
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"a\"}\n\n",
            "event: response.output_text.delta\n",
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"b\"}\n\n"
        );
        let mut state = SseState::new();
        let mut buffer = BytesMut::new();
        let mut frames = Vec::new();
        for byte in text.as_bytes() {
            buffer.extend_from_slice(&[*byte]);
            loop {
                match decode_next(&mut buffer, &mut state).expect("decode") {
                    Some(frame) => frames.push(frame),
                    None => break,
                }
            }
        }
        assert_eq!(frames.len(), 2, "{frames:?}");
    }

    #[test]
    fn bad_json_block_is_skipped_and_next_block_decodes() {
        let mut state = SseState::new();
        let frames = feed_all(
            &mut state,
            concat!(
                "event: response.output_text.delta\ndata: not-json\n\n",
                "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"ok\"}\n\n"
            ),
        );
        assert_eq!(frames.len(), 1, "{frames:?}");
    }

    #[test]
    fn duplicate_completed_emits_credits_once() {
        let mut state = SseState::new();
        let completed = "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"kiro:credits\":{\"value\":1.5}}}}\n\n";
        let text = format!("{completed}{completed}");
        let frames = feed_all(&mut state, &text);
        let metering = frames
            .iter()
            .filter(|frame| frame.event_type() == Some("meteringEvent"))
            .count();
        assert_eq!(metering, 1, "{frames:?}");
    }

    #[test]
    fn unknown_event_and_missing_event_line_are_handled() {
        let mut state = SseState::new();
        let frames = feed_all(
            &mut state,
            concat!(
                "event: response.in_progress\ndata: {\"type\":\"response.in_progress\"}\n\n",
                "data: {\"type\":\"response.output_text.delta\",\"delta\":\"x\"}\n\n"
            ),
        );
        assert_eq!(frames.len(), 1, "{frames:?}");
        assert_eq!(frames[0].event_type(), Some("assistantResponseEvent"));
    }

    #[test]
    fn multi_line_data_is_joined() {
        let mut state = SseState::new();
        let frames = feed_all(
            &mut state,
            concat!(
                "event: response.output_text.delta\n",
                "data: {\"type\":\"response.output_text.delta\",\n",
                "data: \"delta\":\"joined\"}\n\n"
            ),
        );
        assert_eq!(frames.len(), 1, "{frames:?}");
        let payload: Value = frames[0].payload_as_json().unwrap();
        assert_eq!(payload["content"], "joined");
    }

    #[test]
    fn truncated_block_waits_for_more_bytes() {
        let mut state = SseState::new();
        let mut buffer = BytesMut::from(
            "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"half\"}\n"
                .as_bytes(),
        );
        assert!(decode_next(&mut buffer, &mut state).unwrap().is_none());
        buffer.extend_from_slice(b"\n");
        let frame = decode_next(&mut buffer, &mut state)
            .unwrap()
            .expect("frame");
        assert_eq!(frame.event_type(), Some("assistantResponseEvent"));
    }

    #[test]
    fn done_without_deltas_replays_final_message() {
        let mut state = SseState::new();
        let frames = feed_all(
            &mut state,
            "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"output\":[{\"type\":\"message\",\"content\":[{\"type\":\"output_text\",\"text\":\"final\"}]}]}}\n\n",
        );
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].event_type(), Some("assistantResponseEvent"));
    }
}
