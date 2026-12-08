use super::*;

fn config() -> Option<Config> {
    let mut config = Config::default();
    config.postgres.url = Some(crate::storage::integration_test_url(
        "CLAUDE_POOL_TEST_POSTGRES_URL",
    )?);
    Some(config)
}

fn record(id: &str, platform: Platform, time: DateTime<Utc>) -> UsageRecord {
    serde_json::from_value(serde_json::json!({
        "platform": platform, "id": id, "createdAt": time.to_rfc3339(),
        "endpoint": "/claude/v1/messages", "stream": false, "model": "shared-model",
        "accountId": 7, "credentialId": 7, "requestApiKeyId": "shared-key",
        "status": "success", "usageSource": "upstream_metadata",
        "totalInputTokens": 10, "compatInputTokens": 10, "billableInputTokens": 10,
        "outputTokens": 2, "cacheReadInputTokens": 0, "cacheCreationInputTokens": 0,
        "cacheCreation5mInputTokens": 0, "cacheCreation1hInputTokens": 0,
        "durationMs": 30, "simulated": false, "externalAttempts": []
    }))
    .unwrap()
}

#[tokio::test]
async fn postgres_platform_cleanup_isolates_same_dimensions_and_none_keeps_global_behavior() {
    let Some(config) = config() else { return };
    let store = Arc::new(PostgresStore::connect_test(&config).await.unwrap());
    let usage = PostgresUsageStore::new(store.clone());
    let cutoff = Utc::now() - chrono::Duration::hours(1);
    usage
        .record_batch(vec![
            record(
                "claude-old",
                Platform::Claude,
                cutoff - chrono::Duration::minutes(1),
            ),
            record(
                "gemini-old",
                Platform::Gemini,
                cutoff - chrono::Duration::minutes(1),
            ),
            record(
                "gemini-new",
                Platform::Gemini,
                cutoff + chrono::Duration::minutes(1),
            ),
        ])
        .await
        .unwrap();
    assert_eq!(
        usage
            .preview_platform_cleanup(Platform::Gemini, cutoff, false)
            .await
            .unwrap()
            .matched_rows,
        1
    );
    assert_eq!(
        usage
            .platform_cleanup_batch_preserving_summary(Platform::Gemini, cutoff, 10, false)
            .await
            .unwrap()
            .processed_rows,
        1
    );
    let active: Vec<String> =
        sqlx::query_scalar("SELECT id FROM usage_records WHERE deleted_at IS NULL ORDER BY id")
            .fetch_all(store.pool())
            .await
            .unwrap();
    assert_eq!(active, vec!["claude-old", "gemini-new"]);
    assert_eq!(
        usage.summary(500).await.unwrap().total_requests,
        3,
        "detail-only cleanup retains historical summary"
    );
    assert!(
        usage
            .soft_delete_cleanup_watermark()
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        usage
            .platform_cleanup_batch_preserving_summary(
                Platform::Gemini,
                Utc::now() + chrono::Duration::seconds(1),
                10,
                true
            )
            .await
            .unwrap()
            .processed_rows,
        2
    );
    assert_eq!(
        usage
            .soft_delete_cleanup_batch_preserving_summary(cutoff, 10)
            .await
            .unwrap()
            .processed_rows,
        1
    );
    let remaining: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM usage_records WHERE deleted_at IS NULL")
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(remaining, 0);
    store.drop_test_schema().await.unwrap();
}

