use super::*;

async fn run_external_coordinator_perf_round(
    manager: Arc<DispatchManager>,
    direct_redis: Arc<RedisStore>,
    config: Arc<AccountsConfig>,
    route: Arc<DispatchRequest>,
    requests: usize,
    concurrency: usize,
) -> Vec<Result<Duration, String>> {
    let authoritative_pools = match manager.load_authoritative_pool_snapshot().await {
        Ok(pools) => pools,
        Err(unavailable) => {
            return vec![
                Err(format!(
                    "PostgreSQL selection unavailable before Redis perf round: {}",
                    unavailable.kind.as_str()
                ));
                requests
            ];
        }
    };
    futures::stream::iter(0..requests)
        .map(|_| {
            let manager = manager.clone();
            let authoritative_pools = authoritative_pools.clone();
            let direct_redis = direct_redis.clone();
            let config = config.clone();
            let route = route.clone();
            async move {
                let started = Instant::now();
                let selection = manager
                    .select_pool_for_route_from_snapshot(
                        &authoritative_pools,
                        &HashSet::new(),
                        &config,
                        &route,
                    )
                    .await;
                let pool = selection.selected_pool.ok_or_else(|| {
                    format!(
                        "selection unavailable: coordinator={}, available={}, temporary={}",
                        selection.availability.coordinator_unavailable,
                        selection.availability.available_pools,
                        selection.availability.temporary_unavailable_pools
                    )
                })?;
                let lease = match manager.acquire_pool_for_route(&pool, &config, &route).await {
                    PoolAcquireResult::Acquired(lease) => lease,
                    PoolAcquireResult::Unavailable(unavailable) => {
                        return Err(format!("acquire unavailable: {}", unavailable.detail));
                    }
                };
                let lease_id = lease.lease_id.clone();
                lease.disarm();
                let released = direct_redis
                    .release_account_confirmed_lease(Platform::Claude, pool.id, &lease_id)
                    .await
                    .map_err(|err| format!("direct release failed: {err}"))?;
                if !released {
                    return Err("direct release did not find the confirmed lease".to_string());
                }
                Ok(started.elapsed())
            }
        })
        .buffer_unordered(concurrency.max(1))
        .collect()
        .await
}

fn external_perf_process_rss_kib() -> Option<u64> {
    let output = std::process::Command::new("ps")
        .args(["-o", "rss=", "-p", &std::process::id().to_string()])
        .output()
        .ok()?;
    String::from_utf8(output.stdout).ok()?.trim().parse().ok()
}

