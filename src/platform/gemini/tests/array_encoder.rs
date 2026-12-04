use super::*;
use serde_json::json;

fn public_error() -> Value {
    json!({"error":{"code":503,"message":"fixed public message (error id: synthetic)","status":"UNAVAILABLE"}})
}

fn decoded(bytes: &[u8]) -> Value {
    serde_json::from_slice(bytes).unwrap()
}

fn parsed(value: Option<Value>, raw: &'static [u8]) -> ParsedSseEvent {
    ParsedSseEvent {
        original: bytes::Bytes::from_static(raw),
        lines: Vec::new(),
        joined: crate::common::contracts::sse::SseJoinedValue::Separate(value),
        event_name_range: None,
        valid_utf8: true,
        lossy_diagnostics: None,
        dirty: false,
        rendered: None,
        json_parse_count: 0,
    }
}

#[test]
fn every_split_preserves_utf8_delimiters_multiple_items_and_single_brackets() {
    let stream =
        "data: {\"text\":\"甲乙\"}\r\n\r\ndata: {\"usageMetadata\":{\"promptTokenCount\":5}}\n\n"
            .as_bytes();
    for split in 0..=stream.len() {
        let mut encoder = GeminiArrayEncoder::default();
        let mut output = encoder.push(&stream[..split]).unwrap();
        output.extend(encoder.push(&stream[split..]).unwrap());
        output.extend(encoder.finish().unwrap());
        assert_eq!(
            decoded(&output),
            json!([{"text":"甲乙"},{"usageMetadata":{"promptTokenCount":5}}])
        );
        assert!(encoder.finish().unwrap().is_empty());
        assert!(encoder.push(b"data: {}\n\n").unwrap().is_empty());
    }
}

#[test]
fn byte_chunks_keep_comments_and_done_empty_without_closing_early() {
    let stream = b": comment\r\n\r\ndata: [DONE]\n\ndata: {}\n\n";
    let mut encoder = GeminiArrayEncoder::default();
    let mut output = Vec::new();
    for byte in stream {
        output.extend(encoder.push(&[*byte]).unwrap());
    }
    output.extend(encoder.finish().unwrap());
    assert_eq!(decoded(&output), json!([{}]));
    let mut empty = GeminiArrayEncoder::default();
    assert!(empty.push(b": keepalive\n\ndata:\n\n").unwrap().is_empty());
    assert_eq!(empty.finish().unwrap(), b"[]");
}

#[test]
fn multiline_data_is_one_object_with_bom_and_mixed_lf_crlf_blank_lines() {
    let mut encoder = GeminiArrayEncoder::default();
    let mut output = encoder
        .push("\u{feff}event: Update\ndata: {\r\ndata: \"text\":\"甲\"\ndata: }\r\n\n".as_bytes())
        .unwrap();
    output.extend(encoder.finish().unwrap());
    assert_eq!(decoded(&output), json!([{"text":"甲"}]));
}

#[test]
fn malformed_event_keeps_valid_prefix_and_masked_error_can_close_it_once() {
    for (bad, expected) in [
        (
            b"data: secret-invalid\n\n".as_slice(),
            GeminiArrayEncodeErrorKind::InvalidJson,
        ),
        (
            b"data: []\n\n".as_slice(),
            GeminiArrayEncodeErrorKind::NonObject,
        ),
        (
            b"data: {\"secret\":\"\xff\"}\n\n".as_slice(),
            GeminiArrayEncodeErrorKind::InvalidUtf8,
        ),
    ] {
        let mut encoder = GeminiArrayEncoder::default();
        let mut input = b"data: {\"n\":1}\n\n".to_vec();
        input.extend_from_slice(bad);
        let error = encoder.push(&input).unwrap_err();
        assert_eq!(error.kind, expected);
        assert!(!format!("{error:?}").contains("secret"));
        let mut output = error.encoded_prefix;
        assert_eq!(
            decoded(&[output.as_slice(), b"]"].concat()),
            json!([{"n":1}])
        );
        output.extend(encoder.finish_error(&public_error()).unwrap());
        assert_eq!(decoded(&output), json!([{"n":1}, public_error()]));
        assert!(encoder.finish_error(&public_error()).unwrap().is_empty());
        assert!(encoder.finish().unwrap().is_empty());
    }
}

#[test]
fn incomplete_tail_and_event_limit_report_fixed_failure_without_silent_success() {
    let mut incomplete = GeminiArrayEncoder::default();
    assert!(
        incomplete
            .push(b"data: {\"secret\":true}")
            .unwrap()
            .is_empty()
    );
    let error = incomplete.finish().unwrap_err();
    assert_eq!(error.kind, GeminiArrayEncodeErrorKind::IncompleteEvent);
    assert!(!format!("{error:?}").contains("secret"));
    assert!(!format!("{incomplete:?}").contains("secret"));
    assert_eq!(
        decoded(&incomplete.finish_error(&public_error()).unwrap()),
        json!([public_error()])
    );
    let mut limited = GeminiArrayEncoder {
        event_limit: 16,
        ..Default::default()
    };
    let mut output = limited.push(b"data: {}\n\n").unwrap();
    let error = limited.push(b"data: {\"secret\":true}\n\n").unwrap_err();
    assert_eq!(error.kind, GeminiArrayEncodeErrorKind::EventTooLarge);
    assert!(error.encoded_prefix.is_empty());
    assert!(limited.pending.is_empty());
    output.extend(limited.finish_error(&public_error()).unwrap());
    assert_eq!(decoded(&output), json!([{}, public_error()]));
}

