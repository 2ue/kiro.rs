use super::*;

fn transcript_sse_event(event: &str, value: serde_json::Value) -> Vec<u8> {
    format!("event: {event}\ndata: {value}\n\n").into_bytes()
}

fn transcript_multiline_crlf_sse_event(event: &str, value: serde_json::Value) -> Vec<u8> {
    let pretty = serde_json::to_string_pretty(&value).unwrap();
    let mut output = format!("event: {event}\r\n");
    for line in pretty.lines() {
        output.push_str("data: ");
        output.push_str(line);
        output.push_str("\r\n");
    }
    output.push_str("\r\n");
    output.into_bytes()
}

fn process_external_transcript_events(events: impl IntoIterator<Item = Vec<u8>>) -> Vec<u8> {
    let mut state = ExternalAnthropicTranscriptState::new(["Bash".to_string()]);
    let mut output = Vec::new();
    for event in events {
        output.extend(state.process(&event));
    }
    output.extend(state.finish());
    output
}

fn process_external_transcript_stream_one_byte_at_a_time(stream: &[u8]) -> Vec<u8> {
    let mut state = ExternalAnthropicTranscriptState::new(["Bash".to_string()]);
    let mut buffer = Vec::new();
    let mut output = Vec::new();
    let plan = ExternalStreamProcessingPlan::from_mode(StreamResponseMode::EventPassthrough);
    for byte in stream {
        buffer.push(*byte);
        output.extend(drain_sse_events_with_transcript(
            &mut buffer,
            None,
            None,
            None,
            plan,
            Some(&mut state),
            None,
        ));
    }
    assert!(buffer.is_empty());
    output.extend(state.finish());
    output
}

#[test]
fn external_first_output_parser_uses_sse_json_semantics() {
    let empty_delta = Bytes::from_static(
        br#"event: content_block_delta
data: {"type":"content_block_delta","delta":{"type":"text_delta","text":""}}

"#,
    );
    assert!(!external_stream_chunk_has_first_output(&empty_delta));

    let text_then_tool_start = Bytes::from_static(
            br#"event: content_block_start
data: {"type":"content_block_start","content_block":{"type":"text"}}

event: content_block_start
data: {"type":"content_block_start","content_block":{"type":"tool_use","id":"toolu_1","name":"read","input":{}}}

"#,
        );
    assert!(external_stream_chunk_has_first_output(
        &text_then_tool_start
    ));
    assert_eq!(
        count_external_stream_events_before_first_output(&text_then_tool_start),
        1
    );

    let content_in_payload_string = Bytes::from_static(
        br#"event: message_delta
data: {"type":"message_delta","note":"content_block_delta"}

"#,
    );
    assert!(!external_stream_chunk_has_first_output(
        &content_in_payload_string
    ));
}

#[test]
fn account_pre_output_stream_commit_classifier_is_conservative() {
    let message_start = external_sse_message_start("msg_classifier_start", 10);
    assert!(
        !external_sse_event_commits_pre_output_stream(message_start.as_bytes()),
        "message_start is protocol-only and can be buffered before retry"
    );

    let ping = external_sse_ping();
    assert!(
        !external_sse_event_commits_pre_output_stream(ping.as_bytes()),
        "ping is protocol-only and can be discarded with a failed attempt"
    );

    let text_start = external_sse_text_start();
    assert!(
        external_sse_event_commits_pre_output_stream(text_start.as_bytes()),
        "content_block_start commits downstream protocol state even when text is empty"
    );

    let stop = external_sse_message_stop();
    assert!(
        external_sse_event_commits_pre_output_stream(stop.as_bytes()),
        "legal terminal message_stop is not retried by this pre-output failure feature"
    );
}

