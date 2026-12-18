use super::*;

#[path = "snapshots/query_tests.rs"]
mod snapshot_queries;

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
async fn redis_observability_replay_counts_once_and_correction_invalidates_reads() {
    let Some(config) = config() else { return };
    let store = RedisStore::connect_observability(&config.redis)
        .await
        .unwrap();
    let peer = RedisStore::connect_observability(&config.redis)
        .await
        .unwrap();
    let mut row = record("duplicate", Platform::Claude, Utc::now());
    assert!(store.record_usage_summary(&row).await.unwrap());
    assert!(peer.record_usage_summary(&row).await.unwrap());
    assert_eq!(
        store
            .usage_summary(50)
            .await
            .unwrap()
            .unwrap()
            .total_requests,
        1
    );
    row.account_id = Some(101);
    row.output_tokens += 9;
    assert!(!peer.record_usage_summary(&row).await.unwrap());
    assert!(store.usage_summary(50).await.unwrap().is_none());
    assert!(
        store
            .usage_records_page(UsageRecordQuery::default(), 1, 10)
            .await
            .unwrap()
            .is_none()
    );
    clean(&store).await;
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
    assert_eq!(
        stats.max_command_keys,
        REDIS_PATTERN_DELETE_COMMAND_KEY_LIMIT
    );
    assert!(stats.delete_commands >= 6);
    assert!(stats.delete_commands < 100);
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
        let value: HashMap<String, String> = redis::cmd("HGETALL")
            .arg(store.key(usage_record_key(&member)))
            .query_async(&mut manager)
            .await
            .unwrap();
        let saved: UsageRecord = decode_snapshot(value).unwrap();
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
async fn redis_legacy_usage_snapshot_migrates_before_platform_cleanup() {
    let Some(config) = config() else { return };
    let store = RedisStore::connect_observability(&config.redis)
        .await
        .unwrap();
    let mut manager = store.manager.clone();
    let cutoff = Utc::now();
    let legacy_record = record(
        "legacy-cleanup",
        Platform::Gemini,
        cutoff - ChronoDuration::minutes(1),
    );
    let member = usage_dimension_hash(&legacy_record.id);
    let item = store.key(usage_record_key(&member));
    let global_index = store.key(USAGE_RECORDS_INDEX_KEY);
    let gemini_index = store.key(platform_index(Platform::Gemini));
    let _: () = manager
        .set_ex(&item, serde_json::to_string(&legacy_record).unwrap(), 600)
        .await
        .unwrap();
    let _: usize = manager
        .zadd(
            &global_index,
            &member,
            legacy_record
                .created_at
                .parse::<DateTime<Utc>>()
                .unwrap()
                .timestamp_millis(),
        )
        .await
        .unwrap();
    // 升级时旧版本仅写了全局索引，且同时可能已有其他平台的新快照。
    let current = record(
        "mixed-new",
        Platform::Claude,
        cutoff - ChronoDuration::minutes(2),
    );
    assert!(store.record_usage_summary(&current).await.unwrap());
    let stats = store
        .clear_platform_usage_snapshots(Platform::Gemini, cutoff, None)
        .await
        .unwrap();
    assert_eq!(stats.deleted_keys, 1);
    assert!(!manager.exists::<_, bool>(&item).await.unwrap());
    assert_eq!(
        manager
            .zrange::<_, Vec<String>>(&global_index, 0, -1)
            .await
            .unwrap(),
        vec![usage_dimension_hash(&current.id)]
    );
    assert_eq!(manager.zcard::<_, i64>(&gemini_index).await.unwrap(), 0);
    clean(&store).await;
}

#[tokio::test]
async fn redis_request_id_read_migrates_legacy_usage_snapshot_to_hash() {
    let Some(config) = config() else { return };
    let store = RedisStore::connect_observability(&config.redis)
        .await
        .unwrap();
    let mut manager = store.manager.clone();
    let legacy_record = record("legacy-request-read", Platform::Claude, Utc::now());
    let member = usage_dimension_hash(&legacy_record.id);
    let item = store.key(usage_record_key(&member));
    let _: () = manager
        .set_ex(&item, serde_json::to_string(&legacy_record).unwrap(), 600)
        .await
        .unwrap();

    let result = store
        .usage_records_page(
            UsageRecordQuery {
                request_id: Some(legacy_record.id.clone()),
                ..Default::default()
            },
            1,
            1,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(result.records.len(), 1);
    assert_eq!(result.records[0].id, legacy_record.id);
    let kind: String = redis::cmd("TYPE")
        .arg(&item)
        .query_async(&mut manager)
        .await
        .unwrap();
    assert_eq!(kind, "hash");
    let ttl: i64 = manager.pttl(&item).await.unwrap();
    assert!((1..=600_000).contains(&ttl));
    assert!(
        manager
            .hget::<_, _, Option<String>>(&item, "__fingerprint")
            .await
            .unwrap()
            .is_some()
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
    let claude_index = store.key(platform_index(Platform::Claude));
    let item = store.key("usage:records:item:cas");
    let _: () = manager
        .hset(&item, "__fingerprint", "new-value")
        .await
        .unwrap();
    let _: () = manager.hset(&item, "platform", "claude").await.unwrap();
    let _: usize = manager.zadd(&index, "cas", 1).await.unwrap();
    let _: usize = manager.zadd(&claude_index, "cas", 1).await.unwrap();
    let script = redis::Script::new(include_str!("lua/usage_cleanup_batch.lua"));
    for command in ["UNLINK", "DEL"] {
        let result: (usize, usize) = script
            .key(&index)
            .key(&claude_index)
            .key(&item)
            .arg(command)
            .arg("cas")
            .arg("stale-value")
            .arg("delete")
            .arg(0)
            .arg(1)
            .invoke_async(&mut manager)
            .await
            .unwrap();
        assert_eq!(result, (0, 1));
        assert_eq!(
            manager
                .hget::<_, _, String>(&item, "__fingerprint")
                .await
                .unwrap(),
            "new-value"
        );
        assert_eq!(manager.zcard::<_, i64>(&index).await.unwrap(), 1);
        assert_eq!(manager.zcard::<_, i64>(&claude_index).await.unwrap(), 1);
    }
    let result: (usize, usize) = script
        .key(&index)
        .key(&claude_index)
        .key(&item)
        .arg("DEL")
        .arg("cas")
        .arg("new-value")
        .arg("delete")
        .arg(0)
        .arg(1)
        .invoke_async(&mut manager)
        .await
        .unwrap();
    assert_eq!(result, (1, 0));
    assert!(!manager.exists::<_, bool>(&item).await.unwrap());
    assert_eq!(manager.zcard::<_, i64>(&index).await.unwrap(), 0);
    assert_eq!(manager.zcard::<_, i64>(&claude_index).await.unwrap(), 0);
    clean(&store).await;
}

#[tokio::test]
async fn redis_snapshot_replacement_removes_previous_platform_index_membership() {
    let Some(config) = config() else { return };
    let store = RedisStore::connect_observability(&config.redis)
        .await
        .unwrap();
    let mut manager = store.manager.clone();
    let member = "platform-move-member";
    let item = store.key(usage_record_key(member));
    let global_index = store.key(USAGE_RECORDS_INDEX_KEY);
    let claude_index = store.key(platform_index(Platform::Claude));
    let gemini_index = store.key(platform_index(Platform::Gemini));
    let _: () = manager.hset(&item, "platform", "claude").await.unwrap();
    let _: () = manager
        .hset(&item, "__fingerprint", "old-fingerprint")
        .await
        .unwrap();
    let _: usize = manager.zadd(&global_index, member, 1).await.unwrap();
    let _: usize = manager.zadd(&claude_index, member, 1).await.unwrap();

    let now = Utc::now();
    let _: (i64, i64, i64) = redis::cmd("EVAL")
        .arg(GUARDED_IDEMPOTENT_USAGE_PIPELINE_SCRIPT)
        .arg(11)
        .arg(store.key(USAGE_CLEANUP_WATERMARK_KEY))
        .arg(store.key(USAGE_DERIVED_CACHE_INVALIDATED_KEY))
        .arg(store.key(format!("usage:summary:seen:{member}")))
        .arg(store.key(USAGE_SUMMARY_CACHE_READ_KEY))
        .arg(store.key(usage_dashboard_cache_read_bucket_key(now.timestamp())))
        .arg(&item)
        .arg(&global_index)
        .arg(store.key(format!("{USAGE_CLEANUP_WATERMARK_KEY}:platform:gemini")))
        .arg(&gemini_index)
        .arg(&claude_index)
        .arg(&gemini_index)
        .arg(now.timestamp_micros())
        .arg(0)
        .arg(60)
        .arg("0")
        .arg(0)
        .arg(USAGE_RECORDS_TTL_SECS)
        .arg(member)
        .arg(now.timestamp_millis())
        .arg(0)
        .arg(100)
        .arg(10)
        .arg(store.key("usage:records:item:"))
        .arg(4)
        .arg("new-fingerprint")
        .arg(0)
        .arg(0)
        .arg(&["platform", "gemini", "id", "moved"])
        .query_async(&mut manager)
        .await
        .unwrap();

    assert!(
        manager
            .zscore::<_, _, Option<f64>>(&global_index, member)
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        manager
            .zscore::<_, _, Option<f64>>(&gemini_index, member)
            .await
            .unwrap()
            .is_some()
    );
    assert_eq!(
        manager
            .zscore::<_, _, Option<f64>>(&claude_index, member)
            .await
            .unwrap(),
        None
    );
    clean(&store).await;
}

#[tokio::test]
async fn redis_platform_snapshot_cleanup_skips_unclassified_fields_without_deleting_data() {
    let Some(config) = config() else { return };
    let store = RedisStore::connect_observability(&config.redis)
        .await
        .unwrap();
    let mut manager = store.manager.clone();
    let item = store.key("usage:records:item:corrupt");
    let _: () = manager
        .hset(&item, "diagnostic", "not a classified record")
        .await
        .unwrap();
    let _: usize = manager
        .zadd(store.key(platform_index(Platform::Gemini)), "corrupt", 1)
        .await
        .unwrap();
    let result = store
        .clear_platform_usage_snapshots(Platform::Gemini, Utc::now(), None)
        .await
        .unwrap();
    assert_eq!(result.deleted_keys, 0);
    assert!(manager.exists::<_, bool>(&item).await.unwrap());
    clean(&store).await;
}