#[tokio::test]
async fn postgres_platform_watermark_uses_max_of_global_and_target_after_reconnect() {
    let Some(config) = config() else { return };
    let store = Arc::new(PostgresStore::connect_test(&config).await.unwrap());
    let usage = PostgresUsageStore::new(store.clone());
    let global = DateTime::from_timestamp_micros(
        (Utc::now() - chrono::Duration::hours(2)).timestamp_micros(),
    )
    .unwrap();
    let target = global + chrono::Duration::hours(1);
    usage
        .advance_soft_delete_cleanup_watermark(global)
        .await
        .unwrap();
    usage
        .advance_platform_cleanup_watermark(Platform::Gemini, target)
        .await
        .unwrap();
    assert_eq!(
        usage
            .advance_platform_cleanup_watermark(Platform::Gemini, global)
            .await
            .unwrap(),
        target
    );
    let peer = Arc::new(
        PostgresStore::connect_test_peer(&config, &store)
            .await
            .unwrap(),
    );
    let reconnected = PostgresUsageStore::new(peer.clone());
    assert_eq!(
        reconnected
            .platform_cleanup_watermark(Platform::Gemini)
            .await
            .unwrap(),
        Some(target)
    );
    assert_eq!(
        reconnected
            .platform_cleanup_watermark(Platform::Claude)
            .await
            .unwrap(),
        None
    );
    reconnected
        .record_batch(vec![
            record(
                "claude-too-old",
                Platform::Claude,
                global - chrono::Duration::seconds(1),
            ),
            record(
                "gemini-too-old",
                Platform::Gemini,
                target - chrono::Duration::seconds(1),
            ),
            record(
                "claude-valid",
                Platform::Claude,
                global + chrono::Duration::seconds(1),
            ),
            record("gemini-boundary", Platform::Gemini, target),
        ])
        .await
        .unwrap();
    let ids: Vec<String> = sqlx::query_scalar("SELECT id FROM usage_records ORDER BY id")
        .fetch_all(store.pool())
        .await
        .unwrap();
    assert_eq!(ids, vec!["claude-valid", "gemini-boundary"]);
    peer.pool().close().await;
    store.drop_test_schema().await.unwrap();
}

#[tokio::test]
async fn postgres_cleanup_job_platform_survives_pause_cancel_requeue_and_peer_recovery() {
    let Some(config) = config() else { return };
    let store = Arc::new(PostgresStore::connect_test(&config).await.unwrap());
    let usage = PostgresUsageStore::new(store.clone());
    assert!(
        usage
            .create_cleanup_job(NewUsageCleanupJob {
                platform: Some(Platform::Gemini),
                job_id: "scoped-job",
                mode: "soft_delete",
                include_summary: false,
                cutoff_at: Utc::now(),
                batch_size: 10,
                max_batches: 10,
                max_rows: None,
                pause_ms_between_batches: 0,
            })
            .await
            .unwrap()
    );
    assert_eq!(
        usage
            .claim_cleanup_job("scoped-job", "worker", 30)
            .await
            .unwrap()
            .unwrap()
            .platform,
        Some(Platform::Gemini)
    );
    assert_eq!(
        usage
            .request_cleanup_cancel("scoped-job")
            .await
            .unwrap()
            .unwrap()
            .platform,
        Some(Platform::Gemini)
    );
    usage
        .update_cleanup_job_progress(
            UsageCleanupJobProgress {
                job_id: "scoped-job",
                worker_id: "worker",
                status: "paused",
                phase: "postgres",
                processed_rows: 1,
                last_batch_rows: 1,
                batches: 1,
                remaining_rows: None,
                stop_reason: Some("max_batches"),
                last_error: None,
                redis_deleted_keys: 0,
                redis_delete_commands: 0,
                redis_max_command_keys: 0,
                redis_scan_passes: 0,
                redis_used_del_fallback: false,
                redis_pass_limit_reached: false,
                finished: true,
            },
            30,
        )
        .await
        .unwrap();
    let peer = Arc::new(
        PostgresStore::connect_test_peer(&config, &store)
            .await
            .unwrap(),
    );
    let restored = PostgresUsageStore::new(peer.clone());
    assert_eq!(
        restored
            .cleanup_job("scoped-job")
            .await
            .unwrap()
            .unwrap()
            .platform,
        Some(Platform::Gemini)
    );
    assert_eq!(
        restored
            .requeue_cleanup_job("scoped-job")
            .await
            .unwrap()
            .unwrap()
            .platform,
        Some(Platform::Gemini)
    );
    assert_eq!(
        restored
            .recoverable_cleanup_job()
            .await
            .unwrap()
            .unwrap()
            .platform,
        Some(Platform::Gemini)
    );
    assert_eq!(
        restored
            .claim_cleanup_job("scoped-job", "new-worker", 30)
            .await
            .unwrap()
            .unwrap()
            .platform,
        Some(Platform::Gemini)
    );
    sqlx::query("ALTER TABLE usage_cleanup_jobs DROP CONSTRAINT usage_cleanup_jobs_platform_check")
        .execute(store.pool())
        .await
        .unwrap();
    sqlx::query("UPDATE usage_cleanup_jobs SET platform='invalid' WHERE job_id='scoped-job'")
        .execute(store.pool())
        .await
        .unwrap();
    assert!(
        restored.cleanup_job("scoped-job").await.is_err(),
        "invalid persisted platform returns an error"
    );
    peer.pool().close().await;
    store.drop_test_schema().await.unwrap();
}

