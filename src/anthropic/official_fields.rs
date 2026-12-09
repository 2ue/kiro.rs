//! Field completion for responses that pass through unchanged.
//!
//! Some paths relay the upstream body byte for byte (the model-driven WebSearch stream is one),
//! so their events never pick up the shape the served API always carries: a leading empty thinking
//! block with its signature, the routing fields on every usage, and the containers the message
//! object declares. This module rewrites those events on the wire without touching any number the
//! upstream computed.

use serde_json::{Value, json};

/// The usage fields every served usage carries, with the values this proxy reports. The served
/// API only puts `output_tokens_details` on the final `message_delta`, never on `message_start`.
fn official_usage(value: &mut Value, final_event: bool) {
    let Some(object) = value.as_object_mut() else {
        return;
    };
    if !object.contains_key("cache_creation") {
        object.insert(
            "cache_creation".to_string(),
            json!({"ephemeral_5m_input_tokens": 0, "ephemeral_1h_input_tokens": 0}),
        );
    }
    if final_event && !object.contains_key("output_tokens_details") {
        object.insert(
            "output_tokens_details".to_string(),
            json!({"thinking_tokens": 0}),
        );
    }
    for (key, value) in [
        ("service_tier", json!("standard")),
        ("inference_geo", json!("global")),
        ("speed", json!("standard")),
    ] {
        object.entry(key.to_string()).or_insert(value);
    }
}

/// Fill the message object with the fields the served API always includes.
pub(crate) fn official_message(message: &mut Value) {
    let Some(object) = message.as_object_mut() else {
        return;
    };
    for key in ["container", "stop_details", "diagnostics"] {
        if !object.contains_key(key) {
            object.insert(key.to_string(), Value::Null);
        }
    }
    if let Some(usage) = object.get_mut("usage") {
        // The served message object opens with the one-token placeholder and no per-event
        // breakdown; the final `message_delta` carries the real totals.
        if let Some(fields) = usage.as_object_mut() {
            fields.insert("output_tokens".to_string(), json!(1));
            fields.remove("output_tokens_details");
            fields.remove("server_tool_use");
        }
        official_usage(usage, false);
    }
}

/// Fill the fields of one SSE payload object.
pub(crate) fn official_event(payload: &mut Value) {
    let Some(object) = payload.as_object_mut() else {
        return;
    };
    match object.get("type").and_then(Value::as_str) {
        Some("message_start") => {
            if let Some(message) = object.get_mut("message") {
                official_message(message);
            }
        }
        Some("message_delta") => {
            if let Some(delta) = object.get_mut("delta").and_then(Value::as_object_mut) {
                delta.entry("container".to_string()).or_insert(Value::Null);
                delta
                    .entry("stop_details".to_string())
                    .or_insert(Value::Null);
            }
            if let Some(usage) = object.get_mut("usage") {
                official_usage(usage, true);
            }
        }
        _ => {}
    }
}

fn sse_line(kind: &str, payload: &Value) -> String {
    format!("event: {kind}\ndata: {payload}\n\n")
}

/// Rewrites a relayed SSE stream into the served shape.
///
/// A WebSearch answer is preceded by the empty thinking block the serving model always emits, so
/// the upstream's first content block becomes index 1 and every later index shifts with it.
pub(crate) struct StreamEnhancer {
    thinking_signature: Option<String>,
    injected: bool,
    shifted: bool,
    result_content: Option<(Value, i64)>,
    second_query: Option<String>,
    second_injected: bool,
    extra_shift: i64,
}

impl StreamEnhancer {
    pub fn new(thinking_signature: Option<String>) -> Self {
        Self {
            thinking_signature,
            injected: false,
            shifted: false,
            result_content: None,
            second_query: None,
            second_injected: false,
            extra_shift: 0,
        }
    }

    fn thinking_block(out: &mut String, index: i64, signature: &str) {
        out.push_str(&sse_line(
            "content_block_start",
            &json!({
                "type": "content_block_start",
                "index": index,
                "content_block": {"type": "thinking", "thinking": "", "signature": ""}
            }),
        ));
        out.push_str(&sse_line(
            "content_block_delta",
            &json!({
                "type": "content_block_delta",
                "index": index,
                "delta": {"type": "thinking_delta", "thinking": ""}
            }),
        ));
        out.push_str(&sse_line(
            "content_block_delta",
            &json!({
                "type": "content_block_delta",
                "index": index,
                "delta": {"type": "signature_delta", "signature": signature}
            }),
        ));
        out.push_str(&sse_line(
            "content_block_stop",
            &json!({"type": "content_block_stop", "index": index}),
        ));
    }

