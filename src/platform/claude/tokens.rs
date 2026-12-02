use crate::common::tokens::{
    DEFAULT_IMAGE_TOKENS, count_json_value_tokens, count_tokens, estimate_image_tokens_from_base64,
    estimate_image_tokens_from_base64_or_data_url, parse_data_url,
};
use crate::platform::claude::types::{Message, SystemMessage, Tool};
use serde_json::Value;

/// 估算请求的输入 tokens（本地估算）。
pub(crate) fn count_request_tokens(
    system: Option<&[SystemMessage]>,
    messages: &[Message],
    tools: Option<&[Tool]>,
) -> u64 {
    count_all_tokens_local(system, messages, tools)
}

/// 本地计算请求的输入 tokens
fn count_all_tokens_local(
    system: Option<&[SystemMessage]>,
    messages: &[Message],
    tools: Option<&[Tool]>,
) -> u64 {
    let mut total = 0;

    // 系统消息
    if let Some(system) = system {
        for msg in system {
            total += count_tokens(&msg.text);
        }
    }

    // 消息内容。Anthropic content blocks may carry large text outside the
    // top-level `text` field, especially tool_result.content and tool_use.input.
    for msg in messages {
        total += count_message_content_tokens(&msg.content);
    }

    // 工具定义
    if let Some(tools) = tools {
        for tool in tools {
            total += count_tokens(&tool.name);
            total += count_tokens(&tool.description);
            let input_schema_json = serde_json::to_string(&tool.input_schema).unwrap_or_default();
            total += count_tokens(&input_schema_json);
        }
    }

    total.max(1)
}

fn count_message_content_tokens(content: &Value) -> u64 {
    match content {
        Value::String(text) => count_tokens(text),
        Value::Array(items) => items.iter().map(count_content_block_tokens).sum(),
        other => count_json_value_tokens(other),
    }
}

fn count_content_block_tokens(block: &Value) -> u64 {
    let block_type = block.get("type").and_then(Value::as_str);
    match block_type {
        Some("text") => block
            .get("text")
            .and_then(Value::as_str)
            .map(count_tokens)
            .unwrap_or_default(),
        Some("tool_result") => {
            let mut total = block
                .get("content")
                .map(count_tool_result_content_tokens)
                .unwrap_or_default();
            if let Some(tool_use_id) = block.get("tool_use_id").and_then(Value::as_str) {
                total += count_tokens(tool_use_id);
            }
            if block.get("is_error").and_then(Value::as_bool) == Some(true) {
                total += count_tokens("error");
            }
            total
        }
        Some("tool_use") => {
            let mut total = 0;
            if let Some(name) = block.get("name").and_then(Value::as_str) {
                total += count_tokens(name);
            }
            if let Some(id) = block.get("id").and_then(Value::as_str) {
                total += count_tokens(id);
            }
            if let Some(input) = block.get("input") {
                total += count_json_value_tokens(input);
            }
            total
        }
        Some("document") => count_document_block_tokens(block),
        Some("image") => count_image_block_tokens(block),
        Some("thinking") | Some("redacted_thinking") => block
            .get("thinking")
            .and_then(Value::as_str)
            .map(count_tokens)
            .unwrap_or_default(),
        _ => count_json_value_tokens(block),
    }
}

fn count_tool_result_content_tokens(content: &Value) -> u64 {
    match content {
        Value::String(text) => count_tokens(text),
        Value::Array(items) => items.iter().map(count_content_block_tokens).sum(),
        other => count_json_value_tokens(other),
    }
}

fn count_document_block_tokens(block: &Value) -> u64 {
    let Some(source) = block.get("source") else {
        return count_json_value_tokens(block);
    };
    let source_type = source.get("type").and_then(Value::as_str);
    if source_type.is_none() && source.get("file_id").is_some() {
        return DEFAULT_IMAGE_TOKENS;
    }
    match source_type {
        Some("text") => {
            let mut total = source
                .get("data")
                .and_then(Value::as_str)
                .map(count_tokens)
                .unwrap_or_default();
            if let Some(media_type) = source.get("media_type").and_then(Value::as_str) {
                total += count_tokens(media_type);
            }
            total
        }
        Some("base64") => {
            // Base64 documents are sent inline, so count the payload instead of
            // dropping it. This is an estimate, not a tokenizer.
            let mut total = source
                .get("data")
                .and_then(Value::as_str)
                .map(count_tokens)
                .unwrap_or_default();
            if let Some(media_type) = source.get("media_type").and_then(Value::as_str) {
                total += count_tokens(media_type);
            }
            total
        }
        Some("url") => source
            .get("url")
            .and_then(Value::as_str)
            .map(count_tokens)
            .unwrap_or_default(),
        _ => count_json_value_tokens(source),
    }
}

fn count_image_block_tokens(block: &Value) -> u64 {
    let Some(source) = block.get("source") else {
        return count_json_value_tokens(block);
    };
    let source_type = source.get("type").and_then(Value::as_str);
    match source_type {
        Some("base64") => source
            .get("data")
            .and_then(Value::as_str)
            .map(estimate_image_tokens_from_base64_or_data_url)
            .unwrap_or(DEFAULT_IMAGE_TOKENS),
        Some("url") => source
            .get("url")
            .and_then(Value::as_str)
            .map(|url| {
                if let Some((_, data)) = parse_data_url(url) {
                    estimate_image_tokens_from_base64(&data)
                } else {
                    DEFAULT_IMAGE_TOKENS + count_tokens(url).min(64)
                }
            })
            .unwrap_or(DEFAULT_IMAGE_TOKENS),
        Some("file") | Some("file_id") => DEFAULT_IMAGE_TOKENS,
        _ => count_json_value_tokens(source),
    }
}

