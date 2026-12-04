use super::*;
use crate::platform::errors::DownstreamErrorRenderer;

fn final_error(route_type: &str, status: StatusCode) -> AccountFinalError {
    AccountFinalError {
        status,
        response_error_type: "api_error".into(),
        route_error_type: route_type.into(),
        message: "internal private detail must never appear".into(),
        error_id: "err-separate".into(),
        retryable: false,
        attempts: Vec::new(),
        pool_id: None,
        pool_name: None,
    }
}

#[test]
fn real_capacity_final_error_keeps_claude529_and_maps_gemini503_with_single_id() {
    let error = final_error("account_capacity_full", StatusCode::SERVICE_UNAVAILABLE);
    let claude = crate::platform::adapter(crate::platform::Platform::Claude).error_renderer();
    let gemini = crate::platform::gemini::errors::GeminiDownstreamErrorRenderer;
    let old = error.public_error();
    let new = error.public_error_for_renderer(claude, "req-local");
    assert_eq!(old.status_code, new.status_code);
    assert_eq!(old.error_type, new.error_type);
    assert_eq!(old.message, new.message);
    assert_eq!(new.status_code, 529);
    let prepared = error.prepared_public_error(&gemini, "req-local");
    assert_eq!(prepared.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(prepared.message.matches("error id:").count(), 1);
    assert_eq!(prepared.message.matches("request-id:").count(), 0);
    assert!(prepared.message.ends_with("(error id: req-local)"));
    assert!(!prepared.message.contains("internal private detail"));
    assert_eq!(
        prepared.headers,
        vec![("x-error-id", "req-local".to_string())]
    );
    let usage = error.public_error_for_renderer(&gemini, "req-local");
    assert_eq!(usage.status_code, 503);
    assert_eq!(usage.message, prepared.message);
    let body = gemini.response_value(&prepared, "req-local");
    assert_eq!(body["error"]["message"], usage.message);
    assert_eq!(body["error"]["code"], usage.status_code);
}

#[tokio::test]
async fn prepared_public_error_headers_and_body_share_gemini_request_id() {
    let error = final_error("account_queue_full", StatusCode::SERVICE_UNAVAILABLE);
    let renderer = crate::platform::gemini::errors::GeminiDownstreamErrorRenderer;
    let prepared = error.prepared_public_error(&renderer, "req-http");
    let response = renderer.render(&prepared, "req-http");
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    for key in ["request-id", "x-request-id", "x-error-id"] {
        assert_eq!(response.headers()[key], "req-http");
    }
    let body = axum::body::to_bytes(response.into_body(), 4096)
        .await
        .unwrap();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["error"]["status"], "UNAVAILABLE");
    assert_eq!(value["error"]["message"], prepared.message);
}

#[test]
fn default_claude_public_preparation_preserves_old_message_and_error_id() {
    let renderer = crate::platform::adapter(crate::platform::Platform::Claude).error_renderer();
    let prepared = renderer.prepare_public_error(
        PublicError {
            status: StatusCode::BAD_REQUEST,
            error_type: "invalid_request_error".into(),
            message: "Public fixed text".into(),
            headers: vec![("retry-after", "3".into())],
        },
        "err-old",
        "req-local",
    );
    assert_eq!(prepared.status, StatusCode::BAD_REQUEST);
    assert_eq!(prepared.message, "Public fixed text (request-id: err-old)");
    assert!(prepared.headers.contains(&("retry-after", "3".to_string())));
    assert!(
        prepared
            .headers
            .contains(&("x-error-id", "err-old".to_string()))
    );
    assert_eq!(renderer.stream_public_status(), StatusCode::OK);
}

#[test]
fn stream_format_is_applied_once_by_selected_renderer() {
    let claude = crate::platform::adapter(crate::platform::Platform::Claude).error_renderer();
    let gemini = crate::platform::gemini::errors::GeminiDownstreamErrorRenderer;
    for renderer in [claude, &gemini as &dyn DownstreamErrorRenderer] {
        let prepared = renderer.prepare_public_error(
            PublicError {
                status: renderer.stream_public_status(),
                error_type: "api_error".into(),
                message: "Public fixed text".into(),
                headers: Vec::new(),
            },
            "err-stream",
            "req-stream",
        );
        let value = renderer.stream_error_value(&prepared, Some("req-stream"));
        assert_eq!(value["error"]["message"], prepared.message);
    }
    let prepared = gemini.prepare_public_error(
        PublicError {
            status: StatusCode::SERVICE_UNAVAILABLE,
            error_type: "api_error".into(),
            message: "Public fixed text".into(),
            headers: Vec::new(),
        },
        "err-stream",
        "req-stream",
    );
    assert_eq!(prepared.message, "Public fixed text (error id: req-stream)");
    assert_eq!(
        gemini.stream_error_value(&prepared, Some("req-stream"))["error"]["code"],
        503
    );
}

#[test]
fn naked404_is_deferred_to_status_policy_without_retrying_resource400_or403_or404() {
    use crate::platform::errors::UpstreamErrorClassifier;
    let classifier = crate::platform::gemini::classifier::GeminiUpstreamErrorClassifier;
    let settings = crate::common::contracts::errors::ErrorClassifierConfig {
        rate_limit_cooldown_secs: 1,
        server_error_cooldown_secs: 1,
        protocol_error_cooldown_secs: 1,
        model_unavailable_cooldown_secs: 1,
        model_unavailable_cooldown_enabled: false,
    };
    let mut config = AccountsConfig {
        retry_status_codes: vec![404],
        same_pool_retry_status_codes: Vec::new(),
        ..AccountsConfig::default()
    };
    let mut failure = classifier.classify(
        StatusCode::NOT_FOUND,
        Bytes::from_static(br#"{"error":{"message":"unknown endpoint"}}"#),
        HeaderMap::new(),
        &settings,
        None,
    );
    assert!(!failure.retryable);
    assert!(classifier.retry_status_policy_applies(&failure));
    apply_retry_status_policy(&classifier, &config, &mut failure);
    assert!(failure.retryable);
    assert!(crate::dispatch::retry_pipeline::should_retry_cross_pool(
        &config, &failure
    ));
    assert!(!crate::dispatch::retry_pipeline::should_retry_same_pool(
        &config, &failure
    ));
    config.retry_status_codes.clear();
    apply_retry_status_policy(&classifier, &config, &mut failure);
    assert!(!failure.retryable);
    config.same_pool_retry_status_codes = vec![404];
    apply_retry_status_policy(&classifier, &config, &mut failure);
    assert!(failure.retryable);
    assert!(crate::dispatch::retry_pipeline::should_retry_same_pool(
        &config, &failure
    ));
    assert!(!crate::dispatch::retry_pipeline::should_retry_cross_pool(
        &config, &failure
    ));
    for status in [400, 403, 404] {
        let mut resource = classifier.classify(
            StatusCode::from_u16(status).unwrap(),
            Bytes::from_static(br#"{"error":{"message":"files/private not found"}}"#),
            HeaderMap::new(),
            &settings,
            None,
        );
        assert!(!classifier.retry_status_policy_applies(&resource));
        apply_retry_status_policy(&classifier, &config, &mut resource);
        assert!(!resource.retryable);
    }
    let claude = crate::platform::adapter(crate::platform::Platform::Claude).error_classifier();
    assert!(!claude.retry_status_policy_applies(&failure));
}
