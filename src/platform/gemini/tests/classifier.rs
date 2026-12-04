use std::time::Duration;

use axum::http::{HeaderMap, StatusCode, header};
use bytes::Bytes;
use serde_json::{Value, json};

use crate::common::contracts::errors::ErrorClassifierConfig;
use crate::platform::errors::UpstreamErrorClassifier;
use crate::platform::gemini::classifier::{GeminiUpstreamErrorClassifier, parse_retry_delay};

fn config() -> ErrorClassifierConfig {
    ErrorClassifierConfig {
        rate_limit_cooldown_secs: 17,
        server_error_cooldown_secs: 19,
        protocol_error_cooldown_secs: 23,
        model_unavailable_cooldown_secs: 29,
        model_unavailable_cooldown_enabled: true,
    }
}

fn classify(status: u16, value: Value) -> crate::common::contracts::errors::UpstreamFailure {
    GeminiUpstreamErrorClassifier.classify(
        StatusCode::from_u16(status).unwrap(),
        Bytes::from(value.to_string()),
        HeaderMap::new(),
        &config(),
        None,
    )
}

#[test]
fn twelve_rows_match_in_order_with_exact_scheduler_reasons() {
    for (status, body, category, retryable, disable, delay) in [
        (
            400,
            json!({"error":{"message":"cachedContents/foreign api key not valid","status":"INVALID_ARGUMENT"}}),
            "bad_request",
            false,
            None,
            None,
        ),
        (
            403,
            json!({"error":{"message":"files/foreign leaked credential"}}),
            "bad_request",
            false,
            None,
            None,
        ),
        (
            400,
            json!({"error":{"message":"hidden","details":[{"@type":"type.googleapis.com/google.rpc.ErrorInfo","reason":"API_KEY_INVALID"}]}}),
            "auth_error",
            true,
            Some("auth_error"),
            None,
        ),
        (
            400,
            json!({"error":{"message":"API key not valid"}}),
            "auth_error",
            true,
            Some("auth_error"),
            None,
        ),
        (
            403,
            json!({"error":{"message":"key was leaked"}}),
            "security_lock",
            true,
            Some("security_lock"),
            None,
        ),
        (
            403,
            json!({"error":{"message":"permission missing","status":"RESOURCE_EXHAUSTED"}}),
            "auth_error",
            true,
            Some("auth_error"),
            None,
        ),
        (
            402,
            json!({"error":{"message":"payment required"}}),
            "quota_exhausted",
            true,
            Some("quota_exhausted"),
            None,
        ),
        (
            429,
            json!({"error":{"message":"insufficient billing credit","status":"RESOURCE_EXHAUSTED"}}),
            "quota_exhausted",
            true,
            Some("quota_exhausted"),
            None,
        ),
        (
            429,
            json!({"error":{"message":"temporarily limited","status":"RESOURCE_EXHAUSTED"}}),
            "rate_limit",
            true,
            None,
            Some((17, "rate_limit")),
        ),
        (
            400,
            json!({"error":{"message":"temporarily limited","status":"RESOURCE_EXHAUSTED"}}),
            "rate_limit",
            true,
            None,
            Some((17, "rate_limit")),
        ),
        (
            400,
            json!({"error":{"message":"not enabled","status":"FAILED_PRECONDITION"}}),
            "channel_disabled",
            true,
            Some("channel_disabled"),
            None,
        ),
        (
            404,
            json!({"error":{"message":"models/gemini-test is not supported"}}),
            "model_unavailable",
            true,
            None,
            Some((29, "model_unavailable")),
        ),
        (
            400,
            json!({"error":{"message":"input token count exceeds the maximum number of tokens"}}),
            "bad_request",
            false,
            None,
            None,
        ),
        (
            400,
            json!({"error":{"message":"bad contents"}}),
            "bad_request",
            false,
            None,
            None,
        ),
        (
            500,
            json!({"error":{"message":"server unavailable"}}),
            "server_error",
            true,
            None,
            Some((19, "server_error")),
        ),
        (
            404,
            json!({"error":{"message":"unknown endpoint"}}),
            "upstream_error",
            false,
            None,
            None,
        ),
        (
            401,
            json!({"error":{"message":"not classified by Google table"}}),
            "upstream_error",
            false,
            None,
            None,
        ),
        (
            502,
            json!({"error":{"message":"not a listed server code"}}),
            "upstream_error",
            false,
            None,
            None,
        ),
    ] {
        let failure = classify(status, body);
        assert_eq!(
            GeminiUpstreamErrorClassifier.route_error_type(&failure),
            category
        );
        assert_eq!(failure.status.unwrap().as_u16(), status);
        assert_eq!(failure.retryable, retryable);
        assert_eq!(failure.auto_disable_reason.as_deref(), disable);
        assert_eq!(
            failure
                .cooldown
                .as_ref()
                .map(|(duration, reason)| (duration.as_secs(), reason.as_str())),
            delay
        );
        assert!(failure.protocol_error.is_none());
    }
}

