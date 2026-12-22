//! Regression: waiting mode must not lose requests solely to an intact cooldown.
use super::*;

fn manager_with_cooldown(duration: StdDuration, queue: u32) -> Arc<MultiTokenManager> {
    let mut config = Config::default();
    config.credential_dispatch_max_wait_secs = 1;
    config.dispatch_max_queued_requests = queue;
    let manager = Arc::new(
        MultiTokenManager::new(
            config,
            vec![api_key_credential("synthetic-cooldown-wait-only")],
            None,
            None,
            false,
        )
        .unwrap(),
    );
    let mut entries = manager.entries.lock();
    entries[0].cooldown_until = Some(Instant::now() + duration);
    entries[0].cooldown_reason = Some("content_refusal".into());
    drop(entries);
    manager
}

#[tokio::test]
async fn wait_mode_preserves_cooldown_until_natural_expiry_then_selects() {
    let manager = manager_with_cooldown(StdDuration::from_millis(100), 2);
    let protected_until = manager.entries.lock()[0].cooldown_until.unwrap();
    let mut context = manager
        .acquire_context_for_session_with_mode(
            None,
            None,
            &HashSet::new(),
            AcquireMode::WaitForCapacityMax(StdDuration::from_secs(1)),
            1,
        )
        .await
        .expect("allowed waiting should survive intact cooldown");
    assert!(
        Instant::now() >= protected_until,
        "must not select before protection expires"
    );
    assert_eq!(context.id, 1);
    assert_eq!(manager.snapshot().queued_requests, 0);
    assert_eq!(manager.snapshot().global_in_flight_requests, 1);
    context.release_in_flight();
}

