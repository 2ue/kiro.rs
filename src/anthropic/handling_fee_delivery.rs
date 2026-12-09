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

fn error_explicitly_invalidates_fee_evidence(value: &Value) -> bool {
    let Some(error) = value.get("error") else {
        return false;
    };
    let source = error
        .get("source")
        .or_else(|| value.get("source"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    source.eq_ignore_ascii_case("local")
        || ["type", "code"].into_iter().any(|field| {
            error
                .get(field)
                .and_then(Value::as_str)
                .is_some_and(|kind| {
                    kind.to_ascii_lowercase().starts_with("local_")
                        || super::handling_fee::non_chargeable_error_kind(kind)
                })
        })
}

fn is_current_billable_refusal_projection(value: &Value, fee: &HandlingFeeState) -> bool {
    let Some(error) = value.get("error") else {
        return false;
    };
    let source = error
        .get("source")
        .or_else(|| value.get("source"))
        .and_then(Value::as_str);
    let code = error
        .get("code")
        .and_then(Value::as_str)
        .or_else(|| error.get("type").and_then(Value::as_str));
    // Only our explicit public refusal projection can retain already validated
    // evidence. ExternalAuthoritativeRefusal emits this exact invalid-request
    // shape after observing the original content_filtered error. Ordinary
    // validation/auth/transport errors cannot borrow its code to qualify.
    let projected_type = error.get("type").and_then(Value::as_str);
    let external_content_projection = projected_type == Some("invalid_request_error")
        && error.get("status").and_then(Value::as_u64) == Some(400)
        && code == Some("session_cannot_continue")
        && error
            .get("tags")
            .and_then(Value::as_array)
            .is_some_and(|tags| {
                [
                    "upstream_error",
                    "upstream:content_filtered",
                    "upstream:session_cannot_continue",
                ]
                .into_iter()
                .all(|tag| tags.iter().any(|value| value.as_str() == Some(tag)))
            });
    fee.chargeable()
        && (projected_type == Some("permission_error") || external_content_projection)
        && source.is_some_and(|source| source.eq_ignore_ascii_case("upstream"))
        && code.is_some_and(|code| {
            fee.terminal_public_refusal()
                .is_some_and(|risk| risk.code.eq_ignore_ascii_case(code))
        })
}

fn has_current_external_content_refusal(fee: &HandlingFeeState) -> bool {
    // HTTP400 is only our public projection; the external recorder has already
    // checked the original upstream status before freezing this decision.
    fee.finalized_charge().is_some()
        && fee.chargeable()
        && fee
            .terminal_public_refusal()
            .is_some_and(|risk| risk.code == "session_cannot_continue")
}

fn is_current_external400_refusal_projection(value: &Value, fee: &HandlingFeeState) -> bool {
    value.pointer("/error/type").and_then(Value::as_str) == Some("invalid_request_error")
        && is_current_billable_refusal_projection(value, fee)
}

fn observe_chargeable_error_envelope(value: &Value, fee: &HandlingFeeState) -> bool {
    if is_current_billable_refusal_projection(value, fee) {
        return true;
    }
    if error_explicitly_invalidates_fee_evidence(value) {
        fee.clear_current_charge_eligibility();
        return false;
    }
    let observed = fee.observe_upstream_error_json(value);
    let accepted = fee.chargeable() && observed;
    if !accepted {
        fee.clear_current_charge_eligibility();
    }
    accepted
}

fn observe_chargeable_sse_error_body(
    body: &[u8],
    fee: &HandlingFeeState,
    require_external400_projection: bool,
) -> bool {
    let mut buffer = body.to_vec();
    let mut saw_error = false;
    let mut accepted = false;
    while let Some((end, delimiter)) = sse_delimiter(&buffer) {
        let event = buffer.drain(..end + delimiter).collect::<Vec<_>>();
        let name_is_error = external_sse_event_is_error(&event);
        let Some(value) = event_value(&event) else {
            if name_is_error {
                saw_error = true;
                accepted = false;
                fee.clear_current_charge_eligibility();
            }
            continue;
        };
        if name_is_error || value.get("type").and_then(Value::as_str) == Some("error") {
            saw_error = true;
            accepted = (!require_external400_projection
                || is_current_external400_refusal_projection(&value, fee))
                && observe_chargeable_error_envelope(&value, fee);
            if !accepted {
                fee.clear_current_charge_eligibility();
            }
        }
    }
    if !buffer.is_empty()
        && let Some(value) = event_value(&buffer)
        && value.get("type").and_then(Value::as_str) == Some("error")
    {
        saw_error = true;
        accepted = (!require_external400_projection
            || is_current_external400_refusal_projection(&value, fee))
            && observe_chargeable_error_envelope(&value, fee);
        if !accepted {
            fee.clear_current_charge_eligibility();
        }
    }
    saw_error && accepted
}

fn external_sse_event_is_error(event: &[u8]) -> bool {
    std::str::from_utf8(event).ok().is_some_and(|text| {
        text.lines().any(|line| {
            line.trim_end_matches('\r')
                .strip_prefix("event:")
                .is_some_and(|name| name.trim().eq_ignore_ascii_case("error"))
        })
    })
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
        return billable_http_sse_refusal(response, &fee, &pricing, &model, requested_stream).await;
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
            pending_terminal_delta: None,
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
                        state.fee.clear_current_charge_eligibility();
                        state.flush_pending_tool(true);
                        state.finalize_pending_terminal_delta(false);
                        state.ready.push_back(Err(error));
                        state.terminal = true;
                    }
                    None => {
                        if !state.buffer.is_empty() {
                            let event = std::mem::take(&mut state.buffer);
                            state.event(event);
                        }
                        if !state.terminal {
                            state.fee.clear_current_charge_eligibility();
                            state.flush_pending_tool(true);
                            state.finalize_pending_terminal_delta(false);
                        }
                        state.terminal = true;
                    }
                }
            }
        });
        return Response::from_parts(parts, Body::from_stream(wrapped));
    }
    if response.status().is_success() && (fee.finalized_charge().is_some() || fee.chargeable()) {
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
        if let Ok(mut value) = serde_json::from_slice::<Value>(&bytes) {
            let terminal_refusal = value
                .get("stop_reason")
                .and_then(Value::as_str)
                .is_some_and(|reason| reason.eq_ignore_ascii_case("refusal"));
            if !terminal_refusal {
                fee.clear_current_charge_eligibility();
            }
            // A final content refusal invalidates tools in a buffered JSON
            // response just as it does in SSE. Keep genuine text and usage.
            let mut tools_removed = false;
            if terminal_refusal
                && fee.terminal_public_refusal().is_some()
                && value.get("type").and_then(Value::as_str) == Some("message")
                && let Some(content) = value.get_mut("content").and_then(Value::as_array_mut)
            {
                let original_len = content.len();
                content.retain(|block| {
                    !matches!(
                        block.get("type").and_then(Value::as_str),
                        Some("tool_use" | "server_tool_use")
                    )
                });
                tools_removed = content.len() != original_len;
            }
            let output = value
                .pointer("/usage/output_tokens")
                .and_then(Value::as_i64)
                .and_then(|output| i32::try_from(output).ok())
                .map(|output| {
                    fee.observed_upstream_usage()
                        .map(|usage| usage.output_tokens.max(output))
                        .unwrap_or(output)
                });
            if terminal_refusal
                && value.get("type").and_then(Value::as_str) == Some("message")
                && let Some(output) = output
                && let Some(charge) = fee
                    .finalized_charge()
                    .or_else(|| fee.charge(&pricing, &model, output).ok().flatten())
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
            if tools_removed {
                parts.headers.remove(header::CONTENT_LENGTH);
                parts.headers.remove(header::CONTENT_ENCODING);
                return Response::from_parts(parts, Json(value).into_response().into_body());
            }
        }
        return Response::from_parts(parts, Body::from(bytes));
    }
    // The external adapter maps its exact content-filter refusal to HTTP400.
    // Admit that current candidate only for body validation below; ordinary400
    // and every technical status keep the normal non-chargeable contract.
    let verify_external400 =
        response.status() == StatusCode::BAD_REQUEST && has_current_external_content_refusal(&fee);
    if !response.status().is_success()
        && !super::handling_fee::chargeable_http_status(Some(response.status().as_u16()))
        && !verify_external400
    {
        fee.clear_current_charge_eligibility();
        return response;
    }
    if !fee.chargeable() && fee.finalized_charge().is_none()
        || fee.terminal_public_refusal().is_none()
        || !response.status().is_client_error()
    {
        return response;
    }
    let (mut parts, body) = response.into_parts();
    let bytes = match axum::body::to_bytes(body, MAX_ERROR_BODY).await {
        Ok(bytes) => bytes,
        Err(_) => {
            fee.clear_current_charge_eligibility();
            return super::envelope::error_response(
                StatusCode::BAD_GATEWAY,
                "api_error",
                "The upstream refusal response could not be read.",
            );
        }
    };
    let parsed = serde_json::from_slice::<Value>(&bytes).ok();
    let Some(parsed) = parsed.as_ref() else {
        fee.clear_current_charge_eligibility();
        return Response::from_parts(parts, Body::from(bytes));
    };
    if verify_external400 && !is_current_external400_refusal_projection(parsed, &fee) {
        fee.clear_current_charge_eligibility();
        return Response::from_parts(parts, Body::from(bytes));
    }
    if !observe_chargeable_error_envelope(parsed, &fee) {
        return Response::from_parts(parts, Body::from(bytes));
    }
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
        .or_else(|| refusal_text(parsed));
    let raw_output_tokens = fee
        .observed_upstream_usage()
        .map(|usage| usage.output_tokens)
        .unwrap_or_default();
    let charge = if verify_external400 {
        fee.finalized_charge()
    } else {
        fee.finalized_charge().or_else(|| {
            fee.charge(&pricing, &model, raw_output_tokens)
                .ok()
                .flatten()
        })
    };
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
    Response::from_parts(parts, Body::from(bytes))
}

