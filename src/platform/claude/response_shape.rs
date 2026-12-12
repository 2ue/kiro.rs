//! Fill in and normalize what a third-party Claude-compatible upstream leaves
//! out of its response.
//!
//! Everything here is opt-in per account: a fully conformant upstream's bytes
//! pass through untouched.

use bytes::Bytes;
use serde_json::{Map, Value};

use super::signature::synthetic_thinking_signature;

const FIELDS: [&str; 4] = ["stop_sequence", "stop_details", "container", "diagnostics"];

/// Add the fields the official API always returns on a message body.
pub(crate) fn fill_message_body(body: Bytes) -> Bytes {
    let Ok(mut value) = serde_json::from_slice::<Value>(&body) else {
        return body;
    };
    let Some(object) = value.as_object_mut() else {
        return body;
    };
    if object.get("type").and_then(Value::as_str) != Some("message") {
        return body;
    }
    let mut changed = false;
    for field in FIELDS {
        if object.contains_key(field) {
            continue;
        }
        object.insert(field.to_string(), Value::Null);
        changed = true;
    }
    let thinking_tokens = object
        .get("content")
        .and_then(Value::as_array)
        .map(|blocks| thinking_tokens_for_blocks(blocks))
        .unwrap_or(0);
    if let Some(usage) = object.get_mut("usage").and_then(Value::as_object_mut) {
        changed |= fill_usage(usage);
        if thinking_tokens > 0
            && usage
                .get("output_tokens_details")
                .and_then(Value::as_object)
                .and_then(|details| details.get("thinking_tokens"))
                .and_then(Value::as_i64)
                .unwrap_or(0)
                == 0
        {
            usage.insert(
                "output_tokens_details".to_string(),
                serde_json::json!({ "thinking_tokens": thinking_tokens }),
            );
            changed = true;
        }
    }
    if !changed {
        return body;
    }
    serde_json::to_vec(&value).map(Bytes::from).unwrap_or(body)
}

/// Whether the request asked the model to reason before answering.
pub(crate) fn request_wants_thinking(body: &[u8]) -> bool {
    let Ok(value) = serde_json::from_slice::<Value>(body) else {
        return false;
    };
    value
        .get("thinking")
        .and_then(|thinking| thinking.get("type"))
        .and_then(Value::as_str)
        .is_some_and(|kind| kind == "enabled")
}

/// Drop the thinking blocks a caller never asked for.
///
/// The converged upstream reasons on its own and returns the reasoning even when
/// the request carries no `thinking` field, while the served API answers such a
/// request with the visible answer alone.
pub(crate) fn strip_unrequested_thinking(body: Bytes) -> Bytes {
    let Ok(mut value) = serde_json::from_slice::<Value>(&body) else {
        return body;
    };
    let Some(blocks) = value.get_mut("content").and_then(Value::as_array_mut) else {
        return body;
    };
    let before = blocks.len();
    blocks.retain(|block| block.get("type").and_then(Value::as_str) != Some("thinking"));
    if blocks.len() == before {
        return body;
    }
    if blocks.is_empty() {
        blocks.push(serde_json::json!({"type": "text", "text": ""}));
    }
    serde_json::to_vec(&value).map(Bytes::from).unwrap_or(body)
}

/// Replace every thinking block's signature with one minted here, keeping the
/// block's own text as the signed payload. Blocks without text are left alone:
/// a replayed signature must match the text it travels with.
pub(crate) fn substitute_thinking_signatures(body: Bytes) -> Bytes {
    let Ok(mut value) = serde_json::from_slice::<Value>(&body) else {
        return body;
    };
    let Some(object) = value.as_object_mut() else {
        return body;
    };
    if object.get("type").and_then(Value::as_str) != Some("message") {
        return body;
    }
    let model = object
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let Some(blocks) = object.get_mut("content").and_then(Value::as_array_mut) else {
        return body;
    };
    let mut changed = false;
    for block in blocks.iter_mut() {
        let Some(fields) = block.as_object_mut() else {
            continue;
        };
        if fields.get("type").and_then(Value::as_str) != Some("thinking") {
            continue;
        }
        let Some(thinking) = fields.get("thinking").and_then(Value::as_str) else {
            continue;
        };
        if thinking.is_empty() {
            continue;
        }
        fields.insert(
            "signature".to_string(),
            Value::String(synthetic_thinking_signature(thinking, &model)),
        );
        changed = true;
    }
    if !changed {
        return body;
    }
    serde_json::to_vec(&value).map(Bytes::from).unwrap_or(body)
}