fn external_perf_open_fd_count() -> Option<usize> {
    std::fs::read_dir("/dev/fd")
        .ok()
        .map(|entries| entries.count())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_atomic_acquire_honors_pool_cooldown_and_fails_closed_on_bad_state() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let config = AccountsConfig {
        enabled: true,
        model_unavailable_cooldown_mode: ModelUnavailableCooldownMode::Model,
        ..AccountsConfig::default()
    };
    let pool = postgres
        .create_account(create_pool_request("external-atomic-cooldown", 1, true))
        .await
        .unwrap();
    let cooldown_key = format!("account:{}:cooldown", pool.id);
    let route = test_route("claude-sonnet-4-6");
    let model_cooldown_candidates = route.model_cooldown_candidates();

    for round in 0..5 {
        manager
            .mark_pool_cooldown(pool.id, Duration::from_secs(30), "rate_limit".to_string())
            .await;
        let blocked = manager.acquire_pool(&pool, &config).await;
        let PoolAcquireResult::Unavailable(blocked) = blocked else {
            panic!("round {round}: active pool cooldown must block atomic acquire");
        };
        assert_eq!(blocked.reason, PoolCapacityWaitReason::Cooldown);
        assert_eq!(blocked.detail, "cooldown_during_atomic_acquire");
        assert!(blocked.wait_for.is_some());
        let cleared = manager.clear_pool_cooldowns(pool.id).await.unwrap();
        assert!(
            cleared >= 1,
            "round {round}: clearing pool cooldown should delete at least one Redis key"
        );
        let cleared_snapshot = manager
            .load_pool_runtime_snapshot(pool.id, &model_cooldown_candidates)
            .await
            .unwrap();
        assert_eq!(
            cleared_snapshot.pool_cooldown_remaining_secs, 0,
            "round {round}: cleared pool cooldown must be absent from the runtime snapshot"
        );
        assert!(
            cleared_snapshot.model_cooldown.is_none(),
            "round {round}: clearing pool cooldown should also clear model cooldown state"
        );

        let before_model_race = manager
            .load_pool_runtime_snapshot(pool.id, &model_cooldown_candidates)
            .await
            .unwrap();
        assert!(
            before_model_race.model_cooldown.is_none(),
            "round {round}: selection snapshot should precede the model cooldown write"
        );
        manager
            .mark_pool_model_cooldowns(
                pool.id,
                Duration::from_secs(30),
                "model_unavailable".to_string(),
                &model_cooldown_candidates,
            )
            .await;
        let model_blocked = manager
            .acquire_pool_with_model_cooldowns(&pool, &config, &model_cooldown_candidates)
            .await;
        let PoolAcquireResult::Unavailable(model_blocked) = model_blocked else {
            panic!("round {round}: model cooldown race must block atomic acquire");
        };
        assert_eq!(
            model_blocked.reason,
            PoolCapacityWaitReason::ModelUnavailable
        );
        assert_eq!(model_blocked.detail, "model_cooldown_during_atomic_acquire");
        assert_eq!(
            manager.pool_runtime_snapshot(pool.id).await.unwrap().0,
            0,
            "round {round}: rejected model cooldown race must not occupy a lease"
        );
        let cleared = manager.clear_pool_cooldowns(pool.id).await.unwrap();
        assert!(
            cleared >= 1,
            "round {round}: clearing model cooldown should delete at least one Redis key"
        );
        let cleared_snapshot = manager
            .load_pool_runtime_snapshot(pool.id, &model_cooldown_candidates)
            .await
            .unwrap();
        assert_eq!(cleared_snapshot.pool_cooldown_remaining_secs, 0);
        assert!(
            cleared_snapshot.model_cooldown.is_none(),
            "round {round}: cleared model cooldown must be absent from the runtime snapshot"
        );

        manager
            .redis
            .set_json(&cooldown_key, &"not-a-cooldown-state", 30)
            .await
            .unwrap();
        let malformed = manager
            .scan_pool_availability_uncached(
                Platform::Claude,
                &HashSet::new(),
                &config,
                true,
                None,
                None,
            )
            .await;
        assert!(malformed.selected_pool.is_none());
        assert!(malformed.availability.coordinator_unavailable);
        assert_eq!(
            malformed.availability.wait_reason,
            Some(PoolCapacityWaitReason::CoordinatorUnavailable)
        );
        manager.redis.del(&cooldown_key).await.unwrap();

        let lease = match manager.acquire_pool(&pool, &config).await {
            PoolAcquireResult::Acquired(lease) => lease,
            PoolAcquireResult::Unavailable(unavailable) => {
                panic!(
                    "round {round}: acquire should recover: {}",
                    unavailable.detail
                )
            }
        };
        drop(lease);
        let drained = manager.drain_release_intents(Duration::from_secs(5)).await;
        assert!(drained.drained, "round {round}: release task should drain");
    }

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_confirmed_heartbeat_keeps_lease_alive_past_max_age_for_five_rounds() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let config = AccountsConfig {
        enabled: true,
        global_max_concurrent_requests: 1,
        ..AccountsConfig::default()
    };
    let pool = postgres
        .create_account(create_pool_request("external-heartbeat-max-age", 1, true))
        .await
        .unwrap();
    let max_age = Duration::from_millis(900);
    let cooldown_keys = vec![format!("account:{}:cooldown", pool.id)];

    for round in 0..5 {
        let lease = match manager
            .acquire_pool_with_model_cooldowns_and_max_age(&pool, &config, &[], max_age)
            .await
        {
            PoolAcquireResult::Acquired(lease) => lease,
            PoolAcquireResult::Unavailable(unavailable) => {
                panic!("round {round}: {}", unavailable.detail)
            }
        };
        tokio::time::sleep(Duration::from_millis(1_350)).await;
        let snapshot = manager
            .redis
            .account_coordinator_snapshot(
                Platform::Claude,
                pool.id,
                Some(max_age),
                &cooldown_keys,
                &lease.coordination_epoch,
            )
            .await
            .unwrap();
        assert_eq!(
            snapshot.capacity,
            crate::storage::redis::AccountCapacityState {
                pool_in_flight_requests: 1,
                global_in_flight_requests: 1,
            },
            "round {round}: heartbeat must keep the confirmed lease alive past max_age"
        );
        assert!(
            lease
                .heartbeat
                .as_ref()
                .unwrap()
                .state
                .attempts
                .load(Ordering::Relaxed)
                >= 2,
            "round {round}: expected repeated direct heartbeat feedback"
        );
        drop(lease);
        let drained = manager.drain_release_intents(Duration::from_secs(5)).await;
        assert!(drained.drained, "round {round}: release must drain");
    }

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn account_coordinator_admission_bounds_10k_simultaneous_first_timeout_wave_for_five_rounds()
{
    let Ok(toxiproxy_api) = std::env::var("CLAUDE_POOL_TEST_TOXIPROXY_API") else {
        eprintln!("跳过 coordinator 首波压力测试：未设置 CLAUDE_POOL_TEST_TOXIPROXY_API");
        return;
    };
    let proxy_name =
        std::env::var("CLAUDE_POOL_TEST_TOXIPROXY_NAME").unwrap_or_else(|_| "redis".to_string());
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let pool = postgres
        .create_account(create_pool_request("external-breaker-first-wave", 1, true))
        .await
        .unwrap();
    let config = AccountsConfig {
        enabled: true,
        ..AccountsConfig::default()
    };
    let pool_ids = vec![pool.id];
    let excluded = HashSet::new();
    let client = reqwest::Client::new();
    let toxic_base = format!(
        "{}/proxies/{}/toxics",
        toxiproxy_api.trim_end_matches('/'),
        proxy_name
    );

    for round in 0..5 {
        manager.redis.reset_account_hot_path_round_trips();
        let saturated_before = manager.selection_saturated.load(Ordering::Acquire);
        let toxic_name = format!("external-breaker-first-wave-{round}");
        let install = client
            .post(&toxic_base)
            .json(&json!({
                "name": toxic_name.clone(),
                "type": "latency",
                "stream": "downstream",
                "toxicity": 1.0,
                "attributes": { "latency": 2200, "jitter": 0 },
            }))
            .send()
            .await
            .unwrap();
        assert!(install.status().is_success(), "round {round}: {install:?}");

        let first_wave = futures::future::join_all((0..10_000).map(|_| {
            manager.scan_pool_availability_uncached(
                Platform::Claude,
                &excluded,
                &config,
                true,
                None,
                None,
            )
        }))
        .await;
        let remove = client
            .delete(format!("{toxic_base}/{toxic_name}"))
            .send()
            .await
            .unwrap();
        assert!(remove.status().is_success(), "round {round}: {remove:?}");
        assert!(
            first_wave.iter().all(|selection| {
                selection.selected_pool.is_none()
                    && (selection.availability.coordinator_unavailable
                        || (selection.availability.wait_reason
                            == Some(PoolCapacityWaitReason::Full)
                            && selection.availability.wait_for == Some(Duration::from_millis(100))
                            && !selection.degraded_fallback_local_lease))
            }),
            "round {round}: the injected first timeout wave must fail closed"
        );
        let redis_attempts = manager.redis.account_hot_path_round_trips();
        assert!(redis_attempts > 0, "round {round}");
        assert!(
            redis_attempts <= ACCOUNT_COORDINATOR_MAX_IN_FLIGHT as u64,
            "round {round}: first-wave Redis attempts {redis_attempts} exceeded the hard cap"
        );
        assert!(
            manager
                .selection_saturated
                .load(Ordering::Acquire)
                .saturating_sub(saturated_before)
                >= (10_000 - ACCOUNT_COORDINATOR_MAX_IN_FLIGHT) as u64,
            "round {round}: excess requests must be rejected before spawning Redis work"
        );

        tokio::time::sleep(Duration::from_millis(1_250)).await;
        let attempts_before_recovery = manager.redis.account_hot_path_round_trips();
        let recovery_race = futures::future::join_all(
            (0..128).map(|_| manager.load_pool_runtime_snapshots(Platform::Claude, &pool_ids, &[])),
        )
        .await;
        assert_eq!(
            recovery_race.iter().filter(|result| result.is_ok()).count(),
            1,
            "round {round}: exactly one recovery probe must succeed"
        );
        assert_eq!(
            manager.redis.account_hot_path_round_trips(),
            attempts_before_recovery + 1,
            "round {round}: the recovery race must add exactly one Redis attempt"
        );
        for recovery_probe in 0..5 {
            let recovered = manager
                .scan_pool_availability_uncached(
                    Platform::Claude,
                    &excluded,
                    &config,
                    true,
                    None,
                    None,
                )
                .await;
            assert_eq!(
                recovered.selected_pool.map(|pool| pool.id),
                Some(pool.id),
                "round {round}, recovery probe {recovery_probe}"
            );
        }
    }

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn account_coordinator_breaker_bounds_10k_failures_and_single_recovery_probe_for_five_rounds()
{
    let Ok(toxiproxy_api) = std::env::var("CLAUDE_POOL_TEST_TOXIPROXY_API") else {
        eprintln!("跳过 coordinator breaker 压力测试：未设置 CLAUDE_POOL_TEST_TOXIPROXY_API");
        return;
    };
    let proxy_name =
        std::env::var("CLAUDE_POOL_TEST_TOXIPROXY_NAME").unwrap_or_else(|_| "redis".to_string());
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let pool = postgres
        .create_account(create_pool_request("external-breaker-burst", 1, true))
        .await
        .unwrap();
    let pool_ids = vec![pool.id];
    let client = reqwest::Client::new();
    let toxic_base = format!(
        "{}/proxies/{}/toxics",
        toxiproxy_api.trim_end_matches('/'),
        proxy_name
    );

    for round in 0..5 {
        manager.redis.reset_account_hot_path_round_trips();
        let toxic_name = format!("external-breaker-burst-{round}");
        let install = client
            .post(&toxic_base)
            .json(&json!({
                "name": toxic_name.clone(),
                "type": "reset_peer",
                "stream": "downstream",
                "toxicity": 1.0,
                "attributes": { "timeout": 0 },
            }))
            .send()
            .await
            .unwrap();
        assert!(install.status().is_success(), "round {round}: {install:?}");

        assert!(
            manager
                .load_pool_runtime_snapshots(Platform::Claude, &pool_ids, &[])
                .await
                .is_err(),
            "round {round}: injected Redis failure must open the breaker"
        );
        let remove = client
            .delete(format!("{toxic_base}/{toxic_name}"))
            .send()
            .await
            .unwrap();
        assert!(remove.status().is_success(), "round {round}: {remove:?}");
        assert_eq!(manager.redis.account_hot_path_round_trips(), 1);

        let fail_fast = futures::future::join_all(
            (0..10_000)
                .map(|_| manager.load_pool_runtime_snapshots(Platform::Claude, &pool_ids, &[])),
        )
        .await;
        assert!(
            fail_fast.iter().all(|result| result
                .as_ref()
                .is_err_and(|err| err.to_string().contains("coordinator breaker is open"))),
            "round {round}: every request inside the open window must fail fast"
        );
        assert_eq!(
            manager.redis.account_hot_path_round_trips(),
            1,
            "round {round}: 10k fail-fast requests must not amplify Redis operations"
        );

        tokio::time::sleep(Duration::from_millis(1_050)).await;
        let recovery_race = futures::future::join_all(
            (0..128).map(|_| manager.load_pool_runtime_snapshots(Platform::Claude, &pool_ids, &[])),
        )
        .await;
        assert_eq!(
            recovery_race.iter().filter(|result| result.is_ok()).count(),
            1,
            "round {round}: exactly one recovery probe may reach Redis"
        );
        assert_eq!(
            manager.redis.account_hot_path_round_trips(),
            2,
            "round {round}: recovery race must add exactly one Redis RTT"
        );

        for recovery_probe in 0..5 {
            let recovered = manager
                .load_pool_runtime_snapshots(Platform::Claude, &pool_ids, &[])
                .await
                .unwrap();
            assert_eq!(recovered.len(), 1, "round {round}, {recovery_probe}");
            assert!(recovered[0].is_ok(), "round {round}, {recovery_probe}");
        }
        assert_eq!(
            manager.redis.account_hot_path_round_trips(),
            7,
            "round {round}: five healthy probes must each use one batch RTT"
        );
    }

    assert!(
        manager
            .coordinator_breaker
            .stats
            .fail_fast
            .load(Ordering::Relaxed)
            >= 5 * (10_000 + 127)
    );
    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test]
async fn account_coordinator_breaker_single_probe_and_cancellation_recover_for_five_rounds() {
    for round in 0..5 {
        let breaker = Arc::new(AccountCoordinatorBreaker::new(vec![
            Duration::from_millis(15),
            Duration::from_millis(30),
            Duration::from_millis(60),
        ]));
        let stale_success = breaker.try_begin().expect("closed breaker must admit");
        breaker
            .try_begin()
            .expect("closed breaker must admit concurrent operation")
            .failure(AccountCoordinatorFailureKind::Timeout);
        stale_success.success();

        for _ in 0..64 {
            assert!(
                breaker.try_begin().is_err(),
                "round {round}: stale success must not close a newer failure generation"
            );
        }
        tokio::time::sleep(Duration::from_millis(20)).await;

        let cancelled_probe = breaker
            .try_begin()
            .expect("round must admit exactly one recovery probe");
        for _ in 0..64 {
            assert_eq!(
                breaker.try_begin().err().unwrap().kind,
                AccountCoordinatorOpenKind::BreakerOpen,
                "round {round}: concurrent recovery probes must fail fast"
            );
        }
        drop(cancelled_probe);
        assert!(
            breaker.try_begin().is_err(),
            "round {round}: cancelled probe must re-arm a bounded retry window"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;

        breaker
            .try_begin()
            .expect("cancelled probe must not permanently occupy recovery")
            .success();
        for _ in 0..5 {
            breaker
                .try_begin()
                .expect("successful probe must close the breaker")
                .success();
        }

        assert_eq!(breaker.stats.failures.load(Ordering::Relaxed), 1);
        assert_eq!(breaker.stats.recovery_probes.load(Ordering::Relaxed), 2);
        assert_eq!(breaker.stats.cancelled_probes.load(Ordering::Relaxed), 1);
        assert_eq!(breaker.stats.recoveries.load(Ordering::Relaxed), 1);
        assert!(breaker.stats.fail_fast.load(Ordering::Relaxed) >= 129);
    }
}

#[test]
fn account_coordinator_breaker_uses_bounded_exponential_backoff() {
    let breaker = AccountCoordinatorBreaker::default();
    let expected = [1, 2, 4, 8, 16, 30, 30, 30];
    for (failure_count, expected_secs) in expected.into_iter().enumerate() {
        assert_eq!(
            breaker.backoff_for_failure(failure_count + 1),
            Duration::from_secs(expected_secs)
        );
    }
}

#[test]
fn account_coordinator_admission_saturation_preserves_typed_error_without_opening_breaker() {
    let breaker = Arc::new(AccountCoordinatorBreaker {
        operation_semaphore: Arc::new(Semaphore::new(1)),
        ..Default::default()
    });
    let permit = breaker.try_begin().unwrap();
    let open = breaker.try_begin().err().unwrap();
    assert_eq!(open.kind, AccountCoordinatorOpenKind::AdmissionSaturated);
    assert_eq!(open.retry_after, Duration::from_millis(100));
    let error = anyhow::Error::new(open);
    assert_eq!(
        error.downcast_ref::<AccountCoordinatorOpen>().unwrap().kind,
        AccountCoordinatorOpenKind::AdmissionSaturated
    );
    assert_eq!(
        error.to_string(),
        "account coordinator admission saturated; retry after 100ms"
    );
    assert!(breaker.state.lock().open_until.is_none());
    assert_eq!(breaker.stats.failures.load(Ordering::Relaxed), 0);
    permit.failure(AccountCoordinatorFailureKind::Timeout);
    let open = breaker.try_begin().err().unwrap();
    assert_eq!(open.kind, AccountCoordinatorOpenKind::BreakerOpen);
    assert!(open.to_string().contains("coordinator breaker is open"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_coordinator_clean_startup_has_no_recovery_barrier_for_five_rounds() {
    for round in 0..5 {
        let Some((manager, postgres)) = test_account_manager().await else {
            return;
        };
        let existing: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM coordination_epochs WHERE scope = $1")
                .bind(ACCOUNT_COORDINATION_SCOPE)
                .fetch_one(postgres.pool())
                .await
                .unwrap();
        assert_eq!(existing, 0, "round {round}: test schema must start clean");

        let started = Instant::now();
        let epoch = manager.account_coordination_epoch().await.unwrap();
        let first_start_elapsed = started.elapsed();
        assert!(!epoch.is_empty(), "round {round}");
        assert!(
            first_start_elapsed < Duration::from_secs(2),
            "round {round}: clean startup unexpectedly waited for recovery: {first_start_elapsed:?}"
        );
        assert_eq!(
            manager
                .redis
                .account_coordinator_guard_state_for_epoch(&epoch)
                .await
                .unwrap(),
            AccountCoordinatorGuardState::Ready {
                coordination_epoch: epoch.clone(),
            },
            "round {round}: clean startup must not install a recovery barrier"
        );

        let authority: (String, String) = sqlx::query_as(
            "SELECT redis_run_id, coordination_epoch FROM coordination_epochs WHERE scope = $1",
        )
        .bind(ACCOUNT_COORDINATION_SCOPE)
        .fetch_one(postgres.pool())
        .await
        .unwrap();
        assert_eq!(authority.1, epoch, "round {round}");
        assert!(
            !authority.0.is_empty(),
            "round {round}: authority must persist the Redis run id"
        );

        let peer = DispatchManager::new(postgres.clone(), manager.redis.clone());
        let peer_started = Instant::now();
        let peer_epoch = peer.account_coordination_epoch().await.unwrap();
        assert_eq!(
            peer_epoch, epoch,
            "round {round}: peer rotated a clean epoch"
        );
        assert!(
            peer_started.elapsed() < Duration::from_secs(2),
            "round {round}: peer startup unexpectedly waited for recovery"
        );
        let rows: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM coordination_epochs WHERE scope = $1")
                .bind(ACCOUNT_COORDINATION_SCOPE)
                .fetch_one(postgres.pool())
                .await
                .unwrap();
        assert_eq!(rows, 1, "round {round}");
        postgres.drop_test_schema().await.unwrap();
    }
}

#[test]
fn account_coordinator_first_failure_wave_has_a_hard_in_flight_cap_for_five_rounds() {
    for round in 0..5 {
        let breaker = Arc::new(AccountCoordinatorBreaker::default());
        let mut admitted = Vec::with_capacity(ACCOUNT_COORDINATOR_MAX_IN_FLIGHT);
        for _ in 0..ACCOUNT_COORDINATOR_MAX_IN_FLIGHT {
            admitted.push(
                breaker
                    .try_begin()
                    .expect("operations up to the hard cap must be admitted"),
            );
        }
        for _ in 0..10_000 {
            assert_eq!(
                breaker.try_begin().err().unwrap().kind,
                AccountCoordinatorOpenKind::AdmissionSaturated,
                "round {round}: operations above the hard cap must not create waiting tasks"
            );
        }
        assert_eq!(
            breaker.stats.saturated.load(Ordering::Relaxed),
            10_000,
            "round {round}"
        );
        assert_eq!(breaker.operation_semaphore.available_permits(), 0);
        for permit in admitted {
            permit.success();
        }
        assert_eq!(
            breaker.operation_semaphore.available_permits(),
            ACCOUNT_COORDINATOR_MAX_IN_FLIGHT
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_heartbeat_redis_faults_fail_closed_before_prune_and_recover_five_of_five() {
    let Ok(toxiproxy_api) = std::env::var("CLAUDE_POOL_TEST_TOXIPROXY_API") else {
        eprintln!("跳过 heartbeat Redis 故障测试：未设置 CLAUDE_POOL_TEST_TOXIPROXY_API");
        return;
    };
    let Ok(direct_redis_url) = std::env::var("CLAUDE_POOL_TEST_REDIS_DIRECT_URL") else {
        eprintln!("跳过 heartbeat Redis 故障测试：未设置 CLAUDE_POOL_TEST_REDIS_DIRECT_URL");
        return;
    };
    let proxy_name =
        std::env::var("CLAUDE_POOL_TEST_TOXIPROXY_NAME").unwrap_or_else(|_| "redis".to_string());
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let mut direct_redis_config = Config::default();
    direct_redis_config.redis.url = Some(direct_redis_url);
    direct_redis_config.redis.key_prefix = manager.redis.key_prefix_for_test();
    let direct_redis = RedisStore::connect(&direct_redis_config).await.unwrap();
    let config = AccountsConfig {
        enabled: true,
        global_max_concurrent_requests: 1,
        ..AccountsConfig::default()
    };
    let pool = postgres
        .create_account(create_pool_request("external-heartbeat-faults", 1, true))
        .await
        .unwrap();
    let client = reqwest::Client::new();
    let toxic_base = format!(
        "{}/proxies/{}/toxics",
        toxiproxy_api.trim_end_matches('/'),
        proxy_name
    );
    let max_age = Duration::from_millis(900);
    let cooldown_keys = vec![format!("account:{}:cooldown", pool.id)];

    for fault in ["latency", "reset_peer"] {
        for round in 0..5 {
            let lease = match manager
                .acquire_pool_with_model_cooldowns_and_max_age(&pool, &config, &[], max_age)
                .await
            {
                PoolAcquireResult::Acquired(lease) => lease,
                PoolAcquireResult::Unavailable(unavailable) => {
                    panic!(
                        "{fault} round {round}: initial acquire: {}",
                        unavailable.detail
                    )
                }
            };
            let lease_acquired_at = Instant::now();
            let toxic_name = format!("external-heartbeat-{fault}-{round}");
            let toxic = if fault == "latency" {
                json!({
                    "name": toxic_name.clone(),
                    "type": "latency",
                    "stream": "downstream",
                    "toxicity": 1.0,
                    "attributes": { "latency": 500, "jitter": 0 },
                })
            } else {
                json!({
                    "name": toxic_name.clone(),
                    "type": "reset_peer",
                    "stream": "downstream",
                    "toxicity": 1.0,
                    "attributes": { "timeout": 0 },
                })
            };
            let install = client.post(&toxic_base).json(&toxic).send().await.unwrap();
            assert!(
                install.status().is_success(),
                "{fault} round {round}: {install:?}"
            );

            let before_lost = direct_redis
                .acquire_account_lease(
                    Platform::Claude,
                    pool.id,
                    &format!("pre-loss-probe-{fault}-{round}"),
                    &lease.coordination_epoch,
                    1,
                    1,
                    Some(max_age),
                    &cooldown_keys,
                )
                .await
                .unwrap();
            assert!(
                matches!(
                    before_lost,
                    RedisAccountLeaseAcquireResult::PoolCapacityFull { .. }
                        | RedisAccountLeaseAcquireResult::GlobalCapacityFull { .. }
                ),
                "{fault} round {round}: a second manager must not acquire before heartbeat loss: {before_lost:?}"
            );
            let lost = tokio::time::timeout(Duration::from_secs(2), lease.wait_until_lost()).await;
            let lost_elapsed = lease_acquired_at.elapsed();
            let remove = client
                .delete(format!("{toxic_base}/{toxic_name}"))
                .send()
                .await
                .unwrap();
            assert!(
                remove.status().is_success(),
                "{fault} round {round}: {remove:?}"
            );
            lost.expect("heartbeat must fail closed before the Redis prune deadline");
            assert!(
                lost_elapsed < max_age,
                "{fault} round {round}: heartbeat loss {lost_elapsed:?} must precede max-age {max_age:?}"
            );
            let heartbeat = lease.heartbeat.as_ref().unwrap();
            assert!(heartbeat.state.lost.load(Ordering::Acquire));
            assert!(
                heartbeat.state.attempts.load(Ordering::Relaxed) <= 2,
                "{fault} round {round}: heartbeat retry attempts must remain bounded"
            );

            drop(lease);
            let drained = manager.drain_release_intents(Duration::from_secs(5)).await;
            assert!(drained.drained, "{fault} round {round}: release must drain");
            let recovered = match manager
                .acquire_pool_with_model_cooldowns_and_max_age(&pool, &config, &[], max_age)
                .await
            {
                PoolAcquireResult::Acquired(lease) => lease,
                PoolAcquireResult::Unavailable(unavailable) => {
                    panic!("{fault} round {round}: recovery: {}", unavailable.detail)
                }
            };
            drop(recovered);
            let drained = manager.drain_release_intents(Duration::from_secs(5)).await;
            assert!(
                drained.drained,
                "{fault} round {round}: recovery release must drain"
            );
        }
    }

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_heartbeat_touch_false_marks_lease_lost_and_recovers_five_of_five() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let config = AccountsConfig {
        enabled: true,
        global_max_concurrent_requests: 1,
        ..AccountsConfig::default()
    };
    let pool = postgres
        .create_account(create_pool_request("external-heartbeat-lost", 1, true))
        .await
        .unwrap();
    let max_age = Duration::from_millis(900);

    for round in 0..5 {
        let lease = match manager
            .acquire_pool_with_model_cooldowns_and_max_age(&pool, &config, &[], max_age)
            .await
        {
            PoolAcquireResult::Acquired(lease) => lease,
            PoolAcquireResult::Unavailable(unavailable) => {
                panic!("round {round}: {}", unavailable.detail)
            }
        };
        assert!(
            manager
                .redis
                .release_account_confirmed_lease(Platform::Claude, pool.id, &lease.lease_id)
                .await
                .unwrap(),
            "round {round}: test must remove the active lease"
        );
        tokio::time::timeout(Duration::from_secs(2), lease.wait_until_lost())
            .await
            .expect("touch=false must be surfaced before the prune deadline");
        assert!(
            lease
                .heartbeat
                .as_ref()
                .unwrap()
                .state
                .lost
                .load(Ordering::Acquire),
            "round {round}: heartbeat loss feedback missing"
        );
        drop(lease);
        let released = manager.drain_release_intents(Duration::from_secs(5)).await;
        assert!(
            released.drained,
            "round {round}: release must finish before global capacity is reused"
        );
        assert_eq!(
            manager
                .local_global_concurrency_gates
                .get(&Platform::Claude)
                .unwrap()
                .in_flight(),
            0,
            "round {round}: completed Redis release must return the platform-local permit"
        );
        let recovered = match manager
            .acquire_pool_with_model_cooldowns_and_max_age(&pool, &config, &[], max_age)
            .await
        {
            PoolAcquireResult::Acquired(lease) => lease,
            PoolAcquireResult::Unavailable(unavailable) => {
                panic!("round {round}: recovery failed: {}", unavailable.detail)
            }
        };
        drop(recovered);
        let drained = manager.drain_release_intents(Duration::from_secs(5)).await;
        assert!(
            drained.drained,
            "round {round}: recovery release must drain"
        );
    }

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_lease_touch_and_drop_release_are_accepted_and_drained() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let config = AccountsConfig {
        enabled: true,
        global_max_concurrent_requests: 1,
        ..AccountsConfig::default()
    };
    let pool = postgres
        .create_account(create_pool_request("external-lease-drain", 1, true))
        .await
        .unwrap();
    let lease = match manager.acquire_pool(&pool, &config).await {
        PoolAcquireResult::Acquired(lease) => lease,
        PoolAcquireResult::Unavailable(unavailable) => {
            panic!("account lease should be acquired: {}", unavailable.detail)
        }
    };

    assert!(
        manager
            .touch_pool(
                Platform::Claude,
                pool.id,
                &lease.lease_id,
                ACCOUNT_LEASE_MAX_AGE_SECS as usize * 2,
                &lease.coordination_epoch,
            )
            .await
            .unwrap(),
        "confirmed lease heartbeat must receive direct success feedback"
    );
    let (pool_in_flight, global_in_flight, _, _) =
        manager.pool_runtime_snapshot(pool.id).await.unwrap();
    assert_eq!(pool_in_flight, 1);
    assert_eq!(global_in_flight, 1);

    let enqueued_before = manager
        .release_dispatcher
        .stats
        .enqueued
        .load(Ordering::Acquire);
    drop(lease);
    let release_drain = manager.drain_release_intents(Duration::from_secs(5)).await;
    assert!(release_drain.drained, "accepted release task should drain");
    assert_eq!(release_drain.pending, 0);
    assert!(release_drain.enqueued >= enqueued_before.saturating_add(1));
    assert!(release_drain.completed >= release_drain.enqueued);
    let (pool_in_flight, global_in_flight, _, _) =
        manager.pool_runtime_snapshot(pool.id).await.unwrap();
    assert_eq!(
        pool_in_flight, 0,
        "drop release must not wait for lease TTL"
    );
    assert_eq!(
        global_in_flight, 0,
        "global release must not wait for lease TTL"
    );

    manager
        .redis
        .del("account:inflight:lease_sequence")
        .await
        .unwrap();
    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_post_lease_revision_fence_rejects_disable_and_update_toctou() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let config = AccountsConfig {
        enabled: true,
        ..AccountsConfig::default()
    };
    let mut pool = postgres
        .create_account(create_pool_request("dispatch-revision-fence", 1, true))
        .await
        .unwrap();

    for round in 0..3 {
        let lease = match manager.acquire_pool(&pool, &config).await {
            PoolAcquireResult::Acquired(lease) => lease,
            PoolAcquireResult::Unavailable(unavailable) => {
                panic!("round {round}: lease unavailable: {}", unavailable.detail)
            }
        };
        let disabled = postgres
            .set_account_enabled(pool.id, false)
            .await
            .unwrap()
            .expect("pool remains present");
        assert_eq!(disabled.revision, pool.revision + 1);
        assert!(matches!(
            manager.validate_pool_dispatch_fence(&pool).await,
            PoolDispatchFenceResult::Changed
        ));
        drop(lease);
        assert!(
            manager
                .drain_release_intents(Duration::from_secs(5))
                .await
                .drained
        );

        let enabled = postgres
            .set_account_enabled(pool.id, true)
            .await
            .unwrap()
            .expect("pool remains present");
        assert_eq!(enabled.revision, disabled.revision + 1);
        assert!(matches!(
            manager.validate_pool_dispatch_fence(&enabled).await,
            PoolDispatchFenceResult::Current
        ));
        pool = postgres
            .update_account(
                pool.id,
                UpdateAccountRequest {
                    notes: Some(format!("revision-fence-round-{round}")),
                    ..UpdateAccountRequest::default()
                },
            )
            .await
            .unwrap()
            .expect("pool remains present");
        assert_eq!(pool.revision, enabled.revision + 1);
    }
    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_redis_acquire_timeout_reclaims_commit_unknown_and_recovers() {
    let Ok(toxiproxy_api) = std::env::var("CLAUDE_POOL_TEST_TOXIPROXY_API") else {
        eprintln!("跳过 Redis commit-unknown 集成测试：未设置 CLAUDE_POOL_TEST_TOXIPROXY_API");
        return;
    };
    let proxy_name =
        std::env::var("CLAUDE_POOL_TEST_TOXIPROXY_NAME").unwrap_or_else(|_| "redis".to_string());
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let config = AccountsConfig {
        enabled: true,
        ..AccountsConfig::default()
    };
    let pool = postgres
        .create_account(create_pool_request(
            "external-redis-commit-unknown",
            1,
            true,
        ))
        .await
        .unwrap();
    let client = reqwest::Client::new();
    let toxic_base = format!(
        "{}/proxies/{}/toxics",
        toxiproxy_api.trim_end_matches('/'),
        proxy_name
    );

    for round in 0..5 {
        let toxic_name = format!("external-commit-unknown-{round}");
        let install = client
            .post(&toxic_base)
            .json(&json!({
                "name": toxic_name.clone(),
                "type": "latency",
                "stream": "downstream",
                "toxicity": 1.0,
                "attributes": { "latency": 2200, "jitter": 0 },
            }))
            .send()
            .await
            .unwrap();
        assert!(install.status().is_success(), "round {round}: {install:?}");

        let started = Instant::now();
        let delayed = manager.acquire_pool(&pool, &config).await;
        let elapsed = started.elapsed();
        let remove = client
            .delete(format!("{toxic_base}/{toxic_name}"))
            .send()
            .await
            .unwrap();
        assert!(remove.status().is_success(), "round {round}: {remove:?}");

        let PoolAcquireResult::Unavailable(unavailable) = delayed else {
            panic!("round {round}: delayed acquire response must not be treated as committed");
        };
        assert_eq!(
            unavailable.reason,
            PoolCapacityWaitReason::CoordinatorUnavailable
        );
        assert_eq!(unavailable.detail, "lease_acquire_timeout");
        assert!(
            elapsed >= ACCOUNT_COORDINATOR_REDIS_OPERATION_TIMEOUT,
            "round {round}: timeout returned too early: {elapsed:?}"
        );
        assert!(
            elapsed < Duration::from_millis(2600),
            "round {round}: timeout was not bounded: {elapsed:?}"
        );

        let drained = manager.drain_release_intents(Duration::from_secs(8)).await;
        assert!(
            drained.drained,
            "round {round}: commit-unknown cleanup must drain"
        );

        let fail_fast = manager.pool_runtime_snapshot(pool.id).await;
        assert!(
            fail_fast
                .as_ref()
                .is_err_and(|err| err.to_string().contains("coordinator breaker is open")),
            "round {round}: requests inside the breaker window must fail fast: {fail_fast:?}"
        );
        let recovered_snapshot = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                match manager.pool_runtime_snapshot(pool.id).await {
                    Ok(snapshot) => break snapshot,
                    Err(err) if err.to_string().contains("coordinator breaker is open") => {
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    }
                    Err(err) => panic!("round {round}: unexpected recovery error: {err}"),
                }
            }
        })
        .await
        .expect("coordinator breaker must admit one successful recovery probe");
        assert_eq!(
            (recovered_snapshot.0, recovered_snapshot.1),
            (0, 0),
            "round {round}: pending cleanup must remove any commit-unknown lease"
        );

        for recovery_probe in 0..5 {
            let snapshot = manager.pool_runtime_snapshot(pool.id).await.unwrap();
            assert_eq!(
                (snapshot.0, snapshot.1),
                (0, 0),
                "round {round}, recovery probe {recovery_probe}: timed-out lease must not retain capacity"
            );
            let lease = match manager.acquire_pool(&pool, &config).await {
                PoolAcquireResult::Acquired(lease) => lease,
                PoolAcquireResult::Unavailable(unavailable) => panic!(
                    "round {round}, recovery probe {recovery_probe}: {}",
                    unavailable.detail
                ),
            };
            drop(lease);
            let drained = manager.drain_release_intents(Duration::from_secs(5)).await;
            assert!(
                drained.drained,
                "round {round}, recovery probe {recovery_probe}: release must drain"
            );
        }
        eprintln!(
            "account_commit_unknown round={round} timeout_ms={} recovery=5/5",
            elapsed.as_millis()
        );
    }

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_redis_data_loss_fences_active_confirmed_lease_before_reacquire() {
    let Ok(container) = std::env::var("CLAUDE_POOL_TEST_REDIS_RESTART_CONTAINER") else {
        eprintln!(
            "跳过 active lease Redis restart 测试：未设置 CLAUDE_POOL_TEST_REDIS_RESTART_CONTAINER"
        );
        return;
    };
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    // Keep the restart setup below the heartbeat's first 5s probe while leaving enough
    // recovery time for that probe to fence the old epoch before a fresh lease is admitted.
    let recovery_grace = Duration::from_secs(8);
    let mut manager = manager.with_coordinator_recovery_grace(recovery_grace);
    let config = AccountsConfig {
        enabled: true,
        global_max_concurrent_requests: 1,
        ..AccountsConfig::default()
    };
    let pool = postgres
        .create_account(create_pool_request(
            "external-redis-active-lease-restart",
            1,
            true,
        ))
        .await
        .unwrap();
    let max_age = Duration::from_secs(15);
    for round in 0..5 {
        let old_lease = match manager
            .acquire_pool_with_model_cooldowns_and_max_age(&pool, &config, &[], max_age)
            .await
        {
            PoolAcquireResult::Acquired(lease) => lease,
            PoolAcquireResult::Unavailable(unavailable) => {
                panic!(
                    "round {round}: initial active lease unavailable: {}",
                    unavailable.detail
                )
            }
        };
        let old_epoch = old_lease.coordination_epoch.clone();

        let kill_container = container.clone();
        let killed = tokio::task::spawn_blocking(move || {
            std::process::Command::new("docker")
                .args(["kill", "--signal", "KILL", &kill_container])
                .status()
        })
        .await
        .unwrap()
        .unwrap();
        assert!(killed.success(), "round {round}: docker kill failed");
        let start_container = container.clone();
        let started = tokio::task::spawn_blocking(move || {
            std::process::Command::new("docker")
                .args(["start", &start_container])
                .status()
        })
        .await
        .unwrap()
        .unwrap();
        assert!(started.success(), "round {round}: docker start failed");

        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if manager.redis.del("account:restart-readiness").await.is_ok() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("Redis must reconnect before the old heartbeat deadline");
        for suffix in [
            format!("account:inflight:{}:last_seen", pool.id),
            format!("account:inflight:{}:acquired", pool.id),
            "account:global:inflight:last_seen".to_string(),
            "account:global:inflight:acquired".to_string(),
        ] {
            manager.redis.del(suffix).await.unwrap();
        }

        let mut fresh_redis_config = Config::default();
        fresh_redis_config.redis.url =
            Some(crate::storage::integration_test_url("CLAUDE_POOL_TEST_REDIS_URL").unwrap());
        fresh_redis_config.redis.key_prefix = manager.redis.key_prefix_for_test();
        let fresh_manager = DispatchManager::new(
            postgres.clone(),
            Arc::new(RedisStore::connect(&fresh_redis_config).await.unwrap()),
        )
        .with_coordinator_recovery_grace(recovery_grace);
        assert!(
            !old_lease
                .heartbeat
                .as_ref()
                .unwrap()
                .state
                .lost
                .load(Ordering::Acquire),
            "round {round}: reacquire must be attempted before old heartbeat fencing"
        );

        for barrier_probe in 0..5 {
            let reacquire = fresh_manager
                .acquire_pool_with_model_cooldowns_and_max_age(&pool, &config, &[], max_age)
                .await;
            let PoolAcquireResult::Unavailable(unavailable) = reacquire else {
                panic!(
                    "round {round}, barrier probe {barrier_probe}: second lease admitted before fencing"
                );
            };
            assert_eq!(
                unavailable.reason,
                PoolCapacityWaitReason::CoordinatorUnavailable
            );
            assert_eq!(unavailable.detail, "coordinator_restart_recovery");
            assert!(unavailable.wait_for.is_some());
        }

        tokio::time::timeout(Duration::from_secs(5), old_lease.wait_until_lost())
            .await
            .unwrap_or_else(|_| panic!("round {round}: old epoch heartbeat was not fenced"));
        assert_ne!(
            fresh_manager.coordinator_epoch.lock().as_deref(),
            Some(old_epoch.as_str()),
            "round {round}: Redis restart must rotate the shared coordinator epoch"
        );

        let recovered = tokio::time::timeout(recovery_grace + Duration::from_secs(3), async {
            loop {
                match fresh_manager
                    .acquire_pool_with_model_cooldowns_and_max_age(&pool, &config, &[], max_age)
                    .await
                {
                    PoolAcquireResult::Acquired(lease) => break lease,
                    PoolAcquireResult::Unavailable(_) => {
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("round {round}: coordinator did not recover after barrier"));
        assert!(
            old_lease
                .heartbeat
                .as_ref()
                .unwrap()
                .state
                .lost
                .load(Ordering::Acquire),
            "round {round}: new lease must not precede old upstream fencing"
        );
        drop(recovered);
        drop(old_lease);
        let (old_drained, fresh_drained) = tokio::join!(
            manager.drain_release_intents(Duration::from_secs(5)),
            fresh_manager.drain_release_intents(Duration::from_secs(5)),
        );
        assert!(old_drained.drained, "round {round}: old release must drain");
        assert!(
            fresh_drained.drained,
            "round {round}: fresh release must drain"
        );
        manager = fresh_manager;
    }
    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_redis_disconnect_fails_closed_and_recovers() {
    let Ok(toxiproxy_api) = std::env::var("CLAUDE_POOL_TEST_TOXIPROXY_API") else {
        eprintln!("跳过 Redis 断连集成测试：未设置 CLAUDE_POOL_TEST_TOXIPROXY_API");
        return;
    };
    let proxy_name =
        std::env::var("CLAUDE_POOL_TEST_TOXIPROXY_NAME").unwrap_or_else(|_| "redis".to_string());
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let config = AccountsConfig {
        enabled: true,
        ..AccountsConfig::default()
    };
    let pool = postgres
        .create_account(create_pool_request("external-redis-disconnect", 1, true))
        .await
        .unwrap();
    let client = reqwest::Client::new();
    let toxic_base = format!(
        "{}/proxies/{}/toxics",
        toxiproxy_api.trim_end_matches('/'),
        proxy_name
    );

    for round in 0..5 {
        let healthy = manager
            .scan_pool_availability_uncached(
                Platform::Claude,
                &HashSet::new(),
                &config,
                true,
                None,
                None,
            )
            .await;
        assert_eq!(
            healthy.selected_pool.as_ref().map(|selected| selected.id),
            Some(pool.id),
            "round {round}: coordinator should start healthy"
        );
        let epoch_before = manager
            .coordinator_epoch
            .lock()
            .clone()
            .expect("healthy coordinator must cache an epoch");
        let run_id_before = manager
            .coordinator_run_id
            .lock()
            .clone()
            .expect("healthy coordinator must cache a Redis run id");
        let authority_version_before: i64 =
            sqlx::query_scalar("SELECT revision FROM coordination_epochs WHERE scope = $1")
                .bind(ACCOUNT_COORDINATION_SCOPE)
                .fetch_one(postgres.pool())
                .await
                .unwrap();

        let toxic_name = format!("external-reset-peer-{round}");
        let install = client
            .post(&toxic_base)
            .json(&json!({
                "name": toxic_name.clone(),
                "type": "reset_peer",
                "stream": "downstream",
                "toxicity": 1.0,
                "attributes": { "timeout": 0 },
            }))
            .send()
            .await
            .unwrap();
        assert!(install.status().is_success(), "round {round}: {install:?}");

        let disrupted = tokio::time::timeout(
            Duration::from_secs(3),
            manager.scan_pool_availability_uncached(
                Platform::Claude,
                &HashSet::new(),
                &config,
                true,
                None,
                None,
            ),
        )
        .await;
        let remove = client
            .delete(format!("{toxic_base}/{toxic_name}"))
            .send()
            .await
            .unwrap();
        assert!(remove.status().is_success(), "round {round}: {remove:?}");

        let disrupted = disrupted.expect("Redis disconnect must fail closed within 3 seconds");
        assert!(disrupted.selected_pool.is_none(), "round {round}");
        assert!(
            disrupted.availability.coordinator_unavailable,
            "round {round}"
        );
        assert_eq!(
            disrupted.availability.wait_reason,
            Some(PoolCapacityWaitReason::CoordinatorUnavailable),
            "round {round}"
        );

        let recovered = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let selection = manager
                    .scan_pool_availability_uncached(
                        Platform::Claude,
                        &HashSet::new(),
                        &config,
                        true,
                        None,
                        None,
                    )
                    .await;
                if selection.selected_pool.is_some() {
                    break selection;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("Redis coordinator should recover after reset_peer is removed");
        assert_eq!(
            recovered.selected_pool.map(|selected| selected.id),
            Some(pool.id),
            "round {round}"
        );
        for recovery_probe in 0..5 {
            let recovered = manager
                .scan_pool_availability_uncached(
                    Platform::Claude,
                    &HashSet::new(),
                    &config,
                    true,
                    None,
                    None,
                )
                .await;
            assert_eq!(
                recovered.selected_pool.map(|selected| selected.id),
                Some(pool.id),
                "round {round}, recovery probe {recovery_probe}: coordinator must remain healthy"
            );
        }
        assert_eq!(
            manager.account_coordination_epoch().await.unwrap(),
            epoch_before,
            "round {round}: a transport disconnect must not rotate the epoch"
        );
        assert_eq!(
            manager.coordinator_run_id.lock().as_deref(),
            Some(run_id_before.as_str()),
            "round {round}: a transport disconnect must not change Redis run_id"
        );
        assert_eq!(
            manager
                .redis
                .account_coordinator_guard_state_for_epoch(&epoch_before)
                .await
                .unwrap(),
            AccountCoordinatorGuardState::Ready {
                coordination_epoch: epoch_before.clone(),
            },
            "round {round}: disconnect recovery must not install a grace barrier"
        );
        let authority_version_after: i64 =
            sqlx::query_scalar("SELECT revision FROM coordination_epochs WHERE scope = $1")
                .bind(ACCOUNT_COORDINATION_SCOPE)
                .fetch_one(postgres.pool())
                .await
                .unwrap();
        assert_eq!(
            authority_version_after, authority_version_before,
            "round {round}: disconnect recovery must not rewrite authority"
        );
    }

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_redis_hot_path_is_repeatable_across_selection_and_acquire() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let manager = manager.with_static_pool_snapshot_ttl(Duration::from_secs(30));
    let config = AccountsConfig {
        enabled: true,
        model_unavailable_cooldown_mode: ModelUnavailableCooldownMode::Model,
        ..AccountsConfig::default()
    };
    let mut pool_ids = Vec::new();
    for index in 0..8 {
        let pool = postgres
            .create_account(create_pool_request(
                &format!("external-redis-hot-path-{index}"),
                1,
                true,
            ))
            .await
            .unwrap();
        pool_ids.push(pool.id);
    }
    let route = test_route("claude-sonnet-4-6");

    for round in 0..5 {
        manager.redis.reset_account_hot_path_round_trips();
        let started = Instant::now();
        assert!(
            manager
                .has_eligible_pool_for_model(Platform::Claude, &config, &route.requested_model())
                .await,
            "round {round}: configured pool should remain eligible"
        );
        assert_eq!(
            manager.redis.account_hot_path_round_trips(),
            0,
            "round {round}: healthy local eligibility must not perform an external Redis selection snapshot"
        );
        let after_eligibility = Instant::now();
        let selection = manager
            .select_pool_for_route(&HashSet::new(), &config, &route)
            .await;
        let after_selection = Instant::now();
        let selected = selection
            .selected_pool
            .expect("configured pool should remain selectable");
        assert!(
            pool_ids.contains(&selected.id),
            "round {round}: selected pool must come from the eligible batch"
        );
        let lease = match manager
            .acquire_pool_for_route(&selected, &config, &route)
            .await
        {
            PoolAcquireResult::Acquired(lease) => lease,
            PoolAcquireResult::Unavailable(unavailable) => {
                panic!(
                    "round {round}: lease acquire failed: {}",
                    unavailable.detail
                )
            }
        };
        let after_acquire = Instant::now();
        let redis_round_trips = manager.redis.account_hot_path_round_trips();
        if round == 0 {
            assert!(
                (2..=6).contains(&redis_round_trips),
                "round {round}: cold coordinator bootstrap may add bounded Redis run_id/epoch probes, got {redis_round_trips}"
            );
        } else {
            assert_eq!(
                redis_round_trips, 2,
                "round {round}: hot eligibility must not access Redis, while batched selection and atomic acquire use one round trip each regardless of pool count"
            );
        }
        eprintln!(
            "account_redis_hot_path round={round} pools={} eligibility_ms={} selection_ms={} acquire_ms={} total_ms={}",
            pool_ids.len(),
            after_eligibility.duration_since(started).as_millis(),
            after_selection
                .duration_since(after_eligibility)
                .as_millis(),
            after_acquire.duration_since(after_selection).as_millis(),
            after_acquire.duration_since(started).as_millis(),
        );

        drop(lease);
        let drained = manager.drain_release_intents(Duration::from_secs(5)).await;
        assert!(drained.drained, "round {round}: release task should drain");
    }

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_redis_restart_fails_closed_and_recovers_five_of_five() {
    let Ok(container) = std::env::var("CLAUDE_POOL_TEST_REDIS_RESTART_CONTAINER") else {
        eprintln!("跳过 Redis restart 集成测试：未设置 CLAUDE_POOL_TEST_REDIS_RESTART_CONTAINER");
        return;
    };
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let manager = manager.with_coordinator_recovery_grace(Duration::from_millis(600));
    let config = AccountsConfig {
        enabled: true,
        ..AccountsConfig::default()
    };
    let pool = postgres
        .create_account(create_pool_request("external-redis-restart", 1, true))
        .await
        .unwrap();

    for round in 0..5 {
        let healthy = manager
            .scan_pool_availability_uncached(
                Platform::Claude,
                &HashSet::new(),
                &config,
                true,
                None,
                None,
            )
            .await;
        assert_eq!(
            healthy.selected_pool.map(|selected| selected.id),
            Some(pool.id),
            "round {round}: coordinator must be healthy before restart"
        );

        let stop_container = container.clone();
        let stop = tokio::task::spawn_blocking(move || {
            std::process::Command::new("docker")
                .args(["stop", "--timeout", "1", &stop_container])
                .status()
        })
        .await
        .unwrap();
        let disrupted = tokio::time::timeout(
            Duration::from_secs(3),
            manager.scan_pool_availability_uncached(
                Platform::Claude,
                &HashSet::new(),
                &config,
                true,
                None,
                None,
            ),
        )
        .await;
        let start_container = container.clone();
        let start = tokio::task::spawn_blocking(move || {
            std::process::Command::new("docker")
                .args(["start", &start_container])
                .status()
        })
        .await
        .unwrap();

        assert!(stop.unwrap().success(), "round {round}: docker stop failed");
        assert!(
            start.unwrap().success(),
            "round {round}: docker start failed"
        );
        let disrupted = disrupted.expect("Redis restart failure must be bounded within 3 seconds");
        assert!(disrupted.selected_pool.is_none(), "round {round}");
        assert!(
            disrupted.availability.coordinator_unavailable,
            "round {round}: Redis downtime must fail closed"
        );

        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let recovered = manager
                    .scan_pool_availability_uncached(
                        Platform::Claude,
                        &HashSet::new(),
                        &config,
                        true,
                        None,
                        None,
                    )
                    .await;
                if recovered.selected_pool.is_some() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("Redis coordinator must reconnect after restart");

        for recovery_probe in 0..5 {
            let recovered = manager
                .scan_pool_availability_uncached(
                    Platform::Claude,
                    &HashSet::new(),
                    &config,
                    true,
                    None,
                    None,
                )
                .await;
            assert_eq!(
                recovered.selected_pool.map(|selected| selected.id),
                Some(pool.id),
                "round {round}, recovery probe {recovery_probe}: coordinator must remain healthy"
            );
        }
        eprintln!("account_redis_restart round={round} recovery=5/5");
    }

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn account_redis_restart_fences_multiple_active_leases_across_managers_for_five_rounds() {
    let Ok(container) = std::env::var("CLAUDE_POOL_TEST_REDIS_RESTART_CONTAINER") else {
        eprintln!("跳过多 active lease Redis restart 测试：未设置 restart container");
        return;
    };
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let recovery_grace = Duration::from_secs(8);
    let mut manager = manager.with_coordinator_recovery_grace(recovery_grace);
    let mut peer_redis_config = Config::default();
    peer_redis_config.redis.url =
        Some(crate::storage::integration_test_url("CLAUDE_POOL_TEST_REDIS_URL").unwrap());
    peer_redis_config.redis.key_prefix = manager.redis.key_prefix_for_test();
    let peer = DispatchManager::new(
        postgres.clone(),
        Arc::new(RedisStore::connect(&peer_redis_config).await.unwrap()),
    )
    .with_coordinator_recovery_grace(recovery_grace);
    let config = AccountsConfig {
        enabled: true,
        global_max_concurrent_requests: 4,
        ..AccountsConfig::default()
    };
    let mut request = create_pool_request("external-redis-multi-active-restart", 1, true);
    request.max_concurrent_requests = 4;
    let pool = postgres.create_account(request).await.unwrap();
    let max_age = Duration::from_secs(15);

    for round in 0..5 {
        let mut old_leases = Vec::with_capacity(4);
        for owner in [&manager, &manager, &peer, &peer] {
            match owner
                .acquire_pool_with_model_cooldowns_and_max_age(&pool, &config, &[], max_age)
                .await
            {
                PoolAcquireResult::Acquired(lease) => old_leases.push(lease),
                PoolAcquireResult::Unavailable(unavailable) => panic!(
                    "round {round}: failed to seed four active leases: {}",
                    unavailable.detail
                ),
            }
        }
        let old_epoch = old_leases[0].coordination_epoch.clone();
        assert!(
            old_leases
                .iter()
                .all(|lease| lease.coordination_epoch == old_epoch),
            "round {round}: managers did not share one epoch"
        );

        let kill_container = container.clone();
        let killed = tokio::task::spawn_blocking(move || {
            std::process::Command::new("docker")
                .args(["kill", "--signal", "KILL", &kill_container])
                .status()
        })
        .await
        .unwrap()
        .unwrap();
        assert!(killed.success(), "round {round}: docker kill failed");
        let start_container = container.clone();
        let started = tokio::task::spawn_blocking(move || {
            std::process::Command::new("docker")
                .args(["start", &start_container])
                .status()
        })
        .await
        .unwrap()
        .unwrap();
        assert!(started.success(), "round {round}: docker start failed");

        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if manager
                    .redis
                    .del("account:multi-restart-readiness")
                    .await
                    .is_ok()
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("Redis must reconnect before the old heartbeat probe");
        for suffix in [
            format!("account:inflight:{}:last_seen", pool.id),
            format!("account:inflight:{}:acquired", pool.id),
            "account:global:inflight:last_seen".to_string(),
            "account:global:inflight:acquired".to_string(),
        ] {
            manager.redis.del(suffix).await.unwrap();
        }

        let fresh = DispatchManager::new(
            postgres.clone(),
            Arc::new(RedisStore::connect(&peer_redis_config).await.unwrap()),
        )
        .with_coordinator_recovery_grace(recovery_grace);
        assert!(
            old_leases.iter().all(|lease| !lease
                .heartbeat
                .as_ref()
                .unwrap()
                .state
                .lost
                .load(Ordering::Acquire)),
            "round {round}: fresh manager must race before old heartbeat fencing"
        );
        for probe in 0..5 {
            let PoolAcquireResult::Unavailable(unavailable) = fresh
                .acquire_pool_with_model_cooldowns_and_max_age(&pool, &config, &[], max_age)
                .await
            else {
                panic!("round {round}, probe {probe}: lease admitted inside recovery barrier");
            };
            assert_eq!(unavailable.detail, "coordinator_restart_recovery");
        }

        tokio::time::timeout(
            Duration::from_secs(6),
            futures::future::join_all(old_leases.iter().map(AccountLease::wait_until_lost)),
        )
        .await
        .unwrap_or_else(|_| panic!("round {round}: all four old heartbeats were not fenced"));
        assert!(
            old_leases.iter().all(|lease| lease
                .heartbeat
                .as_ref()
                .unwrap()
                .state
                .lost
                .load(Ordering::Acquire)),
            "round {round}: at least one old upstream remained active"
        );
        assert_ne!(
            fresh.coordinator_epoch.lock().as_deref(),
            Some(old_epoch.as_str()),
            "round {round}: restart must rotate the shared epoch"
        );

        let recovered = tokio::time::timeout(recovery_grace + Duration::from_secs(3), async {
            loop {
                match fresh
                    .acquire_pool_with_model_cooldowns_and_max_age(&pool, &config, &[], max_age)
                    .await
                {
                    PoolAcquireResult::Acquired(lease) => break lease,
                    PoolAcquireResult::Unavailable(_) => {
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("round {round}: fresh manager did not recover"));
        drop(recovered);
        drop(old_leases);
        let (manager_drain, peer_drain, fresh_drain) = tokio::join!(
            manager.drain_release_intents(Duration::from_secs(5)),
            peer.drain_release_intents(Duration::from_secs(5)),
            fresh.drain_release_intents(Duration::from_secs(5)),
        );
        assert!(manager_drain.drained, "round {round}: manager drain");
        assert!(peer_drain.drained, "round {round}: peer drain");
        assert!(fresh_drain.drained, "round {round}: fresh drain");
        manager = fresh;
    }
    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn account_redis_rtt_and_concurrency_matrix_five_outer_rounds() {
    if !matches!(
        std::env::var("CLAUDE_POOL_RUN_EXTERNAL_REDIS_RTT_MATRIX"),
        Ok(value) if value == "1"
    ) {
        eprintln!(
            "跳过 external Redis RTT 矩阵：未设置 CLAUDE_POOL_RUN_EXTERNAL_REDIS_RTT_MATRIX=1"
        );
        return;
    }
    let Ok(proxy_redis_url) = std::env::var("CLAUDE_POOL_TEST_REDIS_URL") else {
        eprintln!("跳过 external Redis RTT 矩阵：未设置 CLAUDE_POOL_TEST_REDIS_URL");
        return;
    };
    let Ok(direct_redis_url) = std::env::var("CLAUDE_POOL_TEST_REDIS_DIRECT_URL") else {
        eprintln!("跳过 external Redis RTT 矩阵：未设置 CLAUDE_POOL_TEST_REDIS_DIRECT_URL");
        return;
    };
    let Ok(toxiproxy_api) = std::env::var("CLAUDE_POOL_TEST_TOXIPROXY_API") else {
        eprintln!("跳过 external Redis RTT 矩阵：未设置 CLAUDE_POOL_TEST_TOXIPROXY_API");
        return;
    };
    let proxy_name =
        std::env::var("CLAUDE_POOL_TEST_TOXIPROXY_NAME").unwrap_or_else(|_| "redis".to_string());
    let Some(mut postgres_config) = test_postgres_config() else {
        eprintln!("跳过 external Redis RTT 矩阵：未设置 CLAUDE_POOL_TEST_POSTGRES_URL");
        return;
    };
    postgres_config.postgres.max_connections = 64;
    let postgres = Arc::new(PostgresStore::connect_test(&postgres_config).await.unwrap());

    for index in 0..60 {
        let mut request = create_pool_request(&format!("external-rtt-matrix-{index}"), index, true);
        request.max_concurrent_requests = 1_024;
        postgres.create_account(request).await.unwrap();
    }
    let config = Arc::new(AccountsConfig {
        enabled: true,
        global_max_concurrent_requests: 0,
        ..AccountsConfig::default()
    });
    let route = Arc::new(test_route("claude-sonnet-4-6"));
    let mut managers = Vec::with_capacity(5);
    let mut direct_stores = Vec::with_capacity(5);
    let key_prefix = format!("claude_pool:test:external_rtt:{}", uuid::Uuid::new_v4());
    for _ in 0..5 {
        let mut proxy_config = Config::default();
        proxy_config.redis.url = Some(proxy_redis_url.clone());
        proxy_config.redis.key_prefix = key_prefix.clone();
        let proxy_store = Arc::new(RedisStore::connect(&proxy_config).await.unwrap());
        managers.push(Arc::new(DispatchManager::new(
            postgres.clone(),
            proxy_store,
        )));

        let mut direct_config = Config::default();
        direct_config.redis.url = Some(direct_redis_url.clone());
        direct_config.redis.key_prefix = key_prefix.clone();
        direct_stores.push(Arc::new(RedisStore::connect(&direct_config).await.unwrap()));
    }

    let client = reqwest::Client::new();
    let toxic_base = format!(
        "{}/proxies/{}/toxics",
        toxiproxy_api.trim_end_matches('/'),
        proxy_name
    );
    let rss_start = external_perf_process_rss_kib();
    let fd_start = external_perf_open_fd_count();
    let mut rss_peak = rss_start;
    let mut fd_peak = fd_start;

    for latency_ms in [0u64, 50, 74, 75, 90, 150, 500] {
        for concurrency in [64usize, 16, 1] {
            let toxic_name = format!("external-rtt-{latency_ms}-c{concurrency}");
            if latency_ms > 0 {
                let _ = client
                    .delete(format!("{toxic_base}/{toxic_name}"))
                    .send()
                    .await;
                let install = client
                    .post(&toxic_base)
                    .json(&json!({
                        "name": toxic_name.clone(),
                        "type": "latency",
                        "stream": "downstream",
                        "toxicity": 1.0,
                        "attributes": { "latency": latency_ms, "jitter": 0 },
                    }))
                    .send()
                    .await
                    .unwrap();
                assert!(
                    install.status().is_success(),
                    "latency={latency_ms}, concurrency={concurrency}: {install:?}"
                );
            }

            let warmups = futures::future::join_all((0..5).map(|round| {
                run_external_coordinator_perf_round(
                    managers[round].clone(),
                    direct_stores[round].clone(),
                    config.clone(),
                    route.clone(),
                    40,
                    concurrency,
                )
            }))
            .await;
            for manager in &managers {
                manager.redis.reset_account_hot_path_round_trips();
            }
            let saturated_before = managers
                .iter()
                .map(|manager| manager.selection_saturated.load(Ordering::Acquire))
                .collect::<Vec<_>>();
            let measured_started = Instant::now();
            let measured = futures::future::join_all((0..5).map(|round| {
                run_external_coordinator_perf_round(
                    managers[round].clone(),
                    direct_stores[round].clone(),
                    config.clone(),
                    route.clone(),
                    200,
                    concurrency,
                )
            }))
            .await;
            let measured_wall = measured_started.elapsed();

            if latency_ms > 0 {
                let remove = client
                    .delete(format!("{toxic_base}/{toxic_name}"))
                    .send()
                    .await
                    .unwrap();
                assert!(
                    remove.status().is_success(),
                    "latency={latency_ms}, concurrency={concurrency}: {remove:?}"
                );
            }

            let warmup_failures = warmups
                .iter()
                .flat_map(|round| round.iter())
                .filter(|result| result.is_err())
                .count();
            let measured_failures = measured
                .iter()
                .flat_map(|round| round.iter())
                .filter(|result| result.is_err())
                .count();
            assert_eq!(
                warmup_failures, 0,
                "latency={latency_ms}, concurrency={concurrency}: warmup failures"
            );
            assert_eq!(
                measured_failures, 0,
                "latency={latency_ms}, concurrency={concurrency}: measured failures"
            );

            let redis_attempts = managers
                .iter()
                .map(|manager| manager.redis.account_hot_path_round_trips())
                .sum::<u64>();
            let request_round_trips = 2_000u64;
            let probe_interval_ms =
                Duration::from_secs(ACCOUNT_COORDINATOR_RUN_ID_PROBE_INTERVAL_SECS)
                    .as_millis()
                    .max(1);
            let probe_windows = measured_wall
                .as_millis()
                .saturating_add(probe_interval_ms - 1)
                / probe_interval_ms;
            let max_probe_round_trips = probe_windows
                .saturating_add(2)
                .saturating_mul(managers.len() as u128)
                .min(u64::MAX as u128) as u64;
            assert!(
                redis_attempts >= request_round_trips
                    && redis_attempts <= request_round_trips.saturating_add(max_probe_round_trips),
                "latency={latency_ms}, concurrency={concurrency}: measured Redis RTTs {redis_attempts} exceeded request RTTs {request_round_trips} plus amortized probe bound {max_probe_round_trips}"
            );
            let probe_round_trips = redis_attempts.saturating_sub(request_round_trips);
            let admission_rejections = managers
                .iter()
                .zip(&saturated_before)
                .map(|(manager, before)| {
                    manager
                        .selection_saturated
                        .load(Ordering::Acquire)
                        .saturating_sub(*before)
                })
                .sum::<u64>();
            assert_eq!(
                admission_rejections, 0,
                "latency={latency_ms}, concurrency={concurrency}: nominal matrix load must not be shed"
            );

            let mut latency_micros = measured
                .into_iter()
                .flatten()
                .map(|result| result.unwrap().as_micros())
                .collect::<Vec<_>>();
            latency_micros.sort_unstable();
            assert_eq!(latency_micros.len(), 1_000);
            let recovery = run_external_coordinator_perf_round(
                managers[0].clone(),
                direct_stores[0].clone(),
                config.clone(),
                route.clone(),
                5,
                1,
            )
            .await;
            assert!(
                recovery.iter().all(Result::is_ok),
                "latency={latency_ms}, concurrency={concurrency}: recovery must be 5/5"
            );

            let rss_now = external_perf_process_rss_kib();
            let fd_now = external_perf_open_fd_count();
            rss_peak = match (rss_peak, rss_now) {
                (Some(left), Some(right)) => Some(left.max(right)),
                (left, right) => left.or(right),
            };
            fd_peak = match (fd_peak, fd_now) {
                (Some(left), Some(right)) => Some(left.max(right)),
                (left, right) => left.or(right),
            };
            eprintln!(
                "external_redis_rtt latency_ms={latency_ms} round_count=5 pools=60 per_round_concurrency={concurrency} aggregate_concurrency={} warmup=200 measured=1000 request_round_trips={request_round_trips} probe_round_trips={probe_round_trips} probe_round_trip_bound={max_probe_round_trips} admission_rejections={admission_rejections} success=1000 recovery=5/5 p50_us={} p95_us={} p99_us={} wall_ms={} rss_kib={:?} fd={:?}",
                concurrency * 5,
                external_perf_percentile_micros(&latency_micros, 50),
                external_perf_percentile_micros(&latency_micros, 95),
                external_perf_percentile_micros(&latency_micros, 99),
                measured_wall.as_millis(),
                rss_now,
                fd_now,
            );
        }
    }

    let rss_end = external_perf_process_rss_kib();
    let fd_end = external_perf_open_fd_count();
    eprintln!(
        "external_redis_rtt_resources rss_start_kib={rss_start:?} rss_peak_kib={rss_peak:?} rss_end_kib={rss_end:?} fd_start={fd_start:?} fd_peak={fd_peak:?} fd_end={fd_end:?}"
    );
    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn account_release_dispatcher_drains_10k_real_leases_after_commit_unknown_for_five_rounds() {
    let Ok(direct_redis_url) = std::env::var("CLAUDE_POOL_TEST_REDIS_DIRECT_URL") else {
        eprintln!("跳过 10k external release 测试：未设置 CLAUDE_POOL_TEST_REDIS_DIRECT_URL");
        return;
    };
    let Ok(toxiproxy_api) = std::env::var("CLAUDE_POOL_TEST_TOXIPROXY_API") else {
        eprintln!("跳过 10k external release 测试：未设置 CLAUDE_POOL_TEST_TOXIPROXY_API");
        return;
    };
    let proxy_name =
        std::env::var("CLAUDE_POOL_TEST_TOXIPROXY_NAME").unwrap_or_else(|_| "redis".to_string());
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let mut direct_config = Config::default();
    direct_config.redis.url = Some(direct_redis_url.clone());
    direct_config.redis.key_prefix = manager.redis.key_prefix_for_test();
    let direct_redis = Arc::new(RedisStore::connect(&direct_config).await.unwrap());
    let raw_client = redis::Client::open(direct_redis_url).unwrap();
    let mut raw_redis = raw_client.get_multiplexed_async_connection().await.unwrap();
    let coordination_epoch = manager.account_coordination_epoch().await.unwrap();
    let client = reqwest::Client::new();
    let toxic_base = format!(
        "{}/proxies/{}/toxics",
        toxiproxy_api.trim_end_matches('/'),
        proxy_name
    );
    let rss_start = external_perf_process_rss_kib();
    let fd_start = external_perf_open_fd_count();
    let mut rss_peak = rss_start;
    let mut fd_peak = fd_start;
    let worker_starts_before = manager
        .release_dispatcher
        .stats
        .worker_starts
        .load(Ordering::Acquire);

    for round in 0..5 {
        let pool_id = 90_000 + round as u64;
        let cooldown_key = format!("account:{pool_id}:cooldown");
        let mut leases = Vec::with_capacity(10_000);
        for index in 0..10_000 {
            let lease_id = format!("release-storm-{round}-{index}");
            let acquired = direct_redis
                .acquire_account_lease(
                    Platform::Claude,
                    pool_id,
                    &lease_id,
                    &coordination_epoch,
                    10_000,
                    10_000,
                    Some(Duration::from_secs(60)),
                    std::slice::from_ref(&cooldown_key),
                )
                .await
                .unwrap();
            assert!(
                matches!(acquired, RedisAccountLeaseAcquireResult::Acquired { .. }),
                "round {round}, lease {index}: seed acquire failed: {acquired:?}"
            );
            let release_permit = manager
                .release_dispatcher
                .try_reserve()
                .expect("10k leases must fit within the explicit release capacity");
            leases.push(AccountLease {
                platform: Platform::Claude,
                _in_flight_observation: InFlightObservation::new(manager.dispatch_counters.clone()),
                manager: manager.clone(),
                pool_id,
                lease_id,
                coordination_epoch: coordination_epoch.clone(),
                state: AccountLeaseState::Confirmed,
                max_age: Duration::from_secs(60),
                heartbeat: None,
                release_dispatcher_permit: Some(release_permit),
                _local_account_permit: None,
                _local_global_permit: None,
            });
        }
        let seeded = direct_redis
            .account_coordinator_snapshot(
                Platform::Claude,
                pool_id,
                Some(Duration::from_secs(60)),
                std::slice::from_ref(&cooldown_key),
                &coordination_epoch,
            )
            .await
            .unwrap();
        assert_eq!(seeded.capacity.pool_in_flight_requests, 10_000);
        assert_eq!(seeded.capacity.global_in_flight_requests, 10_000);

        let toxic_name = format!("external-release-reset-peer-{round}");
        let _ = client
            .delete(format!("{toxic_base}/{toxic_name}"))
            .send()
            .await;
        let install = client
            .post(&toxic_base)
            .json(&json!({
                "name": toxic_name.clone(),
                "type": "reset_peer",
                "stream": "downstream",
                "toxicity": 1.0,
                "attributes": { "timeout": 0 },
            }))
            .send()
            .await
            .unwrap();
        assert!(install.status().is_success(), "round {round}: {install:?}");

        let enqueued_before = manager
            .release_dispatcher
            .stats
            .enqueued
            .load(Ordering::Acquire);
        let completed_before = manager
            .release_dispatcher
            .stats
            .completed
            .load(Ordering::Acquire);
        let deduplicated_before = manager
            .release_dispatcher
            .stats
            .deduplicated
            .load(Ordering::Acquire);
        let retries_before = manager
            .release_dispatcher
            .stats
            .retries
            .load(Ordering::Acquire);
        let worker_starts_round = manager
            .release_dispatcher
            .stats
            .worker_starts
            .load(Ordering::Acquire);
        let drop_started = Instant::now();
        drop(leases);
        let drop_elapsed = drop_started.elapsed();
        assert!(
            drop_elapsed < Duration::from_secs(2),
            "round {round}: 10k O(1) release registrations took {drop_elapsed:?}"
        );
        assert_eq!(manager.release_dispatcher.pending_len(), 10_000);

        let duplicate_permit = manager
            .release_dispatcher
            .try_reserve()
            .expect("duplicate test intent must reserve temporary capacity");
        manager.release_dispatcher.enqueue(
            AccountReleaseIntent {
                platform: Platform::Claude,
                pool_id,
                lease_id: format!("release-storm-{round}-0"),
                release_kind: AccountLeaseReleaseKind::Confirmed,
            },
            duplicate_permit,
            None,
            None,
        );
        assert_eq!(manager.release_dispatcher.pending_len(), 10_000);
        assert_eq!(
            manager
                .release_dispatcher
                .stats
                .deduplicated
                .load(Ordering::Acquire),
            deduplicated_before + 1
        );

        let blocked = manager
            .drain_release_intents(Duration::from_millis(250))
            .await;
        assert!(!blocked.drained, "round {round}: fault must retain intents");
        assert_eq!(blocked.pending, 10_000, "round {round}");

        let remove = client
            .delete(format!("{toxic_base}/{toxic_name}"))
            .send()
            .await
            .unwrap();
        assert!(remove.status().is_success(), "round {round}: {remove:?}");
        let recovery_started = Instant::now();
        let drained = manager.drain_release_intents(Duration::from_secs(20)).await;
        let recovery_elapsed = recovery_started.elapsed();
        assert!(drained.drained, "round {round}: {drained:?}");
        assert_eq!(drained.pending, 0, "round {round}");
        assert_eq!(
            drained.enqueued.saturating_sub(enqueued_before),
            10_000,
            "round {round}: duplicate registration must not add an intent"
        );
        assert_eq!(
            drained.completed.saturating_sub(completed_before),
            10_000,
            "round {round}: removed=false retries must still complete every intent"
        );
        assert!(drained.retries > retries_before, "round {round}");
        assert_eq!(
            drained.worker_starts.saturating_sub(worker_starts_round),
            1,
            "round {round}: a 10k burst must use one fixed worker"
        );
        assert_eq!(
            manager.release_dispatcher.capacity.available_permits(),
            ACCOUNT_RELEASE_CAPACITY,
            "round {round}: every release reservation must return"
        );

        let final_snapshot = direct_redis
            .account_coordinator_snapshot(
                Platform::Claude,
                pool_id,
                Some(Duration::from_secs(60)),
                std::slice::from_ref(&cooldown_key),
                &coordination_epoch,
            )
            .await
            .unwrap();
        assert_eq!(
            final_snapshot.capacity,
            crate::storage::redis::AccountCapacityState::default(),
            "round {round}: pool/global leases must be zero after recovery"
        );
        let tombstones: i64 = redis::cmd("ZCARD")
            .arg(direct_redis.key(format!("account:inflight:{pool_id}:released")))
            .query_async(&mut raw_redis)
            .await
            .unwrap();
        assert_eq!(tombstones, 0, "round {round}: confirmed release tombstones");

        rss_peak = rss_peak.max(external_perf_process_rss_kib());
        fd_peak = fd_peak.max(external_perf_open_fd_count());
        eprintln!(
            "external_release_10k round={round} drop_ms={} recovery_ms={} retries={} rss_kib={:?} fd={:?}",
            drop_elapsed.as_millis(),
            recovery_elapsed.as_millis(),
            drained.retries.saturating_sub(retries_before),
            external_perf_process_rss_kib(),
            external_perf_open_fd_count(),
        );
    }

    assert_eq!(
        manager
            .release_dispatcher
            .stats
            .worker_starts
            .load(Ordering::Acquire)
            .saturating_sub(worker_starts_before),
        5,
        "five 10k bursts must start exactly five fixed workers"
    );
    let all_reservations = (0..ACCOUNT_RELEASE_CAPACITY)
        .map(|_| {
            manager
                .release_dispatcher
                .try_reserve()
                .expect("release capacity must be fully restored")
        })
        .collect::<Vec<_>>();
    assert!(
        manager.release_dispatcher.try_reserve().is_none(),
        "release capacity must have a hard upper bound"
    );
    drop(all_reservations);
    assert_eq!(
        manager.release_dispatcher.capacity.available_permits(),
        ACCOUNT_RELEASE_CAPACITY
    );

    let rss_end = external_perf_process_rss_kib();
    let fd_end = external_perf_open_fd_count();
    if let (Some(start), Some(peak)) = (rss_start, rss_peak) {
        assert!(
            peak.saturating_sub(start) <= 128 * 1024,
            "10k release RSS growth exceeded 128 MiB: start={start}, peak={peak}"
        );
    }
    if let (Some(start), Some(end)) = (fd_start, fd_end) {
        assert!(
            end <= start.saturating_add(8),
            "release recovery leaked file descriptors: start={start}, peak={fd_peak:?}, end={end}"
        );
    }
    eprintln!(
        "external_release_10k resources rss_start={rss_start:?} rss_peak={rss_peak:?} rss_end={rss_end:?} fd_start={fd_start:?} fd_peak={fd_peak:?} fd_end={fd_end:?}"
    );
    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_release_fallback_storm_is_bounded_for_five_rounds() {
    for round in 0..5 {
        tokio::time::timeout(Duration::from_secs(5), async {
            while account_release_fallback_semaphore().available_permits()
                != ACCOUNT_RELEASE_FALLBACK_MAX_IN_FLIGHT
            {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("previous fallback tasks must drain");

        let accepted_before = ACCOUNT_RELEASE_FALLBACK_ACCEPTED.load(Ordering::Acquire);
        let rejected_before = ACCOUNT_RELEASE_FALLBACK_REJECTED.load(Ordering::Acquire);
        let finished_before = ACCOUNT_RELEASE_FALLBACK_FINISHED.load(Ordering::Acquire);
        let gate = Arc::new(Semaphore::new(0));
        let mut accepted = 0usize;

        for _ in 0..10_000 {
            let gate = gate.clone();
            accepted += usize::from(spawn_external_release_fallback(
                "test external release fallback bound",
                async move {
                    let _permit = gate.acquire().await.expect("test gate remains open");
                    Ok(())
                },
            ));
        }

        assert_eq!(
            accepted, ACCOUNT_RELEASE_FALLBACK_MAX_IN_FLIGHT,
            "round {round}: fallback must never create waiting tasks beyond the hard cap"
        );
        assert_eq!(
            ACCOUNT_RELEASE_FALLBACK_ACCEPTED
                .load(Ordering::Acquire)
                .saturating_sub(accepted_before),
            ACCOUNT_RELEASE_FALLBACK_MAX_IN_FLIGHT as u64
        );
        assert_eq!(
            ACCOUNT_RELEASE_FALLBACK_REJECTED
                .load(Ordering::Acquire)
                .saturating_sub(rejected_before),
            (10_000 - ACCOUNT_RELEASE_FALLBACK_MAX_IN_FLIGHT) as u64
        );
        assert_eq!(account_release_fallback_semaphore().available_permits(), 0);

        gate.add_permits(accepted);
        tokio::time::timeout(Duration::from_secs(5), async {
            while ACCOUNT_RELEASE_FALLBACK_FINISHED
                .load(Ordering::Acquire)
                .saturating_sub(finished_before)
                < accepted as u64
            {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("accepted fallback tasks must finish");
        assert_eq!(
            account_release_fallback_semaphore().available_permits(),
            ACCOUNT_RELEASE_FALLBACK_MAX_IN_FLIGHT
        );
    }
}

#[test]
fn external_release_ready_queue_bypasses_more_than_one_batch_of_poison_for_five_rounds() {
    for round in 0..5u64 {
        let semaphore = Arc::new(Semaphore::new(ACCOUNT_RELEASE_BATCH_SIZE + 2));
        let mut state = AccountReleaseDispatcherState::default();
        let now = Instant::now();
        for index in 0..=ACCOUNT_RELEASE_BATCH_SIZE {
            let intent = AccountReleaseIntent {
                platform: Platform::Claude,
                pool_id: round + 1,
                lease_id: format!("poison-{round}-{index}"),
                release_kind: AccountLeaseReleaseKind::Confirmed,
            };
            state.order.push_back(intent.clone());
            state.pending.insert(
                intent,
                AccountPendingRelease {
                    _permit: semaphore.clone().try_acquire_owned().unwrap(),
                    _local_account_permit: None,
                    _local_global_permit: None,
                    failures: 20,
                    next_attempt_at: now + Duration::from_secs(30),
                },
            );
        }
        let healthy = AccountReleaseIntent {
            platform: Platform::Claude,
            pool_id: round + 10_000,
            lease_id: format!("healthy-{round}"),
            release_kind: AccountLeaseReleaseKind::Confirmed,
        };
        state.order.push_back(healthy.clone());
        state.pending.insert(
            healthy.clone(),
            AccountPendingRelease {
                _permit: semaphore.clone().try_acquire_owned().unwrap(),
                _local_account_permit: None,
                _local_global_permit: None,
                failures: 0,
                next_attempt_at: now,
            },
        );

        let (batch, next_attempt_at) = state.next_ready_batch(now, ACCOUNT_RELEASE_BATCH_SIZE);
        assert_eq!(batch, vec![healthy], "round {round}");
        assert_eq!(next_attempt_at, Some(now + Duration::from_secs(30)));
    }
}

#[test]
fn external_release_transport_backoff_retains_but_does_not_send_new_work() {
    let semaphore = Arc::new(Semaphore::new(1));
    let now = Instant::now();
    let retry_at = now + Duration::from_secs(30);
    let intent = AccountReleaseIntent {
        platform: Platform::Claude,
        pool_id: 1,
        lease_id: "queued-during-outage".to_string(),
        release_kind: AccountLeaseReleaseKind::Confirmed,
    };
    let mut state = AccountReleaseDispatcherState {
        system_failures: 10,
        system_retry_at: Some(retry_at),
        ..Default::default()
    };
    state.order.push_back(intent.clone());
    state.pending.insert(
        intent,
        AccountPendingRelease {
            _permit: semaphore.try_acquire_owned().unwrap(),
            _local_account_permit: None,
            _local_global_permit: None,
            failures: 0,
            next_attempt_at: now,
        },
    );
    assert_eq!(
        state.next_ready_batch(now, ACCOUNT_RELEASE_BATCH_SIZE),
        (Vec::new(), Some(retry_at))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn real_redis_external_poison_does_not_block_or_emit_false_capacity_for_five_rounds() {
    let Some(url) = crate::storage::integration_test_url("CLAUDE_POOL_TEST_REDIS_URL") else {
        eprintln!("跳过 Redis external release poison 测试：未设置 CLAUDE_POOL_TEST_REDIS_URL");
        return;
    };

    for round in 0..5u64 {
        let mut config = Config::default();
        config.redis.url = Some(url.clone());
        config.redis.key_prefix = format!("claude_pool:test:{}", uuid::Uuid::new_v4());
        let redis = Arc::new(RedisStore::connect(&config).await.unwrap());
        let poison_pool = 20_000 + round;
        redis
            .set_external_release_wrongtype_for_test(Platform::Claude, poison_pool, true)
            .await
            .unwrap();
        let capacity_signal = Arc::new(CapacitySignal::default());
        let selection_runtime_snapshot = Arc::new(SyncMutex::new(None));
        let dispatcher = AccountReleaseDispatcher::new(
            redis.clone(),
            Arc::new(HashMap::from([(Platform::Claude, capacity_signal.clone())])),
            selection_runtime_snapshot,
        );
        let poison_permit = dispatcher.try_reserve().unwrap();
        dispatcher.enqueue(
            AccountReleaseIntent {
                platform: Platform::Claude,
                pool_id: poison_pool,
                lease_id: "poison".to_string(),
                release_kind: AccountLeaseReleaseKind::Confirmed,
            },
            poison_permit,
            None,
            None,
        );
        tokio::time::timeout(Duration::from_secs(1), async {
            while dispatcher.stats.retries.load(Ordering::Acquire) == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("round {round}: poison intent did not enter retry"));

        let completed_before = dispatcher.stats.completed.load(Ordering::Acquire);
        let mut capacity_waiter = capacity_signal.register();
        let healthy_permit = dispatcher.try_reserve().unwrap();
        dispatcher.enqueue(
            AccountReleaseIntent {
                platform: Platform::Claude,
                pool_id: poison_pool + 100,
                lease_id: "already-absent".to_string(),
                release_kind: AccountLeaseReleaseKind::Confirmed,
            },
            healthy_permit,
            None,
            None,
        );
        tokio::time::timeout(Duration::from_millis(500), async {
            while dispatcher.stats.completed.load(Ordering::Acquire) == completed_before {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("round {round}: healthy release was blocked by poison"));
        assert_eq!(dispatcher.pending_len(), 1, "round {round}");
        assert!(
            tokio::time::timeout(Duration::from_millis(50), capacity_waiter.wait_for_change())
                .await
                .is_err(),
            "round {round}: removed=false must not create a capacity wake"
        );

        redis
            .set_external_release_wrongtype_for_test(Platform::Claude, poison_pool, false)
            .await
            .unwrap();
        assert!(
            dispatcher.drain(Duration::from_secs(2)).await.drained,
            "round {round}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn local_capacity_permit_stays_held_until_redis_release_recovers() {
    let Some(url) = crate::storage::integration_test_url("CLAUDE_POOL_TEST_REDIS_URL") else {
        eprintln!("跳过 Redis release recovery test：未设置 CLAUDE_POOL_TEST_REDIS_URL");
        return;
    };

    let pool_id = 28_431;
    let mut config = Config::default();
    config.redis.url = Some(url);
    config.redis.key_prefix = format!("claude_pool:test:{}", uuid::Uuid::new_v4());
    let redis = Arc::new(RedisStore::connect(&config).await.unwrap());
    redis
        .set_external_release_wrongtype_for_test(Platform::Claude, pool_id, true)
        .await
        .unwrap();

    let account_gates = Arc::new(std::array::from_fn(|_| SyncMutex::new(HashMap::new())));
    let gate = Arc::new(LocalConcurrencyGate::default());
    account_gates[local_account_gate_shard(pool_id)]
        .lock()
        .insert(pool_id, gate.clone());
    let local_permit =
        try_acquire_local_concurrency(&gate, 1, Some(account_gates.clone()), Some(pool_id))
            .unwrap();
    let capacity_signal = Arc::new(CapacitySignal::default());
    let dispatcher = AccountReleaseDispatcher::new(
        redis.clone(),
        Arc::new(HashMap::from([(Platform::Claude, capacity_signal.clone())])),
        Arc::new(SyncMutex::new(None)),
    );
    dispatcher.enqueue(
        AccountReleaseIntent {
            platform: Platform::Claude,
            pool_id,
            lease_id: "local-capacity-recovery".to_string(),
            release_kind: AccountLeaseReleaseKind::Confirmed,
        },
        dispatcher.try_reserve().unwrap(),
        Some(local_permit),
        None,
    );

    tokio::time::timeout(Duration::from_secs(2), async {
        while dispatcher.stats.retries.load(Ordering::Acquire) == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the Redis release fault reaches retry");
    assert_eq!(gate.in_flight(), 1);
    assert!(
        account_gates[local_account_gate_shard(pool_id)]
            .lock()
            .contains_key(&pool_id)
    );
    let mut waiter = capacity_signal.register();
    assert!(
        tokio::time::timeout(Duration::from_millis(50), waiter.wait_for_change())
            .await
            .is_err(),
        "a failed Redis release must not advertise the local slot"
    );

    redis
        .set_external_release_wrongtype_for_test(Platform::Claude, pool_id, false)
        .await
        .unwrap();
    assert!(dispatcher.drain(Duration::from_secs(3)).await.drained);
    assert_eq!(gate.in_flight(), 0);
    assert!(
        !account_gates[local_account_gate_shard(pool_id)]
            .lock()
            .contains_key(&pool_id)
    );
    tokio::time::timeout(Duration::from_secs(1), waiter.wait_for_change())
        .await
        .expect("successful Redis release wakes local capacity waiters");
}
