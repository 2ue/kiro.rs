use super::*;

#[test]
fn external_payload_guard_retry_route_trims_and_disables_second_retry() {
    for round in 1..=5 {
        let mut route = test_route("claude-sonnet-4-6");
        // Trimming is measured against an 8 KB body: keep the system prompt at its short size.
        if let Some(payload) =
            crate::platform::claude::request_cache::test_support::payload_mut(&mut route.ctx.facts)
        {
            payload.system.as_mut().unwrap()[0].text =
                "You are a careful coding assistant. ".repeat(180);
        }
        let mut messages = Vec::new();
        for idx in 0..32 {
            messages.push(Message {
                role: "user".to_string(),
                content: serde_json::json!(format!(
                    "round {round} history {} {}",
                    idx,
                    "x".repeat(700)
                )),
            });
            messages.push(Message {
                role: "assistant".to_string(),
                content: serde_json::json!([{
                    "type": "text",
                    "text": format!("round {round} answer {} {}", idx, "y".repeat(500)),
                }]),
            });
        }
        messages.push(Message {
            role: "user".to_string(),
            content: serde_json::json!(format!("current question round {round}")),
        });
        crate::platform::claude::request_cache::test_support::payload_mut(&mut route.ctx.facts)
            .unwrap()
            .messages = messages;
        refresh_test_route_derived_state(&mut route);
        let original_input_tokens = route.request_input_tokens;
        let body = serde_json::to_string(
            crate::platform::claude::request_cache::test_support::payload(&route.ctx.facts)
                .unwrap(),
        )
        .expect("serialize route payload");
        route.raw_body = Bytes::from(body);
        route.features.payload_guard_retry_config = Some(PayloadGuardConfig {
            enabled: true,
            max_bytes: 8_000,

            trim_history: true,
            shaping: crate::config::PayloadShapingConfig::default(),
        });
        let err = classify_external_error(
            StatusCode::BAD_REQUEST,
            Bytes::from_static(br#"{"error":{"message":"Context window is full"}}"#),
            HeaderMap::new(),
            &AccountsConfig::default(),
        );

        assert!(should_retry_external_payload_guard(&route, &err));
        let retry_route = external_payload_guard_retry_route(&route).expect("retry route");

        assert!(
            retry_route.effective_raw_body.len() <= 8_000,
            "round {round}"
        );
        assert!(
            retry_route.features.payload_guard_retry_config.is_none(),
            "round {round}"
        );
        assert!(
            retry_route
                .payload_guard_report
                .as_ref()
                .is_some_and(|report| report.trimmed_history_entries > 0),
            "round {round}"
        );
        assert_eq!(
            crate::platform::claude::request_cache::test_support::payload(&retry_route.ctx.facts)
                .unwrap()
                .messages
                .last()
                .unwrap()
                .content,
            serde_json::json!(format!("current question round {round}"))
        );

        let retry_payload =
            crate::platform::claude::request_cache::test_support::payload(&retry_route.ctx.facts)
                .expect("retry payload");
        let retry_input_tokens = count_external_route_input_tokens(retry_payload);
        assert_eq!(
            retry_route.request_input_tokens, retry_input_tokens,
            "round {round}: retry route token estimate must match its trimmed payload"
        );
        assert!(
            retry_input_tokens < original_input_tokens,
            "round {round}: retry tokens {retry_input_tokens} must be below original {original_input_tokens}"
        );
        let body_payload: MessagesRequest = serde_json::from_slice(&retry_route.effective_raw_body)
            .expect("retry body remains a Messages request");
        assert_eq!(
            serde_json::to_value(body_payload).unwrap(),
            serde_json::to_value(retry_payload).unwrap(),
            "round {round}: retry raw body and typed payload must remain identical"
        );

        let mut pool = test_pool("http://pool.example.com", false);
        pool.usage_projection_mode = UsageProjectionMode::CurrentPathPolicy;
        let projection = projection_context(&retry_route, &pool, 0)
            .unwrap_or_else(|| panic!("round {round}: retry usage projection"));
        assert_eq!(
            projection.raw_input_tokens, retry_input_tokens,
            "round {round}: usage projection must use the trimmed request estimate"
        );
        assert!(
            projection.prompt_cache_profile.is_some(),
            "round {round}: retry payload should build a prompt-cache profile"
        );
        let projected = maybe_project_non_stream_usage(
            Bytes::from_static(
                br#"{"type":"message","usage":{"input_tokens":100000,"output_tokens":1,"cache_creation_input_tokens":0,"cache_read_input_tokens":0}}"#,
            ),
            Some(&projection),
        );
        assert_eq!(
            projected.usage_capture.request_input_tokens,
            Some(retry_input_tokens),
            "round {round}: projected usage must carry the trimmed request estimate"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_bad_request_model_unavailable_fails_over_without_same_pool_replay() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let failing = ExternalMessagesFakeServer::start(
        StatusCode::BAD_REQUEST,
        fake_external_error_body("No available channel for model claude-sonnet-4-6"),
    )
    .await;
    let succeeding =
        ExternalMessagesFakeServer::start(StatusCode::OK, fake_external_success_body("400-ok"))
            .await;
    create_messages_pool(
        &postgres,
        "bad-request-model-unavailable-primary",
        1,
        &failing.base_url,
    )
    .await;
    create_messages_pool(
        &postgres,
        "bad-request-model-unavailable-secondary",
        2,
        &succeeding.base_url,
    )
    .await;

    let config = AccountsConfig {
        enabled: true,
        global_max_concurrent_requests: 8,
        retry_max_attempts: 2,
        same_pool_retry_count: 3,
        same_pool_retry_status_codes: vec![StatusCode::BAD_REQUEST.as_u16()],
        same_pool_retry_delay_ms: 1,
        ..AccountsConfig::default()
    };
    let mut route = test_route("claude-sonnet-4-6");
    route.ctx.request_id = "req_bad_request_model_unavailable".to_string();
    route.ctx.error_id = "err_bad_request_model_unavailable".to_string();
    replace_test_route_budget(&mut route, Arc::new(InferenceAttemptBudget::new(4)));

    let response = match timeout(
        Duration::from_secs(3),
        manager.forward_with_failover_result(config, route),
    )
    .await
    .expect("400 model-unavailable failover should finish")
    {
        AccountForwardOutcome::Response(response) => response,
        AccountForwardOutcome::FinalError(error) => {
            panic!("400 model-unavailable should fail over to the next pool: {error:?}")
        }
    };
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        failing.snapshot(),
        1,
        "model-unavailable must not replay the same pool even when 400 is listed"
    );
    assert_eq!(succeeding.snapshot(), 1);

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_cross_pool_retry_status_codes_can_stop_failover() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let failing = ExternalMessagesFakeServer::start(
        StatusCode::BAD_GATEWAY,
        fake_external_error_body("temporary upstream failure"),
    )
    .await;
    let succeeding =
        ExternalMessagesFakeServer::start(StatusCode::OK, fake_external_success_body("unused"))
            .await;
    create_messages_pool(
        &postgres,
        "cross-pool-status-filter-primary",
        1,
        &failing.base_url,
    )
    .await;
    create_messages_pool(
        &postgres,
        "cross-pool-status-filter-secondary",
        2,
        &succeeding.base_url,
    )
    .await;

    let config = AccountsConfig {
        enabled: true,
        global_max_concurrent_requests: 8,
        retry_max_attempts: 2,
        retry_status_codes: vec![StatusCode::TOO_MANY_REQUESTS.as_u16()],
        same_pool_retry_count: 0,
        ..AccountsConfig::default()
    };
    let mut route = test_route("claude-sonnet-4-6");
    route.ctx.request_id = "req_cross_pool_status_filter".to_string();
    route.ctx.error_id = "err_cross_pool_status_filter".to_string();
    replace_test_route_budget(&mut route, Arc::new(InferenceAttemptBudget::new(4)));

    let outcome = timeout(
        Duration::from_secs(3),
        manager.forward_with_failover_result(config, route),
    )
    .await
    .expect("cross-pool status filtering should finish");
    assert!(
        matches!(outcome, AccountForwardOutcome::FinalError(_)),
        "a status excluded from cross-pool retry must fail without switching pools"
    );
    assert_eq!(failing.snapshot(), 1);
    assert_eq!(succeeding.snapshot(), 0);

    postgres.drop_test_schema().await.unwrap();
}

#[test]
fn account_default_retry_attempts_cover_eligible_pools_and_payload_guard_retry() {
    assert_eq!(
        PoolAvailabilitySnapshot {
            eligible_pools: 0,
            ..PoolAvailabilitySnapshot::default()
        }
        .default_retry_attempts(false),
        1
    );
    assert_eq!(
        PoolAvailabilitySnapshot {
            eligible_pools: 2,
            ..PoolAvailabilitySnapshot::default()
        }
        .default_retry_attempts(false),
        2
    );
    assert_eq!(
        PoolAvailabilitySnapshot {
            eligible_pools: 2,
            ..PoolAvailabilitySnapshot::default()
        }
        .default_retry_attempts(true),
        3
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_dispatch_uses_shared_request_deadline_before_pool_timeout() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let config = AccountsConfig {
        enabled: true,
        capacity_mode: CapacityMode::Wait,
        max_queued_requests: 1,
        dispatch_max_wait_secs: 60,
        request_timeout_secs: 60,
        ..AccountsConfig::default()
    };
    let pool = postgres
        .create_account(create_pool_request(
            "external-shared-request-deadline",
            1,
            true,
        ))
        .await
        .unwrap();
    let held_lease = match manager.acquire_pool(&pool, &config).await {
        PoolAcquireResult::Acquired(lease) => lease,
        PoolAcquireResult::Unavailable(unavailable) => {
            panic!(
                "account lease should be held before waiting: {}",
                unavailable.detail
            )
        }
    };

    let route = test_route("claude-sonnet-4-5");
    route
        .ctx
        .budget
        .set_dispatch_deadline_after(Duration::from_millis(50));
    let started = Instant::now();
    let outcome = tokio::time::timeout(
        Duration::from_secs(2),
        manager.forward_with_failover_result(config, route),
    )
    .await
    .expect("shared request deadline should terminate capacity wait");
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "shared deadline should win over the configured 60 second pool timeout"
    );
    match outcome {
        AccountForwardOutcome::FinalError(error) => {
            assert_eq!(error.route_error_type, "account_deadline_exceeded");
        }
        AccountForwardOutcome::Response(_) => {
            panic!("a held pool must not produce a response after the shared deadline")
        }
    }

    drop(held_lease);
    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test]
async fn account_model_unavailable_cooldown_is_model_scoped_and_does_not_queue() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let config = AccountsConfig {
        enabled: true,
        capacity_mode: CapacityMode::Wait,
        max_queued_requests: 1,
        model_unavailable_cooldown_mode: ModelUnavailableCooldownMode::Model,
        ..AccountsConfig::default()
    };
    let pool = postgres
        .create_account(create_pool_request("external-model-cooldown", 1, true))
        .await
        .unwrap();
    let route_a = test_route("claude-opus-4-8");
    let route_b = test_route("claude-sonnet-4-6");
    manager
        .mark_pool_model_cooldowns(
            pool.id,
            Duration::from_secs(30),
            "model_unavailable".to_string(),
            &route_a.model_cooldown_candidates(),
        )
        .await;

    let unavailable_for_a = manager
        .select_pool_for_route(&HashSet::new(), &config, &route_a)
        .await;
    assert!(unavailable_for_a.selected_pool.is_none());
    assert_eq!(
        unavailable_for_a.availability.wait_reason,
        Some(PoolCapacityWaitReason::ModelUnavailable)
    );
    assert_eq!(
        unavailable_for_a.availability.cooldown_scope,
        Some(PoolCooldownScope::Model)
    );
    assert_eq!(
        unavailable_for_a.availability.cooldown_reason.as_deref(),
        Some("model_unavailable")
    );

    let mut queue_guard = None;
    let mut wait_started_at = None;
    let mut capacity_waiter = manager.capacity_signal(Platform::Claude).register();
    let decision = manager
        .handle_capacity_unavailable(
            &route_a,
            Vec::new(),
            &config,
            unavailable_for_a.availability.capacity_context(),
            &mut queue_guard,
            &mut wait_started_at,
            &mut capacity_waiter,
            None,
        )
        .await;
    let ExternalCapacityDecision::FinalError(error) = decision else {
        panic!("model_unavailable cooldown must fail fast instead of queueing");
    };
    assert_eq!(error.route_error_type, "model_unavailable");
    assert!(queue_guard.is_none());
    assert_eq!(
        manager
            .redis
            .account_dispatch_queue_size(Platform::Claude,)
            .await
            .unwrap(),
        0
    );

    let available_for_b = manager
        .select_pool_for_route(&HashSet::new(), &config, &route_b)
        .await;
    assert!(available_for_b.selected_pool.is_some());
    assert_eq!(available_for_b.availability.available_pools, 1);

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_non_stream_response_after_dispatch_deadline_is_not_cut_off() {
    // 调度截止时间只管排队；已发出的非流式请求要按 requestTimeoutSecs 等完。
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let (url, server) = spawn_test_raw_http_response(
        StatusCode::OK,
        TestRawHttpBody::DelayedFixed(
            Duration::from_millis(1_200),
            br#"{"id":"msg_slow","type":"message","role":"assistant","model":"claude-sonnet-4-6","content":[{"type":"text","text":"slow-ok"}],"stop_reason":"end_turn","usage":{"input_tokens":5,"output_tokens":2}}"#.to_vec(),
        ),
    )
    .await;
    create_messages_pool(&postgres, "slow-non-stream", 1, &url).await;
    let config = AccountsConfig {
        enabled: true,
        retry_max_attempts: 1,
        same_pool_retry_count: 0,
        request_timeout_secs: 10,
        ..AccountsConfig::default()
    };
    // 冷启动不属于本用例要验证的已发送响应等待时间。
    let warm_pools = manager.load_authoritative_pool_snapshot().await.unwrap();
    let warm_pool_ids = warm_pools.iter().map(|pool| pool.id).collect::<Vec<_>>();
    for runtime in manager
        .load_selection_runtime_snapshots(
            Platform::Claude,
            &warm_pool_ids,
            &["claude-sonnet-4-6".to_string()],
        )
        .await
        .unwrap()
    {
        runtime.unwrap();
    }
    let route = test_route("claude-sonnet-4-6");
    route
        .ctx
        .budget
        .set_dispatch_deadline_after(Duration::from_millis(300));
    let response = match timeout(
        Duration::from_secs(8),
        manager.forward_with_failover_result(config, route),
    )
    .await
    .expect("slow non-stream response should finish within the request timeout")
    {
        AccountForwardOutcome::Response(response) => response,
        AccountForwardOutcome::FinalError(error) => {
            panic!("the dispatch deadline must not cut off a request already sent: {error:?}")
        }
    };
    let (body, stream_error) = read_response_body_text_allow_error(response).await;
    assert_eq!(stream_error, None);
    assert!(body.contains("slow-ok"), "{body}");
    let _ = server.await;
    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_not_found_invalid_model_uses_default_cross_pool_retry_status_codes() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let failing = ExternalMessagesFakeServer::start(
        StatusCode::NOT_FOUND,
        fake_external_error_body("Invalid model ID. Please select a different model to continue."),
    )
    .await;
    let succeeding =
        ExternalMessagesFakeServer::start(StatusCode::OK, fake_external_success_body("404-ok"))
            .await;
    create_messages_pool(
        &postgres,
        "not-found-model-default-retry-primary",
        1,
        &failing.base_url,
    )
    .await;
    create_messages_pool(
        &postgres,
        "not-found-model-default-retry-secondary",
        2,
        &succeeding.base_url,
    )
    .await;

    let config = AccountsConfig {
        enabled: true,
        global_max_concurrent_requests: 8,
        retry_max_attempts: 2,
        same_pool_retry_count: 0,
        ..AccountsConfig::default()
    };
    let mut route = test_route("claude-sonnet-4-6");
    route.ctx.request_id = "req_not_found_model_default_retry".to_string();
    route.ctx.error_id = "err_not_found_model_default_retry".to_string();
    replace_test_route_budget(&mut route, Arc::new(InferenceAttemptBudget::new(4)));

    let response = match timeout(
        Duration::from_secs(3),
        manager.forward_with_failover_result(config, route),
    )
    .await
    .expect("not found invalid-model failover should finish")
    {
        AccountForwardOutcome::Response(response) => response,
        AccountForwardOutcome::FinalError(error) => {
            panic!("404 invalid-model should fail over to the next pool: {error:?}")
        }
    };
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(failing.snapshot(), 1);
    assert_eq!(succeeding.snapshot(), 1);

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_bare_not_found_fails_over_to_the_next_pool() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let failing = ExternalMessagesFakeServer::start(
        StatusCode::NOT_FOUND,
        fake_external_error_body("not found"),
    )
    .await;
    let succeeding = ExternalMessagesFakeServer::start(
        StatusCode::OK,
        fake_external_success_body("bare-404-ok"),
    )
    .await;
    create_messages_pool(&postgres, "bare-not-found-primary", 1, &failing.base_url).await;
    create_messages_pool(
        &postgres,
        "bare-not-found-secondary",
        2,
        &succeeding.base_url,
    )
    .await;

    let config = AccountsConfig {
        enabled: true,
        global_max_concurrent_requests: 8,
        retry_max_attempts: 2,
        same_pool_retry_count: 0,
        ..AccountsConfig::default()
    };
    let mut route = test_route("claude-sonnet-4-6");
    route.ctx.request_id = "req_bare_not_found_failover".to_string();
    route.ctx.error_id = "err_bare_not_found_failover".to_string();
    replace_test_route_budget(&mut route, Arc::new(InferenceAttemptBudget::new(4)));

    let response = match timeout(
        Duration::from_secs(3),
        manager.forward_with_failover_result(config, route),
    )
    .await
    .expect("bare 404 failover should finish")
    {
        AccountForwardOutcome::Response(response) => response,
        AccountForwardOutcome::FinalError(error) => {
            panic!("bare 404 from a misconfigured account must fail over: {error:?}")
        }
    };
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(failing.snapshot(), 1);
    assert_eq!(succeeding.snapshot(), 1);

    postgres.drop_test_schema().await.unwrap();
}

#[test]
fn account_retry_boundary_cross_pool_separates_route_errors_from_protocol_and_request_errors() {
    let mut config = AccountsConfig {
        retry_status_codes: vec![StatusCode::BAD_GATEWAY.as_u16()],
        retry_on_protocol_error: false,
        retry_on_network_error: false,
        ..AccountsConfig::default()
    };

    let mapping_miss = AccountError {
        status: Some(StatusCode::BAD_GATEWAY),
        message: "account #1 requires model mapping match, but no rule matched model sonnet"
            .to_string(),
        retryable: true,
        auto_disable_reason: None,
        cooldown: Some((Duration::ZERO, "model_mapping_miss".to_string())),
        protocol_error: None,
        raw_upstream_error: None,
    };
    assert!(retry_pipeline::should_retry_cross_pool(
        &config,
        &mapping_miss
    ));

    let model_unavailable_400 = AccountError {
        status: Some(StatusCode::BAD_REQUEST),
        message: "external upstream model is unavailable".to_string(),
        retryable: true,
        auto_disable_reason: None,
        cooldown: Some((Duration::from_secs(30), "model_unavailable".to_string())),
        protocol_error: None,
        raw_upstream_error: None,
    };
    assert!(retry_pipeline::should_retry_cross_pool(
        &config,
        &model_unavailable_400
    ));

    let model_unavailable_without_cooldown = AccountError {
        cooldown: None,
        ..model_unavailable_400.clone()
    };
    assert!(retry_pipeline::should_retry_cross_pool(
        &config,
        &model_unavailable_without_cooldown
    ));

    let ordinary_bad_request = AccountError {
        status: Some(StatusCode::BAD_REQUEST),
        message: "external upstream rejected the request".to_string(),
        retryable: false,
        auto_disable_reason: None,
        cooldown: None,
        protocol_error: None,
        raw_upstream_error: None,
    };
    assert!(!retry_pipeline::should_retry_cross_pool(
        &config,
        &ordinary_bad_request
    ));

    let protocol_error = AccountError {
        status: Some(StatusCode::OK),
        message: "external upstream returned an unexpected response shape".to_string(),
        retryable: true,
        auto_disable_reason: None,
        cooldown: Some((Duration::from_secs(1), "protocol_error".to_string())),
        protocol_error: Some("unexpected_response_shape"),
        raw_upstream_error: None,
    };
    assert!(!retry_pipeline::should_retry_cross_pool(
        &config,
        &protocol_error
    ));
    config.retry_on_protocol_error = true;
    assert!(retry_pipeline::should_retry_cross_pool(
        &config,
        &protocol_error
    ));
}

#[test]
fn account_retry_boundary_same_pool_limit_caps_to_one_and_rejects_terminal_errors() {
    let mut config = AccountsConfig {
        same_pool_retry_count: 3,
        same_pool_retry_status_codes: vec![401, 403, 429, 500, 502, 503, 504],
        ..AccountsConfig::default()
    };

    let retryable_server_error = AccountError {
        status: Some(StatusCode::BAD_GATEWAY),
        message: "temporary upstream failure".to_string(),
        retryable: true,
        auto_disable_reason: None,
        cooldown: Some((Duration::from_secs(10), "server_error".to_string())),
        protocol_error: None,
        raw_upstream_error: None,
    };
    let terminal_auth_error = AccountError {
        status: Some(StatusCode::FORBIDDEN),
        message: "security lock".to_string(),
        retryable: true,
        auto_disable_reason: Some("security_lock".to_string()),
        cooldown: Some((Duration::from_secs(10), "security_lock".to_string())),
        protocol_error: None,
        raw_upstream_error: None,
    };
    let terminal_quota_error = AccountError {
        status: Some(StatusCode::PAYMENT_REQUIRED),
        message: "quota exhausted".to_string(),
        retryable: true,
        auto_disable_reason: Some("quota_exhausted".to_string()),
        cooldown: Some((Duration::from_secs(10), "quota_exhausted".to_string())),
        protocol_error: None,
        raw_upstream_error: None,
    };

    assert_eq!(
        retry_pipeline::same_pool_retry_limit(&config, &retryable_server_error),
        1,
        "server errors must be capped to one same-pool retry"
    );
    assert_eq!(
        retry_pipeline::same_pool_retry_limit(&config, &terminal_auth_error),
        0,
        "security lock should not retry the same pool"
    );
    assert_eq!(
        retry_pipeline::same_pool_retry_limit(&config, &terminal_quota_error),
        0,
        "quota exhaustion should not retry the same pool"
    );

    config.same_pool_retry_status_codes = vec![StatusCode::TOO_MANY_REQUESTS.as_u16()];
    let rate_limit_error = AccountError {
        status: Some(StatusCode::TOO_MANY_REQUESTS),
        message: "rate limit".to_string(),
        retryable: true,
        auto_disable_reason: None,
        cooldown: Some((Duration::from_secs(4), "rate_limit".to_string())),
        protocol_error: None,
        raw_upstream_error: None,
    };
    assert_eq!(
        retry_pipeline::same_pool_retry_limit(&config, &rate_limit_error),
        1,
        "rate limit may retry once on the same pool, not more"
    );

    let model_mapping_miss = AccountError {
        status: Some(StatusCode::BAD_GATEWAY),
        message: "account #1 requires model mapping match, but no rule matched model sonnet"
            .to_string(),
        retryable: true,
        auto_disable_reason: None,
        cooldown: Some((Duration::ZERO, "model_mapping_miss".to_string())),
        protocol_error: None,
        raw_upstream_error: None,
    };
    assert_eq!(
        retry_pipeline::same_pool_retry_limit(&config, &model_mapping_miss),
        0,
        "a pool-local mapping miss must not replay the same pool"
    );

    let model_unavailable = AccountError {
        status: Some(StatusCode::BAD_REQUEST),
        message: "external upstream model is unavailable".to_string(),
        retryable: true,
        auto_disable_reason: None,
        cooldown: Some((Duration::from_secs(30), "model_unavailable".to_string())),
        protocol_error: None,
        raw_upstream_error: None,
    };
    assert_eq!(
        retry_pipeline::same_pool_retry_limit(&config, &model_unavailable),
        0,
        "model-unavailable responses must not replay the same pool"
    );
}

#[tokio::test]
async fn account_retryable_final_error_uses_gateway_error_envelope() {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    let body = Bytes::from_static(
        br#"{"error":{"type":"rate_limit_error","message":"slow down"},"type":"error"}"#,
    );

    let err = classify_external_error(
        StatusCode::TOO_MANY_REQUESTS,
        body.clone(),
        headers,
        &AccountsConfig::default(),
    );
    assert!(err.retryable);
    assert_eq!(error_type_for_external_error(&err), "rate_limit");

    let response = external_final_error_from_error(None, Vec::new(), &err, "req_01gatewayerror")
        .into_response("req_gateway");

    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(
        response
            .headers()
            .get(HeaderName::from_static("x-error-id"))
            .and_then(|value| value.to_str().ok())
            .is_some_and(|error_id| error_id.starts_with("req_01"))
    );
    let actual = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read external final retryable body");
    let value: serde_json::Value = serde_json::from_slice(&actual).expect("json envelope");
    assert_eq!(value["error"]["type"], "rate_limit_error");
    let message = value["error"]["message"].as_str().unwrap();
    assert!(message.contains(envelope::PUBLIC_RATE_LIMIT_MESSAGE));
    assert!(message.contains("request-id: req_01"));
    assert!(!message.contains("slow down"));
    assert!(!message.contains("rate_limit_error"));
    assert_public_message_hides_internal_routing(message);
    assert_eq!(value["request_id"], "req_gateway");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_same_pool_retry_is_capped_to_one_before_cross_pool_failover() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let failing = ExternalMessagesFakeServer::start(
        StatusCode::BAD_GATEWAY,
        fake_external_error_body("temporary upstream failure"),
    )
    .await;
    let succeeding =
        ExternalMessagesFakeServer::start(StatusCode::OK, fake_external_success_body("capped-ok"))
            .await;
    create_messages_pool(&postgres, "same-pool-capped-primary", 1, &failing.base_url).await;
    create_messages_pool(
        &postgres,
        "same-pool-capped-secondary",
        2,
        &succeeding.base_url,
    )
    .await;

    let config = AccountsConfig {
        enabled: true,
        global_max_concurrent_requests: 8,
        retry_max_attempts: 2,
        same_pool_retry_count: 3,
        same_pool_retry_status_codes: vec![StatusCode::BAD_GATEWAY.as_u16()],
        same_pool_retry_delay_ms: 1,
        ..AccountsConfig::default()
    };
    let mut route = test_route("claude-sonnet-4-6");
    route.ctx.request_id = "req_same_pool_retry_capped".to_string();
    route.ctx.error_id = "err_same_pool_retry_capped".to_string();
    replace_test_route_budget(&mut route, Arc::new(InferenceAttemptBudget::new(6)));

    let response = match timeout(
        Duration::from_secs(3),
        manager.forward_with_failover_result(config, route),
    )
    .await
    .expect("capped same-pool failover should finish")
    {
        AccountForwardOutcome::Response(response) => response,
        AccountForwardOutcome::FinalError(error) => {
            panic!("capped same-pool retry should still fail over: {error:?}")
        }
    };
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        failing.snapshot(),
        2,
        "same-pool retry must be capped to one even when config allows more"
    );
    assert_eq!(succeeding.snapshot(), 1);

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_same_pool_retry_precedes_cross_pool_failover_for_configured_status() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let failing = ExternalMessagesFakeServer::start(
        StatusCode::BAD_GATEWAY,
        fake_external_error_body("temporary upstream failure"),
    )
    .await;
    let succeeding =
        ExternalMessagesFakeServer::start(StatusCode::OK, fake_external_success_body("retry-ok"))
            .await;
    create_messages_pool(
        &postgres,
        "same-pool-before-failover-primary",
        1,
        &failing.base_url,
    )
    .await;
    create_messages_pool(
        &postgres,
        "same-pool-before-failover-secondary",
        2,
        &succeeding.base_url,
    )
    .await;

    let config = AccountsConfig {
        enabled: true,
        global_max_concurrent_requests: 8,
        retry_max_attempts: 2,
        same_pool_retry_count: 1,
        same_pool_retry_status_codes: vec![StatusCode::BAD_GATEWAY.as_u16()],
        same_pool_retry_delay_ms: 1,
        ..AccountsConfig::default()
    };
    let mut route = test_route("claude-sonnet-4-6");
    route.ctx.request_id = "req_same_pool_before_failover".to_string();
    route.ctx.error_id = "err_same_pool_before_failover".to_string();
    replace_test_route_budget(&mut route, Arc::new(InferenceAttemptBudget::new(4)));

    let response = match timeout(
        Duration::from_secs(3),
        manager.forward_with_failover_result(config, route),
    )
    .await
    .expect("same-pool retry failover should finish")
    {
        AccountForwardOutcome::Response(response) => response,
        AccountForwardOutcome::FinalError(error) => {
            panic!("configured retryable status should reach secondary pool: {error:?}")
        }
    };
    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), 1024 * 1024)
        .await
        .expect("read retry success body");
    assert!(
        body.windows(b"retry-ok".len())
            .any(|window| window == b"retry-ok")
    );
    assert_eq!(
        failing.snapshot(),
        2,
        "configured status should retry the selected pool before switching"
    );
    assert_eq!(
        succeeding.snapshot(),
        1,
        "secondary pool should be tried after same-pool retry is exhausted"
    );

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_same_pool_retry_runs_even_when_pool_attempt_budget_is_one_for_five_rounds() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let failing = ExternalMessagesFakeServer::start(
        StatusCode::BAD_GATEWAY,
        fake_external_error_body("temporary upstream failure"),
    )
    .await;
    create_messages_pool(&postgres, "same-pool-budget-primary", 1, &failing.base_url).await;

    let config = AccountsConfig {
        enabled: true,
        global_max_concurrent_requests: 4,
        retry_max_attempts: 1,
        same_pool_retry_count: 1,
        same_pool_retry_status_codes: vec![StatusCode::BAD_GATEWAY.as_u16()],
        same_pool_retry_delay_ms: 1,
        ..AccountsConfig::default()
    };
    let mut route = test_route("claude-sonnet-4-6");
    route.ctx.request_id = "req_same_pool_retry_budget".to_string();
    route.ctx.error_id = "err_same_pool_retry_budget".to_string();
    replace_test_route_budget(&mut route, Arc::new(InferenceAttemptBudget::new(4)));

    let outcome = timeout(
        Duration::from_secs(3),
        manager.forward_with_failover_result(config, route),
    )
    .await
    .expect("same-pool retry should finish");
    assert!(
        matches!(outcome, AccountForwardOutcome::FinalError(_)),
        "single permanently failing pool should still end with a final error"
    );
    assert_eq!(
        failing.snapshot(),
        2,
        "same-pool retry must not be blocked by the one-pool cross-pool attempt budget"
    );

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_same_pool_retry_skips_statuses_not_in_config() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let failing = ExternalMessagesFakeServer::start(
        StatusCode::BAD_GATEWAY,
        fake_external_error_body("temporary upstream failure"),
    )
    .await;
    let succeeding = ExternalMessagesFakeServer::start(
        StatusCode::OK,
        fake_external_success_body("no-same-pool-retry-ok"),
    )
    .await;
    create_messages_pool(
        &postgres,
        "same-pool-status-filter-primary",
        1,
        &failing.base_url,
    )
    .await;
    create_messages_pool(
        &postgres,
        "same-pool-status-filter-secondary",
        2,
        &succeeding.base_url,
    )
    .await;

    let config = AccountsConfig {
        enabled: true,
        global_max_concurrent_requests: 8,
        retry_max_attempts: 2,
        same_pool_retry_count: 3,
        same_pool_retry_status_codes: vec![StatusCode::TOO_MANY_REQUESTS.as_u16()],
        same_pool_retry_delay_ms: 1,
        ..AccountsConfig::default()
    };
    let mut route = test_route("claude-sonnet-4-6");
    route.ctx.request_id = "req_same_pool_status_filter".to_string();
    route.ctx.error_id = "err_same_pool_status_filter".to_string();
    replace_test_route_budget(&mut route, Arc::new(InferenceAttemptBudget::new(4)));

    let response = match timeout(
        Duration::from_secs(3),
        manager.forward_with_failover_result(config, route),
    )
    .await
    .expect("status-filtered failover should finish")
    {
        AccountForwardOutcome::Response(response) => response,
        AccountForwardOutcome::FinalError(error) => {
            panic!("unconfigured status should switch pools without same-pool retry: {error:?}")
        }
    };
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        failing.snapshot(),
        1,
        "status not listed in 同池重试状态码 must not retry the same pool"
    );
    assert_eq!(succeeding.snapshot(), 1);

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_terminal_account_error_skips_same_pool_retry_and_fails_over() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let failing = ExternalMessagesFakeServer::start(
        StatusCode::UNAUTHORIZED,
        fake_external_error_body("invalid token"),
    )
    .await;
    let succeeding =
        ExternalMessagesFakeServer::start(StatusCode::OK, fake_external_success_body("auth-ok"))
            .await;
    create_messages_pool(
        &postgres,
        "terminal-account-error-primary",
        1,
        &failing.base_url,
    )
    .await;
    create_messages_pool(
        &postgres,
        "terminal-account-error-secondary",
        2,
        &succeeding.base_url,
    )
    .await;

    let config = AccountsConfig {
        enabled: true,
        global_max_concurrent_requests: 8,
        retry_max_attempts: 2,
        same_pool_retry_count: 3,
        same_pool_retry_status_codes: vec![StatusCode::UNAUTHORIZED.as_u16()],
        same_pool_retry_delay_ms: 1,
        ..AccountsConfig::default()
    };
    let mut route = test_route("claude-sonnet-4-6");
    route.ctx.request_id = "req_terminal_account_error".to_string();
    route.ctx.error_id = "err_terminal_account_error".to_string();
    replace_test_route_budget(&mut route, Arc::new(InferenceAttemptBudget::new(4)));

    let response = match timeout(
        Duration::from_secs(3),
        manager.forward_with_failover_result(config, route),
    )
    .await
    .expect("terminal account failover should finish")
    {
        AccountForwardOutcome::Response(response) => response,
        AccountForwardOutcome::FinalError(error) => {
            panic!("terminal account error should fail over to the next pool: {error:?}")
        }
    };
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        failing.snapshot(),
        1,
        "auth errors should cool down and fail over instead of retrying the same account"
    );
    assert_eq!(succeeding.snapshot(), 1);

    postgres.drop_test_schema().await.unwrap();
}