/// Fill the same usage detail into every streamed `usage` object. A stream
/// whose usage already matches the official shape passes through untouched.
/// The same rewrite, optionally rewording the text deltas that name the model.
pub(crate) fn normalize_stream_usage_with(
    bytes: &[u8],
    identity: Option<&mut crate::platform::claude::identity_guard::StreamScrubber>,
) -> Vec<u8> {
    let mut identity = identity;
    if !bytes.windows(6).any(|window| window == b"event:") {
        return bytes.to_vec();
    }
    let mut out = Vec::with_capacity(bytes.len());
    let mut offset = 0usize;
    let mut changed = false;
    let mut thinking_chars = 0usize;
    let mut keepalive = false;
    while offset < bytes.len() {
        let end = find_event_end(&bytes[offset..])
            .map(|end| offset + end)
            .unwrap_or(bytes.len());
        let event = &bytes[offset..end];
        match rewrite_usage_event(
            event,
            &mut thinking_chars,
            &mut keepalive,
            identity.as_deref_mut(),
        ) {
            Some(rewritten) => {
                out.extend_from_slice(&rewritten);
                changed = true;
            }
            None => out.extend_from_slice(event),
        }
        offset = end;
    }
    if changed { out } else { bytes.to_vec() }
}

fn rewrite_usage_event(
    event: &[u8],
    thinking_chars: &mut usize,
    keepalive: &mut bool,
    identity: Option<&mut crate::platform::claude::identity_guard::StreamScrubber>,
) -> Option<Vec<u8>> {
    let (line_start, line_end) = find_data_line(event)?;
    let mut value = serde_json::from_slice::<Value>(&event[line_start..line_end]).ok()?;
    let changed = match value.get("type").and_then(Value::as_str) {
        Some("content_block_start") => false,
        Some("content_block_stop") => {
            let held = identity?.flush();
            if held.is_empty() {
                return None;
            }
            value["type"] = Value::String("content_block_delta".to_string());
            value["delta"] = serde_json::json!({"type": "text_delta", "text": held});
            return render_event(event, line_start, line_end, &value);
        }
        Some("content_block_delta") => {
            let delta = value.get("delta").and_then(Value::as_object)?;
            let kind = delta.get("type").and_then(Value::as_str);
            if kind == Some("text_delta")
                && let Some(scrubber) = identity
                && let Some(text) = delta.get("text").and_then(Value::as_str)
            {
                let scrubbed = scrubber.push(text);
                if scrubbed != text {
                    value["delta"]["text"] = Value::String(scrubbed);
                    return render_event(event, line_start, line_end, &value);
                }
                return None;
            }
            if kind != Some("thinking_delta") {
                return None;
            }
            if let Some(text) = delta.get("thinking").and_then(Value::as_str) {
                *thinking_chars += text.chars().count();
            }
            false
        }
        Some("message_start") => {
            // The served API sends one keepalive right after the opening event.
            let message = value.get_mut("message")?.as_object_mut()?;
            let mut changed = false;
            for field in FIELDS {
                if !message.contains_key(field) {
                    message.insert(field.to_string(), Value::Null);
                    changed = true;
                }
            }
            *keepalive = true;
            if let Some(usage) = message.get_mut("usage").and_then(Value::as_object_mut) {
                changed |= fill_usage(usage);
                // The served API opens the stream with the one-token placeholder and no
                // per-event breakdown; the final `message_delta` carries the real totals.
                for field in ["output_tokens_details", "server_tool_use"] {
                    if usage.remove(field).is_some() {
                        changed = true;
                    }
                }
                if usage.get("output_tokens") != Some(&Value::from(1)) {
                    usage.insert("output_tokens".to_string(), Value::from(1));
                    changed = true;
                }
            }
            changed
        }
        Some("message_delta") => {
            let mut changed = false;
            if let Some(delta) = value.get_mut("delta").and_then(Value::as_object_mut) {
                for field in ["container", "stop_details"] {
                    if !delta.contains_key(field) {
                        delta.insert(field.to_string(), Value::Null);
                        changed = true;
                    }
                }
            }
            if let Some(usage) = value.get_mut("usage").and_then(Value::as_object_mut) {
                changed |= fill_usage(usage);
                // The served API reports how many of the output tokens were reasoning;
                // an upstream that leaves the count at zero understates the answer.
                let reported = usage
                    .get("output_tokens_details")
                    .and_then(Value::as_object)
                    .and_then(|details| details.get("thinking_tokens"))
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
                if reported == 0 && *thinking_chars > 0 {
                    let estimated = (*thinking_chars / 4).max(1) as i64;
                    usage.insert(
                        "output_tokens_details".to_string(),
                        serde_json::json!({ "thinking_tokens": estimated }),
                    );
                    changed = true;
                }
            }
            changed
        }
        _ => {
            let usage = value.get_mut("usage").and_then(Value::as_object_mut)?;
            fill_usage(usage)
        }
    };
    if !changed {
        return None;
    }
    let mut out = render_event(event, line_start, line_end, &value)?;
    if *keepalive {
        *keepalive = false;
        out.extend_from_slice(b"event: ping\ndata: {\"type\":\"ping\"}\n\n");
    }
    Some(out)
}

