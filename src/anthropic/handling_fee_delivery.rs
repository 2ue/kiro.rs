//! Opt-in billable refusal responses use the ordinary Messages usage contract.
//! The actual upstream refusal and real usage remain separate internal evidence.
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::Arc,
};

use axum::{
    Json,
    body::{Body, Bytes},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use futures::{Stream, StreamExt};
use serde_json::{Value, json};

use super::cache::CacheUsage;
use super::{
    handling_fee::HandlingFeeState, pricing::PricingCatalog, response_delivery::Delivery,
    stream::SseEvent,
};

const MAX_ERROR_BODY: usize = 64 * 1024;
const MAX_SSE_EVENT: usize = 4 * 1024 * 1024;
const MAX_PENDING_TOOL_BYTES: usize = 16 * 1024 * 1024;

fn refusal_text(error: &Value) -> Option<String> {
    let error = error.get("error")?;
    let message = error.get("message")?.as_str()?;
    let code = error
        .get("code")
        .and_then(Value::as_str)
        .unwrap_or("upstream_refusal");
    let source = error
        .get("source")
        .and_then(Value::as_str)
        .unwrap_or("upstream");
    if message.trim().is_empty() || source != "upstream" {
        return None;
    }
    Some(format!(
        "Request refused by the upstream ({code}): {message}"
    ))
}

fn usage(usage: CacheUsage) -> Value {
    let mut value = usage.to_anthropic_usage_json();
    // Keep the established refusal shape while preserving the standard TTL
    // breakdown. These optional normal-generation fields were never emitted
    // by the refusal adapter.
    value
        .as_object_mut()
        .unwrap()
        .remove("output_tokens_details");
    value.as_object_mut().unwrap().remove("server_tool_use");
    value
}

fn refusal_usage(fee: &HandlingFeeState, output_tokens: i32) -> CacheUsage {
    let mut usage = fee
        .observed_upstream_usage()
        .unwrap_or_else(super::response_delivery::zero_usage);
    usage.output_tokens = output_tokens;
    usage.total_input_tokens = usage
        .input_tokens
        .saturating_add(usage.cache_read_input_tokens)
        .saturating_add(usage.cache_creation_input_tokens);
    usage
}

pub(crate) async fn deliver(
    response: Response,
    fee: Arc<HandlingFeeState>,
    pricing: Arc<PricingCatalog>,
    model: String,
    requested_stream: bool,
) -> Response {
    let is_sse = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.starts_with("text/event-stream"));
    if is_sse && (response.status().is_client_error() || response.status().is_server_error()) {
        return billable_http_sse_refusal(response, &fee, &pricing, &model, requested_stream);
    }
    if is_sse {
        let (mut parts, body) = response.into_parts();
        parts.headers.remove(header::CONTENT_LENGTH);
        let stream = body.into_data_stream();
        let state = FeeStream {
            source: Box::pin(stream),
            buffer: Vec::new(),
            ready: VecDeque::new(),
            fee,
            pricing,
            model,
            started: false,
            next_index: 0,
            delivered: Delivery::default(),
            terminal: false,
            open_blocks: BTreeSet::new(),
            index_map: BTreeMap::new(),
            pending_tool: None,
        };
        let wrapped = futures::stream::unfold(state, |mut state| async move {
            loop {
                if let Some(item) = state.ready.pop_front() {
                    return Some((item, state));
                }
                if state.terminal {
                    return None;
                }
                match state.source.next().await {
                    Some(Ok(bytes)) => {
                        state.buffer.extend_from_slice(&bytes);
                        while let Some((end, delimiter)) = sse_delimiter(&state.buffer) {
                            if end > MAX_SSE_EVENT {
                                state.buffer.clear();
                                state.processing_limit(
                                    "An upstream SSE event exceeded the supported response size.",
                                );
                                break;
                            }
                            let event = state.buffer.drain(..end + delimiter).collect::<Vec<_>>();
                            state.event(event);
                            if state.terminal {
                                state.buffer.clear();
                                break;
                            }
                        }
                        if state.buffer.len() > MAX_SSE_EVENT {
                            state.buffer.clear();
                            state.processing_limit(
                                "An upstream SSE event exceeded the supported response size.",
                            );
                        }
                    }
                    Some(Err(error)) => {
                        if state.billable_refusal(None) {
                            continue;
                        }
                        state.terminal = true;
                        return Some((Err(error), state));
                    }
                    None => {
                        if !state.buffer.is_empty() {
                            let event = std::mem::take(&mut state.buffer);
                            state.event(event);
                        }
                        if !state.terminal {
                            state.flush_pending_tool(false);
                        }
                        state.terminal = true;
                    }
                }
            }
        });
        return Response::from_parts(parts, Body::from_stream(wrapped));
    }
    if response.status().is_success() && fee.matched() {
        // The existing upstream/handler response limits remain authoritative.
        // Add no new response-size cap and preserve bodies without standard usage.
        let (mut parts, body) = response.into_parts();
        let bytes = match axum::body::to_bytes(body, usize::MAX).await {
            Ok(bytes) => bytes,
            Err(_) => {
                return super::envelope::error_response(
                    StatusCode::BAD_GATEWAY,
                    "api_error",
                    "The response could not be read.",
                );
            }
        };
        if let Ok(mut value) = serde_json::from_slice::<Value>(&bytes)
            && value.get("type").and_then(Value::as_str) == Some("message")
            && let Some(output) = value
                .pointer("/usage/output_tokens")
                .and_then(Value::as_i64)
            && let Ok(output) = i32::try_from(output)
            && let Some(charge) = fee
                .charge(
                    &pricing,
                    &model,
                    fee.terminal_public_refusal()
                        .and_then(|_| fee.observed_upstream_usage())
                        .map(|usage| usage.output_tokens)
                        .unwrap_or(output),
                )
                .ok()
                .flatten()
        {
            value["usage"]["output_tokens"] = json!(charge.billable_output_tokens);
            if fee.terminal_public_refusal().is_some()
                && let Some(upstream_usage) = fee.observed_upstream_usage()
            {
                value["usage"]["input_tokens"] = json!(upstream_usage.input_tokens);
                value["usage"]["cache_read_input_tokens"] =
                    json!(upstream_usage.cache_read_input_tokens);
                value["usage"]["cache_creation_input_tokens"] =
                    json!(upstream_usage.cache_creation_input_tokens);
                if let Some(breakdown) = upstream_usage.cache_creation_breakdown_json() {
                    value["usage"]["cache_creation"] = breakdown;
                } else if let Some(usage) = value["usage"].as_object_mut() {
                    usage.remove("cache_creation");
                }
            }
            parts.headers.remove(header::CONTENT_LENGTH);
            parts.headers.remove(header::CONTENT_ENCODING);
            return Response::from_parts(parts, Json(value).into_response().into_body());
        }
        return Response::from_parts(parts, Body::from(bytes));
    }
    if !fee.matched()
        || fee.terminal_public_refusal().is_none()
        || !response.status().is_client_error() && !response.status().is_server_error()
    {
        return response;
    }
    let (mut parts, body) = response.into_parts();
    let bytes = axum::body::to_bytes(body, MAX_ERROR_BODY).await.ok();
    let parsed = bytes
        .as_ref()
        .and_then(|bytes| serde_json::from_slice::<Value>(bytes).ok());
    // The classified upstream evidence supplies the safe, specific refusal;
    // the external transport may already have masked its public error body.
    let text = fee
        .terminal_public_refusal()
        .map(|risk| {
            format!(
                "Request refused by the upstream ({}): {}",
                risk.code, risk.message
            )
        })
        .or_else(|| parsed.as_ref().and_then(refusal_text));
    let raw_output_tokens = fee
        .observed_upstream_usage()
        .map(|usage| usage.output_tokens)
        .unwrap_or_default();
    let charge = fee
        .charge(&pricing, &model, raw_output_tokens)
        .ok()
        .flatten();
    if let (Some(text), Some(charge)) = (text, charge) {
        let id = parts
            .headers
            .get("request-id")
            .or_else(|| parts.headers.get("x-request-id"))
            .and_then(|value| value.to_str().ok())
            .unwrap_or("msg_policy_refusal")
            .to_string();
        let value = json!({"id":id,"type":"message","role":"assistant","model":model,
            "content":[{"type":"text","text":text}],"stop_reason":"end_turn","stop_sequence":null,
            "usage":usage(refusal_usage(&fee, charge.billable_output_tokens))});
        parts.status = StatusCode::OK;
        parts.headers.remove(header::CONTENT_LENGTH);
        parts.headers.remove(header::CONTENT_ENCODING);
        parts.headers.remove(header::RETRY_AFTER);
        if requested_stream {
            let events = refusal_events(
                &id,
                &model,
                &text,
                refusal_usage(&fee, charge.billable_output_tokens),
                0,
                true,
            );
            parts.headers.insert(
                header::CONTENT_TYPE,
                axum::http::HeaderValue::from_static("text/event-stream"),
            );
            parts.headers.insert(
                header::CACHE_CONTROL,
                axum::http::HeaderValue::from_static("no-cache"),
            );
            return Response::from_parts(parts, Body::from(events));
        }
        parts.headers.insert(
            header::CONTENT_TYPE,
            axum::http::HeaderValue::from_static("application/json"),
        );
        return Response::from_parts(parts, Json(value).into_response().into_body());
    }
    match bytes {
        Some(bytes) => Response::from_parts(parts, Body::from(bytes)),
        None => super::envelope::error_response(
            StatusCode::BAD_GATEWAY,
            "api_error",
            "The upstream refusal response could not be read.",
        ),
    }
}

