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
    sqlx::query(
        "UPDATE usage_records SET deleted_at=now(), rollup_active=FALSE WHERE platform='gemini'",
    )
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
async fn structured_usage_write_keeps_fields_and_details_without_a_duplicate_record_blob() {
    let Some(config) = config() else { return };
    let store = Arc::new(PostgresStore::connect_test(&config).await.unwrap());
    let usage_store = PostgresUsageStore::new(store.clone());
    let billing = serde_json::json!({
        "rawUsage": {"totalInputTokens": 31, "inputTokens": 30, "billableInputTokens": 27, "outputTokens": 7},
        "rawCostUsage": {"totalInputTokens": 29, "inputTokens": 28, "billableInputTokens": 25, "outputTokens": 6},
        "shapedUsage": {"totalInputTokens": 32, "inputTokens": 31, "billableInputTokens": 28, "outputTokens": 8},
        "reportedUsage": {"totalInputTokens": 33, "inputTokens": 32, "billableInputTokens": 29, "outputTokens": 9},
        "rawCostUsd": 0.2,
        "shapedCostUsd": 0.22,
        "upliftedCostUsd": 0.25,
        "profitUsd": 0.05,
        "reportedCostUsd": 0.26,
        "billableCostUsd": 0.27,
        "costFloorDeltaUsd": 0.01,
        "costFloorApplied": true,
        "pricingAvailable": true,
        "pricingModel": "priced-model",
        "usageProjectionMode": "reported",
        "usageEstimated": false,
        "requestInputTokens": 29,
        "streamResponseMode": "buffered",
        "usageCandidatePath": "stream.usage",
        "bodyUsageProjectionApplied": true
    });
    let attempts = serde_json::json!([
        {"attempt": 1, "poolId": 93, "poolName": "target-ninety-three", "outboundModel": "outbound-model", "status": 429, "action": "retry", "durationMs": 9},
        {"attempt": 2, "poolId": 94, "poolName": "target-ninety-four", "outboundModel": "outbound-model", "status": 200, "action": "success", "durationMs": 22}
    ]);
    let mut value = serde_json::json!({
        "id": "structured-only-roundtrip",
        "createdAt": Utc::now().to_rfc3339(),
        "endpoint": "/claude/v1/messages",
        "stream": false,
        "model": "requested-model",
        "upstreamModel": "resolved-model",
        "externalOutboundModel": "outbound-model",
        "status": "success",
        "usageSource": "upstream_metadata",
        "durationMs": 44,
        "firstTokenLatencyMs": 12,
        "responseLatencyMs": 40,
        "simulated": false,
        "requestApiKeyId": "caller-key-8",
        "credentialId": 17,
        "credentialLabel": "credential-seventeen",
        "accountId": 93,
        "accountName": "target-ninety-three",
        "errorType": "upstream_error",
        "errorMessage": "upstream rejected request",
        "externalAttempts": attempts,
        "rawUsage": {"totalInputTokens": 31, "inputTokens": 30, "billableInputTokens": 27, "outputTokens": 7},
        "rawUpstreamUsage": {"prompt_tokens": 30, "completion_tokens": 7},
        "payloadBreakdown": {"input": {"text": 28, "cache": 3}},
        "payloadGuardReport": {"blocked": false, "checks": ["size", "shape"]},
        "accountBilling": billing
    });
    value.as_object_mut().unwrap().extend(
        serde_json::json!({
            "totalInputTokens": 31,
            "compatInputTokens": 29,
            "billableInputTokens": 27,
            "outputTokens": 7,
            "cacheReadInputTokens": 3,
            "cacheCreationInputTokens": 1,
            "cacheCreation5mInputTokens": 1,
            "cacheCreation1hInputTokens": 0,
            "estimatedCostUsd": 0.25,
            "originalCostUsd": 0.2
        })
        .as_object()
        .unwrap()
        .clone(),
    );
    let roundtrip_record: UsageRecord = serde_json::from_value(value).unwrap();

    usage_store.record(roundtrip_record.clone()).await.unwrap();
    let stamps = || {
        sqlx::query_as::<_, (String, String, String)>(
            "SELECT r.xmin::text,b.xmin::text,s.xmin::text FROM usage_records r
        JOIN usage_billing b ON b.request_id=r.id
        JOIN usage_token_snapshots s ON s.request_id=r.id AND s.basis='accountBilling.rawUsage'
        WHERE r.id='structured-only-roundtrip'",
        )
    };
    let initial = stamps().fetch_one(store.pool()).await.unwrap();
    usage_store.record(roundtrip_record.clone()).await.unwrap();
    assert_eq!(stamps().fetch_one(store.pool()).await.unwrap(), initial);
    let mut moved = roundtrip_record.clone();
    moved.account_id = Some(94);
    usage_store.record(moved).await.unwrap();
    let changed = stamps().fetch_one(store.pool()).await.unwrap();
    assert_ne!(changed.0, initial.0);
    assert_eq!((&changed.1, &changed.2), (&initial.1, &initial.2));
    let mut detail = roundtrip_record.clone();
    detail.account_billing.as_mut().unwrap().raw_cost_usd = 0.75;
    detail.payload_guard_report = None;
    usage_store.record(detail).await.unwrap();
    assert_ne!(stamps().fetch_one(store.pool()).await.unwrap().1, initial.1);
    usage_store.record(roundtrip_record).await.unwrap();

    let stored: (Option<serde_json::Value>, i16, i64, i64, i64) = sqlx::query_as(
        "SELECT data, structured_version, target_id, credential_id, (SELECT COUNT(*) FROM usage_attempts WHERE request_id=usage_records.id) FROM usage_records WHERE id='structured-only-roundtrip'",
    )
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert!(
        stored.0.is_none(),
        "new writes must not persist a full JSON copy"
    );
    assert_eq!(stored.1, 1);
    assert_eq!((stored.2, stored.3, stored.4), (93, 17, 2));

    let token_rows: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM usage_token_snapshots WHERE request_id='structured-only-roundtrip'",
    )
    .fetch_one(store.pool())
    .await
    .unwrap();
    let artifact_rows: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM usage_artifacts WHERE request_id='structured-only-roundtrip'",
    )
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(token_rows, 5);
    assert_eq!(artifact_rows, 3);

    let page = usage_store
        .query_page(
            UsageRecordQuery {
                account_id: Some(93),
                ..UsageRecordQuery::default()
            },
            1,
            10,
        )
        .await
        .unwrap();
    assert_eq!(page.records.len(), 1);
    assert_eq!(page.records[0].credential_id, Some(17));
    assert_eq!(page.records[0].account_id, Some(93));
    assert_eq!(page.records[0].external_attempts.len(), 2);
    assert_eq!(
        page.records[0].error_type.as_deref(),
        Some("upstream_error")
    );
    assert!(page.records[0].raw_upstream_error.is_none());
    let billing = page.records[0].account_billing.as_ref().unwrap();
    assert_eq!(billing.raw_usage.input_tokens, 30);
    assert_eq!(billing.raw_cost_usage.input_tokens, 28);
    assert_eq!(billing.shaped_usage.input_tokens, 31);
    assert_eq!(billing.reported_usage.input_tokens, 32);
    assert_eq!(billing.request_input_tokens, Some(29));
    assert_eq!(billing.stream_response_mode.as_deref(), Some("buffered"));
    assert_eq!(
        billing.usage_candidate_path.as_deref(),
        Some("stream.usage")
    );
    assert!(billing.body_usage_projection_applied);
    assert!(billing.raw_cost_present);
    assert!(billing.reported_cost_present);
    assert!(billing.raw_cost_usage_present);
    assert_eq!(
        page.records[0].payload_breakdown,
        Some(serde_json::json!({"input": {"text": 28, "cache": 3}}))
    );
    assert_eq!(
        page.records[0].payload_guard_report,
        Some(serde_json::json!({"blocked": false, "checks": ["size", "shape"]}))
    );

    let mut missing_cost_presence = record(
        "structured-only-missing-cost-presence",
        Platform::Claude,
        Utc::now(),
        44,
        0,
    );
    missing_cost_presence.account_id = Some(95);
    missing_cost_presence.account_name = Some("target-ninety-five".to_string());
    missing_cost_presence.account_billing = Some(
        serde_json::from_value(serde_json::json!({
            "rawUsage": {"totalInputTokens": 8, "inputTokens": 8},
            "shapedUsage": {"totalInputTokens": 9, "inputTokens": 9},
            "reportedUsage": {"totalInputTokens": 10, "inputTokens": 10},
            "pricingAvailable": true,
            "usageProjectionMode": "off"
        }))
        .unwrap(),
    );
    usage_store.record(missing_cost_presence).await.unwrap();
    let missing_page = usage_store
        .query_page(
            UsageRecordQuery {
                account_id: Some(95),
                ..UsageRecordQuery::default()
            },
            1,
            10,
        )
        .await
        .unwrap();
    let missing_billing = missing_page.records[0].account_billing.as_ref().unwrap();
    assert!(!missing_billing.raw_cost_present);
    assert!(!missing_billing.reported_cost_present);
    assert!(!missing_billing.raw_cost_usage_present);
    let missing_snapshot_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM usage_token_snapshots WHERE request_id='structured-only-missing-cost-presence'",
    )
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(missing_snapshot_count, 3);

    store.drop_test_schema().await.unwrap();
}