async fn wait_until_queued(manager: &MultiTokenManager) {
    tokio::time::timeout(StdDuration::from_secs(1), async {
        while manager.queued_requests.load(Ordering::Acquire) != 1 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("waiter must use the existing bounded queue");
}

#[tokio::test]
async fn default_wait_uses_its_existing_finite_config_deadline() {
    let manager = manager_with_cooldown(StdDuration::from_millis(80), 2);
    let until = manager.entries.lock()[0].cooldown_until.unwrap();
    let mut context = manager.acquire_context(None).await.unwrap();
    assert!(Instant::now() >= until);
    context.release_in_flight();
    assert_eq!(manager.snapshot().queued_requests, 0);
}

#[tokio::test]
async fn bounded_wait_deadline_expires_without_selection_or_weakening_cooldown() {
    let manager = manager_with_cooldown(StdDuration::from_secs(1), 2);
    let until = manager.entries.lock()[0].cooldown_until;
    let started = Instant::now();
    let error = manager
        .acquire_context_for_session_with_mode(
            None,
            None,
            &HashSet::new(),
            AcquireMode::WaitForCapacityMax(StdDuration::from_millis(30)),
            1,
        )
        .await
        .err()
        .expect("deadline must be respected");
    assert!(error.to_string().contains("排队等待超时"));
    assert!(started.elapsed() >= StdDuration::from_millis(25));
    assert!(started.elapsed() < StdDuration::from_millis(500));
    assert_eq!(manager.entries.lock()[0].cooldown_until, until);
    assert_eq!(manager.snapshot().queued_requests, 0);
    assert_eq!(manager.snapshot().global_in_flight_requests, 0);
    assert_eq!(manager.snapshot().entries[0].scheduler_selection_count, 0);
}

#[tokio::test]
async fn queued_cooldown_cancel_and_queue_full_leave_no_slot_or_selection() {
    let manager = manager_with_cooldown(StdDuration::from_secs(1), 1);
    let child = manager.clone();
    let waiting = tokio::spawn(async move { child.acquire_context(None).await });
    wait_until_queued(&manager).await;
    let error = manager.acquire_context(None).await.err().unwrap();
    assert!(error.to_string().contains("等待队列已满"));
    assert_eq!(manager.snapshot().global_in_flight_requests, 0);
    assert_eq!(manager.snapshot().entries[0].scheduler_selection_count, 0);
    waiting.abort();
    assert!(waiting.await.err().expect("task aborted").is_cancelled());
    assert_eq!(manager.snapshot().queued_requests, 0);
    assert_eq!(manager.snapshot().global_in_flight_requests, 0);
}

#[tokio::test]
async fn cached_cooldown_does_not_hold_fail_fast_external_overflow_modes() {
    let manager = manager_with_cooldown(StdDuration::from_secs(1), 2);
    let child = manager.clone();
    let waiting = tokio::spawn(async move { child.acquire_context(None).await });
    wait_until_queued(&manager).await;
    for mode in [
        AcquireMode::FailFastOnCapacity,
        AcquireMode::FailFastOnCapacityWaitForRedis(StdDuration::from_millis(50)),
    ] {
        let started = Instant::now();
        let error = manager
            .acquire_context_for_session_with_mode(None, None, &HashSet::new(), mode, 1)
            .await
            .err()
            .unwrap();
        let error = error.downcast_ref::<LocalSchedulerError>().unwrap();
        assert_eq!(error.kind(), LocalSchedulerErrorKind::AllCoolingDown);
        assert!(started.elapsed() < StdDuration::from_millis(150));
        assert_eq!(manager.snapshot().queued_requests, 1);
    }
    waiting.abort();
    let _ = waiting.await;
    assert_eq!(manager.snapshot().queued_requests, 0);
}

#[tokio::test]
async fn zero_config_does_not_introduce_an_unbounded_cooldown_wait() {
    let manager = manager_with_cooldown(StdDuration::from_secs(1), 2);
    let mut unbounded = (**manager.config.read()).clone();
    unbounded.credential_dispatch_max_wait_secs = 0;
    *manager.config.write() = Arc::new(unbounded);
    let error = manager.acquire_context(None).await.err().unwrap();
    assert_eq!(
        error.downcast_ref::<LocalSchedulerError>().unwrap().kind(),
        LocalSchedulerErrorKind::AllCoolingDown
    );
    assert_eq!(manager.snapshot().queued_requests, 0);
}

#[tokio::test]
async fn cooldown_extension_notifications_never_reset_request_deadline() {
    let manager = manager_with_cooldown(StdDuration::from_millis(100), 2);
    let child = manager.clone();
    let started = Instant::now();
    let waiting = tokio::spawn(async move {
        child
            .acquire_context_for_session_with_mode(
                None,
                None,
                &HashSet::new(),
                AcquireMode::WaitForCapacityMax(StdDuration::from_millis(150)),
                1,
            )
            .await
    });
    wait_until_queued(&manager).await;
    for _ in 0..3 {
        tokio::time::sleep(StdDuration::from_millis(25)).await;
        manager.entries.lock()[0].cooldown_until = Some(Instant::now() + StdDuration::from_secs(1));
        manager.notify_dispatch_state_changed();
    }
    let error = waiting.await.unwrap().err().unwrap();
    assert!(error.to_string().contains("排队等待超时"));
    assert!(started.elapsed() >= StdDuration::from_millis(130));
    assert!(started.elapsed() < StdDuration::from_millis(600));
    assert_eq!(manager.snapshot().global_in_flight_requests, 0);
    assert_eq!(manager.snapshot().queued_requests, 0);
    assert!(manager.entries.lock()[0].cooldown_until.unwrap() > Instant::now());
}

#[tokio::test]
async fn cooldown_recovery_notification_is_not_lost_before_wait_poll() {
    for _ in 0..10 {
        let manager = manager_with_cooldown(StdDuration::from_secs(1), 1);
        let child = manager.clone();
        let waiting = tokio::spawn(async move { child.acquire_context(None).await });
        wait_until_queued(&manager).await;
        manager.entries.lock()[0].cooldown_until = None;
        manager.notify_dispatch_state_changed();
        let mut context = tokio::time::timeout(StdDuration::from_millis(300), waiting)
            .await
            .expect("registered capacity waiter must observe release")
            .unwrap()
            .unwrap();
        assert_eq!(manager.snapshot().queued_requests, 0);
        context.release_in_flight();
    }
}

#[tokio::test]
async fn expired_cooldown_wait_must_not_select_after_executor_delay() {
    let manager = manager_with_cooldown(StdDuration::from_millis(60), 2);
    let child = manager.clone();
    let waiting = tokio::spawn(async move {
        child
            .acquire_context_for_session_with_mode(
                None,
                None,
                &HashSet::new(),
                AcquireMode::WaitForCapacityMax(StdDuration::from_millis(30)),
                1,
            )
            .await
    });
    wait_until_queued(&manager).await;
    // Simulate an executor pause that spans both cooldown and queue deadline.
    // The local synthetic test makes no requests or network calls.
    std::thread::sleep(StdDuration::from_millis(90));
    let result = waiting.await.unwrap();
    let error = match result {
        Ok(mut context) => {
            context.release_in_flight();
            panic!("expired queued request selected after natural cooldown expiry");
        }
        Err(error) => error,
    };
    assert!(error.to_string().contains("排队等待超时"));
    assert_eq!(manager.snapshot().global_in_flight_requests, 0);
    assert_eq!(manager.snapshot().queued_requests, 0);
    assert_eq!(manager.snapshot().entries[0].scheduler_selection_count, 0);
}

fn redis_manager(store: Arc<RedisStore>, count: usize) -> Arc<MultiTokenManager> {
    let mut config = Config::default();
    config.credential_dispatch_max_wait_secs = 3;
    config.dispatch_max_queued_requests = 2;
    let credentials = (0..count)
        .map(|id| {
            let mut credential = api_key_credential(&format!("isolated-cooldown-{id}"));
            credential.id = Some(id as u64 + 1);
            credential
        })
        .collect();
    Arc::new(
        MultiTokenManager::new_with_stores(
            config,
            credentials,
            None,
            None,
            false,
            None,
            Some(store),
        )
        .unwrap(),
    )
}

async fn sync_isolated_remote_fixture(
    manager: &MultiTokenManager,
    store: &RedisStore,
    ids: &[u64],
) {
    // Initial runtime observation is explicit. The production sync is asynchronous;
    // the test must not race setup with the first otherwise-healthy selection.
    let state = store.scheduler_state_for_credentials(ids).await.unwrap();
    manager.apply_scheduler_states(state);
    manager.notify_dispatch_state_changed();
}

async fn assert_remote_queue_drained(manager: &MultiTokenManager, store: &RedisStore) {
    assert!(
        manager
            .drain_scheduler_redis_releases(StdDuration::from_secs(2))
            .await
    );
    tokio::time::timeout(StdDuration::from_secs(2), async {
        loop {
            let state = store.global_capacity_state().await.unwrap();
            if state.queued_requests == 0 && manager.snapshot().queued_requests == 0 {
                break;
            }
            tokio::time::sleep(StdDuration::from_millis(5)).await;
        }
    })
    .await
    .expect("both local and isolated Redis queue leases drain");
}

#[tokio::test]
async fn redis_cooldown_extension_respects_fixed_deadline_and_cancel_releases_queue() {
    let stores = test_redis_stores_with_shared_namespace(2)
        .await
        .expect("isolated test Redis required");
    let manager = redis_manager(stores[1].clone(), 1);
    stores[0]
        .set_scheduler_cooldown(1, StdDuration::from_secs(1), Some("content_refusal".into()))
        .await
        .unwrap();
    sync_isolated_remote_fixture(&manager, &stores[1], &[1]).await;
    let child = manager.clone();
    let waiting = tokio::spawn(async move {
        child
            .acquire_context_for_session_with_mode(
                None,
                None,
                &HashSet::new(),
                AcquireMode::WaitForCapacityMax(StdDuration::from_millis(1400)),
                1,
            )
            .await
    });
    wait_until_queued(&manager).await;
    tokio::time::sleep(StdDuration::from_millis(450)).await;
    stores[0]
        .set_scheduler_cooldown(1, StdDuration::from_secs(3), Some("content_refusal".into()))
        .await
        .unwrap();
    let error = waiting
        .await
        .unwrap()
        .err()
        .expect("remote extension outlives deadline");
    assert!(error.to_string().contains("排队等待超时"));
    assert_eq!(manager.snapshot().global_in_flight_requests, 0);
    assert_eq!(manager.snapshot().entries[0].scheduler_selection_count, 0);
    assert!(stores[0].get_scheduler_cooldown(1).await.unwrap().is_some());
    assert_remote_queue_drained(&manager, &stores[1]).await;

    // This is a separate fresh request. Explicitly initialize its observed
    // protection instead of depending on the removed candidate-added shared hint.
    sync_isolated_remote_fixture(&manager, &stores[1], &[1]).await;
    assert!(
        manager.entries.lock()[0]
            .cooldown_until
            .is_some_and(|until| until > Instant::now())
    );
    let child = manager.clone();
    let cancelled = tokio::spawn(async move { child.acquire_context(None).await });
    wait_until_queued(&manager).await;
    cancelled.abort();
    let _ = cancelled.await;
    assert_remote_queue_drained(&manager, &stores[1]).await;
    assert_eq!(manager.snapshot().global_in_flight_requests, 0);
    assert!(stores[0].get_scheduler_cooldown(1).await.unwrap().is_some());
}

#[tokio::test]
async fn remote_candidate_recovery_invalidates_wait_cache_without_blocking_fail_fast() {
    let stores = test_redis_stores_with_shared_namespace(2)
        .await
        .expect("isolated test Redis required");
    let manager = redis_manager(stores[1].clone(), 2);
    for id in [1, 2] {
        stores[0]
            .set_scheduler_cooldown(id, StdDuration::from_secs(3), Some("api_rate_limit".into()))
            .await
            .unwrap();
    }
    sync_isolated_remote_fixture(&manager, &stores[1], &[1, 2]).await;
    let child = manager.clone();
    let waiting = tokio::spawn(async move { child.acquire_context(None).await });
    wait_until_queued(&manager).await;
    let error = manager
        .acquire_context_for_session_with_mode(
            None,
            None,
            &HashSet::new(),
            AcquireMode::FailFastOnCapacityWaitForRedis(StdDuration::from_millis(50)),
            1,
        )
        .await
        .err()
        .unwrap();
    assert_eq!(
        error.downcast_ref::<LocalSchedulerError>().unwrap().kind(),
        LocalSchedulerErrorKind::AllCoolingDown
    );
    assert!(error.to_string().contains("retry_after_secs="));
    assert_eq!(manager.snapshot().queued_requests, 1);
    // A separate store connection restores a pre-existing candidate in the isolated
    // namespace; production cooldowns or credentials are never touched.
    stores[0].clear_scheduler_cooldown(2).await.unwrap();
    let mut context = tokio::time::timeout(StdDuration::from_secs(2), waiting)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(context.id, 2);
    assert!(stores[0].get_scheduler_cooldown(1).await.unwrap().is_some());
    context.release_in_flight();
    assert_remote_queue_drained(&manager, &stores[1]).await;
    assert_eq!(manager.snapshot().global_in_flight_requests, 0);
}

#[tokio::test]
async fn redis_permit_confirmed_after_cooldown_deadline_is_released_before_token_selection() {
    let stores = test_redis_stores_with_shared_namespace(2)
        .await
        .expect("isolated test Redis required");
    let manager = redis_manager(stores[1].clone(), 1);
    stores[0]
        .set_scheduler_cooldown(1, StdDuration::from_secs(1), Some("content_refusal".into()))
        .await
        .unwrap();
    sync_isolated_remote_fixture(&manager, &stores[1], &[1]).await;
    let excluded = HashSet::new();
    let max_wait = StdDuration::from_millis(1500);
    let acquiring = manager.acquire_context_for_session_with_mode(
        None,
        None,
        &excluded,
        AcquireMode::WaitForCapacityMax(max_wait),
        1,
    );
    tokio::pin!(acquiring);
    // Poll up to the asynchronous permit confirmation, then deliberately hold this
    // future unpolled while the other connection verifies the committed Redis lease.
    let mut deadline_upper_bound = None;
    tokio::time::timeout(StdDuration::from_millis(1400), async {
        loop {
            let ready = std::future::poll_fn(|cx| match acquiring.as_mut().poll(cx) {
                std::task::Poll::Ready(result) => std::task::Poll::Ready(Some(result)),
                std::task::Poll::Pending => std::task::Poll::Ready(None),
            })
            .await;
            assert!(
                ready.is_none(),
                "permit confirmation must remain pending at observed provisional slot"
            );
            // The wait starts on first poll, not when the Redis fixture was written.
            deadline_upper_bound.get_or_insert_with(|| Instant::now() + max_wait);
            if manager.entries.lock()[0].in_flight_requests == 1 {
                assert_eq!(manager.queued_requests.load(Ordering::Acquire), 1);
                break;
            }
            tokio::time::sleep(StdDuration::from_millis(2)).await;
        }
    })
    .await
    .expect("natural cooldown expiry reaches a provisional permit");
    tokio::time::timeout(StdDuration::from_millis(400), async {
        loop {
            let state = stores[0]
                .scheduler_state_for_credentials(&[1])
                .await
                .unwrap();
            if state
                .get(&1)
                .is_some_and(|entry| !entry.in_flight_leases.is_empty())
            {
                break;
            }
            tokio::time::sleep(StdDuration::from_millis(2)).await;
        }
    })
    .await
    .expect("isolated Redis confirmed the permit while acquiring future was unpolled");
    tokio::time::sleep_until(deadline_upper_bound.unwrap().into()).await;
    let error = acquiring
        .await
        .err()
        .expect("expired confirmed permit cannot be returned as a context");
    assert_eq!(
        error.downcast_ref::<LocalSchedulerError>().unwrap().kind(),
        LocalSchedulerErrorKind::QueueTimeout
    );
    assert!(error.to_string().contains("排队等待超时"));
    assert_eq!(manager.snapshot().global_in_flight_requests, 0);
    assert_eq!(manager.snapshot().entries[0].scheduler_selection_count, 0);
    assert_remote_queue_drained(&manager, &stores[1]).await;
    let state = stores[0]
        .scheduler_state_for_credentials(&[1])
        .await
        .unwrap();
    assert!(
        state
            .get(&1)
            .is_none_or(|entry| entry.in_flight_leases.is_empty())
    );
}

#[tokio::test]
async fn atomic_cooldown_fence_is_opt_in_and_blocks_global_model_and_unknown_before_lease() {
    use sha2::Digest;
    let store = test_redis_store()
        .await
        .expect("isolated test Redis required");
    let model = "claude-sonnet-4.5";
    let hash = format!(
        "{:x}",
        sha2::Sha256::digest(crate::model::model_identity::canonical_model_id(model).as_bytes())
    );
    let model_key = format!("scheduler:cooldown:1:model:{hash}");
    let global_key = "scheduler:cooldown:1";
    let fence = |id, model| {
        store.acquire_dispatch_lease_owned_outcome_with_cooldown_fence(
            1,
            id,
            3,
            10,
            1,
            Some(StdDuration::from_secs(30)),
            "api",
            None,
            model,
        )
    };
    store
        .set_scheduler_cooldown(1, StdDuration::from_secs(3), Some("content_refusal".into()))
        .await
        .unwrap();
    assert!(matches!(
        fence(100, Some(None)).await.unwrap(),
        DispatchLeaseOutcome::CoolingDown {
            global_remaining_ms: 1..,
            ..
        }
    ));
    let state = store.scheduler_state_for_credentials(&[1]).await.unwrap();
    assert!(
        state
            .get(&1)
            .is_none_or(|entry| entry.in_flight_leases.is_empty())
    );
    assert_eq!(
        store
            .global_capacity_state()
            .await
            .unwrap()
            .in_flight_requests,
        0
    );

    // Legacy callers are intentionally unchanged: no optional fence means no new check.
    assert!(matches!(
        store
            .acquire_dispatch_lease_owned_outcome(
                1,
                101,
                3,
                10,
                1,
                Some(StdDuration::from_secs(30)),
                "api",
                None
            )
            .await
            .unwrap(),
        DispatchLeaseOutcome::Acquired(_)
    ));
    store.clear_in_flight_leases(1, None).await.unwrap();
    store.clear_scheduler_cooldown(1).await.unwrap();
    // The atomic lease script compares both fences against Redis TIME.
    let active_until = store.server_time_ms().await.unwrap() + 2000;
    store
        .set_json(
            &model_key,
            &serde_json::json!({"until_ms":active_until,"model":model}),
            4,
        )
        .await
        .unwrap();
    assert!(matches!(
        fence(102, Some(Some("claude-sonnet-4-5"))).await.unwrap(),
        DispatchLeaseOutcome::CoolingDown {
            model_remaining_ms: 1..,
            ..
        }
    ));
    assert!(matches!(
        fence(103, Some(None)).await.unwrap(),
        DispatchLeaseOutcome::Acquired(_)
    ));
    store.clear_in_flight_leases(1, None).await.unwrap();
    for value in [
        serde_json::json!("bad-json-shape"),
        serde_json::json!({}),
        serde_json::json!({"until_ms":"0"}),
        serde_json::json!({"until_ms":false}),
    ] {
        store.set_json(global_key, &value, 4).await.unwrap();
        assert!(matches!(
            fence(104, Some(Some(model))).await.unwrap(),
            DispatchLeaseOutcome::CoolingDown {
                global_remaining_ms: 1..,
                ..
            }
        ));
        assert_eq!(
            store
                .global_capacity_state()
                .await
                .unwrap()
                .in_flight_requests,
            0
        );
    }
    let expired_at = store.server_time_ms().await.unwrap() - 100;
    store
        .set_json(global_key, &serde_json::json!({"until_ms":expired_at}), 4)
        .await
        .unwrap();
    store.del(&model_key).await.unwrap();
    let state = store.scheduler_state_for_credentials(&[1]).await.unwrap();
    assert!(state[&1].cooldown.is_none());
    assert!(
        store
            .get_json::<serde_json::Value>(global_key)
            .await
            .unwrap()
            .is_some(),
        "reading an expired snapshot must not delete shared protection"
    );
    assert!(matches!(
        fence(105, Some(Some(model))).await.unwrap(),
        DispatchLeaseOutcome::Acquired(_)
    ));
    store.clear_in_flight_leases(1, None).await.unwrap();
    store.del(global_key).await.unwrap();
    assert!(matches!(
        fence(106, Some(Some(model))).await.unwrap(),
        DispatchLeaseOutcome::Acquired(_)
    ));
    store.clear_in_flight_leases(1, None).await.unwrap();
}

async fn isolated_redis_connection() -> redis::aio::MultiplexedConnection {
    let url = crate::storage::integration_test_url("KIRO_RS_TEST_REDIS_URL")
        .expect("isolated Redis required");
    redis::Client::open(url)
        .unwrap()
        .get_multiplexed_async_connection()
        .await
        .unwrap()
}

#[tokio::test]
async fn atomic_fence_numeric_extremes_remain_unknown_without_integer_or_instant_overflow() {
    let store = test_redis_store()
        .await
        .expect("isolated test Redis required");
    let mut connection = isolated_redis_connection().await;
    for (number, raw) in [
        "{\"until_ms\":NaN}",
        "{\"until_ms\":Infinity}",
        "{\"until_ms\":-Infinity}",
        "{\"until_ms\":1e300}",
        "{\"until_ms\":-1}",
        "{\"until_ms\":1.5}",
        "{\"until_ms\":\"0\"}",
        "{broken-json",
        "null",
        "[]",
    ]
    .iter()
    .enumerate()
    {
        let _: () = redis::cmd("SET")
            .arg(store.key("scheduler:cooldown:1"))
            .arg(raw)
            .arg("EX")
            .arg(5)
            .query_async(&mut connection)
            .await
            .unwrap();
        let result = store
            .acquire_dispatch_lease_owned_outcome_with_cooldown_fence(
                1,
                200 + number as u64,
                3,
                10,
                1,
                Some(StdDuration::from_secs(30)),
                "api",
                None,
                Some(None),
            )
            .await
            .unwrap();
        let DispatchLeaseOutcome::CoolingDown {
            global_remaining_ms,
            model_remaining_ms,
        } = result
        else {
            panic!("malformed global cooldown must remain protected; raw={raw}");
        };
        assert_eq!(
            global_remaining_ms.saturating_sub(model_remaining_ms),
            1000,
            "malformed global cooldown must retain its 1s floor without adding a model cooldown; raw={raw}"
        );
        assert_eq!(
            store
                .global_capacity_state()
                .await
                .unwrap()
                .in_flight_requests,
            0
        );
    }
    let _: () = redis::cmd("SET")
        .arg(store.key("scheduler:cooldown:1"))
        .arg("{\"until_ms\":0}")
        .arg("EX")
        .arg(5)
        .query_async(&mut connection)
        .await
        .unwrap();
    assert!(matches!(
        store
            .acquire_dispatch_lease_owned_outcome_with_cooldown_fence(
                1,
                300,
                3,
                10,
                1,
                Some(StdDuration::from_secs(30)),
                "api",
                None,
                Some(None)
            )
            .await
            .unwrap(),
        DispatchLeaseOutcome::Acquired(_)
    ));
    store.clear_in_flight_leases(1, None).await.unwrap();
}

async fn eval_calls(connection: &mut redis::aio::MultiplexedConnection) -> u64 {
    let info: String = redis::cmd("INFO")
        .arg("commandstats")
        .query_async(connection)
        .await
        .unwrap();
    info.lines()
        .find(|line| line.starts_with("cmdstat_eval:"))
        .and_then(|line| line.split("calls=").nth(1))
        .and_then(|line| line.split(',').next())
        .and_then(|text| text.parse().ok())
        .unwrap_or(0)
}

#[tokio::test]
#[ignore = "exclusive isolated Redis commandstat accounting; run separately with --ignored"]
async fn persistent_unknown_global_and_model_fences_bound_lua_calls_and_cancel_cleanly() {
    use sha2::Digest;
    for model_scope in [false, true] {
        let store = test_redis_store()
            .await
            .expect("isolated test Redis required");
        let manager = redis_manager(store.clone(), 1);
        let mut connection = isolated_redis_connection().await;
        let model = "claude-sonnet-4.5";
        let key = if model_scope {
            let hash = format!(
                "{:x}",
                sha2::Sha256::digest(
                    crate::model::model_identity::canonical_model_id(model).as_bytes()
                )
            );
            format!("scheduler:cooldown:1:model:{hash}")
        } else {
            "scheduler:cooldown:1".into()
        };
        let _: () = redis::cmd("SET")
            .arg(store.key(&key))
            .arg("{\"until_ms\":\"unknown\"}")
            .arg("EX")
            .arg(10)
            .query_async(&mut connection)
            .await
            .unwrap();
        {
            let mut entries = manager.entries.lock();
            entries[0].cooldown_until = Some(Instant::now() + StdDuration::from_millis(100));
            entries[0].cooldown_reason = Some("content_refusal".into());
        }
        let before = eval_calls(&mut connection).await;
        let child = manager.clone();
        let waiting = tokio::spawn(async move {
            child
                .acquire_context_for_session_with_mode(
                    Some(model),
                    None,
                    &HashSet::new(),
                    AcquireMode::WaitForCapacityMax(StdDuration::from_millis(1400)),
                    1,
                )
                .await
        });
        wait_until_queued(&manager).await;
        // Ordinary state epochs and invalid remote snapshots must not defeat the
        // private retry floor. This is noisy observation, not protection removal.
        for _ in 0..15 {
            tokio::time::sleep(StdDuration::from_millis(40)).await;
            manager.notify_dispatch_state_changed();
        }
        let error = waiting
            .await
            .unwrap()
            .err()
            .expect("unknown protection cannot create a context");
        assert!(error.to_string().contains("排队等待超时"));
        assert_eq!(manager.snapshot().global_in_flight_requests, 0);
        assert_eq!(manager.snapshot().entries[0].scheduler_selection_count, 0);
        assert_remote_queue_drained(&manager, &store).await;
        let calls = eval_calls(&mut connection).await - before;
        eprintln!("persistent_unknown_fence model_scope={model_scope} eval_calls={calls}");
        assert!(
            calls <= 20,
            "unknown cooldown must not generate a Redis busy loop: {calls}"
        );

        let child = manager.clone();
        {
            let mut entries = manager.entries.lock();
            entries[0].cooldown_until = Some(Instant::now() + StdDuration::from_millis(10));
            entries[0].cooldown_reason = Some("content_refusal".into());
        }
        let cancel = tokio::spawn(async move {
            child
                .acquire_context_for_session_with_mode(
                    Some(model),
                    None,
                    &HashSet::new(),
                    AcquireMode::WaitForCapacityMax(StdDuration::from_secs(3)),
                    1,
                )
                .await
        });
        wait_until_queued(&manager).await;
        tokio::time::sleep(StdDuration::from_millis(100)).await;
        cancel.abort();
        let _ = cancel.await;
        assert_remote_queue_drained(&manager, &store).await;
        assert_eq!(manager.snapshot().global_in_flight_requests, 0);
    }
}

#[tokio::test]
async fn cooldown_wait_honors_redis_degraded_remaining_budget_with_and_without_global_limit() {
    for global_limit in [0, 3] {
        let manager = manager_with_cooldown(StdDuration::from_millis(350), 2);
        let mut config = (**manager.config.read()).clone();
        config.credential_dispatch_max_wait_secs = global_limit;
        *manager.config.write() = Arc::new(config);
        let mode = AcquireMode::WaitForCapacityRedisDegradedMax(StdDuration::from_secs(2))
            .with_remaining_wait(StdDuration::from_millis(80));
        let started = Instant::now();
        let error = manager
            .acquire_context_for_session_with_mode(None, None, &HashSet::new(), mode, 1)
            .await
            .err()
            .expect("cooldown outlives the original request's remaining dispatch budget");
        assert_eq!(
            error.downcast_ref::<LocalSchedulerError>().unwrap().kind(),
            LocalSchedulerErrorKind::QueueTimeout,
            "global_limit={global_limit}: {error}"
        );
        assert!(started.elapsed() < StdDuration::from_millis(250));
        assert_eq!(manager.snapshot().entries[0].scheduler_selection_count, 0);
        assert_eq!(manager.snapshot().global_in_flight_requests, 0);
        assert_eq!(manager.snapshot().queued_requests, 0);
    }
}

#[tokio::test]
async fn retry_does_not_inherit_new_cooldown_wait_from_shared_cache() {
    let manager = manager_with_cooldown(StdDuration::from_secs(2), 2);
    let child = manager.clone();
    let first = tokio::spawn(async move { child.acquire_context(None).await });
    wait_until_queued(&manager).await;
    let started = Instant::now();
    let error = manager
        .acquire_context_for_dispatch(
            None,
            None,
            &HashSet::new(),
            AcquireMode::WaitForCapacityMax(StdDuration::from_millis(100)),
            DispatchAdmission::Retry,
            1,
            None,
        )
        .await
        .err()
        .expect("an upstream retry must preserve the old all-cooling-down result");
    assert_eq!(
        error.downcast_ref::<LocalSchedulerError>().unwrap().kind(),
        LocalSchedulerErrorKind::AllCoolingDown
    );
    assert!(started.elapsed() < StdDuration::from_millis(80));
    assert_eq!(manager.snapshot().queued_requests, 1);
    assert_eq!(manager.snapshot().entries[0].scheduler_selection_count, 0);
    first.abort();
    let _ = first.await;
    assert_eq!(manager.snapshot().queued_requests, 0);
}

#[tokio::test]
async fn rejected_remote_candidate_does_not_delay_a_recovered_alternate() {
    for hard_excluded in [false, true] {
        let store = test_redis_store()
            .await
            .expect("isolated test Redis required");
        let manager = redis_manager(store.clone(), if hard_excluded { 3 } else { 2 });
        let blocked_id = if hard_excluded { 2 } else { 1 };
        let recovered_id = blocked_id + 1;
        let mut connection = isolated_redis_connection().await;
        let _: () = redis::cmd("SET")
            .arg(store.key(format!("scheduler:cooldown:{blocked_id}")))
            .arg("{\"until_ms\":\"unknown\"}")
            .arg("EX")
            .arg(10)
            .query_async(&mut connection)
            .await
            .unwrap();
        // Keep the background observation stale. The real atomic lease fence must
        // reject A, while a later notification announces B's genuine recovery.
        store.set_scheduler_state_delay_millis(1000);
        {
            let mut entries = manager.entries.lock();
            for entry in entries.iter_mut() {
                if hard_excluded && entry.id == 1 {
                    // This ready account is excluded for an independent request
                    // reason; temporary fences must never erase that exclusion.
                    entry.cooldown_until = None;
                    entry.cooldown_reason = None;
                    continue;
                }
                entry.cooldown_until = Some(
                    Instant::now()
                        + if entry.id == blocked_id {
                            StdDuration::from_millis(40)
                        } else {
                            StdDuration::from_secs(3)
                        },
                );
                entry.cooldown_reason = Some("content_refusal".into());
            }
        }
        let excluded = if hard_excluded {
            HashSet::from([1])
        } else {
            HashSet::new()
        };
        let child = manager.clone();
        let waiting = tokio::spawn(async move {
            child
                .acquire_context_for_session_with_mode(
                    None,
                    None,
                    &excluded,
                    AcquireMode::WaitForCapacityMax(StdDuration::from_millis(600)),
                    1,
                )
                .await
        });
        wait_until_queued(&manager).await;
        tokio::time::timeout(StdDuration::from_millis(300), async {
            loop {
                let rejected = store.scheduler_test_cooldown_fence_outcomes() > 0;
                if rejected {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("actual Redis fence must reject the protected candidate");
        {
            let mut entries = manager.entries.lock();
            let recovered = entries
                .iter_mut()
                .find(|entry| entry.id == recovered_id)
                .unwrap();
            recovered.cooldown_until = None;
            recovered.cooldown_reason = None;
        }
        manager.notify_dispatch_state_changed();
        let mut context = tokio::time::timeout(StdDuration::from_millis(250), waiting)
            .await
            .expect("healthy alternate must not wait behind another candidate's fence")
            .unwrap()
            .unwrap();
        assert_eq!(context.id, recovered_id);
        assert_eq!(
            manager
                .snapshot()
                .entries
                .iter()
                .filter(|e| e.id != recovered_id)
                .map(|e| e.scheduler_selection_count)
                .sum::<u64>(),
            0
        );
        context.release_in_flight();
        assert_remote_queue_drained(&manager, &store).await;
        store.set_scheduler_state_delay_millis(0);
    }
}

#[tokio::test]
async fn global_wait_limit_still_bounds_a_longer_redis_degraded_cooldown_budget() {
    let manager = manager_with_cooldown(StdDuration::from_secs(2), 2);
    let started = Instant::now();
    let error = manager
        .acquire_context_for_session_with_mode(
            None,
            None,
            &HashSet::new(),
            AcquireMode::WaitForCapacityRedisDegradedMax(StdDuration::from_secs(3)),
            1,
        )
        .await
        .err()
        .expect("the original one-second global limit still applies");
    assert_eq!(
        error.downcast_ref::<LocalSchedulerError>().unwrap().kind(),
        LocalSchedulerErrorKind::QueueTimeout
    );
    assert!(started.elapsed() < StdDuration::from_millis(1500));
    assert_eq!(manager.snapshot().global_in_flight_requests, 0);
    assert_eq!(manager.snapshot().queued_requests, 0);
}

#[tokio::test]
async fn differing_fence_expiries_preserve_hard_exclusions_and_select_after_natural_retry_floor() {
    let store = test_redis_store()
        .await
        .expect("isolated test Redis required");
    let manager = redis_manager(store.clone(), 3);
    let mut connection = isolated_redis_connection().await;
    for id in [1, 2] {
        let _: () = redis::cmd("SET")
            .arg(store.key(format!("scheduler:cooldown:{id}")))
            .arg("{\"until_ms\":\"unknown\"}")
            .arg("EX")
            .arg(10)
            .query_async(&mut connection)
            .await
            .unwrap();
    }
    store.set_scheduler_state_delay_millis(2000);
    {
        let mut entries = manager.entries.lock();
        for entry in entries.iter_mut().filter(|e| e.id != 3) {
            entry.cooldown_until = Some(
                Instant::now() + StdDuration::from_millis(if entry.id == 1 { 30 } else { 110 }),
            );
            entry.cooldown_reason = Some("content_refusal".into());
        }
    }
    let first_retry_floor = Instant::now() + StdDuration::from_secs(1);
    let child = manager.clone();
    let waiting = tokio::spawn(async move {
        child
            .acquire_context_for_session_with_mode(
                None,
                None,
                &HashSet::from([3]),
                AcquireMode::WaitForCapacityMax(StdDuration::from_millis(1600)),
                1,
            )
            .await
    });
    wait_until_queued(&manager).await;
    tokio::time::timeout(StdDuration::from_millis(400), async {
        loop {
            if store.scheduler_test_cooldown_fence_outcomes() >= 2 {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("both actual atomic fences must have rejected");
    for id in [1, 2] {
        store.clear_scheduler_cooldown(id).await.unwrap();
    }
    // Simulate fresh observations clearing their local hints. Notifications can
    // reveal other candidates, but may not bypass either candidate's retry floor.
    for _ in 0..5 {
        for entry in manager.entries.lock().iter_mut().filter(|e| e.id != 3) {
            entry.cooldown_until = None;
            entry.cooldown_reason = None;
        }
        manager.notify_dispatch_state_changed();
        tokio::time::sleep(StdDuration::from_millis(20)).await;
    }
    let mut context = tokio::time::timeout(StdDuration::from_millis(1400), waiting)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(
        context.id, 1,
        "the earlier fence expiry must trigger a new scan"
    );
    assert!(Instant::now() >= first_retry_floor);
    assert_eq!(
        manager
            .snapshot()
            .entries
            .iter()
            .find(|e| e.id == 3)
            .unwrap()
            .scheduler_selection_count,
        0
    );
    context.release_in_flight();
    assert_remote_queue_drained(&manager, &store).await;
    store.set_scheduler_state_delay_millis(0);
}

async fn cooldown_queue_delay_fixture(renew: bool) {
    let store = test_redis_store()
        .await
        .expect("isolated test Redis required");
    let manager = redis_manager(store.clone(), 1);
    store.set_scheduler_state_delay_millis(1000);
    store.set_scheduler_queue_test_delays(if renew { 0 } else { 120 }, if renew { 120 } else { 0 });
    {
        let mut entries = manager.entries.lock();
        entries[0].cooldown_until = Some(Instant::now() + StdDuration::from_millis(80));
        entries[0].cooldown_reason = Some("content_refusal".into());
    }
    let started = Instant::now();
    let mut context = manager
        .acquire_context_for_session_with_mode(
            None,
            None,
            &HashSet::new(),
            AcquireMode::WaitForCapacityMax(StdDuration::from_millis(200)),
            1,
        )
        .await
        .unwrap_or_else(|error| {
            panic!("renew={renew}: recovered candidate must be selected before budget: {error}")
        });
    assert!(started.elapsed() < StdDuration::from_millis(195));
    assert_eq!(context.id, 1);
    context.release_in_flight();
    store.set_scheduler_queue_test_delays(0, 0);
    store.set_scheduler_state_delay_millis(0);
    assert_remote_queue_drained(&manager, &store).await;
}

#[tokio::test]
async fn cooldown_v6_queue_acquire_delay_does_not_sleep_past_recovery() {
    cooldown_queue_delay_fixture(false).await;
}

#[tokio::test]
async fn cooldown_v6_queue_renew_delay_does_not_sleep_past_recovery() {
    cooldown_queue_delay_fixture(true).await;
}

#[tokio::test]
async fn cooldown_v6_slot_race_wait_wakes_at_other_candidates_fence_expiry() {
    let store = test_redis_store()
        .await
        .expect("isolated test Redis required");
    let manager = redis_manager(store.clone(), 2);
    let mut config = (**manager.config.read()).clone();
    config.credential_max_concurrent_requests = 1;
    *manager.config.write() = Arc::new(config);
    store.set_scheduler_state_delay_millis(1000);
    store.set_scheduler_queue_test_delays(0, 50);
    // Existing public API deliberately clamps small durations to at least 1s.
    // Preserve that protection; the exact sub-second race fixture writes an
    // isolated, schema-valid value from Redis TIME with its matching PX TTL.
    let clamped = store
        .set_scheduler_cooldown(
            1,
            StdDuration::from_millis(200),
            Some("content_refusal".into()),
        )
        .await
        .unwrap();
    let now = store.server_time_ms().await.unwrap();
    assert!(
        clamped.until_ms >= now as i64 + 900,
        "the production helper's 1s protection floor remains unchanged"
    );
    store.clear_scheduler_cooldown(1).await.unwrap();
    let mut connection = isolated_redis_connection().await;
    let values: Vec<i64> = redis::cmd("EVAL")
        .arg(r#"local t=redis.call('TIME'); local now=tonumber(t[1])*1000+math.floor(tonumber(t[2])/1000); local until_ms=now+200; redis.call('SET',KEYS[1],cjson.encode({until_ms=until_ms,reason='content_refusal'}),'PX',200); return {until_ms,redis.call('PTTL',KEYS[1])}"#)
        .arg(1).arg(store.key("scheduler:cooldown:1"))
        .query_async(&mut connection).await.unwrap();
    assert_eq!(values.len(), 2);
    assert!(
        (190..=200).contains(&values[1]),
        "fixture uses an actual exact 200ms Redis TTL: {:?}",
        values
    );
    let busy = store
        .acquire_dispatch_lease_owned_outcome(
            2,
            987654,
            1,
            1000,
            1,
            Some(StdDuration::from_secs(30)),
            "api",
            None,
        )
        .await
        .unwrap();
    assert!(matches!(
        busy,
        crate::storage::redis_cache::DispatchLeaseOutcome::Acquired(_)
    ));
    {
        let mut entries = manager.entries.lock();
        for entry in entries.iter_mut() {
            entry.cooldown_until = Some(
                Instant::now() + StdDuration::from_millis(if entry.id == 1 { 30 } else { 70 }),
            );
            entry.cooldown_reason = Some("content_refusal".into());
        }
    }
    // Another real waiter consumes rollback capacity credits; A's natural
    // protection expiry, rather than a synthetic notification, must wake this one.
    let mut competing_waiter = manager.capacity_signal.register();
    let competitor = tokio::spawn(async move {
        loop {
            competing_waiter.wait_for_change().await;
        }
    });
    tokio::task::yield_now().await;
    let result = manager
        .acquire_context_for_session_with_mode(
            None,
            None,
            &HashSet::new(),
            AcquireMode::WaitForCapacityMax(StdDuration::from_millis(400)),
            1,
        )
        .await;
    competitor.abort();
    let _ = competitor.await;
    let mut context =
        result.expect("A recovers before deadline after B loses the actual Redis slot race");
    assert_eq!(context.id, 1);
    assert!(
        store.scheduler_test_credential_full_outcomes() > 0,
        "actual Redis CredentialFull rejection required, not a local hint"
    );
    context.release_in_flight();
    store.release_in_flight_lease(2, 987654).await.unwrap();
    store.set_scheduler_state_delay_millis(0);
    store.set_scheduler_queue_test_delays(0, 0);
    assert_remote_queue_drained(&manager, &store).await;
}
#[tokio::test]
async fn cooldown_v6_mcp_only_budget_does_not_change_existing_capacity_wait() {
    let manager = manager_with_cooldown(StdDuration::ZERO, 2);
    manager.entries.lock()[0].cooldown_until = None;
    let mut config = (**manager.config.read()).clone();
    config.credential_max_concurrent_requests = 1;
    *manager.config.write() = Arc::new(config);
    let mut busy = manager.acquire_context(None).await.unwrap();
    let child = manager.clone();
    let waiting = tokio::spawn(async move {
        child
            .acquire_context_for_dispatch_with_version_and_cooldown_budget(
                None,
                None,
                &HashSet::new(),
                AcquireMode::WaitForCapacity,
                DispatchAdmission::New,
                1,
                None,
                None,
                Some(Instant::now() + StdDuration::from_millis(40)),
                None,
            )
            .await
    });
    wait_until_queued(&manager).await;
    tokio::time::sleep(StdDuration::from_millis(100)).await;
    assert!(
        !waiting.is_finished(),
        "the dedicated cooldown budget must not shorten pre-existing capacity waits"
    );
    busy.release_in_flight();
    let mut context = tokio::time::timeout(StdDuration::from_millis(300), waiting)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    context.release_in_flight();
    assert_eq!(manager.snapshot().global_in_flight_requests, 0);
    assert_eq!(manager.snapshot().queued_requests, 0);
}

#[tokio::test]
async fn cooldown_v7_rpm_race_wait_wakes_at_other_candidates_fence_expiry() {
    let store = test_redis_store()
        .await
        .expect("isolated test Redis required");
    let manager = redis_manager(store.clone(), 2);
    // The branch under test must use the real shared RPM atomic producer.
    let _peer = redis_manager(store.clone(), 2);
    let mut config = (**manager.config.read()).clone();
    config.credential_max_concurrent_requests = 1;
    config.credential_rpm = Some(1);
    *manager.config.write() = Arc::new(config);
    store.set_scheduler_state_delay_millis(1000);
    store.set_scheduler_queue_test_delays(0, 50);
    // Existing public API deliberately clamps small durations to at least 1s.
    // Preserve that protection; the exact sub-second race fixture writes an
    // isolated, schema-valid value from Redis TIME with its matching PX TTL.
    let clamped = store
        .set_scheduler_cooldown(
            1,
            StdDuration::from_millis(200),
            Some("content_refusal".into()),
        )
        .await
        .unwrap();
    let now = store.server_time_ms().await.unwrap();
    assert!(
        clamped.until_ms >= now as i64 + 900,
        "the production helper's 1s protection floor remains unchanged"
    );
    store.clear_scheduler_cooldown(1).await.unwrap();
    let mut connection = isolated_redis_connection().await;
    let values: Vec<i64> = redis::cmd("EVAL")
        .arg(r#"local t=redis.call('TIME'); local now=tonumber(t[1])*1000+math.floor(tonumber(t[2])/1000); local until_ms=now+200; redis.call('SET',KEYS[1],cjson.encode({until_ms=until_ms,reason='content_refusal'}),'PX',200); return {until_ms,redis.call('PTTL',KEYS[1])}"#)
        .arg(1).arg(store.key("scheduler:cooldown:1"))
        .query_async(&mut connection).await.unwrap();
    assert_eq!(values.len(), 2);
    assert!(
        (190..=200).contains(&values[1]),
        "fixture uses an actual exact 200ms Redis TTL: {:?}",
        values
    );
    let producer = store.try_record_scheduler_selection(2, 1, 1).await.unwrap();
    assert!(
        matches!(
            producer,
            crate::storage::redis_cache::SchedulerSelectionReservation::Recorded { .. }
        ),
        "real producer consumes B's RPM token"
    );
    manager
        .redis_single_instance
        .store(false, Ordering::Release);
    {
        let mut entries = manager.entries.lock();
        for entry in entries.iter_mut() {
            entry.cooldown_until = Some(
                Instant::now() + StdDuration::from_millis(if entry.id == 1 { 30 } else { 70 }),
            );
            entry.cooldown_reason = Some("content_refusal".into());
        }
    }
    // Another real waiter consumes rollback capacity credits; A's natural
    // protection expiry, rather than a synthetic notification, must wake this one.
    let mut competing_waiter = manager.capacity_signal.register();
    let competitor = tokio::spawn(async move {
        loop {
            competing_waiter.wait_for_change().await;
        }
    });
    tokio::task::yield_now().await;
    let result = manager
        .acquire_context_for_session_with_mode(
            None,
            None,
            &HashSet::new(),
            AcquireMode::WaitForCapacityMax(StdDuration::from_millis(400)),
            1,
        )
        .await;
    competitor.abort();
    let _ = competitor.await;
    let mut context =
        result.expect("A recovers before deadline after B loses the actual Redis RPM race");
    assert_eq!(context.id, 1);
    assert!(
        store.scheduler_test_rate_limited_outcomes() > 0,
        "actual Redis atomic RateLimited rejection required, not a local hint"
    );
    context.release_in_flight();
    store.set_scheduler_state_delay_millis(0);
    store.set_scheduler_queue_test_delays(0, 0);
    assert_remote_queue_drained(&manager, &store).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn clock_v8_remaining_budget_sample_cannot_restart_after_entry_lock_delay() {
    let manager = manager_with_cooldown(StdDuration::from_millis(150), 2);
    let sampled = Instant::now();
    let guard = manager.entries.lock();
    let child = manager.clone();
    let remaining = sampled + StdDuration::from_millis(80);
    let waiting = tokio::spawn(async move {
        child
            .acquire_context_for_dispatch_with_version_and_cooldown_budget(
                None,
                None,
                &HashSet::new(),
                AcquireMode::WaitForCapacity,
                DispatchAdmission::New,
                1,
                None,
                None,
                Some(remaining),
                None,
            )
            .await
    });
    std::thread::sleep(StdDuration::from_millis(100));
    drop(guard);
    let result = waiting.await.unwrap();
    assert!(
        result.is_err(),
        "sampled request deadline must not restart after total_count lock contention: {}ms",
        sampled.elapsed().as_millis()
    );
    assert_eq!(manager.snapshot().entries[0].scheduler_selection_count, 0);
}

#[tokio::test]
async fn clock_v8_cache_publication_delay_cannot_extend_natural_cooldown() {
    let manager = manager_with_cooldown(StdDuration::from_millis(80), 2);
    let mut context = manager
        .acquire_context_for_session_with_mode(
            None,
            Some("isolated-clock-cache-publication-delay"),
            &HashSet::new(),
            AcquireMode::WaitForCapacityMax(StdDuration::from_millis(190)),
            1,
        )
        .await
        .expect("a recovered candidate must not remain hidden behind delayed cache publication");
    context.release_in_flight();
    assert_eq!(manager.snapshot().queued_requests, 0);
}

#[tokio::test]
async fn clock_v8_atomic_reply_delay_cannot_postpone_natural_protection_expiry() {
    let store = test_redis_store()
        .await
        .expect("isolated test Redis required");
    let manager = redis_manager(store.clone(), 1);
    store.set_scheduler_state_delay_millis(1000);
    store.set_scheduler_test_fence_reply_delay(140);
    let mut connection = isolated_redis_connection().await;
    let _: Vec<i64> = redis::cmd("EVAL")
        .arg(r#"local t=redis.call('TIME');local now=tonumber(t[1])*1000+math.floor(tonumber(t[2])/1000);redis.call('SET',KEYS[1],cjson.encode({until_ms=now+200,reason='content_refusal'}),'PX',200);return {now,200}"#)
        .arg(1).arg(store.key("scheduler:cooldown:1")).query_async(&mut connection).await.unwrap();
    {
        let mut entries = manager.entries.lock();
        entries[0].cooldown_until = Some(Instant::now() + StdDuration::from_millis(30));
        entries[0].cooldown_reason = Some("content_refusal".into());
    }
    let original_shared_until = manager.entries.lock()[0].cooldown_until;
    let mut context = manager
        .acquire_context_for_session_with_mode(
            None,
            None,
            &HashSet::new(),
            AcquireMode::WaitForCapacityMax(StdDuration::from_millis(500)),
            1,
        )
        .await
        .expect("actual known Redis cooldown expires at200ms despite140ms reply delay");
    assert_eq!(
        manager.entries.lock()[0].cooldown_until,
        original_shared_until,
        "atomic fence rejection must not change shared cooldown hints"
    );
    assert!(store.scheduler_test_cooldown_fence_outcomes() > 0);
    context.release_in_flight();
    store.set_scheduler_test_fence_reply_delay(0);
    store.set_scheduler_state_delay_millis(0);
    assert_remote_queue_drained(&manager, &store).await;
}

#[tokio::test]
async fn clock_v8_short_expired_global_and_model_replies_use_private_poll_floor_without_shared_mutation()
 {
    use sha2::Digest;
    for model_scope in [false, true] {
        let store = test_redis_store()
            .await
            .expect("isolated test Redis required");
        let manager = redis_manager(store.clone(), 1);
        store.set_scheduler_state_delay_millis(1000);
        store.set_scheduler_test_fence_reply_delay(150);
        let model = "claude-sonnet-4.5";
        let key = if model_scope {
            let hash = format!(
                "{:x}",
                sha2::Sha256::digest(
                    crate::model::model_identity::canonical_model_id(model).as_bytes()
                )
            );
            format!("scheduler:cooldown:1:model:{hash}")
        } else {
            "scheduler:cooldown:1".into()
        };
        let before_global = manager.entries.lock()[0].cooldown_until;
        let before_model = manager.entries.lock()[0].model_cooldowns.clone();
        let mut connection = isolated_redis_connection().await;
        for _ in 0..3 {
            let _: Vec<i64> = redis::cmd("EVAL")
                .arg(r#"local t=redis.call('TIME');local now=tonumber(t[1])*1000+math.floor(tonumber(t[2])/1000);redis.call('SET',KEYS[1],cjson.encode({until_ms=now+100,reason='content_refusal'}),'PX',100);return {now,100}"#)
                .arg(1).arg(store.key(&key)).query_async(&mut connection).await.unwrap();
            let prepared = manager.prepare_in_flight_slot(1, 1).unwrap();
            let error = match manager
                .confirm_prepared_in_flight_slot_with_cooldown_fence(prepared, Some(Some(model)))
                .await
            {
                Err(error) => error,
                Ok(_) => {
                    panic!("actual atomic fence rejects before its intentionally delayed reply")
                }
            };
            let not_before = error.downcast_ref::<CooldownFenceRejected>().unwrap().0;
            assert!(
                not_before > Instant::now(),
                "short stale replies retain a positive bounded private polling floor"
            );
            assert!(not_before <= Instant::now() + StdDuration::from_millis(120));
            tokio::time::sleep(not_before.saturating_duration_since(Instant::now())).await;
            assert_eq!(manager.snapshot().global_in_flight_requests, 0);
        }
        assert_eq!(store.scheduler_test_cooldown_fence_outcomes(), 3);
        assert_eq!(manager.entries.lock()[0].cooldown_until, before_global);
        assert_eq!(
            manager.entries.lock()[0].model_cooldowns.len(),
            before_model.len()
        );
        assert_eq!(manager.snapshot().entries[0].scheduler_selection_count, 0);
        store.set_scheduler_test_fence_reply_delay(0);
        store.set_scheduler_state_delay_millis(0);
        assert_remote_queue_drained(&manager, &store).await;
    }
}

#[tokio::test]
async fn clock_v8_existing_long_shared_protection_is_never_bypassed_by_private_recheck() {
    let store = test_redis_store()
        .await
        .expect("isolated test Redis required");
    let manager = redis_manager(store.clone(), 1);
    store.set_scheduler_state_delay_millis(1000);
    let until = Instant::now() + StdDuration::from_secs(2);
    {
        let mut entries = manager.entries.lock();
        entries[0].cooldown_until = Some(until);
        entries[0].cooldown_reason = Some("content_refusal".into());
    }
    let error = manager
        .acquire_context_for_session_with_mode(
            None,
            None,
            &HashSet::new(),
            AcquireMode::WaitForCapacityMax(StdDuration::from_millis(80)),
            1,
        )
        .await
        .err()
        .unwrap();
    assert_eq!(
        error.downcast_ref::<LocalSchedulerError>().unwrap().kind(),
        LocalSchedulerErrorKind::QueueTimeout
    );
    assert_eq!(manager.entries.lock()[0].cooldown_until, Some(until));
    assert_eq!(store.scheduler_test_cooldown_fence_outcomes(), 0);
    assert_eq!(manager.snapshot().entries[0].scheduler_selection_count, 0);
    assert_remote_queue_drained(&manager, &store).await;
}

#[tokio::test]
async fn clock_mixed_after_cooldown_does_not_consume_delayed_capacity_cache() {
    let mut config = Config::default();
    config.credential_max_concurrent_requests = 1;
    config.credential_dispatch_max_wait_secs = 1;
    config.dispatch_max_queued_requests = 2;
    let manager = Arc::new(
        MultiTokenManager::new(
            config,
            vec![
                api_key_credential("mixed-clock-a"),
                api_key_credential("mixed-clock-b"),
            ],
            None,
            None,
            false,
        )
        .unwrap(),
    );
    let mut busy = manager
        .acquire_context_for_session_with_mode(
            None,
            None,
            &HashSet::from([1]),
            AcquireMode::WaitForCapacity,
            1,
        )
        .await
        .unwrap();
    assert_eq!(busy.id, 2);
    {
        let mut entries = manager.entries.lock();
        for entry in entries.iter_mut() {
            entry.cooldown_until = Some(Instant::now() + StdDuration::from_millis(40));
            entry.cooldown_reason = Some("content_refusal".into());
        }
    }
    let child = manager.clone();
    let waiting = tokio::spawn(async move {
        child
            .acquire_context_for_session_with_mode(
                None,
                Some("isolated-clock-cache-publication-delay-mixed"),
                &HashSet::new(),
                AcquireMode::WaitForCapacityMax(StdDuration::from_millis(210)),
                1,
            )
            .await
    });
    wait_until_queued(&manager).await;
    {
        let mut entries = manager.entries.lock();
        entries[0].cooldown_until = Some(Instant::now() + StdDuration::from_millis(100));
    }
    let mut context=waiting.await.unwrap().expect("after first cold wait, A's natural recovery must not be hidden by a delayed mixed capacity cache");
    assert_eq!(context.id, 1);
    context.release_in_flight();
    busy.release_in_flight();
    assert_eq!(manager.snapshot().global_in_flight_requests, 0);
    assert_eq!(manager.snapshot().queued_requests, 0);
}

#[tokio::test]
async fn clock_v9_all_fenced_scan_delay_cannot_shift_private_absolute_recheck() {
    let store = test_redis_store()
        .await
        .expect("isolated test Redis required");
    let manager = redis_manager(store.clone(), 1);
    store.set_scheduler_state_delay_millis(1000);
    let mut connection = isolated_redis_connection().await;
    let _:Vec<i64>=redis::cmd("EVAL")
        .arg(r#"local t=redis.call('TIME');local now=tonumber(t[1])*1000+math.floor(tonumber(t[2])/1000);redis.call('SET',KEYS[1],cjson.encode({until_ms=now+200,reason='content_refusal'}),'PX',200);return {now,200}"#)
        .arg(1).arg(store.key("scheduler:cooldown:1")).query_async(&mut connection).await.unwrap();
    {
        let mut entries = manager.entries.lock();
        entries[0].cooldown_until = Some(Instant::now() + StdDuration::from_millis(30));
        entries[0].cooldown_reason = Some("content_refusal".into());
    }
    let mut context = manager
        .acquire_context_for_session_with_mode(
            None,
            Some("isolated-clock-fence-scan-delay"),
            &HashSet::new(),
            AcquireMode::WaitForCapacityMax(StdDuration::from_millis(290)),
            1,
        )
        .await
        .expect("candidate's fixed200ms atomic recheck must not shift by120ms scan delay");
    assert!(store.scheduler_test_cooldown_fence_outcomes() > 0);
    assert_eq!(context.id, 1);
    context.release_in_flight();
    store.set_scheduler_state_delay_millis(0);
    assert_remote_queue_drained(&manager, &store).await;
}

#[tokio::test]
async fn redis_grace_does_not_truncate_a_healthy_first_dispatch_cooldown() {
    let manager = manager_with_cooldown(StdDuration::from_millis(650), 2);
    let mut config = (**manager.config.read()).clone();
    config.credential_dispatch_max_wait_secs = 30;
    *manager.config.write() = Arc::new(config);
    let started = Instant::now();
    let protected_until = manager.entries.lock()[0].cooldown_until.unwrap();
    let deadline = started + StdDuration::from_secs(30);
    let mode = AcquireMode::WaitForCapacityRedisDegradedMax(StdDuration::from_millis(250))
        .with_remaining_wait(deadline.saturating_duration_since(Instant::now()));
    let result = tokio::time::timeout(
        StdDuration::from_secs(3),
        manager.acquire_context_for_dispatch_with_version_and_cooldown_budget(
            None,
            None,
            &HashSet::new(),
            mode,
            DispatchAdmission::New,
            1,
            None,
            None,
            Some(deadline),
            None,
        ),
    )
    .await
    .expect("first dispatch did not wake after cooldown");
    let mut context = result.expect("Redis grace cannot cap ordinary local cooldown");
    assert!(Instant::now() >= protected_until);
    assert_eq!(context.id, 1);
    assert_eq!(manager.snapshot().queued_requests, 0);
    context.release_in_flight();
    assert_eq!(manager.snapshot().global_in_flight_requests, 0);
}

#[tokio::test]
async fn redis_grace_respects_an_earlier_absolute_cooldown_deadline() {
    let manager = manager_with_cooldown(StdDuration::from_millis(650), 2);
    let started = Instant::now();
    let deadline = started + StdDuration::from_millis(80);
    let mode = AcquireMode::WaitForCapacityRedisDegradedMax(StdDuration::from_millis(250))
        .with_remaining_wait(StdDuration::from_secs(1));
    let error = manager
        .acquire_context_for_dispatch_with_version_and_cooldown_budget(
            None,
            None,
            &HashSet::new(),
            mode,
            DispatchAdmission::New,
            1,
            None,
            None,
            Some(deadline),
            None,
        )
        .await
        .err()
        .expect("cooldown outlives the absolute request deadline");
    assert_eq!(
        error.downcast_ref::<LocalSchedulerError>().unwrap().kind(),
        LocalSchedulerErrorKind::QueueTimeout
    );
    assert!(Instant::now() >= deadline);
    let message = error.to_string();
    assert!(message.contains("waited_ms="), "{message}");
    let max_wait_ms = message
        .split_once("max_wait_ms=")
        .and_then(|(_, fields)| fields.split_once(','))
        .and_then(|(value, _)| value.parse::<u64>().ok())
        .expect("log the actual cooldown budget in milliseconds");
    assert!(max_wait_ms <= 80, "{message}");
    assert_eq!(manager.snapshot().queued_requests, 0);
    assert_eq!(manager.snapshot().global_in_flight_requests, 0);
}

#[tokio::test]
async fn redis_grace_does_not_truncate_a_healthy_remote_cooldown() {
    let Some(store) = test_redis_store().await else {
        return;
    };
    let manager = redis_manager(store.clone(), 1);
    store
        .set_scheduler_cooldown(1, StdDuration::from_secs(1), Some("api_rate_limit".into()))
        .await
        .unwrap();
    sync_isolated_remote_fixture(&manager, &store, &[1]).await;
    let mode = AcquireMode::WaitForCapacityRedisDegradedMax(StdDuration::from_millis(250))
        .with_remaining_wait(StdDuration::from_secs(3));
    let mut context = manager
        .acquire_context_for_session_with_mode(None, None, &HashSet::new(), mode, 1)
        .await
        .expect("healthy coordination should wait for the Redis cooldown to expire");
    assert_eq!(context.id, 1);
    assert!(store.get_scheduler_cooldown(1).await.unwrap().is_none());
    context.release_in_flight();
    assert_remote_queue_drained(&manager, &store).await;
}