// A non-2xx SSE body was never delivered as a successful response. Only an
// authoritative match and successful immutable charge can turn it into a
// billable refusal; otherwise preserve the original status, headers and body.
fn billable_http_sse_refusal(
    response: Response,
    fee: &HandlingFeeState,
    pricing: &PricingCatalog,
    model: &str,
    requested_stream: bool,
) -> Response {
    if !fee.matched() {
        return response;
    }
    let Some(risk) = fee.terminal_public_refusal() else {
        return response;
    };
    let raw_output_tokens = fee
        .observed_upstream_usage()
        .map(|usage| usage.output_tokens)
        .unwrap_or_default();
    let Ok(Some(charge)) = fee.charge(pricing, model, raw_output_tokens) else {
        return response;
    };
    let text = format!(
        "Request refused by the upstream ({}): {}",
        risk.code, risk.message
    );
    let (mut parts, _body) = response.into_parts();
    let id = parts
        .headers
        .get("request-id")
        .or_else(|| parts.headers.get("x-request-id"))
        .and_then(|value| value.to_str().ok())
        .unwrap_or("msg_policy_refusal")
        .to_string();
    parts.status = StatusCode::OK;
    parts.headers.remove(header::CONTENT_LENGTH);
    parts.headers.remove(header::CONTENT_ENCODING);
    parts.headers.remove(header::RETRY_AFTER);
    if requested_stream {
        parts.headers.insert(
            header::CONTENT_TYPE,
            axum::http::HeaderValue::from_static("text/event-stream"),
        );
        parts.headers.insert(
            header::CACHE_CONTROL,
            axum::http::HeaderValue::from_static("no-cache"),
        );
        return Response::from_parts(
            parts,
            Body::from(refusal_events(
                &id,
                model,
                &text,
                refusal_usage(fee, charge.billable_output_tokens),
                0,
                true,
            )),
        );
    }
    parts.headers.insert(
        header::CONTENT_TYPE,
        axum::http::HeaderValue::from_static("application/json"),
    );
    let value = json!({"id":id,"type":"message","role":"assistant","model":model,
        "content":[{"type":"text","text":text}],"stop_reason":"end_turn","stop_sequence":null,
        "usage":usage(refusal_usage(fee, charge.billable_output_tokens))});
    Response::from_parts(parts, Json(value).into_response().into_body())
}

fn refusal_events(
    id: &str,
    model: &str,
    text: &str,
    billable_usage: CacheUsage,
    index: i64,
    include_start: bool,
) -> String {
    let mut events = Vec::new();
    if include_start {
        let mut initial_usage = billable_usage;
        initial_usage.output_tokens = 0;
        events.push(SseEvent::new("message_start", json!({"type":"message_start","message":{"id":id,"type":"message","role":"assistant","model":model,"content":[],"stop_reason":null,"stop_sequence":null,"usage":usage(initial_usage)}})));
    }
    events.extend([
        SseEvent::new("content_block_start", json!({"type":"content_block_start","index":index,"content_block":{"type":"text","text":""}})),
        SseEvent::new("content_block_delta", json!({"type":"content_block_delta","index":index,"delta":{"type":"text_delta","text":text}})),
        SseEvent::new("content_block_stop", json!({"type":"content_block_stop","index":index})),
        SseEvent::new("message_delta", json!({"type":"message_delta","delta":{"stop_reason":"end_turn","stop_sequence":null},"usage":usage(billable_usage)})),
        SseEvent::new("message_stop", json!({"type":"message_stop"})),
    ]);
    events
        .into_iter()
        .map(|event| event.to_sse_string())
        .collect()
}

