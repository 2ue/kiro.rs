//! Fill in and normalize what a third-party Claude-compatible upstream leaves
//! out of its response.
//!
//! Everything here is opt-in per account: a fully conformant upstream's bytes
//! pass through untouched.

use bytes::Bytes;
use serde_json::{Map, Value};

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
    if let Some(usage) = object.get_mut("usage").and_then(Value::as_object_mut) {
        changed |= fill_usage(usage);
    }
    if !changed {
        return body;
    }
    serde_json::to_vec(&value).map(Bytes::from).unwrap_or(body)
}

fn fill_usage(usage: &mut Map<String, Value>) -> bool {
    let mut changed = false;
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
    ] {
        if usage.contains_key(field) {
            continue;
        }
        usage.insert(field.to_string(), value);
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
                    "inference_geo": "global"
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