#[test]
fn event_limit_is_per_event_and_accepts_the_exact_boundary() {
    let frame = b"data: {}\n\n";
    let mut encoder = GeminiArrayEncoder {
        event_limit: frame.len(),
        ..Default::default()
    };
    let mut input = frame.to_vec();
    input.extend_from_slice(frame);
    let mut output = encoder.push(&input).unwrap();
    output.extend(encoder.finish().unwrap());
    assert_eq!(decoded(&output), json!([{}, {}]));
}

#[test]
fn protocol_error_is_last_item_and_extra_events_cannot_reopen_array() {
    let mut encoder = GeminiArrayEncoder::default();
    let wire = format!(
        "data: {{\"n\":1}}\n\ndata: {}\n\ndata: {{\"n\":2}}\n\n",
        public_error()
    );
    let output = encoder.push(wire.as_bytes()).unwrap();
    assert_eq!(decoded(&output), json!([{"n":1}, public_error()]));
    assert!(encoder.finish().unwrap().is_empty());
}

#[test]
fn parsed_values_use_projected_dom_and_reject_nonobjects_incomplete_or_mixed_input() {
    let mut encoder = GeminiArrayEncoder::default();
    let event = parsed(
        Some(json!({"usageMetadata":{"promptTokenCount":99}})),
        b"data: {\"usageMetadata\":{\"promptTokenCount\":1}}\n\n",
    );
    let mut output = encoder.push_parsed(&event).unwrap();
    output.extend(encoder.finish().unwrap());
    assert_eq!(
        decoded(&output),
        json!([{"usageMetadata":{"promptTokenCount":99}}])
    );
    let mut nonobject = GeminiArrayEncoder::default();
    assert_eq!(
        nonobject
            .push_parsed(&parsed(Some(json!([])), b"data: []\n\n"))
            .unwrap_err()
            .kind,
        GeminiArrayEncodeErrorKind::NonObject
    );
    let mut incomplete = GeminiArrayEncoder::default();
    assert_eq!(
        incomplete
            .push_parsed(&parsed(Some(json!({})), b"data: {}"))
            .unwrap_err()
            .kind,
        GeminiArrayEncodeErrorKind::IncompleteEvent
    );
    let mut mixed = GeminiArrayEncoder::default();
    mixed.push(b"data:").unwrap();
    assert_eq!(
        mixed
            .push_parsed(&parsed(Some(json!({})), b"data: {}\n\n"))
            .unwrap_err()
            .kind,
        GeminiArrayEncodeErrorKind::MixedInput
    );
}

#[test]
fn dirty_parsed_fallback_never_returns_unprojected_raw_usage() {
    use crate::common::contracts::sse::{SseDataLine, SseJoinedValue, SseLine, SseRewriteStyle};
    let raw = b"data: {\"usageMetadata\":{\"promptTokenCount\":1}}\n\n";
    let mut event = parsed(None, raw);
    event.joined = SseJoinedValue::Pending;
    event.dirty = true;
    event.lines.push(SseLine {
        original_range: 0..raw.len() - 1,
        body_range: 0..raw.len() - 2,
        ending_range: raw.len() - 2..raw.len() - 1,
        data: Some(SseDataLine {
            data_range: 5..raw.len() - 2,
            leading_whitespace_range: 5..6,
            value: Some(json!({"usageMetadata":{"promptTokenCount":99}})),
            rewrite_style: Some(SseRewriteStyle::FixedSpace),
        }),
        dropped: false,
    });
    let mut encoder = GeminiArrayEncoder::default();
    let mut output = encoder.push_parsed(&event).unwrap();
    output.extend(encoder.finish().unwrap());
    assert_eq!(
        decoded(&output),
        json!([{"usageMetadata":{"promptTokenCount":99}}])
    );
}

#[test]
fn invalid_finish_error_remains_failed_until_a_valid_public_error_closes_it() {
    let mut encoder = GeminiArrayEncoder::default();
    assert_eq!(
        encoder
            .finish_error(&json!({"message":"raw failure"}))
            .unwrap_err()
            .kind,
        GeminiArrayEncodeErrorKind::InvalidErrorObject
    );
    assert_eq!(
        encoder.finish().unwrap_err().kind,
        GeminiArrayEncodeErrorKind::AlreadyFailed
    );
    assert_eq!(
        decoded(&encoder.finish_error(&public_error()).unwrap()),
        json!([public_error()])
    );
}