fn sse_delimiter(buffer: &[u8]) -> Option<(usize, usize)> {
    let lf = buffer
        .windows(2)
        .position(|pair| pair == b"\n\n")
        .map(|index| (index, 2));
    let crlf = buffer
        .windows(4)
        .position(|part| part == b"\r\n\r\n")
        .map(|index| (index, 4));
    match (lf, crlf) {
        (Some(a), Some(b)) => Some(if a.0 <= b.0 { a } else { b }),
        (Some(value), None) | (None, Some(value)) => Some(value),
        (None, None) => None,
    }
}

fn event_value(event: &[u8]) -> Option<Value> {
    let text = std::str::from_utf8(event).ok()?;
    let data = text
        .lines()
        .filter_map(|line| line.strip_prefix("data:").map(str::trim_start))
        .collect::<Vec<_>>()
        .join("\n");
    serde_json::from_str(&data).ok()
}

// A client must never receive half a tool invocation followed by a synthetic
// normal completion. Hold tool frames until their arguments form an object;
// preserve unmatched failures exactly, but omit unfinished tools on a matched
// refusal. The ordinary upstream evidence remains owned by the inner handler.
struct PendingTool {
    index: i64,
    frames: Vec<Vec<u8>>,
    bytes: usize,
    input: String,
    initial_object: bool,
    saw_delta: bool,
    stopped: bool,
    validity: Option<bool>,
}

impl PendingTool {
    fn complete(&mut self) -> bool {
        if !self.stopped {
            return false;
        }
        if let Some(valid) = self.validity {
            return valid;
        }
        let valid = if self.saw_delta {
            serde_json::from_str::<Value>(&self.input).is_ok_and(|value| value.is_object())
        } else {
            self.initial_object
        };
        self.validity = Some(valid);
        valid
    }
}

struct FeeStream {
    source: std::pin::Pin<Box<dyn Stream<Item = Result<Bytes, axum::Error>> + Send>>,
    buffer: Vec<u8>,
    ready: VecDeque<Result<Bytes, axum::Error>>,
    fee: Arc<HandlingFeeState>,
    pricing: Arc<PricingCatalog>,
    model: String,
    started: bool,
    next_index: i64,
    delivered: Delivery,
    terminal: bool,
    open_blocks: BTreeSet<i64>,
    index_map: BTreeMap<i64, i64>,
    pending_tool: Option<PendingTool>,
}

impl FeeStream {
    fn push(&mut self, kind: &str, data: Value) {
        self.ready
            .push_back(Ok(Bytes::from(SseEvent::new(kind, data).to_sse_string())));
    }

    fn forward(&mut self, raw: Vec<u8>, mut value: Option<Value>) {
        let mut rewritten = false;
        if let Some(value) = value.as_mut() {
            let kind = value
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if kind == "message_start" {
                self.started = true;
                if self.fee.terminal_public_refusal().is_some()
                    && let Some(upstream_usage) = self.fee.observed_upstream_usage()
                {
                    value["message"]["usage"]["input_tokens"] = json!(upstream_usage.input_tokens);
                    value["message"]["usage"]["cache_read_input_tokens"] =
                        json!(upstream_usage.cache_read_input_tokens);
                    value["message"]["usage"]["cache_creation_input_tokens"] =
                        json!(upstream_usage.cache_creation_input_tokens);
                    if let Some(breakdown) = upstream_usage.cache_creation_breakdown_json() {
                        value["message"]["usage"]["cache_creation"] = breakdown;
                    } else if let Some(usage) = value["message"]["usage"].as_object_mut() {
                        usage.remove("cache_creation");
                    }
                    rewritten = true;
                }
                if let Some(model) = value
                    .pointer("/message/model")
                    .and_then(Value::as_str)
                    .filter(|model| !model.is_empty())
                {
                    self.model = model.to_string();
                }
            }
            if let Some(original) = value.get("index").and_then(Value::as_i64) {
                if kind == "content_block_start" {
                    self.index_map.insert(original, self.next_index);
                    self.open_blocks.insert(self.next_index);
                    self.next_index += 1;
                }
                if let Some(index) = self.index_map.get(&original).copied() {
                    if index != original {
                        value["index"] = json!(index);
                        rewritten = true;
                    }
                    if kind == "content_block_stop" {
                        self.open_blocks.remove(&index);
                    }
                }
            }
            if kind == "message_delta"
                && self.fee.matched()
                && let Some(output) = value
                    .pointer("/usage/output_tokens")
                    .and_then(Value::as_i64)
                && let Ok(output) = i32::try_from(output)
                && let Ok(Some(charge)) = self.fee.preview_charge(
                    &self.pricing,
                    &self.model,
                    self.fee
                        .terminal_public_refusal()
                        .and_then(|_| self.fee.observed_upstream_usage())
                        .map(|usage| usage.output_tokens)
                        .unwrap_or(output),
                )
            {
                value["usage"]["output_tokens"] = json!(charge.billable_output_tokens);
                if self.fee.terminal_public_refusal().is_some()
                    && self.fee.observed_upstream_usage().is_some()
                {
                    value["usage"] = usage(refusal_usage(&self.fee, charge.billable_output_tokens));
                }
                rewritten = true;
            }
            self.delivered.observe_value(value);
        }
        if rewritten {
            let value = value.unwrap();
            let kind = value["type"].as_str().unwrap_or("message").to_string();
            self.push(&kind, value);
        } else {
            self.ready.push_back(Ok(Bytes::from(raw)));
        }
    }

    fn flush_pending_tool(&mut self, omit_invalid: bool) {
        let Some(tool) = self.pending_tool.take() else {
            return;
        };
        for frame in tool.frames {
            let value = event_value(&frame);
            let belongs_to_tool = value.as_ref().is_some_and(|value| {
                value.get("index").and_then(Value::as_i64) == Some(tool.index)
                    && matches!(
                        value.get("type").and_then(Value::as_str),
                        Some("content_block_start" | "content_block_delta" | "content_block_stop")
                    )
            });
            if !omit_invalid || !belongs_to_tool {
                self.forward(frame, value);
            }
        }
    }

