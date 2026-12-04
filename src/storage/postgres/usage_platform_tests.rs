use super::*;

fn config() -> Option<Config> {
    let mut config = Config::default();
    config.postgres.url = Some(crate::storage::integration_test_url(
        "CLAUDE_POOL_TEST_POSTGRES_URL",
    )?);
    Some(config)
}
fn record(
    id: &str,
    platform: Platform,
    created_at: DateTime<Utc>,
    duration: u64,
    cache: i32,
) -> UsageRecord {
    serde_json::from_value(serde_json::json!({
        "id":id,"platform":platform,"createdAt":created_at.to_rfc3339(),"endpoint":"/shared/v1/messages","model":"shared-model",
        "stream":false,"status":"success","usageSource":"upstream_metadata","totalInputTokens":100,"compatInputTokens":100,
        "billableInputTokens":100,"outputTokens":10,"cacheReadInputTokens":cache,"cacheCreationInputTokens":0,
        "cacheCreation5mInputTokens":0,"cacheCreation1hInputTokens":0,"durationMs":duration,"simulated":false,
        "externalAttempts":[],"requestApiKeyId":"shared-key","accountId":7,"accountName":"shared-account"
    })).unwrap()
}

#[test]
fn platform_sql_targets_are_fixed_isolated_and_preserve_global_bytes() {
    let sql = "SELECT * FROM usage_rollup_totals t JOIN usage_rollup_time_buckets b USING(dimension) JOIN usage_cache_read_totals c ON true JOIN usage_cache_read_rollup_time_buckets d ON true JOIN usage_duration_rollup_time_buckets e ON true";
    assert_eq!(UsageRollupTarget::Global.sql(sql), sql);
    let gemini = UsageRollupTarget::Platform(Platform::Gemini).sql(sql);
    for table in USAGE_PLATFORM_TABLES {
        assert!(gemini.contains(&format!("{table}_p_gemini")));
    }
    assert!(!gemini.contains("_p_claude"));
}

#[tokio::test]
async fn platform_statistics_dual_write_update_retention_and_summary_reset_are_isolated() {
    let Some(config) = config() else { return };
    let store = Arc::new(PostgresStore::connect_test(&config).await.unwrap());
    let usage = PostgresUsageStore::new(store.clone());
    let old = Utc::now() - ChronoDuration::hours(3);
    usage
        .record_batch(vec![
            record("claude-history", Platform::Claude, old, 900, 1000),
            record("gemini-old", Platform::Gemini, old, 300, 500),
        ])
        .await
        .unwrap();
    assert_eq!(
        usage
            .for_platform(Platform::Claude)
            .summary(600)
            .await
            .unwrap()
            .total_requests,
        1
    );
    assert_eq!(
        usage
            .for_platform(Platform::Gemini)
            .summary(600)
            .await
            .unwrap()
            .high_cache_requests,
        0
    );
    assert_eq!(usage.summary(600).await.unwrap().total_requests, 2);
    usage
        .record(record("gemini-old", Platform::Gemini, old, 100, 800))
        .await
        .unwrap();
    let max:i64=sqlx::query_scalar("SELECT duration_ms_max FROM usage_rollup_totals_p_gemini WHERE dimension='global' AND dimension_key='all'").fetch_one(store.pool()).await.unwrap();
    assert_eq!(max, 100);
    usage
        .record(record("gemini-old", Platform::Claude, old, 200, 900))
        .await
        .unwrap();
    assert_eq!(
        usage
            .for_platform(Platform::Gemini)
            .summary(600)
            .await
            .unwrap()
            .total_requests,
        0
    );
    assert_eq!(
        usage
            .for_platform(Platform::Claude)
            .summary(600)
            .await
            .unwrap()
            .total_requests,
        2
    );
    usage
        .record(record("gemini-purge", Platform::Gemini, old, 400, 700))
        .await
        .unwrap();
    sqlx::query("DELETE FROM usage_records WHERE id='claude-history'")
        .execute(store.pool())
        .await
        .unwrap();
    sqlx::query("UPDATE usage_records SET deleted_at=now() WHERE platform='gemini'")
        .execute(store.pool())
        .await
        .unwrap();
    usage
        .validate_platform_summary_cleanup(Platform::Gemini)
        .await
        .unwrap();
    usage
        .reset_usage_rollups_for_platform(Platform::Gemini)
        .await
        .unwrap();
    assert_eq!(
        usage
            .for_platform(Platform::Claude)
            .summary(600)
            .await
            .unwrap()
            .total_requests,
        2,
        "other platform retains detail-free historical rollup"
    );
    assert_eq!(
        usage
            .for_platform(Platform::Gemini)
            .summary(600)
            .await
            .unwrap()
            .total_requests,
        0
    );
    assert_eq!(usage.summary(600).await.unwrap().total_requests, 2);
    store.drop_test_schema().await.unwrap();
}