/// 估算输出 tokens
pub(crate) fn estimate_output_tokens(content: &[serde_json::Value]) -> i32 {
    let mut total = 0;

    for block in content {
        if let Some(text) = block.get("text").and_then(|v| v.as_str()) {
            total += count_tokens(text) as i32;
        }
        if let Some(thinking) = block.get("thinking").and_then(|v| v.as_str()) {
            total += count_tokens(thinking) as i32;
        }
        if block.get("type").and_then(|v| v.as_str()) == Some("tool_use") {
            // 工具调用开销
            if let Some(input) = block.get("input") {
                let input_str = serde_json::to_string(input).unwrap_or_default();
                total += count_tokens(&input_str) as i32;
            }
        }
    }

    total.max(1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::claude::types::Message;
    use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};
    use serde_json::json;

    fn estimate(messages: Vec<Message>) -> u64 {
        count_all_tokens_local(None, &messages, None)
    }

    #[test]
    fn local_count_includes_tool_result_content() {
        let long_result = "TOOL-RESULT ".repeat(1_000);
        let tokens = estimate(vec![
            Message {
                role: "assistant".to_string(),
                content: json!([{
                    "type": "tool_use",
                    "id": "toolu_1",
                    "name": "read_file",
                    "input": {"path": "/tmp/huge.txt"}
                }]),
            },
            Message {
                role: "user".to_string(),
                content: json!([{
                    "type": "tool_result",
                    "tool_use_id": "toolu_1",
                    "content": long_result
                }]),
            },
        ]);

        assert!(tokens > 2_000, "tool_result content should be counted");
    }

    #[test]
    fn local_count_includes_nested_tool_result_text_blocks() {
        let tokens = estimate(vec![Message {
            role: "user".to_string(),
            content: json!([{
                "type": "tool_result",
                "tool_use_id": "toolu_1",
                "content": [
                    {"type": "text", "text": "nested tool result ".repeat(200)},
                    {"type": "text", "text": "second block ".repeat(200)}
                ]
            }]),
        }]);

        assert!(
            tokens > 1_000,
            "nested tool_result blocks should be counted"
        );
    }

    #[test]
    fn local_count_includes_tool_use_input_and_document_text() {
        let tokens = estimate(vec![Message {
            role: "user".to_string(),
            content: json!([
                {
                    "type": "tool_use",
                    "id": "toolu_1",
                    "name": "write_file",
                    "input": {"content": "generated content ".repeat(300)}
                },
                {
                    "type": "document",
                    "source": {
                        "type": "text",
                        "media_type": "text/plain",
                        "data": "document body ".repeat(300)
                    }
                }
            ]),
        }]);

        assert!(
            tokens > 2_000,
            "tool input and document text should be counted"
        );
    }

    #[test]
    fn local_count_uses_multimodal_estimate_for_base64_images() {
        let mut png = vec![0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n'];
        png.extend_from_slice(&[0, 0, 0, 13]);
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&1024u32.to_be_bytes());
        png.extend_from_slice(&768u32.to_be_bytes());
        png.extend_from_slice(&[8, 2, 0, 0, 0]);
        png.extend_from_slice(&[0, 0, 0, 0]);
        let data = BASE64_STANDARD.encode(png);
        let tokens = estimate(vec![Message {
            role: "user".to_string(),
            content: json!([{
                "type": "image",
                "source": {
                    "type": "base64",
                    "media_type": "image/png",
                    "data": data
                }
            }]),
        }]);

        assert!(
            (1_000..1_200).contains(&tokens),
            "1024x768 image should be counted by visual estimate, got {tokens}"
        );
    }

    #[test]
    fn local_count_does_not_treat_large_image_base64_as_text_context() {
        let data = BASE64_STANDARD.encode(vec![b'a'; 2 * 1024 * 1024]);
        let tokens = estimate(vec![Message {
            role: "user".to_string(),
            content: json!([{
                "type": "image",
                "source": {
                    "type": "base64",
                    "media_type": "image/png",
                    "data": data
                }
            }]),
        }]);

        assert_eq!(tokens, DEFAULT_IMAGE_TOKENS);
    }

    #[test]
    fn local_count_handles_data_url_images() {
        let mut png = vec![0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n'];
        png.extend_from_slice(&[0, 0, 0, 13]);
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&400u32.to_be_bytes());
        png.extend_from_slice(&300u32.to_be_bytes());
        png.extend_from_slice(&[8, 2, 0, 0, 0]);
        png.extend_from_slice(&[0, 0, 0, 0]);
        let data_url = format!("data:image/png;base64,{}", BASE64_STANDARD.encode(png));
        let tokens = estimate(vec![Message {
            role: "user".to_string(),
            content: json!([{
                "type": "image",
                "source": {
                    "type": "url",
                    "url": data_url
                }
            }]),
        }]);

        assert!(
            (150..180).contains(&tokens),
            "400x300 image should be counted by visual estimate, got {tokens}"
        );
    }
}