#[test]
fn external_sse_atomic_overflow_records_stream_failure_and_stops_terminal_success() {
    let capture = Arc::new(SyncMutex::new(ExternalUsageCapture::default()));
    let mut state = ExternalAnthropicTranscriptState::new_with_error_context(
        ["Bash".to_string()],
        Some("req_test".to_string()),
        Some("err_test".to_string()),
    );
    let plan = ExternalStreamProcessingPlan::from_mode(StreamResponseMode::EventPassthrough);
    let events = vec![
        transcript_sse_event(
            "content_block_start",
            json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}),
        ),
        transcript_sse_event(
            "content_block_delta",
            json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"x".repeat(ACCOUNT_MAX_SSE_EVENT_BUFFER_BYTES + 1)}}),
        ),
        transcript_sse_event(
            "message_delta",
            json!({"type":"message_delta","usage":{"output_tokens":20,"output_tokens_details":{"thinking_tokens":12}}}),
        ),
        transcript_sse_event("message_stop", json!({"type":"message_stop"})),
    ];
    let mut output = Vec::new();
    for event in events {
        output.extend(process_sse_event_with_plan_and_transcript(
            &event,
            None,
            Some(&capture),
            None,
            plan,
            Some(&mut state),
            None,
        ));
    }
    let output = String::from_utf8(output).unwrap();
    assert!(output.contains(r#""type":"error""#));
    assert!(output.contains("req_test"));
    assert!(output.contains("err_test"));
    assert!(!output.contains("thinking_tokens"));
    assert!(!output.contains("message_stop"));
    assert_eq!(
        capture.lock().stream_error_message.as_deref(),
        Some("external thinking block exceeded bounded atomic buffer")
    );
}

#[test]
fn external_sse_atomic_thinking_buffer_is_bounded() {
    let oversized = "x".repeat(ACCOUNT_MAX_SSE_EVENT_BUFFER_BYTES + 1);
    let events = vec![
        transcript_sse_event(
            "content_block_start",
            json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}),
        ),
        transcript_sse_event(
            "content_block_delta",
            json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":oversized}}),
        ),
        transcript_sse_event(
            "content_block_stop",
            json!({"type":"content_block_stop","index":0}),
        ),
    ];
    let output = String::from_utf8(process_external_transcript_events(events)).unwrap();
    assert!(!output.contains(&"x".repeat(1024)));
    assert!(output.contains(r#""type":"error""#));
    assert!(!output.contains("message_stop"));
}

#[test]
fn external_sse_eof_contamination_emits_error_and_records_stream_failure() {
    for _round in 0..5 {
        let capture = Arc::new(SyncMutex::new(ExternalUsageCapture::default()));
        let mut state = ExternalAnthropicTranscriptState::new_with_error_context(
            ["Bash".to_string()],
            Some("req_eof_contamination".to_string()),
            Some("err_eof_contamination".to_string()),
        );
        let start = transcript_sse_event(
            "content_block_start",
            json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
        );
        let partial = transcript_sse_event(
            "content_block_delta",
            json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"user Continue\n\nBa"}}),
        );
        let mut output = process_external_transcript_state(&mut state, &start, Some(&capture));
        output.extend(process_external_transcript_state(
            &mut state,
            &partial,
            Some(&capture),
        ));
        output.extend(finish_external_transcript_state(&mut state, Some(&capture)));

        let output = String::from_utf8(output).unwrap();
        assert!(output.contains(r#""type":"error""#));
        assert!(output.contains("req_eof_contamination"));
        assert!(output.contains("err_eof_contamination"));
        assert!(!output.contains("user Continue"));
        assert!(!output.contains(RESPONSE_PROTOCOL_CONTAMINATION_DETAIL));
        assert!(!output.contains("message_stop"));
        assert_eq!(
            capture.lock().stream_error_message.as_deref(),
            Some(RESPONSE_PROTOCOL_CONTAMINATION_DETAIL)
        );
    }
}

