use super::*;
use serde_json::json;

macro_rules! fixture_pair {
    ($name:literal) => {
        (
            include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/tests/fixtures/gemini/stream/",
                $name,
                "/events.json"
            )),
            include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/tests/fixtures/gemini/stream/",
                $name,
                "/expectation.json"
            )),
        )
    };
}

fn inspect(value: &Value) -> StreamEventSemantics {
    GEMINI_STREAM_SEMANTICS.inspect(ParsedStreamEvent {
        explicit_event_name: None,
        explicit_error_event: false,
        value: Some(value),
        done: false,
    })
}

#[test]
fn synthetic_all_stream_fixture_objects_match_first_terminal_error_and_commit_semantics() {
    let sources = [
        fixture_pair!("text"),
        fixture_pair!("function_call"),
        fixture_pair!("thinking"),
        fixture_pair!("multi_candidate"),
        fixture_pair!("safety_block"),
        fixture_pair!("max_tokens"),
        fixture_pair!("usage_details"),
        fixture_pair!("usage_after_terminal"),
        fixture_pair!("preview_commit_repeated"),
        fixture_pair!("pre_output_error"),
        fixture_pair!("post_output_error"),
        fixture_pair!("pre_output_disconnect"),
        fixture_pair!("pre_output_timeout"),
        fixture_pair!("non_text_outputs"),
        fixture_pair!("keepalive_done"),
        fixture_pair!("model_version_capture_and_fill"),
    ];
    for (events, expected) in sources {
        let events: Vec<Value> = serde_json::from_str(events).unwrap();
        let expected: Value = serde_json::from_str(expected).unwrap();
        assert_eq!(expected["provenance"]["source"], "synthetic");
        for (event, expected) in events.iter().zip(expected["expected"].as_array().unwrap()) {
            let actual = inspect(event);
            assert_eq!(
                actual.has_first_output,
                expected["first_output"].as_bool().unwrap(),
                "{event}"
            );
            assert_eq!(
                actual.is_terminal,
                expected["terminal"].as_bool().unwrap(),
                "{event}"
            );
            assert_eq!(
                actual.is_error,
                expected["error"].as_bool().unwrap(),
                "{event}"
            );
            assert_eq!(
                actual.commits_pre_output,
                expected["commits_pre_output"].as_bool().unwrap(),
                "{event}"
            );
            assert_eq!(
                GEMINI_STREAM_SEMANTICS.stop_reason(event),
                expected["stop_reason"].as_str().map(str::to_string)
            );
        }
    }
}

#[test]
fn done_explicit_event_names_and_error_flags_do_not_invent_gemini_semantics() {
    for event in [
        ParsedStreamEvent {
            explicit_event_name: Some("error"),
            explicit_error_event: true,
            value: None,
            done: true,
        },
        ParsedStreamEvent {
            explicit_event_name: Some("message_stop"),
            explicit_error_event: false,
            value: None,
            done: false,
        },
    ] {
        assert_eq!(
            GEMINI_STREAM_SEMANTICS.inspect(event),
            StreamEventSemantics::default()
        );
    }
    assert!(GEMINI_STREAM_SEMANTICS.is_done_data(" [DONE] "));
    assert!(!GEMINI_STREAM_SEMANTICS.is_done_data("done"));
    assert!(!inspect(&json!({"error":null})).is_error);
    assert!(inspect(&json!({"error":{}})).is_error);
}

#[test]
fn output_estimate_uses_every_candidate_text_and_one_per_function_call() {
    let value = json!({"candidates":[{"content":{"parts":[{"text":"合成思考","thought":true},{"functionCall":{}}]}},{"content":{"parts":[{"text":"second candidate"},{"functionCall":{},"text":"both"},{"thoughtSignature":"sig"}]}}]});
    let expected = ["合成思考", "second candidate", "both"]
        .into_iter()
        .map(crate::common::tokens::count_tokens)
        .sum::<u64>()
        + 2;
    assert_eq!(
        GEMINI_STREAM_SEMANTICS.estimate_output_tokens(&value),
        expected as i32
    );
    assert!(
        !inspect(
            &json!({"candidates":[{"content":{"parts":[{"text":"","thoughtSignature":"sig"}]}}]})
        )
        .has_first_output
    );
}

#[test]
fn byte_helpers_count_complete_frames_and_ignore_partial_tail() {
    let chunk=Bytes::from_static(b": keepalive\r\n\r\ndata: {\"usageMetadata\":{}}\n\ndata: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"hello\"}]}}]}\n\ndata: {\"candidates\":[{\"finishReason\":\"STOP\"}]}\n\ndata: {\"partial\":true}");
    assert_eq!(GEMINI_STREAM_SEMANTICS.count_events(&chunk), 4);
    assert_eq!(
        GEMINI_STREAM_SEMANTICS.count_events_before_first_output(&chunk),
        2
    );
    assert!(GEMINI_STREAM_SEMANTICS.has_first_output_chunk(&chunk));
    assert!(GEMINI_STREAM_SEMANTICS.has_terminal_event_chunk(&chunk));
    assert_eq!(
        GEMINI_STREAM_SEMANTICS.estimate_output_chunk(&chunk),
        crate::common::tokens::count_tokens("hello") as i32
    );
    let multi = b"data: {\"candidates\":[\ndata: {\"finishReason\":\"STOP\"}]}\n\n";
    assert!(GEMINI_STREAM_SEMANTICS.is_terminal_event(multi));
    assert!(GEMINI_STREAM_SEMANTICS.commits_pre_output_event(multi));
    assert!(GEMINI_STREAM_SEMANTICS.is_error_event(b"data: {\"error\":{}}\n\n"));
    assert!(!GEMINI_STREAM_SEMANTICS.is_terminal_event(b"data: [DONE]\n\n"));
    assert!(
        !GEMINI_STREAM_SEMANTICS
            .is_terminal_event(b"data: {\"candidates\":[{\"finishReason\":\"STOP\"}]}\xff\n\n")
    );
}

#[test]
fn gemini_disables_keepalive_for_sse_and_array_while_claude_keeps_its_policy() {
    use std::sync::Arc;
    let body = Bytes::from_static(br#"{"contents":[{"parts":[{"text":"hello"}]}]}"#);
    for suffix in ["", "?alt=sse"] {
        let uri = format!("/gemini/cc/v1beta/models/gemini-test:streamGenerateContent{suffix}")
            .parse()
            .unwrap();
        let facts = Arc::new(
            crate::platform::gemini::request_cache::from_body_and_uri(
                &body,
                &axum::http::Method::POST,
                &uri,
            )
            .unwrap(),
        )
        .facts();
        assert!(!GEMINI_STREAM_SEMANTICS.allows_keepalive(&facts));
        assert!(!GEMINI_STREAM_SEMANTICS.allows_incomplete_eof_event());
        let encoder = GEMINI_STREAM_SEMANTICS.downstream_encoder(&facts).unwrap();
        assert_eq!(
            encoder.content_type(),
            if suffix.is_empty() {
                "application/json"
            } else {
                "text/event-stream"
            }
        );
        let claude = crate::platform::adapter(crate::platform::Platform::Claude);
        assert!(claude.stream_semantics().allows_keepalive(&facts));
        assert!(claude.stream_semantics().allows_incomplete_eof_event());
        assert!(
            claude
                .stream_semantics()
                .downstream_encoder(&facts)
                .is_none()
        );
        assert_eq!(
            claude.early_commit_protocol().keepalive_event(),
            b"event: ping\ndata: {\"type\": \"ping\"}\n\n"
        );
    }
}
