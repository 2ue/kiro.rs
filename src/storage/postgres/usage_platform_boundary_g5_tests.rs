use super::*;

fn config() -> Option<(Config, String)> {
    let url = crate::storage::integration_test_url("CLAUDE_POOL_TEST_POSTGRES_URL")?;
    let mut url = url::Url::parse(&url).unwrap();
    let application = format!("g5_boundary_{}", uuid::Uuid::new_v4().simple());
    let pairs = url
        .query_pairs()
        .filter(|(key, _)| key != "application_name")
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect::<Vec<_>>();
    url.set_query(None);
    url.query_pairs_mut()
        .extend_pairs(pairs)
        .append_pair("application_name", &application);
    let mut config = Config::default();
    config.postgres.url = Some(url.to_string());
    config.postgres.max_connections = 1;
    Some((config, application))
}

fn record(id: &str, platform: Platform, created_at: DateTime<Utc>) -> UsageRecord {
    serde_json::from_value(serde_json::json!({
        "id":id,"platform":platform,"createdAt":created_at.to_rfc3339(),
        "endpoint":"/shared/v1/messages","model":"shared-model","stream":false,
        "status":"success","usageSource":"upstream_metadata","totalInputTokens":100,
        "compatInputTokens":100,"billableInputTokens":100,"outputTokens":10,
        "cacheReadInputTokens":0,"cacheCreationInputTokens":0,
        "cacheCreation5mInputTokens":0,"cacheCreation1hInputTokens":0,
        "durationMs":100,"simulated":false,"externalAttempts":[],
        "requestApiKeyId":"shared-key","accountId":7,"accountName":"shared-account"
    }))
    .unwrap()
}

async fn independent_connection(store: &PostgresStore) -> PgConnection {
    let options = store.pool().connect_options();
    let mut connection = PgConnection::connect_with(options.as_ref()).await.unwrap();
    sqlx::query("SELECT set_config('search_path',$1,false)")
        .bind(store.test_schema.as_deref().unwrap())
        .execute(&mut connection)
        .await
        .unwrap();
    connection
}