#[test]
fn listed_server_codes_and_security_words_are_exact() {
    for status in [500, 503, 504, 499, 408] {
        let failure = classify(status, json!({"error":{"message":"temporary"}}));
        assert_eq!(
            GeminiUpstreamErrorClassifier.route_error_type(&failure),
            "server_error"
        );
        assert!(failure.retryable);
    }
    for message in ["leaked", "denied access", "suspended"] {
        let failure = classify(403, json!({"error":{"message":message}}));
        assert_eq!(
            failure.auto_disable_reason.as_deref(),
            Some("security_lock")
        );
    }
    for message in ["quota", "credit", "billing"] {
        let failure = classify(
            400,
            json!({"error":{"message":message,"status":"INVALID_ARGUMENT"}}),
        );
        assert_eq!(
            GeminiUpstreamErrorClassifier.route_error_type(&failure),
            "bad_request"
        );
    }
}

#[test]
fn retry_delay_supports_units_fraction_and_bounded_values_without_float() {
    for (text, millis) in [
        ("2.500s", 2500),
        ("250ms", 250),
        ("0.5ms", 1),
        ("0s", 1),
        ("0.000001s", 1),
        ("1.234567890123s", 1234),
    ] {
        assert_eq!(parse_retry_delay(text).unwrap().as_millis(), millis);
    }
    for text in [
        "", "1", "-1s", "+1s", "NaNs", "infs", ".5s", "1.s", "1e3s", "1.2.3s", "1MS",
    ] {
        assert!(parse_retry_delay(text).is_none(), "{text}");
    }
    assert_eq!(
        parse_retry_delay("999999999999999999999999999999999s"),
        Some(Duration::from_secs(604800))
    );
    assert!(parse_retry_delay(&format!("{}s", "9".repeat(129))).is_none());
}

#[test]
fn cooldown_priority_is_retry_info_then_passed_hint_then_header_then_config() {
    let mut headers = HeaderMap::new();
    headers.insert(header::RETRY_AFTER, "4.25".parse().unwrap());
    let body = |details| {
        Bytes::from(json!({"error":{"code":429,"status":"RESOURCE_EXHAUSTED","message":"limit","details":details}}).to_string())
    };
    let run = |details, passed| {
        GeminiUpstreamErrorClassifier
            .classify(
                StatusCode::TOO_MANY_REQUESTS,
                body(details),
                headers.clone(),
                &config(),
                passed,
            )
            .cooldown
            .unwrap()
            .0
    };
    let detail = json!([{"@type":"type.googleapis.com/google.rpc.RetryInfo","retryDelay":"2.5s"}]);
    assert_eq!(
        run(detail, Some(Duration::from_secs(3))),
        Duration::from_millis(2500)
    );
    assert_eq!(
        run(json!([]), Some(Duration::from_secs(3))),
        Duration::from_secs(3)
    );
    assert_eq!(run(json!([]), None), Duration::from_millis(4250));
    assert_eq!(
        run(json!([{"@type":"other.RetryInfo","retryDelay":"1s"}]), None),
        Duration::from_millis(4250)
    );
    assert_eq!(
        run(
            json!([{"@type":"google.rpc.RetryInfo","retryDelay":"bad"},{"@type":"google.rpc.RetryInfo","retryDelay":"250ms"}]),
            None
        ),
        Duration::from_millis(250)
    );
    let failure = GeminiUpstreamErrorClassifier.classify(
        StatusCode::TOO_MANY_REQUESTS,
        body(json!([])),
        HeaderMap::new(),
        &config(),
        None,
    );
    assert_eq!(failure.cooldown.unwrap().0, Duration::from_secs(17));
}