#[tokio::test]
async fn postgres_platform_cleanup_checks_summary_coverage_before_delete_and_advances_only_target_detail()
 {
    let Some(config) = config() else { return };
    let store = Arc::new(PostgresStore::connect_test(&config).await.unwrap());
    let usage = PostgresUsageStore::new(store.clone());
    // PostgreSQL 的时间只到微秒：水位读回来是截到微秒的值，拿纳秒精度的 cutoff 去比会差不到 1 微秒。
    let cutoff = chrono::SubsecRound::trunc_subsecs(Utc::now() - chrono::Duration::hours(1), 6);
    usage
        .record_batch(vec![
            record(
                "claude",
                Platform::Claude,
                cutoff - chrono::Duration::minutes(1),
            ),
            record(
                "gemini",
                Platform::Gemini,
                cutoff - chrono::Duration::minutes(1),
            ),
        ])
        .await
        .unwrap();
    usage
        .validate_platform_summary_cleanup(Platform::Gemini)
        .await
        .unwrap();
    sqlx::query("UPDATE usage_platform_coverage SET totals_exact=FALSE WHERE platform='claude'")
        .execute(store.pool())
        .await
        .unwrap();
    assert!(
        usage
            .platform_cleanup_batch(Platform::Gemini, cutoff, 10, false, true)
            .await
            .is_err()
    );
    assert!(
        usage
            .advance_platform_cleanup_watermark_checked(Platform::Gemini, cutoff, true)
            .await
            .is_err(),
        "worker watermark must validate coverage under the same exclusive guard"
    );
    let active: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM usage_records WHERE deleted_at IS NULL")
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(
        active, 2,
        "start validation must not authorize a later invalidated summary deletion"
    );
    assert!(
        usage
            .platform_cleanup_watermark(Platform::Gemini)
            .await
            .unwrap()
            .is_none()
    );
    let claude_before = usage.platform_coverage(Platform::Claude).await.unwrap();
    assert_eq!(
        usage
            .platform_cleanup_batch(Platform::Gemini, cutoff, 10, false, false)
            .await
            .unwrap()
            .processed_rows,
        1
    );
    let claude_after = usage.platform_coverage(Platform::Claude).await.unwrap();
    let gemini = usage.platform_coverage(Platform::Gemini).await.unwrap();
    assert_eq!(
        claude_before.detail_available_from,
        claude_after.detail_available_from
    );
    assert_eq!(claude_before.generation, claude_after.generation);
    assert!(gemini.detail_available_from >= cutoff);
    assert!(
        usage
            .platform_cleanup_batch(Platform::Gemini, cutoff, 10, true, true)
            .await
            .is_err(),
        "resume and hard-delete must recheck the same transaction contract"
    );
    store.drop_test_schema().await.unwrap();
}