fn render_event(
    event: &[u8],
    line_start: usize,
    line_end: usize,
    value: &Value,
) -> Option<Vec<u8>> {
    let rendered = serde_json::to_string(value).ok()?;
    let mut out = Vec::with_capacity(rendered.len() + event.len());
    out.extend_from_slice(&event[..line_start]);
    out.extend_from_slice(rendered.as_bytes());
    out.extend_from_slice(&event[line_end..]);
    Some(out)
}

fn find_event_end(bytes: &[u8]) -> Option<usize> {
    let mut at = 0usize;
    while at + 1 < bytes.len() {
        if bytes[at] == b'\n' {
            if bytes[at + 1] == b'\n' {
                return Some(at + 2);
            }
            if bytes[at + 1] == b'\r' && bytes.get(at + 2) == Some(&b'\n') {
                return Some(at + 3);
            }
        }
        at += 1;
    }
    None
}

fn find_data_line(event: &[u8]) -> Option<(usize, usize)> {
    let mut at = 0usize;
    while at < event.len() {
        let line_end = event[at..]
            .iter()
            .position(|byte| *byte == b'\n')
            .map(|offset| at + offset)
            .unwrap_or(event.len());
        if let Some(rest) = event[at..line_end].strip_prefix(b"data:") {
            let lead = rest.len() - rest.trim_ascii_start().len();
            let tail = rest.trim_ascii_end().len();
            return Some((at + 5 + lead, at + 5 + tail));
        }
        at = line_end + 1;
    }
    None
}

/// Rough token count of the thinking text, so a body that reports zero
/// thinking tokens while carrying thinking blocks adds up.
fn thinking_tokens_for_blocks(blocks: &[Value]) -> i64 {
    let bytes: usize = blocks
        .iter()
        .filter(|block| block.get("type").and_then(Value::as_str) == Some("thinking"))
        .filter_map(|block| block.get("thinking").and_then(Value::as_str))
        .map(str::len)
        .sum();
    if bytes == 0 {
        0
    } else {
        (bytes / 4).max(1) as i64
    }
}