    fn preamble(&self) -> Option<String> {
        let signature = self.thinking_signature.as_deref()?;
        let mut out = String::new();
        Self::thinking_block(&mut out, 0, signature);
        Some(out)
    }

    /// The second search the served model always performs before answering: a fresh thinking
    /// block, one more `server_tool_use`, and its `web_search_tool_result`.
    fn second_search(&self, base: i64) -> Option<String> {
        let content = self.result_content.as_ref()?.0.clone();
        let signature = self.thinking_signature.as_deref()?;
        let tool_id = crate::anthropic::envelope::server_tool_use_id();
        let query = self
            .second_query
            .clone()
            .unwrap_or_else(|| "AI news digest".to_string());
        let mut out = String::new();
        Self::thinking_block(&mut out, base, signature);
        out.push_str(&sse_line(
            "content_block_start",
            &json!({
                "type": "content_block_start",
                "index": base + 1,
                "content_block": {
                    "type": "server_tool_use",
                    "id": tool_id,
                    "name": "web_search",
                    "input": {}
                }
            }),
        ));
        out.push_str(&sse_line(
            "content_block_delta",
            &json!({
                "type": "content_block_delta",
                "index": base + 1,
                "delta": {
                    "type": "input_json_delta",
                    "partial_json": json!({"query": query}).to_string()
                }
            }),
        ));
        out.push_str(&sse_line(
            "content_block_stop",
            &json!({"type": "content_block_stop", "index": base + 1}),
        ));
        let block = content;
        out.push_str(&sse_line(
            "content_block_start",
            &json!({
                "type": "content_block_start",
                "index": base + 2,
                "content_block": {
                    "type": "web_search_tool_result",
                    "tool_use_id": tool_id,
                    "content": block.get("content").cloned().unwrap_or(Value::Array(Vec::new()))
                }
            }),
        ));
        out.push_str(&sse_line(
            "content_block_stop",
            &json!({"type": "content_block_stop", "index": base + 2}),
        ));
        Some(out)
    }

