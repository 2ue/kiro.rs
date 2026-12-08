use super::*;

async fn assert_external_bounded_body_recovery(
    client: &reqwest::Client,
    status: StatusCode,
    max_bytes: usize,
    round: usize,
    stage: &str,
) {
    let (url, server) =
        spawn_test_raw_http_response(status, TestRawHttpBody::Fixed(b"ok".to_vec())).await;
    let response = client.get(url).send().await.unwrap();
    let body = response_bytes_with_limit_and_body_timeout(response, 2, max_bytes)
        .await
        .unwrap();
    assert_eq!(body.as_ref(), b"ok", "{stage} recovery round {round}");
    server.await.unwrap();
}

fn test_account_outbound_body(route: &DispatchRequest, pool: &Account) -> Bytes {
    account_outbound_body(route, pool).expect("build external outbound body")
}

#[test]
fn anthropic_body_sanitize_removes_context_management_without_beta() {
    let body = Bytes::from_static(
        br#"{"model":"claude","context_management":{"edits":[{"type":"clear_tool_uses_20250919"}]},"messages":[]}"#,
    );
    let headers = HeaderMap::new();

    let sanitized = sanitize_anthropic_body_for_beta_header(&body, &headers);
    let value: serde_json::Value = serde_json::from_slice(&sanitized).expect("json");
    assert!(value.get("context_management").is_none());

    let mut beta_headers = HeaderMap::new();
    beta_headers.insert(
        HeaderName::from_static("anthropic-beta"),
        HeaderValue::from_static("context-management-2025-06-27"),
    );
    let preserved = sanitize_anthropic_body_for_beta_header(&body, &beta_headers);
    let value: serde_json::Value = serde_json::from_slice(&preserved).expect("json");
    assert!(value.get("context_management").is_some());
}

#[test]
fn anthropic_passthrough_profile_uses_allowlist_and_beta_query() {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::USER_AGENT,
        HeaderValue::from_static("claude-cli/2.1.200"),
    );
    headers.insert(
        HeaderName::from_static("x-stainless-runtime"),
        HeaderValue::from_static("node"),
    );
    headers.insert(
        HeaderName::from_static("x-client-request-id"),
        HeaderValue::from_static("req-client"),
    );
    headers.insert(
        HeaderName::from_static("x-custom-not-allowed"),
        HeaderValue::from_static("drop"),
    );
    headers.insert(header::COOKIE, HeaderValue::from_static("sid=drop"));
    let mut pool = test_pool("https://pool.example.com/v1", true);
    pool.header_profile = AccountHeaderProfile::AnthropicPassthrough;
    pool.auth_type = AccountAuthType::XApiKey;

    let forwarded = forward_headers(&headers, &pool, false).expect("headers");

    assert_eq!(
        forwarded
            .get(header::USER_AGENT)
            .and_then(|value| value.to_str().ok()),
        Some("claude-cli/2.1.200")
    );
    assert_eq!(
        forwarded
            .get(HeaderName::from_static("x-stainless-runtime"))
            .and_then(|value| value.to_str().ok()),
        Some("node")
    );
    assert_eq!(
        forwarded
            .get(HeaderName::from_static("x-client-request-id"))
            .and_then(|value| value.to_str().ok()),
        Some("req-client")
    );
    assert!(
        forwarded
            .get(HeaderName::from_static("x-custom-not-allowed"))
            .is_none()
    );
    assert!(forwarded.get(header::COOKIE).is_none());
    assert_eq!(
        forwarded
            .get(HeaderName::from_static("x-api-key"))
            .and_then(|value| value.to_str().ok()),
        Some("sk-test")
    );

    let config = AccountsConfig::default();
    let url = account_url(&pool, "/claude/cc/v1/messages", &config).expect("url");
    assert_eq!(
        url.as_str(),
        "https://pool.example.com/v1/messages?beta=true"
    );
}

#[test]
fn claude_code_mimic_profile_forces_cli_headers_and_request_id() {
    let mut pool = test_pool("https://example.com/v1", true);
    pool.header_profile = AccountHeaderProfile::ClaudeCodeMimic;
    let headers = HeaderMap::new();

    let forwarded = forward_headers(&headers, &pool, true).expect("headers");

    assert_eq!(
        forwarded
            .get(header::USER_AGENT)
            .and_then(|value| value.to_str().ok()),
        Some("claude-cli/2.1.161 (external, cli)")
    );
    assert_eq!(
        forwarded
            .get(HeaderName::from_static("x-stainless-runtime-version"))
            .and_then(|value| value.to_str().ok()),
        Some("v24.3.0")
    );
    assert_eq!(
        forwarded
            .get(HeaderName::from_static("x-stainless-helper-method"))
            .and_then(|value| value.to_str().ok()),
        Some("stream")
    );
    assert!(
        forwarded
            .get(HeaderName::from_static("x-client-request-id"))
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| uuid::Uuid::parse_str(value).is_ok())
    );
    assert_eq!(
        forwarded
            .get(HeaderName::from_static("anthropic-beta"))
            .and_then(|value| value.to_str().ok()),
        Some(CLAUDE_CODE_MIMIC_BETA_HEADER)
    );
}