#[tokio::test]
async fn usage_backfill_validates_identity_resumes_locked_history_and_never_recounts() {
    let Some(mut config) = config() else { return };
    config.postgres.max_connections = 3;
    let store = Arc::new(PostgresStore::connect_test(&config).await.unwrap());
    let usage = PostgresUsageStore::new(store.clone());
    let now = Utc::now();
    let a = record("a", Platform::Claude, now, 50, 8);
    let b = record("b", Platform::Gemini, now, 99, 15);
    usage
        .record_batch(vec![a.clone(), b.clone()])
        .await
        .unwrap();
    let mut old_a = serde_json::to_value(&a).unwrap();
    old_a.as_object_mut().unwrap().remove("platform");
    old_a["credentialId"] = serde_json::json!(17);
    old_a["externalAttempts"] = serde_json::json!([
        {"attempt":1,"poolId":7,"poolName":"pool-7","status":200,"action":"success","durationMs":42}
    ]);
    let mut old_b = serde_json::to_value(&b).unwrap();
    old_b["id"] = serde_json::json!("a");
    sqlx::query(
        "UPDATE usage_records SET structured_version=0,detail_digest=NULL,
        target_id=NULL,data=CASE WHEN id='a' THEN $1::jsonb ELSE $2::jsonb END",
    )
    .bind(&old_a)
    .bind(&old_b)
    .execute(store.pool())
    .await
    .unwrap();
    sqlx::query("UPDATE usage_records SET deleted_at=now() WHERE id='b'")
        .execute(store.pool())
        .await
        .unwrap();
    let err = usage.backfill_structured_usage(10).await.unwrap_err();
    assert!(err.to_string().contains("请求 ID 不匹配"), "{err}");
    let pending = || {
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM usage_records WHERE structured_version=0 AND data IS NOT NULL",
        )
    };
    assert_eq!(pending().fetch_one(store.pool()).await.unwrap(), 2);
    sqlx::query("UPDATE usage_records SET data=$1 WHERE id='b'")
        .bind(serde_json::to_value(b).unwrap())
        .execute(store.pool())
        .await
        .unwrap();
    let mut blocker = store.pool().begin().await.unwrap();
    sqlx::query("SELECT id FROM usage_records WHERE id='b' FOR UPDATE")
        .fetch_one(&mut *blocker)
        .await
        .unwrap();
    let err = usage.backfill_structured_usage(1).await.unwrap_err();
    assert!(err.to_string().contains("锁定"), "{err}");
    assert_eq!(pending().fetch_one(store.pool()).await.unwrap(), 1);
    blocker.rollback().await.unwrap();
    assert_eq!(usage.backfill_structured_usage(1).await.unwrap(), 1);
    assert_eq!(usage.backfill_structured_usage(1).await.unwrap(), 0);
    let rows: Vec<(String, bool, bool, i64, bool, bool)> = sqlx::query_as(
        "SELECT id,legacy_platform_present,deleted_at IS NOT NULL,target_id,
        data IS NULL,octet_length(detail_digest)=32 FROM usage_records ORDER BY id",
    )
    .fetch_all(store.pool())
    .await
    .unwrap();
    assert_eq!(
        rows,
        vec![
            ("a".into(), false, false, 7, true, true),
            ("b".into(), true, true, 7, true, true)
        ]
    );
    let page = usage
        .query_page(UsageRecordQuery::default(), 1, 10)
        .await
        .unwrap();
    assert_eq!(page.records.len(), 1);
    assert_eq!(page.records[0].credential_id, Some(17));
    assert_eq!(page.records[0].external_attempts.len(), 1);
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
    sqlx::query(
        "UPDATE usage_records SET legacy_platform_present=false,platform_rollup_generation=0",
    )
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