#[test]
fn inference_attempt_rejection_keeps_attempt_list_empty_and_public_error_masked() {
    for round in 0..5 {
        let mut route = test_route("claude-sonnet-4-5");
        route.ctx.error_id = format!("req_01mask{round}");
        let error = external_attempt_rejection_final_error(&route, Vec::new());

        assert!(error.attempts.is_empty());
        assert_eq!(error.pool_id, None);
        assert_eq!(error.pool_name, None);
        assert_eq!(error.route_error_type, "inference_attempt_policy");
        let public_message = error.public_message(&route.ctx.error_id);
        assert_public_message_hides_internal_routing(&public_message);
        assert!(!public_message.contains("attempt"));
        assert!(!public_message.contains("pool"));
    }
}

#[test]
fn inference_attempt_rejection_never_creates_pool_cooldown_for_five_rounds() {
    for _ in 0..5 {
        for rejection in [
            InferenceAttemptRejection::Exhausted,
            InferenceAttemptRejection::ReservedForFallback,
            InferenceAttemptRejection::DownstreamCommitted,
        ] {
            let error = ExternalForwardError::dispatch_rejected(
                AccountError {
                    status: Some(StatusCode::SERVICE_UNAVAILABLE),
                    message: "dispatch unavailable".to_string(),
                    retryable: false,
                    auto_disable_reason: None,
                    cooldown: None,
                    protocol_error: None,
                    raw_upstream_error: None,
                },
                Some("claude-sonnet-4-5".to_string()),
                rejection,
            );

            assert_eq!(error.attempt_rejection, Some(rejection));
            assert!(!error.err.retryable);
            assert!(error.err.cooldown.is_none());
            assert!(error.err.auto_disable_reason.is_none());
        }
    }
}

