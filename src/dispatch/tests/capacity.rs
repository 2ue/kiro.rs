use super::*;

async fn assert_coordinator_local_lease_admission(breaker_open: bool) {
    let Some((mut manager, postgres)) = test_account_manager().await else {
        return;
    };
    let mut steps = vec![ExternalStreamFakeStep::delay(Duration::from_millis(500))];
    steps.extend(external_stream_success_steps(
        "msg_coordinator_admission",
        "coordinator-ok",
        10,
        1,
    ));
    let upstream = ExternalStreamFakeServer::start(steps).await;
    let mut request = create_pool_request("coordinator-admission", 1, true);
    request.base_url = upstream.base_url.clone();
    request.max_concurrent_requests = 1;
    let pool = postgres.create_account(request).await.unwrap();
    let config = AccountsConfig {
        capacity_mode: CapacityMode::Wait,
        dispatch_max_wait_secs: 10,
        ..early_commit_config_for_test()
    };
    manager.account_coordination_epoch().await.unwrap();
    let mut breaker = AccountCoordinatorBreaker::new(vec![Duration::from_secs(30)]);
    breaker.operation_semaphore = Arc::new(Semaphore::new(1));
    manager.coordinator_breaker = Arc::new(breaker);
    let redis_lease = if breaker_open {
        None
    } else {
        match manager.acquire_pool(&pool, &config).await {
            PoolAcquireResult::Acquired(lease) => {
                assert_ne!(lease.coordination_epoch, "degraded-fallback-local");
                Some(lease)
            }
            PoolAcquireResult::Unavailable(unavailable) => panic!("{unavailable:?}"),
        }
    };
    let permit = manager.coordinator_breaker.try_begin().unwrap();
    let held_permit = if breaker_open {
        permit.failure(AccountCoordinatorFailureKind::Timeout);
        None
    } else {
        Some(permit)
    };
    match manager.acquire_pool(&pool, &config).await {
        PoolAcquireResult::Unavailable(unavailable) => {
            assert!(!unavailable.exclude_pool_for_reselect);
            if breaker_open {
                assert_eq!(
                    unavailable.reason,
                    PoolCapacityWaitReason::CoordinatorUnavailable
                );
                assert_eq!(unavailable.detail, "coordinator_breaker_open");
            } else {
                assert_eq!(unavailable.reason, PoolCapacityWaitReason::Full);
                assert_eq!(unavailable.wait_for, Some(Duration::from_millis(100)));
                assert_eq!(unavailable.detail, "coordinator_admission_saturated");
            }
        }
        PoolAcquireResult::Acquired(_) => panic!("coordinator admission must be blocked"),
    }
    if !breaker_open {
        let error = manager
            .load_pool_runtime_snapshots(Platform::Claude, &[pool.id], &[])
            .await
            .err()
            .unwrap();
        assert_eq!(
            error.downcast_ref::<AccountCoordinatorOpen>().unwrap().kind,
            AccountCoordinatorOpenKind::AdmissionSaturated
        );
        let selection = manager
            .select_pool_for_route_from_snapshot(
                &Arc::new(vec![pool.clone()]),
                &HashSet::new(),
                &config,
                &test_route("claude-sonnet-4-6"),
            )
            .await;
        assert!(selection.selected_pool.is_none());
        assert_eq!(
            selection.availability.wait_reason,
            Some(PoolCapacityWaitReason::Full)
        );
        assert_eq!(
            selection.availability.wait_for,
            Some(Duration::from_millis(100))
        );
        assert!(!selection.availability.coordinator_unavailable);
        assert!(
            selection
                .availability
                .coordinator_unavailable_kind
                .is_none()
        );
        assert!(!selection.degraded_fallback_local_lease);
    }
    let saturated_before = manager
        .coordinator_breaker
        .stats
        .saturated
        .load(Ordering::Relaxed);
    let mut tasks = Vec::new();
    for index in 0..3 {
        let (route, _) = external_stream_route(
            format!("req_coordinator_admission_{breaker_open}_{index}"),
            format!("err_coordinator_admission_{breaker_open}_{index}"),
        );
        let manager = manager.clone();
        let config = config.clone();
        tasks.push(tokio::spawn(async move {
            let response = forward_early_commit(&manager, config, route).await;
            assert_eq!(response.status(), StatusCode::OK);
            let (body, error) = read_response_body_text_allow_error(response).await;
            assert_eq!(error, None);
            assert!(body.contains("coordinator-ok"), "{body}");
            assert_eq!(
                downstream_events_named(&parse_downstream_sse(&body), "message_stop").len(),
                1
            );
        }));
    }
    timeout(Duration::from_secs(5), async {
        loop {
            let observed = if breaker_open {
                upstream.snapshot() > 0
            } else {
                manager
                    .coordinator_breaker
                    .stats
                    .saturated
                    .load(Ordering::Relaxed)
                    >= saturated_before + 3
            };
            if observed {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("requests must exercise coordinator admission");
    let local_in_flight = || {
        manager.local_account_concurrency_gates[local_account_gate_shard(pool.id)]
            .lock()
            .get(&pool.id)
            .map_or(0, |gate| gate.in_flight())
    };
    if breaker_open {
        assert!(local_in_flight() > 0);
    } else {
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(upstream.snapshot(), 0);
        assert_eq!(
            local_in_flight(),
            1,
            "the held Redis lease keeps its local slot"
        );
        assert!(tasks.iter().all(|task| !task.is_finished()));
        assert!(
            manager
                .dispatch_status()
                .await
                .coordinator_admission_saturated
                >= 3
        );
        held_permit.unwrap().success();
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(
            upstream.snapshot(),
            0,
            "existing Redis lease must still reserve the account slot"
        );
        drop(redis_lease);
        timeout(Duration::from_secs(5), async {
            loop {
                if local_in_flight() == 0 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the Redis release worker returns the local account slot");
    }
    timeout(Duration::from_secs(10), async {
        for task in tasks {
            task.await.unwrap();
        }
    })
    .await
    .expect("all requests must finish within the dispatch wait budget");
    assert_eq!(upstream.snapshot(), 3);
    assert_eq!(
        upstream.concurrency.max_in_flight.load(Ordering::Acquire),
        1
    );
    assert_eq!(local_in_flight(), 0);
    assert!(
        manager
            .drain_release_intents(Duration::from_secs(5))
            .await
            .drained
    );
    postgres.drop_test_schema().await.unwrap();
}

#[test]
fn local_concurrency_gate_obeys_limit_changes_and_releases_permits() {
    let gate = Arc::new(LocalConcurrencyGate::default());
    let first = gate.try_acquire(2).unwrap();
    let second = gate.try_acquire(2).unwrap();
    assert_eq!(gate.in_flight(), 2);
    assert!(gate.try_acquire(2).is_none());
    assert!(gate.try_acquire(1).is_none());
    drop(first);
    assert!(gate.try_acquire(1).is_none());
    drop(second);
    assert_eq!(gate.in_flight(), 0);
    let permit = gate.try_acquire(1).unwrap();
    assert_eq!(gate.in_flight(), 1);
    drop(permit);
    assert_eq!(gate.in_flight(), 0);
}

#[tokio::test]
async fn redis_and_degraded_leases_share_local_account_and_global_limits() {
    let Some((mut manager, postgres)) = test_account_manager().await else {
        return;
    };
    let mut first_request = create_pool_request("shared-local-account-gate-a", 1, true);
    first_request.max_concurrent_requests = 1;
    let first_pool = postgres.create_account(first_request).await.unwrap();
    let mut second_request = create_pool_request("shared-local-account-gate-b", 1, true);
    second_request.max_concurrent_requests = 1;
    let second_pool = postgres.create_account(second_request).await.unwrap();
    let account_limited = AccountsConfig {
        global_max_concurrent_requests: 0,
        ..AccountsConfig::default()
    };

    let redis_lease = match manager.acquire_pool(&first_pool, &account_limited).await {
        PoolAcquireResult::Acquired(lease) => lease,
        PoolAcquireResult::Unavailable(unavailable) => panic!("{unavailable:?}"),
    };
    match manager.acquire_degraded_fallback_local_pool(&first_pool, &account_limited) {
        PoolAcquireResult::Unavailable(unavailable) => {
            assert_eq!(unavailable.detail, "local_account_capacity_full");
        }
        PoolAcquireResult::Acquired(_) => {
            panic!("Redis and fallback leases must share one account gate")
        }
    }
    drop(redis_lease);
    assert!(
        manager
            .drain_release_intents(Duration::from_secs(5))
            .await
            .drained
    );
    let fallback_lease =
        match manager.acquire_degraded_fallback_local_pool(&first_pool, &account_limited) {
            PoolAcquireResult::Acquired(lease) => lease,
            PoolAcquireResult::Unavailable(unavailable) => panic!("{unavailable:?}"),
        };
    match manager.acquire_pool(&first_pool, &account_limited).await {
        PoolAcquireResult::Unavailable(unavailable) => {
            assert_eq!(unavailable.detail, "local_account_capacity_full");
        }
        PoolAcquireResult::Acquired(_) => {
            panic!("fallback and Redis leases must share one account gate")
        }
    }
    drop(fallback_lease);
    assert!(
        manager
            .drain_release_intents(Duration::from_secs(5))
            .await
            .drained
    );

    let global_limited = AccountsConfig {
        global_max_concurrent_requests: 1,
        ..AccountsConfig::default()
    };
    let redis_lease = match manager.acquire_pool(&first_pool, &account_limited).await {
        PoolAcquireResult::Acquired(lease) => lease,
        PoolAcquireResult::Unavailable(unavailable) => panic!("{unavailable:?}"),
    };
    match manager.acquire_degraded_fallback_local_pool(&second_pool, &global_limited) {
        PoolAcquireResult::Unavailable(unavailable) => {
            assert_eq!(unavailable.detail, "local_global_capacity_full");
        }
        PoolAcquireResult::Acquired(_) => {
            panic!("an active lease created with no global cap remains counted after a cap change")
        }
    }
    drop(redis_lease);
    assert!(
        manager
            .drain_release_intents(Duration::from_secs(5))
            .await
            .drained
    );

    let redis_lease = match manager.acquire_pool(&first_pool, &global_limited).await {
        PoolAcquireResult::Acquired(lease) => lease,
        PoolAcquireResult::Unavailable(unavailable) => panic!("{unavailable:?}"),
    };
    match manager.acquire_degraded_fallback_local_pool(&second_pool, &global_limited) {
        PoolAcquireResult::Unavailable(unavailable) => {
            assert_eq!(unavailable.detail, "local_global_capacity_full");
        }
        PoolAcquireResult::Acquired(_) => {
            panic!("Redis and fallback leases must share one global gate")
        }
    }
    drop(redis_lease);
    assert!(
        manager
            .drain_release_intents(Duration::from_secs(5))
            .await
            .drained
    );
    let fallback_lease =
        match manager.acquire_degraded_fallback_local_pool(&first_pool, &global_limited) {
            PoolAcquireResult::Acquired(lease) => lease,
            PoolAcquireResult::Unavailable(unavailable) => panic!("{unavailable:?}"),
        };
    match manager.acquire_pool(&second_pool, &global_limited).await {
        PoolAcquireResult::Unavailable(unavailable) => {
            assert_eq!(unavailable.detail, "local_global_capacity_full");
        }
        PoolAcquireResult::Acquired(_) => {
            panic!("fallback and Redis leases must share one global gate")
        }
    }
    drop(fallback_lease);
    assert!(
        manager
            .drain_release_intents(Duration::from_secs(5))
            .await
            .drained
    );
    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test]
async fn local_capacity_rejection_does_not_complete_a_coordinator_recovery_probe() {
    let Some((mut manager, postgres)) = test_account_manager().await else {
        return;
    };
    let mut request = create_pool_request("local-capacity-keeps-recovery-probe-honest", 1, true);
    request.max_concurrent_requests = 1;
    let pool = postgres.create_account(request).await.unwrap();
    let config = AccountsConfig {
        global_max_concurrent_requests: 0,
        ..AccountsConfig::default()
    };
    let held = match manager.acquire_pool(&pool, &config).await {
        PoolAcquireResult::Acquired(lease) => lease,
        PoolAcquireResult::Unavailable(unavailable) => panic!("{unavailable:?}"),
    };

    manager.coordinator_breaker =
        Arc::new(AccountCoordinatorBreaker::new(vec![Duration::from_millis(
            1,
        )]));
    manager
        .coordinator_breaker
        .try_begin()
        .unwrap()
        .failure(AccountCoordinatorFailureKind::Timeout);
    tokio::time::sleep(Duration::from_millis(5)).await;

    match manager.acquire_pool(&pool, &config).await {
        PoolAcquireResult::Unavailable(unavailable) => {
            assert_eq!(unavailable.detail, "local_account_capacity_full");
        }
        PoolAcquireResult::Acquired(_) => {
            panic!("local capacity rejection must keep the account slot reserved")
        }
    }
    {
        let state = manager.coordinator_breaker.state.lock();
        assert!(state.open_until.is_some());
        assert!(!state.recovery_probe_in_flight);
    }
    assert_eq!(
        manager
            .coordinator_breaker
            .stats
            .recoveries
            .load(Ordering::Acquire),
        0
    );

    drop(held);
    assert!(
        manager
            .drain_release_intents(Duration::from_secs(5))
            .await
            .drained
    );
    tokio::time::sleep(Duration::from_millis(5)).await;
    let recovered = match manager.acquire_pool(&pool, &config).await {
        PoolAcquireResult::Acquired(lease) => lease,
        PoolAcquireResult::Unavailable(unavailable) => panic!("{unavailable:?}"),
    };
    assert_eq!(
        manager
            .coordinator_breaker
            .stats
            .recoveries
            .load(Ordering::Acquire),
        1
    );
    drop(recovered);
    assert!(
        manager
            .drain_release_intents(Duration::from_secs(5))
            .await
            .drained
    );
    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test]
async fn external_capacity_scheduler_error_uses_request_id_and_error_type() {
    let ctx = test_request_context(
        &Bytes::new(),
        &Bytes::new(),
        Some(MessagesRequest {
            model: "claude-sonnet-4-5-20250929".to_string(),
            max_tokens: 8,
            messages: Vec::new(),
            stream: false,
            system: None,
            tools: None,
            tool_choice: None,
            thinking: None,
            output_config: None,
            output_format: None,
            metadata: None,
            stop_sequences: None,
        }),
        "/claude/v1/messages",
        "req_external_capacity",
        "req_01capacity",
    );
    let route = DispatchRequest {
        ctx,
        shaping: Arc::new(crate::shaping::policy::ResolvedShapingPolicy {
            zero_usage_repair: Default::default(),
            reported_usage: ReportedUsageConfig::default(),
            prompt_cache_strategy_type: PromptCacheStrategyType::CurrentHighCache,
            prompt_cache_simulation_mode: PromptCacheSimulationMode::HighCache,
            prompt_cache_route_namespace: None,
            cache_ttl_mode: crate::config::CacheTtlMode::default(),
            prompt_cache_target_read_ratio: 0.98,
            prompt_cache_token_scale: 1.6,
            prompt_cache_max_simulated_input_tokens: 300_000,
            prompt_cache_cap_jitter_min_tokens: 12_000,
            prompt_cache_cap_jitter_max_tokens: 24_000,
            prompt_cache_scale_min_input_tokens: 20_000,
            prompt_cache_creation_control: PromptCacheCreationControlConfig::default(),
            prompt_cache_bounds: PromptCacheBounds::default(),
            prefix_tool_cache_policy: PrefixToolCachePolicy::default(),
            prefix_tool_plus_cache_policy: crate::config::PrefixToolPlusCachePolicy::default(),
            stable_segment_cache_policy: StableSegmentCachePolicy::default(),
            cache_hit_shaping_policy: crate::config::CacheHitShapingPolicy::disabled(),
        }),
        features: crate::dispatch::DispatchFeatureFlags {
            history_sanitize_enabled: false,
            payload_guard_external_enabled: true,
            payload_guard_initial_config: PayloadGuardConfig {
                enabled: true,
                max_bytes: 0,

                trim_history: false,
                shaping: crate::config::PayloadShapingConfig::default(),
            },
            payload_guard_retry_config: None,
        },
        effective_raw_body: Bytes::new(),
        preparation_cache: Arc::new(DispatchRequestPreparationCache::default()),
        raw_body: Bytes::new(),
        headers: HeaderMap::new(),
        client_model: None,
        request_input_tokens: 1,
        resolution: crate::common::contracts::models::ModelResolutionOutcome {
            upstream_model: None,
            source: None,
            note: None,
        },
        route_subtype: UsageRouteSubtype::Account,

        services: Arc::new(DispatchServices {
            prompt_cache: Arc::new(PromptCacheTracker::default()),
            prompt_cache_creation_controller: Arc::new(PromptCacheCreationController::default()),
            model_capabilities: Arc::new(ModelCapabilitiesCatalog::new()),
            pricing_catalog: Arc::new(PricingCatalog::new()),
            recorder: Arc::new(crate::usage::UsageRecorder::new(1)),
        }),
        stream_pre_output_hold: None,
        early_commit: None,
        first_token_latency_ms: Arc::new(AtomicU64::new(0)),
        latency_trace: Arc::new(ExternalLatencyTraceState::default()),
        payload_breakdown: None,
        payload_guard_report: None,
    };

    let (error_type, message) = external_capacity_error(PoolCapacityWaitReason::Full);
    let err = external_capacity_final_error(
        StatusCode::SERVICE_UNAVAILABLE,
        error_type,
        message,
        &route.ctx.error_id,
    );
    assert!(err.retryable);
    assert!(err.is_capacity_like());
    assert_eq!(err.route_error_type, "account_capacity_full");
    assert!(should_defer_synthetic_capacity_error_to_last_pool_error(
        &err
    ));

    let wait_timeout = external_capacity_final_error(
        StatusCode::SERVICE_UNAVAILABLE,
        "account_wait_timeout",
        "Request capacity wait timed out after 1 seconds",
        &route.ctx.error_id,
    );
    assert!(wait_timeout.retryable);
    assert!(wait_timeout.is_capacity_like());
    assert!(should_defer_synthetic_capacity_error_to_last_pool_error(
        &wait_timeout
    ));

    let deadline = external_capacity_final_error(
        StatusCode::SERVICE_UNAVAILABLE,
        "account_deadline_exceeded",
        "Request dispatch deadline exceeded",
        &route.ctx.error_id,
    );
    assert!(!deadline.retryable);
    assert!(!should_defer_synthetic_capacity_error_to_last_pool_error(
        &deadline
    ));
    let response = err.into_response(&route.ctx.request_id);

    assert_eq!(response.status().as_u16(), 529);
    assert_eq!(
        response.headers().get("request-id").unwrap(),
        "req_external_capacity"
    );
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read scheduler error body");
    let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body["error"]["type"], "overloaded_error");
    let message = body["error"]["message"].as_str().unwrap();
    // 容量满是"服务繁忙"，不是"没有及时响应"。
    assert!(message.contains(envelope::PUBLIC_ACCOUNT_UNAVAILABLE_MESSAGE));
    assert!(message.contains("request-id: req_01"));
    assert!(!message.contains("Request capacity is full"));
    assert_public_message_hides_internal_routing(message);
}

#[test]
fn external_coordinator_failure_is_not_classified_as_capacity_or_queue_full() {
    let (error_type, message) =
        external_capacity_error(PoolCapacityWaitReason::CoordinatorUnavailable);

    assert_eq!(error_type, "account_coordinator_unavailable");
    assert!(!error_type.contains("full"));
    assert!(message.contains("coordinator"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_cancelled_waiter_releases_redis_queue_lease() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let manager = Arc::new(manager);
    let config = AccountsConfig {
        enabled: true,
        capacity_mode: CapacityMode::Wait,
        max_queued_requests: 1,
        dispatch_max_wait_secs: 60,
        ..AccountsConfig::default()
    };

    let pool = postgres
        .create_account(create_pool_request("external-cancelled-waiter", 1, true))
        .await
        .unwrap();
    let held_lease = match manager.acquire_pool(&pool, &config).await {
        PoolAcquireResult::Acquired(lease) => lease,
        PoolAcquireResult::Unavailable(unavailable) => panic!(
            "account lease should be acquired before queueing: {}",
            unavailable.detail
        ),
    };

    let waiting_manager = manager.clone();
    let waiting = tokio::spawn(async move {
        waiting_manager
            .forward_with_failover_result(config, test_route("claude-sonnet-4-5"))
            .await
    });
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if manager
                .redis
                .account_dispatch_queue_size(Platform::Claude)
                .await
                .unwrap()
                == 1
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("external waiter should acquire a Redis queue lease");

    waiting.abort();
    let join_error = match waiting.await {
        Err(error) => error,
        Ok(_) => panic!("aborted external queue waiter should not finish normally"),
    };
    assert!(join_error.is_cancelled());
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if manager
                .redis
                .account_dispatch_queue_size(Platform::Claude)
                .await
                .unwrap()
                == 0
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("cancelled external waiter should release its queue lease before TTL");

    drop(held_lease);
    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn coordinator_admission_saturation_waits_instead_of_degrading_to_local_lease() {
    assert_coordinator_local_lease_admission(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn coordinator_breaker_truly_open_still_degrades_to_bounded_local_lease() {
    assert_coordinator_local_lease_admission(true).await;
}

#[tokio::test]
async fn account_coordinator_failure_fails_closed_in_fail_fast_mode_without_queue_admission() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let config = AccountsConfig {
        enabled: true,
        capacity_mode: CapacityMode::FailFast,
        max_queued_requests: 1,
        dispatch_max_wait_secs: 0,
        ..AccountsConfig::default()
    };
    let route = test_route("claude-sonnet-4-5");
    let mut queue_guard = None;
    let mut wait_started_at = None;
    let mut capacity_waiter = manager.capacity_signal(Platform::Claude).register();

    let decision = manager
        .handle_capacity_unavailable(
            &route,
            Vec::new(),
            &config,
            PoolCapacityWaitContext {
                reason: PoolCapacityWaitReason::CoordinatorUnavailable,
                wait_for: None,
                cooldown_reason: None,
                cooldown_scope: None,
                cooldown_remaining_secs: None,
                eligible_pools: 0,
                available_pools: 0,
                temporary_unavailable_pools: 0,
                coordinator_unavailable_kind: Some(PoolCoordinatorUnavailableKind::RedisError),
            },
            &mut queue_guard,
            &mut wait_started_at,
            &mut capacity_waiter,
            None,
        )
        .await;

    let ExternalCapacityDecision::FinalError(error) = decision else {
        panic!("coordinator failure must fail closed without waiting");
    };
    assert_eq!(error.route_error_type, "account_coordinator_unavailable");
    assert!(queue_guard.is_none());
    assert_eq!(
        manager
            .redis
            .account_dispatch_queue_size(Platform::Claude,)
            .await
            .unwrap(),
        0
    );

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test]
async fn account_coordinator_failure_wait_mode_retries_without_queue_admission() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let config = AccountsConfig {
        enabled: true,
        capacity_mode: CapacityMode::Wait,
        max_queued_requests: 1,
        dispatch_max_wait_secs: 1,
        ..AccountsConfig::default()
    };
    let route = test_route("claude-sonnet-4-5");
    let mut queue_guard = None;
    let mut wait_started_at = None;
    let mut capacity_waiter = manager.capacity_signal(Platform::Claude).register();

    let started = Instant::now();
    let decision = manager
        .handle_capacity_unavailable(
            &route,
            Vec::new(),
            &config,
            PoolCapacityWaitContext {
                reason: PoolCapacityWaitReason::CoordinatorUnavailable,
                wait_for: Some(Duration::from_millis(1)),
                cooldown_reason: None,
                cooldown_scope: None,
                cooldown_remaining_secs: None,
                eligible_pools: 3,
                available_pools: 0,
                temporary_unavailable_pools: 3,
                coordinator_unavailable_kind: Some(PoolCoordinatorUnavailableKind::RedisError),
            },
            &mut queue_guard,
            &mut wait_started_at,
            &mut capacity_waiter,
            None,
        )
        .await;

    assert!(
        matches!(decision, ExternalCapacityDecision::Retry),
        "coordinator failure in wait mode should retry selection"
    );
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "coordinator retry backoff should be short and bounded"
    );
    assert!(queue_guard.is_none());
    assert_eq!(
        manager
            .redis
            .account_dispatch_queue_size(Platform::Claude,)
            .await
            .unwrap(),
        0
    );

    let mut expired_wait_started_at = Some(Instant::now() - Duration::from_secs(2));
    let mut expired_waiter = manager.capacity_signal(Platform::Claude).register();
    let expired = manager
        .handle_capacity_unavailable(
            &route,
            Vec::new(),
            &config,
            PoolCapacityWaitContext {
                reason: PoolCapacityWaitReason::CoordinatorUnavailable,
                wait_for: None,
                cooldown_reason: None,
                cooldown_scope: None,
                cooldown_remaining_secs: None,
                eligible_pools: 3,
                available_pools: 0,
                temporary_unavailable_pools: 3,
                coordinator_unavailable_kind: Some(PoolCoordinatorUnavailableKind::RedisError),
            },
            &mut queue_guard,
            &mut expired_wait_started_at,
            &mut expired_waiter,
            None,
        )
        .await;
    let ExternalCapacityDecision::FinalError(error) = expired else {
        panic!("expired coordinator wait must fail closed");
    };
    assert_eq!(error.route_error_type, "account_coordinator_unavailable");
    assert!(error.retryable);

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_dispatch_deadline_is_shared_with_capacity_wait() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let config = AccountsConfig {
        enabled: true,
        capacity_mode: CapacityMode::Wait,
        max_queued_requests: 1,
        dispatch_max_wait_secs: 60,
        request_timeout_secs: 1,
        ..AccountsConfig::default()
    };
    let pool = postgres
        .create_account(create_pool_request("external-shared-deadline", 1, true))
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

    let mut route = test_route("claude-sonnet-4-5");
    Arc::get_mut(&mut route.ctx.budget)
        .unwrap()
        .set_started_at((Instant::now() - Duration::from_secs(2)).into());
    let started = Instant::now();
    let outcome = tokio::time::timeout(
        Duration::from_secs(3),
        manager.forward_with_failover_result(config, route),
    )
    .await
    .expect("expired dispatch deadline should terminate promptly");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "capacity wait must use the request's remaining deadline"
    );
    match outcome {
        AccountForwardOutcome::FinalError(error) => {
            assert_eq!(error.route_error_type, "account_deadline_exceeded");
        }
        AccountForwardOutcome::Response(_) => {
            panic!("a held pool must not produce a response after the deadline")
        }
    }

    drop(held_lease);
    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test]
async fn account_manager_distinguishes_global_capacity_from_no_pool() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let config = AccountsConfig {
        enabled: true,
        global_max_concurrent_requests: 1,
        ..Default::default()
    };

    let primary = postgres
        .create_account(create_pool_request("external-global-a", 1, true))
        .await
        .unwrap();
    let secondary = postgres
        .create_account(create_pool_request("external-global-b", 2, true))
        .await
        .unwrap();

    let lease = match manager.acquire_pool(&primary, &config).await {
        PoolAcquireResult::Acquired(lease) => lease,
        PoolAcquireResult::Unavailable(_) => panic!("primary pool lease should be acquired"),
    };

    assert!(
        manager
            .select_pool(Platform::Claude, &HashSet::new(), &config)
            .await
            .is_none()
    );
    assert!(manager.has_eligible_pool(Platform::Claude, &config).await);
    let snapshot = manager
        .pool_availability_snapshot(Platform::Claude, &HashSet::new(), &config)
        .await;
    assert_eq!(snapshot.eligible_pools, 2);
    assert_eq!(snapshot.available_pools, 0);
    assert_eq!(snapshot.temporary_unavailable_pools, 2);
    assert_eq!(snapshot.wait_reason, Some(PoolCapacityWaitReason::Full));

    drop(lease);
    let mut selected = None;
    for _ in 0..20 {
        if let Some(pool) = manager
            .select_pool(Platform::Claude, &HashSet::new(), &config)
            .await
        {
            selected = Some(pool);
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let selected = selected.expect("pool should become selectable after global lease release");
    assert!(selected.id == primary.id || selected.id == secondary.id);

    postgres.drop_test_schema().await.unwrap();
}

#[test]
fn account_skip_reason_respects_enabled_switches_and_capacity() {
    let mut config = AccountsConfig {
        enabled: false,
        ..Default::default()
    };
    let mut pool = test_pool("https://pool.example.test", true);

    assert_eq!(
        DispatchManager::skip_reason(&pool, 0, 0, 0, &config).as_deref(),
        Some("accounts_disabled")
    );

    config.enabled = true;
    pool.enabled = false;
    assert_eq!(
        DispatchManager::skip_reason(&pool, 0, 0, 0, &config).as_deref(),
        Some("disabled")
    );

    pool.enabled = true;
    assert_eq!(
        DispatchManager::skip_reason(&pool, 0, 0, 3, &config).as_deref(),
        Some("cooldown")
    );

    pool.max_concurrent_requests = 2;
    assert_eq!(
        DispatchManager::skip_reason(&pool, 2, 0, 0, &config).as_deref(),
        Some("pool_concurrency_full")
    );

    config.global_max_concurrent_requests = 4;
    assert_eq!(
        DispatchManager::skip_reason(&pool, 0, 4, 0, &config).as_deref(),
        Some("global_concurrency_full")
    );

    assert!(DispatchManager::skip_reason(&pool, 0, 3, 0, &config).is_none());
}

#[test]
fn finite_external_queue_lease_covers_wait_without_periodic_renewal() {
    for round in 1..=5 {
        let default_wait = AccountsConfig::default().effective_dispatch_max_wait_secs();
        let default_policy = account_queue_lease_policy(Some(Duration::from_secs(default_wait)));
        assert_eq!(default_wait, 60, "round {round}");
        assert_eq!(default_policy.ttl_secs, 120, "round {round}");
        assert!(!default_policy.renewal_required, "round {round}");

        let long_policy = account_queue_lease_policy(Some(Duration::from_secs(120)));
        assert_eq!(long_policy.ttl_secs, 180, "round {round}");
        assert!(!long_policy.renewal_required, "round {round}");

        let fractional_policy = account_queue_lease_policy(Some(Duration::from_millis(1501)));
        assert_eq!(fractional_policy.ttl_secs, 62, "round {round}");
        assert!(!fractional_policy.renewal_required, "round {round}");

        let unlimited_policy = account_queue_lease_policy(None);
        assert_eq!(unlimited_policy.ttl_secs, 60, "round {round}");
        assert!(unlimited_policy.renewal_required, "round {round}");
    }
}

#[tokio::test]
async fn legacy_zero_external_wait_reaches_a_bounded_final_error() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let config = AccountsConfig {
        enabled: true,
        capacity_mode: CapacityMode::Wait,
        max_queued_requests: 1,
        dispatch_max_wait_secs: 0,
        ..AccountsConfig::default()
    };
    // 0 表示“使用默认”，默认等待 60 秒（04 章）；这里把开始时间拨到 61 秒前让它立刻到期。
    assert_eq!(config.effective_dispatch_max_wait_secs(), 60);

    let route = test_route("claude-sonnet-4-5");
    let mut queue_guard = None;
    let mut wait_started_at = Some(Instant::now() - Duration::from_secs(61));
    let mut capacity_waiter = manager.capacity_signal(Platform::Claude).register();
    let decision = manager
        .handle_capacity_unavailable(
            &route,
            Vec::new(),
            &config,
            PoolCapacityWaitContext {
                reason: PoolCapacityWaitReason::Full,
                wait_for: None,
                cooldown_reason: None,
                cooldown_scope: None,
                cooldown_remaining_secs: None,
                eligible_pools: 1,
                available_pools: 0,
                temporary_unavailable_pools: 1,
                coordinator_unavailable_kind: None,
            },
            &mut queue_guard,
            &mut wait_started_at,
            &mut capacity_waiter,
            None,
        )
        .await;

    let ExternalCapacityDecision::FinalError(error) = decision else {
        panic!("legacy zero wait must terminate at the safe default deadline");
    };
    assert_eq!(error.route_error_type, "account_wait_timeout");
    // 容量等待超时属于可重试容量错误，与容量已满保持一致。
    assert!(error.retryable);
    assert!(queue_guard.is_none());

    postgres.drop_test_schema().await.unwrap();
}

#[test]
fn deleting_an_account_drops_its_dispatch_counter() {
    let counters = DispatchCounters::default();
    counters.record(7);
    counters.record(8);
    assert_eq!(counters.per_account.lock().len(), 2);
    counters.per_account.lock().remove(&7);
    assert_eq!(counters.per_account.lock().len(), 1);
    assert!(counters.per_account.lock().contains_key(&8));
}

#[tokio::test]
async fn g2_capacity_signals_and_degraded_global_permits_are_partitioned() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let claude_signal = manager.capacity_signal(Platform::Claude);
    let gemini_signal = manager.capacity_signal(Platform::Gemini);
    assert!(!Arc::ptr_eq(&claude_signal, &gemini_signal));
    let mut claude_pool = test_pool("http://127.0.0.1:9", false);
    claude_pool.id = 92001;
    claude_pool.max_concurrent_requests = 1;
    let mut gemini_pool = claude_pool.clone();
    gemini_pool.id += 1;
    gemini_pool.platform = Platform::Gemini;
    let config = AccountsConfig {
        global_max_concurrent_requests: 1,
        ..AccountsConfig::default()
    };
    let acquire = |pool: &Account| match manager.acquire_degraded_fallback_local_pool(pool, &config)
    {
        PoolAcquireResult::Acquired(lease) => lease,
        PoolAcquireResult::Unavailable(error) => panic!("{error:?}"),
    };
    let claude_lease = acquire(&claude_pool);
    let gemini_lease = acquire(&gemini_pool);
    let claude_epoch = claude_signal.capacity_epoch();
    let gemini_epoch = gemini_signal.capacity_epoch();
    drop(gemini_lease);
    assert!(gemini_signal.capacity_epoch() > gemini_epoch);
    assert_eq!(claude_signal.capacity_epoch(), claude_epoch);
    let gemini_lease = acquire(&gemini_pool);
    let gemini_epoch = gemini_signal.capacity_epoch();
    drop(claude_lease);
    assert!(claude_signal.capacity_epoch() > claude_epoch);
    assert_eq!(gemini_signal.capacity_epoch(), gemini_epoch);
    let claude_epoch = claude_signal.capacity_epoch();
    manager.notify_capacity_state_changed();
    assert!(claude_signal.capacity_epoch() > claude_epoch);
    assert!(gemini_signal.capacity_epoch() > gemini_epoch);
    drop(gemini_lease);
    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test]
async fn platform_degraded_capacity_override_releases_permits_and_wakes_waiters() {
    let Some((manager, _postgres)) = test_account_manager().await else {
        return;
    };
    let mut pool = test_pool("http://127.0.0.1:9", false);
    pool.id = 91001;
    pool.max_concurrent_requests = 1;
    let mut other_pool = pool.clone();
    other_pool.id += 1;
    let mut config = AccountsConfig {
        global_max_concurrent_requests: 3,
        ..AccountsConfig::default()
    };
    config.platforms.insert(
        Platform::Claude,
        crate::config::PlatformCapacityOverride {
            global_max_concurrent_requests: Some(1),
            max_queued_requests: None,
        },
    );
    let lease = match manager.acquire_degraded_fallback_local_pool(&pool, &config) {
        PoolAcquireResult::Acquired(lease) => lease,
        PoolAcquireResult::Unavailable(unavailable) => panic!("{unavailable:?}"),
    };
    match manager.acquire_degraded_fallback_local_pool(&other_pool, &config) {
        PoolAcquireResult::Unavailable(unavailable) => {
            assert_eq!(unavailable.detail, "local_global_capacity_full");
        }
        PoolAcquireResult::Acquired(_) => panic!("platform override must bound degraded capacity"),
    }
    let signal = manager.capacity_signal(Platform::Claude);
    let epoch = signal.capacity_epoch();
    let mut waiter = signal.register();
    *manager.selection_runtime_snapshot.lock() = Some(CachedSelectionRuntimeSnapshot {
        key: SelectionRuntimeSnapshotKey {
            platform: Platform::Claude,
            pool_ids: vec![pool.id],
            models: vec![],
        },
        snapshots: vec![],
        expires_at: Instant::now() + Duration::from_secs(30),
    });
    drop(lease);
    assert!(
        !manager.local_account_concurrency_gates[local_account_gate_shard(pool.id)]
            .lock()
            .contains_key(&pool.id),
        "idle account gates should be reclaimed before waiters are notified"
    );
    assert!(manager.selection_runtime_snapshot.lock().is_none());
    assert!(signal.capacity_epoch() > epoch);
    timeout(Duration::from_secs(1), waiter.wait_for_change())
        .await
        .unwrap();
    let reacquired = match manager.acquire_degraded_fallback_local_pool(&pool, &config) {
        PoolAcquireResult::Acquired(lease) => lease,
        PoolAcquireResult::Unavailable(unavailable) => panic!("{unavailable:?}"),
    };
    drop(reacquired);
    config
        .platforms
        .get_mut(&Platform::Claude)
        .unwrap()
        .global_max_concurrent_requests = Some(0);
    let first = manager.acquire_degraded_fallback_local_pool(&pool, &config);
    let second = manager.acquire_degraded_fallback_local_pool(&other_pool, &config);
    assert!(matches!(first, PoolAcquireResult::Acquired(_)));
    assert!(matches!(second, PoolAcquireResult::Acquired(_)));
}