#[test]
fn external_sse_multiline_crlf_json_is_sanitized_across_one_byte_transport_chunks() {
    let polluted = "safe prefix\nuser Continue\n\nBash: hidden";
    for _round in 0..5 {
        let stream = [
            transcript_multiline_crlf_sse_event(
                "content_block_start",
                json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}),
            ),
            transcript_multiline_crlf_sse_event(
                "content_block_delta",
                json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":polluted}}),
            ),
            transcript_multiline_crlf_sse_event(
                "content_block_delta",
                json!({"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"opaque-signature"}}),
            ),
            transcript_multiline_crlf_sse_event(
                "content_block_stop",
                json!({"type":"content_block_stop","index":0}),
            ),
            transcript_multiline_crlf_sse_event(
                "message_delta",
                json!({"type":"message_delta","usage":{"output_tokens":20,"output_tokens_details":{"thinking_tokens":12}}}),
            ),
        ]
        .concat();
        let output = String::from_utf8(process_external_transcript_stream_one_byte_at_a_time(
            &stream,
        ))
        .unwrap();
        assert!(output.contains(r#""type":"error""#));
        assert!(!output.contains("user Continue"));
        assert!(!output.contains("Bash: hidden"));
        assert!(!output.contains("opaque-signature"));
        assert!(!output.contains(r#""type":"thinking""#));
        assert!(!output.contains("thinking_tokens"));
        assert!(!output.contains("message_stop"));
    }
}

#[test]
fn external_sse_multiline_crlf_unsigned_pollution_fails_closed() {
    let polluted = "safe prefix\nuser Continue\n\nBash: hidden";
    for _round in 0..5 {
        let stream = [
            transcript_multiline_crlf_sse_event(
                "content_block_start",
                json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}),
            ),
            transcript_multiline_crlf_sse_event(
                "content_block_delta",
                json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":polluted}}),
            ),
            transcript_multiline_crlf_sse_event(
                "content_block_stop",
                json!({"type":"content_block_stop","index":0}),
            ),
        ]
        .concat();
        let output = String::from_utf8(process_external_transcript_stream_one_byte_at_a_time(
            &stream,
        ))
        .unwrap();
        assert!(output.contains(r#""type":"error""#));
        assert!(!output.contains(r#""type":"thinking""#));
        assert!(!output.contains(r#""type":"thinking_delta""#));
        assert!(!output.contains("safe prefix"));
        assert!(!output.contains("user Continue"));
        assert!(!output.contains("Bash: hidden"));
        assert!(!output.contains("message_stop"));
    }
}

#[test]
fn external_sse_orphan_thinking_and_signature_deltas_fail_closed_on_pollution() {
    let polluted = "safe prefix\nuser Continue\n\nBash: hidden";
    for _round in 0..5 {
        let events = vec![
            transcript_sse_event(
                "content_block_delta",
                json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":polluted}}),
            ),
            transcript_sse_event(
                "content_block_delta",
                json!({"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":polluted}}),
            ),
            transcript_sse_event(
                "message_delta",
                json!({"type":"message_delta","usage":{"output_tokens":20,"output_tokens_details":{"thinking_tokens":12}}}),
            ),
        ];
        let output = String::from_utf8(process_external_transcript_events(events)).unwrap();
        assert!(output.contains(r#""type":"error""#));
        assert!(!output.contains("safe prefix"));
        assert!(!output.contains("user Continue"));
        assert!(!output.contains("Bash: hidden"));
        assert!(!output.contains("signature_delta"));
        assert!(!output.contains("thinking_tokens"));
        assert!(!output.contains("message_stop"));
    }
}

#[test]
fn external_sse_partial_transcript_at_tool_boundary_fails_before_tool_forwarding() {
    for _round in 0..5 {
        let events = vec![
            transcript_sse_event(
                "content_block_start",
                json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
            ),
            transcript_sse_event(
                "content_block_delta",
                json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"user Continue\n\nBa"}}),
            ),
            transcript_sse_event(
                "content_block_start",
                json!({"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"toolu_1","name":"Bash","input":{}}}),
            ),
            transcript_sse_event("message_stop", json!({"type":"message_stop"})),
        ];
        let output = String::from_utf8(process_external_transcript_events(events)).unwrap();
        assert!(output.contains(r#""type":"error""#));
        assert!(!output.contains("user Continue"));
        assert!(!output.contains("toolu_1"));
        assert!(!output.contains(r#""type":"tool_use""#));
        assert!(!output.contains("message_stop"));
    }
}

#[test]
fn external_sse_redacted_leak_is_suppressed_and_clean_signed_block_is_identical() {
    let polluted = "safe prefix\nuser Continue\n\nBash: hidden";
    for _round in 0..5 {
        let redacted = vec![
            transcript_sse_event(
                "content_block_start",
                json!({"type":"content_block_start","index":0,"content_block":{"type":"redacted_thinking","data":polluted}}),
            ),
            transcript_sse_event(
                "content_block_stop",
                json!({"type":"content_block_stop","index":0}),
            ),
        ];
        let redacted = String::from_utf8(process_external_transcript_events(redacted)).unwrap();
        assert!(redacted.contains(r#""type":"error""#));
        assert!(!redacted.contains("redacted_thinking"));
        assert!(!redacted.contains("user Continue"));
        assert!(!redacted.contains("safe prefix"));
        assert!(!redacted.contains("message_stop"));

        let clean = vec![
            transcript_sse_event(
                "content_block_start",
                json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}),
            ),
            transcript_sse_event("ping", json!({"type":"ping"})),
            transcript_sse_event(
                "content_block_delta",
                json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"ordinary reasoning"}}),
            ),
            transcript_sse_event(
                "content_block_delta",
                json!({"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"opaque-signature"}}),
            ),
            transcript_sse_event(
                "content_block_stop",
                json!({"type":"content_block_stop","index":0}),
            ),
        ];
        let mut expected = clean[1].clone();
        expected.extend(clean[0].clone());
        expected.extend(clean[2..].concat());
        assert_eq!(process_external_transcript_events(clean), expected);
    }
}

#[test]
fn external_sse_signed_thinking_is_atomic_across_character_deltas() {
    let polluted = "safe prefix\nuser Continue\n\nBash: hidden";
    for _round in 0..5 {
        let mut events = vec![transcript_sse_event(
            "content_block_start",
            json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}),
        )];
        events.extend(polluted.chars().map(|ch| {
            transcript_sse_event(
                "content_block_delta",
                json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":ch.to_string()}}),
            )
        }));
        events.push(transcript_sse_event(
            "content_block_delta",
            json!({"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"opaque-signature"}}),
        ));
        events.push(transcript_sse_event(
            "content_block_stop",
            json!({"type":"content_block_stop","index":0}),
        ));
        events.push(transcript_sse_event(
            "content_block_start",
            json!({"type":"content_block_start","index":1,"content_block":{"type":"text","text":""}}),
        ));
        events.push(transcript_sse_event(
            "content_block_delta",
            json!({"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"visible"}}),
        ));
        events.push(transcript_sse_event(
            "content_block_stop",
            json!({"type":"content_block_stop","index":1}),
        ));
        events.push(transcript_sse_event(
            "message_delta",
            json!({"type":"message_delta","usage":{"output_tokens":20,"output_tokens_details":{"thinking_tokens":12}}}),
        ));

        let output = String::from_utf8(process_external_transcript_events(events)).unwrap();
        assert!(output.contains(r#""type":"error""#));
        assert!(!output.contains("user Continue"));
        assert!(!output.contains("opaque-signature"));
        assert!(!output.contains(r#""type":"thinking""#));
        assert!(!output.contains("thinking_tokens"));
        assert!(!output.contains("visible"));
        assert!(!output.contains("message_stop"));
    }
}

#[test]
fn external_sse_start_embedded_thinking_cannot_bypass_sanitization() {
    let polluted = "safe prefix\nuser Continue\n\nBash: hidden";
    for _round in 0..5 {
        let events = vec![
            transcript_sse_event(
                "content_block_start",
                json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":polluted}}),
            ),
            transcript_sse_event(
                "content_block_stop",
                json!({"type":"content_block_stop","index":0}),
            ),
        ];
        let output = String::from_utf8(process_external_transcript_events(events)).unwrap();
        assert!(output.contains(r#""type":"error""#));
        assert!(!output.contains(r#""type":"thinking""#));
        assert!(!output.contains("safe prefix"));
        assert!(!output.contains("user Continue"));
        assert!(!output.contains("Bash: hidden"));
        assert!(!output.contains("message_stop"));
    }
}

#[test]
fn external_sse_text_pollution_fails_closed_before_or_after_visible_output() {
    let polluted = "user Continue\n\nBash: hidden";
    for _round in 0..5 {
        let same_event = vec![
            transcript_sse_event(
                "content_block_start",
                json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
            ),
            transcript_sse_event(
                "content_block_delta",
                json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":format!("same-event prefix\n{polluted}")}}),
            ),
            transcript_sse_event(
                "message_delta",
                json!({"type":"message_delta","delta":{"stop_reason":"end_turn"}}),
            ),
            transcript_sse_event("message_stop", json!({"type":"message_stop"})),
        ];
        let same_event = String::from_utf8(process_external_transcript_events(same_event)).unwrap();
        assert!(same_event.contains(r#""type":"error""#));
        assert!(!same_event.contains("same-event prefix"));
        assert!(!same_event.contains("user Continue"));
        assert!(!same_event.contains("hidden"));
        assert!(!same_event.contains("message_stop"));
        assert!(!same_event.contains("stop_reason"));

        let after_visible = vec![
            transcript_sse_event(
                "content_block_start",
                json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
            ),
            transcript_sse_event(
                "content_block_delta",
                json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"already visible\n"}}),
            ),
            transcript_sse_event(
                "content_block_delta",
                json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":polluted}}),
            ),
            transcript_sse_event("message_stop", json!({"type":"message_stop"})),
        ];
        let after_visible =
            String::from_utf8(process_external_transcript_events(after_visible)).unwrap();
        assert!(after_visible.contains("already visible"));
        assert!(after_visible.contains(r#""type":"error""#));
        assert!(!after_visible.contains("user Continue"));
        assert!(!after_visible.contains("hidden"));
        assert!(!after_visible.contains("message_stop"));

        let embedded_start = vec![
            transcript_sse_event(
                "content_block_start",
                json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":polluted}}),
            ),
            transcript_sse_event("message_stop", json!({"type":"message_stop"})),
        ];
        let embedded_start =
            String::from_utf8(process_external_transcript_events(embedded_start)).unwrap();
        assert!(embedded_start.contains(r#""type":"error""#));
        assert!(!embedded_start.contains("user Continue"));
        assert!(!embedded_start.contains("hidden"));
        assert!(!embedded_start.contains("message_stop"));
    }
}

#[test]
fn external_sse_unsigned_thinking_pollution_fails_closed() {
    let polluted = "safe prefix\nuser Continue\n\nBash: hidden";
    for _round in 0..5 {
        let mut events = vec![transcript_sse_event(
            "content_block_start",
            json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}),
        )];
        events.extend(polluted.chars().map(|ch| {
            transcript_sse_event(
                "content_block_delta",
                json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":ch.to_string()}}),
            )
        }));
        events.push(transcript_sse_event(
            "content_block_stop",
            json!({"type":"content_block_stop","index":0}),
        ));

        let output = String::from_utf8(process_external_transcript_events(events)).unwrap();
        assert!(output.contains(r#""type":"error""#));
        assert!(!output.contains(r#""type":"thinking""#));
        assert!(!output.contains(r#""type":"thinking_delta""#));
        assert!(!output.contains("safe prefix"));
        assert!(!output.contains("user Continue"));
        assert!(!output.contains("Bash: hidden"));
        assert!(!output.contains(r#""type":"text_delta""#));
        assert!(!output.contains("message_stop"));
    }
}

#[test]
fn external_stream_error_event_is_masked_and_only_safe_classification_is_recorded() {
    let capture = Arc::new(SyncMutex::new(ExternalUsageCapture::default()));
    let mask = ExternalStreamErrorMask {
        request_id: "req_stream_mask".to_string(),
        error_id: "req_01streammask".to_string(),
        pool_id: 7,
        pool_name: "pool-a".to_string(),
    };
    let event = br#"event: error
data: {"type":"error","error":{"type":"api_error","message":"raw external promo text"}}

"#;

    let masked = process_sse_event_with_plan(
        event,
        None,
        Some(&capture),
        Some(&mask),
        ExternalStreamProcessingPlan::from_mode(StreamResponseMode::EventPassthrough),
    );
    let text = std::str::from_utf8(&masked).expect("masked event utf8");

    assert!(text.contains("event: error"));
    assert!(text.contains(envelope::PUBLIC_TEMPORARY_FAILURE_MESSAGE));
    assert!(text.contains("request-id: req_01streammask"));
    assert!(text.contains("req_stream_mask"));
    assert!(!text.contains("raw external promo text"));
    assert!(!text.contains("pool-a"));
    assert_public_message_hides_internal_routing(text);

    let recorded = capture
        .lock()
        .stream_error_message
        .clone()
        .expect("safe stream error classification recorded");
    assert_eq!(recorded, "external upstream emitted an error event");
    assert!(!recorded.contains("raw external promo text"));
    assert!(!recorded.contains("req_01streammask"));
}

#[test]
fn external_post_output_terminal_error_after_content_start_is_masked_and_preserves_first_detail() {
    let mask = ExternalStreamErrorMask {
        request_id: "req_post_output_mask".to_string(),
        error_id: "err_post_output_mask".to_string(),
        pool_id: 7,
        pool_name: "private-pool-name".to_string(),
    };
    for error_type in ["overloaded_error", "api_error"] {
        let capture = Arc::new(SyncMutex::new(ExternalUsageCapture::default()));
        for detail in ["socket reset private detail", "later idle timeout detail"] {
            let bytes = external_post_output_terminal_error_event(
                &mask,
                error_type,
                Some(&capture),
                detail,
            );
            let body = String::from_utf8(bytes).unwrap();
            let events = parse_downstream_sse(&body);
            assert_eq!(events.len(), 1);
            assert_eq!(events[0].0, "error");
            assert_eq!(events[0].1["type"], "error");
            assert_eq!(events[0].1["error"]["type"], error_type);
            assert_eq!(events[0].1["request_id"], mask.request_id);
            assert_eq!(
                events[0].1["error"]["message"],
                envelope::public_message_with_error_id(
                    envelope::PUBLIC_TEMPORARY_FAILURE_MESSAGE,
                    &mask.error_id,
                )
            );
            assert!(!body.contains(detail));
            assert!(!body.contains(&mask.pool_name));
            assert_eq!(
                capture.lock().stream_error_message.as_deref(),
                Some("socket reset private detail")
            );
        }
    }
    let event = external_post_output_terminal_error_event(
        &mask,
        "overloaded_error",
        None,
        "socket reset private detail",
    );
    assert!(String::from_utf8(event).unwrap().contains("event: error"));
}

#[test]
fn external_usage_debug_candidates_collect_raw_usage_from_unusual_paths() {
    let value = json!({
        "wrapper": {
            "nested": {
                "usage": {
                    "input_tokens": 12,
                    "output_tokens": 5,
                    "cache_read_input_tokens": 3,
                    "cache_creation_input_tokens": 0
                }
            }
        },
        "choices": [
            {
                "message": { "content": "ok" },
                "provider_usage": {
                    "prompt_tokens": 9,
                    "completion_tokens": 4
                }
            }
        ]
    });

    let candidates = collect_account_usage_debug_candidates(&value);
    assert!(
        candidates
            .iter()
            .any(|candidate| candidate.path == "$.wrapper.nested.usage"
                && candidate.raw_json.contains("\"output_tokens\":5")),
        "must keep raw Anthropic usage from non-standard wrapper path"
    );
    assert!(
        candidates
            .iter()
            .any(|candidate| candidate.path == "$.choices[0].provider_usage"
                && candidate
                    .normalized_anthropic_usage
                    .as_ref()
                    .and_then(|usage| usage.get("output_tokens"))
                    .and_then(|value| value.as_i64())
                    == Some(4)),
        "must normalize OpenAI-style raw usage without losing original raw json"
    );
}

#[test]
fn external_usage_debug_sse_event_keeps_raw_usage_event_sample() {
    let capture = Arc::new(SyncMutex::new(ExternalUsageCapture::default()));
    let mut plan = ExternalStreamProcessingPlan::from_mode(StreamResponseMode::EventPassthrough);
    plan.usage_debug_enabled = true;
    plan.usage_debug_max_body_bytes = 128;
    let event = br#"event: message_delta
data: {"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":4}}

"#;

    record_external_usage_debug_sse_event(event, Some(&capture), plan);

    let snapshot = capture.lock().debug_stream.clone();
    assert_eq!(snapshot.events_seen, 1);
    assert_eq!(snapshot.usage_events_seen, 1);
    assert_eq!(snapshot.usage_paths.get("$.usage"), Some(&1));
    let sample = snapshot
        .raw_usage_event_samples
        .first()
        .expect("usage event sample should be present");
    assert_eq!(sample.event.as_deref(), Some("message_delta"));
    assert!(sample.raw_event_utf8.contains("\"output_tokens\":4"));
    assert!(
        sample
            .usage_candidates
            .iter()
            .any(|candidate| candidate.path == "$.usage"
                && candidate.raw_json.contains("\"output_tokens\":4")),
        "raw SSE usage candidate should be kept for single-request analysis"
    );
    let preview = base64::Engine::decode(
        &base64::engine::general_purpose::STANDARD,
        snapshot.raw_stream_preview_base64.as_bytes(),
    )
    .expect("stream preview should be valid base64");
    assert_eq!(preview, event);
}

#[test]
fn external_wire_debug_request_summary_keeps_last_user_marker() {
    let body = br#"{
        "model":"claude-opus-4-8",
        "stream":true,
        "max_tokens":512,
        "messages":[
            {"role":"user","content":[{"type":"text","text":"first task"}]},
            {"role":"assistant","content":[{"type":"text","text":"first answer"}]},
            {"role":"user","content":[{"type":"text","text":"FOLLOWUP_MARKER_F2 compute 31+40"}]}
        ],
        "tools":[{"name":"noop","input_schema":{"type":"object"}}]
    }"#;

    let summary = account_wire_debug_request_summary(body);

    assert_eq!(summary["parseOk"], true);
    assert_eq!(summary["model"], "claude-opus-4-8");
    assert_eq!(summary["stream"], true);
    assert_eq!(summary["messageCount"], 3);
    assert_eq!(summary["userMessageCount"], 2);
    assert_eq!(summary["toolCount"], 1);
    assert!(
        summary["lastUserContent"]
            .to_string()
            .contains("FOLLOWUP_MARKER_F2"),
        "last user content preview must make follow-up marker correlation possible"
    );
    assert!(
        summary["lastUserContent"].to_string().contains("sha256"),
        "last user content must include stable hashes for long-context correlation"
    );
}

#[test]
fn external_wire_debug_stream_records_raw_and_processed_text_usage_and_stop() {
    let capture = Arc::new(SyncMutex::new(ExternalUsageCapture::default()));
    let mut plan = ExternalStreamProcessingPlan::from_mode(StreamResponseMode::EventPassthrough);
    plan.wire_debug_enabled = true;
    plan.wire_debug_max_body_bytes = 4096;

    let text_event = br#"event: content_block_delta
data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"OK"}}

"#;
    let usage_event = br#"event: message_delta
data: {"type":"message_delta","delta":{"stop_reason":"end_turn","stop_sequence":null},"usage":{"output_tokens":2}}

"#;
    let stop_event = br#"event: message_stop
data: {"type":"message_stop"}

"#;

    assert_eq!(
        process_sse_event_with_plan(text_event, None, Some(&capture), None, plan),
        text_event
    );
    assert_eq!(
        process_sse_event_with_plan(usage_event, None, Some(&capture), None, plan),
        usage_event
    );
    assert_eq!(
        process_sse_event_with_plan(stop_event, None, Some(&capture), None, plan),
        stop_event
    );

    let snapshot = capture.lock().wire_debug.clone();
    assert_eq!(snapshot.raw_upstream_stream.events_seen, 3);
    assert_eq!(snapshot.processed_downstream_stream.events_seen, 3);
    assert_eq!(snapshot.raw_upstream_stream.semantic.text_delta_chars, 2);
    assert_eq!(
        snapshot
            .processed_downstream_stream
            .semantic
            .text_delta_chars,
        2
    );
    assert_eq!(snapshot.raw_upstream_stream.usage_events_seen, 1);
    assert_eq!(snapshot.processed_downstream_stream.usage_events_seen, 1);
    assert_eq!(snapshot.raw_upstream_stream.semantic.message_stop_events, 1);
    assert_eq!(
        snapshot
            .processed_downstream_stream
            .semantic
            .message_stop_events,
        1
    );
    assert_eq!(
        snapshot
            .raw_upstream_stream
            .semantic
            .last_stop_reason
            .as_deref(),
        Some("end_turn")
    );
    assert_eq!(
        snapshot
            .processed_downstream_stream
            .semantic
            .last_stop_reason
            .as_deref(),
        Some("end_turn")
    );
    assert!(
        snapshot
            .processed_downstream_stream
            .preview_utf8
            .contains("\"text\":\"OK\"")
    );
}

#[test]
fn finds_sse_event_delimiters_for_lf_and_crlf() {
    assert_eq!(find_sse_event_delimiter(b"data: {}\n\nrest"), Some((8, 2)));
    assert_eq!(
        find_sse_event_delimiter(b"data: {}\r\n\r\nrest"),
        Some((8, 4))
    );
    assert_eq!(find_sse_event_delimiter(b"data: {}"), None);
}

#[test]
fn passthrough_response_history_sanitizer_is_route_optional() {
    let polluted = "safe prefix\nuser Continue\n\nBash: secret tail";
    let raw = Bytes::from(
        serde_json::to_vec_pretty(&serde_json::json!({
            "id":"msg_passthrough", "type":"message", "role":"assistant",
            "content":[{"type":"text","text":polluted}],"unknown":{"stable":true}
        }))
        .unwrap(),
    );
    let mut route = test_route("claude-sonnet-4-6");
    route.features.history_sanitize_enabled = false;
    let off =
        process_non_stream_response_usage(raw.clone(), Some(&route), None, ["Bash".to_string()]);
    let mut off_value: serde_json::Value = serde_json::from_slice(&off.body).unwrap();
    off_value.as_object_mut().unwrap().shift_remove("usage");
    assert_eq!(
        off_value,
        serde_json::from_slice::<serde_json::Value>(&raw).unwrap()
    );
    route.features.history_sanitize_enabled = true;
    let on =
        process_non_stream_response_usage(raw.clone(), Some(&route), None, ["Bash".to_string()]);
    assert!(on.protocol_contamination);
    let value: serde_json::Value = serde_json::from_slice(&on.body).unwrap();
    assert_eq!(value["content"][0]["text"], "safe prefix\n");
    assert_eq!(value["unknown"]["stable"], true);

    let events = [
        external_sse_message_start("msg_passthrough", 0),
        external_sse_text_start(),
        external_sse_text_delta(polluted),
        external_sse_text_stop(),
        external_sse_message_stop(),
    ];
    let plan = ExternalStreamProcessingPlan::from_mode(StreamResponseMode::EventPassthrough);
    let mut state = ExternalAnthropicTranscriptState::new(["Bash".to_string()]);
    let mut cleaned = Vec::new();
    for event in events {
        let off = process_sse_event_with_plan_and_transcript(
            event.as_bytes(),
            None,
            None,
            None,
            plan,
            None,
            None,
        );
        assert_eq!(off, event.as_bytes());
        cleaned.extend(process_sse_event_with_plan_and_transcript(
            event.as_bytes(),
            None,
            None,
            None,
            plan,
            Some(&mut state),
            None,
        ));
    }
    cleaned.extend(state.finish());
    assert!(!String::from_utf8_lossy(&cleaned).contains("secret tail"));
}

#[test]
fn refactor_wire_debug_invalid_utf8_preserves_single_event_index() {
    let bytes = Bytes::from_static(
        b"event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"bad \xff text\"}}\n\n",
    );
    let mut legacy = ExternalWireDebugSseCapture::default();
    account_wire_debug_observe_sse_event(&bytes, &mut legacy);
    let mut current = ExternalWireDebugSseCapture::default();
    let mut parsed = crate::dispatch::sse::parse(bytes);
    crate::dispatch::sse::ensure_lossy_diagnostics(&mut parsed, |data| {
        crate::platform::adapter(crate::platform::Platform::Claude)
            .stream_semantics()
            .is_done_data(data)
    });
    account_wire_debug_observe_parsed_event(&parsed, &mut current);
    assert_eq!(current.events_seen, 1);
    assert_eq!(current.semantic.first_visible_text_event_index, Some(1));
    assert_eq!(
        serde_json::to_value(legacy).unwrap(),
        serde_json::to_value(current).unwrap()
    );
}

#[test]
fn refactor_invalid_utf8_debug_cache_matches_legacy_and_reuses_values_across_history() {
    let bytes = Bytes::from_static(
        b"event: content_block_delta\r\ndata: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"bad \xff text\"},\"usage\":{\"input_tokens\":3,\"output_tokens\":2}}\r\ndata: broken\r\ndata: [DONE]\r\ndata:\r\n\r\n",
    );
    let mut plan = ExternalStreamProcessingPlan::from_mode(StreamResponseMode::EventPassthrough);
    plan.usage_debug_enabled = true;
    plan.usage_debug_max_body_bytes = 17;
    plan.wire_debug_enabled = true;
    plan.wire_debug_max_body_bytes = 17;
    let legacy = Arc::new(SyncMutex::new(ExternalUsageCapture::default()));
    record_external_usage_debug_sse_event(&bytes, Some(&legacy), plan);
    record_external_wire_debug_sse_bytes(
        &bytes,
        Some(&legacy),
        plan,
        ExternalWireDebugStreamSide::RawUpstream,
    );
    record_external_wire_debug_sse_bytes(
        &bytes,
        Some(&legacy),
        plan,
        ExternalWireDebugStreamSide::ProcessedDownstream,
    );

    let current = Arc::new(SyncMutex::new(ExternalUsageCapture::default()));
    let mut event = crate::dispatch::sse::parse(bytes.clone());
    crate::dispatch::sse::ensure_lossy_diagnostics(&mut event, |data| {
        crate::platform::adapter(crate::platform::Platform::Claude)
            .stream_semantics()
            .is_done_data(data)
    });
    assert_eq!(event.json_parse_count, 2);
    let cache = event.lossy_diagnostics.as_ref().unwrap().clone();
    record_external_usage_debug_parsed_event(&event, Some(&current), plan);
    record_external_wire_debug_parsed_events(
        std::slice::from_ref(&event),
        &bytes,
        Some(&current),
        plan,
        ExternalWireDebugStreamSide::RawUpstream,
    );
    let mut history = ExternalAnthropicTranscriptState::new(Vec::<String>::new());
    let mut output = history.transform.process_parsed(event);
    assert_eq!(output.len(), 1);
    assert!(Arc::ptr_eq(
        &cache,
        output[0].lossy_diagnostics.as_ref().unwrap()
    ));
    crate::dispatch::sse::ensure_lossy_diagnostics(&mut output[0], |data| {
        crate::platform::adapter(crate::platform::Platform::Claude)
            .stream_semantics()
            .is_done_data(data)
    });
    assert_eq!(output[0].json_parse_count, 2);
    assert_eq!(output[0].data_values().count(), 0);
    assert!(output[0].joined_value().is_none());
    assert_eq!(crate::dispatch::sse::render(&mut output[0]), bytes);
    record_external_wire_debug_parsed_events(
        &output,
        &bytes,
        Some(&current),
        plan,
        ExternalWireDebugStreamSide::ProcessedDownstream,
    );
    let legacy = legacy.lock();
    let current = current.lock();
    assert_eq!(
        serde_json::to_value(&current.debug_stream).unwrap(),
        serde_json::to_value(&legacy.debug_stream).unwrap()
    );
    assert_eq!(
        serde_json::to_value(&current.wire_debug).unwrap(),
        serde_json::to_value(&legacy.wire_debug).unwrap()
    );
    assert_eq!(current.raw, legacy.raw);
    assert_eq!(
        current.upstream_usage.snapshot(),
        legacy.upstream_usage.snapshot()
    );
}

#[test]
fn refactor_invalid_utf8_diagnostic_cache_is_only_created_for_active_debug_capture() {
    let bytes = Bytes::from_static(b"data: {\"text\":\"bad \xff\"}\n\n");
    for with_capture in [false, true] {
        for (usage_debug, wire_debug) in
            [(false, false), (true, false), (false, true), (true, true)]
        {
            let capture = Arc::new(SyncMutex::new(ExternalUsageCapture::default()));
            let mut plan =
                ExternalStreamProcessingPlan::from_mode(StreamResponseMode::EventPassthrough);
            plan.usage_debug_enabled = usage_debug;
            plan.wire_debug_enabled = wire_debug;
            let batch = process_parsed_sse_event_with_plan_and_transcript(
                crate::dispatch::sse::parse(bytes.clone()),
                None,
                with_capture.then_some(&capture),
                None,
                plan,
                None,
                None,
            );
            assert_eq!(batch.bytes, bytes);
            assert_eq!(batch.events.len(), 1);
            let prepared = with_capture && (usage_debug || wire_debug);
            assert_eq!(batch.events[0].lossy_diagnostics.is_some(), prepared);
            assert_eq!(batch.events[0].json_parse_count, usize::from(prepared));
            assert_eq!(batch.events[0].data_values().count(), 0);
            assert!(batch.events[0].joined_value().is_none());
            let capture = capture.lock();
            assert!(capture.raw.is_none());
            assert!(capture.upstream_usage.snapshot().is_none());
        }
    }
}