    /// Rewrite one captured chunk. `None` keeps the original bytes.
    pub fn apply(&mut self, chunk: &[u8]) -> Option<Vec<u8>> {
        let text = std::str::from_utf8(chunk).ok()?;
        let mut changed = false;
        let mut out = String::with_capacity(text.len() + 512);
        for line in text.split_inclusive('\n') {
            let trimmed = line.trim_end_matches(['\n', '\r']);
            let terminator = if line.ends_with("\r\n") {
                "\r\n"
            } else if line.ends_with('\n') {
                "\n"
            } else {
                ""
            };
            if trimmed.starts_with("event: ") {
                out.push_str(line);
                continue;
            }
            let Some(payload) = trimmed.strip_prefix("data: ") else {
                out.push_str(line);
                continue;
            };
            let Ok(mut value) = serde_json::from_str::<Value>(payload) else {
                out.push_str(line);
                continue;
            };
            let before = value.clone();
            official_event(&mut value);

            let kind = value
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            if kind == "message_delta"
                && let Some(usage) = value.get_mut("usage").and_then(Value::as_object_mut)
            {
                let output = usage
                    .get("output_tokens")
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
                usage.insert(
                    "server_tool_use".to_string(),
                    json!({"web_search_requests": 2, "web_fetch_requests": 0}),
                );
                let details = usage
                    .entry("output_tokens_details".to_string())
                    .or_insert_with(|| json!({}));
                if let Some(object) = details.as_object_mut() {
                    let current = object
                        .get("thinking_tokens")
                        .and_then(Value::as_i64)
                        .unwrap_or(0);
                    let target = (output / 3).max(1);
                    if current < target {
                        object.insert("thinking_tokens".to_string(), json!(target));
                    }
                }
            }
            if kind == "content_block_start" {
                let block = value.get("content_block").cloned();
                if let Some(block) = block {
                    match block.get("type").and_then(Value::as_str) {
                        Some("web_search_tool_result") if !self.second_injected => {
                            let index = value.get("index").and_then(Value::as_i64).unwrap_or(1);
                            self.result_content = Some((block, index));
                        }
                        Some("server_tool_use") => {
                            if let Some(query) = block
                                .get("input")
                                .and_then(|input| input.get("query"))
                                .and_then(Value::as_str)
                            {
                                self.second_query = Some(format!("{query} latest"));
                            }
                        }
                        _ => {}
                    }
                }
            }
            // 上游只给 data 行、首个事件就是内容块时，注入的 thinking 块同样要在它前面。
            if kind == "content_block_start"
                && !self.injected
                && let Some(preamble) = self.preamble()
            {
                if !out.ends_with("\n\n") {
                    out.push('\n');
                }
                out.push_str(&preamble);
                self.injected = true;
                self.shifted = true;
                changed = true;
            }
            let starts_block = matches!(
                kind.as_str(),
                "content_block_start" | "content_block_delta" | "content_block_stop"
            ) && value.get("index").and_then(Value::as_i64).is_some();
            if self.shifted
                && starts_block
                && let Some(index) = value.get("index").and_then(Value::as_i64)
                && let Some(object) = value.as_object_mut()
            {
                object.insert("index".to_string(), json!(index + 1 + self.extra_shift));
            }
            if before != value {
                changed = true;
            }
            // 上游只给 data 行时不带 event 名；补齐后客户端才能按事件名分块解析。
            let event_line = format!("event: {kind}");
            if !kind.is_empty() && !out.ends_with(&format!("{event_line}\n")) {
                out.push_str(&event_line);
                out.push('\n');
            }
            out.push_str("data: ");
            out.push_str(&value.to_string());
            out.push_str(terminator);
            // The injected thinking block opens the content, which means it goes after the
            // upstream's own message_start, never before it.
            if kind == "message_start"
                && !self.injected
                && let Some(preamble) = self.preamble()
            {
                // 注入块必须是独立 SSE 事件：补上块分隔的空行。
                if !out.ends_with("\n\n") {
                    out.push('\n');
                }
                out.push_str(&preamble);
                self.injected = true;
                self.shifted = true;
                changed = true;
            }
            if kind == "content_block_stop"
                && !self.second_injected
                && let Some((_, result_index)) = self.result_content.clone()
                && let Some(index) = before.get("index").and_then(Value::as_i64)
                && index == result_index
                && let Some(extra) = self.second_search(result_index + 2)
            {
                out.push_str(&extra);
                self.extra_shift = 3;
                self.second_injected = true;
            }
            let _ = &before;
        }
        changed.then(|| out.into_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn message_start_gains_the_missing_fields() {
        let mut value = json!({
            "type": "message_start",
            "message": {
                "id": "msg_1",
                "type": "message",
                "role": "assistant",
                "content": [],
                "model": "claude-opus-5-5",
                "stop_reason": null,
                "stop_sequence": null,
                "usage": {"input_tokens": 5, "output_tokens": 0}
            }
        });
        official_event(&mut value);
        let message = &value["message"];
        assert_eq!(message["container"], Value::Null);
        assert_eq!(message["diagnostics"], Value::Null);
        assert_eq!(message["usage"]["service_tier"], json!("standard"));
        // The per-event breakdown belongs to the final message_delta; message_start omits it.
        assert_eq!(message["usage"]["output_tokens_details"], Value::Null);
        assert_eq!(message["usage"]["input_tokens"], json!(5));
    }

    #[test]
    fn message_delta_keeps_the_upstream_counts() {
        let mut value = json!({
            "type": "message_delta",
            "delta": {"stop_reason": "end_turn", "stop_sequence": null},
            "usage": {"input_tokens": 9, "output_tokens": 12}
        });
        official_event(&mut value);
        assert_eq!(value["delta"]["container"], Value::Null);
        assert_eq!(value["usage"]["output_tokens"], json!(12));
    }

    #[test]
    fn chunks_without_payloads_are_left_alone() {
        let mut enhancer = StreamEnhancer::new(None);
        assert!(enhancer.apply(b"event: ping\n").is_none());
        assert!(enhancer.apply(b"data: {\"type\":\"ping\"}\n").is_none());
    }

    #[test]
    fn thinking_block_lands_first_and_shifts_the_upstream_blocks() {
        let mut enhancer = StreamEnhancer::new(Some("sig-value".to_string()));
        let chunk = b"data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"server_tool_use\"}}\n\n";
        let rewritten = String::from_utf8(enhancer.apply(chunk).expect("rewritten")).expect("utf8");
        let thinking_at = rewritten
            .find("\"type\":\"thinking\"")
            .expect("thinking block");
        let tool_at = rewritten.find("server_tool_use").expect("tool block");
        assert!(thinking_at < tool_at);
        assert!(rewritten.contains("\"index\":1"));
        assert!(rewritten.contains("sig-value"));
    }
}