#[tokio::test]
async fn platform_history_incomplete_returns_error_without_mutating_other_authorities() {
    let Some(config) = config() else { return };
    let store = Arc::new(PostgresStore::connect_test(&config).await.unwrap());
    let usage = PostgresUsageStore::new(store.clone());
    usage
        .record(record("retained", Platform::Claude, Utc::now(), 100, 0))
        .await
        .unwrap();
    sqlx::query("UPDATE usage_platform_coverage SET totals_exact=FALSE,r6_source_exact=FALSE,exact_from=now()").execute(store.pool()).await.unwrap();
    let error = usage
        .for_platform(Platform::Gemini)
        .summary(500)
        .await
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("platform_statistics_history_incomplete")
    );
    assert!(
        usage
            .validate_platform_summary_cleanup(Platform::Gemini)
            .await
            .is_err()
    );
    assert!(
        usage
            .reset_usage_rollups_for_platform(Platform::Gemini)
            .await
            .is_err()
    );
    assert_eq!(usage.summary(500).await.unwrap().total_requests, 1);
    store.drop_test_schema().await.unwrap();
}

#[tokio::test]
async fn retained_history_reconcile_includes_soft_tombstones_and_rejects_missing_history() {
    let Some(config) = config() else { return };
    let store = Arc::new(PostgresStore::connect_test(&config).await.unwrap());
    let usage = PostgresUsageStore::new(store.clone());
    usage
        .record_batch(vec![
            record("legacy-claude", Platform::Claude, Utc::now(), 100, 0),
            record("legacy-gemini", Platform::Gemini, Utc::now(), 300, 700),
        ])
        .await
        .unwrap();
    sqlx::query("UPDATE usage_records SET deleted_at=now() WHERE id='legacy-claude'")
        .execute(store.pool())
        .await
        .unwrap();
    usage
        .initialize_platform_rollups_from_retained_history()
        .await
        .unwrap();
    assert!(
        usage
            .platform_coverage(Platform::Claude)
            .await
            .unwrap()
            .totals_exact
    );
    assert_eq!(
        usage
            .for_platform(Platform::Claude)
            .summary(500)
            .await
            .unwrap()
            .total_requests,
        1
    );
    sqlx::query("DELETE FROM usage_records WHERE id='legacy-claude'")
        .execute(store.pool())
        .await
        .unwrap();
    assert!(
        usage
            .initialize_platform_rollups_from_retained_history()
            .await
            .is_err()
    );
    assert_eq!(
        usage
            .for_platform(Platform::Claude)
            .summary(500)
            .await
            .unwrap()
            .total_requests,
        1,
        "failed rebuild rolls back"
    );
    store.drop_test_schema().await.unwrap();
}

#[tokio::test]
async fn claude_baseline_seed_preserves_legacy_r6_platform_provenance_and_checks_proof() {
    let Some(config) = config() else { return };
    let store = Arc::new(PostgresStore::connect_test(&config).await.unwrap());
    let usage = PostgresUsageStore::new(store.clone());
    usage
        .record(record(
            "old-json",
            Platform::Claude,
            Utc::now() - ChronoDuration::hours(1),
            100,
            0,
        ))
        .await
        .unwrap();
    sqlx::query("UPDATE usage_records SET data=data-'platform',platform_rollup_generation=0")
        .execute(store.pool())
        .await
        .unwrap();
    sqlx::query("DELETE FROM usage_rollup_totals WHERE dimension='platform'")
        .execute(store.pool())
        .await
        .unwrap();
    sqlx::query("DELETE FROM usage_rollup_time_buckets WHERE dimension='platform'")
        .execute(store.pool())
        .await
        .unwrap();
    assert!(
        usage
            .initialize_platform_rollups_from_claude_baseline("")
            .await
            .is_err()
    );
    usage
        .initialize_platform_rollups_from_claude_baseline("synthetic reviewed pre-Gemini baseline")
        .await
        .unwrap();
    assert_eq!(
        usage
            .for_platform(Platform::Claude)
            .summary(500)
            .await
            .unwrap()
            .total_requests,
        1
    );
    usage
        .reset_usage_rollups_for_platform(Platform::Gemini)
        .await
        .unwrap();
    let r6: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM usage_rollup_totals WHERE dimension='platform'")
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(
        r6, 0,
        "new cross Claude history must not backfill old R6 platform bucket"
    );
    store.drop_test_schema().await.unwrap();
}

