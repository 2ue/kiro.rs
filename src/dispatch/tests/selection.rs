use super::*;

/// For tests that hold `accounts` locked and then expect the refresh to succeed.
/// The authoritative PG query and caller wait get a long bound, so how long the test takes to
/// release the lock on a busy runner cannot turn the refresh into a timeout. Tests that assert
/// the timeout itself keep the production bounds via `test_account_manager`.
const LOCK_HOLDING_TEST_SNAPSHOT_TIMEOUT: Duration = Duration::from_secs(60);

async fn test_account_manager_without_snapshot_timeouts()
-> Option<(DispatchManager, Arc<PostgresStore>)> {
    let (manager, postgres) = test_account_manager().await?;
    Some((
        manager.with_authoritative_pool_snapshot_timeouts(
            LOCK_HOLDING_TEST_SNAPSHOT_TIMEOUT,
            LOCK_HOLDING_TEST_SNAPSHOT_TIMEOUT,
        ),
        postgres,
    ))
}

#[derive(Clone, Default)]
struct AuxiliaryFallbackFakeHits {
    refresh: Arc<AtomicU64>,
    profile: Arc<AtomicU64>,
    local_inference: Arc<AtomicU64>,
    external_inference: Arc<AtomicU64>,
}

struct AuxiliaryFallbackFakeServer {
    base_url: String,
    hits: AuxiliaryFallbackFakeHits,
    task: tokio::task::JoinHandle<()>,
}

impl AuxiliaryFallbackFakeServer {
    async fn start() -> Self {
        async fn refresh(
            axum::extract::State(hits): axum::extract::State<AuxiliaryFallbackFakeHits>,
        ) -> impl axum::response::IntoResponse {
            hits.refresh.fetch_add(1, Ordering::Relaxed);
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                axum::Json(serde_json::json!({"error": "server_error"})),
            )
        }

        async fn profile(
            axum::extract::State(hits): axum::extract::State<AuxiliaryFallbackFakeHits>,
        ) -> impl axum::response::IntoResponse {
            hits.profile.fetch_add(1, Ordering::Relaxed);
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                axum::Json(serde_json::json!({"message": "controlled profile failure"})),
            )
        }

        async fn local_inference(
            axum::extract::State(hits): axum::extract::State<AuxiliaryFallbackFakeHits>,
        ) -> impl axum::response::IntoResponse {
            hits.local_inference.fetch_add(1, Ordering::Relaxed);
            (
                StatusCode::BAD_REQUEST,
                axum::Json(serde_json::json!({"message": "controlled local rejection"})),
            )
        }

        async fn external_inference(
            axum::extract::State(hits): axum::extract::State<AuxiliaryFallbackFakeHits>,
        ) -> impl axum::response::IntoResponse {
            hits.external_inference.fetch_add(1, Ordering::Relaxed);
            axum::Json(serde_json::json!({
                "id": "msg_external_auxiliary",
                "type": "message",
                "role": "assistant",
                "model": "claude-sonnet-4-6",
                "content": [{"type": "text", "text": "external-ok"}],
                "stop_reason": "end_turn",
                "usage": {"input_tokens": 7, "output_tokens": 1}
            }))
        }

        let hits = AuxiliaryFallbackFakeHits::default();
        let app = axum::Router::new()
            .route("/token", axum::routing::post(refresh))
            .route("/ListAvailableProfiles", axum::routing::post(profile))
            .route(
                "/generateAssistantResponse",
                axum::routing::post(local_inference),
            )
            .route(
                "/claude/cc/v1/messages",
                axum::routing::post(external_inference),
            )
            .route("/v1/messages", axum::routing::post(external_inference))
            .with_state(hits.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind auxiliary fallback fake server");
        let address = listener.local_addr().expect("auxiliary fallback address");
        let task = tokio::spawn(async move {
            axum::serve(listener, app)
                .await
                .expect("serve auxiliary fallback fake server");
        });
        Self {
            base_url: format!("http://{address}"),
            hits,
            task,
        }
    }

    fn snapshot(&self) -> (u64, u64, u64, u64) {
        (
            self.hits.refresh.load(Ordering::Acquire),
            self.hits.profile.load(Ordering::Acquire),
            self.hits.local_inference.load(Ordering::Acquire),
            self.hits.external_inference.load(Ordering::Acquire),
        )
    }
}

impl Drop for AuxiliaryFallbackFakeServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn lock_account_table(
    postgres: &PostgresStore,
) -> sqlx::pool::PoolConnection<sqlx::Postgres> {
    let mut connection = postgres.pool().acquire().await.unwrap();
    sqlx::query("BEGIN")
        .execute(&mut *connection)
        .await
        .unwrap();
    sqlx::query("LOCK TABLE accounts IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *connection)
        .await
        .unwrap();
    connection
}

async fn unlock_account_table(mut connection: sqlx::pool::PoolConnection<sqlx::Postgres>) {
    sqlx::query("ROLLBACK")
        .execute(&mut *connection)
        .await
        .unwrap();
}

async fn restore_dispatch_pool_configuration(
    postgres: &PostgresStore,
    pool_id: u64,
    base_url: &str,
    api_key: &str,
    supported_model: &str,
) {
    sqlx::query(
        r#"
        UPDATE accounts
        SET base_url = $2,
            api_key = $3,
            auth_type = 'bearer',
            max_concurrent_requests = 1,
            usage_projection_mode = 'pass_through',
            stream_response_mode = NULL,


            auto_disable_policy = 'inherit',
            model_mapping_mode = 'passthrough_mapping',
            model_mapping_require_match = false,
            model_mapping_rules = '[]'::jsonb,
            supported_models = $4,
            revision = revision + 1,
            updated_at = now()
        WHERE id = $1
        "#,
    )
    .bind(pool_id as i64)
    .bind(base_url)
    .bind(api_key)
    .bind(json!([supported_model]))
    .execute(postgres.pool())
    .await
    .unwrap();
}

async fn corrupt_dispatch_pool_configuration(postgres: &PostgresStore, pool_id: u64, case: &str) {
    let query = match case {
        "base_url" => {
            "UPDATE accounts SET base_url = 'ftp://invalid.example', revision = revision + 1 WHERE id = $1"
        }
        "base_url_without_host" => {
            "UPDATE accounts SET base_url = 'http://', revision = revision + 1 WHERE id = $1"
        }
        "api_key" => "UPDATE accounts SET api_key = '', revision = revision + 1 WHERE id = $1",
        "auth_type" => {
            "UPDATE accounts SET auth_type = 'corrupt', revision = revision + 1 WHERE id = $1"
        }
        "max_concurrent_requests" => {
            "UPDATE accounts SET max_concurrent_requests = 0, revision = revision + 1 WHERE id = $1"
        }
        "usage_projection_mode" => {
            "UPDATE accounts SET usage_projection_mode = 'corrupt', revision = revision + 1 WHERE id = $1"
        }
        "stream_response_mode" => {
            "UPDATE accounts SET stream_response_mode = 'corrupt', revision = revision + 1 WHERE id = $1"
        }
        "auto_disable_policy" => {
            "UPDATE accounts SET auto_disable_policy = 'corrupt', revision = revision + 1 WHERE id = $1"
        }
        "model_mapping_mode" => {
            "UPDATE accounts SET model_mapping_mode = 'corrupt', revision = revision + 1 WHERE id = $1"
        }
        "model_mapping_rules" => {
            "UPDATE accounts SET model_mapping_rules = '{\"invalid\":true}'::jsonb, revision = revision + 1 WHERE id = $1"
        }
        "model_mapping_rules_blank" => {
            "UPDATE accounts SET model_mapping_rules = '[{\"enabled\":true,\"source\":\"\",\"target\":\"\"}]'::jsonb, revision = revision + 1 WHERE id = $1"
        }
        "supported_models" => {
            "UPDATE accounts SET supported_models = '{\"invalid\":true}'::jsonb, revision = revision + 1 WHERE id = $1"
        }
        "supported_models_blank" => {
            "UPDATE accounts SET supported_models = '[\"\"]'::jsonb, revision = revision + 1 WHERE id = $1"
        }
        _ => panic!("unknown corrupt dispatch pool case: {case}"),
    };
    sqlx::query(query)
        .bind(pool_id as i64)
        .execute(postgres.pool())
        .await
        .unwrap();
}

async fn wait_for_static_pool_background_idle(manager: &DispatchManager, wait_for: Duration) {
    timeout(wait_for, async {
        loop {
            if manager.static_pool_snapshot_background_in_flight_for_test() == 0 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("static pool background refresh must become idle");
}

async fn wait_for_static_pool_pg_loads(
    manager: &DispatchManager,
    expected: u64,
    wait_for: Duration,
) {
    timeout(wait_for, async {
        loop {
            if manager.static_pool_snapshot_pg_loads_for_test() >= expected {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("static pool PostgreSQL load counter must reach expected value");
}

/// 按旧算法（每次调用都重新展开列表）实现的参照，用来证明缓存版结果完全一致。
fn uncached_supported_models_match(supported: &[String], candidates: Option<&[String]>) -> bool {
    if supported.is_empty() {
        return true;
    }
    let Some(candidates) = candidates else {
        return false;
    };
    let expanded = normalize_account_allowlist_models(supported.iter().map(String::as_str));
    candidates
        .iter()
        .any(|candidate| expanded.iter().any(|model| model == candidate))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_authoritative_refresh_survives_leader_cancellation_for_five_rounds() {
    let Some((manager, postgres)) = test_account_manager_without_snapshot_timeouts().await else {
        return;
    };
    let pool = postgres
        .create_account(create_pool_request("authoritative-cancel-safe", 1, true))
        .await
        .unwrap();

    for round in 1..=5 {
        manager.invalidate_static_pool_snapshot();
        let blocker = lock_account_table(&postgres).await;
        let loads_before = manager.authoritative_pool_snapshot_pg_loads_for_test();
        let caller_manager = manager.clone();
        let caller =
            tokio::spawn(async move { caller_manager.load_authoritative_pool_snapshot().await });
        // The manager's own query and wait bounds are raised (see the helper), so the time this
        // test needs to cancel the caller and release the lock cannot time the refresh out.
        timeout(Duration::from_secs(5), async {
            loop {
                if manager.authoritative_pool_snapshot_pg_loads_for_test() > loads_before {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("round {round}: manager-owned PG refresh did not start"));
        caller.abort();
        assert!(caller.await.unwrap_err().is_cancelled(), "round {round}");
        unlock_account_table(blocker).await;

        let snapshot = timeout(
            Duration::from_secs(5),
            manager.load_authoritative_pool_snapshot(),
        )
        .await
        .unwrap_or_else(|_| panic!("round {round}: surviving refresh did not publish"))
        .expect("manager-owned refresh must survive caller cancellation");
        assert!(snapshot.iter().any(|candidate| candidate.id == pool.id));
        assert_eq!(
            manager.authoritative_pool_snapshot_pg_loads_for_test(),
            loads_before + 1,
            "round {round}: cancellation must not start a replacement PG query"
        );
    }

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn account_authoritative_pg_timeout_c128_is_one_query_and_recovers_for_three_rounds() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let pool = postgres
        .create_account(create_pool_request("authoritative-timeout-wave", 1, true))
        .await
        .unwrap();

    for round in 1..=3 {
        manager.invalidate_static_pool_snapshot();
        let blocker = lock_account_table(&postgres).await;
        let loads_before = manager.authoritative_pool_snapshot_pg_loads_for_test();
        let saturated_before = manager.selection_saturated.load(Ordering::Acquire);
        let first_wave = timeout(
            Duration::from_secs(3),
            futures::future::join_all((0..128).map(|_| manager.load_authoritative_pool_snapshot())),
        )
        .await
        .unwrap_or_else(|_| panic!("round {round}: first timeout wave exceeded hard deadline"));
        assert!(first_wave.iter().all(|result| {
            result
                .as_ref()
                .is_err_and(|error| error.kind == AccountSelectionFailureKind::PostgresTimeout)
        }));
        assert_eq!(
            manager.authoritative_pool_snapshot_pg_loads_for_test(),
            loads_before + 1,
            "round {round}: c128 timeout wave must issue one PG list"
        );
        assert_eq!(
            manager.selection_saturated.load(Ordering::Acquire),
            saturated_before,
            "round {round}: singleflight must not shed callers at the 32-query admission cap"
        );

        let negative_wave =
            futures::future::join_all((0..128).map(|_| manager.load_authoritative_pool_snapshot()))
                .await;
        assert!(negative_wave.iter().all(Result::is_err));
        assert_eq!(
            manager.authoritative_pool_snapshot_pg_loads_for_test(),
            loads_before + 1,
            "round {round}: failure cache must suppress immediate retry fanout"
        );
        unlock_account_table(blocker).await;

        tokio::time::sleep(Duration::from_millis(300)).await;
        let recovered = timeout(
            Duration::from_secs(1),
            futures::future::join_all((0..128).map(|_| manager.load_authoritative_pool_snapshot())),
        )
        .await
        .unwrap_or_else(|_| panic!("round {round}: recovery wave timed out"));
        assert!(recovered.iter().all(|result| {
            result
                .as_ref()
                .is_ok_and(|pools| pools.iter().any(|candidate| candidate.id == pool.id))
        }));
        assert_eq!(
            manager.authoritative_pool_snapshot_pg_loads_for_test(),
            loads_before + 2,
            "round {round}: recovery c128 must issue exactly one new PG list"
        );
    }

    postgres.drop_test_schema().await.unwrap();
}

/// Deterministic version of the CI failure of
/// `account_authoritative_refresh_survives_leader_cancellation_for_five_rounds` ("round 4:
/// manager-owned PG refresh did not start"). The previous refresh has published and woken its
/// waiters but its task has not returned yet, which a busy runtime can stretch out. A caller
/// that arrives after the snapshot was invalidated must still start a new refresh at once. When
/// the refresh woke waiters before releasing its lock, that caller found the lock taken and
/// waited for a notification that had already been sent, until its wait timeout.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_authoritative_refresh_starts_while_previous_refresh_task_finishes() {
    let Some((manager, postgres)) = test_account_manager_without_snapshot_timeouts().await else {
        return;
    };
    let pool = postgres
        .create_account(create_pool_request("authoritative-lock-handoff", 1, true))
        .await
        .unwrap();

    for round in 1..=5 {
        // One completed refresh, held at the end of its task.
        manager.invalidate_static_pool_snapshot();
        let gate = TestDispatchAfterPrepareGate::new();
        manager.set_authoritative_refresh_end_gate(gate.clone());
        let warm = manager.clone();
        let warm = tokio::spawn(async move { warm.load_authoritative_pool_snapshot().await });
        timeout(Duration::from_secs(10), gate.prepared.wait())
            .await
            .unwrap_or_else(|_| panic!("round {round}: first refresh never reached the gate"));
        timeout(Duration::from_secs(5), warm)
            .await
            .unwrap_or_else(|_| panic!("round {round}: first caller was not woken"))
            .unwrap()
            .expect("first refresh publishes");

        // The snapshot is invalidated and a new caller arrives while that task is still held.
        manager.invalidate_static_pool_snapshot();
        let loads_before = manager.authoritative_pool_snapshot_pg_loads_for_test();
        let caller_manager = manager.clone();
        let caller =
            tokio::spawn(async move { caller_manager.load_authoritative_pool_snapshot().await });
        // Give the caller time to look for the refresh lock before the held task returns. If it
        // is scheduled later, it finds the lock free either way and the round still passes.
        tokio::time::sleep(Duration::from_millis(200)).await;
        timeout(Duration::from_secs(10), gate.resume.wait())
            .await
            .unwrap_or_else(|_| panic!("round {round}: gate release timed out"));

        let snapshot = timeout(Duration::from_secs(5), caller)
            .await
            .unwrap_or_else(|_| {
                panic!("round {round}: caller waited for a refresh that never started")
            })
            .unwrap()
            .expect("caller gets the refreshed snapshot");
        assert!(snapshot.iter().any(|candidate| candidate.id == pool.id));
        assert_eq!(
            manager.authoritative_pool_snapshot_pg_loads_for_test(),
            loads_before + 1,
            "round {round}: the new caller must start exactly one refresh"
        );
    }

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_authoritative_selection_pg_lock_is_typed_bounded_and_recovers() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let config = AccountsConfig {
        enabled: true,
        ..AccountsConfig::default()
    };
    let pool = postgres
        .create_account(create_pool_request("selection-pg-timeout", 1, true))
        .await
        .unwrap();
    let route = test_route("claude-sonnet-4-6");
    let blocker = lock_account_table(&postgres).await;
    manager.redis.reset_account_hot_path_round_trips();
    let started = Instant::now();
    let blocked = manager
        .select_pool_for_route(&HashSet::new(), &config, &route)
        .await;
    let elapsed = started.elapsed();
    assert!(blocked.selected_pool.is_none());
    assert!(blocked.availability.coordinator_unavailable);
    assert_eq!(
        blocked.availability.coordinator_unavailable_kind,
        Some(PoolCoordinatorUnavailableKind::PostgresTimeout)
    );
    assert_eq!(
        blocked.availability.wait_reason,
        Some(PoolCapacityWaitReason::CoordinatorUnavailable)
    );
    assert!(
        elapsed >= Duration::from_millis(1_800),
        "elapsed={elapsed:?}"
    );
    assert!(
        elapsed < Duration::from_millis(3_000),
        "elapsed={elapsed:?}"
    );
    assert_eq!(
        manager.redis.account_hot_path_round_trips(),
        0,
        "PG selection timeout must fail before Redis selection/acquire"
    );

    unlock_account_table(blocker).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let recovered = manager
        .select_pool_for_route(&HashSet::new(), &config, &route)
        .await;
    let selected = recovered
        .selected_pool
        .expect("authoritative selection must recover after the PG lock is released");
    assert_eq!(selected.id, pool.id);
    let cold_bootstrap_rtts = manager.redis.account_hot_path_round_trips();
    assert!(
        (1..=5).contains(&cold_bootstrap_rtts),
        "the first successful selection after a coordinator-cold PG timeout may bootstrap Redis coordination, but must stay bounded; rtts={cold_bootstrap_rtts}"
    );

    manager.redis.reset_account_hot_path_round_trips();
    *manager.selection_runtime_snapshot.lock() = None;
    let warm = manager
        .select_pool_for_route(&HashSet::new(), &config, &route)
        .await;
    let warm_selected = warm
        .selected_pool
        .expect("warm authoritative selection must keep working after bootstrap");
    assert_eq!(warm_selected.id, pool.id);
    assert_eq!(
        manager.redis.account_hot_path_round_trips(),
        1,
        "warm authoritative selection must use one batched Redis runtime snapshot RTT"
    );
    let lease = match manager
        .acquire_pool_for_route(&warm_selected, &config, &route)
        .await
    {
        PoolAcquireResult::Acquired(lease) => lease,
        PoolAcquireResult::Unavailable(unavailable) => {
            panic!("atomic lease must recover: {}", unavailable.detail)
        }
    };
    assert_eq!(
        manager.redis.account_hot_path_round_trips(),
        2,
        "warm authoritative selection plus atomic acquire must use two Redis RTTs"
    );
    drop(lease);
    let drained = manager.drain_release_intents(Duration::from_secs(5)).await;
    assert!(drained.drained);
    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn account_authoritative_snapshot_singleflights_c32_c128_for_five_rounds() {
    let Some((manager, postgres)) = test_account_manager_without_snapshot_timeouts().await else {
        return;
    };
    let pool = postgres
        .create_account(create_pool_request("authoritative-singleflight", 1, true))
        .await
        .unwrap();

    for concurrency in [32usize, 128] {
        for round in 1..=5 {
            manager.invalidate_static_pool_snapshot();
            let blocker = lock_account_table(&postgres).await;
            let loads_before = manager.authoritative_pool_snapshot_pg_loads_for_test();
            let wave_manager = manager.clone();
            let wave = tokio::spawn(async move {
                futures::future::join_all(
                    (0..concurrency).map(|_| wave_manager.load_authoritative_pool_snapshot()),
                )
                .await
            });
            timeout(Duration::from_secs(10), async {
                loop {
                    if manager.authoritative_pool_snapshot_pg_loads_for_test() > loads_before {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
            })
            .await
            .unwrap_or_else(|_| {
                panic!("round {round}, c{concurrency}: authoritative PG query did not start")
            });
            tokio::time::sleep(Duration::from_millis(25)).await;
            assert_eq!(
                manager.authoritative_pool_snapshot_pg_loads_for_test(),
                loads_before + 1,
                "round {round}, c{concurrency}: one cold generation must issue one PG query"
            );
            unlock_account_table(blocker).await;
            let results = timeout(Duration::from_secs(10), wave)
                .await
                .unwrap_or_else(|_| panic!("round {round}, c{concurrency}: wave timed out"))
                .unwrap();
            assert_eq!(results.len(), concurrency);
            assert!(results.iter().all(|result| {
                result
                    .as_ref()
                    .is_ok_and(|pools| pools.iter().any(|candidate| candidate.id == pool.id))
            }));
            assert_eq!(
                manager.authoritative_pool_snapshot_pg_loads_for_test(),
                loads_before + 1,
                "round {round}, c{concurrency}: waiters must reuse the same completed wave"
            );
        }
    }

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn account_cached_immediate_availability_is_no_wait_under_pg_lock_for_five_rounds() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let config = AccountsConfig {
        enabled: true,
        global_max_concurrent_requests: 0,
        ..AccountsConfig::default()
    };

    postgres
        .create_account(create_pool_request("external-cached-no-wait", 1, true))
        .await
        .unwrap();

    for round in 1..=5 {
        manager.invalidate_static_pool_snapshot();
        let blocker = lock_account_table(&postgres).await;
        let loads_before = manager.authoritative_pool_snapshot_pg_loads_for_test();
        let wave_manager = manager.clone();
        let wave_config = config.clone();
        let started = Instant::now();
        let wave = tokio::spawn(async move {
            futures::future::join_all((0..128).map(|_| {
                let manager = wave_manager.clone();
                let config = wave_config.clone();
                async move {
                    manager.has_cached_immediately_available_pool_for_model(
                        Platform::Claude,
                        &config,
                        "claude-sonnet-4",
                    )
                }
            }))
            .await
        });
        let results = timeout(Duration::from_millis(250), wave)
            .await
            .unwrap_or_else(|_| {
                panic!("round {round}: cached local gate waited for locked Postgres")
            })
            .unwrap();
        assert!(
            results.iter().all(|available| !*available),
            "round {round}: cold cached gate must preserve local semantics until a snapshot is ready"
        );
        assert!(
            started.elapsed() < Duration::from_millis(250),
            "round {round}: cached local gate must not wait for authoritative refresh"
        );
        assert!(
            manager.authoritative_pool_snapshot_pg_loads_for_test() <= loads_before + 1,
            "round {round}: c128 cached local gate may start at most one background PG refresh"
        );

        unlock_account_table(blocker).await;
        let snapshot = timeout(
            Duration::from_secs(2),
            manager.load_authoritative_pool_snapshot(),
        )
        .await
        .unwrap_or_else(|_| panic!("round {round}: background refresh did not recover"))
        .expect("authoritative snapshot should recover after table unlock");
        assert!(
            !snapshot.is_empty(),
            "round {round}: recovered authoritative snapshot should contain the pool"
        );
    }

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test]
async fn account_cached_immediate_availability_uses_cached_runtime_capacity() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let config = AccountsConfig {
        enabled: true,
        global_max_concurrent_requests: 0,
        ..AccountsConfig::default()
    };

    let pool = postgres
        .create_account(create_pool_request("external-cached-runtime", 1, true))
        .await
        .unwrap();

    assert!(
        !manager.has_cached_immediately_available_pool_for_model(
            Platform::Claude,
            &config,
            "claude-sonnet-4"
        ),
        "cold cached route gate must not synchronously read Redis/PgSQL"
    );
    assert!(
        manager
            .has_immediately_available_pool_for_model(
                Platform::Claude,
                &config,
                "claude-sonnet-4",
                Duration::from_secs(2),
            )
            .await,
        "authoritative availability should populate the runtime cache"
    );
    assert!(
        manager.has_cached_immediately_available_pool_for_model(
            Platform::Claude,
            &config,
            "claude-sonnet-4"
        ),
        "cached route gate should use the warmed authoritative/runtime snapshots"
    );

    let lease = match manager.acquire_pool(&pool, &config).await {
        PoolAcquireResult::Acquired(lease) => lease,
        PoolAcquireResult::Unavailable(unavailable) => {
            panic!("pool lease should be acquired: {}", unavailable.detail)
        }
    };
    assert!(
        !manager
            .has_immediately_available_pool_for_model(
                Platform::Claude,
                &config,
                "claude-sonnet-4",
                Duration::from_secs(2),
            )
            .await,
        "authoritative availability should observe the full account"
    );
    assert!(
        !manager.has_cached_immediately_available_pool_for_model(
            Platform::Claude,
            &config,
            "claude-sonnet-4"
        ),
        "cached route gate must not steer local traffic to a full account"
    );

    drop(lease);
    let drained = manager.drain_release_intents(Duration::from_secs(5)).await;
    assert!(drained.drained, "external release should drain");
    assert!(
        manager
            .has_immediately_available_pool_for_model(
                Platform::Claude,
                &config,
                "claude-sonnet-4",
                Duration::from_secs(2),
            )
            .await,
        "authoritative availability should recover after release"
    );
    assert!(
        manager.has_cached_immediately_available_pool_for_model(
            Platform::Claude,
            &config,
            "claude-sonnet-4"
        ),
        "cached route gate should recover after release and runtime cache refresh"
    );

    postgres.drop_test_schema().await.unwrap();
}

#[test]
fn account_candidate_selection_handles_multiple_backup_pools() {
    let config = AccountsConfig::default();
    let mut primary = test_pool("https://primary.example.test", true);
    primary.id = 11;
    primary.priority = 1;
    primary.max_concurrent_requests = 1;
    let mut secondary = test_pool("https://secondary.example.test", true);
    secondary.id = 22;
    secondary.priority = 2;
    secondary.max_concurrent_requests = 1;
    let mut tertiary = test_pool("https://tertiary.example.test", true);
    tertiary.id = 33;
    tertiary.priority = 3;
    tertiary.max_concurrent_requests = 1;

    let selected = select_account_candidate(
        vec![
            candidate(secondary.clone(), 0, 0),
            candidate(tertiary.clone(), 0, 0),
            candidate(primary.clone(), 0, 0),
        ],
        &config,
        0,
    )
    .expect("candidate should be selected");
    assert_eq!(selected.id, primary.id);

    let selected = select_account_candidate(
        vec![
            candidate(secondary.clone(), 0, 0),
            candidate(tertiary.clone(), 0, 0),
        ],
        &config,
        0,
    )
    .expect("fallback candidate should be selected when primary is excluded/full");
    assert_eq!(selected.id, secondary.id);

    primary.priority = 1;
    secondary.priority = 1;
    primary.max_concurrent_requests = 2;
    secondary.max_concurrent_requests = 4;
    let selected = select_account_candidate(
        vec![
            candidate(primary.clone(), 1, 0),
            candidate(secondary.clone(), 1, 0),
        ],
        &config,
        0,
    )
    .expect("lower same-priority load should be selected");
    assert_eq!(selected.id, secondary.id);
}

#[test]
fn account_candidate_selection_penalizes_transient_failures() {
    let config = AccountsConfig::default();
    let mut failing_primary = test_pool("https://failing-primary.example.test", true);
    failing_primary.id = 41;
    failing_primary.priority = 1;
    failing_primary.max_concurrent_requests = 4;
    let mut healthy_backup = test_pool("https://healthy-backup.example.test", true);
    healthy_backup.id = 42;
    healthy_backup.priority = 10;
    healthy_backup.max_concurrent_requests = 4;
    let selected = select_account_candidate(
        vec![
            candidate(failing_primary.clone(), 0, 1),
            candidate(healthy_backup.clone(), 0, 0),
        ],
        &config,
        0,
    )
    .expect("healthy backup should be selected once the primary accumulated a transient failure");
    assert_eq!(selected.id, healthy_backup.id);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_data_generation_invalidates_peer_without_clearing_on_policy_only_change() {
    let Some((manager_a, postgres)) = test_account_manager().await else {
        return;
    };
    let manager_b = DispatchManager::new(postgres.clone(), manager_a.redis.clone())
        .with_static_pool_snapshot_ttl(Duration::from_secs(30));
    let config = AccountsConfig {
        enabled: true,
        ..AccountsConfig::default()
    };
    let mut request = create_pool_request("cross-instance-generation", 1, true);
    request.supported_models = vec!["model-before-event".to_string()];
    let pool = postgres.create_account(request).await.unwrap();
    assert!(
        manager_b
            .has_eligible_pool_for_model(Platform::Claude, &config, "model-before-event")
            .await
    );
    let cached_generation = manager_b.static_pool_snapshot_generation_for_test();
    manager_b.invalidate_account_policy_state();
    assert_eq!(
        manager_b.static_pool_snapshot_generation_for_test(),
        cached_generation,
        "policy-only config changes must not clear static pool data"
    );

    postgres
        .set_account_supported_models(pool.id, vec!["model-after-event".to_string()])
        .await
        .unwrap();
    let distributed_generation = manager_a
        .redis
        .publish_account_data_changed("test_peer_update", Some(pool.id))
        .await
        .unwrap();
    assert!(
        manager_b.observe_account_data_event(
            &json!({ "generation": distributed_generation }).to_string()
        )
    );
    assert!(manager_b.static_pool_snapshot_generation_for_test() > cached_generation);
    assert!(
        manager_b
            .has_eligible_pool_for_model(Platform::Claude, &config, "model-after-event")
            .await
    );
    assert!(
        !manager_b
            .has_eligible_pool_for_model(Platform::Claude, &config, "model-before-event")
            .await
    );
    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn account_dispatch_fence_coalesces_only_in_flight_c32_c128_for_five_rounds() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let pool = postgres
        .create_account(create_pool_request("dispatch-fence-singleflight", 1, true))
        .await
        .unwrap();

    for concurrency in [32usize, 128] {
        for round in 1..=5 {
            let blocker = lock_account_table(&postgres).await;
            let loads_before = manager.dispatch_fence_pg_loads_for_test();
            let wave_manager = manager.clone();
            let wave_pool = pool.clone();
            let wave = tokio::spawn(async move {
                futures::future::join_all(
                    (0..concurrency).map(|_| wave_manager.validate_pool_dispatch_fence(&wave_pool)),
                )
                .await
            });
            timeout(Duration::from_millis(250), async {
                loop {
                    if manager.dispatch_fence_pg_loads_for_test() > loads_before {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
            })
            .await
            .unwrap_or_else(|_| {
                panic!("round {round}, c{concurrency}: dispatch fence query did not start")
            });
            tokio::time::sleep(Duration::from_millis(25)).await;
            assert_eq!(
                manager.dispatch_fence_pg_loads_for_test(),
                loads_before + 1,
                "round {round}, c{concurrency}: concurrent same-revision fences must singleflight"
            );
            unlock_account_table(blocker).await;
            let results = timeout(Duration::from_secs(1), wave)
                .await
                .unwrap_or_else(|_| panic!("round {round}, c{concurrency}: fence wave timed out"))
                .unwrap();
            assert!(
                results
                    .iter()
                    .all(|result| *result == PoolDispatchFenceResult::Current)
            );

            let sequential_before = manager.dispatch_fence_pg_loads_for_test();
            assert_eq!(
                manager.validate_pool_dispatch_fence(&pool).await,
                PoolDispatchFenceResult::Current
            );
            assert_eq!(
                manager.validate_pool_dispatch_fence(&pool).await,
                PoolDispatchFenceResult::Current
            );
            assert_eq!(
                manager.dispatch_fence_pg_loads_for_test(),
                sequential_before + 2,
                "round {round}, c{concurrency}: completed results must never become a TTL cache"
            );
        }
    }

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn account_dispatch_fence_pg_timeout_c128_is_one_query_and_recovers_for_three_rounds() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let pool = postgres
        .create_account(create_pool_request("dispatch-fence-timeout-wave", 1, true))
        .await
        .unwrap();

    for round in 1..=3 {
        let blocker = lock_account_table(&postgres).await;
        let loads_before = manager.dispatch_fence_pg_loads_for_test();
        let saturated_before = manager.selection_saturated.load(Ordering::Acquire);
        let first_wave = timeout(
            Duration::from_secs(1),
            futures::future::join_all(
                (0..128).map(|_| manager.validate_pool_dispatch_fence(&pool)),
            ),
        )
        .await
        .unwrap_or_else(|_| panic!("round {round}: fence timeout wave exceeded deadline"));
        assert!(first_wave.iter().all(|result| {
            matches!(
                result,
                PoolDispatchFenceResult::CoordinatorUnavailable(unavailable)
                    if unavailable.kind == AccountSelectionFailureKind::PostgresTimeout
            )
        }));
        assert_eq!(
            manager.dispatch_fence_pg_loads_for_test(),
            loads_before + 1,
            "round {round}: c128 fence timeout must issue one PG query"
        );
        assert_eq!(
            manager.selection_saturated.load(Ordering::Acquire),
            saturated_before,
            "round {round}: same-revision c128 must not hit selection admission"
        );

        let negative_wave = futures::future::join_all(
            (0..128).map(|_| manager.validate_pool_dispatch_fence(&pool)),
        )
        .await;
        assert!(negative_wave.iter().all(|result| {
            matches!(result, PoolDispatchFenceResult::CoordinatorUnavailable(_))
        }));
        assert_eq!(
            manager.dispatch_fence_pg_loads_for_test(),
            loads_before + 1,
            "round {round}: open breaker must suppress immediate fence query fanout"
        );
        unlock_account_table(blocker).await;

        tokio::time::sleep(Duration::from_millis(300)).await;
        let recovered = timeout(
            Duration::from_secs(1),
            futures::future::join_all(
                (0..128).map(|_| manager.validate_pool_dispatch_fence(&pool)),
            ),
        )
        .await
        .unwrap_or_else(|_| panic!("round {round}: fence recovery timed out"));
        assert!(
            recovered
                .iter()
                .all(|result| *result == PoolDispatchFenceResult::Current)
        );
        assert_eq!(
            manager.dispatch_fence_pg_loads_for_test(),
            loads_before + 2,
            "round {round}: recovery c128 must issue one new fence query"
        );
    }

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn account_dispatch_prepares_then_fences_before_attempt_and_http_send_for_five_rounds() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let fake = AuxiliaryFallbackFakeServer::start().await;
    let mut request = create_pool_request("prepare-before-fence", 1, true);
    request.base_url = fake.base_url.clone();
    request.max_concurrent_requests = 4;
    let mut pool = postgres.create_account(request).await.unwrap();
    let config = AccountsConfig {
        enabled: true,
        global_max_concurrent_requests: 4,
        retry_max_attempts: 1,
        ..AccountsConfig::default()
    };

    for round in 1..=5 {
        if round > 1 {
            pool = postgres
                .set_account_enabled(pool.id, true)
                .await
                .unwrap()
                .expect("pool remains present");
            manager.invalidate_static_pool_snapshot();
        }
        let gate = TestDispatchAfterPrepareGate::new();
        manager.set_dispatch_after_prepare_gate(gate.clone());
        let mut route = test_route("claude-sonnet-4-6");
        let mut budget = Arc::new(InferenceAttemptBudget::new(2));
        Arc::get_mut(&mut budget)
            .unwrap()
            .set_started_at(route.ctx.started_at().into());
        route.ctx.budget = budget.clone();
        route.ctx.request_id = format!("req_prepare_fence_{round}");
        route.ctx.error_id = format!("err_prepare_fence_{round}");
        let hits_before = fake.snapshot().3;
        let task_manager = manager.clone();
        let task_config = config.clone();
        let task = tokio::spawn(async move {
            task_manager
                .forward_with_failover_result(task_config, route)
                .await
        });

        timeout(Duration::from_secs(1), gate.prepared.wait())
            .await
            .unwrap_or_else(|_| panic!("round {round}: request preparation gate timed out"));
        let disabled = postgres
            .set_account_enabled(pool.id, false)
            .await
            .unwrap()
            .expect("pool remains present");
        assert!(disabled.revision > pool.revision, "round {round}");
        gate.resume.wait().await;
        let outcome = timeout(Duration::from_secs(2), task)
            .await
            .unwrap_or_else(|_| panic!("round {round}: fenced dispatch did not finish"))
            .unwrap();
        assert!(
            matches!(outcome, AccountForwardOutcome::FinalError(_)),
            "round {round}: changed pool must not send"
        );
        assert_eq!(
            fake.snapshot().3,
            hits_before,
            "round {round}: stale URL/key/body snapshot reached the HTTP server"
        );
        assert_eq!(
            budget.snapshot().consumed,
            0,
            "round {round}: rejected stale dispatch must not consume inference attempt budget"
        );
        assert!(
            manager
                .drain_release_intents(Duration::from_secs(5))
                .await
                .drained,
            "round {round}: rejected stale lease must release"
        );
        pool = disabled;
    }

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test]
async fn account_fallback_eligibility_bypasses_stale_empty_cache() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let config = AccountsConfig {
        enabled: true,
        ..Default::default()
    };

    let cached_empty = manager
        .pool_availability_snapshot(Platform::Claude, &HashSet::new(), &config)
        .await;
    assert_eq!(cached_empty.eligible_pools, 0);
    assert_eq!(cached_empty.available_pools, 0);

    let mut request = create_pool_request("external-after-empty-cache", 1, true);
    request.supported_models = vec!["claude-sonnet-4".to_string()];
    postgres.create_account(request).await.unwrap();

    assert!(
        manager
            .has_eligible_pool_for_model(Platform::Claude, &config, "claude-sonnet-4")
            .await,
        "fallback eligibility must observe a newly created model-limited pool without waiting for cache expiry"
    );
    assert!(
        !manager
            .has_eligible_pool_for_model(Platform::Claude, &config, "claude-opus-4")
            .await,
        "model-limited pools must not be eligible for a different model"
    );

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test]
async fn account_immediate_availability_requires_current_capacity_and_recovers() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let config = AccountsConfig {
        enabled: true,
        global_max_concurrent_requests: 0,
        ..AccountsConfig::default()
    };

    let pool = postgres
        .create_account(create_pool_request("external-immediate-capacity", 1, true))
        .await
        .unwrap();

    assert!(
        manager
            .has_immediately_available_pool_for_model(
                Platform::Claude,
                &config,
                "claude-sonnet-4",
                Duration::from_secs(2),
            )
            .await,
        "a healthy pool with an open lease slot can immediately take local fallback traffic"
    );

    let lease = match manager.acquire_pool(&pool, &config).await {
        PoolAcquireResult::Acquired(lease) => lease,
        PoolAcquireResult::Unavailable(unavailable) => {
            panic!(
                "pool lease should be acquired, got {:?}",
                unavailable.reason
            )
        }
    };
    assert!(
        !manager
            .has_immediately_available_pool_for_model(
                Platform::Claude,
                &config,
                "claude-sonnet-4",
                Duration::from_secs(2),
            )
            .await,
        "a full account must not change local credential dispatch into fail-fast fallback"
    );

    drop(lease);
    let drained = manager.drain_release_intents(Duration::from_secs(5)).await;
    assert!(drained.drained, "external release should drain");

    assert!(
        manager
            .has_immediately_available_pool_for_model(
                Platform::Claude,
                &config,
                "claude-sonnet-4",
                Duration::from_secs(2),
            )
            .await,
        "external immediate availability must recover after the external lease is released"
    );

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_local_mutations_keep_all_pools_when_own_event_is_observed() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };

    for (index, name) in ["local-one", "local-two", "local-three"].iter().enumerate() {
        let mut request = create_pool_request(name, (index + 1) as i32, true);
        request.supported_models = vec!["claude-sonnet-4".to_string()];
        let pool = postgres.create_account(request).await.unwrap();
        manager.notify_account_data_changed_with_local_pool("test_local_create", &pool);

        let generation = index as u64 + 1;
        let own_event = serde_json::json!({
            "generation": generation,
            "reason": "test_local_create",
            "poolId": pool.id,
            "origin": manager.instance_id,
        })
        .to_string();
        assert!(
            !manager.observe_account_data_event(&own_event),
            "an event emitted by this process must not invalidate the just-merged local snapshot"
        );
        let snapshot = manager.load_authoritative_pool_snapshot().await.unwrap();
        assert_eq!(
            snapshot.len(),
            index + 1,
            "local mutation {name} must retain all previously created pools"
        );
    }

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_local_mutation_after_snapshot_expiry_keeps_other_pools_dispatchable() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let config = AccountsConfig {
        enabled: true,
        ..Default::default()
    };
    let first = postgres
        .create_account(create_pool_request("expiry-first", 0, true))
        .await
        .unwrap();
    let second = postgres
        .create_account(create_pool_request("expiry-second", 5, true))
        .await
        .unwrap();
    assert_eq!(
        manager
            .load_authoritative_pool_snapshot()
            .await
            .unwrap()
            .len(),
        2
    );

    // 低流量时两份快照都会过期（stale_until 已过）；此时编辑一个账号不能把"只含该账号"的
    // 局部列表当成完整快照发布，否则另一个账号在新快照过期前无法被调度、也无法切号。
    let expired = Instant::now()
        .checked_sub(Duration::from_secs(1))
        .expect("monotonic clock has at least one second of history");
    if let Some(snapshot) = manager.authoritative_pool_snapshot.lock().as_mut() {
        snapshot.fresh_until = expired;
        snapshot.stale_until = expired;
    }
    if let Some(snapshot) = manager.static_pool_snapshot.lock().as_mut() {
        snapshot.fresh_until = expired;
        snapshot.stale_until = expired;
    }
    let edited = postgres
        .update_account(
            first.id,
            UpdateAccountRequest {
                base_url: Some("http://127.0.0.1:1".to_string()),
                ..UpdateAccountRequest::default()
            },
        )
        .await
        .unwrap()
        .expect("edited pool remains present");
    manager.notify_account_data_changed_with_local_pool("test_local_update", &edited);

    let snapshot = manager.load_authoritative_pool_snapshot().await.unwrap();
    let mut ids = snapshot.iter().map(|pool| pool.id).collect::<Vec<_>>();
    ids.sort_unstable();
    assert_eq!(
        ids,
        vec![first.id, second.id],
        "an edit after snapshot expiry must reload every pool, not publish only the edited one"
    );
    assert_eq!(
        snapshot
            .iter()
            .find(|pool| pool.id == first.id)
            .map(|pool| pool.base_url.as_str()),
        Some("http://127.0.0.1:1"),
        "the reloaded snapshot must carry the edit"
    );
    let failover = manager
        .scan_pool_availability_from_snapshot(
            Platform::Claude,
            &snapshot,
            &HashSet::from([first.id]),
            &config,
            true,
            None,
            None,
            None,
        )
        .await;
    assert_eq!(
        failover.selected_pool.map(|pool| pool.id),
        Some(second.id),
        "after the edited pool fails, the request must still fail over to the other pool"
    );

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test]
async fn account_manager_respects_disabled_switch_and_disabled_pools() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let mut config = AccountsConfig {
        enabled: false,
        ..Default::default()
    };

    let disabled = postgres
        .create_account(create_pool_request("external-disabled", 1, false))
        .await
        .unwrap();
    let enabled = postgres
        .create_account(create_pool_request("external-enabled", 2, true))
        .await
        .unwrap();

    assert!(!manager.has_available_pool(Platform::Claude, &config).await);
    let disabled_outcome = manager
        .forward_with_failover_result(config.clone(), test_route("claude-sonnet-4-5"))
        .await;
    let AccountForwardOutcome::FinalError(disabled_error) = disabled_outcome else {
        panic!("the global account switch must reject without forwarding");
    };
    assert_eq!(disabled_error.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(disabled_error.route_error_type, "account_unavailable");
    assert!(!disabled_error.retryable);
    assert!(disabled_error.attempts.is_empty());

    config.enabled = true;
    let selected = manager
        .select_pool(Platform::Claude, &HashSet::new(), &config)
        .await
        .expect("enabled account should be selected");
    assert_eq!(selected.id, enabled.id);
    assert_ne!(selected.id, disabled.id);

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test]
async fn account_manager_selects_multiple_pools_by_priority_and_capacity() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let config = AccountsConfig {
        enabled: true,
        global_max_concurrent_requests: 0,
        ..AccountsConfig::default()
    };

    let primary = postgres
        .create_account(create_pool_request("external-primary", 1, true))
        .await
        .unwrap();
    let secondary = postgres
        .create_account(create_pool_request("external-secondary", 2, true))
        .await
        .unwrap();
    let tertiary = postgres
        .create_account(create_pool_request("external-tertiary", 3, true))
        .await
        .unwrap();

    let first = manager
        .select_pool(Platform::Claude, &HashSet::new(), &config)
        .await
        .expect("primary pool should be selected first");
    assert_eq!(first.id, primary.id);

    let first_lease = match manager.acquire_pool(&primary, &config).await {
        PoolAcquireResult::Acquired(lease) => lease,
        PoolAcquireResult::Unavailable(_) => panic!("primary pool lease should be acquired"),
    };
    let second = manager
        .select_pool(Platform::Claude, &HashSet::new(), &config)
        .await
        .expect("secondary pool should be selected when primary is full");
    assert_eq!(second.id, secondary.id);

    let second_lease = match manager.acquire_pool(&secondary, &config).await {
        PoolAcquireResult::Acquired(lease) => lease,
        PoolAcquireResult::Unavailable(_) => panic!("secondary pool lease should be acquired"),
    };
    let third = manager
        .select_pool(Platform::Claude, &HashSet::new(), &config)
        .await
        .expect("tertiary pool should be selected when higher-priority pools are full");
    assert_eq!(third.id, tertiary.id);

    drop(first_lease);
    drop(second_lease);
    let mut after_release = None;
    for _ in 0..20 {
        if let Some(pool) = manager
            .select_pool(Platform::Claude, &HashSet::new(), &config)
            .await
        {
            if pool.id == primary.id {
                after_release = Some(pool);
                break;
            }
            after_release = Some(pool);
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let after_release = after_release.expect("primary should be selected again after release");
    assert_eq!(after_release.id, primary.id);

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test]
async fn account_manager_uncached_snapshot_detects_full_pool_after_available_cache() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let config = AccountsConfig {
        enabled: true,
        global_max_concurrent_requests: 0,
        ..AccountsConfig::default()
    };

    let pool = postgres
        .create_account(create_pool_request("external-stale-cache", 1, true))
        .await
        .unwrap();

    let cached_available = manager
        .pool_availability_snapshot(Platform::Claude, &HashSet::new(), &config)
        .await;
    assert_eq!(cached_available.eligible_pools, 1);
    assert_eq!(cached_available.available_pools, 1);

    let lease = match manager.acquire_pool(&pool, &config).await {
        PoolAcquireResult::Acquired(lease) => lease,
        PoolAcquireResult::Unavailable(_) => panic!("pool lease should be acquired"),
    };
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
    assert!(selection.selected_pool.is_none());
    let uncached_full = selection.availability;
    assert_eq!(uncached_full.eligible_pools, 1);
    assert_eq!(uncached_full.available_pools, 0);
    assert_eq!(uncached_full.temporary_unavailable_pools, 1);
    assert_eq!(
        uncached_full.wait_reason,
        Some(PoolCapacityWaitReason::Full)
    );

    drop(lease);
    postgres.drop_test_schema().await.unwrap();
}

#[test]
fn account_max_input_tokens_has_no_dispatch_preflight_stage() {
    let source = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/src/dispatch/mod.rs"));

    assert!(
        !source.contains("external_prompt_too_long_preflight"),
        "account must not synthesize a prompt-too-long preflight stage"
    );
    assert!(
        !source.contains("account_max_input_tokens_for_route"),
        "accountMaxInputTokens is a compatibility field, not a dispatch preflight gate"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_one_malformed_runtime_isolated_from_fifty_nine_healthy_for_five_rounds() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let config = AccountsConfig {
        enabled: true,
        global_max_concurrent_requests: 120,
        ..AccountsConfig::default()
    };
    let mut pool_ids = Vec::with_capacity(60);
    for index in 0..60 {
        let pool = postgres
            .create_account(create_pool_request(
                &format!("external-malformed-isolation-{index}"),
                index,
                true,
            ))
            .await
            .unwrap();
        pool_ids.push(pool.id);
    }
    let malformed_pool_id = pool_ids[0];
    let route = test_route("claude-sonnet-4-6");
    let redis_url = crate::storage::integration_test_url("CLAUDE_POOL_TEST_REDIS_URL").unwrap();
    let redis_client = redis::Client::open(redis_url).unwrap();
    let mut raw_redis = redis_client
        .get_multiplexed_async_connection()
        .await
        .unwrap();
    let cooldown_key = manager
        .redis
        .key(format!("account:{malformed_pool_id}:cooldown"));

    for malformed_kind in ["invalid_json", "list", "hash", "set"] {
        let _: i64 = redis::cmd("DEL")
            .arg(&cooldown_key)
            .query_async(&mut raw_redis)
            .await
            .unwrap();
        match malformed_kind {
            "invalid_json" => {
                let _: () = redis::cmd("SET")
                    .arg(&cooldown_key)
                    .arg("not-a-cooldown-state")
                    .arg("EX")
                    .arg(60)
                    .query_async(&mut raw_redis)
                    .await
                    .unwrap();
            }
            "list" => {
                let _: i64 = redis::cmd("LPUSH")
                    .arg(&cooldown_key)
                    .arg("wrong-type")
                    .query_async(&mut raw_redis)
                    .await
                    .unwrap();
            }
            "hash" => {
                let _: i64 = redis::cmd("HSET")
                    .arg(&cooldown_key)
                    .arg("wrong")
                    .arg("type")
                    .query_async(&mut raw_redis)
                    .await
                    .unwrap();
            }
            "set" => {
                let _: i64 = redis::cmd("SADD")
                    .arg(&cooldown_key)
                    .arg("wrong-type")
                    .query_async(&mut raw_redis)
                    .await
                    .unwrap();
            }
            _ => unreachable!(),
        }

        for round in 0..5 {
            let selection = manager
                .select_pool_for_route(&HashSet::new(), &config, &route)
                .await;
            let selected = selection.selected_pool.unwrap_or_else(|| {
                panic!("{malformed_kind} round {round}: healthy pools must remain selectable")
            });
            assert_ne!(
                selected.id, malformed_pool_id,
                "{malformed_kind} round {round}"
            );
            assert_eq!(
                selection.availability.eligible_pools, 60,
                "{malformed_kind} round {round}"
            );
            assert_eq!(
                selection.availability.available_pools, 59,
                "{malformed_kind} round {round}"
            );
            assert_eq!(
                selection.availability.invalid_runtime_pools, 1,
                "{malformed_kind} round {round}"
            );
            assert!(
                !selection.availability.coordinator_unavailable,
                "{malformed_kind} round {round}: one malformed pool must not fail the batch"
            );

            let statuses = manager
                .status(&config)
                .await
                .expect("status must not be 500");
            assert_eq!(statuses.len(), 60, "{malformed_kind} round {round}");
            let malformed = statuses
                .iter()
                .find(|status| status.account.id == malformed_pool_id)
                .expect("malformed pool status must be returned");
            assert!(!malformed.dispatchable, "{malformed_kind} round {round}");
            assert_eq!(
                malformed.skipped_reason.as_deref(),
                Some("coordinator_state_invalid"),
                "{malformed_kind} round {round}"
            );
            assert_eq!(
                statuses.iter().filter(|status| status.dispatchable).count(),
                59,
                "{malformed_kind} round {round}"
            );
        }
    }

    let _: i64 = redis::cmd("DEL")
        .arg(&cooldown_key)
        .query_async(&mut raw_redis)
        .await
        .unwrap();

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_request_scoped_snapshot_is_reused_across_reselection() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let config = AccountsConfig {
        enabled: true,
        ..AccountsConfig::default()
    };
    for index in 0..3 {
        postgres
            .create_account(create_pool_request(
                &format!("request-snapshot-{index}"),
                index + 1,
                true,
            ))
            .await
            .unwrap();
    }
    let route = test_route("claude-sonnet-4-6");
    let attempts_before = manager
        .selection_breaker
        .stats
        .postgres_attempts
        .load(Ordering::Acquire);
    let authoritative_pools = manager
        .load_authoritative_pool_snapshot()
        .await
        .expect("one request-scoped PostgreSQL snapshot");
    let mut excluded = HashSet::new();
    for expected_priority in 1..=3 {
        let selection = manager
            .select_pool_for_route_from_snapshot(&authoritative_pools, &excluded, &config, &route)
            .await;
        let pool = selection
            .selected_pool
            .expect("each reselection must use another pool from the same snapshot");
        assert_eq!(pool.priority, expected_priority);
        excluded.insert(pool.id);
    }
    assert_eq!(
        manager
            .selection_breaker
            .stats
            .postgres_attempts
            .load(Ordering::Acquire)
            .saturating_sub(attempts_before),
        1,
        "reselection must not reload PostgreSQL inside one request"
    );
    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_route_mode_is_applied_per_pool_for_selection_and_eligibility() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let config = AccountsConfig {
        enabled: true,
        ..AccountsConfig::default()
    };
    let model = "claude-sonnet-4-6".to_string();

    let mut cc_request = create_pool_request("route-allow-cc", 1, true);
    cc_request.supported_models = vec![model.clone()];
    cc_request.route_mode = RouteRuleMode::AllowList;
    cc_request.route_rules = vec!["/claude/cc".to_string()];
    let cc_pool = postgres.create_account(cc_request).await.unwrap();

    let mut v1_request = create_pool_request("route-allow-v1", 2, true);
    v1_request.supported_models = vec![model.clone()];
    v1_request.route_mode = RouteRuleMode::AllowList;
    // 规则写的是路由键：/claude 只匹配默认路由，不连带匹配 /claude/cc、/claude/ha。
    v1_request.route_rules = vec!["/claude".to_string()];
    let v1_pool = postgres.create_account(v1_request).await.unwrap();

    let mut ha_request = create_pool_request("route-deny-cc-v1", 3, true);
    ha_request.supported_models = vec![model.clone()];
    ha_request.route_mode = RouteRuleMode::DenyList;
    ha_request.route_rules = vec!["/claude/cc".to_string(), "/claude".to_string()];
    let ha_pool = postgres.create_account(ha_request).await.unwrap();

    manager.invalidate_static_pool_snapshot();

    let mut cc_route = test_route(&model);
    cc_route.ctx.endpoint = "/claude/cc/v1/messages".to_string();
    let cc_selection = manager
        .select_pool_for_route(&HashSet::new(), &config, &cc_route)
        .await;
    assert_eq!(
        cc_selection.selected_pool.as_ref().map(|pool| pool.id),
        Some(cc_pool.id)
    );
    assert!(
        manager
            .has_eligible_pool_for_route_and_model(
                Platform::Claude,
                &config,
                &cc_route.ctx.endpoint,
                &model
            )
            .await
    );

    let mut v1_route = test_route(&model);
    v1_route.ctx.endpoint = "/claude/v1/messages".to_string();
    v1_route.reported_usage = ReportedUsageConfig::default();
    let v1_selection = manager
        .select_pool_for_route(&HashSet::new(), &config, &v1_route)
        .await;
    assert_eq!(
        v1_selection.selected_pool.as_ref().map(|pool| pool.id),
        Some(v1_pool.id)
    );
    assert!(
        manager
            .has_eligible_pool_for_route_and_model(
                Platform::Claude,
                &config,
                &v1_route.ctx.endpoint,
                &model
            )
            .await
    );

    let mut ha_route = test_route(&model);
    ha_route.ctx.endpoint = "/claude/ha/v1/messages".to_string();
    let ha_selection = manager
        .select_pool_for_route(&HashSet::new(), &config, &ha_route)
        .await;
    assert_eq!(
        ha_selection.selected_pool.as_ref().map(|pool| pool.id),
        Some(ha_pool.id)
    );
    assert!(
        manager
            .has_eligible_pool_for_route_and_model(
                Platform::Claude,
                &config,
                &ha_route.ctx.endpoint,
                &model
            )
            .await
    );

    postgres.drop_test_schema().await.unwrap();
}

#[test]
fn account_route_policy_applies_per_pool_rules() {
    let mut pool = test_pool("https://example.com/v1", true);

    assert!(account_route_allowed(&pool, Some("/claude/cc/v1/messages")));
    assert!(account_route_allowed(&pool, None));

    pool.route_mode = crate::config::RouteRuleMode::AllowList;
    pool.route_rules = vec!["/claude/cc".to_string(), "/claude/team".to_string()];
    assert!(account_route_allowed(&pool, Some("/claude/cc/v1/messages")));
    assert!(account_route_allowed(
        &pool,
        Some("/claude/team/v1/messages")
    ));
    assert!(!account_route_allowed(
        &pool,
        Some("/claude/team-a/v1/messages")
    ));
    assert!(!account_route_allowed(&pool, Some("/claude/v1/messages")));

    pool.route_rules = vec!["*".to_string()];
    assert!(account_route_allowed(&pool, Some("/claude/v1/messages")));
    assert!(account_route_allowed(&pool, Some("/claude/ha/v1/messages")));

    pool.route_mode = crate::config::RouteRuleMode::DenyList;
    pool.route_rules = vec!["/claude/cc".to_string()];
    assert!(!account_route_allowed(
        &pool,
        Some("/claude/cc/v1/messages")
    ));
    assert!(account_route_allowed(&pool, Some("/claude/v1/messages")));

    pool.route_rules = vec!["*".to_string()];
    assert!(!account_route_allowed(&pool, Some("/claude/v1/messages")));

    // 规则是路由键，完全一致才匹配：默认路由的规则不连带匹配同平台的命名路由，也不跨平台。
    pool.route_mode = crate::config::RouteRuleMode::AllowList;
    pool.route_rules = vec!["/claude".to_string(), "/gemini/team".to_string()];
    assert!(account_route_allowed(&pool, Some("/claude/v1/messages")));
    assert!(!account_route_allowed(
        &pool,
        Some("/claude/cc/v1/messages")
    ));
    assert!(!account_route_allowed(
        &pool,
        Some("/claude/team/v1/messages")
    ));
    assert!(account_route_allowed(
        &pool,
        Some("/gemini/team/v1beta/models/{model}:generateContent")
    ));
    assert!(!account_route_allowed(
        &pool,
        Some("/gemini/v1beta/models/{model}:generateContent")
    ));
    // 不带平台的旧规则什么都不匹配。
    pool.route_rules = vec!["/cc".to_string(), "/v1".to_string()];
    assert!(!account_route_allowed(
        &pool,
        Some("/claude/cc/v1/messages")
    ));
    assert!(!account_route_allowed(&pool, Some("/claude/v1/messages")));
}

#[test]
fn account_selection_admission_has_a_low_hard_in_flight_cap_for_five_rounds() {
    for round in 0..5 {
        let breaker = Arc::new(AccountSelectionBreaker::default());
        let admitted = (0..ACCOUNT_SELECTION_MAX_IN_FLIGHT)
            .map(|_| {
                breaker
                    .try_begin()
                    .expect("selection operations up to the low hard cap must be admitted")
            })
            .collect::<Vec<_>>();
        for _ in 0..10_000 {
            assert!(
                breaker.try_begin().is_err(),
                "round {round}: selection work above the hard cap must fail before spawning PG work"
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
            ACCOUNT_SELECTION_MAX_IN_FLIGHT
        );
    }
}

#[tokio::test]
async fn account_selection_breaker_generation_fence_and_single_probe_recover_for_five_rounds() {
    for round in 0..5 {
        let breaker = Arc::new(AccountSelectionBreaker::new(
            4,
            vec![Duration::from_millis(120), Duration::from_millis(240)],
            0,
        ));
        let stale_success = breaker.try_begin().expect("closed breaker must admit");
        breaker
            .try_begin()
            .expect("closed breaker must admit concurrent PG work")
            .failure(AccountSelectionFailureKind::PostgresTimeout);
        stale_success.success();

        for _ in 0..64 {
            assert!(
                breaker.try_begin().is_err(),
                "round {round}: a stale success must not close the failed generation"
            );
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
        let cancelled_probe = breaker
            .try_begin()
            .expect("one recovery probe must be admitted");
        for _ in 0..64 {
            assert!(
                breaker.try_begin().is_err(),
                "round {round}: concurrent recovery probes must fail fast"
            );
        }
        drop(cancelled_probe);
        assert!(
            breaker.try_begin().is_err(),
            "round {round}: a cancelled probe must re-arm backoff"
        );
        tokio::time::sleep(Duration::from_millis(150)).await;
        breaker
            .try_begin()
            .expect("a later recovery probe must be admitted")
            .success();
        breaker
            .try_begin()
            .expect("successful recovery must close the breaker")
            .success();

        assert_eq!(breaker.stats.failures.load(Ordering::Relaxed), 1);
        assert_eq!(breaker.stats.recovery_probes.load(Ordering::Relaxed), 2);
        assert_eq!(breaker.stats.cancelled_probes.load(Ordering::Relaxed), 1);
        assert_eq!(breaker.stats.recoveries.load(Ordering::Relaxed), 1);
        assert!(breaker.stats.fail_fast.load(Ordering::Relaxed) >= 129);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn account_selection_runtime_snapshot_coalesces_128_waiters_for_five_rounds() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let pool = postgres
        .create_account(create_pool_request(
            "external-selection-singleflight",
            1,
            true,
        ))
        .await
        .unwrap();
    let config = AccountsConfig {
        enabled: true,
        ..AccountsConfig::default()
    };
    let authoritative = manager.load_authoritative_pool_snapshot().await.unwrap();
    let excluded = HashSet::new();

    manager.redis.reset_account_hot_path_round_trips();
    let bootstrap = manager
        .scan_pool_availability_from_snapshot(
            Platform::Claude,
            &authoritative,
            &excluded,
            &config,
            true,
            None,
            None,
            None,
        )
        .await;
    assert_eq!(
        bootstrap.selected_pool.as_ref().map(|pool| pool.id),
        Some(pool.id),
        "coordinator bootstrap must observe the available pool before measuring warm coalescing"
    );
    let bootstrap_rtts = manager.redis.account_hot_path_round_trips();
    assert!(
        (1..=5).contains(&bootstrap_rtts),
        "coordinator bootstrap must stay bounded before warm coalescing measurement; rtts={bootstrap_rtts}"
    );
    *manager.selection_runtime_snapshot.lock() = None;

    for round in 0..5 {
        if round > 0 {
            tokio::time::sleep(ACCOUNT_SELECTION_RUNTIME_SNAPSHOT_TTL + Duration::from_millis(20))
                .await;
        }
        manager.redis.reset_account_hot_path_round_trips();
        let selections = futures::future::join_all((0..128).map(|_| {
            manager.scan_pool_availability_from_snapshot(
                Platform::Claude,
                &authoritative,
                &excluded,
                &config,
                true,
                None,
                None,
                None,
            )
        }))
        .await;
        assert!(
            selections.iter().all(|selection| {
                selection.selected_pool.as_ref().map(|pool| pool.id) == Some(pool.id)
            }),
            "round {round}: every waiter must observe the available pool"
        );
        assert_eq!(
            manager.redis.account_hot_path_round_trips(),
            1,
            "round {round}: 128 simultaneous waiters must share one Redis runtime snapshot"
        );
    }

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_static_eligibility_invalidation_observes_every_pool_mutation() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let manager = manager.with_static_pool_snapshot_ttl(Duration::from_secs(30));
    let config = AccountsConfig {
        enabled: true,
        ..AccountsConfig::default()
    };

    assert!(
        !manager
            .has_eligible_pool_for_model(Platform::Claude, &config, "claude-sonnet-4")
            .await
    );
    let mut request = create_pool_request("static-invalidation", 1, true);
    request.supported_models = vec!["claude-sonnet-4".to_string()];
    let pool = postgres.create_account(request).await.unwrap();
    assert!(
        !manager
            .has_eligible_pool_for_model(Platform::Claude, &config, "claude-sonnet-4")
            .await,
        "a cached generation must remain stable until explicit invalidation"
    );

    let mut expected_generation = manager.static_pool_snapshot_generation_for_test();
    manager.invalidate_static_pool_snapshot();
    assert!(manager.static_pool_snapshot_generation_for_test() > expected_generation);
    expected_generation = manager.static_pool_snapshot_generation_for_test();
    assert!(
        manager
            .has_eligible_pool_for_model(Platform::Claude, &config, "claude-sonnet-4")
            .await
    );

    postgres
        .set_account_supported_models(pool.id, vec!["claude-opus-4".to_string()])
        .await
        .unwrap();
    manager.invalidate_static_pool_snapshot();
    assert!(manager.static_pool_snapshot_generation_for_test() > expected_generation);
    expected_generation = manager.static_pool_snapshot_generation_for_test();
    assert!(
        !manager
            .has_eligible_pool_for_model(Platform::Claude, &config, "claude-sonnet-4")
            .await
    );
    assert!(
        manager
            .has_eligible_pool_for_model(Platform::Claude, &config, "claude-opus-4")
            .await
    );

    postgres.set_account_enabled(pool.id, false).await.unwrap();
    manager.invalidate_static_pool_snapshot();
    assert!(manager.static_pool_snapshot_generation_for_test() > expected_generation);
    expected_generation = manager.static_pool_snapshot_generation_for_test();
    assert!(
        !manager
            .has_eligible_pool_for_model(Platform::Claude, &config, "claude-opus-4")
            .await
    );

    postgres.set_account_enabled(pool.id, true).await.unwrap();
    manager.invalidate_static_pool_snapshot();
    assert!(manager.static_pool_snapshot_generation_for_test() > expected_generation);
    expected_generation = manager.static_pool_snapshot_generation_for_test();
    assert!(
        manager
            .has_eligible_pool_for_model(Platform::Claude, &config, "claude-opus-4")
            .await
    );

    postgres
        .update_account(
            pool.id,
            UpdateAccountRequest {
                ..UpdateAccountRequest::default()
            },
        )
        .await
        .unwrap();
    manager.invalidate_static_pool_snapshot();
    assert!(manager.static_pool_snapshot_generation_for_test() > expected_generation);
    expected_generation = manager.static_pool_snapshot_generation_for_test();
    assert!(
        manager
            .has_eligible_pool_for_model(Platform::Claude, &config, "claude-opus-4",)
            .await
    );
    assert!(
        manager
            .has_eligible_pool_for_model(Platform::Claude, &config, "claude-opus-4",)
            .await
    );

    postgres
        .auto_disable_account(pool.id, "auth_error", "fixture", 60)
        .await
        .unwrap();
    manager.invalidate_static_pool_snapshot();
    assert!(manager.static_pool_snapshot_generation_for_test() > expected_generation);
    expected_generation = manager.static_pool_snapshot_generation_for_test();
    assert!(
        !manager
            .has_eligible_pool_for_model(Platform::Claude, &config, "claude-opus-4")
            .await
    );

    postgres.clear_account_auto_disabled(pool.id).await.unwrap();
    manager.invalidate_static_pool_snapshot();
    assert!(manager.static_pool_snapshot_generation_for_test() > expected_generation);
    expected_generation = manager.static_pool_snapshot_generation_for_test();
    assert!(
        manager
            .has_eligible_pool_for_model(Platform::Claude, &config, "claude-opus-4")
            .await
    );

    postgres.soft_delete_account(pool.id).await.unwrap();
    manager.invalidate_static_pool_snapshot();
    assert!(manager.static_pool_snapshot_generation_for_test() > expected_generation);
    assert!(
        !manager
            .has_eligible_pool_for_model(Platform::Claude, &config, "claude-opus-4")
            .await
    );

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn account_static_eligibility_pg_failure_is_negative_cached_without_rpm_fanout() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let manager = manager.with_static_pool_snapshot_ttl(Duration::from_secs(30));
    let config = AccountsConfig {
        enabled: true,
        ..AccountsConfig::default()
    };
    postgres.drop_test_schema().await.unwrap();

    for round in 0..3 {
        for concurrency in [1usize, 8, 32] {
            manager.invalidate_static_pool_snapshot();
            manager.redis.reset_account_hot_path_round_trips();
            let loads_before = manager.static_pool_snapshot_pg_loads_for_test();
            let first_wave = futures::future::join_all((0..concurrency).map(|_| {
                let manager = manager.clone();
                let config = config.clone();
                async move {
                    manager
                        .has_eligible_pool_for_model(Platform::Claude, &config, "claude-sonnet-4")
                        .await
                }
            }))
            .await;
            assert!(first_wave.iter().all(|eligible| !eligible));
            assert_eq!(
                manager.static_pool_snapshot_pg_loads_for_test(),
                loads_before + 1,
                "round {round}, concurrency {concurrency}: a failed generation must singleflight one PostgreSQL attempt"
            );

            let second_wave = futures::future::join_all((0..concurrency).map(|_| {
                let manager = manager.clone();
                let config = config.clone();
                async move {
                    manager
                        .has_eligible_pool_for_model(Platform::Claude, &config, "claude-opus-4")
                        .await
                }
            }))
            .await;
            assert!(second_wave.iter().all(|eligible| !eligible));
            assert_eq!(
                manager.static_pool_snapshot_pg_loads_for_test(),
                loads_before + 1,
                "round {round}, concurrency {concurrency}: a cached load failure must not fan out retries"
            );
            assert_eq!(
                manager.redis.account_hot_path_round_trips(),
                0,
                "static eligibility failure must remain independent of Redis"
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn account_static_eligibility_snapshot_singleflights_models_and_body_modes() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let manager = manager.with_static_pool_snapshot_ttl(Duration::from_secs(30));
    let config = AccountsConfig {
        enabled: true,
        ..AccountsConfig::default()
    };

    let mut normalized = create_pool_request("static-normalized-sonnet", 1, true);
    normalized.supported_models = vec!["claude-sonnet-4".to_string()];
    postgres.create_account(normalized).await.unwrap();

    let mut raw = create_pool_request("static-raw-opus", 2, true);

    raw.supported_models = vec!["claude-opus-4".to_string()];
    postgres.create_account(raw).await.unwrap();

    postgres
        .create_account(create_pool_request("static-disabled", 3, false))
        .await
        .unwrap();

    for round in 0..3 {
        for concurrency in [1usize, 8, 32] {
            manager.invalidate_static_pool_snapshot();
            manager.redis.reset_account_hot_path_round_trips();
            let loads_before = manager.static_pool_snapshot_pg_loads_for_test();
            let checks = futures::future::join_all((0..concurrency).map(|index| {
                let manager = manager.clone();
                let config = config.clone();
                async move {
                    match index % 5 {
                        0 => {
                            manager
                                .has_eligible_pool_for_model(
                                    Platform::Claude,
                                    &config,
                                    "claude-sonnet-4",
                                )
                                .await
                        }
                        1 => {
                            manager
                                .has_eligible_pool_for_model(
                                    Platform::Claude,
                                    &config,
                                    "claude-sonnet-4",
                                )
                                .await
                        }
                        2 => {
                            manager
                                .has_eligible_pool_for_model(
                                    Platform::Claude,
                                    &config,
                                    "claude-opus-4",
                                )
                                .await
                        }
                        3 => {
                            manager
                                .has_eligible_pool_for_model(
                                    Platform::Claude,
                                    &config,
                                    "claude-opus-4",
                                )
                                .await
                        }
                        _ => {
                            !manager
                                .has_eligible_pool_for_model(
                                    Platform::Claude,
                                    &config,
                                    "claude-future-9",
                                )
                                .await
                        }
                    }
                }
            }))
            .await;

            assert!(
                checks.iter().all(|passed| *passed),
                "round {round}, concurrency {concurrency}: mixed eligibility mismatch"
            );
            assert_eq!(
                manager
                    .static_pool_snapshot_pg_loads_for_test()
                    .saturating_sub(loads_before),
                1,
                "round {round}, concurrency {concurrency}: one generation must issue exactly one PostgreSQL pool-list query"
            );
            assert_eq!(
                manager.static_pool_snapshot_pool_count_for_test(),
                Some(3),
                "the cache must contain the complete pool list, not a model-filtered entry"
            );
            assert_eq!(
                manager.redis.account_hot_path_round_trips(),
                0,
                "round {round}, concurrency {concurrency}: static eligibility must not read Redis"
            );

            let second_wave = futures::future::join_all((0..32).map(|index| {
                let manager = manager.clone();
                let config = config.clone();
                async move {
                    manager
                        .has_eligible_pool_for_model(
                            Platform::Claude,
                            &config,
                            if index % 2 == 0 {
                                "claude-sonnet-4"
                            } else {
                                "claude-opus-4"
                            },
                        )
                        .await
                }
            }))
            .await;
            assert!(second_wave.iter().all(|eligible| *eligible));
            assert_eq!(
                manager.static_pool_snapshot_pg_loads_for_test(),
                loads_before + 1,
                "different models must share the same complete static snapshot"
            );
            assert_eq!(manager.redis.account_hot_path_round_trips(), 0);
        }
    }

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_static_eligibility_ttl_recovers_cross_instance_changes_for_three_rounds() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let manager = manager.with_static_pool_snapshot_timing(
        Duration::from_millis(250),
        Duration::from_secs(5),
        Duration::from_millis(100),
        Duration::from_millis(500),
    );
    let config = AccountsConfig {
        enabled: true,
        ..AccountsConfig::default()
    };

    for round in 0..3 {
        let model = format!("claude-cross-instance-{round}");
        manager.invalidate_static_pool_snapshot();
        assert!(
            !manager
                .has_eligible_pool_for_model(Platform::Claude, &config, &model)
                .await
        );

        let mut request = create_pool_request(&format!("cross-instance-{round}"), 1, true);
        request.supported_models = vec![model.clone()];
        let pool = postgres.create_account(request).await.unwrap();
        assert!(
            !manager
                .has_eligible_pool_for_model(Platform::Claude, &config, &model)
                .await,
            "round {round}: a peer mutation remains boundedly stale before TTL"
        );

        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(
            !manager
                .has_eligible_pool_for_model(Platform::Claude, &config, &model)
                .await,
            "round {round}: the first expired read returns same-generation stale while refreshing"
        );
        wait_for_static_pool_background_idle(&manager, Duration::from_millis(750)).await;
        assert!(
            manager
                .has_eligible_pool_for_model(Platform::Claude, &config, &model)
                .await,
            "round {round}: background TTL refresh must discover a peer-created pool"
        );

        postgres.soft_delete_account(pool.id).await.unwrap();
        assert!(
            manager
                .has_eligible_pool_for_model(Platform::Claude, &config, &model)
                .await,
            "round {round}: the cached snapshot remains stable inside its TTL"
        );
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(
            manager
                .has_eligible_pool_for_model(Platform::Claude, &config, &model)
                .await,
            "round {round}: the first expired read returns same-generation stale while refreshing"
        );
        wait_for_static_pool_background_idle(&manager, Duration::from_millis(750)).await;
        assert!(
            !manager
                .has_eligible_pool_for_model(Platform::Claude, &config, &model)
                .await,
            "round {round}: background TTL refresh must drop a peer-deleted pool"
        );
    }

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn account_static_snapshot_invalidation_never_serves_old_generation_under_pg_lock() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let manager = manager.with_static_pool_snapshot_timing(
        Duration::from_millis(20),
        Duration::from_secs(5),
        Duration::from_secs(1),
        Duration::from_millis(500),
    );
    let config = AccountsConfig {
        enabled: true,
        ..AccountsConfig::default()
    };
    let mut request = create_pool_request("static-invalidation-lock", 1, true);
    request.supported_models = vec!["model-generation-old".to_string()];
    let pool = postgres.create_account(request).await.unwrap();
    assert!(
        manager
            .has_eligible_pool_for_model(Platform::Claude, &config, "model-generation-old")
            .await
    );

    postgres
        .set_account_supported_models(pool.id, vec!["model-generation-new".to_string()])
        .await
        .unwrap();
    manager.invalidate_static_pool_snapshot();
    let invalidated_generation = manager.static_pool_snapshot_generation_for_test();
    let blocker = lock_account_table(&postgres).await;
    manager.redis.reset_account_hot_path_round_trips();
    let loads_before = manager.static_pool_snapshot_pg_loads_for_test();
    let refreshes_before = manager.static_pool_snapshot_background_refreshes_for_test();
    let completed_count = Arc::new(AtomicU64::new(0));
    let barrier = Arc::new(tokio::sync::Barrier::new(129));
    let handles = (0..128usize)
        .map(|index| {
            let manager = manager.clone();
            let config = config.clone();
            let completed_count = completed_count.clone();
            let barrier = barrier.clone();
            tokio::spawn(async move {
                barrier.wait().await;
                let started = Instant::now();
                let eligible = manager
                    .has_eligible_pool_for_model(
                        Platform::Claude,
                        &config,
                        if index % 2 == 0 {
                            "model-generation-old"
                        } else {
                            "model-generation-new"
                        },
                    )
                    .await;
                completed_count.fetch_add(1, Ordering::AcqRel);
                (eligible, started.elapsed().as_micros())
            })
        })
        .collect::<Vec<_>>();
    barrier.wait().await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        completed_count.load(Ordering::Acquire),
        0,
        "generation mismatch must not return stale data while authoritative refresh is blocked"
    );
    wait_for_static_pool_pg_loads(&manager, loads_before + 1, Duration::from_millis(100)).await;
    let completed = timeout(
        Duration::from_millis(1_500),
        futures::future::join_all(handles),
    )
    .await
    .expect("cold invalidated generation must fail closed within the 500ms PG timeout");
    let mut latency_micros = Vec::with_capacity(128);
    for result in completed {
        let (eligible, elapsed_micros) = result.unwrap();
        assert!(
            !eligible,
            "negative cache must fail closed for both old and new models"
        );
        latency_micros.push(elapsed_micros);
    }
    latency_micros.sort_unstable();
    let p95 = external_perf_percentile_micros(&latency_micros, 95);
    let p99 = external_perf_percentile_micros(&latency_micros, 99);
    assert!(
        p95 >= 350_000,
        "p95 {p95}us did not observe the held PG lock"
    );
    assert!(
        p99 < 1_200_000,
        "p99 {p99}us exceeded the bounded refresh window"
    );
    assert_eq!(
        manager.static_pool_snapshot_pg_loads_for_test(),
        loads_before + 1
    );
    assert_eq!(
        manager.static_pool_snapshot_background_refreshes_for_test(),
        refreshes_before,
        "cold/invalidation refresh must remain foreground singleflight"
    );
    assert_eq!(
        manager.static_pool_snapshot_cached_generation_for_test(),
        Some(invalidated_generation)
    );
    assert_eq!(manager.static_pool_snapshot_pool_count_for_test(), Some(0));
    assert_eq!(manager.redis.account_hot_path_round_trips(), 0);

    unlock_account_table(blocker).await;
    tokio::time::sleep(Duration::from_millis(1_050)).await;
    let recovery_loads_before = manager.static_pool_snapshot_pg_loads_for_test();
    let recovery_refreshes_before = manager.static_pool_snapshot_background_refreshes_for_test();
    assert!(
        !manager
            .has_eligible_pool_for_model(Platform::Claude, &config, "model-generation-new")
            .await,
        "the retry-triggering read still returns the fail-closed negative snapshot"
    );
    wait_for_static_pool_background_idle(&manager, Duration::from_millis(750)).await;
    assert_eq!(
        manager.static_pool_snapshot_pg_loads_for_test(),
        recovery_loads_before + 1
    );
    assert_eq!(
        manager.static_pool_snapshot_background_refreshes_for_test(),
        recovery_refreshes_before + 1
    );
    assert!(
        manager
            .has_eligible_pool_for_model(Platform::Claude, &config, "model-generation-new")
            .await
    );
    assert!(
        !manager
            .has_eligible_pool_for_model(Platform::Claude, &config, "model-generation-old")
            .await
    );

    tokio::time::sleep(Duration::from_millis(30)).await;
    let blocker = lock_account_table(&postgres).await;
    let timeout_loads_before = manager.static_pool_snapshot_pg_loads_for_test();
    let timeout_refreshes_before = manager.static_pool_snapshot_background_refreshes_for_test();
    let timeout_started = Instant::now();
    assert!(
        manager
            .has_eligible_pool_for_model(Platform::Claude, &config, "model-generation-new")
            .await,
        "same-generation last-good data must remain immediately available"
    );
    wait_for_static_pool_pg_loads(
        &manager,
        timeout_loads_before + 1,
        Duration::from_millis(100),
    )
    .await;
    wait_for_static_pool_background_idle(&manager, Duration::from_millis(750)).await;
    assert!(
        timeout_started.elapsed() < Duration::from_millis(750),
        "the sole background task must terminate after its 500ms PG timeout"
    );
    assert_eq!(
        manager.static_pool_snapshot_background_refreshes_for_test(),
        timeout_refreshes_before + 1
    );
    assert_eq!(
        manager.static_pool_snapshot_background_in_flight_for_test(),
        0
    );

    let second_wave = futures::future::join_all((0..128).map(|_| {
        let manager = manager.clone();
        let config = config.clone();
        async move {
            manager
                .has_eligible_pool_for_model(Platform::Claude, &config, "model-generation-new")
                .await
        }
    }))
    .await;
    assert!(second_wave.iter().all(|eligible| *eligible));
    assert_eq!(
        manager.static_pool_snapshot_pg_loads_for_test(),
        timeout_loads_before + 1,
        "the one-second failure retry window must suppress PG RPM fanout"
    );
    assert_eq!(
        manager.static_pool_snapshot_background_refreshes_for_test(),
        timeout_refreshes_before + 1,
        "the one-second failure retry window must not spawn more tasks"
    );
    assert_eq!(manager.redis.account_hot_path_round_trips(), 0);
    unlock_account_table(blocker).await;

    tokio::time::sleep(Duration::from_millis(1_050)).await;
    assert!(
        manager
            .has_eligible_pool_for_model(Platform::Claude, &config, "model-generation-new")
            .await
    );
    wait_for_static_pool_background_idle(&manager, Duration::from_millis(750)).await;
    assert!(
        manager
            .has_eligible_pool_for_model(Platform::Claude, &config, "model-generation-new")
            .await
    );
    assert_eq!(
        manager.static_pool_snapshot_background_in_flight_for_test(),
        0
    );
    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn account_static_snapshot_swr_avoids_pg_lock_hol_c32_c128_for_three_rounds() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let manager = manager.with_static_pool_snapshot_timing(
        Duration::from_millis(20),
        Duration::from_secs(5),
        Duration::from_secs(1),
        Duration::from_millis(500),
    );
    let config = AccountsConfig {
        enabled: true,
        ..AccountsConfig::default()
    };
    let mut request = create_pool_request("static-swr-lock", 1, true);
    request.supported_models = vec!["model-static-swr".to_string()];
    postgres.create_account(request).await.unwrap();
    assert!(
        manager
            .has_eligible_pool_for_model(Platform::Claude, &config, "model-static-swr")
            .await
    );

    for round in 0..3 {
        for concurrency in [32usize, 128] {
            wait_for_static_pool_background_idle(&manager, Duration::from_secs(1)).await;
            tokio::time::sleep(Duration::from_millis(30)).await;
            let blocker = lock_account_table(&postgres).await;
            manager.redis.reset_account_hot_path_round_trips();
            let loads_before = manager.static_pool_snapshot_pg_loads_for_test();
            let refreshes_before = manager.static_pool_snapshot_background_refreshes_for_test();
            let barrier = Arc::new(tokio::sync::Barrier::new(concurrency + 1));
            let handles = (0..concurrency)
                .map(|_| {
                    let manager = manager.clone();
                    let config = config.clone();
                    let barrier = barrier.clone();
                    tokio::spawn(async move {
                        barrier.wait().await;
                        let started = Instant::now();
                        let eligible = manager
                            .has_eligible_pool_for_model(
                                Platform::Claude,
                                &config,
                                "model-static-swr",
                            )
                            .await;
                        (eligible, started.elapsed().as_micros())
                    })
                })
                .collect::<Vec<_>>();
            barrier.wait().await;
            let completed = timeout(
                Duration::from_millis(250),
                futures::future::join_all(handles),
            )
            .await
            .unwrap_or_else(|_| {
                panic!(
                    "round {round}, concurrency {concurrency}: same-generation stale readers blocked behind PostgreSQL refresh"
                )
            });
            let mut latency_micros = Vec::with_capacity(concurrency);
            for result in completed {
                let (eligible, elapsed_micros) = result.unwrap();
                assert!(eligible, "round {round}, concurrency {concurrency}");
                latency_micros.push(elapsed_micros);
            }
            latency_micros.sort_unstable();
            let p95 = external_perf_percentile_micros(&latency_micros, 95);
            let p99 = external_perf_percentile_micros(&latency_micros, 99);
            assert!(
                p99 < 250_000,
                "round {round}, concurrency {concurrency}: p99 {p99}us must remain below the held PG lock interval"
            );
            wait_for_static_pool_pg_loads(&manager, loads_before + 1, Duration::from_millis(100))
                .await;
            assert_eq!(
                manager.static_pool_snapshot_pg_loads_for_test(),
                loads_before + 1,
                "round {round}, concurrency {concurrency}: one stale generation may start one PG refresh"
            );
            assert_eq!(
                manager.static_pool_snapshot_background_refreshes_for_test(),
                refreshes_before + 1,
                "round {round}, concurrency {concurrency}: one background task must own the refresh"
            );
            assert_eq!(
                manager.static_pool_snapshot_background_in_flight_for_test(),
                1,
                "round {round}, concurrency {concurrency}: the sole refresh remains blocked on the table lock"
            );
            assert_eq!(manager.redis.account_hot_path_round_trips(), 0);
            eprintln!(
                "static_pool_swr round={round} concurrency={concurrency} p50_us={} p95_us={p95} p99_us={p99} pg_loads=1 background_tasks=1 redis_rtt=0",
                external_perf_percentile_micros(&latency_micros, 50),
            );

            unlock_account_table(blocker).await;
            wait_for_static_pool_background_idle(&manager, Duration::from_millis(750)).await;
            assert_eq!(
                manager.static_pool_snapshot_cached_generation_for_test(),
                Some(manager.static_pool_snapshot_generation_for_test())
            );
        }
    }

    assert_eq!(
        manager.static_pool_snapshot_background_in_flight_for_test(),
        0
    );
    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn malformed_account_rows_are_isolated_and_fail_closed_for_five_rounds() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    // This isolated schema bypasses the write guard to exercise corrupt-row decoding.
    sqlx::query("ALTER TABLE accounts DROP CONSTRAINT accounts_platform_auth_check")
        .execute(postgres.pool())
        .await
        .unwrap();
    let mut healthy_request = create_pool_request("malformed-row-healthy", 1, true);
    healthy_request.supported_models = vec!["model-healthy-only".to_string()];
    let healthy = postgres.create_account(healthy_request).await.unwrap();
    let mut candidate_request = create_pool_request("malformed-row-candidate", 2, true);
    candidate_request.supported_models = vec!["model-corrupt-only".to_string()];
    let candidate_base_url = candidate_request.base_url.clone();
    let candidate_api_key = candidate_request.api_key.clone();
    let candidate = postgres.create_account(candidate_request).await.unwrap();
    let config = AccountsConfig {
        enabled: true,
        ..AccountsConfig::default()
    };
    let corrupt_cases = [
        "base_url",
        "base_url_without_host",
        "api_key",
        "auth_type",
        "max_concurrent_requests",
        "usage_projection_mode",
        "stream_response_mode",
        "auto_disable_policy",
        "model_mapping_mode",
        "model_mapping_rules",
        "model_mapping_rules_blank",
        "supported_models",
        "supported_models_blank",
    ];

    for round in 1..=5 {
        for case in corrupt_cases {
            restore_dispatch_pool_configuration(
                &postgres,
                candidate.id,
                &candidate_base_url,
                &candidate_api_key,
                "model-corrupt-only",
            )
            .await;
            corrupt_dispatch_pool_configuration(&postgres, candidate.id, case).await;
            manager.invalidate_static_pool_snapshot();

            assert!(
                !manager
                    .has_eligible_pool_for_model(Platform::Claude, &config, "model-corrupt-only")
                    .await,
                "round {round}, case {case}: malformed row must not authorize static fallback"
            );
            assert!(
                manager
                    .has_eligible_pool_for_model(Platform::Claude, &config, "model-healthy-only")
                    .await,
                "round {round}, case {case}: healthy row must remain eligible"
            );
            let authoritative = manager
                .load_authoritative_pool_snapshot()
                .await
                .unwrap_or_else(|error| {
                    panic!(
                        "round {round}, case {case}: healthy rows must survive malformed peer: {}",
                        error.kind.as_str()
                    )
                });
            assert!(authoritative.iter().any(|pool| pool.id == healthy.id));
            assert!(
                authoritative.iter().all(|pool| pool.id != candidate.id),
                "round {round}, case {case}: malformed row entered authoritative dispatch snapshot"
            );
        }
    }

    postgres.drop_test_schema().await.unwrap();
}

#[test]
fn persisted_account_enum_parsers_reject_unknown_values_for_five_rounds() {
    for round in 1..=5 {
        assert_eq!(
            AccountAuthType::parse_known("bearer"),
            Some(AccountAuthType::Bearer),
            "round {round}"
        );
        assert!(AccountAuthType::parse_known("corrupt").is_none());
        assert_eq!(
            UsageProjectionMode::parse_known("pass_through"),
            Some(UsageProjectionMode::PassThrough)
        );
        assert!(UsageProjectionMode::parse_known("corrupt").is_none());
        assert_eq!(
            AutoDisablePolicy::parse_known("inherit"),
            Some(AutoDisablePolicy::Inherit)
        );
        assert!(AutoDisablePolicy::parse_known("corrupt").is_none());
        assert_eq!(
            ModelMappingMode::parse_known("processed_mapping"),
            Some(ModelMappingMode::ProcessedMapping)
        );
        assert!(ModelMappingMode::parse_known("corrupt").is_none());
        assert_eq!(
            StreamResponseMode::parse_known("event_passthrough"),
            Some(StreamResponseMode::EventPassthrough)
        );
        assert!(StreamResponseMode::parse_known("corrupt").is_none());
        assert_eq!(
            StreamRetryMode::parse_known("inherit"),
            Some(StreamRetryMode::Inherit)
        );
        assert_eq!(
            StreamRetryMode::parse_known("enabled"),
            Some(StreamRetryMode::Enabled)
        );
        assert_eq!(
            StreamRetryMode::parse_known("disabled"),
            Some(StreamRetryMode::Disabled)
        );
        assert!(StreamRetryMode::parse_known("corrupt").is_none());
    }
}

#[test]
fn supported_model_filter_allows_empty_and_matches_route_candidates() {
    let mut pool = test_pool("https://example.com/v1", true);
    let route = test_route("claude-sonnet-4.5");

    assert!(account_matches_supported_models(
        &pool,
        Some(&route.model_candidates_for_support())
    ));

    pool.supported_models = vec!["claude-haiku-4.5".to_string()];
    assert!(!account_matches_supported_models(
        &pool,
        Some(&route.model_candidates_for_support())
    ));

    pool.supported_models = vec!["claude-sonnet-4.5".to_string()];
    assert!(account_matches_supported_models(
        &pool,
        Some(&route.model_candidates_for_support())
    ));
}

#[test]
fn cached_supported_models_match_agrees_with_expanding_on_every_call() {
    let lists: Vec<Vec<String>> = [
        vec![],
        vec!["  ", ""],
        vec![
            "claude-haiku-4.5",
            "claude-sonnet-4-5-20250929",
            "deepseek-3.2",
        ],
        vec![
            "Claude-Opus-4.8",
            "claude-opus-4-8",
            "claude-3-5-haiku-20241022",
        ],
        vec!["claude-sonnet-4.6-thinking", "glm-5", "claude-fable-5.1"],
        vec!["claude-sonnet-4.6-thinking", "glm-5", "claude-fable-5.1"],
        vec!["tenant-haiku-model"],
    ]
    .into_iter()
    .map(|list| list.into_iter().map(str::to_string).collect())
    .collect();
    let requests = [
        "claude-haiku-4-5",
        " CLAUDE-HAIKU-4.5 ",
        "haiku",
        "sonnet",
        "claude-sonnet-4.5",
        "claude-sonnet-4-5-20250929",
        "claude-opus-4.8[1m]",
        "claude-sonnet-4-6-thinking",
        "glm-5",
        "tenant-haiku-model",
        "claude-fable-5-1",
        "",
    ];
    // 两轮：第二轮全部命中缓存，结果必须与第一轮和参照实现一致。
    for round in 0..2 {
        for list in &lists {
            for requested in requests {
                let candidates = normalize_account_support_candidates([requested]);
                for candidates in [Some(candidates.as_slice()), None] {
                    assert_eq!(
                        supported_models_match(list, candidates),
                        uncached_supported_models_match(list, candidates),
                        "round {round} list {list:?} requested {requested:?} candidates {candidates:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn cached_supported_models_match_never_answers_a_changed_list_from_a_stale_entry() {
    let candidates = normalize_account_support_candidates(["claude-haiku-4.5"]);
    let haiku = vec!["claude-haiku-4.5".to_string()];
    let sonnet = vec!["claude-sonnet-4.5".to_string()];
    assert!(supported_models_match(&haiku, Some(&candidates)));
    assert!(!supported_models_match(&sonnet, Some(&candidates)));
    // 同一账号把列表从 haiku 改成 sonnet 再改回：每次都按当前列表判定。
    assert!(supported_models_match(&haiku, Some(&candidates)));
    assert!(!supported_models_match(&sonnet, Some(&candidates)));
    // 缓存条目数超过上限后整体重建，判定仍正确。
    for index in 0..(SUPPORTED_MODELS_CACHE_MAX_LISTS * 2) {
        let list = vec![format!("vendor-model-{index}")];
        assert!(!supported_models_match(&list, Some(&candidates)));
    }
    assert!(supported_models_match(&haiku, Some(&candidates)));
}

#[test]
fn account_eligibility_and_authoritative_account_agree_on_supported_models() {
    let mut pool = test_pool("https://example.com/v1", true);
    for (list, requested) in [
        (vec!["claude-haiku-4.5"], "haiku"),
        (vec!["claude-haiku-4.5"], "claude-haiku-4-5-20251001"),
        (vec!["claude-sonnet-4-5-20250929"], "claude-sonnet-4.5"),
        (vec!["tenant-haiku-model"], "haiku"),
        (vec!["claude-opus-4.8"], "claude-opus-4-8[1m]"),
    ] {
        pool.supported_models = list.into_iter().map(str::to_string).collect();
        let eligibility = account_eligibility_from_pool(&pool);
        let candidates = normalize_account_support_candidates([requested]);
        assert_eq!(
            account_matches_supported_models_normalized(&pool, Some(&candidates)),
            account_eligibility_matches_supported_models(&eligibility, Some(&candidates)),
            "list {:?} requested {requested:?}",
            pool.supported_models
        );
    }
}

#[test]
fn supported_model_filter_bridges_claude_code_aliases_to_pool_models() {
    let mut pool = test_pool("https://example.com/v1", true);
    let route = test_route("haiku");

    pool.supported_models = vec!["claude-haiku-4-5".to_string()];
    assert!(account_matches_supported_models(
        &pool,
        Some(&route.model_candidates_for_support())
    ));

    pool.supported_models = vec!["haiku".to_string()];
    assert!(account_matches_supported_models(
        &pool,
        Some(&route.model_candidates_for_support())
    ));

    pool.supported_models = vec!["claude-sonnet-4-5".to_string()];
    assert!(!account_matches_supported_models(
        &pool,
        Some(&route.model_candidates_for_support())
    ));
}

#[test]
fn supported_model_filter_keeps_dates_but_does_not_bridge_numeric_dots() {
    let mut pool = test_pool("https://example.com/v1", true);
    let route = test_route("claude-sonnet-4-5-20250929");
    for listed in ["sonnet-4.5", "claude-sonnet-4.5", "claude-sonnet-4.6"] {
        pool.supported_models = vec![listed.to_string()];
        assert!(
            !account_matches_supported_models(&pool, Some(&route.model_candidates_for_support())),
            "{listed}"
        );
    }
    pool.supported_models = vec!["sonnet-4-5".to_string()];
    assert!(account_matches_supported_models(
        &pool,
        Some(&route.model_candidates_for_support())
    ));
    let eligibility = account_eligibility_from_pool(&pool);
    let dotted = normalize_account_support_candidates(["claude-sonnet-4.5"]);
    assert!(!account_eligibility_matches_supported_models(
        &eligibility,
        Some(&dotted)
    ));
    pool.model_filter_mode = crate::models::support::ModelFilterMode::Denylist;
    assert!(account_matches_supported_models_normalized(
        &pool,
        Some(&dotted)
    ));
}

#[test]
fn supported_model_filter_does_not_family_match_custom_names() {
    let mut pool = test_pool("https://example.com/v1", true);
    let route = test_route("tenant-haiku-model");

    pool.supported_models = vec!["claude-haiku-4.5".to_string()];
    assert!(!account_matches_supported_models(
        &pool,
        Some(&route.model_candidates_for_support())
    ));

    pool.supported_models = vec!["tenant-haiku-model".to_string()];
    assert!(account_matches_supported_models(
        &pool,
        Some(&route.model_candidates_for_support())
    ));

    let route = test_route("claude-custom-haiku-model");
    pool.supported_models = vec!["claude-haiku-4.5".to_string()];
    assert!(!account_matches_supported_models(
        &pool,
        Some(&route.model_candidates_for_support())
    ));
}

#[test]
fn supported_model_filter_empty_list_allows_future_model_without_fallback() {
    let mut pool = test_pool("https://example.com/v1", true);
    let mut route = test_route("claude-sonnet-5");
    route.resolution.upstream_model = Some("claude-sonnet-4.6".to_string());

    pool.supported_models = vec!["claude-sonnet-4.6".to_string()];
    assert!(!account_matches_supported_models(
        &pool,
        Some(&route.model_candidates_for_support())
    ));

    pool.supported_models = Vec::new();
    assert!(account_matches_supported_models(
        &pool,
        Some(&route.model_candidates_for_support())
    ));
}

#[test]
fn supported_model_filter_keeps_custom_names_exact_unless_resolution_is_explicit() {
    let mut pool = test_pool("https://example.com/v1", true);
    let mut route = test_route("client-alias");
    route.resolution.upstream_model = Some("claude-sonnet-4.5".to_string());

    pool.supported_models = vec!["claude-sonnet-4.5".to_string()];
    assert!(!account_matches_supported_models(
        &pool,
        Some(&route.model_candidates_for_support())
    ));

    pool.supported_models = vec!["client-alias".to_string()];
    assert!(account_matches_supported_models(
        &pool,
        Some(&route.model_candidates_for_support())
    ));

    route.resolution.source = Some("alias".to_string());
    pool.supported_models = vec!["claude-sonnet-4.5".to_string()];
    assert!(account_matches_supported_models(
        &pool,
        Some(&route.model_candidates_for_support())
    ));
}

#[test]
fn supported_model_filter_prefers_caller_model_but_keeps_dotted_compatibility() {
    let mut pool = test_pool("https://example.com/v1", true);
    let mut route = test_route("claude-opus-4-8");
    route.resolution.upstream_model = Some("claude-opus-4.8".to_string());
    route.resolution.source = Some("alias".to_string());

    pool.supported_models = vec!["claude-opus-4-8".to_string()];
    assert!(account_matches_supported_models(
        &pool,
        Some(&route.model_candidates_for_support())
    ));

    pool.supported_models = vec!["claude-opus-4.8".to_string()];
    assert!(
        account_matches_supported_models(&pool, Some(&route.model_candidates_for_support())),
        "dotted allowlists remain compatibility-only filters"
    );

    pool.supported_models = vec!["claude-haiku-4-5".to_string()];
    assert!(!account_matches_supported_models(
        &pool,
        Some(&route.model_candidates_for_support())
    ));
}

#[test]
fn supported_model_filter_preserves_thinking_and_one_m_suffixes() {
    let mut pool = test_pool("https://example.com/v1", true);
    let route = test_route("sonnet-thinking[1m]");

    pool.supported_models = vec!["claude-sonnet-4-6-thinking[1m]".to_string()];
    assert!(account_matches_supported_models(
        &pool,
        Some(&route.model_candidates_for_support())
    ));

    pool.supported_models = vec!["claude-sonnet-4-6-thinking".to_string()];
    assert!(!account_matches_supported_models(
        &pool,
        Some(&route.model_candidates_for_support())
    ));

    pool.supported_models = vec!["claude-sonnet-4-6[1m]".to_string()];
    assert!(!account_matches_supported_models(
        &pool,
        Some(&route.model_candidates_for_support())
    ));
}

#[test]
fn supported_model_filter_requires_a_candidate_when_list_is_restricted() {
    let mut pool = test_pool("https://example.com/v1", true);
    pool.supported_models = vec!["claude-sonnet-4.5".to_string()];

    assert!(!account_matches_supported_models(&pool, None));
    assert!(!account_matches_supported_models(
        &pool,
        Some(&[None, None, None, None])
    ));
}

#[test]
fn supported_model_filter_uses_original_payload_and_raw_model_candidates() {
    let mut pool = test_pool("https://example.com/v1", true);
    let mut route = test_route("client-alias");
    route.resolution.upstream_model = Some("claude-sonnet-4.5".to_string());

    pool.supported_models = vec!["claude-sonnet-4.5".to_string()];
    assert!(!account_matches_supported_models(
        &pool,
        Some(&route.model_candidates_for_support())
    ));

    pool.supported_models = vec!["client-alias".to_string()];
    assert!(account_matches_supported_models(
        &pool,
        Some(&route.model_candidates_for_support())
    ));

    let raw_route = raw_test_route(
            br#"{"model":"raw-client-model","stream":true,"messages":[{"role":"user","content":"hello"}]}"#,
        );
    pool.supported_models = vec!["raw-client-model".to_string()];
    assert!(account_matches_supported_models(
        &pool,
        Some(&raw_route.model_candidates_for_support())
    ));

    pool.supported_models = vec!["other-model".to_string()];
    assert!(!account_matches_supported_models(
        &pool,
        Some(&raw_route.model_candidates_for_support())
    ));
}

#[test]
fn route_models_are_the_intersection_of_listing_route_and_account_rules() {
    use crate::config::routes::{RouteRule, RoutesConfig};
    let catalog = ModelCapabilitiesCatalog::new();
    let mut status = ModelCapabilitiesCatalog::seed_status();
    status
        .models
        .push(crate::common::contracts::models::ModelCapabilityItem {
            platform: crate::common::contracts::platform::Platform::Claude,
            model: "custom-hidden-model".into(),
            display_name: "Hidden".into(),
            listed: false,
            description: None,
            max_input_tokens: Some(200_000),
            max_output_tokens: Some(64_000),
            supports_prompt_caching: Some(true),
            supported_input_types: vec!["TEXT".into()],
            source: Some("manual".into()),
        });
    catalog.load_persisted_status(status);
    let mut pool = test_pool("http://example.invalid", true);
    pool.supported_models = vec![
        "claude-sonnet-4-5".into(),
        "claude-opus-4-6".into(),
        "custom-hidden-model".into(),
    ];
    let pools = vec![account_eligibility_from_pool(&pool)];
    let mut routes = RoutesConfig::default();
    routes.route_mut("/claude/cc").model_rule = RouteRule {
        mode: RouteRuleMode::AllowList,
        rules: vec!["claude-sonnet-*".into()],
    };
    routes.route_mut("/claude/ha").model_rule = RouteRule {
        mode: RouteRuleMode::AllowList,
        rules: vec!["claude-opus-*".into()],
    };
    for (prefix, expected) in [
        (
            "/claude/cc",
            vec!["claude-sonnet-4-5", "claude-sonnet-4-5-20250929"],
        ),
        ("/claude/ha", vec!["claude-opus-4-6"]),
    ] {
        let route = routes.route_mut(prefix);
        let models = filter_models_for_route(
            Platform::Claude,
            route,
            &format!("{prefix}/v1/models"),
            crate::platform::adapter(crate::platform::Platform::Claude)
                .local_endpoints()
                .listed_models(&catalog.status().models),
            &pools,
        );
        assert_eq!(
            models
                .iter()
                .map(|model| model.id.as_str())
                .collect::<Vec<_>>(),
            expected
        );
        route.account_rule = RouteRule {
            mode: RouteRuleMode::DenyList,
            rules: vec![pool.id.to_string()],
        };
        assert!(
            filter_models_for_route(
                Platform::Claude,
                route,
                &format!("{prefix}/v1/models"),
                crate::platform::adapter(crate::platform::Platform::Claude)
                    .local_endpoints()
                    .listed_models(&catalog.status().models),
                &pools
            )
            .is_empty()
        );
    }
    pool.supported_models.clear();
    pool.route_mode = RouteRuleMode::AllowList;
    pool.route_rules = vec!["/claude/cc".into()];
    let pools = vec![account_eligibility_from_pool(&pool)];
    let mut route = crate::config::routes::RouteConfig::new("/claude/ha");
    assert!(
        filter_models_for_route(
            Platform::Claude,
            &route,
            "/claude/ha/v1/models",
            crate::platform::adapter(crate::platform::Platform::Claude)
                .local_endpoints()
                .listed_models(&catalog.status().models),
            &pools
        )
        .is_empty()
    );
    route.prefix = "/claude/cc".into();
    assert!(
        !filter_models_for_route(
            Platform::Claude,
            &route,
            "/claude/cc/v1/models",
            crate::platform::adapter(crate::platform::Platform::Claude)
                .local_endpoints()
                .listed_models(&catalog.status().models),
            &pools
        )
        .is_empty()
    );
}

#[test]
fn account_proxy_cost_and_override_validation() {
    for url in [
        "http://user:pass@127.0.0.1:8080",
        "https://proxy.example.invalid",
        "socks5://127.0.0.1:1080",
        "socks5h://user:pass@proxy.example.invalid:1080",
    ] {
        validate_account_fields(Some(url), 1.0, &AccountOverrides::default()).unwrap();
    }
    for url in [
        "file:///tmp/proxy",
        "ftp://proxy.example.invalid",
        "invalid",
    ] {
        assert!(validate_account_fields(Some(url), 1.0, &AccountOverrides::default()).is_err());
    }
    for multiplier in [0.0, -1.0, f64::INFINITY, f64::NAN] {
        assert!(validate_account_fields(None, multiplier, &AccountOverrides::default()).is_err());
    }
    let overrides = AccountOverrides {
        request_timeout_secs: Some(86_401),
        ..Default::default()
    };
    assert!(validate_account_fields(None, 1.0, &overrides).is_err());
    let inherited: UpdateAccountRequest = serde_json::from_value(json!({})).unwrap();
    let cleared: UpdateAccountRequest = serde_json::from_value(json!({"proxyUrl":null})).unwrap();
    assert!(inherited.proxy_url.is_none());
    assert_eq!(cleared.proxy_url, Some(None));
}

#[test]
fn raw_usage_source_default_and_copy_are_backward_compatible() {
    let request: CreateAccountRequest = serde_json::from_value(
        json!({"name":"test","baseUrl":"https://example.com","apiKey":"test-only"}),
    )
    .unwrap();
    assert_eq!(request.raw_usage_source, RawUsageSource::LegacyMax);
    let update: UpdateAccountRequest = serde_json::from_value(json!({})).unwrap();
    assert_eq!(update.raw_usage_source, None);
    assert!(
        serde_json::from_value::<UpdateAccountRequest>(json!({"rawUsageSource":"unknown"}))
            .is_err()
    );
}

#[test]
fn model_filter_denylist_authoritative_and_eligibility_agree_and_block_mapping() {
    use crate::models::support::ModelFilterMode;
    let mut pool = test_pool("https://example.test", true);
    pool.model_filter_mode = ModelFilterMode::Denylist;
    pool.supported_models = vec!["fable-5".into()];
    pool.model_mapping_rules = vec![ModelMappingRule {
        enabled: true,
        source: "public-alias".into(),
        target: "fable-5".into(),
        kind: Default::default(),
        note: None,
    }];
    for (model, expected) in [
        ("fable-5", false),
        ("FABLE-5", false),
        ("public-alias", false),
        ("other-model", true),
    ] {
        let candidates = normalize_account_support_candidates([model]);
        assert_eq!(
            account_matches_supported_models_normalized(&pool, Some(&candidates)),
            expected,
            "{model}"
        );
        assert_eq!(
            account_eligibility_matches_supported_models(
                &account_eligibility_from_pool(&pool),
                Some(&candidates)
            ),
            expected,
            "{model}"
        );
    }
    assert!(account_matches_supported_models_normalized(&pool, None));
    pool.supported_models.clear();
    assert!(account_matches_supported_models_normalized(
        &pool,
        Some(&["fable-5".into()])
    ));
    let copied = serde_json::from_value::<CreateAccountRequest>(serde_json::json!({"name":"copy","baseUrl":"https://example.test","apiKey":"test","modelFilterMode":"denylist"})).unwrap();
    assert_eq!(copied.model_filter_mode, ModelFilterMode::Denylist);
}

#[test]
fn model_filter_blacklist_checks_explicit_resolved_model_without_changing_whitelist() {
    use crate::models::support::ModelFilterMode;
    let mut pool = test_pool("https://example.test", true);
    pool.supported_models = vec!["fable-5".into()];
    let mut route = test_route("custom-alias");
    route.resolution.upstream_model = Some("fable-5".into());
    route.resolution.source = Some("explicit".into());
    assert!(account_resolved_model_allowed(&pool, &route));
    pool.model_filter_mode = ModelFilterMode::Denylist;
    assert!(!account_resolved_model_allowed(&pool, &route));
    route.resolution.upstream_model = Some("other-model".into());
    assert!(account_resolved_model_allowed(&pool, &route));
}

#[test]
fn model_filter_cache_reuses_identical_lists_is_bounded_and_observes_edits() {
    let mut cache = SupportedModelsCache::default();
    let models = vec!["fable-5".into()];
    let initial = cache.expanded(&models);
    for _ in 0..1000 {
        assert!(std::rc::Rc::ptr_eq(&initial, &cache.expanded(&models)));
    }
    assert_eq!(cache.lists.len(), 1);
    let edited = cache.expanded(&["other-model".into()]);
    assert!(!edited.variants.contains("fable-5"));
    for index in 0..256 {
        cache.expanded(&[format!("model-{index}")]);
    }
    assert!(cache.lists.len() <= SUPPORTED_MODELS_CACHE_MAX_LISTS);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn model_filter_rejected_bursts_have_no_capacity_io_or_cache_reload_fanout() {
    use crate::models::support::ModelFilterMode;
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let manager = manager.with_static_pool_snapshot_ttl(Duration::from_secs(30));
    let mut request = create_pool_request("model-filter-denied", 0, true);
    request.model_filter_mode = ModelFilterMode::Denylist;
    request.supported_models = vec!["fable-5".into()];
    let pool = postgres.create_account(request).await.unwrap();
    let pool_id = pool.id;
    let pools = Arc::new(vec![pool]);
    let config = AccountsConfig {
        enabled: true,
        ..Default::default()
    };
    assert!(
        !manager
            .has_eligible_pool_for_model(Platform::Claude, &config, "fable-5")
            .await
    );
    let loads = manager.static_pool_snapshot_pg_loads_for_test();
    manager.redis.reset_account_hot_path_round_trips();
    for concurrency in [1usize, 16, 64] {
        let results = futures::future::join_all((0..concurrency).map(|_| {
            let manager = manager.clone();
            let config = config.clone();
            let pools = pools.clone();
            async move {
                assert!(
                    !manager
                        .has_eligible_pool_for_model(Platform::Claude, &config, "fable-5")
                        .await
                );
                for model in ["fable-5", "public-alias"] {
                    let mut route = test_route(model);
                    route.resolution.upstream_model = Some("fable-5".into());
                    route.resolution.source = Some("explicit".into());
                    let selection = manager
                        .select_pool_for_route_from_snapshot(
                            &pools,
                            &HashSet::new(),
                            &config,
                            &route,
                        )
                        .await;
                    assert!(selection.selected_pool.is_none());
                    assert_eq!(selection.availability.eligible_pools, 0);
                    assert!(!selection.availability.has_temporary_unavailable_pool());
                }
            }
        }))
        .await;
        assert_eq!(results.len(), concurrency);
    }
    assert_eq!(manager.static_pool_snapshot_pg_loads_for_test(), loads);
    assert_eq!(manager.redis.account_hot_path_round_trips(), 0);

    postgres
        .update_account_unmasked(
            pool_id,
            serde_json::from_value(
                serde_json::json!({"modelFilterMode":"allowlist","supportedModels":["fable-5"]}),
            )
            .unwrap(),
        )
        .await
        .unwrap()
        .unwrap();
    manager.invalidate_static_pool_snapshot();
    let refreshed = futures::future::join_all((0..64).map(|_| {
        let manager = manager.clone();
        let config = config.clone();
        async move {
            manager
                .has_eligible_pool_for_model(Platform::Claude, &config, "fable-5")
                .await
        }
    }))
    .await;
    assert!(refreshed.iter().all(|allowed| *allowed));
    assert_eq!(manager.static_pool_snapshot_pg_loads_for_test(), loads + 1);
    assert_eq!(manager.redis.account_hot_path_round_trips(), 0);
    postgres.drop_test_schema().await.unwrap();
}
