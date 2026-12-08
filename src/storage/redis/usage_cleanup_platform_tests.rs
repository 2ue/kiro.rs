use super::*;

fn config() -> Option<Config> {
    let mut config = Config::default();
    config.redis.url = Some(crate::storage::integration_test_url(
        "CLAUDE_POOL_TEST_REDIS_URL",
    )?);
    config.redis.key_prefix = format!("claude_pool:test:platform-cleanup:{}", uuid::Uuid::new_v4());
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

async fn clean(store: &RedisStore) {
    assert!(
        !store
            .delete_pattern_bounded("*", None)
            .await
            .unwrap()
            .pass_limit_reached
    );
}

#[tokio::test]
async fn redis_platform_snapshots_preserve_other_platform_and_newer_rows_with_bounded_convergence()
{
    let Some(config) = config() else { return };
    let store = RedisStore::connect_observability(&config.redis)
        .await
        .unwrap();
    let cutoff = Utc::now() - ChronoDuration::hours(1);
    for index in 0..321 {
        for platform in Platform::ALL {
            assert!(
                store
                    .record_usage_summary(&record(
                        &format!("{}-{index}", platform.as_str()),
                        platform,
                        cutoff - ChronoDuration::minutes(1)
                    ))
                    .await
                    .unwrap()
            );
        }
    }
    assert!(
        store
            .record_usage_summary(&record(
                "gemini-new",
                Platform::Gemini,
                cutoff + ChronoDuration::minutes(1)
            ))
            .await
            .unwrap()
    );
    let cancelled = AtomicBool::new(true);
    let stopped = store
        .clear_platform_usage_snapshots(Platform::Gemini, cutoff, Some(&cancelled))
        .await
        .unwrap();
    assert!(stopped.cancelled);
    assert_eq!(stopped.deleted_keys, 0);
    let stats = store
        .clear_platform_usage_snapshots(Platform::Gemini, cutoff, None)
        .await
        .unwrap();
    assert_eq!(stats.deleted_keys, 321);
    assert!(stats.scan_passes >= 2);
    assert!(!stats.pass_limit_reached);
    assert_eq!(stats.max_command_keys, 1);
    let mut manager = store.manager.clone();
    let encoded: Vec<String> = redis::cmd("ZRANGE")
        .arg(store.key(USAGE_RECORDS_INDEX_KEY))
        .arg(0)
        .arg(-1)
        .query_async(&mut manager)
        .await
        .unwrap();
    assert_eq!(encoded.len(), 322);
    for member in encoded {
        let value: String = manager
            .get(store.key(usage_record_key(&member)))
            .await
            .unwrap();
        let saved: UsageRecord = serde_json::from_str(&value).unwrap();
        assert!(saved.platform == Platform::Claude || saved.id == "gemini-new");
    }
    store
        .clear_usage_record_snapshots_bounded(None)
        .await
        .unwrap();
    let count: i64 = manager
        .zcard(store.key(USAGE_RECORDS_INDEX_KEY))
        .await
        .unwrap();
    assert_eq!(
        count, 0,
        "legacy global snapshot clear covers every platform"
    );
    clean(&store).await;
}

#[tokio::test]
async fn redis_platform_and_global_watermarks_recover_independently_after_reconnect() {
    let Some(config) = config() else { return };
    let store = RedisStore::connect_observability(&config.redis)
        .await
        .unwrap();
    let global =
        DateTime::from_timestamp_micros((Utc::now() - ChronoDuration::hours(2)).timestamp_micros())
            .unwrap();
    let target = global + ChronoDuration::hours(1);
    store.advance_usage_cleanup_watermark(global).await.unwrap();
    store.note_platform_cleanup_watermark(Platform::Gemini, target);
    assert!(
        !store
            .record_usage_summary(&record(
                "gemini-late",
                Platform::Gemini,
                target - ChronoDuration::seconds(1)
            ))
            .await
            .unwrap()
    );
    assert!(
        store
            .record_usage_summary(&record(
                "claude-between",
                Platform::Claude,
                global + ChronoDuration::seconds(1)
            ))
            .await
            .unwrap()
    );
    assert_eq!(
        store.usage_cleanup_watermark_micros.load(Ordering::Acquire),
        global.timestamp_micros()
    );
    let restored = RedisStore::connect_observability(&config.redis)
        .await
        .unwrap();
    assert!(
        !restored
            .record_usage_summary(&record(
                "gemini-late-restored",
                Platform::Gemini,
                target - ChronoDuration::seconds(1)
            ))
            .await
            .unwrap()
    );
    assert!(
        !restored
            .record_usage_summary(&record(
                "claude-late-restored",
                Platform::Claude,
                global - ChronoDuration::seconds(1)
            ))
            .await
            .unwrap()
    );
    assert!(
        restored
            .record_usage_summary(&record(
                "claude-valid-restored",
                Platform::Claude,
                global + ChronoDuration::seconds(1)
            ))
            .await
            .unwrap()
    );
    assert!(
        restored
            .record_usage_summary(&record("gemini-boundary", Platform::Gemini, target))
            .await
            .unwrap()
    );
    assert_eq!(
        restored
            .usage_cleanup_watermark_micros
            .load(Ordering::Acquire),
        global.timestamp_micros()
    );
    assert_eq!(
        restored
            .platform_cleanup_watermarks
            .lock()
            .get(&Platform::Gemini),
        Some(&target.timestamp_micros())
    );
    assert_eq!(
        restored
            .platform_cleanup_watermarks
            .lock()
            .get(&Platform::Claude),
        Some(&0)
    );
    assert_eq!(
        restored
            .advance_platform_cleanup_watermark(Platform::Gemini, global)
            .await
            .unwrap(),
        target.timestamp_micros()
    );
    clean(&store).await;
}

#[tokio::test]
async fn redis_snapshot_cas_preserves_replaced_value_and_del_fallback_matches_unlink() {
    let Some(config) = config() else { return };
    let store = RedisStore::connect_observability(&config.redis)
        .await
        .unwrap();
    let mut manager = store.manager.clone();
    let index = store.key(USAGE_RECORDS_INDEX_KEY);
    let item = store.key("usage:records:item:cas");
    let _: () = manager.set(&item, "new-value").await.unwrap();
    let _: usize = manager.zadd(&index, "cas", 1).await.unwrap();
    for script in [
        DELETE_MATCHING_USAGE_SNAPSHOT_SCRIPT,
        DELETE_MATCHING_USAGE_SNAPSHOT_DEL_SCRIPT,
    ] {
        let removed: i64 = redis::cmd("EVAL")
            .arg(script)
            .arg(2)
            .arg(&item)
            .arg(&index)
            .arg("stale-value")
            .arg("cas")
            .query_async(&mut manager)
            .await
            .unwrap();
        assert_eq!(removed, 0);
        assert_eq!(manager.get::<_, String>(&item).await.unwrap(), "new-value");
        assert_eq!(manager.zcard::<_, i64>(&index).await.unwrap(), 1);
    }
    let removed: i64 = redis::cmd("EVAL")
        .arg(DELETE_MATCHING_USAGE_SNAPSHOT_DEL_SCRIPT)
        .arg(2)
        .arg(&item)
        .arg(&index)
        .arg("new-value")
        .arg("cas")
        .query_async(&mut manager)
        .await
        .unwrap();
    assert_eq!(removed, 1);
    assert!(!manager.exists::<_, bool>(&item).await.unwrap());
    assert_eq!(manager.zcard::<_, i64>(&index).await.unwrap(), 0);
    clean(&store).await;
}

#[tokio::test]
async fn redis_platform_snapshot_cleanup_reports_corrupt_json_without_deleting_unclassified_data() {
    let Some(config) = config() else { return };
    let store = RedisStore::connect_observability(&config.redis)
        .await
        .unwrap();
    let mut manager = store.manager.clone();
    let item = store.key("usage:records:item:corrupt");
    let _: () = manager.set(&item, "{broken").await.unwrap();
    let _: usize = manager
        .zadd(store.key(USAGE_RECORDS_INDEX_KEY), "corrupt", 1)
        .await
        .unwrap();
    assert!(
        store
            .clear_platform_usage_snapshots(Platform::Gemini, Utc::now(), None)
            .await
            .is_err()
    );
    assert!(manager.exists::<_, bool>(&item).await.unwrap());
    clean(&store).await;
}