#[tokio::test]
async fn platform_statistics_small_pool_concurrency_leaves_writer_progress() {
    let Some(mut config) = config() else { return };
    for pool_size in [1, 2, 3] {
        config.postgres.max_connections = pool_size;
        let store = Arc::new(PostgresStore::connect_test(&config).await.unwrap());
        let usage = PostgresUsageStore::new(store.clone());
        usage
            .record(record("seed", Platform::Claude, Utc::now(), 10, 0))
            .await
            .unwrap();
        let run = async {
            let mut reads = tokio::task::JoinSet::new();
            for index in 0..pool_size.max(2) {
                let usage = usage.clone();
                reads.spawn(async move {
                    let platform = if index % 2 == 0 {
                        Platform::Claude
                    } else {
                        Platform::Gemini
                    };
                    usage
                        .platform_statistics(
                            platform,
                            crate::usage::UsageStatisticsQuery::Summary {
                                high_cache_threshold: 500,
                            },
                        )
                        .await
                });
            }
            let writer = usage.record(record("writer", Platform::Gemini, Utc::now(), 20, 0));
            writer.await.unwrap();
            while let Some(result) = reads.join_next().await {
                assert!(result.unwrap().unwrap().get("coverage").is_some());
            }
        };
        tokio::time::timeout(std::time::Duration::from_secs(10), run)
            .await
            .expect("platform reads must not consume the pool while exporting snapshots");
        assert_eq!(usage.summary(500).await.unwrap().total_requests, 2);
        store.drop_test_schema().await.unwrap();
    }
}

#[tokio::test]
async fn platform_schema_compatibility_rejects_missing_leaf_view_and_coverage_constraint() {
    let Some(config) = config() else { return };
    let store = PostgresStore::connect_test(&config).await.unwrap();
    store
        .verify_required_schema_compatibility(false)
        .await
        .unwrap();
    for (sql, expected) in [
        ("DROP VIEW usage_records_p_gemini", "usage_records_p_gemini"),
        (
            "DROP VIEW usage_platform_cache_read_totals; DROP TABLE usage_cache_read_totals_p_gemini",
            "usage_cache_read_totals_p_gemini",
        ),
        (
            "ALTER TABLE usage_platform_coverage DROP CONSTRAINT usage_platform_coverage_platform_check",
            "usage_platform_coverage.platform_check",
        ),
    ] {
        let mut tx = store.pool().begin().await.unwrap();
        execute_sql_statements_in_tx(&mut tx, sql).await.unwrap();
        tx.commit().await.unwrap();
        let error = store
            .verify_required_schema_compatibility(false)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains(expected), "{error}");
        let mut tx = store.pool().begin().await.unwrap();
        execute_sql_statements_in_tx(
            &mut tx,
            include_str!("sql/migrations/usage_platform_rollups_v1.sql"),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        if sql.contains("DROP CONSTRAINT") {
            sqlx::query("ALTER TABLE usage_platform_coverage ADD CONSTRAINT usage_platform_coverage_platform_check CHECK(platform IN ('claude','gemini'))").execute(store.pool()).await.unwrap();
        }
        store
            .verify_required_schema_compatibility(false)
            .await
            .unwrap();
    }
    store.drop_test_schema().await.unwrap();
}

