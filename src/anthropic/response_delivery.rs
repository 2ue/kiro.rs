use std::collections::HashMap;

use serde_json::Value;

use super::cache::CacheUsage;
use super::stream::SseEvent;

pub(crate) fn zero_usage() -> CacheUsage {
    CacheUsage {
        total_input_tokens: 0,
        input_tokens: 0,
        output_tokens: 0,
        cache_creation_input_tokens: 0,
        cache_read_input_tokens: 0,
        cache_creation_5m_input_tokens: 0,
        cache_creation_1h_input_tokens: 0,
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct Delivery {
    text_ascii: u64,
    text_cjk: u64,
    has_text: bool,
    completed_tools: u64,
    tool_chars: u64,
    pending_tools: HashMap<i32, (u64, String, bool)>,
}

impl Delivery {
    pub(crate) fn observe(&mut self, events: &[SseEvent]) {
        for event in events {
            let d = &event.data;
            let index = d.get("index").and_then(Value::as_i64).unwrap_or(-1) as i32;
            match event.event.as_str() {
                "content_block_start" => {
                    let block = &d["content_block"];
                    match block["type"].as_str() {
                        Some("text") => self.text(block["text"].as_str().unwrap_or("")),
                        Some("thinking") => self.text(block["thinking"].as_str().unwrap_or("")),
                        Some("redacted_thinking") => {
                            self.text(block["data"].as_str().unwrap_or(""))
                        }
                        Some("tool_use" | "server_tool_use") => {
                            self.pending_tools.insert(
                                index,
                                (
                                    block["name"].as_str().unwrap_or("").chars().count() as u64,
                                    String::new(),
                                    true,
                                ),
                            );
                        }
                        Some(
                            "web_search_tool_result"
                            | "web_fetch_tool_result"
                            | "code_execution_tool_result"
                            | "bash_code_execution_tool_result"
                            | "text_editor_code_execution_tool_result",
                        ) => {
                            self.completed_tools += 1;
                            self.tool_chars += block.to_string().chars().count() as u64;
                        }
                        _ => {}
                    }
                }
                "content_block_delta" => match d["delta"]["type"].as_str() {
                    Some("text_delta") => self.text(d["delta"]["text"].as_str().unwrap_or("")),
                    Some("thinking_delta") => {
                        self.text(d["delta"]["thinking"].as_str().unwrap_or(""))
                    }
                    Some("input_json_delta") => {
                        if let Some((chars, input, valid)) = self.pending_tools.get_mut(&index) {
                            let part = d["delta"]["partial_json"].as_str().unwrap_or("");
                            *chars += part.chars().count() as u64;
                            if input.len().saturating_add(part.len()) <= 1_048_576 {
                                input.push_str(part);
                            } else {
                                *valid = false;
                            }
                        }
                    }
                    _ => {}
                },
                "content_block_stop" => {
                    if let Some((chars, input, valid)) = self.pending_tools.remove(&index)
                        && valid
                        && (input.is_empty()
                            || serde_json::from_str::<Value>(&input).is_ok_and(|v| v.is_object()))
                    {
                        self.completed_tools += 1;
                        self.tool_chars += chars;
                    }
                }
                _ => {}
            }
        }
    }

    fn text(&mut self, text: &str) {
        self.has_text |= !text.trim().is_empty();
        for ch in text.chars() {
            if ('\u{4e00}'..='\u{9fff}').contains(&ch) {
                self.text_cjk += 1;
            } else {
                self.text_ascii += 1;
            }
        }
    }

    pub(crate) fn from_content(content: &[Value]) -> Self {
        let mut delivery = Self::default();
        for block in content {
            match block["type"].as_str() {
                Some("text" | "output_text") => delivery.text(block["text"].as_str().unwrap_or("")),
                Some("thinking") => delivery.text(block["thinking"].as_str().unwrap_or("")),
                Some("redacted_thinking") => delivery.text(block["data"].as_str().unwrap_or("")),
                Some(
                    "tool_use"
                    | "server_tool_use"
                    | "web_search_tool_result"
                    | "web_fetch_tool_result"
                    | "code_execution_tool_result"
                    | "bash_code_execution_tool_result"
                    | "text_editor_code_execution_tool_result",
                ) => {
                    delivery.completed_tools += 1;
                    delivery.tool_chars += block.to_string().chars().count() as u64;
                }
                _ => {}
            }
        }
        delivery
    }

    pub(crate) fn observe_value(&mut self, value: &Value) {
        if let Some(kind) = value.get("type").and_then(Value::as_str) {
            self.observe(&[SseEvent::new(kind, value.clone())]);
        }
        if let Some(choices) = value.get("choices").and_then(Value::as_array) {
            for choice in choices {
                if let Some(text) = choice.get("text").and_then(Value::as_str) {
                    self.text(text);
                }
                for source in [choice.get("delta"), choice.get("message")]
                    .into_iter()
                    .flatten()
                {
                    if let Some(text) = source.get("content").and_then(Value::as_str) {
                        self.text(text);
                    }
                    for field in ["reasoning_content", "reasoning"] {
                        if let Some(text) = source.get(field).and_then(Value::as_str) {
                            self.text(text);
                        }
                    }
                    if let Some(calls) = source.get("tool_calls").and_then(Value::as_array) {
                        for call in calls {
                            let index =
                                call.get("index").and_then(Value::as_i64).unwrap_or(0) as i32;
                            let chars = call.to_string().chars().count() as u64;
                            let entry = self
                                .pending_tools
                                .entry(index)
                                .or_insert_with(|| (0, String::new(), true));
                            entry.0 += chars;
                            if let Some(part) =
                                call.pointer("/function/arguments").and_then(Value::as_str)
                            {
                                if entry.1.len().saturating_add(part.len()) <= 1_048_576 {
                                    entry.1.push_str(part);
                                } else {
                                    entry.2 = false;
                                }
                            }
                        }
                    }
                }
                if choice
                    .get("finish_reason")
                    .and_then(Value::as_str)
                    .is_some_and(|r| r == "tool_calls" || r == "function_call")
                {
                    for (_, (chars, input, valid)) in self.pending_tools.drain() {
                        if valid
                            && (input.is_empty()
                                || serde_json::from_str::<Value>(&input)
                                    .is_ok_and(|v| v.is_object()))
                        {
                            self.completed_tools += 1;
                            self.tool_chars += chars;
                        }
                    }
                }
            }
        }
        if value.get("type").and_then(Value::as_str) == Some("response.output_text.delta") {
            self.text(value.get("delta").and_then(Value::as_str).unwrap_or(""));
        }
    }

    pub(crate) fn from_body(value: &Value) -> Self {
        let mut result = Self::default();
        for pointer in ["/content", "/message/content", "/data/content"] {
            if let Some(text) = value.pointer(pointer).and_then(Value::as_str) {
                result.text(text);
                return result;
            }
        }
        for pointer in [
            "/content",
            "/message/content",
            "/data/content",
            "/output",
            "/response/output",
        ] {
            if let Some(blocks) = value.pointer(pointer).and_then(Value::as_array) {
                for block in blocks {
                    if block["type"] == "message" {
                        if let Some(content) = block["content"].as_array() {
                            for part in content {
                                if part["type"] == "output_text" {
                                    result.text(part["text"].as_str().unwrap_or(""));
                                }
                            }
                        }
                    } else if block["type"] == "function_call" {
                        result.completed_tools += 1;
                        result.tool_chars += block.to_string().chars().count() as u64;
                    } else {
                        result.merge(Self::from_content(std::slice::from_ref(block)));
                    }
                }
                return result;
            }
        }
        result.observe_value(value);
        result
    }

    fn merge(&mut self, other: Self) {
        self.text_ascii += other.text_ascii;
        self.text_cjk += other.text_cjk;
        self.has_text |= other.has_text;
        self.completed_tools += other.completed_tools;
        self.tool_chars += other.tool_chars;
    }

    pub(crate) fn has_answer(&self) -> bool {
        self.has_text || self.completed_tools > 0
    }

    pub(crate) fn partial_usage(&self) -> CacheUsage {
        let mut usage = zero_usage();
        if self.has_answer() {
            usage.output_tokens = (self.text_cjk + (self.text_ascii + self.tool_chars).div_ceil(4))
                .max(self.completed_tools)
                .max(1)
                .min(i32::MAX as u64) as i32;
        }
        usage
    }

    pub(crate) fn settle(&self, usage: CacheUsage, abnormal: bool) -> CacheUsage {
        if !self.has_answer() {
            zero_usage()
        } else if abnormal {
            self.partial_usage()
        } else {
            usage
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn delivered_thinking_is_billable_but_omitted_thinking_and_placeholders_are_not() {
        let d = Delivery::from_content(&[
            json!({"type":"thinking","thinking":"plan"}),
            json!({"type":"text","text":" "}),
        ]);
        assert!(d.has_answer());
        assert!(d.partial_usage().output_tokens > 0);
        let omitted = Delivery::from_content(&[
            json!({"type":"thinking","thinking":"","signature":"signed"}),
            json!({"type":"text","text":" "}),
        ]);
        assert!(!omitted.has_answer());
        assert_eq!(omitted.partial_usage().output_tokens, 0);
    }

    #[test]
    fn partial_bills_only_delivered_output_and_valid_empty_tools_count() {
        let d = Delivery::from_content(&[json!({"type":"text","text":"abcd"})]);
        let partial = d.partial_usage();
        assert_eq!(partial.output_tokens, 1);
        assert_eq!(partial.input_tokens, 0);
        let tool = Delivery::from_content(&[json!({"type":"tool_use","name":"Run","input":{}})]);
        assert!(tool.has_answer());
    }

    #[test]
    fn incomplete_streamed_tools_do_not_count_as_delivered_answers() {
        let mut d = Delivery::default();
        d.observe(&[SseEvent {
            event: "content_block_start".into(),
            data: json!({"index":0,"content_block":{"type":"tool_use","name":"Run"}}),
        }]);
        assert!(!d.has_answer());
        d.observe(&[SseEvent {
            event: "content_block_stop".into(),
            data: json!({"index":0}),
        }]);
        assert!(d.has_answer());
    }

    #[test]
    fn invalid_completed_tool_input_is_not_billable() {
        let mut d = Delivery::default();
        d.observe(&[
            SseEvent::new(
                "content_block_start",
                json!({"index":0,"content_block":{"type":"tool_use","name":"Run"}}),
            ),
            SseEvent::new(
                "content_block_delta",
                json!({"index":0,"delta":{"type":"input_json_delta","partial_json":"{"}}),
            ),
            SseEvent::new("content_block_stop", json!({"index":0})),
        ]);
        assert!(!d.has_answer());
    }
}

#[cfg(test)]
mod billing_regressions {
    use super::*;
    use serde_json::json;

    #[test]
    fn settlement_is_chunk_invariant() {
        let mut split = Delivery::default();
        for part in ["ab", "cd", "中文"] {
            split.observe_value(&json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":part}}));
        }
        let whole = Delivery::from_content(&[json!({"type":"text","text":"abcd中文"})]);
        assert_eq!(
            split.partial_usage().output_tokens,
            whole.partial_usage().output_tokens
        );
        assert_eq!(whole.partial_usage().output_tokens, 3);
        let mut full = zero_usage();
        full.input_tokens = 200;
        full.cache_read_input_tokens = 500;
        full.output_tokens = 999;
        assert_eq!(whole.settle(full, false).output_tokens, 999);
        assert_eq!(whole.settle(full, true).output_tokens, 3);
        assert_eq!(whole.settle(full, true).cache_read_input_tokens, 0);
    }

    #[test]
    fn normal_empty_search_results_are_delivered_content() {
        assert!(
            Delivery::from_content(&[json!({"type":"web_search_tool_result","content":[]})])
                .has_answer()
        );
        let d = Delivery::from_body(
            &json!({"choices":[{"message":{"content":"ok"},"finish_reason":"stop"}]}),
        );
        assert!(d.has_answer());
    }
}