// A non-2xx SSE body was never delivered as a successful response. Only an
// authoritative match and successful immutable charge can turn it into a
// billable refusal; otherwise preserve the original status, headers and body.
async fn billable_http_sse_refusal(
    response: Response,
    fee: &HandlingFeeState,
    pricing: &PricingCatalog,
    model: &str,
    requested_stream: bool,
) -> Response {
    let verify_external400 =
        response.status() == StatusCode::BAD_REQUEST && has_current_external_content_refusal(fee);
    if !super::handling_fee::chargeable_http_status(Some(response.status().as_u16()))
        && !verify_external400
    {
        fee.clear_current_charge_eligibility();
        return response;
    }
    if !response.status().is_client_error() || !fee.chargeable() && fee.finalized_charge().is_none()
    {
        return response;
    }
    let (mut parts, body) = response.into_parts();
    let bytes = match axum::body::to_bytes(body, MAX_ERROR_BODY).await {
        Ok(bytes) => bytes,
        Err(_) => {
            fee.clear_current_charge_eligibility();
            return super::envelope::error_response(
                StatusCode::BAD_GATEWAY,
                "api_error",
                "The upstream refusal response could not be read.",
            );
        }
    };
    if !observe_chargeable_sse_error_body(&bytes, fee, verify_external400) {
        fee.clear_current_charge_eligibility();
        return Response::from_parts(parts, Body::from(bytes));
    }
    let Some(risk) = fee.terminal_public_refusal() else {
        return Response::from_parts(parts, Body::from(bytes));
    };
    let raw_output_tokens = fee
        .observed_upstream_usage()
        .map(|usage| usage.output_tokens)
        .unwrap_or_default();
    let charge = if verify_external400 {
        fee.finalized_charge()
    } else {
        fee.finalized_charge()
            .or_else(|| fee.charge(pricing, model, raw_output_tokens).ok().flatten())
    };
    let Some(charge) = charge else {
        return Response::from_parts(parts, Body::from(bytes));
    };
    let text = format!(
        "Request refused by the upstream ({}): {}",
        risk.code, risk.message
    );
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

// Hold all tool blocks and following frames in their original order until a
// clean message_stop. A complete tool can still be invalidated by a later
// refusal or transport failure in the same attempt.
struct PendingTool {
    indices: BTreeSet<i64>,
    frames: Vec<Vec<u8>>,
    bytes: usize,
}

impl PendingTool {
    fn is_tool_frame(&self, value: &Value) -> bool {
        value
            .get("index")
            .and_then(Value::as_i64)
            .is_some_and(|index| self.indices.contains(&index))
            && matches!(
                value.get("type").and_then(Value::as_str),
                Some("content_block_start" | "content_block_delta" | "content_block_stop")
            )
    }

    fn terminal_is_refusal(&self) -> bool {
        self.frames
            .iter()
            .rev()
            .find_map(|frame| {
                let value = event_value(frame)?;
                (value.get("type").and_then(Value::as_str) == Some("message_delta"))
                    .then(|| {
                        value
                            .pointer("/delta/stop_reason")
                            .and_then(Value::as_str)
                            .map(str::to_string)
                    })
                    .flatten()
            })
            .is_some_and(|reason| reason == "refusal")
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
    pending_terminal_delta: Option<(Vec<u8>, Value)>,
}

impl FeeStream {
    fn push(&mut self, kind: &str, data: Value) {
        self.ready
            .push_back(Ok(Bytes::from(SseEvent::new(kind, data).to_sse_string())));
    }

    /// Hold terminal usage until message_stop confirms a clean stream end. A
    /// later transport or local processing failure cannot leave a charged delta.
    fn finalize_pending_terminal_delta(&mut self, allow_fee: bool) {
        let Some((raw, mut value)) = self.pending_terminal_delta.take() else {
            if allow_fee {
                self.fee.clear_current_charge_eligibility();
            }
            return;
        };
        let mut rewritten = false;
        let terminal_reason = value
            .pointer("/delta/stop_reason")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if allow_fee
            && terminal_reason == "refusal"
            && self.fee.chargeable()
            && let Some(output) = value
                .pointer("/usage/output_tokens")
                .and_then(Value::as_i64)
            && let Ok(output) = i32::try_from(output)
            && let Ok(Some(charge)) = self.fee.charge(
                &self.pricing,
                &self.model,
                self.fee
                    .observed_upstream_usage()
                    .map(|usage| {
                        usage
                            .output_tokens
                            .max(self.delivered.partial_usage().output_tokens)
                            .max(output)
                    })
                    .unwrap_or_else(|| self.delivered.partial_usage().output_tokens.max(output)),
            )
        {
            value["usage"]["output_tokens"] = json!(charge.billable_output_tokens);
            if self.fee.observed_upstream_usage().is_some() {
                value["usage"] = usage(refusal_usage(&self.fee, charge.billable_output_tokens));
            }
            rewritten = true;
        } else if allow_fee && terminal_reason != "refusal" {
            // A trusted content-risk observation that ends in ordinary output
            // is not a billable refusal.
            self.fee.clear_current_charge_eligibility();
        }
        if !allow_fee {
            value["delta"]["stop_reason"] = Value::Null;
            rewritten = true;
        }
        self.delivered.observe_value(&value);
        if rewritten {
            let kind = value["type"].as_str().unwrap_or("message").to_string();
            self.push(&kind, value);
        } else {
            self.ready.push_back(Ok(Bytes::from(raw)));
        }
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
            let terminal_stop = value
                .pointer("/delta/stop_reason")
                .and_then(Value::as_str)
                .is_some_and(|reason| {
                    matches!(
                        reason,
                        "end_turn" | "max_tokens" | "stop_sequence" | "tool_use" | "refusal"
                    )
                });
            if kind == "message_delta" && terminal_stop {
                self.pending_terminal_delta = Some((raw, value.clone()));
                return;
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

    fn flush_pending_tool(&mut self, omit_tools: bool) {
        let Some(mut tool) = self.pending_tool.take() else {
            return;
        };
        for frame in std::mem::take(&mut tool.frames) {
            let value = event_value(&frame);
            let belongs_to_tool = value
                .as_ref()
                .is_some_and(|value| tool.is_tool_frame(value));
            if !omit_tools || !belongs_to_tool {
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
                    let belongs_to_tool = tool.is_tool_frame(&value);
                    if !belongs_to_tool {
                        delivered.observe_value(&value);
                    }
                }
            }
        }
        if let Some((_, terminal_delta)) = self.pending_terminal_delta.as_ref() {
            delivered.observe_value(terminal_delta);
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
        self.pending_terminal_delta = None;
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
        self.fee.clear_current_charge_eligibility();
        self.flush_pending_tool(true);
        self.finalize_pending_terminal_delta(false);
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
            let accepted = value
                .as_ref()
                .is_some_and(|value| observe_chargeable_error_envelope(value, &self.fee));
            if !accepted {
                self.fee.clear_current_charge_eligibility();
            }
            if self.fee.chargeable() && self.billable_refusal(value.as_ref()) {
                return;
            }
            self.flush_pending_tool(true);
            self.finalize_pending_terminal_delta(false);
            self.forward(raw, value);
            self.terminal = true;
            return;
        }
        if kind == "message_stop" {
            let terminal_refusal = self
                .pending_tool
                .as_ref()
                .is_some_and(PendingTool::terminal_is_refusal)
                || self
                    .pending_terminal_delta
                    .as_ref()
                    .is_some_and(|(_, value)| {
                        value.pointer("/delta/stop_reason").and_then(Value::as_str)
                            == Some("refusal")
                    });
            self.flush_pending_tool(terminal_refusal);
            self.finalize_pending_terminal_delta(true);
            self.forward(raw, value);
            self.terminal = true;
            return;
        }
        let tool_start = kind == "content_block_start"
            && value
                .as_ref()
                .and_then(|value| value.pointer("/content_block/type"))
                .and_then(Value::as_str)
                .is_some_and(|kind| matches!(kind, "tool_use" | "server_tool_use"));
        if tool_start && self.pending_tool.is_none() {
            self.pending_tool = Some(PendingTool {
                indices: BTreeSet::new(),
                frames: Vec::new(),
                bytes: 0,
            });
        }
        if let Some(tool) = self.pending_tool.as_mut() {
            if tool.bytes.saturating_add(raw.len()) > MAX_PENDING_TOOL_BYTES {
                self.processing_limit(
                    "An unfinished upstream tool response exceeded the supported response size.",
                );
                return;
            }
            if tool_start {
                tool.indices.insert(
                    value
                        .as_ref()
                        .unwrap()
                        .get("index")
                        .and_then(Value::as_i64)
                        .unwrap_or(0),
                );
            }
            tool.bytes += raw.len();
            tool.frames.push(raw);
            return;
        }
        self.forward(raw, value);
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
            let metadata: MetadataEvent = serde_json::from_value(json!({"stopReason":"CONTENT_FILTERED","stopDetails":{"refusal":{"category":"CYBER","explanation":"The upstream refused a cyber-risk request."}}})).unwrap();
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
                "stop_reason":"refusal",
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
                Ok(Bytes::from(SseEvent::new("error", json!({"type":"error","error":{"type":"permission_error","code":"upstream_cyber","source":"upstream","message":"refused"}})).to_sse_string()))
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
    async fn risk_handoff_clears_fee_candidate_but_preserves_target_progress_usage() {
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
        assert_eq!(outputs, vec![1, 4, 9]);
        assert_eq!(
            fee.audit().unwrap()["applied"],
            false,
            "progress does not settle"
        );
        assert!(fee.finalized_charge().is_none());
    }

    #[tokio::test]
    async fn successful_sse_preserves_usage_and_never_charges_prior_risk_candidate() {
        for complete in [false, true] {
            let fee = fee(true);
            let mut wire = SseEvent::new(
                "message_start",
                json!({"type":"message_start","message":{"model":"claude-sonnet-4-6","usage":{"output_tokens":0}}}),
            )
            .to_sse_string();
            wire.push_str(&SseEvent::new("message_delta", json!({"type":"message_delta","delta":{"stop_reason":null},"usage":{"output_tokens":3}})).to_sse_string());
            wire.push_str(&SseEvent::new("message_delta", json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":5}})).to_sse_string());
            if complete {
                wire.push_str(
                    &SseEvent::new("message_stop", json!({"type":"message_stop"})).to_sse_string(),
                );
            }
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
            let body = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            let events = String::from_utf8(body.to_vec())
                .unwrap()
                .split("\n\n")
                .filter_map(|event| event_value(event.as_bytes()))
                .collect::<Vec<_>>();
            let outputs = events
                .iter()
                .filter(|event| event["type"] == "message_delta")
                .map(|event| event["usage"]["output_tokens"].as_i64().unwrap())
                .collect::<Vec<_>>();
            assert_eq!(outputs, vec![3, 5]);
            assert!(fee.finalized_charge().is_none());
        }
    }

    #[tokio::test]
    async fn terminal_content_filtered_sse_refusal_is_charged_only_after_message_stop() {
        let fee = fee(true);
        let mut wire = SseEvent::new(
            "message_start",
            json!({"type":"message_start","message":{"model":"claude-sonnet-4-6","usage":{"output_tokens":0}}}),
        )
        .to_sse_string();
        wire.push_str(&SseEvent::new("message_delta", json!({"type":"message_delta","delta":{"stop_reason":"refusal"},"usage":{"output_tokens":5}})).to_sse_string());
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
        let events = String::from_utf8(bytes.to_vec())
            .unwrap()
            .split("\n\n")
            .filter_map(|event| event_value(event.as_bytes()))
            .collect::<Vec<_>>();
        let terminal = events
            .iter()
            .find(|event| event["type"] == "message_delta")
            .unwrap();
        assert_eq!(terminal["usage"]["output_tokens"], 1239);
        assert_eq!(fee.finalized_charge().unwrap().billable_output_tokens, 1239);
    }

    #[tokio::test]
    async fn successful_json_response_clears_prior_candidate_unless_terminal_reason_is_refusal() {
        for (stop_reason, expected) in [("end_turn", 5), ("refusal", 1239)] {
            let fee = fee(true);
            let source = Response::builder()
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({"type":"message","stop_reason":stop_reason,"usage":{"input_tokens":1,"output_tokens":5},"content":[]})
                        .to_string(),
                ))
                .unwrap();
            let response = deliver(
                source,
                fee.clone(),
                Arc::new(PricingCatalog::default()),
                "claude-sonnet-4-6".into(),
                false,
            )
            .await;
            let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            let value: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(value["usage"]["output_tokens"], expected);
            assert_eq!(
                fee.finalized_charge()
                    .map(|charge| charge.billable_output_tokens),
                (stop_reason == "refusal").then_some(1239)
            );
        }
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
    async fn final_no_charge_survives_public_policy_projection_and_success_refusal_adapters() {
        for status in [
            StatusCode::FORBIDDEN,
            StatusCode::BAD_REQUEST,
            StatusCode::OK,
        ] {
            for requested_stream in [false, true] {
                let fee = fee(true);
                fee.finalize_without_charge("policy_abort_unconfirmed_terminal");
                let mut source = if status.is_success() {
                    Response::builder()
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({"type":"message","stop_reason":"refusal",
                            "content":[],"usage":{"input_tokens":1000,"output_tokens":900}})
                            .to_string(),
                        ))
                        .unwrap()
                } else {
                    blocked()
                };
                *source.status_mut() = status;
                let response = deliver(
                    source,
                    fee.clone(),
                    Arc::new(PricingCatalog::default()),
                    "claude-sonnet-4-6".into(),
                    requested_stream,
                )
                .await;
                assert_eq!(response.status(), status);
                let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
                    .await
                    .unwrap();
                let value: Value = serde_json::from_slice(&bytes).unwrap();
                if status.is_success() {
                    assert_eq!(value["usage"]["output_tokens"], 900);
                } else {
                    assert!(value.get("error").is_some());
                    assert!(value.get("usage").is_none());
                }
                assert!(fee.finalized_charge().is_none());
                assert_eq!(fee.assessment().unwrap()["finalDecision"], "no_charge");
            }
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
    async fn technical_sse_error_clears_fee_candidate_and_does_not_synthesize_refusal() {
        for stopped in [false, true] {
            let wire =
                collect_tool_stream(tool_stream("{\"command\":", stopped, true), fee(true)).await;
            assert!(wire.contains("generic masked transport error"), "{wire}");
            assert!(!wire.contains("upstream_cyber"), "{wire}");
            assert!(!wire.contains("\"output_tokens\":1234"), "{wire}");
            assert_eq!(wire.matches("event: message_stop").count(), 0);
        }
    }

    #[tokio::test]
    async fn handling_fee_delivery_valid_tools_keep_frames_and_failed_tools_are_omitted() {
        let original = tool_stream("{\"command\":\"printf test\"}", true, false);
        let returned = collect_tool_stream(original.clone(), fee(false)).await;
        assert_eq!(returned, original);
        for stopped in [false, true] {
            let returned =
                collect_tool_stream(tool_stream("{\"command\":", stopped, true), fee(false)).await;
            assert!(!returned.contains("tool_test"), "{returned}");
            assert!(!returned.contains("input_json_delta"), "{returned}");
            assert!(
                returned.contains("generic masked transport error"),
                "{returned}"
            );
            assert!(!returned.contains("message_stop"), "{returned}");
        }
    }

    #[tokio::test]
    async fn terminal_transport_error_clears_a_prematurely_selected_fee() {
        let fee = fee(true);
        let canonical = fee
            .charge(&PricingCatalog::default(), "claude-sonnet-4-6", 7)
            .unwrap()
            .unwrap();
        assert_eq!(canonical.billable_output_tokens, 1241);
        let original = tool_stream("{\"command\":", false, true);
        let returned = collect_tool_stream(original, fee.clone()).await;
        assert!(
            returned.contains("generic masked transport error"),
            "{returned}"
        );
        assert!(!returned.contains("\"output_tokens\":1241"), "{returned}");
        let audit = fee.audit().unwrap();
        assert_eq!(audit["applied"], false);
        assert!(fee.finalized_charge().is_none());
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
            assert!(returned.contains("response_processing_limit"));
            assert!(!returned.contains("\"output_tokens\":1234"));
            assert!(state.finalized_charge().is_none());
            if !matched {
                assert!(state.audit().is_none());
            }
        }
    }

    #[tokio::test]
    async fn oversized_http_error_without_a_verifiable_final_reason_is_not_charged() {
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
            assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
            let body = axum::body::to_bytes(response.into_body(), 1024 * 1024)
                .await
                .unwrap();
            let returned = String::from_utf8(body.to_vec()).unwrap();
            assert!(returned.contains("could not be read"));
            assert!(!returned.contains("upstream_cyber"));
            assert!(!returned.contains("\"output_tokens\":1234"));
        }
    }
    #[tokio::test]
    async fn technical_http_statuses_never_become_billable_refusal_responses() {
        for status in [
            StatusCode::UNAUTHORIZED,
            StatusCode::REQUEST_TIMEOUT,
            StatusCode::TOO_MANY_REQUESTS,
            StatusCode::INTERNAL_SERVER_ERROR,
        ] {
            for content_type in ["application/json", "text/event-stream"] {
                let fee = fee(true);
                let source = Response::builder()
                    .status(status)
                    .header(header::CONTENT_TYPE, content_type)
                    .body(Body::from("upstream body"))
                    .unwrap();
                let response = deliver(
                    source,
                    fee.clone(),
                    Arc::new(PricingCatalog::default()),
                    "claude-sonnet-4-6".into(),
                    true,
                )
                .await;
                assert_eq!(response.status(), status, "{status} {content_type}");
                assert!(fee.finalized_charge().is_none(), "{status} {content_type}");
            }
        }
    }

    #[tokio::test]
    async fn final_http_error_body_must_confirm_the_content_refusal_before_charging() {
        let cases = [
            (
                StatusCode::BAD_REQUEST,
                json!({"type":"error","error":{"type":"invalid_request_error","code":"invalid_request_error","source":"upstream","message":"invalid request"}}),
            ),
            (
                StatusCode::FORBIDDEN,
                json!({"type":"error","error":{"type":"permission_error","code":"model_access_restricted","source":"upstream","message":"model access restricted"}}),
            ),
            (
                StatusCode::FORBIDDEN,
                json!({"type":"error","error":{"type":"permission_error","code":"local_session_blocked","source":"local","message":"local policy"}}),
            ),
            (
                StatusCode::FORBIDDEN,
                json!({"type":"error","error":{"type":"authentication_error","code":"authentication_error","source":"upstream","message":"credentials rejected"}}),
            ),
        ];
        for (status, error) in cases {
            let fee = fee(true);
            let source = Response::builder()
                .status(status)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(error.to_string()))
                .unwrap();
            let response = deliver(
                source,
                fee.clone(),
                Arc::new(PricingCatalog::default()),
                "claude-sonnet-4-6".into(),
                false,
            )
            .await;
            assert_eq!(response.status(), status, "{status}: {error}");
            assert!(fee.finalized_charge().is_none(), "{status}: {error}");
            assert_eq!(fee.audit().unwrap()["applied"], false);
        }
    }

    #[tokio::test]
    async fn later_model_permission_error_clears_an_earlier_content_fee_candidate() {
        let fee = fee(true);
        let body = SseEvent::new(
            "error",
            json!({"type":"error","error":{"type":"permission_error","code":"model_access_restricted","source":"upstream","message":"Your access to this model is restricted."}}),
        )
        .to_sse_string();
        let source = Response::builder()
            .header(header::CONTENT_TYPE, "text/event-stream")
            .body(Body::from(body))
            .unwrap();
        let response = deliver(
            source,
            fee.clone(),
            Arc::new(PricingCatalog::default()),
            "claude-sonnet-4-6".into(),
            true,
        )
        .await;
        let body = axum::body::to_bytes(response.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let body = String::from_utf8(body.to_vec()).unwrap();
        assert!(body.contains("model_access_restricted"));
        assert!(!body.contains("upstream_cyber"));
        assert!(fee.finalized_charge().is_none());
        assert!(fee.terminal_public_refusal().is_none());
    }

    #[tokio::test]
    async fn handling_fee_delivery_http_error_sse_uses_zero_raw_and_only_valid_charge_returns_200()
    {
        for requested_stream in [false, true] {
            let raw = SseEvent::new("error", json!({"type":"error","error":{"type":"permission_error","code":"upstream_cyber","source":"upstream","message":"The upstream refused this content-filtered request."}})).to_sse_string();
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
    async fn transport_interruption_does_not_finalize_a_fee_or_fake_stream_completion() {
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
            assert!(body.is_err());
            assert!(fee.finalized_charge().is_none());
            assert_eq!(fee.audit().is_some(), matched);
        }
    }
    fn multi_tool_prefix() -> String {
        let mut wire = tool_stream("{\"command\":\"tool_secret_1\"}", true, false)
            .split("event: message_delta")
            .next()
            .unwrap()
            .to_string();
        for event in [
            SseEvent::new(
                "content_block_start",
                json!({"type":"content_block_start","index":1,"content_block":{"type":"text","text":""}}),
            ),
            SseEvent::new(
                "content_block_delta",
                json!({"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"safe_between"}}),
            ),
            SseEvent::new(
                "content_block_stop",
                json!({"type":"content_block_stop","index":1}),
            ),
            SseEvent::new(
                "content_block_start",
                json!({"type":"content_block_start","index":2,"content_block":{"type":"server_tool_use","id":"server_tool_secret_2","name":"fixture_server_tool","input":{}}}),
            ),
            SseEvent::new(
                "content_block_delta",
                json!({"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":"{\"value\":2}"}}),
            ),
            SseEvent::new(
                "content_block_stop",
                json!({"type":"content_block_stop","index":2}),
            ),
            SseEvent::new(
                "content_block_start",
                json!({"type":"content_block_start","index":3,"content_block":{"type":"text","text":""}}),
            ),
            SseEvent::new(
                "content_block_delta",
                json!({"type":"content_block_delta","index":3,"delta":{"type":"text_delta","text":"safe_after"}}),
            ),
            SseEvent::new(
                "content_block_stop",
                json!({"type":"content_block_stop","index":3}),
            ),
        ] {
            wire.push_str(&event.to_sse_string());
        }
        wire
    }

    fn terminal_tool_delta(reason: &str) -> String {
        SseEvent::new("message_delta", json!({"type":"message_delta","delta":{"stop_reason":reason,"stop_sequence":null},"usage":{"output_tokens":17}})).to_sse_string()
    }

    fn assert_no_tools_and_safe_text_in_order(wire: &str) {
        for marker in [
            "tool_test",
            "tool_secret_1",
            "server_tool_secret_2",
            "fixture_server_tool",
            "input_json_delta",
            "\"type\":\"tool_use\"",
            "\"type\":\"server_tool_use\"",
        ] {
            assert!(!wire.contains(marker), "{marker}: {wire}");
        }
        assert!(
            wire.find("safe_between").unwrap() < wire.find("safe_after").unwrap(),
            "{wire}"
        );
        let mut open = BTreeSet::new();
        for event in wire
            .split("\n\n")
            .filter_map(|frame| event_value(frame.as_bytes()))
        {
            match event["type"].as_str().unwrap_or_default() {
                "content_block_start" => {
                    assert!(open.insert(event["index"].as_i64().unwrap()), "{wire}");
                }
                "content_block_stop" => {
                    assert!(open.remove(&event["index"].as_i64().unwrap()), "{wire}");
                }
                "message_stop" => assert!(open.is_empty(), "{wire}"),
                _ => {}
            }
        }
        assert!(open.is_empty(), "{wire}");
    }

    #[tokio::test]
    async fn complete_tools_and_following_frames_wait_for_clean_message_stop() {
        for matched in [false, true] {
            let prefix = multi_tool_prefix();
            let ending = format!(
                "{}{}",
                terminal_tool_delta("tool_use"),
                SseEvent::new("message_stop", json!({"type":"message_stop"})).to_sse_string()
            );
            let original = format!("{prefix}{ending}");
            let (release, wait) = tokio::sync::oneshot::channel();
            let chunks =
                futures::stream::once(
                    async move { Ok::<Bytes, std::io::Error>(Bytes::from(prefix)) },
                )
                .chain(futures::stream::once(async move {
                    wait.await.unwrap();
                    Ok::<Bytes, std::io::Error>(Bytes::from(ending))
                }));
            let source = Response::builder()
                .header(header::CONTENT_TYPE, "text/event-stream")
                .body(Body::from_stream(chunks))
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
            let mut stream = response.into_body().into_data_stream();
            let first = stream.next().await.unwrap().unwrap();
            assert_eq!(event_value(&first).unwrap()["type"], "message_start");
            assert!(
                tokio::time::timeout(std::time::Duration::from_millis(20), stream.next())
                    .await
                    .is_err(),
                "complete tools must not be committed before the terminal event"
            );
            release.send(()).unwrap();
            let mut output = first.to_vec();
            while let Some(chunk) = stream.next().await {
                output.extend_from_slice(&chunk.unwrap());
            }
            assert_eq!(String::from_utf8(output).unwrap(), original);
            assert!(state.finalized_charge().is_none());
        }
    }

    #[tokio::test]
    async fn complete_multiple_tools_are_omitted_when_terminal_refusal_arrives() {
        for explicit_error in [false, true] {
            let mut wire = multi_tool_prefix();
            if explicit_error {
                wire.push_str(&SseEvent::new("error", json!({"type":"error","error":{"type":"content_filtered","code":"session_cannot_continue","message":"CONTENT_FILTERED"}})).to_sse_string());
            } else {
                wire.push_str(&terminal_tool_delta("refusal"));
                wire.push_str(
                    &SseEvent::new("message_stop", json!({"type":"message_stop"})).to_sse_string(),
                );
            }
            let state = fee(true);
            let wire = collect_tool_stream(wire, state.clone()).await;
            assert_no_tools_and_safe_text_in_order(&wire);
            assert_eq!(wire.matches("event: message_stop").count(), 1, "{wire}");
            assert!(!wire.contains("event: error"), "{wire}");
            assert_eq!(state.finalized_charge().unwrap().added_output_tokens, 1234);
            assert!(
                wire.contains(&format!(
                    "\"output_tokens\":{}",
                    state.finalized_charge().unwrap().billable_output_tokens
                )),
                "{wire}"
            );
        }
    }

    #[tokio::test]
    async fn complete_multiple_tools_are_omitted_on_technical_error_transport_or_eof() {
        for failure in ["technical", "transport", "eof"] {
            for matched in [false, true] {
                let mut prefix = multi_tool_prefix();
                prefix.push_str(&terminal_tool_delta("tool_use"));
                let mut chunks = vec![Ok::<Bytes, std::io::Error>(Bytes::from(prefix))];
                if failure == "technical" {
                    chunks.push(Ok(Bytes::from(SseEvent::new("error", json!({"type":"error","error":{"type":"api_error","message":"fixture_technical_error"}})).to_sse_string())));
                } else if failure == "transport" {
                    chunks.push(Err(std::io::Error::new(
                        std::io::ErrorKind::UnexpectedEof,
                        "fixture_transport_error",
                    )));
                }
                let source = Response::builder()
                    .header(header::CONTENT_TYPE, "text/event-stream")
                    .body(Body::from_stream(futures::stream::iter(chunks)))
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
                let mut stream = response.into_body().into_data_stream();
                let mut wire = Vec::new();
                let mut saw_transport_error = false;
                while let Some(chunk) = stream.next().await {
                    match chunk {
                        Ok(bytes) => wire.extend_from_slice(&bytes),
                        Err(_) => saw_transport_error = true,
                    }
                }
                let wire = String::from_utf8(wire).unwrap();
                assert_no_tools_and_safe_text_in_order(&wire);
                assert!(!wire.contains("event: message_stop"), "{failure}: {wire}");
                assert!(
                    !wire.contains("\"stop_reason\":\"tool_use\""),
                    "{failure}: {wire}"
                );
                assert!(wire.contains("\"output_tokens\":17"), "{failure}: {wire}");
                assert_eq!(saw_transport_error, failure == "transport");
                assert_eq!(
                    wire.contains("fixture_technical_error"),
                    failure == "technical"
                );
                assert!(state.finalized_charge().is_none(), "{failure}");
            }
        }
    }

    #[tokio::test]
    async fn technical_error_type_and_code_independently_override_content_fee_evidence() {
        for technical in [
            "authentication_error",
            "unauthorized",
            "rate_limit_error",
            "overloaded_error",
            "timeout",
            "network_error",
            "api_error",
            "internal_error",
            "server_error",
            "model_access_restricted",
            "invalid_request_error",
        ] {
            for (error_type, code) in [
                (technical, "content_filtered"),
                ("content_filtered", technical),
                (technical, "upstream_cyber"),
            ] {
                for sse in [false, true] {
                    let error = json!({"type":"error","error":{"type":error_type,"code":code,"source":"upstream","message":"CONTENT_FILTERED"}});
                    let state = fee(true);
                    let body = if sse {
                        SseEvent::new("error", error.clone()).to_sse_string()
                    } else {
                        error.to_string()
                    };
                    let source = Response::builder()
                        .status(if sse {
                            StatusCode::OK
                        } else {
                            StatusCode::FORBIDDEN
                        })
                        .header(
                            header::CONTENT_TYPE,
                            if sse {
                                "text/event-stream"
                            } else {
                                "application/json"
                            },
                        )
                        .body(Body::from(body.clone()))
                        .unwrap();
                    let response = deliver(
                        source,
                        state.clone(),
                        Arc::new(PricingCatalog::default()),
                        "claude-sonnet-4-6".into(),
                        sse,
                    )
                    .await;
                    assert_eq!(
                        response.status(),
                        if sse {
                            StatusCode::OK
                        } else {
                            StatusCode::FORBIDDEN
                        }
                    );
                    let returned = axum::body::to_bytes(response.into_body(), usize::MAX)
                        .await
                        .unwrap();
                    assert_eq!(
                        returned.as_ref(),
                        body.as_bytes(),
                        "type={error_type}, code={code}, sse={sse}"
                    );
                    assert!(
                        state.finalized_charge().is_none(),
                        "type={error_type}, code={code}, sse={sse}"
                    );
                    assert!(
                        !state.chargeable(),
                        "type={error_type}, code={code}, sse={sse}"
                    );
                }
            }
        }
    }
    #[tokio::test]
    async fn final_json_refusal_omits_all_tools_and_preserves_text_and_real_usage() {
        for terminal_refusal in [false, true] {
            let state = fee(true);
            observed_refusal_usage(&state);
            let original = json!({
                "id":"msg_json_tools","type":"message","role":"assistant","model":"claude-sonnet-4-6",
                "content":[
                    {"type":"tool_use","id":"tool_test","name":"fixture_tool","input":{"secret":"tool_secret_1"}},
                    {"type":"text","text":"safe_between"},
                    {"type":"server_tool_use","id":"server_tool_secret_2","name":"fixture_server_tool","input":{}},
                    {"type":"text","text":"safe_after"}
                ],
                "stop_reason":if terminal_refusal {"refusal"} else {"tool_use"},
                "usage":{"input_tokens":1000,"output_tokens":900,"cache_read_input_tokens":250,"cache_creation_input_tokens":500}
            });
            let source = Response::builder()
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(original.to_string()))
                .unwrap();
            let response = deliver(
                source,
                state.clone(),
                Arc::new(PricingCatalog::default()),
                "claude-sonnet-4-6".into(),
                false,
            )
            .await;
            let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            let returned: Value = serde_json::from_slice(&bytes).unwrap();
            if terminal_refusal {
                assert_eq!(
                    returned["content"],
                    json!([{"type":"text","text":"safe_between"},{"type":"text","text":"safe_after"}])
                );
                assert_eq!(returned["usage"]["output_tokens"], 2134);
                assert_eq!(returned["usage"]["input_tokens"], 1000);
                assert_eq!(returned["usage"]["cache_read_input_tokens"], 250);
                assert_eq!(returned["usage"]["cache_creation_input_tokens"], 500);
                assert_eq!(
                    state.finalized_charge().unwrap().billable_output_tokens,
                    2134
                );
            } else {
                assert_eq!(returned, original);
                assert!(state.finalized_charge().is_none());
            }
        }
    }
    fn authoritative_external_projection_fixture() -> Value {
        json!({"type":"error","error":{
            "type":"invalid_request_error","status":400,"code":"session_cannot_continue",
            "source":"upstream","message":"The upstream rejected this conversation due to content filtering.",
            "tags":["upstream_error","upstream:content_filtered","upstream:session_cannot_continue"]
        }})
    }

    fn observed_authoritative_external_fee() -> Arc<HandlingFeeState> {
        let state = fee(false);
        assert!(state.observe_upstream_error_json(&json!({"type":"error","error":{
            "type":"content_filtered","code":"session_cannot_continue","message":"CONTENT_FILTERED"
        }})));
        observed_refusal_usage(&state);
        state
    }

    #[tokio::test]
    async fn exact_external_content_refusal_projection_retains_current_trusted_fee_and_real_usage()
    {
        for sse in [false, true] {
            let state = observed_authoritative_external_fee();
            if !sse {
                state
                    .charge(&PricingCatalog::default(), "claude-sonnet-4-6", 900)
                    .unwrap()
                    .unwrap();
            }
            let projected = authoritative_external_projection_fixture();
            assert!(is_current_billable_refusal_projection(&projected, &state));
            let body = if sse {
                SseEvent::new("error", projected).to_sse_string()
            } else {
                projected.to_string()
            };
            let source = Response::builder()
                .status(if sse {
                    StatusCode::OK
                } else {
                    StatusCode::BAD_REQUEST
                })
                .header(
                    header::CONTENT_TYPE,
                    if sse {
                        "text/event-stream"
                    } else {
                        "application/json"
                    },
                )
                .body(Body::from(body))
                .unwrap();
            let response = deliver(
                source,
                state.clone(),
                Arc::new(PricingCatalog::default()),
                "claude-sonnet-4-6".into(),
                sse,
            )
            .await;
            assert_eq!(response.status(), StatusCode::OK);
            let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            let wire = String::from_utf8(bytes.to_vec()).unwrap();
            assert!(
                wire.contains("session_cannot_continue") && wire.contains("refused"),
                "{wire}"
            );
            assert!(!wire.contains("event: error"), "{wire}");
            let settled = if sse {
                wire.split("\n\n")
                    .filter_map(|frame| event_value(frame.as_bytes()))
                    .filter(|event| event["type"] == "message_delta")
                    .last()
                    .unwrap()["usage"]
                    .clone()
            } else {
                serde_json::from_str::<Value>(&wire).unwrap()["usage"].clone()
            };
            assert_eq!(settled["input_tokens"], 1000);
            assert_eq!(settled["cache_read_input_tokens"], 250);
            assert_eq!(settled["cache_creation_input_tokens"], 500);
            assert_eq!(settled["output_tokens"], 2134);
            assert_eq!(
                state.finalized_charge().unwrap().billable_output_tokens,
                2134
            );
        }
    }

    #[tokio::test]
    async fn external_invalid_request_projection_needs_exact_shape_and_current_trusted_evidence() {
        for scenario in [
            "no_evidence",
            "different_current_code",
            "wrong_code",
            "missing_status",
            "wrong_status",
            "local_source",
            "missing_tags",
            "authentication_type",
            "api_type",
            "ordinary_validation",
        ] {
            for sse in [false, true] {
                let state = if scenario == "no_evidence" {
                    fee(false)
                } else if scenario == "different_current_code" {
                    fee(true)
                } else {
                    observed_authoritative_external_fee()
                };
                let mut projected = authoritative_external_projection_fixture();
                match scenario {
                    "wrong_code" => projected["error"]["code"] = json!("model_access_restricted"),
                    "missing_status" => {
                        projected["error"].as_object_mut().unwrap().remove("status");
                    }
                    "wrong_status" => projected["error"]["status"] = json!(429),
                    "local_source" => projected["error"]["source"] = json!("local"),
                    "missing_tags" => projected["error"]["tags"] = json!(["upstream_error"]),
                    "authentication_type" => {
                        projected["error"]["type"] = json!("authentication_error")
                    }
                    "api_type" => projected["error"]["type"] = json!("api_error"),
                    "ordinary_validation" => {
                        projected["error"]["code"] = json!("invalid_request_error");
                        projected["error"]["message"] = json!("ordinary invalid request");
                    }
                    _ => {}
                }
                assert!(
                    !is_current_billable_refusal_projection(&projected, &state),
                    "{scenario}"
                );
                let body = if sse {
                    SseEvent::new("error", projected).to_sse_string()
                } else {
                    projected.to_string()
                };
                let status = if sse {
                    StatusCode::OK
                } else {
                    StatusCode::FORBIDDEN
                };
                let source = Response::builder()
                    .status(status)
                    .header(
                        header::CONTENT_TYPE,
                        if sse {
                            "text/event-stream"
                        } else {
                            "application/json"
                        },
                    )
                    .body(Body::from(body.clone()))
                    .unwrap();
                let response = deliver(
                    source,
                    state.clone(),
                    Arc::new(PricingCatalog::default()),
                    "claude-sonnet-4-6".into(),
                    sse,
                )
                .await;
                assert_eq!(response.status(), status, "{scenario}");
                let returned = axum::body::to_bytes(response.into_body(), usize::MAX)
                    .await
                    .unwrap();
                assert_eq!(returned.as_ref(), body.as_bytes(), "{scenario}");
                assert!(state.finalized_charge().is_none(), "{scenario}");
                assert!(!state.chargeable(), "{scenario}");
            }
        }
    }
    #[tokio::test]
    async fn non2xx_sse400_content_projection_requires_current_evidence_and_exact_body() {
        for requested_stream in [false, true] {
            for scenario in [
                "verified",
                "no_evidence",
                "candidate_not_final",
                "permission",
                "technical",
                "unknown",
                "malformed",
                "raw_content",
                "later_technical",
            ] {
                let state = if scenario == "no_evidence" {
                    fee(false)
                } else {
                    observed_authoritative_external_fee()
                };
                if scenario != "no_evidence" && scenario != "candidate_not_final" {
                    state
                        .charge(&PricingCatalog::default(), "claude-sonnet-4-6", 900)
                        .unwrap()
                        .unwrap();
                }
                let mut value = authoritative_external_projection_fixture();
                match scenario {
                    "permission" => value["error"]["type"] = json!("permission_error"),
                    "technical" => value["error"]["type"] = json!("api_error"),
                    "unknown" => value["error"]["code"] = json!("unknown_error"),
                    "raw_content" => {
                        value = json!({"type":"error","error":{"type":"content_filtered","code":"session_cannot_continue","message":"CONTENT_FILTERED"}})
                    }
                    _ => {}
                }
                let mut wire = if scenario == "malformed" {
                    "event: error\ndata: {broken}\n\n".into()
                } else {
                    SseEvent::new("error", value).to_sse_string()
                };
                if scenario == "later_technical" {
                    wire.push_str(&SseEvent::new("error",json!({"type":"error","error":{"type":"api_error","message":"technical terminal"}})).to_sse_string());
                }
                let response = Response::builder()
                    .status(StatusCode::BAD_REQUEST)
                    .header(header::CONTENT_TYPE, "text/event-stream")
                    .body(Body::from(wire.clone()))
                    .unwrap();
                let response = deliver(
                    response,
                    state.clone(),
                    Arc::new(PricingCatalog::default()),
                    "claude-sonnet-4-6".into(),
                    requested_stream,
                )
                .await;
                if scenario == "verified" {
                    assert_eq!(response.status(), StatusCode::OK);
                    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
                        .await
                        .unwrap();
                    let body = String::from_utf8(bytes.to_vec()).unwrap();
                    assert!(body.contains("refused") && body.contains("2134"), "{body}");
                    assert_eq!(
                        state.finalized_charge().unwrap().billable_output_tokens,
                        2134
                    );
                } else {
                    assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{scenario}");
                    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
                        .await
                        .unwrap();
                    assert_eq!(bytes.as_ref(), wire.as_bytes(), "{scenario}");
                    assert!(state.finalized_charge().is_none(), "{scenario}");
                    assert!(!state.chargeable(), "{scenario}");
                }
            }
        }
    }

    #[tokio::test]
    async fn json400_never_charges_unverified_permission_technical_or_raw_content_bodies() {
        for scenario in [
            "permission",
            "technical",
            "unknown",
            "raw_content",
            "no_tags",
            "candidate_not_final",
        ] {
            let state = observed_authoritative_external_fee();
            if scenario != "candidate_not_final" {
                state
                    .charge(&PricingCatalog::default(), "claude-sonnet-4-6", 900)
                    .unwrap()
                    .unwrap();
            }
            let mut value = authoritative_external_projection_fixture();
            match scenario {
                "permission" => value["error"]["type"] = json!("permission_error"),
                "technical" => value["error"]["type"] = json!("api_error"),
                "unknown" => value["error"]["code"] = json!("unknown_error"),
                "no_tags" => {
                    value["error"].as_object_mut().unwrap().remove("tags");
                }
                "raw_content" => {
                    value = json!({"type":"error","error":{"type":"content_filtered","code":"session_cannot_continue","message":"CONTENT_FILTERED"}})
                }
                _ => {}
            }
            let body = value.to_string();
            let response = Response::builder()
                .status(StatusCode::BAD_REQUEST)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.clone()))
                .unwrap();
            let response = deliver(
                response,
                state.clone(),
                Arc::new(PricingCatalog::default()),
                "claude-sonnet-4-6".into(),
                false,
            )
            .await;
            assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{scenario}");
            let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            assert_eq!(bytes.as_ref(), body.as_bytes(), "{scenario}");
            assert!(state.finalized_charge().is_none(), "{scenario}");
            assert!(!state.chargeable(), "{scenario}");
        }
    }
}
