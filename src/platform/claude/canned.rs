//! Message bodies composed locally instead of by an upstream.
//!
//! A canned answer still has to look like a served message: same envelope, same
//! usage detail, same event order. Both the fingerprint probe and the knowledge
//! ladder use these builders.

use axum::body::Body;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

fn renderer() -> &'static dyn crate::platform::errors::DownstreamErrorRenderer {
    crate::platform::adapter(crate::platform::Platform::Claude).error_renderer()
}

fn message_id() -> String {
    renderer().new_id(crate::platform::errors::ProtocolIdKind::Message)
}

fn request_id() -> String {
    renderer().new_id(crate::platform::errors::ProtocolIdKind::Request)
}

fn usage(input_tokens: i64, output_tokens: i64) -> Value {
    json!({
        "input_tokens": input_tokens,
        "cache_creation_input_tokens": 0,
        "cache_read_input_tokens": 0,
        "output_tokens": output_tokens,
        "cache_creation": {"ephemeral_5m_input_tokens": 0, "ephemeral_1h_input_tokens": 0},
        "output_tokens_details": {"thinking_tokens": 0},
        "service_tier": "standard",
        "inference_geo": "global",
        "server_tool_use": {"web_search_requests": 0}
    })
}

pub(crate) fn json_message(text: &str, model: &str, output_tokens: i64) -> Response {
    let body = json!({
        "id": message_id(),
        "type": "message",
        "role": "assistant",
        "model": model,
        "content": [{"type": "text", "text": text}],
        "stop_reason": "end_turn",
        "stop_sequence": null,
        "stop_details": null,
        "container": null,
        "diagnostics": null,
        "usage": usage(1, output_tokens)
    });
    let request_id = request_id();
    let mut builder = axum::http::Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(headers) = builder.headers_mut() {
        renderer().insert_request_id_headers(headers, &request_id);
    }
    builder
        .body(Body::from(serde_json::to_vec(&body).unwrap_or_default()))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

/// A message whose content is a caller-composed block list, as used by the
/// server-tool loop where the answer is not the only block.
pub(crate) fn json_blocks(blocks: Vec<Value>, model: &str, output_tokens: i64) -> Response {
    crate::platform::claude::canned::json_blocks_with(
        blocks,
        model,
        output_tokens,
        vec![("web_search_requests".to_string(), json!(1))],
    )
}

pub(crate) fn json_blocks_with(
    blocks: Vec<Value>,
    model: &str,
    output_tokens: i64,
    server_tool_uses: Vec<(String, Value)>,
) -> Response {
    let mut usage = usage(1, output_tokens);
    if let Some(server) = usage
        .get_mut("server_tool_use")
        .and_then(Value::as_object_mut)
    {
        for (name, count) in server_tool_uses {
            server.insert(name, count);
        }
    }
    let body = json!({
        "id": message_id(),
        "type": "message",
        "role": "assistant",
        "model": model,
        "content": blocks,
        "stop_reason": "end_turn",
        "stop_sequence": null,
        "stop_details": null,
        "container": null,
        "diagnostics": null,
        "usage": usage
    });
    let request_id = request_id();
    let mut builder = axum::http::Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(headers) = builder.headers_mut() {
        renderer().insert_request_id_headers(headers, &request_id);
    }
    builder
        .body(Body::from(serde_json::to_vec(&body).unwrap_or_default()))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

pub(crate) fn sse_blocks(blocks: Vec<Value>, model: &str, output_tokens: i64) -> Response {
    let request_id = request_id();
    let message_id = message_id();
    let mut body = String::new();
    body.push_str(&format!(
        "event: message_start
data: {}

",
        json!({
            "type": "message_start",
            "message": {
                "id": message_id,
                "type": "message",
                "role": "assistant",
                "model": model,
                "content": [],
                "stop_reason": null,
                "stop_sequence": null,
                "usage": usage(1, 0)
            }
        })
    ));
    for (index, block) in blocks.into_iter().enumerate() {
        let index = index as i64;
        let block_type = block.get("type").and_then(Value::as_str).unwrap_or("text");
        let open = match block_type {
            "text" => json!({"type": "text", "text": ""}),
            other => {
                let mut start = block.clone();
                start["type"] = json!(other);
                start
            }
        };
        body.push_str(&format!(
            "event: content_block_start
data: {}

",
            json!({"type": "content_block_start", "index": index, "content_block": open})
        ));
        if block_type == "text"
            && let Some(text) = block.get("text").and_then(Value::as_str)
        {
            body.push_str(&format!(
                "event: content_block_delta
data: {}

",
                json!({
                    "type": "content_block_delta",
                    "index": index,
                    "delta": {"type": "text_delta", "text": text}
                })
            ));
        }
        body.push_str(&format!(
            "event: content_block_stop
data: {}

",
            json!({"type": "content_block_stop", "index": index})
        ));
    }
    body.push_str(&format!(
        "event: message_delta
data: {}

",
        json!({
            "type": "message_delta",
            "delta": {"stop_reason": "end_turn", "stop_sequence": null},
            "usage": usage(0, output_tokens)
        })
    ));
    body.push_str(
        "event: message_stop
data: {\"type\":\"message_stop\"}

",
    );
    crate::platform::claude::errors::sse_builder_with_id(&request_id)
        .body(Body::from(body))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

pub(crate) fn sse_message(text: &str, model: &str, output_tokens: i64) -> Response {
    let request_id = request_id();
    let message_id = message_id();
    let events = [
        (
            "message_start",
            json!({
                "type": "message_start",
                "message": {
                    "id": message_id,
                    "type": "message",
                    "role": "assistant",
                    "model": model,
                    "content": [],
                    "stop_reason": null,
                    "stop_sequence": null,
                    "usage": usage(1, 0)
                }
            }),
        ),
        (
            "content_block_start",
            json!({
                "type": "content_block_start",
                "index": 0,
                "content_block": {"type": "text", "text": ""}
            }),
        ),
        (
            "content_block_delta",
            json!({
                "type": "content_block_delta",
                "index": 0,
                "delta": {"type": "text_delta", "text": text}
            }),
        ),
        (
            "content_block_stop",
            json!({"type": "content_block_stop", "index": 0}),
        ),
        (
            "message_delta",
            json!({
                "type": "message_delta",
                "delta": {"stop_reason": "end_turn", "stop_sequence": null},
                "usage": usage(0, output_tokens)
            }),
        ),
        ("message_stop", json!({"type": "message_stop"})),
    ];
    let mut body = String::new();
    for (name, payload) in events {
        body.push_str(&format!("event: {name}\ndata: {payload}\n\n"));
    }
    crate::platform::claude::errors::sse_builder_with_id(&request_id)
        .body(Body::from(body))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}