#[tokio::test]
async fn platform_legacy_update_future_record_preserves_suffix_boundary_and_generation() {
    let Some(config) = config() else { return };
    let store = Arc::new(PostgresStore::connect_test(&config).await.unwrap());
    let usage = PostgresUsageStore::new(store.clone());
    let future = Utc::now() + ChronoDuration::days(2);
    usage
        .record(record("legacy-future", Platform::Claude, future, 10, 0))
        .await
        .unwrap();
    sqlx::query("UPDATE usage_records SET platform_rollup_generation=0 WHERE id='legacy-future'")
        .execute(store.pool())
        .await
        .unwrap();
    let before = usage.platform_coverage(Platform::Claude).await.unwrap();
    usage
        .record(record("legacy-future", Platform::Claude, future, 20, 0))
        .await
        .unwrap();
    let after = usage.platform_coverage(Platform::Claude).await.unwrap();
    assert!(!after.totals_exact);
    assert!(after.exact_from > future);
    assert!(after.generation > before.generation);
    store.drop_test_schema().await.unwrap();
}

#[tokio::test]
async fn platform_conversation_retention_prunes_same_keys_from_both_leaves() {
    let Some(config) = config() else { return };
    let store = Arc::new(PostgresStore::connect_test(&config).await.unwrap());
    let usage = PostgresUsageStore::new(store.clone());
    for platform in Platform::ALL {
        let mut item =
            serde_json::to_value(record(platform.as_str(), platform, Utc::now(), 10, 0)).unwrap();
        item["conversationId"] = serde_json::json!("shared-conversation");
        usage
            .record(serde_json::from_value(item).unwrap())
            .await
            .unwrap();
    }
    sqlx::query("UPDATE usage_rollup_totals SET updated_at=now()-interval '3 days' WHERE dimension='conversation'").execute(store.pool()).await.unwrap();
    assert!(
        usage
            .delete_stale_conversation_rollups(std::time::Duration::from_secs(86400), 10)
            .await
            .unwrap()
            > 0
    );
    for target in [
        UsageRollupTarget::Global,
        UsageRollupTarget::Platform(Platform::Claude),
        UsageRollupTarget::Platform(Platform::Gemini),
    ] {
        let count: i64 = sqlx::query_scalar(&format!(
            "SELECT COUNT(*) FROM {} WHERE dimension='conversation'",
            target.table("usage_rollup_totals")
        ))
        .fetch_one(store.pool())
        .await
        .unwrap();
        assert_eq!(count, 0);
    }
    usage
        .initialize_platform_rollups_from_retained_history()
        .await
        .unwrap();
    for platform in Platform::ALL {
        usage
            .reset_usage_rollups_for_platform(platform)
            .await
            .unwrap();
    }
    for target in [
        UsageRollupTarget::Global,
        UsageRollupTarget::Platform(Platform::Claude),
        UsageRollupTarget::Platform(Platform::Gemini),
    ] {
        let count: i64 = sqlx::query_scalar(&format!(
            "SELECT COUNT(*) FROM {} WHERE dimension='conversation'",
            target.table("usage_rollup_totals")
        ))
        .fetch_one(store.pool())
        .await
        .unwrap();
        assert_eq!(
            count, 0,
            "replay must retain the conversation pruning policy"
        );
    }
    store.drop_test_schema().await.unwrap();
}

#[tokio::test]
async fn platform_maintenance_invalidates_reads_until_explicit_reconciliation() {
    let Some(config) = config() else { return };
    let store = Arc::new(PostgresStore::connect_test(&config).await.unwrap());
    let usage = PostgresUsageStore::new(store.clone());
    usage
        .record(record("maintenance", Platform::Claude, Utc::now(), 10, 0))
        .await
        .unwrap();
    usage.rebuild_usage_route_dimensions().await.unwrap();
    let coverage = usage.platform_coverage(Platform::Claude).await.unwrap();
    assert!(!coverage.totals_exact);
    assert_eq!(coverage.source, "route_dimensions_maintenance");
    assert!(
        usage
            .for_platform(Platform::Claude)
            .validate_scoped_coverage(Some(Utc::now()), false)
            .await
            .is_err()
    );
    usage
        .initialize_platform_rollups_from_retained_history()
        .await
        .unwrap();
    assert!(
        usage
            .platform_coverage(Platform::Claude)
            .await
            .unwrap()
            .totals_exact
    );
    store.drop_test_schema().await.unwrap();
}

