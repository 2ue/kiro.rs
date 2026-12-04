use super::*;
use crate::platform::errors::UpstreamErrorClassifier;

fn success_failure(value: serde_json::Value, config: &AccountsConfig) -> AccountError {
    let classifier = crate::platform::gemini::classifier::GeminiUpstreamErrorClassifier;
    classify_success_error_with_classifier(
        &classifier,
        StatusCode::OK,
        &Bytes::from(value.to_string()),
        &HeaderMap::new(),
        config,
    )
    .unwrap()
}

#[test]
fn success429_envelope_preserves_transport200_raw_and_uses_semantic_rate_limit_retryinfo() {
    let config = AccountsConfig::default();
    let classifier = crate::platform::gemini::classifier::GeminiUpstreamErrorClassifier;
    let body = Bytes::from_static(br#"{"error":{"code":429,"status":"RESOURCE_EXHAUSTED","message":"private limit","details":[{"@type":"google.rpc.RetryInfo","retryDelay":"250ms"}]}}"#);
    let mut headers = HeaderMap::new();
    headers.insert(header::RETRY_AFTER, "7".parse().unwrap());
    headers.insert(header::CONTENT_TYPE, "application/json".parse().unwrap());
    let failure = classify_success_error_with_classifier(
        &classifier,
        StatusCode::OK,
        &body,
        &headers,
        &config,
    )
    .unwrap();
    assert_eq!(failure.status, Some(StatusCode::TOO_MANY_REQUESTS));
    assert_eq!(classifier.route_error_type(&failure), "rate_limit");
    assert!(failure.retryable);
    assert_eq!(
        failure.cooldown,
        Some((Duration::from_millis(250), "rate_limit".into()))
    );
    assert!(failure.auto_disable_reason.is_none());
    assert!(failure.protocol_error.is_none());
    assert!(!failure.message.contains("private limit"));
    let raw = failure.raw_upstream_error.unwrap();
    assert_eq!(raw.status_code, Some(200));
    assert_eq!(raw.content_type.as_deref(), Some("application/json"));
    assert!(raw.body.contains("private limit"));
}

#[test]
fn success400_parameter_error_is_client_failure_without_account_side_effects() {
    let classifier = crate::platform::gemini::classifier::GeminiUpstreamErrorClassifier;
    let failure = success_failure(
        serde_json::json!({"error":{"code":400,"status":"INVALID_ARGUMENT","message":"bad private schema"}}),
        &AccountsConfig::default(),
    );
    assert_eq!(failure.status, Some(StatusCode::BAD_REQUEST));
    assert_eq!(classifier.route_error_type(&failure), "bad_request");
    assert!(classifier.is_client_request_error(&failure));
    assert!(!failure.retryable);
    assert!(failure.cooldown.is_none());
    assert!(failure.auto_disable_reason.is_none());
    assert!(failure.protocol_error.is_none());
    assert_eq!(
        normalized_final_error_status(&classifier, &failure),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(failure.raw_upstream_error.unwrap().status_code, Some(200));
}

#[test]
fn success_envelope_runs_same_auth_resource_and_server_rule_order() {
    let classifier = crate::platform::gemini::classifier::GeminiUpstreamErrorClassifier;
    for (code, message, category, disable, retryable) in [
        (
            400,
            "API key not valid",
            "auth_error",
            Some("auth_error"),
            true,
        ),
        (
            403,
            "suspended",
            "security_lock",
            Some("security_lock"),
            true,
        ),
        (403, "files/private suspended", "bad_request", None, false),
        (503, "temporary", "server_error", None, true),
    ] {
        let failure = success_failure(
            serde_json::json!({"error":{"code":code,"message":message}}),
            &AccountsConfig::default(),
        );
        assert_eq!(classifier.route_error_type(&failure), category);
        assert_eq!(failure.auto_disable_reason.as_deref(), disable);
        assert_eq!(failure.retryable, retryable);
        assert!(failure.protocol_error.is_none());
        assert_eq!(failure.raw_upstream_error.unwrap().status_code, Some(200));
    }
}

#[test]
fn success404_semantic_status_uses_real_same_and_cross_pool_retry_policy() {
    let mut config = AccountsConfig {
        retry_status_codes: vec![404],
        same_pool_retry_status_codes: Vec::new(),
        ..AccountsConfig::default()
    };
    let body = serde_json::json!({"error":{"code":404,"message":"unknown endpoint"}});
    let failure = success_failure(body.clone(), &config);
    assert!(failure.retryable);
    assert!(crate::dispatch::retry_pipeline::should_retry_cross_pool(
        &config, &failure
    ));
    assert!(!crate::dispatch::retry_pipeline::should_retry_same_pool(
        &config, &failure
    ));
    config.retry_status_codes.clear();
    config.same_pool_retry_status_codes = vec![404];
    let failure = success_failure(body.clone(), &config);
    assert!(failure.retryable);
    assert!(!crate::dispatch::retry_pipeline::should_retry_cross_pool(
        &config, &failure
    ));
    assert!(crate::dispatch::retry_pipeline::should_retry_same_pool(
        &config, &failure
    ));
    config.same_pool_retry_status_codes.clear();
    assert!(!success_failure(body, &config).retryable);
    config.retry_status_codes = vec![400, 403, 404];
    config.same_pool_retry_status_codes = vec![400, 403, 404];
    for code in [400, 403, 404] {
        let failure = success_failure(
            serde_json::json!({"error":{"code":code,"message":"files/private"}}),
            &config,
        );
        assert!(!failure.retryable);
        assert!(!crate::dispatch::retry_pipeline::should_retry_cross_pool(
            &config, &failure
        ));
        assert!(!crate::dispatch::retry_pipeline::should_retry_same_pool(
            &config, &failure
        ));
    }
}

#[test]
fn claude_default_none_preserves_original_success_error_protocol_failure() {
    let classifier = crate::platform::adapter(crate::platform::Platform::Claude).error_classifier();
    let body = Bytes::from_static(br#"{"error":{"code":429,"message":"busy"}}"#);
    let config = AccountsConfig::default();
    let actual = classify_success_error_with_classifier(
        classifier,
        StatusCode::OK,
        &body,
        &HeaderMap::new(),
        &config,
    )
    .unwrap_or_else(|| success_error_body_protocol_error(&body, &config));
    let expected = success_error_body_protocol_error(&body, &config);
    assert_eq!(actual.status, expected.status);
    assert_eq!(actual.message, expected.message);
    assert_eq!(actual.retryable, expected.retryable);
    assert_eq!(actual.cooldown, expected.cooldown);
    assert_eq!(actual.protocol_error, Some("success_error_envelope"));
    assert!(actual.raw_upstream_error.is_none());
}

#[test]
fn success_hook_only_handles_top_level_error_object_on_success_transport() {
    let classifier = crate::platform::gemini::classifier::GeminiUpstreamErrorClassifier;
    let config = AccountsConfig::default();
    for body in [
        b"{bad".as_slice(),
        br#"{"candidates":[]}"#,
        br#"{"error":"not object"}"#,
    ] {
        assert!(
            classify_success_error_with_classifier(
                &classifier,
                StatusCode::OK,
                &Bytes::copy_from_slice(body),
                &HeaderMap::new(),
                &config
            )
            .is_none()
        );
    }
    assert!(
        classify_success_error_with_classifier(
            &classifier,
            StatusCode::BAD_REQUEST,
            &Bytes::from_static(br#"{"error":{"code":429}}"#),
            &HeaderMap::new(),
            &config
        )
        .is_none()
    );
    for status in [
        StatusCode::OK,
        StatusCode::ACCEPTED,
        StatusCode::PARTIAL_CONTENT,
    ] {
        let failure = classify_success_error_with_classifier(
            &classifier,
            status,
            &Bytes::from_static(br#"{"error":{"code":400,"message":"bad input"}}"#),
            &HeaderMap::new(),
            &config,
        )
        .unwrap();
        assert_eq!(failure.status, Some(StatusCode::BAD_REQUEST));
        assert_eq!(
            failure.raw_upstream_error.unwrap().status_code,
            Some(status.as_u16())
        );
    }
}