#[test]
fn retry_headers_and_passed_duration_are_bounded() {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::RETRY_AFTER,
        "Wed, 21 Oct 2015 07:28:00 GMT".parse().unwrap(),
    );
    let body = Bytes::from_static(br#"{"error":{"message":"limit"}}"#);
    let failure = GeminiUpstreamErrorClassifier.classify(
        StatusCode::TOO_MANY_REQUESTS,
        body.clone(),
        headers,
        &config(),
        None,
    );
    assert_eq!(failure.cooldown.unwrap().0, Duration::from_millis(1));
    let failure = GeminiUpstreamErrorClassifier.classify(
        StatusCode::TOO_MANY_REQUESTS,
        body,
        HeaderMap::new(),
        &config(),
        Some(Duration::MAX),
    );
    assert_eq!(failure.cooldown.unwrap().0, Duration::from_secs(604800));
}

#[test]
fn model_cooldown_disabled_preserves_classification_and_route_retry_signal() {
    let mut settings = config();
    settings.model_unavailable_cooldown_enabled = false;
    let failure = GeminiUpstreamErrorClassifier.classify(
        StatusCode::NOT_FOUND,
        Bytes::from_static(br#"{"error":{"message":"models/private-model not found"}}"#),
        HeaderMap::new(),
        &settings,
        None,
    );
    assert!(failure.retryable);
    assert!(failure.cooldown.is_none());
    assert_eq!(failure.message, "external upstream model is unavailable");
    assert_eq!(
        GeminiUpstreamErrorClassifier.route_error_type(&failure),
        "model_unavailable"
    );
    assert!(GeminiUpstreamErrorClassifier.model_unavailable(&failure.message));
    assert!(GeminiUpstreamErrorClassifier.invalid_model(&failure.message));
}

#[test]
fn raw_error_is_bounded_value_only_and_never_becomes_safe_message() {
    let secret = "synthetic-private-detail-never-public";
    let failure = classify(
        400,
        json!({"error":{"message":secret},"echo":"x".repeat(10000)}),
    );
    assert!(!failure.message.contains(secret));
    let raw = failure.raw_upstream_error.unwrap();
    assert!(raw.body.contains(secret));
    assert!(!raw.body.contains("echo"));
    assert!(raw.body.len() < 2200);
}

#[test]
fn malformed_json_falls_back_to_status_and_lowercase_raw_text() {
    for (status, body, kind) in [
        (400, "API KEY NOT VALID", "auth_error"),
        (403, "CACHEDCONTENTS/foreign leaked", "bad_request"),
        (404, "models/hidden NOT FOUND", "model_unavailable"),
        (404, "opaque not found", "upstream_error"),
    ] {
        let failure = GeminiUpstreamErrorClassifier.classify(
            StatusCode::from_u16(status).unwrap(),
            Bytes::from(body),
            HeaderMap::new(),
            &config(),
            None,
        );
        assert_eq!(
            GeminiUpstreamErrorClassifier.route_error_type(&failure),
            kind
        );
    }
}

#[test]
fn semantic_code_only_overrides_success_transport_and_typed_details_cannot_spoof() {
    let failure = classify(
        200,
        json!({"error":{"code":429,"status":"RESOURCE_EXHAUSTED","message":"busy"}}),
    );
    assert_eq!(failure.status, Some(StatusCode::TOO_MANY_REQUESTS));
    assert_eq!(
        GeminiUpstreamErrorClassifier.route_error_type(&failure),
        "rate_limit"
    );
    let failure = classify(
        403,
        json!({"error":{"code":400,"status":"INVALID_ARGUMENT","message":"denied"}}),
    );
    assert_eq!(failure.status, Some(StatusCode::FORBIDDEN));
    assert_eq!(failure.auto_disable_reason.as_deref(), Some("auth_error"));
    let failure = classify(
        400,
        json!({"error":{"message":"ordinary bad input","details":[{"@type":"custom.ErrorInfo","reason":"API_KEY_INVALID"}]}}),
    );
    assert_eq!(
        GeminiUpstreamErrorClassifier.route_error_type(&failure),
        "bad_request"
    );
}

#[test]
fn body_and_stream_detection_use_top_level_error_objects_including_escaped_keys() {
    let classifier = GeminiUpstreamErrorClassifier;
    assert!(classifier.success_body_is_error(br#"{"\u0065rror":{"message":"hidden"}}"#));
    assert!(!classifier.success_body_is_error(br#"{"error":"text","candidates":[]}"#));
    assert!(!classifier.success_body_is_error(br#"{"candidates":[{"error":{}}]}"#));
    assert!(classifier.event_may_be_error(br#"data: {"\u0065rror":{}}"#));
    assert!(classifier.stream_payload_is_error(false, &json!({"error":{}})));
    assert!(classifier.stream_payload_is_error(true, &json!({})));
    assert!(!classifier.stream_payload_is_error(false, &json!({"parts":[{"text":"error"}]})));
}