#[test]
fn platform_sql_rewrites_table_identifiers_without_changing_usage_metric_aliases() {
    let sql = "SELECT raw_usage_records, reported_usage_records FROM usage_records WHERE EXISTS (SELECT 1 FROM usage_rollup_totals)";
    let scoped = replace_sql_identifier(sql, "usage_records", "usage_records_p_gemini");
    assert_eq!(
        scoped,
        "SELECT raw_usage_records, reported_usage_records FROM usage_records_p_gemini WHERE EXISTS (SELECT 1 FROM usage_rollup_totals)"
    );
    let target = UsageRollupTarget::Platform(Platform::Gemini).sql(&scoped);
    assert!(target.contains("usage_rollup_totals_p_gemini"));
    assert!(target.contains("raw_usage_records, reported_usage_records"));
}

async fn coverage_probe_connection(store: &PostgresStore) -> PgConnection {
    let options = store.pool().connect_options();
    let mut connection = PgConnection::connect_with(options.as_ref()).await.unwrap();
    sqlx::query("SELECT set_config('search_path',$1,false)")
        .bind(store.test_schema.as_deref().unwrap())
        .execute(&mut connection)
        .await
        .unwrap();
    connection
}

async fn install_coverage_read_probe(store: &PostgresStore) {
    let mut tx = store.pool().begin().await.unwrap();
    sqlx::raw_sql(
        "ALTER TABLE usage_platform_coverage RENAME TO usage_platform_coverage_authority;
         CREATE FUNCTION g5_coverage_read_marker() RETURNS boolean
         LANGUAGE plpgsql VOLATILE AS $$
         BEGIN
             PERFORM set_config('g5.coverage_reads',
                 (COALESCE(NULLIF(current_setting('g5.coverage_reads',TRUE),''),'0')::bigint+1)::text,
                 FALSE);
             RETURN TRUE;
         END
         $$;
         CREATE VIEW usage_platform_coverage AS
         SELECT * FROM usage_platform_coverage_authority
         WHERE g5_coverage_read_marker()",
    )
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
}

async fn coverage_read_count(store: &PostgresStore) -> i64 {
    sqlx::query_scalar(
        "SELECT COALESCE(NULLIF(current_setting('g5.coverage_reads',TRUE),''),'0')::bigint",
    )
    .fetch_one(store.pool())
    .await
    .unwrap()
}

#[tokio::test]
async fn g5_platform_snapshot_coverage_reuses_one_read_across_clones_without_caching_live_scope() {
    let Some(mut config) = config() else { return };
    config.postgres.max_connections = 1;
    let store = Arc::new(PostgresStore::connect_test(&config).await.unwrap());
    let usage = PostgresUsageStore::new(store.clone());
    install_coverage_read_probe(&store).await;
    let mut observer = coverage_probe_connection(&store).await;
    let mut exporter = coverage_probe_connection(&store).await;
    let mut authority = exporter.begin().await.unwrap();
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *authority)
        .await
        .unwrap();
    let snapshot: String = sqlx::query_scalar("SELECT pg_export_snapshot()")
        .fetch_one(&mut *authority)
        .await
        .unwrap();
    let mut scoped = usage.for_platform(Platform::Gemini);
    scoped.read_snapshot = Some(snapshot);
    let before = coverage_read_count(&store).await;
    let first = scoped.platform_coverage(Platform::Gemini).await.unwrap();
    let after_first = coverage_read_count(&store).await;
    assert!(
        after_first > before,
        "the probe must observe a real PostgreSQL coverage read"
    );
    sqlx::query("UPDATE usage_platform_coverage_authority SET generation=generation+1 WHERE platform='gemini'")
        .execute(&mut observer)
        .await
        .unwrap();
    let cloned = scoped.clone();
    let from = Some(Utc::now());
    for index in 0..256 {
        let reading = if index % 2 == 0 { &scoped } else { &cloned };
        assert_eq!(
            reading
                .platform_coverage(Platform::Gemini)
                .await
                .unwrap()
                .generation,
            first.generation
        );
        reading.validate_scoped_coverage(from, false).await.unwrap();
    }
    assert_eq!(
        coverage_read_count(&store).await,
        after_first,
        "immutable snapshot prechecks must not open repeated coverage transactions"
    );
    let mut query = store.pool().begin().await.unwrap();
    scoped.configure_statistics_read(&mut query).await.unwrap();
    query.commit().await.unwrap();
    assert!(
        coverage_read_count(&store).await > after_first,
        "the actual query transaction must still read and validate coverage"
    );
    authority.commit().await.unwrap();
    exporter.close().await.unwrap();

    let live = usage.for_platform(Platform::Gemini);
    let current = live.platform_coverage(Platform::Gemini).await.unwrap();
    assert_eq!(current.generation, first.generation + 1);
    assert!(live.snapshot_coverage.get().is_none());
    sqlx::query("UPDATE usage_platform_coverage_authority SET generation=generation+1,totals_exact=FALSE WHERE platform='gemini'")
        .execute(&mut observer)
        .await
        .unwrap();
    assert_eq!(
        live.platform_coverage(Platform::Gemini)
            .await
            .unwrap()
            .generation,
        first.generation + 2
    );
    assert!(live.validate_scoped_coverage(None, false).await.is_err());
    assert!(live.snapshot_coverage.get().is_none());
    observer.close().await.unwrap();
    store.drop_test_schema().await.unwrap();
}