#[test]
fn external_non_stream_clean_response_remains_byte_identical() {
    for _round in 0..5 {
        let body = Bytes::from_static(
            br#"{"type":"message","content":[{"type":"thinking","thinking":"ordinary reasoning","signature":"opaque-signature"},{"type":"text","text":"visible answer"}],"usage":{"input_tokens":12,"output_tokens":7},"future_field":{"preserved":true}}"#,
        );
        let projected =
            maybe_project_non_stream_usage_with_tools(body.clone(), None, ["Bash".to_string()]);
        assert!(!projected.protocol_contamination);
        assert_eq!(projected.body, body);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_client_decodes_gzip_non_stream_usage_before_projection() {
    let raw_body = br#"{"type":"message","role":"assistant","content":[{"type":"text","text":"ok"}],"usage":{"input_tokens":20,"output_tokens":7,"cache_creation_input_tokens":0,"cache_read_input_tokens":0}}"#;
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    std::io::Write::write_all(&mut encoder, raw_body).expect("write gzip body");
    let gzipped = encoder.finish().expect("finish gzip body");
    let (url, server) =
        spawn_test_raw_http_response(StatusCode::OK, TestRawHttpBody::GzipJson(gzipped)).await;

    let client = reqwest::Client::builder()
        .build()
        .expect("build account client");
    let response = client.get(url).send().await.expect("send request");
    assert!(response.headers().get(header::CONTENT_ENCODING).is_none());
    let body = response_bytes_with_limit_and_body_timeout(
        response,
        2,
        ACCOUNT_NON_STREAM_RESPONSE_MAX_BYTES,
    )
    .await
    .expect("read decoded body");
    server.await.unwrap();

    assert_eq!(body.as_ref(), raw_body);
    let projected = maybe_project_non_stream_usage(body, None);
    assert_eq!(
        projected.usage_capture.raw.map(|usage| usage.output_tokens),
        Some(7)
    );
    assert_eq!(
        projected
            .usage_capture
            .reported
            .map(|usage| usage.output_tokens),
        Some(7)
    );
    assert!(!projected.usage_capture.usage_estimated);
}

#[test]
fn account_default_model_mapping_preserves_caller_claude_code_model() {
    let mut route = test_route("claude-opus-4-8");
    route.resolution.upstream_model = Some("claude-opus-4.8".to_string());
    route.resolution.source = Some("alias".to_string());
    route.raw_body = Bytes::from_static(
        br#"{"model":"claude-opus-4-8","max_tokens":8,"messages":[{"role":"user","content":"hello"}],"stream":true}"#,
    );
    route.effective_raw_body = route.raw_body.clone();

    let pool = test_pool("https://example.com/v1", true);
    assert_eq!(
        pool.model_mapping_mode,
        ModelMappingMode::PassthroughMapping
    );

    let prepared = account_prepare_request(&route, &pool).unwrap();
    let value: serde_json::Value =
        serde_json::from_slice(&prepared.body).expect("parse outbound body");

    assert_eq!(value["model"], "claude-opus-4-8");
    assert_eq!(prepared.outbound_model.as_deref(), Some("claude-opus-4-8"));
    assert_eq!(
        route.resolution.upstream_model.as_deref(),
        Some("claude-opus-4.8")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_dispatch_preserves_caller_model_when_upstream_model_is_pool_dot() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let fake =
        ExternalMessagesFakeServer::start(StatusCode::OK, fake_external_success_body("model-ok"))
            .await;
    let mut pool_request = create_pool_request("external-model-body-preserve", 1, true);
    pool_request.base_url = fake.base_url.clone();
    pool_request.supported_models = vec!["claude-opus-4-8".to_string()];
    postgres.create_account(pool_request).await.unwrap();
    let config = AccountsConfig {
        enabled: true,
        global_max_concurrent_requests: 4,
        retry_max_attempts: 0,
        ..AccountsConfig::default()
    };
    let mut route = test_route("claude-opus-4-8");
    route.resolution.upstream_model = Some("claude-opus-4.8".to_string());
    route.resolution.source = Some("alias".to_string());

    let response = match manager.forward_with_failover_result(config, route).await {
        AccountForwardOutcome::Response(response) => response,
        AccountForwardOutcome::FinalError(error) => {
            panic!("account dispatch should succeed: {}", error.message)
        }
    };

    assert_eq!(response.status(), StatusCode::OK);
    let bodies = fake.request_bodies();
    assert_eq!(bodies.len(), 1);
    let value: serde_json::Value =
        serde_json::from_slice(&bodies[0]).expect("account request body is json");
    assert_eq!(value["model"], "claude-opus-4-8");

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_error_and_non_stream_bodies_are_bounded_and_recover_for_five_rounds() {
    let client = reqwest::Client::builder().build().unwrap();
    for (case, status, max_bytes) in [
        (
            "error",
            StatusCode::BAD_GATEWAY,
            ACCOUNT_ERROR_RESPONSE_MAX_BYTES,
        ),
        (
            "non_stream_success",
            StatusCode::OK,
            ACCOUNT_NON_STREAM_RESPONSE_MAX_BYTES,
        ),
    ] {
        for round in 0..5 {
            let (url, server) = spawn_test_raw_http_response(
                status,
                TestRawHttpBody::DeclaredOnly(max_bytes.saturating_add(1)),
            )
            .await;
            let response = client.get(url).send().await.unwrap();
            let error = response_bytes_with_limit_and_body_timeout(response, 5, max_bytes)
                .await
                .expect_err("declared Content-Length above the external limit must be rejected");
            let error = external_response_body_read_error(error, status, max_bytes, None);
            assert!(!error.err.retryable, "{case} Content-Length round {round}");
            assert!(
                error.err.message.contains("exceeds"),
                "{case} Content-Length round {round}: {}",
                error.err.message
            );
            server.await.unwrap();
            assert_external_bounded_body_recovery(
                &client,
                status,
                max_bytes,
                round,
                &format!("{case} Content-Length"),
            )
            .await;

            let (url, server) = spawn_test_raw_http_response(
                status,
                TestRawHttpBody::Chunked(vec![b'x'; max_bytes.saturating_add(1)]),
            )
            .await;
            let response = client.get(url).send().await.unwrap();
            let error = response_bytes_with_limit_and_body_timeout(response, 5, max_bytes)
                .await
                .expect_err("chunked external body above the limit must be rejected");
            let error = external_response_body_read_error(error, status, max_bytes, None);
            assert!(!error.err.retryable, "{case} chunked round {round}");
            assert!(
                error.err.message.contains("exceeds"),
                "{case} chunked round {round}: {}",
                error.err.message
            );
            server.await.unwrap();
            assert_external_bounded_body_recovery(
                &client,
                status,
                max_bytes,
                round,
                &format!("{case} chunked"),
            )
            .await;

            let (url, server) =
                spawn_test_raw_http_response(status, TestRawHttpBody::StallAfterPrefix).await;
            let response = client.get(url).send().await.unwrap();
            let error = response_bytes_with_limit_and_body_timeout(response, 1, max_bytes)
                .await
                .expect_err("stalled external body must hit the total body timeout");
            let error = external_response_body_read_error(error, status, max_bytes, None);
            assert!(error.err.retryable, "{case} stalled body round {round}");
            assert!(
                error.err.message.contains("timeout"),
                "{case} stalled body round {round}: {}",
                error.err.message
            );
            server.abort();
            let _ = server.await;
            assert_external_bounded_body_recovery(
                &client,
                status,
                max_bytes,
                round,
                &format!("{case} stalled body"),
            )
            .await;
        }
    }
}

#[test]
fn account_mapping_rules_normalize_and_match_on_call_path() {
    let mut route = test_route("claude-sonnet-4-5-20250929");
    route.resolution.upstream_model = Some("claude-sonnet-4.5".to_string());
    route.raw_body = Bytes::from_static(
            br#"{"model":"claude-sonnet-4-5-20250929","max_tokens":8,"messages":[{"role":"user","content":"hello"}],"stream":true}"#,
        );
    let mut pool = test_pool("https://example.com/v1", true);
    pool.model_mapping_mode = ModelMappingMode::ProcessedMapping;
    pool.model_mapping_rules = normalize_account_model_mapping_rules(vec![
        model_rule("  CLAUDE-SONNET-4.5  ", "  CLAUDE-SONNET-4-5  "),
        model_rule("", "ignored-target"),
        model_rule("ignored-source", ""),
    ]);

    let outbound = test_account_outbound_body(&route, &pool);
    let value: serde_json::Value = serde_json::from_slice(&outbound).expect("parse outbound body");

    assert_eq!(pool.model_mapping_rules.len(), 1);
    assert_eq!(pool.model_mapping_rules[0].target, "CLAUDE-SONNET-4-5");
    assert_eq!(value["model"], "CLAUDE-SONNET-4-5");
}

#[test]
fn account_mapping_supports_common_direct_date_to_dot_rule() {
    let mut route = test_route("claude-opus-4-5-20251101");
    route.resolution.upstream_model = Some("claude-opus-4.5".to_string());
    route.raw_body = Bytes::from_static(
            br#"{"model":"claude-opus-4-5-20251101","max_tokens":8,"messages":[{"role":"user","content":"hello"}],"stream":true}"#,
        );
    let mut pool = test_pool("https://example.com/v1", true);
    pool.model_mapping_mode = ModelMappingMode::DirectMapping;
    pool.model_mapping_rules = vec![model_rule("claude-opus-4-5-20251101", "claude-opus-4.5")];

    let outbound = test_account_outbound_body(&route, &pool);
    let value: serde_json::Value = serde_json::from_slice(&outbound).expect("parse outbound body");

    assert_eq!(value["model"], "claude-opus-4.5");
}

#[test]
fn account_mapping_supports_common_processed_thinking_to_dash_rule() {
    let mut route = test_route("claude-opus-4-8-thinking");
    route.resolution.upstream_model = Some("claude-opus-4.8-thinking".to_string());
    route.raw_body = Bytes::from_static(
            br#"{"model":"claude-opus-4-8-thinking","max_tokens":8,"messages":[{"role":"user","content":"hello"}],"stream":true}"#,
        );
    let mut pool = test_pool("https://example.com/v1", true);
    pool.model_mapping_mode = ModelMappingMode::ProcessedMapping;
    pool.model_mapping_rules = vec![model_rule(
        "claude-opus-4.8-thinking",
        "claude-opus-4-8-thinking",
    )];

    let outbound = test_account_outbound_body(&route, &pool);
    let value: serde_json::Value = serde_json::from_slice(&outbound).expect("parse outbound body");

    assert_eq!(value["model"], "claude-opus-4-8-thinking");
}

#[test]
fn account_models_url_adds_single_v1() {
    let cases = [
        (
            "http://pool.example.com",
            "http://pool.example.com/v1/models",
        ),
        (
            "http://pool.example.com/",
            "http://pool.example.com/v1/models",
        ),
        (
            "http://pool.example.com/v1",
            "http://pool.example.com/v1/models",
        ),
        (
            "http://pool.example.com/v1/",
            "http://pool.example.com/v1/models",
        ),
        (
            "http://pool.example.com/api",
            "http://pool.example.com/api/v1/models",
        ),
        (
            "http://pool.example.com/api/v1",
            "http://pool.example.com/api/v1/models",
        ),
    ];

    for (base_url, expected) in cases {
        let actual = account_models_url(base_url).expect("valid models url");
        assert_eq!(actual.as_str(), expected);
    }
}

#[test]
fn account_normalized_wire_preserves_omitted_output_effort_for_five_rounds() {
    let mut route = test_route("claude-opus-4-7-thinking");
    payload_mut(&mut route).thinking = Some(Thinking {
        thinking_type: "adaptive".to_string(),
        budget_tokens: 0,
        display: None,
    });
    payload_mut(&mut route).output_config = Some(OutputConfig::default());
    route.raw_body = Bytes::from_static(
        br#"{"model":"claude-opus-4-7-thinking","max_tokens":8,"messages":[{"role":"user","content":"hello"}],"stream":false,"thinking":{"type":"adaptive"},"output_config":{}}"#,
    );
    route.effective_raw_body = route.raw_body.clone();

    let pool = test_pool("https://example.com/v1", true);
    for round in 0..5 {
        let outbound = test_account_outbound_body(&route, &pool);
        let value: serde_json::Value =
            serde_json::from_slice(&outbound).expect("parse normalized outbound body");

        assert_eq!(value["thinking"]["type"], "adaptive", "round {round}");
        assert_eq!(
            value["output_config"],
            serde_json::json!({}),
            "round {round}: normalized forwarding must not invent an effort"
        );
        assert!(
            value.pointer("/output_config/effort").is_none(),
            "round {round}"
        );
    }
}

#[test]
fn account_outbound_body_applies_model_mapping_and_preserves_thinking() {
    let mut route = test_route("claude-opus-4-5-20251101");
    route.resolution.upstream_model = Some("claude-opus-4-5".to_string());
    route.resolution.source = Some("alias".to_string());
    payload_mut(&mut route).thinking = Some(Thinking {
        thinking_type: "adaptive".to_string(),
        budget_tokens: 20000,
        display: None,
    });
    payload_mut(&mut route).output_config = Some(OutputConfig {
        effort: Some("xhigh".to_string()),
        format: None,
    });
    route.raw_body = Bytes::from_static(
            br#"{"model":"claude-opus-4-5-20251101","max_tokens":8,"messages":[{"role":"user","content":"hello"}],"stream":false,"thinking":{"type":"adaptive","budget_tokens":20000},"output_config":{"effort":"xhigh"}}"#,
        );

    route.effective_raw_body = route.raw_body.clone();
    crate::platform::claude::request_cache::test_support::set_probe(
        &mut route.ctx.facts,
        Some(Arc::new(probe_raw_messages_body(&route.effective_raw_body))),
    );

    let mut pool = test_pool("https://example.com/v1", true);
    pool.model_mapping_mode = ModelMappingMode::ProcessedMapping;
    let outbound = test_account_outbound_body(&route, &pool);
    let value: serde_json::Value = serde_json::from_slice(&outbound).expect("parse outbound body");

    assert_eq!(value["model"], "claude-opus-4-5");
    assert_eq!(value["thinking"]["type"], "adaptive");
    assert_eq!(value["thinking"]["budget_tokens"], 20000);
    assert_eq!(value["output_config"]["effort"], "xhigh");
}

#[test]
fn account_outbound_body_applies_resolved_upstream_model() {
    let mut route = test_route("claude-sonnet-4-5-20250929");
    route.resolution.upstream_model = Some("claude-sonnet-4-5".to_string());
    route.resolution.source = Some("alias".to_string());
    route.raw_body = Bytes::from_static(
            br#"{"model":"claude-sonnet-4-5-20250929","max_tokens":8,"messages":[{"role":"user","content":"hello"}],"stream":true}"#,
        );

    let mut pool = test_pool("https://example.com/v1", true);
    pool.model_mapping_mode = ModelMappingMode::ProcessedMapping;
    let outbound = test_account_outbound_body(&route, &pool);
    let prepared = account_prepare_request(&route, &pool).unwrap();
    let value: serde_json::Value = serde_json::from_slice(&outbound).expect("parse outbound body");

    assert_eq!(value["model"], "claude-sonnet-4-5");
    assert_eq!(
        prepared.outbound_model.as_deref(),
        Some("claude-sonnet-4-5")
    );
    assert_eq!(payload_ref(&route).model, "claude-sonnet-4-5-20250929");
}

#[test]
fn account_outbound_body_direct_mapping_uses_original_model() {
    let mut route = test_route("claude-sonnet-4-5-20250929");
    route.resolution.upstream_model = Some("claude-sonnet-4.5".to_string());
    route.raw_body = Bytes::from_static(
            br#"{"model":"claude-sonnet-4-5-20250929","max_tokens":8,"messages":[{"role":"user","content":"hello"}],"stream":true}"#,
        );
    let mut pool = test_pool("https://example.com/v1", true);
    pool.model_mapping_mode = ModelMappingMode::DirectMapping;
    pool.model_mapping_rules = vec![model_rule("claude-sonnet-4-5-20250929", "external-sonnet")];

    let outbound = test_account_outbound_body(&route, &pool);
    let prepared = account_prepare_request(&route, &pool).unwrap();
    let value: serde_json::Value = serde_json::from_slice(&outbound).expect("parse outbound body");

    assert_eq!(value["model"], "external-sonnet");
    assert_eq!(prepared.outbound_model.as_deref(), Some("external-sonnet"));
}

#[test]
fn account_outbound_body_mapping_miss_falls_back_to_existing_conversion() {
    let mut route = test_route("claude-sonnet-4-5-20250929");
    route.resolution.upstream_model = Some("claude-sonnet-4-5".to_string());
    route.raw_body = Bytes::from_static(
            br#"{"model":"claude-sonnet-4-5-20250929","max_tokens":8,"messages":[{"role":"user","content":"hello"}],"stream":true}"#,
        );
    let mut pool = test_pool("https://example.com/v1", true);
    pool.model_mapping_mode = ModelMappingMode::DirectMapping;
    pool.model_mapping_rules = vec![model_rule("claude-opus-4.8", "external-opus")];

    let outbound = test_account_outbound_body(&route, &pool);
    let value: serde_json::Value = serde_json::from_slice(&outbound).expect("parse outbound body");

    assert_eq!(value["model"], "claude-sonnet-4-5");
}

#[test]
fn account_outbound_body_mapping_target_is_final() {
    let mut route = test_route("claude-sonnet-4-5-20250929");
    route.resolution.upstream_model = Some("claude-sonnet-4.5".to_string());
    route.raw_body = Bytes::from_static(
            br#"{"model":"claude-sonnet-4-5-20250929","max_tokens":8,"messages":[{"role":"user","content":"hello"}],"stream":true}"#,
        );
    let mut pool = test_pool("https://example.com/v1", true);
    pool.model_mapping_mode = ModelMappingMode::ProcessedMapping;
    pool.model_mapping_rules = vec![model_rule("claude-sonnet-4.5", "claude-sonnet-4.5")];

    let outbound = test_account_outbound_body(&route, &pool);
    let value: serde_json::Value = serde_json::from_slice(&outbound).expect("parse outbound body");

    assert_eq!(value["model"], "claude-sonnet-4.5");
}

#[test]
fn account_outbound_body_keeps_payload_claude_model_without_mapping() {
    let route = test_route("claude-haiku-4.5");

    let mut pool = test_pool("https://example.com/v1", true);
    pool.model_mapping_mode = ModelMappingMode::ProcessedMapping;
    let outbound = test_account_outbound_body(&route, &pool);
    let value: serde_json::Value = serde_json::from_slice(&outbound).expect("parse outbound body");

    assert_eq!(value["model"], "claude-haiku-4.5");
}

#[test]
fn account_outbound_body_passthrough_mapping_maps_hit_and_keeps_original_on_miss() {
    let mut route = test_route("claude-sonnet-4-5-20250929");
    route.resolution.upstream_model = Some("claude-sonnet-4.5".to_string());
    route.raw_body = Bytes::from_static(
            br#"{"model":"claude-sonnet-4-5-20250929","max_tokens":8,"messages":[{"role":"user","content":"hello"}],"stream":true}"#,
        );
    route.effective_raw_body = route.raw_body.clone();
    crate::platform::claude::request_cache::test_support::set_probe(
        &mut route.ctx.facts,
        Some(Arc::new(probe_raw_messages_body(&route.effective_raw_body))),
    );
    let mut pool = test_pool("https://example.com/v1", true);
    pool.model_mapping_mode = ModelMappingMode::PassthroughMapping;
    pool.model_mapping_rules = vec![model_rule("claude-sonnet-4-5-20250929", "external-sonnet")];

    let outbound = test_account_outbound_body(&route, &pool);
    let value: serde_json::Value = serde_json::from_slice(&outbound).expect("parse outbound body");
    assert_eq!(value["model"], "external-sonnet");

    pool.model_mapping_rules = vec![model_rule("claude-opus-4-8", "external-opus")];
    let outbound = test_account_outbound_body(&route, &pool);
    let value: serde_json::Value = serde_json::from_slice(&outbound).expect("parse outbound body");
    assert_eq!(value["model"], "claude-sonnet-4-5-20250929");
}

#[test]
fn account_outbound_body_passthrough_uses_original_request_model() {
    let mut route = test_route("claude-sonnet-4-5-20250929");
    route.resolution.upstream_model = Some("claude-sonnet-4.5".to_string());
    route.raw_body = Bytes::from_static(
            br#"{"model":"claude-sonnet-4-5-20250929","max_tokens":8,"messages":[{"role":"user","content":"hello"}],"stream":true}"#,
        );
    route.effective_raw_body = route.raw_body.clone();
    crate::platform::claude::request_cache::test_support::set_probe(
        &mut route.ctx.facts,
        Some(Arc::new(probe_raw_messages_body(&route.effective_raw_body))),
    );
    let mut pool = test_pool("https://example.com/v1", true);
    pool.model_mapping_mode = ModelMappingMode::Passthrough;
    pool.model_mapping_rules = vec![model_rule("claude-sonnet-4-5-20250929", "custom-sonnet")];

    let outbound = test_account_outbound_body(&route, &pool);
    let prepared = account_prepare_request(&route, &pool).unwrap();
    let value: serde_json::Value = serde_json::from_slice(&outbound).expect("parse outbound body");

    assert_eq!(value["model"], "claude-sonnet-4-5-20250929");
    assert_eq!(
        prepared.outbound_model.as_deref(),
        Some("claude-sonnet-4-5-20250929")
    );
}

#[test]
fn account_outbound_body_preserves_dot_model_when_pool_normalization_disabled() {
    let route = test_route("claude-haiku-4.5");
    let pool = test_pool("https://example.com/v1", true);

    let outbound = test_account_outbound_body(&route, &pool);
    let value: serde_json::Value = serde_json::from_slice(&outbound).expect("parse outbound body");

    assert_eq!(value["model"], "claude-haiku-4.5");
}

#[test]
fn account_outbound_body_preserves_enabled_budget_tokens() {
    let mut route = test_route("claude-sonnet-4-6-thinking");
    payload_mut(&mut route).thinking = Some(Thinking {
        thinking_type: "enabled".to_string(),
        budget_tokens: 12345,
        display: None,
    });
    route.raw_body = Bytes::from_static(
            br#"{"model":"claude-sonnet-4-6-thinking","max_tokens":8,"messages":[{"role":"user","content":"hello"}],"stream":false,"thinking":{"type":"enabled","budget_tokens":12345}}"#,
        );

    route.effective_raw_body = route.raw_body.clone();
    crate::platform::claude::request_cache::test_support::set_probe(
        &mut route.ctx.facts,
        Some(Arc::new(probe_raw_messages_body(&route.effective_raw_body))),
    );

    let pool = test_pool("https://example.com/v1", true);
    let outbound = test_account_outbound_body(&route, &pool);
    let value: serde_json::Value = serde_json::from_slice(&outbound).expect("parse outbound body");

    assert_eq!(value["thinking"]["type"], "enabled");
    assert_eq!(value["thinking"]["budget_tokens"], 12345);
}

#[test]
fn account_outbound_body_processed_mapping_uses_upstream_model() {
    let mut route = test_route("claude-sonnet-4-5-20250929");
    route.resolution.upstream_model = Some("claude-sonnet-4.5".to_string());
    route.raw_body = Bytes::from_static(
            br#"{"model":"claude-sonnet-4-5-20250929","max_tokens":8,"messages":[{"role":"user","content":"hello"}],"stream":true}"#,
        );
    let mut pool = test_pool("https://example.com/v1", true);
    pool.model_mapping_mode = ModelMappingMode::ProcessedMapping;
    pool.model_mapping_rules = vec![model_rule("claude-sonnet-4.5", "external-sonnet")];

    let outbound = test_account_outbound_body(&route, &pool);
    let value: serde_json::Value = serde_json::from_slice(&outbound).expect("parse outbound body");

    assert_eq!(value["model"], "external-sonnet");
}

#[test]
fn account_outbound_body_require_mapping_match_rejects_miss_before_send() {
    let mut route = test_route("claude-sonnet-4-5-20250929");
    route.resolution.upstream_model = Some("claude-sonnet-4.5".to_string());
    let mut pool = test_pool("https://example.com/v1", true);
    pool.model_mapping_mode = ModelMappingMode::PassthroughMapping;
    pool.model_mapping_require_match = true;
    pool.model_mapping_rules = vec![model_rule("claude-opus-4-8", "external-opus")];

    let err = account_outbound_body(&route, &pool).unwrap_err();

    assert!(err.retryable);
    assert_eq!(err.status, Some(StatusCode::BAD_GATEWAY));
    assert_eq!(error_type_for_external_error(&err), "model_mapping_miss");
    assert!(err.message.contains("requires model mapping match"));
}

#[test]
fn account_outbound_body_preserves_budget_tokens_for_adaptive_thinking() {
    let mut route = test_route("claude-opus-4-7-thinking");
    payload_mut(&mut route).thinking = Some(Thinking {
        thinking_type: "adaptive".to_string(),
        budget_tokens: 20000,
        display: None,
    });
    payload_mut(&mut route).output_config = Some(OutputConfig {
        effort: Some("xhigh".to_string()),
        format: None,
    });
    route.raw_body = Bytes::from_static(
            br#"{"model":"claude-opus-4-7-thinking","max_tokens":8,"messages":[{"role":"user","content":"hello"}],"stream":false,"thinking":{"type":"adaptive","budget_tokens":20000},"output_config":{"effort":"xhigh"}}"#,
        );

    route.effective_raw_body = route.raw_body.clone();
    crate::platform::claude::request_cache::test_support::set_probe(
        &mut route.ctx.facts,
        Some(Arc::new(probe_raw_messages_body(&route.effective_raw_body))),
    );

    let pool = test_pool("https://example.com/v1", true);
    let outbound = test_account_outbound_body(&route, &pool);
    let value: serde_json::Value = serde_json::from_slice(&outbound).expect("parse outbound body");

    assert_eq!(value["thinking"]["type"], "adaptive");
    assert_eq!(value["thinking"]["budget_tokens"], 20000);
    assert_eq!(value["output_config"]["effort"], "xhigh");
}

#[test]
fn account_outbound_body_preserves_budget_tokens_for_disabled_thinking() {
    let mut route = test_route("claude-opus-4-7");
    payload_mut(&mut route).thinking = Some(Thinking {
        thinking_type: "disabled".to_string(),
        budget_tokens: 20000,
        display: None,
    });
    route.raw_body = Bytes::from_static(
            br#"{"model":"claude-opus-4-7","max_tokens":8,"messages":[{"role":"user","content":"hello"}],"stream":false,"thinking":{"type":"disabled","budget_tokens":20000}}"#,
        );

    route.effective_raw_body = route.raw_body.clone();
    crate::platform::claude::request_cache::test_support::set_probe(
        &mut route.ctx.facts,
        Some(Arc::new(probe_raw_messages_body(&route.effective_raw_body))),
    );

    let pool = test_pool("https://example.com/v1", true);
    let outbound = test_account_outbound_body(&route, &pool);
    let value: serde_json::Value = serde_json::from_slice(&outbound).expect("parse outbound body");

    assert_eq!(value["thinking"]["type"], "disabled");
    assert_eq!(value["thinking"]["budget_tokens"], 20000);
}

#[test]
fn account_outbound_body_uses_final_bytes_and_ignores_typed_payload() {
    let mut route = test_route("claude-sonnet-4-5-20250929");
    route.resolution.upstream_model = Some("claude-sonnet-4-5".to_string());
    route.resolution.source = Some("alias".to_string());
    payload_mut(&mut route).messages = vec![Message {
        role: "user".to_string(),
        content: serde_json::json!([{
            "type": "image",
            "source": {
                "type": "base64",
                "media_type": "image/jpeg",
                "data": "/9j/normalized"
            }
        }]),
    }];
    route.raw_body = Bytes::from_static(
            br#"{"model":"claude-sonnet-4-5-20250929","max_tokens":8,"messages":[{"role":"user","content":[{"type":"image","source":{"type":"base64","media_type":"image/png","data":"/9j/stale"}}]}],"stream":true}"#,
        );

    route.effective_raw_body = route.raw_body.clone();
    crate::platform::claude::request_cache::test_support::set_probe(
        &mut route.ctx.facts,
        Some(Arc::new(probe_raw_messages_body(&route.effective_raw_body))),
    );

    let mut pool = test_pool("https://example.com/v1", true);
    pool.model_mapping_mode = ModelMappingMode::ProcessedMapping;
    let outbound = test_account_outbound_body(&route, &pool);
    let value: serde_json::Value = serde_json::from_slice(&outbound).expect("parse outbound body");

    assert_eq!(value["model"], "claude-sonnet-4-5");
    assert_eq!(
        value["messages"][0]["content"][0]["source"]["media_type"],
        "image/png"
    );
    assert_eq!(
        value["messages"][0]["content"][0]["source"]["data"],
        "/9j/stale"
    );
}

#[test]
fn retired_dot_normalization_setting_is_ignored_and_not_exposed() {
    let request: CreateAccountRequest = serde_json::from_value(serde_json::json!({
        "name": "legacy", "baseUrl": "https://example.com/v1", "apiKey": "secret",
        "normalizeModelVersionDots": true
    }))
    .unwrap();
    assert_eq!(
        request.model_mapping_mode,
        ModelMappingMode::PassthroughMapping
    );
    let value = serde_json::to_value(test_pool("https://example.com/v1", true)).unwrap();
    assert!(value.get("normalizeModelVersionDots").is_none());
}

#[test]
fn account_mapping_miss_preserves_opaque_dotted_model() {
    let route = test_route("claude-haiku-4.5");
    for mode in [
        ModelMappingMode::PassthroughMapping,
        ModelMappingMode::DirectMapping,
        ModelMappingMode::ProcessedMapping,
    ] {
        let mut pool = test_pool("https://example.com/v1", true);
        pool.model_mapping_mode = mode;
        let prepared = account_prepare_request(&route, &pool).unwrap();
        let value: serde_json::Value = serde_json::from_slice(&prepared.body).unwrap();
        assert_eq!(value["model"], "claude-haiku-4.5");
        assert_eq!(prepared.outbound_model.as_deref(), Some("claude-haiku-4.5"));
    }
}

#[test]
fn account_raw_body_mode_does_not_apply_payload_guard() {
    let raw = br#"{"model":"client-model","stream":false,"messages":[{"role":"user","content":"keep raw body even when guard config is enabled"}]}"#;
    let mut route = test_route("client-model");
    route.effective_raw_body = Bytes::from_static(raw);
    route.raw_body = Bytes::from_static(raw);
    route.features.payload_guard_external_enabled = true;
    route.features.payload_guard_initial_config = PayloadGuardConfig {
        enabled: true,
        max_bytes: 32,

        trim_history: true,
        shaping: crate::config::PayloadShapingConfig::default(),
    };
    let mut pool = test_pool("https://example.com/v1", true);

    let prepared = account_prepare_request(&route, &pool).unwrap();

    assert_eq!(prepared.body, Bytes::from_static(raw));
}

#[test]
fn account_raw_passthrough_keeps_body_byte_for_byte() {
    let raw = br#" { "model":"client-model","stream":false,"messages":[{"role":"user","content":[{"type":"text","text":"hello"}]}] } "#;
    let route = raw_test_route(raw);
    let mut pool = test_pool("https://example.com/v1", true);

    pool.model_mapping_mode = ModelMappingMode::Passthrough;

    let prepared = account_prepare_request(&route, &pool).unwrap();

    assert_eq!(prepared.body, Bytes::from_static(raw));
    assert_eq!(
        prepared.outbound_model.as_deref(),
        crate::platform::claude::request_cache::test_support::probe(&route.ctx.facts)
            .and_then(|probe| probe.model.as_deref())
    );
}

#[test]
fn account_raw_passthrough_keeps_image_mime_mismatch_byte_for_byte() {
    let jpeg = base64::Engine::encode(
        &base64::engine::general_purpose::STANDARD,
        [0xff, 0xd8, 0xff, 0xdb, 0x00, 0x43, 0x00],
    );
    let raw = Bytes::from(
        serde_json::to_vec(&json!({
            "model": "client-model",
            "max_tokens": 8,
            "stream": false,
            "messages": [{
                "role": "user",
                "content": [{
                    "type": "image",
                    "source": {
                        "type": "base64",
                        "media_type": "image/png",
                        "data": jpeg
                    }
                }]
            }]
        }))
        .expect("raw image fixture JSON"),
    );
    let route = raw_test_route(raw.as_ref());
    let mut pool = test_pool("https://example.com/v1", true);

    pool.model_mapping_mode = ModelMappingMode::Passthrough;

    let prepared = account_prepare_request(&route, &pool).expect("raw external request");

    assert_eq!(prepared.body, raw);
}

#[test]
fn account_raw_passthrough_keeps_whitespace_text_blocks_byte_for_byte() {
    let raw = br#" { "model":"client-model","stream":false,"messages":[{"role":"user","content":[{"type":"text","text":" \t\n "}]}] } "#;
    let route = raw_test_route(raw);
    let mut pool = test_pool("https://example.com/v1", true);

    pool.model_mapping_mode = ModelMappingMode::Passthrough;

    let prepared = account_prepare_request(&route, &pool).expect("raw request");

    assert_eq!(prepared.body, Bytes::from_static(raw));
}

#[test]
fn account_raw_rewrite_changes_only_top_level_model() {
    let raw = br#"{"messages":[{"role":"user","content":[{"type":"tool_result","content":{"model":"nested-model"}}]}],"model":"client-model","stream":false}"#;
    let route = raw_test_route(raw);
    let mut pool = test_pool("https://example.com/v1", true);

    pool.model_mapping_mode = ModelMappingMode::PassthroughMapping;
    pool.model_mapping_rules = vec![model_rule("client-model", "mapped-model")];

    let prepared = account_prepare_request(&route, &pool).unwrap();
    let text = std::str::from_utf8(&prepared.body).unwrap();
    let value: serde_json::Value =
        serde_json::from_slice(&prepared.body).expect("rewritten body remains json");

    assert_eq!(value["model"], "mapped-model");
    assert_eq!(
        value["messages"][0]["content"][0]["content"]["model"],
        "nested-model"
    );
    assert!(text.contains(r#""model":"nested-model""#));
    assert_eq!(prepared.outbound_model.as_deref(), Some("mapped-model"));
}

#[test]
fn account_raw_rewrite_require_mapping_match_rejects_miss() {
    let raw = br#"{"model":"client-model","stream":false,"messages":[{"role":"user","content":"hello"}]}"#;
    let route = raw_test_route(raw);
    let mut pool = test_pool("https://example.com/v1", true);

    pool.model_mapping_mode = ModelMappingMode::PassthroughMapping;
    pool.model_mapping_require_match = true;
    pool.model_mapping_rules = vec![model_rule("other-model", "mapped-model")];

    let err = match account_prepare_request(&route, &pool) {
        Ok(_) => panic!("raw rewrite should reject mapping miss"),
        Err(err) => err,
    };

    assert!(err.retryable);
    assert_eq!(err.status, Some(StatusCode::BAD_GATEWAY));
    assert_eq!(error_type_for_external_error(&err), "model_mapping_miss");
}

#[test]
fn account_url_adds_single_v1_for_standard_message_path() {
    let config = AccountsConfig::default();
    let cases = [
        (
            "http://pool.example.com",
            "http://pool.example.com/v1/messages",
        ),
        (
            "http://pool.example.com/",
            "http://pool.example.com/v1/messages",
        ),
        (
            "http://pool.example.com/v1",
            "http://pool.example.com/v1/messages",
        ),
        (
            "http://pool.example.com/v1/",
            "http://pool.example.com/v1/messages",
        ),
        (
            "http://pool.example.com/api",
            "http://pool.example.com/api/v1/messages",
        ),
        (
            "http://pool.example.com/api/v1",
            "http://pool.example.com/api/v1/messages",
        ),
    ];

    for (base_url, expected) in cases {
        let actual = account_url(
            &test_pool(base_url, false),
            "/claude/cc/v1/messages",
            &config,
        )
        .expect("valid account url");
        assert_eq!(actual.as_str(), expected);
    }
}

#[test]
fn account_url_uses_pool_messages_path() {
    let config = AccountsConfig::default();
    let base_v1 = account_url(
        &test_pool("http://pool.example.com/v1", true),
        "/claude/v1/messages",
        &config,
    )
    .expect("valid account url");
    assert_eq!(base_v1.as_str(), "http://pool.example.com/v1/messages");

    let cc_path = account_url(
        &test_pool("http://pool.example.com", true),
        "/claude/cc/v1/messages",
        &config,
    )
    .expect("valid account url");
    assert_eq!(cc_path.as_str(), "http://pool.example.com/v1/messages");
}

#[test]
fn external_route_requested_max_tokens_ignores_invalid_raw_body_values() {
    for body in [
        br#"{"model":"claude-sonnet-5","max_tokens":0}"#.as_slice(),
        br#"{"model":"claude-sonnet-5","max_tokens":-1}"#.as_slice(),
        br#"{"model":"claude-sonnet-5","max_tokens":"64"}"#.as_slice(),
        br#"{"model":"claude-sonnet-5","max_tokens":2147483648}"#.as_slice(),
        b"not-json".as_slice(),
    ] {
        let route = raw_test_route(body);
        assert_eq!(route.requested_max_tokens(), None);
    }
}

#[test]
fn external_route_requested_max_tokens_prefers_payload_and_falls_back_to_raw_body() {
    let mut route = test_route("claude-sonnet-5");
    route.effective_raw_body =
        Bytes::from_static(br#"{"model":"claude-sonnet-5","max_tokens":64}"#);
    route.raw_body = route.effective_raw_body.clone();
    assert_eq!(route.requested_max_tokens(), Some(8));

    let route = raw_test_route(br#"{"model":"claude-sonnet-5","max_tokens":64}"#);
    assert_eq!(route.requested_max_tokens(), Some(64));
}

#[test]
fn forward_headers_adds_default_anthropic_version_for_external_auth_modes() {
    let headers = HeaderMap::new();
    let mut bearer_pool = test_pool("https://example.com/v1", true);
    bearer_pool.auth_type = AccountAuthType::Bearer;
    bearer_pool.api_key = Some("sk-bearer".to_string());

    let bearer = forward_headers(&headers, &bearer_pool, false).expect("bearer headers");
    assert_eq!(
        bearer
            .get(HeaderName::from_static("anthropic-version"))
            .and_then(|value| value.to_str().ok()),
        Some("2023-06-01")
    );
    assert_eq!(
        bearer
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok()),
        Some("Bearer sk-bearer")
    );
    assert!(bearer.get(HeaderName::from_static("x-api-key")).is_none());

    let mut x_api_key_pool = bearer_pool;
    x_api_key_pool.auth_type = AccountAuthType::XApiKey;
    x_api_key_pool.api_key = Some("sk-x-api-key".to_string());
    let x_api_key = forward_headers(&headers, &x_api_key_pool, false).expect("x-api-key headers");
    assert_eq!(
        x_api_key
            .get(HeaderName::from_static("anthropic-version"))
            .and_then(|value| value.to_str().ok()),
        Some("2023-06-01")
    );
    assert_eq!(
        x_api_key
            .get(HeaderName::from_static("x-api-key"))
            .and_then(|value| value.to_str().ok()),
        Some("sk-x-api-key")
    );
    assert!(x_api_key.get(header::AUTHORIZATION).is_none());
}

#[test]
fn forward_headers_preserves_client_anthropic_version() {
    let mut headers = HeaderMap::new();
    headers.insert(
        HeaderName::from_static("anthropic-version"),
        HeaderValue::from_static("2024-02-29"),
    );
    headers.insert(header::ACCEPT_ENCODING, HeaderValue::from_static("gzip"));
    let pool = test_pool("https://example.com/v1", true);

    let forwarded = forward_headers(&headers, &pool, false).expect("headers");
    assert_eq!(
        forwarded
            .get(HeaderName::from_static("anthropic-version"))
            .and_then(|value| value.to_str().ok()),
        Some("2024-02-29")
    );
    assert!(forwarded.get(header::ACCEPT_ENCODING).is_none());
}

#[test]
fn forward_headers_strips_auth_cookie_and_google_api_key_residue() {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::AUTHORIZATION,
        HeaderValue::from_static("Bearer client"),
    );
    headers.insert(
        HeaderName::from_static("x-api-key"),
        HeaderValue::from_static("client-key"),
    );
    headers.insert(
        HeaderName::from_static("x-goog-api-key"),
        HeaderValue::from_static("google-key"),
    );
    headers.insert(header::COOKIE, HeaderValue::from_static("sid=client"));
    headers.insert(
        HeaderName::from_static("x-custom"),
        HeaderValue::from_static("kept"),
    );
    let pool = test_pool("https://example.com/v1", true);

    let forwarded = forward_headers(&headers, &pool, false).expect("headers");

    assert_eq!(
        forwarded
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok()),
        Some("Bearer sk-test")
    );
    assert!(
        forwarded
            .get(HeaderName::from_static("x-api-key"))
            .is_none()
    );
    assert!(
        forwarded
            .get(HeaderName::from_static("x-goog-api-key"))
            .is_none()
    );
    assert!(forwarded.get(header::COOKIE).is_none());
    assert_eq!(
        forwarded
            .get(HeaderName::from_static("x-custom"))
            .and_then(|value| value.to_str().ok()),
        Some("kept")
    );
}

#[test]
fn account_probe_headers_follow_header_profile_auth_type_and_overrides() {
    // 管理端探测（模型发现、账号测试）要和真实转发同一套请求头。
    let mut pool = test_pool("https://example.com/v1", true);
    pool.auth_type = AccountAuthType::XApiKey;
    pool.header_profile = AccountHeaderProfile::ClaudeCodeMimic;
    pool.header_overrides
        .insert("x-custom-tenant".to_string(), "team-a".to_string());

    let headers = account_probe_headers(&pool).expect("probe headers");

    assert_eq!(
        headers
            .get(HeaderName::from_static("x-api-key"))
            .and_then(|value| value.to_str().ok()),
        Some("sk-test")
    );
    assert!(headers.get(header::AUTHORIZATION).is_none());
    assert_eq!(
        headers
            .get(HeaderName::from_static("x-custom-tenant"))
            .and_then(|value| value.to_str().ok()),
        Some("team-a")
    );
    assert_eq!(
        headers
            .get(HeaderName::from_static("anthropic-version"))
            .and_then(|value| value.to_str().ok()),
        Some("2023-06-01")
    );
    // ClaudeCodeMimic 的指纹头也带上，和转发一致。
    assert!(headers.get(header::USER_AGENT).is_some());
    assert!(headers.get(header::ACCEPT).is_some());
    assert!(headers.get(header::CONTENT_TYPE).is_some());

    let mut generic = test_pool("https://example.com/v1", true);
    generic.header_profile = AccountHeaderProfile::Generic;
    let headers = account_probe_headers(&generic).expect("generic probe headers");
    assert_eq!(
        headers
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok()),
        Some("Bearer sk-test")
    );
}

#[test]
fn forwarded_response_headers_drop_provider_fingerprints() {
    let mut upstream_headers = HeaderMap::new();
    for (name, value) in [
        ("content-type", "application/json"),
        ("retry-after", "3"),
        ("anthropic-ratelimit-requests-remaining", "10"),
        ("server", "cloudflare"),
        ("cf-ray", "abc123-SJC"),
        ("x-amzn-requestid", "1f2e3d"),
        ("x-amzn-errortype", "ThrottlingException"),
        ("anthropic-organization-id", "org-upstream"),
        ("x-request-id", "upstream-request-id"),
        ("request-id", "req_upstream"),
        ("via", "1.1 upstream-gateway"),
    ] {
        upstream_headers.insert(
            HeaderName::from_static(name),
            HeaderValue::from_static(value),
        );
    }

    let mut builder = Response::builder().status(StatusCode::OK);
    apply_forwarded_response_headers(
        &mut builder,
        &upstream_headers,
        "req_01local",
        crate::platform::adapter(crate::platform::Platform::Claude),
    );
    let response = builder.body(()).expect("response should build");
    let headers = response.headers();

    assert_eq!(headers["content-type"], "application/json");
    assert_eq!(headers["retry-after"], "3");
    assert_eq!(headers["request-id"], "req_01local");
    // 上游配额头暴露的是账号自己的额度，不透传。
    for dropped in [
        "anthropic-ratelimit-requests-remaining",
        "server",
        "cf-ray",
        "x-amzn-requestid",
        "x-amzn-errortype",
        "anthropic-organization-id",
        "x-request-id",
        "via",
    ] {
        assert!(
            !headers.contains_key(dropped),
            "{dropped} must not be relayed"
        );
    }
}

#[test]
fn header_overrides_apply_after_auth_but_reject_sensitive_names() {
    let mut pool = test_pool("https://example.com/v1", true);
    pool.header_overrides = normalize_account_header_overrides(HashMap::from([(
        "anthropic-beta".to_string(),
        "claude-code-20250219".to_string(),
    )]))
    .expect("valid override");
    let headers = HeaderMap::new();

    let forwarded = forward_headers(&headers, &pool, false).expect("headers");
    assert_eq!(
        forwarded
            .get(HeaderName::from_static("anthropic-beta"))
            .and_then(|value| value.to_str().ok()),
        Some("claude-code-20250219")
    );

    assert!(
        normalize_account_header_overrides(HashMap::from([(
            "authorization".to_string(),
            "Bearer bad".to_string(),
        )]))
        .is_err()
    );
    assert!(
        normalize_account_header_overrides(HashMap::from([(
            "x-client-request-id".to_string(),
            "fixed".to_string(),
        )]))
        .is_err()
    );
}

#[tokio::test]
async fn http1_title_case_wire_profile_writes_http1_title_case_headers() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind raw capture server");
    let addr = listener.local_addr().expect("local addr");
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.expect("accept");
        let mut buf = vec![0u8; 8192];
        let mut read = 0usize;
        loop {
            let n = socket.read(&mut buf[read..]).await.expect("read");
            if n == 0 {
                break;
            }
            read += n;
            if read >= 4 && buf[..read].windows(4).any(|window| window == b"\r\n\r\n") {
                break;
            }
            if read == buf.len() {
                break;
            }
        }
        socket
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}")
            .await
            .expect("write response");
        String::from_utf8_lossy(&buf[..read]).to_string()
    });

    let client = account_reqwest_client(
        AccountWireProfile::Http1TitleCase,
        AccountTlsProfile::Default,
    );
    let response = client
        .post(format!("http://{addr}/v1/messages"))
        .header("x-stainless-os", "Linux")
        .header("anthropic-beta", "claude-code-20250219")
        .body("{}")
        .send()
        .await
        .expect("send raw capture request");
    assert!(response.status().is_success());

    let raw_request = server.await.expect("server task");
    assert!(
        raw_request.starts_with("POST /v1/messages HTTP/1.1\r\n"),
        "{raw_request}"
    );
    assert!(raw_request.contains("\r\nX-Stainless-Os: Linux\r\n"));
    assert!(raw_request.contains("\r\nAnthropic-Beta: claude-code-20250219\r\n"));
}