    fn billable_refusal(&mut self, error: Option<&Value>) -> bool {
        if !self.fee.matched() || self.fee.terminal_public_refusal().is_none() {
            return false;
        }
        let text = self
            .fee
            .terminal_public_refusal()
            .map(|risk| {
                format!(
                    "Request refused by the upstream ({}): {}",
                    risk.code, risk.message
                )
            })
            .or_else(|| error.and_then(refusal_text));
        let Some(text) = text else {
            return false;
        };
        // A failed price calculation must preserve the original error stream.
        // Project any safe frames held after an invalid tool without consuming
        // those frames until the immutable charge has been selected.
        let mut delivered = self.delivered.clone();
        if let Some(tool) = self.pending_tool.as_ref() {
            for frame in &tool.frames {
                if let Some(value) = event_value(frame) {
                    let belongs_to_tool = value.get("index").and_then(Value::as_i64)
                        == Some(tool.index)
                        && matches!(
                            value.get("type").and_then(Value::as_str),
                            Some(
                                "content_block_start"
                                    | "content_block_delta"
                                    | "content_block_stop"
                            )
                        );
                    if !belongs_to_tool {
                        delivered.observe_value(&value);
                    }
                }
            }
        }
        let observed_output_tokens = self
            .fee
            .observed_upstream_usage()
            .map(|usage| usage.output_tokens)
            .unwrap_or_default();
        let Ok(Some(charge)) = self.fee.charge(
            &self.pricing,
            &self.model,
            observed_output_tokens.max(delivered.partial_usage().output_tokens),
        ) else {
            return false;
        };
        self.flush_pending_tool(true);
        if !self.started {
            let mut initial_usage = refusal_usage(&self.fee, 0);
            initial_usage.output_tokens = 0;
            self.push("message_start", json!({"type":"message_start","message":{"id":"msg_policy_refusal","type":"message","role":"assistant","model":self.model,"content":[],"stop_reason":null,"stop_sequence":null,"usage":usage(initial_usage)}}));
            self.started = true;
        }
        let open = std::mem::take(&mut self.open_blocks);
        for index in open {
            self.push(
                "content_block_stop",
                json!({"type":"content_block_stop","index":index}),
            );
        }
        let index = self.next_index;
        self.push("content_block_start", json!({"type":"content_block_start","index":index,"content_block":{"type":"text","text":""}}));
        self.push("content_block_delta", json!({"type":"content_block_delta","index":index,"delta":{"type":"text_delta","text":text}}));
        self.push(
            "content_block_stop",
            json!({"type":"content_block_stop","index":index}),
        );
        let billable_usage = refusal_usage(&self.fee, charge.billable_output_tokens);
        self.push("message_delta", json!({"type":"message_delta","delta":{"stop_reason":"end_turn","stop_sequence":null},"usage":usage(billable_usage)}));
        self.push("message_stop", json!({"type":"message_stop"}));
        self.terminal = true;
        true
    }

    fn processing_limit(&mut self, message: &str) {
        if self.billable_refusal(None) {
            return;
        }
        self.pending_tool = None;
        self.push("error", json!({"type":"error","error":{"type":"api_error","code":"response_processing_limit","source":"local","message":message}}));
        self.terminal = true;
    }