#[tokio::test]
async fn g5_platform_dashboard_small_pools_return_nonempty_isolated_counts_with_bounded_coverage_reads()
 {
    let Some(mut config) = config() else { return };
    for pool_size in [1, 2, 3] {
        config.postgres.max_connections = pool_size;
        let store = Arc::new(PostgresStore::connect_test(&config).await.unwrap());
        let usage = PostgresUsageStore::new(store.clone());
        let time = usage_rollup_bucket_start(Utc::now()) - ChronoDuration::minutes(30);
        let mut rows = Vec::new();
        for (platform, count) in [(Platform::Claude, 2), (Platform::Gemini, 3)] {
            for index in 0..count {
                let mut item = record(
                    &format!("{}-{index}", platform.as_str()),
                    platform,
                    time,
                    100,
                    0,
                );
                item.model = format!("{}-dashboard-model", platform.as_str());
                rows.push(item);
            }
        }
        usage.record_batch(rows).await.unwrap();
        if pool_size == 1 {
            install_coverage_read_probe(&store).await;
        }
        for (platform, expected) in [(Platform::Claude, 2), (Platform::Gemini, 3)] {
            let before = if pool_size == 1 {
                coverage_read_count(&store).await
            } else {
                0
            };
            let result = tokio::time::timeout(
                std::time::Duration::from_secs(20),
                usage.platform_statistics(
                    platform,
                    crate::usage::UsageStatisticsQuery::Dashboard {
                        timezone: Some("UTC".into()),
                        high_cache_threshold: 500,
                    },
                ),
            )
            .await
            .expect("the complete platform dashboard must fit the unchanged HTTP deadline")
            .unwrap();
            if pool_size == 1 {
                let reads = coverage_read_count(&store).await - before;
                assert!(
                    reads > 0 && reads <= 64,
                    "pool {pool_size} {platform:?}: coverage SELECTs must stay bounded, got {reads}"
                );
            }
            assert_eq!(result["platform"], serde_json::json!(platform));
            let windows = result["windows"].as_array().unwrap();
            let last24h = windows
                .iter()
                .find(|window| window["key"] == "last24h")
                .unwrap();
            assert_eq!(last24h["summary"]["totalRequests"], expected);
            let models = result["top"]["models"].as_array().unwrap();
            assert_eq!(models.len(), 1);
            assert_eq!(
                models[0]["key"],
                format!("{}-dashboard-model", platform.as_str())
            );
            assert_eq!(models[0]["requests"], expected);
            let hourly: u64 = result["series"]["hourly24h"]
                .as_array()
                .unwrap()
                .iter()
                .map(|point| point["requests"].as_u64().unwrap())
                .sum();
            assert_eq!(hourly, expected);
            assert!(
                usage.snapshot_coverage.get().is_none(),
                "a request must not cache coverage on the long-lived store"
            );
        }
        store.drop_test_schema().await.unwrap();
    }
}