#[test]
fn raw_messages_body_hints_ignore_nested_model_without_top_level_model() {
    let raw = Bytes::from_static(
            br#"{"messages":[{"role":"user","content":[{"type":"text","model":"nested-model","text":"hello"}]}],"stream":true}"#,
        );

    let (model, stream) = raw_messages_body_hints(&raw);

    assert_eq!(model, None);
    assert_eq!(stream, Some(true));
}

#[test]
fn raw_rewrite_only_changes_effective_top_level_model_for_five_rounds() {
    let effective = Bytes::from_static(
        br#" {"messages":[{"role":"user","content":{"model":"nested-model","future":true}}],"model":"client-model","max_tokens":20480,"future_top":"keep"} "#,
    );
    let expected =
        rewrite_raw_top_level_model(&effective, "mapped-model").expect("expected rewrite");
    let expected_sha = hex::encode(Sha256::digest(&expected));

    for round in 1..=5 {
        let mut route = raw_test_route(effective.as_ref());
        route.raw_body =
            Bytes::from_static(br#"{"model":"working-model","max_tokens":1,"messages":[]}"#);
        route.route_subtype = UsageRouteSubtype::Account;
        crate::platform::claude::request_cache::test_support::set_payload(
            &mut route.ctx.facts,
            Some(test_payload("working-model")),
        );

        for failover_attempt in 1..=2 {
            let mut pool = test_pool("https://example.com/v1", true);
            pool.id = failover_attempt;

            pool.model_mapping_mode = ModelMappingMode::PassthroughMapping;
            pool.model_mapping_rules = vec![model_rule("client-model", "mapped-model")];

            let prepared = account_prepare_request(&route, &pool).expect("raw rewrite");
            assert_eq!(hex::encode(Sha256::digest(&prepared.body)), expected_sha);
            assert_eq!(
                prepared.body, expected,
                "round {round} attempt {failover_attempt}"
            );
            let value: serde_json::Value = serde_json::from_slice(&prepared.body).expect("JSON");
            assert_eq!(value["model"], "mapped-model");
            assert_eq!(value["messages"][0]["content"]["model"], "nested-model");
            assert_eq!(value["future_top"], "keep");
        }
    }
}

#[test]
fn stream_response_headers_disable_proxy_buffering() {
    let mut upstream_headers = HeaderMap::new();
    upstream_headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream"),
    );
    upstream_headers.insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));

    let mut builder = Response::builder().status(StatusCode::OK);
    apply_forwarded_response_headers(
        &mut builder,
        &upstream_headers,
        "req_01abc",
        crate::platform::adapter(crate::platform::Platform::Claude),
    );
    disable_proxy_buffering_for_stream_response(&mut builder);
    let response = builder.body(()).expect("response should build");

    assert_eq!(response.headers()["x-accel-buffering"], "no");
    assert_eq!(response.headers()["request-id"], "req_01abc");
}