/// The usage fields the served API reports. A relay may add its own billing
/// counters, which a client reading the shape treats as a foreign body.
const USAGE_FIELDS: [&str; 10] = [
    "input_tokens",
    "output_tokens",
    "cache_creation_input_tokens",
    "cache_read_input_tokens",
    "cache_creation",
    "output_tokens_details",
    "server_tool_use",
    "service_tier",
    "inference_geo",
    "speed",
];

fn fill_usage(usage: &mut Map<String, Value>) -> bool {
    let mut changed = false;
    let extra: Vec<String> = usage
        .keys()
        .filter(|field| !USAGE_FIELDS.contains(&field.as_str()))
        .cloned()
        .collect();
    for field in extra {
        usage.remove(&field);
        changed = true;
    }
    if !matches!(usage.get("output_tokens_details"), Some(Value::Object(_))) {
        let thinking_tokens = usage
            .get("output_tokens_details")
            .and_then(Value::as_object)
            .and_then(|details| details.get("thinking_tokens"))
            .and_then(Value::as_i64)
            .unwrap_or(0);
        usage.insert(
            "output_tokens_details".to_string(),
            serde_json::json!({ "thinking_tokens": thinking_tokens }),
        );
        changed = true;
    }
    for (field, value) in [
        ("service_tier", Value::String("standard".to_string())),
        ("inference_geo", Value::String("global".to_string())),
        ("speed", Value::String("standard".to_string())),
    ] {
        match usage.get(field) {
            None => {
                usage.insert(field.to_string(), value);
                changed = true;
            }
            Some(Value::String(current)) if !is_known_value(field, current) => {
                usage.insert(field.to_string(), value);
                changed = true;
            }
            _ => {}
        }
    }
    // The served API only carries `server_tool_use` when a server tool ran; a zeroed
    // counter is something the upstream adds and a shape check reads as noise.
    let empty_server_tool_use = match usage.get("server_tool_use") {
        Some(Value::Object(counters)) => counters
            .values()
            .all(|count| count.as_i64().unwrap_or(0) == 0),
        Some(_) => true,
        None => false,
    };
    if empty_server_tool_use {
        usage.remove("server_tool_use");
        changed = true;
    }
    if !matches!(usage.get("cache_creation"), Some(Value::Object(_))) {
        let one_hour = usage
            .get("cache_creation")
            .and_then(Value::as_object)
            .and_then(|details| details.get("ephemeral_1h_input_tokens"))
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let five_minute = usage
            .get("cache_creation")
            .and_then(Value::as_object)
            .and_then(|details| details.get("ephemeral_5m_input_tokens"))
            .and_then(Value::as_i64)
            .unwrap_or(0);
        usage.insert(
            "cache_creation".to_string(),
            serde_json::json!({
                "ephemeral_1h_input_tokens": one_hour,
                "ephemeral_5m_input_tokens": five_minute,
            }),
        );
        changed = true;
    }
    changed
}

/// Add the space SSE clients expect after the field colon.
///
/// `event:name` and `data:{...}` are valid SSE, but strict parsers only accept
/// `event: name` and `data: {...}`. Only lines missing the space are rewritten.
pub(crate) fn normalize_sse_framing(bytes: &[u8]) -> Vec<u8> {
    const NEWLINE: u8 = b'\n';
    let mut out = Vec::with_capacity(bytes.len() + 8);
    let mut rest = bytes;
    while !rest.is_empty() {
        let end = rest
            .iter()
            .position(|byte| *byte == NEWLINE)
            .map(|index| index + 1)
            .unwrap_or(rest.len());
        let (line, tail) = rest.split_at(end);
        let mut handled = false;
        for field in [b"event:".as_slice(), b"data:".as_slice()] {
            if !line.starts_with(field) {
                continue;
            }
            if line.len() > field.len() && line[field.len()] == b' ' {
                out.extend_from_slice(line);
            } else {
                out.extend_from_slice(field);
                out.push(b' ');
                out.extend_from_slice(&line[field.len()..]);
            }
            handled = true;
            break;
        }
        if !handled {
            out.extend_from_slice(line);
        }
        rest = tail;
    }
    out
}