#[test]
fn raw_failover_shares_tool_and_usage_projection_parsing_across_pools() {
    // Long enough, with a cache breakpoint, for non-streaming usage projection to apply.
    let raw = serde_json::json!({
        "model": "claude-sonnet-4-5",
        "max_tokens": 128,
        "system": [{
            "type": "text",
            "text": "You are a careful coding assistant. ".repeat(200),
            "cache_control": {"type": "ephemeral"}
        }],
        "messages": [
            {"role": "assistant", "content": [{"type": "tool_use", "id": "toolu_1", "name": "Bash", "input": {}}]},
            {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "toolu_1", "content": "ok"}]}
        ],
        "tools": [{"name": "Bash", "description": "run", "input_schema": {"type": "object"}}],
        "stream": false,
        "metadata": {"user_id": "raw-cache-session"}
    })
    .to_string();
    let route = raw_test_route(raw.as_bytes());

    for pool_id in 1..=8 {
        let mut pool = test_pool("https://example.com/v1", true);
        pool.id = pool_id;

        pool.usage_projection_mode = UsageProjectionMode::CurrentPathPolicy;

        let names = external_route_known_tool_names(&route);
        assert!(names.iter().any(|name| name == "Bash"));
        let projection = projection_context(&route, &pool, 0).expect("usage projection");
        let expected_credential_key = format!("account:{pool_id}");
        assert_eq!(
            projection.credential_key.as_deref(),
            Some(expected_credential_key.as_str())
        );
    }

    let counts = route.preparation_operation_counts();
    assert_eq!(counts.raw_payload_parses, 1);
    assert_eq!(counts.known_tool_name_builds, 1);
    assert_eq!(counts.usage_projection_builds, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_pre_output_failure_fails_over_past_the_shared_dispatch_deadline() {
    // The shared dispatch deadline (~15s) bounds queueing; a pool that errors after a long
    // silent wait must still fail over instead of ending the request with that error.
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let slow_failing = ExternalStreamFakeServer::start(vec![
        ExternalStreamFakeStep::delay(Duration::from_millis(1_500)),
        ExternalStreamFakeStep::chunk(external_sse_error("late upstream failure")),
    ])
    .await;
    let healthy = ExternalStreamFakeServer::start(external_stream_success_steps(
        "msg_after_deadline",
        "after-deadline",
        222,
        6,
    ))
    .await;
    create_messages_pool(&postgres, "deadline-failing", 1, &slow_failing.base_url).await;
    create_messages_pool(&postgres, "deadline-healthy", 10, &healthy.base_url).await;

    let request_id = "req_pre_output_past_deadline";
    let (route, recorder) = external_stream_route(request_id, "err_pre_output_past_deadline");
    route
        .ctx
        .budget
        .set_dispatch_deadline_after(Duration::from_millis(500));
    let mut config = external_stream_config_for_test();
    config.stream_idle_timeout_secs = 30;
    let response = match timeout(
        Duration::from_secs(10),
        manager.forward_with_failover_result(config, route),
    )
    .await
    .expect("failover should finish")
    {
        AccountForwardOutcome::Response(response) => response,
        AccountForwardOutcome::FinalError(error) => {
            panic!(
                "a pre-output failure after the dispatch deadline must still fail over: {error:?}"
            )
        }
    };
    let (body, stream_error) = read_response_body_text_allow_error(response).await;
    assert_eq!(stream_error, None);
    assert!(body.contains("after-deadline"), "{body}");
    assert_eq!(slow_failing.snapshot(), 1);
    assert_eq!(healthy.snapshot(), 1);
    assert_eq!(
        usage_record_for_request(&recorder, request_id).status,
        UsageRecordStatus::Success
    );

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_retry_send_timeout_uses_remaining_dispatch_deadline() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let (slow_502_url, slow_502_server) = spawn_test_raw_http_response(
        StatusCode::BAD_GATEWAY,
        TestRawHttpBody::DelayedFixed(
            Duration::from_millis(1200),
            br#"{"error":{"message":"upstream returned 502 after edge wait"}}"#.to_vec(),
        ),
    )
    .await;
    let (stalled_url, stalled_server) = spawn_test_raw_http_response(
        StatusCode::OK,
        TestRawHttpBody::StallBeforeHeaders(Duration::from_secs(5)),
    )
    .await;
    let pool_a = create_messages_pool(&postgres, "deadline-slow-502", 1, &slow_502_url).await;
    let pool_b = create_messages_pool(&postgres, "deadline-stalled-next", 10, &stalled_url).await;
    let config = AccountsConfig {
        enabled: true,
        retry_max_attempts: 2,
        // 只验证跨池重试共享 dispatch deadline，不覆盖默认启用的同池重试。
        same_pool_retry_count: 0,
        request_timeout_secs: 2,
        server_error_cooldown_secs: 1,
        network_error_cooldown_secs: 1,

        ..AccountsConfig::default()
    };
    let recorder = Arc::new(crate::usage::UsageRecorder::new(4));
    let mut route = test_route("claude-sonnet-4-6");
    route.ctx.request_id = "req_retry_uses_remaining_deadline".to_string();
    route.ctx.error_id = "err_retry_uses_remaining_deadline".to_string();
    Arc::make_mut(&mut route.services).recorder = recorder.clone();

    let started = Instant::now();
    let outcome = timeout(
        Duration::from_secs(4),
        manager.forward_with_failover_result(config, route),
    )
    .await
    .expect("remaining dispatch deadline should cap the second send");
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_millis(2800),
        "second attempt must not consume a full extra request timeout; got {elapsed:?}"
    );
    let AccountForwardOutcome::FinalError(error) = outcome else {
        panic!("both failing pools must return a final error");
    };
    assert_eq!(error.attempts.len(), 2);
    assert_eq!(error.attempts[0].pool_id, pool_a.id);
    assert_eq!(error.attempts[0].status, Some(502));
    assert_eq!(
        error.attempts[0].error_type.as_deref(),
        Some("server_error")
    );
    assert_eq!(error.attempts[1].pool_id, pool_b.id);
    assert_eq!(error.attempts[1].status, None);
    assert_eq!(
        error.attempts[1].error_type.as_deref(),
        Some("network_error")
    );
    assert!(
        error.attempts[1].duration_ms < 1500,
        "second send should use the remaining request deadline, got {}ms",
        error.attempts[1].duration_ms
    );

    let record = usage_record_for_request(&recorder, "req_retry_uses_remaining_deadline");
    assert_eq!(record.status, UsageRecordStatus::Error);
    assert_eq!(record.external_attempts.len(), 2);
    assert_eq!(record.external_attempts[0].status, Some(502));
    assert_eq!(record.external_attempts[1].status, None);
    assert!(record.external_attempts[0].raw_upstream_error.is_some());
    assert!(record.external_attempts[1].raw_upstream_error.is_none());

    slow_502_server
        .await
        .expect("delayed 502 server should exit");
    stalled_server.abort();
    let _ = stalled_server.await;
    postgres.drop_test_schema().await.unwrap();
}