async fn wait_for_blocked_backend(
    observer: &mut PgConnection,
    application: &str,
    blocker: i32,
) -> i32 {
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let pid: Option<i32> = sqlx::query_scalar(
                "SELECT pid FROM pg_stat_activity WHERE application_name=$1
                 AND $2=ANY(pg_blocking_pids(pid)) ORDER BY pid LIMIT 1",
            )
            .bind(application)
            .bind(blocker)
            .fetch_optional(&mut *observer)
            .await
            .unwrap();
            if let Some(pid) = pid {
                return pid;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the intended PostgreSQL lock wait must be observed")
}

async fn exporter_backend(observer: &mut PgConnection, application: &str) -> i32 {
    let pids: Vec<i32> = sqlx::query_scalar(
        "SELECT pid FROM pg_stat_activity WHERE application_name=$1
         AND state='idle in transaction' AND query='SELECT pg_export_snapshot()'",
    )
    .bind(application)
    .fetch_all(observer)
    .await
    .unwrap();
    assert_eq!(pids.len(), 1, "one owned exporter must hold the snapshot");
    pids[0]
}

async fn wait_for_backend_exit(observer: &mut PgConnection, pid: i32) {
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let alive: bool =
                sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pg_stat_activity WHERE pid=$1)")
                    .bind(pid)
                    .fetch_one(&mut *observer)
                    .await
                    .unwrap();
            if !alive {
                return;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the owned exporter connection must close after cancellation");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn g5_platform_snapshot_cancellation_closes_exporter_and_restores_gate_and_writer() {
    let Some((config, application)) = config() else {
        return;
    };
    let store = Arc::new(PostgresStore::connect_test(&config).await.unwrap());
    let usage = PostgresUsageStore::new(store.clone());
    usage
        .record(record("seed", Platform::Claude, Utc::now()))
        .await
        .unwrap();
    let mut observer = independent_connection(&store).await;
    let mut blocker = independent_connection(&store).await;
    let mut blocking = blocker.begin().await.unwrap();
    let blocker_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *blocking)
        .await
        .unwrap();
    sqlx::query("LOCK TABLE usage_platform_coverage IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *blocking)
        .await
        .unwrap();

    let mut readers = tokio::task::JoinSet::new();
    let reading = usage.clone();
    readers.spawn(async move {
        reading
            .platform_statistics(
                Platform::Claude,
                crate::usage::UsageStatisticsQuery::Summary {
                    high_cache_threshold: 500,
                },
            )
            .await
    });
    wait_for_blocked_backend(&mut observer, &application, blocker_pid).await;
    let exporter = exporter_backend(&mut observer, &application).await;
    assert_eq!(usage.snapshot_gate.available_permits(), 0);
    readers.abort_all();
    let aborted = readers.join_next().await.unwrap().unwrap_err();
    assert!(aborted.is_cancelled());
    wait_for_backend_exit(&mut observer, exporter).await;
    assert_eq!(usage.snapshot_gate.available_permits(), 1);
    blocking.rollback().await.unwrap();
    blocker.close().await.unwrap();

    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        usage.record(record("after-cancel", Platform::Gemini, Utc::now())),
    )
    .await
    .expect("the single-connection pool must allow a writer after cancellation")
    .unwrap();
    let recovered = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        usage.platform_statistics(
            Platform::Gemini,
            crate::usage::UsageStatisticsQuery::Summary {
                high_cache_threshold: 500,
            },
        ),
    )
    .await
    .expect("the snapshot gate must allow the next complete query")
    .unwrap();
    assert_eq!(recovered["totalRequests"], 1);
    assert_eq!(usage.summary(500).await.unwrap().total_requests, 2);
    observer.close().await.unwrap();
    store.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn g5_platform_overview_keeps_one_exported_snapshot_across_concurrent_write_and_coverage() {
    let Some((config, application)) = config() else {
        return;
    };
    let store = Arc::new(PostgresStore::connect_test(&config).await.unwrap());
    let usage = PostgresUsageStore::new(store.clone());
    let to = usage_rollup_bucket_start(Utc::now());
    let from = to - ChronoDuration::hours(2);
    let created_at = from + ChronoDuration::minutes(30);
    usage
        .record(record("before-snapshot", Platform::Claude, created_at))
        .await
        .unwrap();
    let coverage_before = usage.platform_coverage(Platform::Claude).await.unwrap();
    let spec = crate::usage::resolve_usage_overview_spec(
        Utc::now(),
        Some("UTC"),
        None,
        Some(&from.to_rfc3339()),
        Some(&to.to_rfc3339()),
        Some("hour"),
        Some(10),
    )
    .unwrap();
    let peer = Arc::new(
        PostgresStore::connect_test_peer(&config, &store)
            .await
            .unwrap(),
    );
    let peer_usage = PostgresUsageStore::new(peer.clone());
    let mut observer = independent_connection(&store).await;
    let mut blocker = independent_connection(&store).await;
    let mut blocking = blocker.begin().await.unwrap();
    let blocker_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *blocking)
        .await
        .unwrap();
    sqlx::query("LOCK TABLE usage_platform_coverage IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *blocking)
        .await
        .unwrap();
    let mut readers = tokio::task::JoinSet::new();
    let reading = usage.clone();
    let reading_spec = spec.clone();
    readers.spawn(async move {
        reading
            .platform_statistics(
                Platform::Claude,
                crate::usage::UsageStatisticsQuery::Overview { spec: reading_spec },
            )
            .await
    });
    wait_for_blocked_backend(&mut observer, &application, blocker_pid).await;
    let exporter = exporter_backend(&mut observer, &application).await;

    // The only pool connection is occupied by the blocked reader.
    peer_usage
        .record(record("after-snapshot", Platform::Claude, created_at))
        .await
        .unwrap();
    sqlx::query("UPDATE usage_platform_coverage SET generation=generation+1,source='g5_concurrent_snapshot' WHERE platform='claude'")
        .execute(&mut *blocking)
        .await
        .unwrap();
    blocking.commit().await.unwrap();
    blocker.close().await.unwrap();
    let result = tokio::time::timeout(std::time::Duration::from_secs(5), readers.join_next())
        .await
        .expect("overview must resume after the observed database barrier")
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(result["totals"]["all"]["requests"], 1);
    assert_eq!(result["coverage"]["generation"], coverage_before.generation);
    assert_eq!(result["coverage"]["source"], coverage_before.source);
    assert_eq!(result["topModels"][0]["requests"], 1);
    wait_for_backend_exit(&mut observer, exporter).await;

    let current = usage
        .platform_statistics(
            Platform::Claude,
            crate::usage::UsageStatisticsQuery::Overview { spec },
        )
        .await
        .unwrap();
    assert_eq!(current["totals"]["all"]["requests"], 2);
    assert_eq!(current["topModels"][0]["requests"], 2);
    assert_eq!(
        current["coverage"]["generation"],
        coverage_before.generation + 1
    );
    assert_eq!(current["coverage"]["source"], "g5_concurrent_snapshot");
    peer.pool().close().await;
    observer.close().await.unwrap();
    store.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn g5_platform_summary_watermark_rechecks_coverage_after_waiting_for_cleanup_guard() {
    let Some((config, application)) = config() else {
        return;
    };
    let store = Arc::new(PostgresStore::connect_test(&config).await.unwrap());
    let usage = PostgresUsageStore::new(store.clone());
    let cutoff = Utc::now() - ChronoDuration::hours(1);
    usage
        .record_batch(vec![
            record(
                "claude-peer",
                Platform::Claude,
                cutoff - ChronoDuration::minutes(1),
            ),
            record(
                "gemini-target",
                Platform::Gemini,
                cutoff - ChronoDuration::minutes(1),
            ),
        ])
        .await
        .unwrap();
    usage
        .validate_platform_summary_cleanup(Platform::Gemini)
        .await
        .unwrap();
    let mut observer = independent_connection(&store).await;
    let mut blocker = independent_connection(&store).await;
    let mut blocking = blocker.begin().await.unwrap();
    let blocker_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *blocking)
        .await
        .unwrap();
    acquire_usage_cleanup_commit_guard(&mut blocking)
        .await
        .unwrap();
    sqlx::query("UPDATE usage_platform_coverage SET totals_exact=FALSE,r6_source_exact=FALSE,generation=generation+1 WHERE platform='claude'")
        .execute(&mut *blocking)
        .await
        .unwrap();
    let mut workers = tokio::task::JoinSet::new();
    let advancing = usage.clone();
    workers.spawn(async move {
        advancing
            .advance_platform_cleanup_watermark_checked(Platform::Gemini, cutoff, true)
            .await
    });
    wait_for_blocked_backend(&mut observer, &application, blocker_pid).await;
    blocking.commit().await.unwrap();
    blocker.close().await.unwrap();
    let error = workers.join_next().await.unwrap().unwrap().unwrap_err();
    assert!(
        error
            .to_string()
            .contains("platform_statistics_history_incomplete"),
        "the checked watermark must validate the newly committed coverage, not only start validation: {error:#}"
    );
    assert!(
        usage
            .platform_cleanup_watermark(Platform::Gemini)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        usage
            .platform_cleanup_batch(Platform::Gemini, cutoff, 10, false, true)
            .await
            .unwrap_err()
            .to_string()
            .contains("platform_statistics_history_incomplete")
    );
    let active: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM usage_records WHERE deleted_at IS NULL")
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(active, 2);
    assert_eq!(usage.summary(500).await.unwrap().total_requests, 2);
    observer.close().await.unwrap();
    store.drop_test_schema().await.unwrap();
}