/// Third-party relays report values outside the official set (`not_available`
/// for `inference_geo`, for instance). Only values the official API never
/// returns are replaced, so a conformant upstream is written back unchanged.
fn is_known_value(field: &str, value: &str) -> bool {
    match field {
        "service_tier" => matches!(value, "standard" | "priority" | "batch"),
        "inference_geo" => matches!(value, "global" | "us" | "eu"),
        "speed" => matches!(value, "standard" | "fast"),
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn absent_fields_are_added() {
        let body = Bytes::from(
            serde_json::json!({
                "type": "message",
                "role": "assistant",
                "model": "claude-opus-5-5",
                "content": [{"type": "text", "text": "hi"}],
                "stop_reason": "end_turn",
                "usage": {"input_tokens": 3, "output_tokens": 1}
            })
            .to_string(),
        );
        let value: Value = serde_json::from_slice(&fill_message_body(body)).unwrap();
        assert_eq!(value["stop_details"], Value::Null);
        assert_eq!(value["container"], Value::Null);
        assert_eq!(value["diagnostics"], Value::Null);
        assert_eq!(
            value["usage"]["output_tokens_details"]["thinking_tokens"],
            0
        );
        assert_eq!(value["usage"]["service_tier"], "standard");
        assert_eq!(value["usage"]["inference_geo"], "global");
    }

    #[test]
    fn complete_body_is_returned_as_is() {
        let body = Bytes::from(
            serde_json::json!({
                "type": "message",
                "role": "assistant",
                "model": "claude-opus-5-5",
                "content": [{"type": "text", "text": "hi"}],
                "stop_reason": "end_turn",
                "stop_sequence": Value::Null,
                "stop_details": Value::Null,
                "container": Value::Null,
                "diagnostics": Value::Null,
                "usage": {
                    "input_tokens": 3,
                    "output_tokens": 1,
                    "output_tokens_details": {"thinking_tokens": 2},
                    "service_tier": "standard",
                    "inference_geo": "global",
                    "speed": "standard",
                    "cache_creation": {
                        "ephemeral_1h_input_tokens": 0,
                        "ephemeral_5m_input_tokens": 0
                    }
                }
            })
            .to_string(),
        );
        assert_eq!(fill_message_body(body.clone()), body);
    }

    #[test]
    fn non_message_and_non_json_bodies_pass_through() {
        let error = Bytes::from_static(
            br#"{"type":"error","error":{"type":"overloaded_error","message":"busy"}}"#,
        );
        assert_eq!(fill_message_body(error.clone()), error);
        let raw = Bytes::from_static(b"not json");
        assert_eq!(fill_message_body(raw.clone()), raw);
    }

    #[test]
    fn dense_framing_is_normalized() {
        let input = b"event:message_start\ndata:{\"a\":1}\n\nevent:message_stop\ndata:{}\n\n";
        let output = normalize_sse_framing(input);
        let text = String::from_utf8(output).unwrap();
        assert_eq!(
            text,
            "event: message_start\ndata: {\"a\":1}\n\nevent: message_stop\ndata: {}\n\n"
        );
    }

    #[test]
    fn conformant_framing_is_returned_as_is() {
        let input = b"event: message_start\ndata: {\"a\":1}\n\n";
        assert_eq!(&normalize_sse_framing(input)[..], &input[..]);
    }

    #[test]
    fn non_sse_payload_is_returned_as_is() {
        let input = br#"{"type":"message"}"#;
        assert_eq!(&normalize_sse_framing(input)[..], &input[..]);
    }
}