#[test]
fn sync_claude_code_session_header_uses_metadata_user_id_session() {
    let mut headers = HeaderMap::new();
    headers.insert(
        HeaderName::from_static("x-claude-code-session-id"),
        HeaderValue::from_static("00000000-0000-4000-8000-000000000000"),
    );
    let body = br#"{"metadata":{"user_id":"{\"device_id\":\"dev\",\"account_uuid\":\"acc\",\"session_id\":\"8bb5523b-ec7c-4540-a9ca-beb6d79f1552\"}"}}"#;

    sync_claude_code_session_header(&mut headers, body);

    assert_eq!(
        headers
            .get(HeaderName::from_static("x-claude-code-session-id"))
            .and_then(|value| value.to_str().ok()),
        Some("8bb5523b-ec7c-4540-a9ca-beb6d79f1552")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_no_response_headers_becomes_client_timeout_without_raw_body() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let (url, server) = spawn_test_raw_http_response(
        StatusCode::OK,
        TestRawHttpBody::StallBeforeHeaders(Duration::from_secs(5)),
    )
    .await;
    let pool = create_messages_pool(&postgres, "no-response-headers", 1, &url).await;
    let config = AccountsConfig {
        enabled: true,
        retry_max_attempts: 1,
        request_timeout_secs: 1,
        network_error_cooldown_secs: 1,

        ..AccountsConfig::default()
    };
    let recorder = Arc::new(crate::usage::UsageRecorder::new(4));
    let mut route = test_route("claude-sonnet-4-6");
    route.ctx.request_id = "req_no_response_headers_timeout".to_string();
    route.ctx.error_id = "err_no_response_headers_timeout".to_string();
    Arc::make_mut(&mut route.services).recorder = recorder.clone();

    let started = Instant::now();
    let outcome = timeout(
        Duration::from_secs(3),
        manager.forward_with_failover_result(config, route),
    )
    .await
    .expect("client request timeout should finish before fake server wakes up");
    let elapsed = started.elapsed();
    assert!(
        elapsed >= Duration::from_millis(900) && elapsed < Duration::from_millis(2500),
        "client timeout should be governed by request timeout, got {elapsed:?}"
    );
    let AccountForwardOutcome::FinalError(error) = outcome else {
        panic!("single stalled pool must return a final error");
    };
    assert_eq!(error.attempts.len(), 1, "final error: {error:?}");
    let attempt = &error.attempts[0];
    assert_eq!(attempt.pool_id, pool.id);
    assert_eq!(attempt.status, None);
    assert_eq!(attempt.error_type.as_deref(), Some("network_error"));
    assert!(
        attempt
            .error_message
            .as_deref()
            .is_some_and(|message| message.contains("request send failed: timeout")),
        "timeout attempt should keep system send-timeout error, got {:?}",
        attempt.error_message
    );
    assert!(
        attempt.raw_upstream_error.is_none(),
        "no response headers means there is no upstream response body to record"
    );

    let record = usage_record_for_request(&recorder, "req_no_response_headers_timeout");
    assert_eq!(record.status, UsageRecordStatus::Error);
    assert_eq!(record.account_id, Some(pool.id));
    assert_eq!(record.external_attempts.len(), 1);
    assert_eq!(record.external_attempts[0].status, None);
    assert!(record.external_attempts[0].raw_upstream_error.is_none());
    assert!(record.raw_upstream_error.is_none());
    assert!(
        record
            .error_detail
            .as_deref()
            .or(record.error_message.as_deref())
            .is_some_and(|message| message.contains("request send failed: timeout"))
    );

    server.abort();
    let _ = server.await;
    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_slow_upstream_status_keeps_status_and_error_body_fragment() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let upstream_status = StatusCode::from_u16(524).expect("test status");
    let (url, server) = spawn_test_raw_http_response(
        upstream_status,
        TestRawHttpBody::DelayedFixed(
            Duration::from_millis(200),
            br#"{"error":{"message":"cf edge timeout marker"}}"#.to_vec(),
        ),
    )
    .await;
    let pool = create_messages_pool(&postgres, "slow-upstream-status", 1, &url).await;
    let config = AccountsConfig {
        enabled: true,
        retry_max_attempts: 1,
        // 这里只验证单次 524 的诊断，不覆盖默认启用的同池重试。
        same_pool_retry_count: 0,
        request_timeout_secs: 2,
        server_error_cooldown_secs: 1,

        ..AccountsConfig::default()
    };
    let recorder = Arc::new(crate::usage::UsageRecorder::new(4));
    let mut route = test_route("claude-sonnet-4-6");
    route.ctx.request_id = "req_slow_upstream_status".to_string();
    route.ctx.error_id = "err_slow_upstream_status".to_string();
    Arc::make_mut(&mut route.services).recorder = recorder.clone();

    let started = Instant::now();
    let outcome = timeout(
        Duration::from_secs(3),
        manager.forward_with_failover_result(config, route),
    )
    .await
    .expect("delayed upstream status should finish");
    assert!(
        started.elapsed() >= Duration::from_millis(150),
        "the fake upstream must really delay before returning the status"
    );
    let AccountForwardOutcome::FinalError(error) = outcome else {
        panic!("single 524 pool must return a final error");
    };
    assert_eq!(error.attempts.len(), 1);
    let attempt = &error.attempts[0];
    assert_eq!(attempt.pool_id, pool.id);
    assert_eq!(attempt.status, Some(524));
    assert_eq!(attempt.error_type.as_deref(), Some("server_error"));
    assert!(
        attempt.duration_ms >= 150 && attempt.duration_ms < 1500,
        "status attempt duration should reflect upstream delay, got {}ms",
        attempt.duration_ms
    );
    let raw = attempt.raw_upstream_error.as_ref().unwrap_or_else(|| {
        panic!("HTTP status error should keep bounded upstream error fragment: {attempt:?}")
    });
    assert_eq!(raw.status_code, Some(524));
    assert!(raw.body.contains("cf edge timeout marker"));

    let record = usage_record_for_request(&recorder, "req_slow_upstream_status");
    assert_eq!(record.status, UsageRecordStatus::Error);
    assert_eq!(record.account_id, Some(pool.id));
    assert_eq!(record.external_attempts.len(), 1);
    assert_eq!(record.external_attempts[0].status, Some(524));
    assert!(record.external_attempts[0].raw_upstream_error.is_some());
    assert!(record.raw_upstream_error.is_some());

    server.await.expect("delayed status server should exit");
    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn external_stream_returns_client_model_instead_of_upstream_model() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let upstream = ExternalStreamFakeServer::start(external_stream_success_steps(
        "msg_client_model_stream",
        "hello",
        12,
        3,
    ))
    .await;
    let mut request = create_pool_request("client-model-stream", 1, true);
    request.base_url = upstream.base_url.clone();
    request.supported_models = vec!["claude-sonnet-4-6".to_string()];
    postgres.create_account(request).await.unwrap();
    let (mut route, recorder) =
        external_stream_route("req_client_model_stream", "err_client_model_stream");
    route.client_model = Some(CLIENT_REQUESTED_MODEL.to_string());

    let response = forward_early_commit(&manager, external_stream_config_for_test(), route).await;
    let (body, stream_error) = read_response_body_text_allow_error(response).await;
    assert_eq!(stream_error, None);
    assert!(!body.contains("claude-sonnet-4-6"), "{body}");
    let events = parse_downstream_sse(&body);
    let starts = downstream_events_named(&events, "message_start");
    assert_eq!(starts.len(), 1, "{body}");
    assert_eq!(starts[0]["message"]["model"], CLIENT_REQUESTED_MODEL);
    assert_eq!(starts[0]["message"]["id"], "msg_client_model_stream");
    assert_eq!(starts[0]["message"]["usage"]["input_tokens"], 12);
    // 用量记录保留上游实际返回的模型。
    let record = wait_for_usage_record(&recorder, "req_client_model_stream").await;
    assert_eq!(
        record.upstream_response_model.as_deref(),
        Some("claude-sonnet-4-6")
    );

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn external_non_stream_returns_client_model_instead_of_mapped_or_upstream_model() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    // 账号把 claude-fable-5-2 映射成 claude-opus-4-8 发出去，上游又回了 claude-sonnet-4-6。
    let fake =
        ExternalMessagesFakeServer::start(StatusCode::OK, fake_external_success_body("model-ok"))
            .await;
    let mut pool_request = create_pool_request("client-model-non-stream", 1, true);
    pool_request.base_url = fake.base_url.clone();
    pool_request.model_mapping_mode = ModelMappingMode::DirectMapping;
    pool_request.model_mapping_rules = vec![model_rule(CLIENT_REQUESTED_MODEL, "claude-opus-4-8")];
    postgres.create_account(pool_request).await.unwrap();
    let config = AccountsConfig {
        enabled: true,
        global_max_concurrent_requests: 4,
        retry_max_attempts: 0,
        ..AccountsConfig::default()
    };
    let mut route = test_route(CLIENT_REQUESTED_MODEL);
    route.client_model = Some(CLIENT_REQUESTED_MODEL.to_string());
    route.ctx.request_id = "req_client_model_non_stream".to_string();
    let recorder = Arc::new(crate::usage::UsageRecorder::new(16));
    Arc::make_mut(&mut route.services).recorder = recorder.clone();

    let response = match manager.forward_with_failover_result(config, route).await {
        AccountForwardOutcome::Response(response) => response,
        AccountForwardOutcome::FinalError(error) => {
            panic!("account dispatch should succeed: {}", error.message)
        }
    };
    assert_eq!(response.status(), StatusCode::OK);
    let body = read_response_body_text_allow_error(response).await.0;
    assert!(!body.contains("claude-sonnet-4-6"), "{body}");
    assert!(!body.contains("claude-opus-4-8"), "{body}");
    let value: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(value["model"], CLIENT_REQUESTED_MODEL);
    assert_eq!(value["content"][0]["text"], "model-ok");
    let sent: serde_json::Value = serde_json::from_slice(&fake.request_bodies()[0]).unwrap();
    assert_eq!(sent["model"], "claude-opus-4-8");
    // 记录里三个模型各归其位：调用方请求、映射后发出、上游实际返回。
    let record = wait_for_usage_record(&recorder, "req_client_model_non_stream").await;
    assert_eq!(record.model, CLIENT_REQUESTED_MODEL);
    assert_eq!(
        record.external_outbound_model.as_deref(),
        Some("claude-opus-4-8")
    );
    assert_eq!(
        record.upstream_response_model.as_deref(),
        Some("claude-sonnet-4-6")
    );

    postgres.drop_test_schema().await.unwrap();
}