    fn event(&mut self, raw: Vec<u8>) {
        let value = event_value(&raw);
        let kind = value
            .as_ref()
            .and_then(|value| value.get("type"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if kind == "error" {
            if self.billable_refusal(value.as_ref()) {
                return;
            }
            self.flush_pending_tool(false);
            self.forward(raw, value);
            self.terminal = true;
            return;
        }
        if self.pending_tool.is_none()
            && kind == "content_block_start"
            && value
                .as_ref()
                .and_then(|value| value.pointer("/content_block/type"))
                .and_then(Value::as_str)
                .is_some_and(|kind| matches!(kind, "tool_use" | "server_tool_use"))
        {
            let value = value.as_ref().unwrap();
            self.pending_tool = Some(PendingTool {
                index: value.get("index").and_then(Value::as_i64).unwrap_or(0),
                frames: Vec::new(),
                bytes: 0,
                input: String::new(),
                initial_object: value
                    .pointer("/content_block/input")
                    .is_some_and(Value::is_object),
                saw_delta: false,
                stopped: false,
                validity: None,
            });
        }
        if let Some(tool) = self.pending_tool.as_mut() {
            let incoming_input_bytes = value
                .as_ref()
                .and_then(|value| value.pointer("/delta/partial_json"))
                .and_then(Value::as_str)
                .map_or(0, str::len);
            if tool
                .bytes
                .saturating_add(tool.input.len())
                .saturating_add(raw.len())
                .saturating_add(incoming_input_bytes)
                > MAX_PENDING_TOOL_BYTES
            {
                self.processing_limit(
                    "An unfinished upstream tool response exceeded the supported response size.",
                );
                return;
            }
            if let Some(value) = value.as_ref()
                && value.get("index").and_then(Value::as_i64) == Some(tool.index)
            {
                if kind == "content_block_delta"
                    && value.pointer("/delta/type").and_then(Value::as_str)
                        == Some("input_json_delta")
                {
                    if let Some(part) = value.pointer("/delta/partial_json").and_then(Value::as_str)
                    {
                        tool.saw_delta = true;
                        tool.input.push_str(part);
                        tool.validity = None;
                    }
                } else if kind == "content_block_stop" {
                    tool.stopped = true;
                }
            }
            tool.bytes += raw.len();
            tool.frames.push(raw);
            if tool.complete() || kind == "message_stop" {
                self.flush_pending_tool(false);
            }
            if kind == "message_stop" {
                self.terminal = true;
            }
            return;
        }
        let terminal = kind == "message_stop";
        self.forward(raw, value);
        if terminal {
            self.terminal = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        kiro::model::events::MetadataEvent,
        model::request_screening::{UpstreamHandlingFeeConfig, UpstreamHandlingFeeMode},
    };

    fn fee(matched: bool) -> Arc<HandlingFeeState> {
        let fee = Arc::new(HandlingFeeState::new(
            UpstreamHandlingFeeConfig {
                enabled: true,
                mode: UpstreamHandlingFeeMode::OutputTokens,
                output_tokens: 1234,
                ..Default::default()
            },
            vec!["CYBER".into()],
        ));
        if matched {
            let metadata: MetadataEvent = serde_json::from_value(json!({"stopReason":"CONTENT_FILTERED","stopDetails":{"refusal":{"category":"CYBER","explanation":"The selected model cannot continue this conversation."}}})).unwrap();
            assert!(fee.observe_trusted(&metadata));
        }
        fee
    }

    fn blocked() -> Response {
        super::super::risk_error::RiskError {
            code: "upstream_cyber".into(),
            source: "upstream".into(),
            tags: vec!["upstream_error".into(), "upstream:cyber".into()],
            message: "The upstream refused this conversation (category: CYBER).".into(),
            rule_ids: vec![],
        }
        .response(StatusCode::FORBIDDEN, "req_fee_delivery")
    }

    fn observed_refusal_usage(fee: &HandlingFeeState) {
        fee.set_observed_upstream_usage(CacheUsage {
            total_input_tokens: 1_750,
            input_tokens: 1_000,
            output_tokens: 900,
            cache_creation_input_tokens: 500,
            cache_read_input_tokens: 250,
            cache_creation_5m_input_tokens: 500,
            cache_creation_1h_input_tokens: 0,
        });
    }

    #[tokio::test]
    async fn handling_fee_json_refusal_keeps_real_input_cache_and_adds_to_raw_output() {
        let fee = fee(true);
        observed_refusal_usage(&fee);
        let source = Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({
                "id":"msg_fee_json",
                "type":"message",
                "role":"assistant",
                "model":"claude-sonnet-4-6",
                "content":[],
                "usage":{"input_tokens":0,"output_tokens":0,"cache_read_input_tokens":0,"cache_creation_input_tokens":0}
            }).to_string()))
            .unwrap();
        let response = deliver(
            source,
            fee,
            Arc::new(PricingCatalog::default()),
            "claude-sonnet-4-6".into(),
            false,
        )
        .await;
        let body = axum::body::to_bytes(response.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let value: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(value["usage"]["input_tokens"], 1_000);
        assert_eq!(value["usage"]["cache_read_input_tokens"], 250);
        assert_eq!(value["usage"]["cache_creation_input_tokens"], 500);
        assert_eq!(value["usage"]["output_tokens"], 2_134);
    }

    #[tokio::test]
    async fn handling_fee_stream_refusal_keeps_real_input_cache_and_adds_to_raw_output() {
        let fee = fee(true);
        observed_refusal_usage(&fee);
        let start = SseEvent::new("message_start", json!({
            "type":"message_start",
            "message":{"id":"msg_fee_stream","type":"message","role":"assistant","model":"claude-sonnet-4-6","content":[],"usage":{"input_tokens":1000,"output_tokens":0,"cache_read_input_tokens":250,"cache_creation_input_tokens":500}}
        })).to_sse_string();
        let error = SseEvent::new("error", json!({
            "type":"error",
            "error":{"type":"permission_error","code":"upstream_cyber","source":"upstream","message":"refused"}
        })).to_sse_string();
        let source = Response::builder()
            .header(header::CONTENT_TYPE, "text/event-stream")
            .body(Body::from(format!("{start}{error}")))
            .unwrap();
        let response = deliver(
            source,
            fee,
            Arc::new(PricingCatalog::default()),
            "claude-sonnet-4-6".into(),
            true,
        )
        .await;
        let body = axum::body::to_bytes(response.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let body = String::from_utf8(body.to_vec()).unwrap();
        let events = body
            .split("\n\n")
            .filter_map(|event| event_value(event.as_bytes()))
            .collect::<Vec<_>>();
        let start = events
            .iter()
            .find(|event| event["type"] == "message_start")
            .unwrap();
        let end = events
            .iter()
            .find(|event| event["type"] == "message_delta")
            .unwrap();
        assert_eq!(start["message"]["usage"]["input_tokens"], 1_000);
        assert_eq!(start["message"]["usage"]["cache_read_input_tokens"], 250);
        assert_eq!(
            start["message"]["usage"]["cache_creation_input_tokens"],
            500
        );
        assert_eq!(end["usage"]["output_tokens"], 2_134);
    }

    #[tokio::test]
    async fn handling_fee_late_refusal_usage_corrects_an_already_delivered_start() {
        let fee = fee(false);
        let start = SseEvent::new("message_start", json!({
            "type":"message_start", "message":{"id":"msg_late_fee","type":"message","role":"assistant","model":"claude-sonnet-4-6","content":[],"usage":{"input_tokens":0,"output_tokens":0,"cache_creation_input_tokens":0,"cache_read_input_tokens":0}}
        })).to_sse_string();
        let late_fee = fee.clone();
        let (ready, wait) = tokio::sync::oneshot::channel();
        let chunks = futures::stream::once(async move { Ok::<_,std::io::Error>(Bytes::from(start)) })
            .chain(futures::stream::once(async move {
                wait.await.unwrap();
                let metadata = serde_json::from_value(json!({"stopReason":"CONTENT_FILTERED","stopDetails":{"refusal":{"category":"CYBER"}}})).unwrap();
                assert!(late_fee.observe_trusted(&metadata));
                late_fee.set_observed_upstream_usage(CacheUsage {
                    total_input_tokens:1750, input_tokens:1000, output_tokens:900,
                    cache_read_input_tokens:250, cache_creation_input_tokens:500,
                    cache_creation_5m_input_tokens:400, cache_creation_1h_input_tokens:100,
                });
                Ok(Bytes::from(SseEvent::new("error", json!({"type":"error","error":{"type":"permission_error","source":"upstream","message":"refused"}})).to_sse_string()))
            }));
        let source = Response::builder()
            .header(header::CONTENT_TYPE, "text/event-stream")
            .body(Body::from_stream(chunks))
            .unwrap();
        let response = deliver(
            source,
            fee,
            Arc::new(PricingCatalog::default()),
            "claude-sonnet-4-6".into(),
            true,
        )
        .await;
        let mut stream = response.into_body().into_data_stream();
        let first = stream.next().await.unwrap().unwrap();
        assert_eq!(
            event_value(&first).unwrap()["message"]["usage"]["input_tokens"],
            0
        );
        ready.send(()).unwrap();
        let mut wire = Vec::new();
        while let Some(chunk) = stream.next().await {
            wire.extend_from_slice(&chunk.unwrap());
        }
        let wire = String::from_utf8(wire).unwrap();
        let events = wire
            .split("\n\n")
            .filter_map(|event| event_value(event.as_bytes()))
            .collect::<Vec<_>>();
        let end = events
            .iter()
            .find(|event| event["type"] == "message_delta")
            .unwrap();
        assert_eq!(end["usage"]["input_tokens"], 1000);
        assert_eq!(end["usage"]["cache_read_input_tokens"], 250);
        assert_eq!(end["usage"]["cache_creation_input_tokens"], 500);
        assert_eq!(
            end["usage"]["cache_creation"]["ephemeral_5m_input_tokens"],
            400
        );
        assert_eq!(
            end["usage"]["cache_creation"]["ephemeral_1h_input_tokens"],
            100
        );
        assert_eq!(end["usage"]["output_tokens"], 2134);
        assert_eq!(wire.matches("event: message_stop").count(), 1);
    }

    #[tokio::test]
    async fn global_pool_screening_fee_progress_usage_does_not_settle_intermediate_total() {
        let fee = fee(true);
        fee.begin_risk_handoff();
        let mut wire = SseEvent::new("message_start", json!({"type":"message_start","message":{"model":"claude-sonnet-4-6","usage":{"output_tokens":0}}})).to_sse_string();
        for output in [1, 4, 9] {
            wire.push_str(&SseEvent::new("message_delta", json!({"type":"message_delta","delta":{"stop_reason":if output==9 {Some("end_turn")}else{None}},"usage":{"output_tokens":output}})).to_sse_string());
        }
        wire.push_str(
            &SseEvent::new("message_stop", json!({"type":"message_stop"})).to_sse_string(),
        );
        let source = Response::builder()
            .header(header::CONTENT_TYPE, "text/event-stream")
            .body(Body::from(wire))
            .unwrap();
        let response = deliver(
            source,
            fee.clone(),
            Arc::new(PricingCatalog::default()),
            "claude-sonnet-4-6".into(),
            true,
        )
        .await;
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let body = String::from_utf8_lossy(&bytes);
        let outputs: Vec<_> = body
            .lines()
            .filter_map(|s| s.strip_prefix("data: "))
            .filter_map(|s| serde_json::from_str::<Value>(s).ok())
            .filter(|v| v["type"] == "message_delta")
            .map(|v| v["usage"]["output_tokens"].as_i64().unwrap())
            .collect();
        assert_eq!(outputs, vec![1235, 1238, 1243]);
        assert_eq!(
            fee.audit().unwrap()["applied"],
            false,
            "progress does not settle"
        );
        assert_eq!(
            fee.charge(&PricingCatalog::default(), "claude-sonnet-4-6", 9)
                .unwrap()
                .unwrap()
                .billable_output_tokens,
            1243
        );
    }

    #[tokio::test]
    async fn handling_fee_delivery_billable_json_and_precommit_stream_keep_clear_refusal() {
        for requested_stream in [false, true] {
            let fee = fee(true);
            let response = deliver(
                blocked(),
                fee.clone(),
                Arc::new(PricingCatalog::default()),
                "claude-sonnet-4-6".into(),
                requested_stream,
            )
            .await;
            assert_eq!(response.status(), StatusCode::OK);
            assert!(response.headers().get("x-policy-fee-lookup").is_none());
            let content_type = response.headers()[header::CONTENT_TYPE]
                .to_str()
                .unwrap()
                .to_string();
            let body = axum::body::to_bytes(response.into_body(), 1024 * 1024)
                .await
                .unwrap();
            let text = String::from_utf8(body.to_vec()).unwrap();
            assert!(text.contains("CYBER") && text.contains("refused"));
            assert!(!text.contains("amountUnits") && !text.contains("addedOutputTokens"));
            if requested_stream {
                assert_eq!(content_type, "text/event-stream");
                assert!(text.contains("event: message_stop"));
                assert!(!text.contains("event: error"));
                assert!(text.contains("\"output_tokens\":1234"));
            } else {
                let value: Value = serde_json::from_str(&text).unwrap();
                assert_eq!(value["type"], "message");
                assert!(value.get("error").is_none());
                assert_eq!(value["usage"]["output_tokens"], 1234);
            }
            assert_eq!(
                fee.charge(&PricingCatalog::default(), "ignored", 1234)
                    .unwrap()
                    .unwrap()
                    .added_output_tokens,
                1234
            );
        }
    }

    #[tokio::test]
    async fn handling_fee_delivery_unmatched_and_normal_responses_are_preserved() {
        let response = deliver(
            blocked(),
            fee(false),
            Arc::new(PricingCatalog::default()),
            "claude-sonnet-4-6".into(),
            true,
        )
        .await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        let body = axum::body::to_bytes(response.into_body(), 1024 * 1024)
            .await
            .unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap()["error"]["code"],
            "upstream_cyber"
        );
        let normal=Json(json!({"type":"message","content":[{"type":"text","text":"normal"}],"usage":{"output_tokens":7}})).into_response();
        let response = deliver(
            normal,
            fee(false),
            Arc::new(PricingCatalog::default()),
            "claude-sonnet-4-6".into(),
            false,
        )
        .await;
        let body = axum::body::to_bytes(response.into_body(), 1024 * 1024)
            .await
            .unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap()["usage"]["output_tokens"],
            7
        );
    }

    #[tokio::test]
    async fn handling_fee_delivery_partial_stream_charges_once_and_preserves_prior_content() {
        let prefix = refusal_events(
            "msg_partial",
            "claude-sonnet-4-6",
            "abcd",
            crate::anthropic::response_delivery::zero_usage(),
            0,
            true,
        );
        let prefix = prefix.split("event: message_delta").next().unwrap();
        let error=SseEvent::new("error",json!({"type":"error","error":{"type":"permission_error","code":"upstream_cyber","source":"upstream","message":"CYBER refusal"}})).to_sse_string();
        let wire = format!("{prefix}{error}");
        let chunks = wire
            .as_bytes()
            .chunks(17)
            .map(|part| Ok::<_, std::io::Error>(Bytes::copy_from_slice(part)))
            .collect::<Vec<_>>();
        let source = Response::builder()
            .header(header::CONTENT_TYPE, "text/event-stream")
            .body(Body::from_stream(futures::stream::iter(chunks)))
            .unwrap();
        let response = deliver(
            source,
            fee(true),
            Arc::new(PricingCatalog::default()),
            "claude-sonnet-4-6".into(),
            true,
        )
        .await;
        let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let wire = String::from_utf8(bytes.to_vec()).unwrap();
        assert_eq!(wire.matches("event: message_start").count(), 1);
        assert_eq!(wire.matches("event: message_stop").count(), 1);
        assert!(wire.contains("abcd") && wire.contains("CYBER"));
        assert!(wire.contains("\"output_tokens\":1235"));
        assert!(!wire.contains("event: error"));
    }

    #[tokio::test]
    async fn handling_fee_delivery_crlf_and_mixed_delimiters_preserve_the_charge() {
        for mixed in [false, true] {
            let prefix = refusal_events(
                "msg_crlf",
                "claude-sonnet-4-6",
                "abcd",
                crate::anthropic::response_delivery::zero_usage(),
                0,
                true,
            );
            let prefix = prefix.split("event: message_delta").next().unwrap();
            let error = SseEvent::new("error", json!({"type":"error","error":{"type":"permission_error","code":"upstream_cyber","source":"upstream","message":"CYBER refusal"}})).to_sse_string();
            let prefix = prefix.replace('\n', "\r\n");
            let error = if mixed {
                error
            } else {
                error.replace('\n', "\r\n")
            };
            let wire = format!("{prefix}{error}");
            let chunks = wire
                .as_bytes()
                .chunks(13)
                .map(|part| Ok::<_, std::io::Error>(Bytes::copy_from_slice(part)))
                .collect::<Vec<_>>();
            let source = Response::builder()
                .header(header::CONTENT_TYPE, "text/event-stream")
                .body(Body::from_stream(futures::stream::iter(chunks)))
                .unwrap();
            let response = deliver(
                source,
                fee(true),
                Arc::new(PricingCatalog::default()),
                "claude-sonnet-4-6".into(),
                true,
            )
            .await;
            let body = axum::body::to_bytes(response.into_body(), 1024 * 1024)
                .await
                .unwrap();
            let wire = String::from_utf8(body.to_vec()).unwrap();
            assert!(!wire.contains("event: error"), "mixed={mixed}: {wire}");
            assert!(
                wire.contains("\"output_tokens\":1235"),
                "mixed={mixed}: {wire}"
            );
            assert_eq!(wire.matches("event: message_start").count(), 1);
            assert_eq!(wire.matches("event: message_stop").count(), 1);
        }
    }

    #[tokio::test]
    async fn handling_fee_delivery_closes_an_open_partial_block_before_billable_refusal() {
        let start = SseEvent::new("message_start", json!({"type":"message_start","message":{"id":"msg_open","type":"message","role":"assistant","model":"claude-sonnet-4-6","content":[],"usage":{"input_tokens":0,"output_tokens":0}}})).to_sse_string();
        let block = SseEvent::new(
            "content_block_start",
            json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
        )
        .to_sse_string();
        let delta = SseEvent::new(
            "content_block_delta",
            json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"abcd"}}),
        )
        .to_sse_string();
        let error = SseEvent::new("error", json!({"type":"error","error":{"type":"permission_error","source":"upstream","code":"upstream_cyber","message":"CYBER refusal"}})).to_sse_string();
        let source = Response::builder()
            .header(header::CONTENT_TYPE, "text/event-stream")
            .body(Body::from(format!("{start}{block}{delta}{error}")))
            .unwrap();
        let response = deliver(
            source,
            fee(true),
            Arc::new(PricingCatalog::default()),
            "claude-sonnet-4-6".into(),
            true,
        )
        .await;
        let body = axum::body::to_bytes(response.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let wire = String::from_utf8(body.to_vec()).unwrap();
        let mut open = std::collections::BTreeSet::new();
        let mut stops = 0;
        for data in wire.lines().filter_map(|line| line.strip_prefix("data:")) {
            let value: Value = serde_json::from_str(data.trim()).unwrap();
            let kind = value["type"].as_str().unwrap();
            if kind == "content_block_start" {
                assert!(
                    open.is_empty(),
                    "the previous content block must close first: {wire}"
                );
                assert!(open.insert(value["index"].as_i64().unwrap()));
            } else if kind == "content_block_stop" {
                assert!(
                    open.remove(&value["index"].as_i64().unwrap()),
                    "unmatched block stop: {wire}"
                );
                stops += 1;
            } else if kind == "message_stop" {
                assert!(
                    open.is_empty(),
                    "normal completion cannot leave open blocks: {wire}"
                );
            }
        }
        assert_eq!(stops, 2);
        assert!(wire.contains("\"output_tokens\":1235"));
        assert_eq!(wire.matches("event: message_stop").count(), 1);
        assert!(!wire.contains("event: error"));
    }

    fn tool_stream(arguments: &str, stopped: bool, error: bool) -> String {
        let mut frames = vec![
            SseEvent::new(
                "message_start",
                json!({"type":"message_start","message":{"id":"msg_tool","type":"message","role":"assistant","model":"claude-sonnet-4-6","content":[],"usage":usage(crate::anthropic::response_delivery::zero_usage())}}),
            ),
            SseEvent::new(
                "content_block_start",
                json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"tool_test","name":"Bash","input":{}}}),
            ),
            SseEvent::new(
                "content_block_delta",
                json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":arguments}}),
            ),
        ];
        if stopped {
            frames.push(SseEvent::new(
                "content_block_stop",
                json!({"type":"content_block_stop","index":0}),
            ));
        }
        if error {
            frames.push(SseEvent::new("error", json!({"type":"error","error":{"type":"api_error","message":"generic masked transport error"}})));
        } else {
            frames.push(SseEvent::new("message_delta", json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":7}})));
            frames.push(SseEvent::new(
                "message_stop",
                json!({"type":"message_stop"}),
            ));
        }
        frames
            .into_iter()
            .map(|event| event.to_sse_string())
            .collect()
    }

    async fn collect_tool_stream(wire: String, fee: Arc<HandlingFeeState>) -> String {
        let chunks = wire
            .as_bytes()
            .chunks(11)
            .map(|part| Ok::<_, std::io::Error>(Bytes::copy_from_slice(part)))
            .collect::<Vec<_>>();
        let source = Response::builder()
            .header(header::CONTENT_TYPE, "text/event-stream")
            .body(Body::from_stream(futures::stream::iter(chunks)))
            .unwrap();
        let response = deliver(
            source,
            fee,
            Arc::new(PricingCatalog::default()),
            "claude-sonnet-4-6".into(),
            true,
        )
        .await;
        String::from_utf8(
            axum::body::to_bytes(response.into_body(), 2 * MAX_PENDING_TOOL_BYTES)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap()
    }

    #[tokio::test]
    async fn handling_fee_delivery_unfinished_tools_are_not_fabricated_or_executed() {
        for stopped in [false, true] {
            let wire =
                collect_tool_stream(tool_stream("{\"command\":", stopped, true), fee(true)).await;
            assert!(
                !wire.contains("tool_use"),
                "an invalid tool must remain undelivered: {wire}"
            );
            assert!(!wire.contains("input_json_delta"));
            assert!(!wire.contains("generic masked transport error"));
            assert!(
                wire.contains("upstream_cyber"),
                "use the actual classified reason: {wire}"
            );
            assert!(wire.contains("\"output_tokens\":1234"));
            assert_eq!(wire.matches("event: message_stop").count(), 1);
            let start = wire
                .lines()
                .filter_map(|line| line.strip_prefix("data:"))
                .filter_map(|data| serde_json::from_str::<Value>(data.trim()).ok())
                .find(|value| value["type"] == "content_block_start")
                .unwrap();
            assert_eq!(
                start["index"], 0,
                "discarded tool frames must not leave an index gap"
            );
        }
    }

    #[tokio::test]
    async fn handling_fee_delivery_valid_tools_and_unmatched_errors_keep_original_frames() {
        for (arguments, stopped, error) in [
            ("{\"command\":\"printf test\"}", true, false),
            ("{\"command\":", false, true),
            ("{\"command\":", true, true),
        ] {
            let original = tool_stream(arguments, stopped, error);
            let returned = collect_tool_stream(original.clone(), fee(false)).await;
            assert_eq!(returned, original);
        }
    }

    #[tokio::test]
    async fn handling_fee_delivery_reuses_canonical_charge_without_charging_partial_output_twice() {
        let fee = fee(true);
        let canonical = fee
            .charge(&PricingCatalog::default(), "claude-sonnet-4-6", 7)
            .unwrap()
            .unwrap();
        assert_eq!(canonical.billable_output_tokens, 1241);
        let original = tool_stream("{\"command\":", false, true);
        let returned = collect_tool_stream(original, fee.clone()).await;
        assert!(returned.contains("\"output_tokens\":1241"), "{returned}");
        let audit = fee.audit().unwrap();
        assert_eq!(audit["rawOutputTokens"], 7);
        assert_eq!(audit["addedOutputTokens"], 1234);
        assert_eq!(audit["billableOutputTokens"], 1241);
    }

    #[tokio::test]
    async fn handling_fee_delivery_processing_limit_never_switches_to_unchecked_passthrough() {
        for matched in [false, true] {
            let source = Response::builder()
                .header(header::CONTENT_TYPE, "text/event-stream")
                .body(Body::from("a".repeat(MAX_SSE_EVENT + 1)))
                .unwrap();
            let state = fee(matched);
            let response = deliver(
                source,
                state.clone(),
                Arc::new(PricingCatalog::default()),
                "claude-sonnet-4-6".into(),
                true,
            )
            .await;
            let body = axum::body::to_bytes(response.into_body(), 1024 * 1024)
                .await
                .unwrap();
            let returned = String::from_utf8(body.to_vec()).unwrap();
            if matched {
                assert!(returned.contains("\"output_tokens\":1234"));
                assert!(!returned.contains("event: error"));
            } else {
                assert!(returned.contains("response_processing_limit"));
                assert!(state.audit().is_none());
            }
        }
    }

    #[tokio::test]
    async fn handling_fee_delivery_authoritative_reason_survives_oversized_http_error_and_stale_encoding()
     {
        for requested_stream in [false, true] {
            let source = Response::builder()
                .status(StatusCode::FORBIDDEN)
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::CONTENT_ENCODING, "gzip")
                .header(header::RETRY_AFTER, "60")
                .body(Body::from("x".repeat(MAX_ERROR_BODY + 1)))
                .unwrap();
            let response = deliver(
                source,
                fee(true),
                Arc::new(PricingCatalog::default()),
                "claude-sonnet-4-6".into(),
                requested_stream,
            )
            .await;
            assert_eq!(response.status(), StatusCode::OK);
            assert!(response.headers().get(header::CONTENT_ENCODING).is_none());
            assert!(response.headers().get(header::RETRY_AFTER).is_none());
            let body = axum::body::to_bytes(response.into_body(), 1024 * 1024)
                .await
                .unwrap();
            let returned = String::from_utf8(body.to_vec()).unwrap();
            assert!(returned.contains("upstream_cyber"));
            assert!(returned.contains("\"output_tokens\":1234"));
        }
    }
    #[tokio::test]
    async fn handling_fee_delivery_http_error_sse_uses_zero_raw_and_only_valid_charge_returns_200()
    {
        for requested_stream in [false, true] {
            let raw = tool_stream("{\"command\":", false, true);
            let fee = fee(true);
            let source = Response::builder()
                .status(StatusCode::FORBIDDEN)
                .header(header::CONTENT_TYPE, "text/event-stream")
                .header(header::RETRY_AFTER, "60")
                .body(Body::from(raw))
                .unwrap();
            let response = deliver(
                source,
                fee.clone(),
                Arc::new(PricingCatalog::default()),
                "claude-sonnet-4-6".into(),
                requested_stream,
            )
            .await;
            assert_eq!(response.status(), StatusCode::OK);
            assert!(response.headers().get(header::RETRY_AFTER).is_none());
            let body = axum::body::to_bytes(response.into_body(), 1024 * 1024)
                .await
                .unwrap();
            let body = String::from_utf8(body.to_vec()).unwrap();
            assert!(!body.contains("tool_use"));
            assert!(body.contains("\"output_tokens\":1234"));
            assert!(body.contains("upstream_cyber"));
            assert_eq!(fee.audit().unwrap()["rawOutputTokens"], 0);
        }
        let fee = Arc::new(HandlingFeeState::new(
            UpstreamHandlingFeeConfig {
                enabled: true,
                mode: UpstreamHandlingFeeMode::Usd,
                amount_usd: "0.05".into(),
                ..Default::default()
            },
            vec!["CYBER".into()],
        ));
        let metadata: MetadataEvent = serde_json::from_value(
            json!({"stopReason":"CONTENT_FILTERED","stopDetails":{"refusal":{"category":"CYBER"}}}),
        )
        .unwrap();
        assert!(fee.observe_trusted(&metadata));
        let original = tool_stream("{\"command\":", false, true);
        let source = Response::builder()
            .status(StatusCode::FORBIDDEN)
            .header(header::CONTENT_TYPE, "text/event-stream")
            .header(header::RETRY_AFTER, "60")
            .body(Body::from(original.clone()))
            .unwrap();
        let response = deliver(
            source,
            fee.clone(),
            Arc::new(PricingCatalog::default()),
            "unpriced-review-model".into(),
            true,
        )
        .await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert_eq!(response.headers()[header::RETRY_AFTER], "60");
        let body = axum::body::to_bytes(response.into_body(), 1024 * 1024)
            .await
            .unwrap();
        assert_eq!(body.as_ref(), original.as_bytes());
        assert_eq!(fee.audit().unwrap()["applied"], false);
    }

    #[tokio::test]
    async fn handling_fee_delivery_body_error_after_match_preserves_actual_partial_usage() {
        let prefix = refusal_events(
            "msg_read_error",
            "claude-sonnet-4-6",
            "abcd",
            crate::anthropic::response_delivery::zero_usage(),
            0,
            true,
        );
        let prefix = prefix
            .split("event: message_delta")
            .next()
            .unwrap()
            .to_string();
        for matched in [false, true] {
            let fee = fee(matched);
            let source = Response::builder()
                .header(header::CONTENT_TYPE, "text/event-stream")
                .body(Body::from_stream(futures::stream::iter(vec![
                    Ok::<Bytes, std::io::Error>(Bytes::from(prefix.clone())),
                    Err(std::io::Error::new(
                        std::io::ErrorKind::UnexpectedEof,
                        "fixture stream interrupted",
                    )),
                ])))
                .unwrap();
            let response = deliver(
                source,
                fee.clone(),
                Arc::new(PricingCatalog::default()),
                "claude-sonnet-4-6".into(),
                true,
            )
            .await;
            if matched {
                assert_eq!(
                    fee.audit().unwrap()["applied"],
                    false,
                    "normal 200 partial streams are not charged at headers"
                );
            }
            let body = axum::body::to_bytes(response.into_body(), 1024 * 1024).await;
            if matched {
                let body = String::from_utf8(body.unwrap().to_vec()).unwrap();
                assert!(body.contains("abcd"));
                assert!(body.contains("\"output_tokens\":1235"));
                assert_eq!(body.matches("event: message_stop").count(), 1);
                assert!(!body.contains("event: error"));
                assert_eq!(fee.audit().unwrap()["rawOutputTokens"], 1);
            } else {
                assert!(body.is_err());
                assert!(fee.audit().is_none());
            }
        }
    }
}
