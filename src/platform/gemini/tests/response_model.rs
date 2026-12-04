use super::*;
use serde_json::json;

const MODEL_EVENTS: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/gemini/stream/model_version_capture_and_fill/events.json"
));
const MODEL_EXPECTED: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/gemini/stream/model_version_capture_and_fill/expectation.json"
));

#[test]
fn synthetic_events_fill_every_object_and_capture_first_declared_upstream_model() {
    let mut events: Vec<Value> = serde_json::from_str(MODEL_EVENTS).unwrap();
    let expected: Value = serde_json::from_str(MODEL_EXPECTED).unwrap();
    assert_eq!(expected["provenance"]["source"], "synthetic");
    let requested = expected["return_request_model"].as_str().unwrap();
    let mut upstream = None;
    for event in &mut events {
        let mut before = event.clone();
        let (declared, changed) = GEMINI_RESPONSE_MODEL_REWRITER
            .rewrite_value(event, Some(requested))
            .unwrap();
        if upstream.is_none() {
            upstream = declared;
        }
        assert!(changed);
        assert_eq!(event["modelVersion"], requested);
        before.as_object_mut().unwrap().remove("modelVersion");
        let mut after = event.clone();
        after.as_object_mut().unwrap().remove("modelVersion");
        assert_eq!(after, before);
    }
    assert_eq!(
        upstream.as_deref(),
        expected["expected_upstream_response_model"].as_str()
    );
}

#[test]
fn observe_mode_same_model_and_non_objects_preserve_values() {
    let mut value = json!({"modelVersion":" upstream ","usageMetadata":{"promptTokenCount":5}});
    let original = value.clone();
    assert_eq!(
        GEMINI_RESPONSE_MODEL_REWRITER.rewrite_value(&mut value, None),
        Some((Some("upstream".into()), false))
    );
    assert_eq!(value, original);
    assert_eq!(
        GEMINI_RESPONSE_MODEL_REWRITER.rewrite_value(&mut value, Some("upstream")),
        Some((Some("upstream".into()), true))
    );
    assert_eq!(
        GEMINI_RESPONSE_MODEL_REWRITER.rewrite_value(&mut value, Some("upstream")),
        Some((Some("upstream".into()), false))
    );
    for mut value in [json!([]), json!(null), json!("opaque")] {
        let original = value.clone();
        assert_eq!(
            GEMINI_RESPONSE_MODEL_REWRITER.rewrite_value(&mut value, Some("request")),
            None
        );
        assert_eq!(value, original);
    }
    for value in [
        json!({"modelVersion":" "}),
        json!({"modelVersion":null}),
        json!({}),
    ] {
        assert_eq!(GEMINI_RESPONSE_MODEL_REWRITER.declared_model(&value), None);
    }
}

#[test]
fn error_objects_keep_fixed_public_shape_with_model_return_enabled() {
    let mut value = json!({"error":{"code":503,"message":"public","status":"UNAVAILABLE"}});
    let original = value.clone();
    assert_eq!(
        GEMINI_RESPONSE_MODEL_REWRITER.rewrite_value(&mut value, Some("requested")),
        None
    );
    assert_eq!(value, original);
}

#[test]
fn body_rewrite_fills_absent_model_and_preserves_bytes_when_no_change_or_invalid() {
    let body =
        Bytes::from_static(br#"{ "candidates": [], "usageMetadata": {"promptTokenCount":2} }"#);
    let rewritten = GEMINI_RESPONSE_MODEL_REWRITER.rewrite_body(body, "requested");
    let value: Value = serde_json::from_slice(&rewritten).unwrap();
    assert_eq!(value["modelVersion"], "requested");
    assert_eq!(value["usageMetadata"]["promptTokenCount"], 2);
    for body in [
        Bytes::from_static(br#"{ "modelVersion": "requested" }"#),
        Bytes::from_static(b"[]"),
        Bytes::from_static(b"not json"),
    ] {
        assert_eq!(
            GEMINI_RESPONSE_MODEL_REWRITER.rewrite_body(body.clone(), "requested"),
            body
        );
    }
}

#[test]
fn event_rewrite_preserves_comments_crlf_sentinel_and_invalid_bytes() {
    let event = b": comment\r\ndata: {\"modelVersion\":\"upstream\",\"candidates\":[]}\r\n\r\n";
    let result = GEMINI_RESPONSE_MODEL_REWRITER.rewrite_event(event, Some("requested"));
    assert_eq!(result.upstream_model.as_deref(), Some("upstream"));
    let rewritten = result.rewritten.unwrap();
    assert!(rewritten.starts_with(b": comment\r\ndata: "));
    assert!(rewritten.ends_with(b"\r\n\r\n"));
    assert!(
        GEMINI_RESPONSE_MODEL_REWRITER.event_may_declare_model(b"data: {\"candidates\":[]}\n\n")
    );
    let result = GEMINI_RESPONSE_MODEL_REWRITER
        .rewrite_event(b"data: {\"usageMetadata\":{}}\n\n", Some("requested"));
    assert!(result.rewritten.is_some());
    for event in [
        &b"data: [DONE]\n\n"[..],
        &b": keepalive\n\n"[..],
        &b"data: {}\xff\n\n"[..],
    ] {
        assert_eq!(
            GEMINI_RESPONSE_MODEL_REWRITER.rewrite_event(event, Some("requested")),
            SseModelRewrite::default()
        );
    }
}
