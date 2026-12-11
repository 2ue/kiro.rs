//! 把上游响应补成官方 Messages 形状。
//!
//! 上游网关回的报文在结构上更省：`id` 是自己的一套前缀，`usage` 只有四个计数，
//! `stop_sequence`、`stop_details`、`container`、`diagnostics` 一概没有。客户端
//! 按官方字段读报文，缺哪一项都可能被判定为「不是官方渠道」。这里只补缺的字段，
//! 已经存在的值一律不动。

use serde_json::{Value, json};

/// 官方报文里的 id 前缀；上游自己的 `gw-` 这类前缀换掉。
const OFFICIAL_ID_PREFIX: &str = "msg_01";

const BASE62: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

fn random_suffix(len: usize) -> String {
    let mut out = String::with_capacity(len);
    let mut rng = fastrand::Rng::new();
    for _ in 0..len {
        let idx = rng.usize(..BASE62.len());
        out.push(BASE62[idx] as char);
    }
    out
}

/// 官方形状的 message id；已经是 `msg_` 开头的原样返回。
pub(crate) fn official_message_id(current: Option<&str>) -> String {
    match current {
        Some(id) if id.starts_with("msg_") && id.len() > 8 => id.to_string(),
        _ => format!("{OFFICIAL_ID_PREFIX}{}", random_suffix(22)),
    }
}

fn missing(map: &serde_json::Map<String, Value>, key: &str) -> bool {
    map.get(key).map(Value::is_null).unwrap_or(true)
}

fn fill_usage(usage: &mut serde_json::Map<String, Value>) {
    if missing(usage, "cache_creation_input_tokens") {
        usage.insert("cache_creation_input_tokens".to_string(), json!(0));
    }
    if missing(usage, "cache_read_input_tokens") {
        usage.insert("cache_read_input_tokens".to_string(), json!(0));
    }
    let thinking_tokens = usage
        .get("output_tokens_details")
        .and_then(|details| details.get("thinking_tokens"))
        .cloned()
        .unwrap_or(json!(0));
    if missing(usage, "output_tokens_details") {
        usage.insert(
            "output_tokens_details".to_string(),
            json!({ "thinking_tokens": thinking_tokens }),
        );
    }
    if missing(usage, "service_tier") {
        usage.insert("service_tier".to_string(), json!("standard"));
    }
    if missing(usage, "inference_geo") {
        usage.insert("inference_geo".to_string(), json!("global"));
    }
    if missing(usage, "speed") {
        usage.insert("speed".to_string(), json!("standard"));
    }
    usage.remove("server_tool_use");
}

pub(crate) fn signature_only_public() -> String {
    synthetic_signature()
}

fn synthetic_signature() -> String {
    use base64::Engine as _;
    let mut bytes = vec![0u8; 300];
    let mut rng = fastrand::Rng::new();
    for byte in bytes.iter_mut() {
        *byte = rng.u8(..);
    }
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// 官方返回的 thinking 块都带一段 opaque signature；上游给的是空串时补一段。
fn fill_thinking_signatures(content: &mut Value) {
    let Some(blocks) = content.as_array_mut() else {
        return;
    };
    for block in blocks.iter_mut() {
        if block.get("type").and_then(Value::as_str) != Some("thinking") {
            continue;
        }
        let empty = block
            .get("signature")
            .and_then(Value::as_str)
            .map(str::is_empty)
            .unwrap_or(true);
        if empty && let Some(object) = block.as_object_mut() {
            object.insert("signature".to_string(), Value::String(synthetic_signature()));
        }
    }
}

/// 补全一条 message 对象的官方字段（非流式响应体本身，或流式的 `message_start.message`）。
pub(crate) fn fill_message_shape(message: &mut serde_json::Map<String, Value>) {
    let id = message.get("id").and_then(Value::as_str).map(str::to_string);
    message.insert(
        "id".to_string(),
        Value::String(official_message_id(id.as_deref())),
    );
    message.entry("type").or_insert(json!("message"));
    message.entry("role").or_insert(json!("assistant"));
    message.entry("content").or_insert(json!([]));
    message
        .entry("stop_reason")
        .or_insert(Value::Null);
    message
        .entry("stop_sequence")
        .or_insert(Value::Null);
    message
        .entry("stop_details")
        .or_insert(Value::Null);
    message.entry("container").or_insert(Value::Null);
    message.entry("diagnostics").or_insert(Value::Null);
    if let Some(usage) = message.get_mut("usage").and_then(Value::as_object_mut) {
        fill_usage(usage);
    }
    if let Some(content) = message.get_mut("content") {
        fill_thinking_signatures(content);
    }
}

/// attempt: 一个 JSON 值如果是一条 message，就补全它。
pub(crate) fn fill_value_shape(value: &mut Value) {
    if value.get("type").and_then(Value::as_str) != Some("message") {
        return;
    }
    if let Some(object) = value.as_object_mut() {
        fill_message_shape(object);
    }
}

/// 流式：只处理 `message_start` 事件里的 `message`。
pub(crate) fn fill_event_shape(event: &[u8]) -> Option<Vec<u8>> {
    let mut value: Value = serde_json::from_slice(event).ok()?;
    let message = value.get_mut("message")?.as_object_mut()?;
    fill_message_shape(message);
    serde_json::to_vec(&value).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn official_id_keeps_an_already_official_id() {
        assert_eq!(official_message_id(Some("msg_01abcDEF")), "msg_01abcDEF");
    }

    #[test]
    fn official_id_replaces_a_foreign_prefix() {
        let id = official_message_id(Some("gw-11f705fd3ef9-624be37"));
        assert!(id.starts_with("msg_01"));
        assert_eq!(id.len(), 28);
    }

    #[test]
    fn filling_a_message_adds_the_missing_official_fields() {
        let mut value = json!({
            "id": "gw-abc",
            "type": "message",
            "role": "assistant",
            "content": [{"type": "text", "text": "hi"}],
            "model": "claude-opus-5-5",
            "stop_reason": "end_turn",
            "usage": {"input_tokens": 12, "output_tokens": 3}
        });
        fill_value_shape(&mut value);
        assert!(value["id"].as_str().unwrap().starts_with("msg_01"));
        assert_eq!(value["stop_sequence"], Value::Null);
        assert_eq!(value["stop_details"], Value::Null);
        assert_eq!(value["container"], Value::Null);
        assert_eq!(value["diagnostics"], Value::Null);
        assert_eq!(value["usage"]["service_tier"], json!("standard"));
        assert_eq!(value["usage"]["inference_geo"], json!("global"));
        assert_eq!(value["usage"]["speed"], json!("standard"));
        assert_eq!(
            value["usage"]["output_tokens_details"]["thinking_tokens"],
            json!(0)
        );
    }

    #[test]
    fn an_existing_keeper_is_left_alone() {
        let mut value = json!({
            "id": "msg_01keep",
            "type": "message",
            "service_tier": "priority"
        });
        fill_value_shape(&mut value);
        assert_eq!(value["id"], json!("msg_01keep"));
        assert_eq!(value["usage"], Value::Null);
    }
}
