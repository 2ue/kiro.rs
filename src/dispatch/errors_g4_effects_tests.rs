use super::*;
use crate::platform::errors::UpstreamErrorClassifier;

fn classify(status: u16, message: &str) -> AccountError {
    crate::platform::gemini::classifier::GeminiUpstreamErrorClassifier.classify(
        StatusCode::from_u16(status).unwrap(),
        Bytes::from(serde_json::json!({"error":{"message":message}}).to_string()),
        HeaderMap::new(),
        &ErrorClassifierConfig {
            rate_limit_cooldown_secs: 1,
            server_error_cooldown_secs: 1,
            protocol_error_cooldown_secs: 1,
            model_unavailable_cooldown_secs: 1,
            model_unavailable_cooldown_enabled: true,
        },
        None,
    )
}

#[test]
fn client_failure_normalization_is_exact_and_keeps_raw_status_and_body_separate() {
    let classifier = crate::platform::gemini::classifier::GeminiUpstreamErrorClassifier;
    let claude = crate::platform::adapter(crate::platform::Platform::Claude).error_classifier();
    for (status, message) in [
        (400, "files/project-private"),
        (403, "files/project-private"),
        (404, "cachedContents/project-private"),
        (400, "invalid schema"),
        (
            400,
            "input token count exceeds the maximum number of tokens",
        ),
    ] {
        let failure = classify(status, message);
        assert!(classifier.is_client_request_error(&failure));
        assert_eq!(
            normalized_final_error_status(&classifier, &failure),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(failure.status.unwrap().as_u16(), status);
        assert_eq!(
            failure.raw_upstream_error.as_ref().unwrap().status_code,
            Some(status)
        );
        assert_eq!(
            normalized_final_error_status(claude, &failure).as_u16(),
            status
        );
    }
    for (status, message) in [
        (403, "suspended"),
        (403, "permission denied"),
        (400, "api key not valid"),
        (404, "models/unavailable not found"),
        (429, "busy"),
        (503, "unavailable"),
    ] {
        let failure = classify(status, message);
        assert!(!classifier.is_client_request_error(&failure));
        assert_eq!(
            normalized_final_error_status(&classifier, &failure).as_u16(),
            status
        );
    }
}

#[test]
fn resource403_normalized_final_public_error_is400_fixed_and_single_numbered() {
    let classifier = crate::platform::gemini::classifier::GeminiUpstreamErrorClassifier;
    let failure = classify(403, "files/private-project leaked");
    let error = AccountFinalError {
        status: normalized_final_error_status(&classifier, &failure),
        response_error_type: "api_error".into(),
        route_error_type: classifier.route_error_type(&failure),
        message: failure.message,
        error_id: "err-internal".into(),
        retryable: failure.retryable,
        attempts: Vec::new(),
        pool_id: None,
        pool_name: None,
    };
    let renderer = crate::platform::gemini::errors::GeminiDownstreamErrorRenderer;
    let public = error.public_error_for_renderer(&renderer, "req-resource");
    assert_eq!(public.status_code, 400);
    assert!(
        public
            .message
            .starts_with(envelope::PUBLIC_INVALID_REQUEST_MESSAGE)
    );
    assert!(public.message.ends_with("(error id: req-resource)"));
    assert!(!public.message.contains("private-project"));
    assert!(!public.message.contains("files/"));
}
