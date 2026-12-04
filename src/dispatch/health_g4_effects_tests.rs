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
fn gemini_bad_requests_do_not_record_quality_or_emit_any_account_health_signal() {
    let classifier = crate::platform::gemini::classifier::GeminiUpstreamErrorClassifier;
    for (status, message) in [
        (400, "files/project"),
        (403, "files/project leaked"),
        (404, "cachedContents/project"),
        (400, "invalid schema"),
        (
            400,
            "input token count exceeds the maximum number of tokens",
        ),
    ] {
        let failure = classify(status, message);
        assert_eq!(classifier.route_error_type(&failure), "bad_request");
        assert!(!external_error_affects_pool_quality_with_classifier(
            &classifier,
            &failure
        ));
        assert!(!failure.retryable);
        assert!(failure.cooldown.is_none());
        assert!(failure.auto_disable_reason.is_none());
        assert!(failure.protocol_error.is_none());
    }
}

#[test]
fn authentication_security_and_server_failures_keep_account_health_policy() {
    let classifier = crate::platform::gemini::classifier::GeminiUpstreamErrorClassifier;
    let claude = crate::platform::adapter(crate::platform::Platform::Claude).error_classifier();
    for (status, message) in [
        (403, "suspended"),
        (403, "permission denied"),
        (400, "api key not valid"),
        (429, "busy"),
        (503, "temporary"),
    ] {
        let failure = classify(status, message);
        assert!(external_error_affects_pool_quality_with_classifier(
            &classifier,
            &failure
        ));
        assert!(failure.retryable);
    }
    let bad = classify(400, "invalid schema");
    assert!(!claude.is_client_request_error(&bad));
    assert!(external_error_affects_pool_quality_with_classifier(
        claude, &bad
    ));
}
