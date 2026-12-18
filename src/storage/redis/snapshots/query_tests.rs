use super::*;

async fn isolated_store() -> Option<RedisStore> {
    Some(
        RedisStore::connect_observability(&config()?.redis)
            .await
            .unwrap(),
    )
}

#[tokio::test]
async fn redis_sparse_matches_cross_batches_without_decoding_unmatched_diagnostics() {
    let Some(store) = isolated_store().await else {
        return;
    };
    let now = Utc::now();
    let mut manager = store.manager.clone();
    assert!(
        store
            .usage_records_page(Default::default(), 1, 2)
            .await
            .unwrap()
            .is_none()
    );
    for i in 0..139 {
        let mut row = record(
            &format!("sparse-{i}"),
            Platform::Gemini,
            now - ChronoDuration::seconds(i),
        );
        if matches!(i, 2 | 69 | 138) {
            row.error_detail = Some(format!("{} UnIqUe[*]文本", "a".repeat(100_000)));
        }
        assert!(store.record_usage_summary(&row).await.unwrap());
        if i == 4 {
            // 非命中项的详情无法解码，若误拉整页则查询报错。
            let key = store.key(usage_record_key(&usage_dimension_hash(&row.id)));
            let _: usize = manager.hset(key, "errorMetadata", "j:{").await.unwrap();
        }
    }
    let query = UsageRecordQuery {
        q: Some("unique[*]文本".into()),
        ..Default::default()
    };
    for (page, ids, has_next) in [
        (1, vec!["sparse-2", "sparse-69"], true),
        (2, vec!["sparse-138"], false),
        (3, vec![], false),
    ] {
        let result = store
            .usage_records_page(query.clone(), page, 2)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            result
                .records
                .iter()
                .map(|r| r.id.as_str())
                .collect::<Vec<_>>(),
            ids
        );
        assert_eq!(result.has_next, has_next);
    }
    clean(&store).await;
}

#[tokio::test]
async fn redis_incomplete_snapshots_fall_back_only_for_matching_candidates() {
    let Some(store) = isolated_store().await else {
        return;
    };
    let mut row = record("oversize", Platform::Gemini, Utc::now());
    row.error_message = Some(format!("{} needle", "x".repeat(128 * 1024)));
    assert!(store.record_usage_summary(&row).await.unwrap());
    for query in [
        UsageRecordQuery::default(),
        UsageRecordQuery {
            q: Some("needle".into()),
            ..Default::default()
        },
        UsageRecordQuery {
            request_id: Some(row.id.clone()),
            ..Default::default()
        },
    ] {
        assert!(
            store
                .usage_records_page(query, 1, 1)
                .await
                .unwrap()
                .is_none()
        );
    }
    let query = UsageRecordQuery {
        platform: Some(Platform::Claude),
        ..Default::default()
    };
    let page = store
        .usage_records_page(query, 1, 1)
        .await
        .unwrap()
        .unwrap();
    assert!(page.records.is_empty());
    clean(&store).await;
}

#[tokio::test]
async fn redis_cleanup_respects_microseconds_and_prunes_expired_index_members() {
    let Some(store) = isolated_store().await else {
        return;
    };
    let mut manager = store.manager.clone();
    let now = Utc::now() - ChronoDuration::minutes(1);
    let cutoff = DateTime::from_timestamp_millis(now.timestamp_millis()).unwrap()
        + ChronoDuration::microseconds(500);
    let index = store.key(USAGE_RECORDS_INDEX_KEY);
    let platform_index = store.key(platform_index(Platform::Gemini));
    let member = usage_dimension_hash("expired");
    for key in [&index, &platform_index] {
        let _: usize = manager.zadd(key, &member, 1).await.unwrap();
    }
    for (id, micros) in [("earlier", -1), ("boundary", 0), ("later", 1)] {
        let row = record(
            id,
            Platform::Gemini,
            cutoff + ChronoDuration::microseconds(micros),
        );
        assert!(store.record_usage_summary(&row).await.unwrap());
    }
    let stats = store
        .clear_platform_usage_snapshots(Platform::Gemini, cutoff, None)
        .await
        .unwrap();
    assert_eq!(stats.deleted_keys, 1);
    for key in [&index, &platform_index] {
        let mut actual: Vec<String> = manager.zrange(key, 0, -1).await.unwrap();
        let mut expected = [
            usage_dimension_hash("boundary"),
            usage_dimension_hash("later"),
        ];
        actual.sort();
        expected.sort();
        assert_eq!(actual, expected);
    }
    clean(&store).await;
}

#[tokio::test]
async fn redis_snapshot_query_exhausting_scan_budget_falls_back() {
    let Some(store) = isolated_store().await else {
        return;
    };
    let mut manager = store.manager.clone();
    let mut entries = redis::cmd("ZADD");
    entries.arg(store.key(USAGE_RECORDS_INDEX_KEY));
    for i in 0..=USAGE_RECORDS_QUERY_SCAN_LIMIT {
        entries.arg(i).arg(i);
    }
    let _: usize = entries.query_async(&mut manager).await.unwrap();
    assert!(
        store
            .usage_records_page(Default::default(), 1, 1)
            .await
            .unwrap()
            .is_none()
    );
    clean(&store).await;
}

#[tokio::test]
async fn redis_snapshot_write_prunes_all_platform_indexes_for_expired_members() {
    let Some(store) = isolated_store().await else {
        return;
    };
    let mut manager = store.manager.clone();
    let member = usage_dimension_hash("expired-before-write");
    let indexes = std::iter::once(store.key(USAGE_RECORDS_INDEX_KEY))
        .chain(Platform::ALL.map(|platform| store.key(platform_index(platform))))
        .collect::<Vec<_>>();
    for index in &indexes {
        let _: usize = manager.zadd(index, &member, 1).await.unwrap();
    }
    let current = record("current-after-prune", Platform::Gemini, Utc::now());
    assert!(store.record_usage_summary(&current).await.unwrap());
    for index in &indexes {
        assert_eq!(
            manager
                .zscore::<_, _, Option<f64>>(index, &member)
                .await
                .unwrap(),
            None
        );
    }
    let page = store
        .usage_records_page(Default::default(), 1, 1)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(page.records.len(), 1);
    assert_eq!(page.records[0].id, current.id);
    clean(&store).await;
}
