use super::*;

#[test]
fn external_error_classification_keeps_raw_body_only_in_usage_diagnostics() {
    for round in 0..5 {
        for (status, body) in [
            (
                StatusCode::BAD_REQUEST,
                format!(
                    r#"{{"error":{{"message":"prompt is too long PRIVATE_EXTERNAL_{round}_400"}}}}"#
                ),
            ),
            (
                StatusCode::TOO_MANY_REQUESTS,
                format!(r#"{{"error":"PRIVATE_EXTERNAL_{round}_429"}}"#),
            ),
            (
                StatusCode::FORBIDDEN,
                format!(r#"{{"error":"PRIVATE_EXTERNAL_{round}_403"}}"#),
            ),
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!(r#"{{"error":"PRIVATE_EXTERNAL_{round}_500"}}"#),
            ),
        ] {
            let marker = format!("PRIVATE_EXTERNAL_{round}_{}", status.as_u16());
            let err = classify_external_error(
                status,
                Bytes::from(body),
                HeaderMap::new(),
                &AccountsConfig::default(),
            );
            let (record_message, truncated) = external_error_record_message(&err);
            let route = test_route("claude-sonnet-4-6");
            let diagnostics = external_error_diagnostics(
                &route,
                &err,
                anthropic_error_type_for_external_error(&err),
                truncated,
            );
            let final_error = external_final_error_from_error(
                None,
                vec![AccountAttempt {
                    attempt: 1,
                    pool_id: 7,
                    pool_name: "pool-a".to_string(),
                    outbound_model: Some("model-a".to_string()),
                    status: Some(status.as_u16()),
                    action: "fail".to_string(),
                    duration_ms: 1,
                    error_type: Some(error_type_for_external_error(&err)),
                    error_message: Some(err.message.clone()),
                    raw_upstream_error: err.raw_upstream_error.clone(),
                }],
                &err,
                "req_01safe",
            );
            assert!(
                err.raw_upstream_error
                    .as_ref()
                    .is_some_and(|raw| raw.body.contains(&marker)),
                "classified error must keep upstream raw body for usage detail"
            );
            assert!(
                diagnostics
                    .raw_upstream_error
                    .as_ref()
                    .is_some_and(|raw| raw.body.contains(&marker)),
                "usage diagnostics must keep upstream raw body"
            );
            assert!(
                final_error
                    .attempts
                    .first()
                    .and_then(|attempt| attempt.raw_upstream_error.as_ref())
                    .is_some_and(|raw| raw.body.contains(&marker)),
                "attempt diagnostics must keep matching upstream raw body"
            );
            let public_error = final_error.public_error();
            let retained = format!("{record_message} {public_error:?}");
            assert!(
                !retained.contains(&marker),
                "system summary or downstream error retained raw marker: {retained}"
            );
        }
    }
}

#[test]
fn external_error_diagnostics_records_status_and_non_duplicate_metadata() {
    let mut route = test_route("claude-sonnet-4-6");
    route.ctx.error_id = "req_01diagnostic".to_string();
    let err = classify_external_error(
        StatusCode::TOO_MANY_REQUESTS,
        Bytes::from_static(br#"{"error":{"type":"rate_limit_error","message":"slow down"}}"#),
        HeaderMap::new(),
        &AccountsConfig::default(),
    );
    let response_error_type = anthropic_error_type_for_external_error(&err);
    let (record_message, message_truncated) = external_error_record_message(&err);
    let diagnostics =
        external_error_diagnostics(&route, &err, response_error_type, message_truncated);

    assert_eq!(record_message, err.message);
    assert_eq!(diagnostics.status_code, Some(429));
    assert_eq!(diagnostics.source.as_deref(), Some("external_account"));
    assert_eq!(diagnostics.error_id.as_deref(), Some("req_01diagnostic"));
    let metadata = diagnostics.metadata.unwrap();
    assert_eq!(metadata["responseErrorType"], "rate_limit_error");
    assert_eq!(metadata["retryable"], true);
    assert_eq!(metadata["softFailureReason"], "rate_limit");
    assert!(metadata.get("cooldownReason").is_none());
    for duplicate_key in [
        "message",
        "rawMessage",
        "attempts",
        "poolId",
        "poolName",
        "requestId",
        "errorId",
        "statusCode",
    ] {
        assert!(
            metadata.get(duplicate_key).is_none(),
            "metadata duplicated {duplicate_key}: {metadata}"
        );
    }
}

#[test]
fn external_image_size_rejection_maps_to_fixed_image_message_for_five_rounds() {
    for round in 0..5 {
        let body = Bytes::from(format!(
            r#"{{"error":{{"type":"invalid_request_error","message":"messages.{round}.content.1.image.source.base64: image exceeds 5 MB maximum: 5298668 bytes > 5242880 bytes","reason":"IMAGE_SIZE_EXCEEDED"}},"type":"error"}}"#
        ));
        let err = classify_external_error(
            StatusCode::BAD_REQUEST,
            body,
            HeaderMap::new(),
            &AccountsConfig::default(),
        );
        assert!(!err.retryable, "round {round}");
        let public_error = external_public_error_from_parts(
            StatusCode::BAD_REQUEST,
            "bad_request",
            false,
            &err.message,
            "req_01image",
        );
        assert_eq!(public_error.status_code, StatusCode::BAD_REQUEST.as_u16());
        assert_eq!(public_error.error_type, "invalid_request_error");
        assert_eq!(
            public_error.message,
            envelope::public_message_with_error_id(
                envelope::PUBLIC_IMAGE_TOO_LARGE_MESSAGE,
                "req_01image"
            )
        );
        assert!(!public_error.message.contains("5298668"));
        assert!(!public_error.message.contains("messages."));
    }
}

#[test]
fn external_non_stream_response_contamination_is_retryable_not_partial_success() {
    let polluted = "safe prefix\nuser Continue\n\nBash: hidden";
    let cases = [
        json!({"type":"text","text":polluted}),
        json!({"type":"thinking","thinking":polluted}),
        json!({"type":"thinking","thinking":polluted,"signature":"opaque-signature"}),
        json!({"type":"redacted_thinking","data":polluted}),
    ];
    for _round in 0..5 {
        for content in &cases {
            let body = Bytes::from(
                serde_json::to_vec(&json!({
                    "type": "message",
                    "content": [content.clone()],
                    "usage": {"input_tokens": 12, "output_tokens": 7},
                    "future_field": {"preserved": true}
                }))
                .unwrap(),
            );
            let projected =
                maybe_project_non_stream_usage_with_tools(body, None, ["Bash".to_string()]);
            assert!(projected.protocol_contamination);
            let wire = String::from_utf8(projected.body.to_vec()).unwrap();
            let value: serde_json::Value = serde_json::from_str(&wire).unwrap();
            let block_type = content["type"].as_str().unwrap_or_default();
            if matches!(block_type, "thinking" | "redacted_thinking")
                && (content.get("signature").is_some() || block_type == "redacted_thinking")
            {
                // Authenticated thinking is inspected for contamination but never rewritten:
                // changing its body while retaining its signature/data would corrupt the block.
                assert!(wire.contains("user Continue"));
                assert!(wire.contains("Bash: hidden"));
                assert_eq!(value["content"][0], content.clone());
            } else {
                assert!(!wire.contains("user Continue"));
                assert!(!wire.contains("Bash: hidden"));
            }
            assert_eq!(value["usage"]["input_tokens"], 12);
            assert_eq!(value["usage"]["output_tokens"], 7);
            assert_eq!(value["future_field"]["preserved"], true);
        }
    }

    let error = external_protocol_contamination_error(
        &AccountsConfig::default(),
        crate::platform::adapter(crate::platform::Platform::Claude),
    );
    assert_eq!(error.status, Some(StatusCode::OK));
    assert_eq!(error.message, RESPONSE_PROTOCOL_CONTAMINATION_DETAIL);
    assert!(error.retryable);
    assert!(error.auto_disable_reason.is_none());
    assert_eq!(
        error.cooldown.as_ref().map(|(_, reason)| reason.as_str()),
        Some("protocol_contamination")
    );
    assert!(error.protocol_error.is_none());
}

#[test]
fn account_error_classifies_channel_disabled_for_optional_auto_disable() {
    let config = AccountsConfig::default();
    let err = classify_external_error(
        StatusCode::BAD_GATEWAY,
        Bytes::from_static(br#"channel affinity has been disabled"#),
        HeaderMap::new(),
        &config,
    );

    assert!(err.retryable);
    assert_eq!(err.auto_disable_reason.as_deref(), Some("channel_disabled"));
    assert_eq!(error_type_for_external_error(&err), "channel_disabled");
    assert!(auto_disable_reason_enabled(&config, "channel_disabled"));
}

#[test]
fn account_error_classifies_database_busy_without_auto_disable() {
    let err = classify_external_error(
        StatusCode::INTERNAL_SERVER_ERROR,
        Bytes::from_static(br#"database is locked (SQLITE_BUSY)"#),
        HeaderMap::new(),
        &AccountsConfig::default(),
    );

    assert!(err.retryable);
    assert_eq!(error_type_for_external_error(&err), "database_busy");
    assert!(err.auto_disable_reason.is_none());
}

#[test]
fn account_error_classifies_model_unavailable_as_retryable() {
    let err = classify_external_error(
        StatusCode::BAD_REQUEST,
        Bytes::from_static(br#"{"error":{"code":"model_not_found"}}"#),
        HeaderMap::new(),
        &AccountsConfig::default(),
    );

    assert!(err.retryable);
    assert_eq!(error_type_for_external_error(&err), "model_unavailable");
    assert!(err.auto_disable_reason.is_none());
    assert_eq!(
        err.cooldown.as_ref().map(|(_, reason)| reason.as_str()),
        Some("model_unavailable")
    );
}

#[test]
fn account_error_classifies_model_unavailable_without_cooldown_when_disabled() {
    let config = AccountsConfig {
        model_unavailable_cooldown_mode: ModelUnavailableCooldownMode::Disabled,
        ..AccountsConfig::default()
    };
    let err = classify_external_error(
        StatusCode::BAD_REQUEST,
        Bytes::from_static(br#"{"error":{"message":"No available channel for model x"}}"#),
        HeaderMap::new(),
        &config,
    );

    assert!(err.retryable);
    assert_eq!(error_type_for_external_error(&err), "model_unavailable");
    assert!(err.cooldown.is_none());
}

#[test]
fn account_error_classifies_nested_rate_limit_body() {
    let err = classify_external_error(
        StatusCode::INTERNAL_SERVER_ERROR,
        Bytes::from_static(br#"{"error":"SERVICE_REQUEST_RATE_EXCEEDED: Too many requests"}"#),
        HeaderMap::new(),
        &AccountsConfig::default(),
    );

    assert!(err.retryable);
    assert_eq!(error_type_for_external_error(&err), "rate_limit");
    assert!(err.auto_disable_reason.is_none());
}

#[test]
fn account_error_classifies_not_found_invalid_model_as_retryable() {
    let err = classify_external_error(
        StatusCode::NOT_FOUND,
        Bytes::from_static(
            br#"{"message":"Invalid model ID. Please select a different model to continue.","reason":"INVALID_MODEL_ID"}"#,
        ),
        HeaderMap::new(),
        &AccountsConfig::default(),
    );

    assert!(err.retryable);
    assert_eq!(error_type_for_external_error(&err), "model_unavailable");
    assert!(err.auto_disable_reason.is_none());
    assert_eq!(
        err.cooldown.as_ref().map(|(_, reason)| reason.as_str()),
        Some("model_unavailable")
    );
}

#[tokio::test]
async fn account_error_response_masks_raw_error_body_with_trace_id() {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    headers.insert(
        HeaderName::from_static("anthropic-request-id"),
        HeaderValue::from_static("req_upstream"),
    );
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from_static("999"));
    let body = Bytes::from_static(
        br#"{"error":{"type":"invalid_request_error","message":"bad input"},"type":"error"}"#,
    );

    let err = classify_external_error(
        StatusCode::BAD_REQUEST,
        body.clone(),
        headers,
        &AccountsConfig::default(),
    );
    let response = external_final_error_from_error(None, Vec::new(), &err, "req_01gatewayerror")
        .into_response("req_gateway");

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        response
            .headers()
            .get(HeaderName::from_static("request-id"))
            .unwrap(),
        "req_gateway"
    );
    assert_eq!(
        response
            .headers()
            .get(HeaderName::from_static("request-id"))
            .unwrap(),
        "req_gateway"
    );
    assert!(
        response
            .headers()
            .get(HeaderName::from_static("x-error-id"))
            .and_then(|value| value.to_str().ok())
            .is_some_and(|error_id| error_id.starts_with("req_01"))
    );
    assert!(response.headers().get(header::CONTENT_LENGTH).is_none());

    let actual = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read external error body");
    let value: serde_json::Value = serde_json::from_slice(&actual).expect("json envelope");
    assert_eq!(value["error"]["type"], "invalid_request_error");
    let message = value["error"]["message"].as_str().unwrap();
    assert!(message.contains(envelope::PUBLIC_INVALID_REQUEST_MESSAGE));
    assert!(message.contains("request-id: req_01"));
    assert!(!message.contains("bad input"));
    assert!(!message.contains("invalid_request_error"));
    assert_public_message_hides_internal_routing(message);
    assert_eq!(value["request_id"], "req_gateway");
}

#[test]
fn account_error_classifies_bare_not_found_as_retryable_without_cooldown() {
    let err = classify_external_error(
        StatusCode::NOT_FOUND,
        Bytes::from_static(br#"{"message":"not found"}"#),
        HeaderMap::new(),
        &AccountsConfig::default(),
    );

    assert!(
        err.retryable,
        "裸 404 必须交给 retryStatusCodes 决定是否换号"
    );
    assert!(
        err.cooldown.is_none(),
        "裸 404 不能写冷却，避免请求自身问题误伤账号"
    );
    assert!(err.auto_disable_reason.is_none(), "裸 404 不能触发自动禁用");
    assert!(retry_pipeline::should_retry_cross_pool(
        &AccountsConfig::default(),
        &err
    ));
    assert!(!retry_pipeline::should_retry_cross_pool(
        &AccountsConfig {
            retry_status_codes: vec![StatusCode::TOO_MANY_REQUESTS.as_u16()],
            ..AccountsConfig::default()
        },
        &err
    ));
}

/// 所有账号都被上游报过载（官方 529 / 503）时，对外同样是 529 overloaded_error + 服务繁忙文案，
/// 客户端会退避重试；不能变成 502 "没有及时响应"。普通 5xx 仍是 502。
#[test]
fn upstream_overload_is_public_overloaded_error() {
    let final_error = |status: u16| AccountFinalError {
        status: StatusCode::from_u16(status).unwrap(),
        response_error_type: "api_error".to_string(),
        route_error_type: "server_error".to_string(),
        message: "external upstream server was temporarily unavailable".to_string(),
        error_id: "err_overload".to_string(),
        retryable: true,
        attempts: Vec::new(),
        pool_id: Some(1),
        pool_name: Some("a".to_string()),
    };
    for status in [529, 503] {
        let public = final_error(status).public_error();
        assert_eq!(public.status_code, 529, "upstream {status}");
        assert_eq!(public.error_type, "overloaded_error", "upstream {status}");
        assert!(
            public
                .message
                .contains(envelope::PUBLIC_ACCOUNT_UNAVAILABLE_MESSAGE),
            "upstream {status}: {}",
            public.message
        );
    }
    let public = final_error(500).public_error();
    assert_eq!(public.status_code, 502);
    assert_eq!(public.error_type, "api_error");
    assert!(
        public
            .message
            .contains(envelope::PUBLIC_TEMPORARY_FAILURE_MESSAGE)
    );
}

#[test]
fn account_error_classifies_anthropic_model_not_found_as_model_unavailable() {
    let err = classify_external_error(
        StatusCode::NOT_FOUND,
        Bytes::from_static(
            br#"{"type":"error","error":{"type":"not_found_error","message":"model: claude-not-real"}}"#,
        ),
        HeaderMap::new(),
        &AccountsConfig::default(),
    );
    assert_eq!(error_type_for_external_error(&err), "model_unavailable");
    assert_eq!(
        err.cooldown.as_ref().map(|(_, reason)| reason.as_str()),
        Some("model_unavailable")
    );
    assert!(!external_error_affects_pool_quality(&err));

    // 其它 not_found_error（资源不存在）仍是裸 404：可换号，但不计入账号质量。
    let bare = classify_external_error(
        StatusCode::NOT_FOUND,
        Bytes::from_static(
            br#"{"type":"error","error":{"type":"not_found_error","message":"file_abc not found"}}"#,
        ),
        HeaderMap::new(),
        &AccountsConfig::default(),
    );
    assert!(bare.retryable);
    assert!(bare.cooldown.is_none());
    assert!(
        !external_error_affects_pool_quality(&bare),
        "bare 404 must stay quality-neutral"
    );
}

#[test]
fn account_retry_after_header_classifies_rate_limit_as_soft_failure_hint() {
    let mut headers = HeaderMap::new();
    headers.insert(header::RETRY_AFTER, HeaderValue::from_static("4"));
    let err = classify_external_error(
        StatusCode::TOO_MANY_REQUESTS,
        Bytes::from_static(
            br#"{"error":{"type":"rate_limit_error","message":"slow down"},"type":"error"}"#,
        ),
        headers,
        &AccountsConfig::default(),
    );

    assert_eq!(
        err.cooldown,
        Some((Duration::from_secs(4), "rate_limit".to_string()))
    );

    let mut route = test_route("claude-sonnet-4-6");
    route.ctx.error_id = "req_01retryafter".to_string();
    let diagnostics = external_error_diagnostics(
        &route,
        &err,
        anthropic_error_type_for_external_error(&err),
        false,
    );
    let metadata = diagnostics.metadata.expect("rate-limit metadata");
    assert_eq!(metadata["softFailureReason"], "rate_limit");
    assert_eq!(
        metadata["softFailureWindowSecs"],
        ACCOUNT_TRANSIENT_FAILURE_WINDOW_SECS as u64
    );
    assert!(metadata.get("cooldownReason").is_none());
    assert!(metadata.get("cooldownMs").is_none());
}

#[test]
fn account_retry_after_http_date_is_bounded() {
    let retry_at = (Utc::now() + chrono::Duration::days(30)).to_rfc2822();
    let mut headers = HeaderMap::new();
    headers.insert(
        header::RETRY_AFTER,
        HeaderValue::from_str(&retry_at).expect("retry-after date header"),
    );
    let err = classify_external_error(
        StatusCode::SERVICE_UNAVAILABLE,
        Bytes::from_static(br#"{"error":{"message":"temporarily unavailable"}}"#),
        headers,
        &AccountsConfig::default(),
    );

    let (cooldown, reason) = err.cooldown.expect("server cooldown");
    assert_eq!(reason, "server_error");
    assert_eq!(cooldown, Duration::from_secs(ACCOUNT_RETRY_AFTER_MAX_SECS));
}

#[test]
fn external_public_error_masks_raw_message() {
    let public_error = external_public_error_from_parts(
        StatusCode::BAD_GATEWAY,
        "server_error",
        true,
        "provider says buy credits at https://example.invalid",
        "req_01public",
    );

    assert_eq!(public_error.status_code, StatusCode::BAD_GATEWAY.as_u16());
    assert_eq!(public_error.error_type, "api_error");
    assert!(
        public_error
            .message
            .contains(envelope::PUBLIC_TEMPORARY_FAILURE_MESSAGE)
    );
    assert!(public_error.message.contains("request-id: req_01public"));
    assert!(!public_error.message.contains("buy credits"));
}

#[test]
fn external_public_error_reports_payload_limit_without_context_window_message() {
    let public_error = external_public_error_from_parts(
        StatusCode::BAD_REQUEST,
        "bad_request",
        false,
        "external upstream rejected the request because the request payload is too large CONTENT_LENGTH_EXCEEDS_THRESHOLD",
        "req_01payload",
    );

    assert_eq!(public_error.status_code, StatusCode::BAD_REQUEST.as_u16());
    assert_eq!(public_error.error_type, "invalid_request_error");
    assert!(public_error.message.contains("content length exceeded"));
    assert!(public_error.message.contains("external upstream threshold"));
    assert!(public_error.message.contains("request-id: req_01payload"));
    assert!(!public_error.message.contains("Context window is full"));
    assert!(!public_error.message.contains("Prompt is too long"));
}

#[test]
fn external_public_error_reports_prompt_too_long_without_raw_pool_message() {
    let public_error = external_public_error_from_parts(
        StatusCode::BAD_REQUEST,
        "bad_request",
        false,
        "prompt is too long: > 1000000 maximum; pool banner buy credits",
        "req_01long",
    );

    assert_eq!(public_error.status_code, StatusCode::BAD_REQUEST.as_u16());
    assert_eq!(public_error.error_type, "invalid_request_error");
    assert!(public_error.message.contains("Context window is full"));
    assert!(public_error.message.contains("request-id: req_01long"));
    assert!(!public_error.message.contains("1000000 maximum"));
    assert!(!public_error.message.contains("buy credits"));
}

#[tokio::test]
async fn account_internal_503_outcomes_are_published_as_529_overloaded() {
    // 内部用 503 标记"账号不可用/调度被拒/等待超时"，对外一律 529 overloaded_error；
    // api_error 只留给真正的上游 5xx。
    for route_error_type in [
        "account_unavailable",
        "inference_attempt_policy",
        "account_deadline_exceeded",
        "account_capacity_full",
    ] {
        let error = AccountFinalError {
            status: StatusCode::SERVICE_UNAVAILABLE,
            response_error_type: "service_unavailable".to_string(),
            route_error_type: route_error_type.to_string(),
            message: "internal detail".to_string(),
            error_id: "err_test".to_string(),
            retryable: false,
            attempts: Vec::new(),
            pool_id: None,
            pool_name: None,
        };
        let public = error.public_error();
        assert_eq!(public.status_code, 529, "{route_error_type}");
        assert_eq!(public.error_type, "overloaded_error", "{route_error_type}");
        let response = error.into_response("req_test");
        assert_eq!(response.status().as_u16(), 529, "{route_error_type}");
    }
    let upstream = AccountFinalError {
        status: StatusCode::BAD_GATEWAY,
        response_error_type: "api_error".to_string(),
        route_error_type: "upstream_error".to_string(),
        message: "upstream failed".to_string(),
        error_id: "err_test".to_string(),
        retryable: true,
        attempts: Vec::new(),
        pool_id: None,
        pool_name: None,
    };
    assert_eq!(upstream.public_error().error_type, "api_error");
}

#[test]
fn successful_external_error_body_is_treated_as_protocol_error() {
    let body = Bytes::from_static(
        br#"{"type":"error","error":{"type":"api_error","message":"raw pool failure"}}"#,
    );

    assert!(success_response_looks_like_error_body(&body));
    let err = success_error_body_protocol_error(&body, &AccountsConfig::default());

    assert!(err.retryable);
    assert_eq!(err.status, Some(StatusCode::OK));
    assert_eq!(err.protocol_error, Some("success_error_envelope"));
    assert!(!format!("{err:?}").contains("raw pool failure"));
    assert!(err.message.contains("success status"));
}

#[test]
fn successful_external_html_response_is_protocol_error() {
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html"));
    let body = Bytes::from_static(br#"<!doctype html><html><body>admin</body></html>"#);

    assert!(success_response_looks_like_html(&headers, &body));
    let err = success_protocol_error(
        &headers,
        Some(&body),
        &AccountsConfig::default(),
        "model endpoint returned an HTML response",
    );

    assert!(err.retryable);
    assert_eq!(err.status, Some(StatusCode::OK));
    assert_eq!(
        err.auto_disable_reason.as_deref(),
        Some("misconfigured_endpoint")
    );
    assert_eq!(
        error_type_for_external_error(&err),
        "misconfigured_endpoint"
    );
}

#[tokio::test]
async fn refactor_claude_error_renderer_preserves_envelope_bytes_and_headers() {
    let renderer = crate::platform::adapter(crate::platform::Platform::Claude).error_renderer();
    for status in [
        StatusCode::BAD_REQUEST,
        StatusCode::UNAUTHORIZED,
        StatusCode::PAYMENT_REQUIRED,
        StatusCode::FORBIDDEN,
        StatusCode::NOT_FOUND,
        StatusCode::METHOD_NOT_ALLOWED,
        StatusCode::PAYLOAD_TOO_LARGE,
        StatusCode::UNSUPPORTED_MEDIA_TYPE,
        StatusCode::UNPROCESSABLE_ENTITY,
        StatusCode::REQUEST_TIMEOUT,
        StatusCode::CONFLICT,
        StatusCode::TOO_MANY_REQUESTS,
        StatusCode::BAD_GATEWAY,
        StatusCode::from_u16(529).unwrap(),
    ] {
        for request_id in ["req_01renderer", "req_中文", "invalid\nheader"] {
            for headers in [
                Vec::new(),
                vec![
                    ("x-error-id", "err_01renderer".to_string()),
                    ("x-should-retry", "true".to_string()),
                    ("request-id", "explicit-override".to_string()),
                    (
                        "anthropic-request-id",
                        "explicit-anthropic-override".to_string(),
                    ),
                    ("x-invalid", "bad\nvalue".to_string()),
                ],
            ] {
                let error_type = "api_error";
                let message = "引号\"、换行\n、反斜线\\以及普通正文";
                let public = PublicError {
                    status,
                    error_type: error_type.to_string(),
                    message: message.to_string(),
                    headers,
                };
                let legacy = crate::gateway::envelope::error_response_with_id_and_headers(
                    status,
                    error_type,
                    message,
                    request_id,
                    public.headers.iter().cloned(),
                );
                let current = renderer.render(&public, request_id);
                let label = format!("status={status} request_id={request_id:?}");
                assert_eq!(legacy.status(), current.status(), "{label}: status");
                assert_eq!(legacy.headers(), current.headers(), "{label}: headers");
                let legacy_bytes = axum::body::to_bytes(legacy.into_body(), usize::MAX)
                    .await
                    .unwrap();
                let current_bytes = axum::body::to_bytes(current.into_body(), usize::MAX)
                    .await
                    .unwrap();
                assert_eq!(legacy_bytes, current_bytes, "{label}: serialized bytes");
                let expected_value = serde_json::to_value(
                    crate::platform::claude::types::ErrorResponse::new(error_type, message)
                        .with_request_id(request_id),
                )
                .unwrap();
                assert_eq!(
                    renderer.response_value(&public, request_id),
                    expected_value,
                    "{label}: diagnostic value"
                );
            }
        }
    }
}
