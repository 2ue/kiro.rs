//! 由 scripts/storage-bench/redis/run.py 在基线及候选的临时源码中注册。
use super::*;
use crate::http_client::allocation_probe;
use std::time::Instant;
use tokio::runtime::Runtime;

async fn snapshot(store: &RedisStore) -> HashMap<String, f64> {
    let mut cmd = redis::cmd("INFO");
    cmd.arg("STATS").arg("CPU").arg("COMMANDSTATS");
    let raw: String = cmd.query_async(&mut store.manager.clone()).await.unwrap();
    let mut stats = HashMap::new();
    stats.insert("info_in".into(), cmd.get_packed_command().len() as f64);
    stats.insert(
        "info_out".into(),
        (raw.len() + raw.len().to_string().len() + 5) as f64,
    );
    for line in raw.lines() {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        if let Ok(number) = value.parse::<f64>() {
            stats.insert(name.to_string(), number);
        } else if let Some(command) = name.strip_prefix("cmdstat_") {
            for part in value.split(',') {
                if let Some((field, number)) = part.split_once('=') {
                    stats.insert(format!("{command}_{field}"), number.parse().unwrap_or(0.));
                }
            }
        }
    }
    for key in [
        "used_cpu_sys",
        "used_cpu_user",
        "total_net_input_bytes",
        "total_net_output_bytes",
        "total_commands_processed",
    ] {
        assert!(stats.contains_key(key), "INFO 缺少 {key}");
    }
    stats
}

fn measure<F: std::future::Future<Output = ()>>(
    name: &str,
    store: &RedisStore,
    rt: &Runtime,
    n: usize,
    mut run: impl FnMut(usize) -> F,
) {
    let before = rt.block_on(snapshot(store));
    BENCH_DECODED.store(0, Ordering::Relaxed);
    let mut times = Vec::with_capacity(n);
    let started = Instant::now();
    let (_, stats) = allocation_probe::measure(|| {
        rt.block_on(async {
            for i in 0..n {
                let begin = Instant::now();
                run(i).await;
                times.push(begin.elapsed().as_micros());
            }
        })
    });
    let elapsed = started.elapsed().as_secs_f64();
    let after = rt.block_on(snapshot(store));
    let delta = |k: &str| {
        after.get(k).copied().unwrap_or_default() - before.get(k).copied().unwrap_or_default()
    };
    let scripts = delta("eval_calls") + delta("evalsha_calls");
    let usec = delta("eval_usec") + delta("evalsha_usec");
    let cpu = delta("used_cpu_sys") + delta("used_cpu_user");
    let decoded = BENCH_DECODED.load(Ordering::Relaxed);
    if name.starts_with("sparse") || name.starts_with("text") {
        assert_eq!(decoded, (if LEGACY { 251 } else { 5 }) * n as u64);
    }
    times.sort_unstable();
    let p = |pct: usize| times[(n * pct).div_ceil(100) - 1];
    println!(
        "METRIC {name} n={n} ops={:.2} p50={} p95={} p99={} alloc_n={} alloc_b={} cpu_us={:.2} redis_in={:.2} redis_out={:.2} cmds={:.2} scripts={:.2} script_us={:.2} page_decodes={:.2} errors=0",
        n as f64 / elapsed,
        p(50),
        p(95),
        p(99),
        stats.allocation_ops / n,
        stats.allocated_bytes / n,
        cpu * 1e6 / n as f64,
        (delta("total_net_input_bytes") - before["info_in"]) / n as f64,
        (delta("total_net_output_bytes") - before["info_out"]) / n as f64,
        (delta("total_commands_processed") - 1.) / n as f64,
        scripts / n as f64,
        usec / scripts.max(1.0),
        decoded as f64 / n as f64
    );
}

fn memory(store: &RedisStore, rt: &Runtime, key: &str) -> usize {
    rt.block_on(
        redis::cmd("MEMORY")
            .arg("USAGE")
            .arg(store.key(key))
            .arg("SAMPLES")
            .arg(0)
            .query_async(&mut store.manager.clone()),
    )
    .unwrap()
}

fn fixture_rows(now: DateTime<Utc>) -> Vec<UsageRecord> {
    (0..256).map(|i| {
        let mut row = record(&format!("diagnostics-{i}"), Platform::Gemini, now - ChronoDuration::milliseconds(i));
        row.error_message = Some("a".repeat(16 * 1024));
        row.external_attempts = serde_json::from_value(serde_json::json!([
            {"attempt":1, "poolId":5, "poolName":"A", "status":429, "action":"retry", "durationMs":10},
            {"attempt":2, "poolId":6, "poolName":"B", "status":500, "action":"retry", "durationMs":10},
            {"attempt":3, "poolId":7, "poolName":"C", "status":200, "action":"success", "durationMs":10}
        ])).unwrap();
        if i % 50 == 0 {
            row.model = "rare".to_string();
            row.error_detail = Some("rare_search_marker".into());
        }
        row
    }).collect()
}

fn usage_bench(store: &RedisStore, rt: &Runtime, now: DateTime<Utc>, reads: usize) {
    let items = fixture_rows(now);
    for (name, offset, count) in [("write_first", 0, 1), ("write", 1, 255)] {
        measure(name, store, rt, count, |i| {
            let row = &items[offset + i];
            async move { assert!(store.record_usage_summary(row).await.unwrap()) }
        });
    }
    println!(
        "MEMORY usage={} global_index={} platform_index={}",
        memory(
            store,
            rt,
            &usage_record_key(&usage_dimension_hash("diagnostics-2"))
        ),
        memory(store, rt, USAGE_RECORDS_INDEX_KEY),
        if LEGACY {
            0
        } else {
            memory(
                store,
                rt,
                &format!("{USAGE_RECORDS_INDEX_KEY}:platform:gemini"),
            )
        }
    );
    for (name, n, text) in [
        ("sparse_first", 1, false),
        ("sparse", reads, false),
        ("text_first", 1, true),
        ("text", reads, true),
    ] {
        measure(name, store, rt, n, |_| async move {
            let q = if text {
                UsageRecordQuery {
                    q: Some("rare_search_marker".to_owned()),
                    ..Default::default()
                }
            } else {
                UsageRecordQuery {
                    model: Some("rare".to_owned()),
                    ..Default::default()
                }
            };
            let page = store.usage_records_page(q, 1, 5).await.unwrap().unwrap();
            assert_eq!(page.records.len(), 5);
            assert!(page.has_next);
            for (i, row) in page.records.iter().enumerate() {
                assert_eq!(row.id, items_id(i));
                assert_eq!(row.external_attempts.len(), 3);
                assert_eq!(row.error_message.as_ref().unwrap().len(), 16 * 1024);
            }
        });
    }
}

fn items_id(i: usize) -> String {
    format!("diagnostics-{}", i * 50)
}

fn quality_bench(store: &RedisStore, rt: &Runtime) {
    for (name, n, offset) in [("quality_cold", 128, 1), ("quality_hot", 512, 0)] {
        measure(name, store, rt, n, |i| async move {
            let ok = i % 4 != 0;
            let state = store
                .record_account_quality_sample(
                    1 + (i * offset) as u64,
                    ok,
                    Some(if ok { 55 } else { 999 }),
                    Some(if ok { 250 } else { 999 }),
                    0.2,
                    StdDuration::from_secs(300),
                )
                .await
                .unwrap();
            assert_eq!(
                state.sample_count,
                if offset == 1 { 1 } else { i as u64 + 2 }
            );
            if ok {
                assert_eq!(state.ttft_ewma_ms, Some(55.0));
                assert_eq!(state.latency_ewma_ms, Some(250.0));
            }
        });
    }
    let until = (Utc::now() + ChronoDuration::minutes(5)).timestamp_millis();
    measure("probation", store, rt, 128, |_| async move {
        store
            .mark_account_probation_with_reset(1, until, 2, StdDuration::from_secs(600), false)
            .await
            .unwrap();
    });
    for (name, n) in [("cooldown_cold", 128), ("cooldown_hot", 256)] {
        measure(name, store, rt, n, |i| async move {
            let key = format!("account:{}:cooldown", 1 + i % 128);
            if LEGACY {
                let until = (Utc::now() + ChronoDuration::minutes(5)).to_rfc3339();
                store
                    .set_json(
                        key,
                        &serde_json::json!({"reason": "busy", "until": until}),
                        300,
                    )
                    .await
                    .unwrap();
            } else {
                redis::cmd("SETEX")
                    .arg(store.key(key))
                    .arg(300)
                    .arg("cooldown:busy")
                    .query_async::<()>(&mut store.manager.clone())
                    .await
                    .unwrap();
            }
        });
    }
    println!(
        "MEMORY quality={} cooldown={}",
        memory(store, rt, &account_quality_key(1)),
        memory(store, rt, "account:1:cooldown")
    );
}

async fn dispatch(store: &RedisStore, requests: &[AccountCoordinatorSnapshotRequest], hot: bool) {
    let rows = store
        .account_coordinator_snapshots(
            Platform::Claude,
            requests,
            Some(StdDuration::from_secs(60)),
            "bench",
        )
        .await
        .unwrap();
    assert_eq!(rows.len(), 16);
    for row in &rows {
        assert_eq!(row.cooldown_values[0].is_some(), hot);
        assert_eq!(row.cooldown_ttls[0].is_some(), hot);
        assert!(row.cooldown_values[1].is_none());
        assert_eq!(row.quality.is_some(), hot);
    }
    if hot {
        let quality = rows[0].quality.as_ref().unwrap();
        assert_eq!(quality.probation_level, 2);
        assert_eq!(quality.sample_count, 513);
        assert_eq!(quality.ttft_ewma_ms, Some(55.0));
        assert_eq!(quality.latency_ewma_ms, Some(250.0));
    }
}

fn cleanup_bench(
    store: &RedisStore,
    business: &RedisStore,
    rt: &Runtime,
    now: DateTime<Utc>,
    requests: &[AccountCoordinatorSnapshotRequest],
) {
    measure("clean_and_dispatch", store, rt, 1, |_| async {
        let started = Instant::now();
        let ((stats, cleanup_us), waiting) = tokio::join!(
            async {
                let stats = store
                    .clear_platform_usage_snapshots(
                        Platform::Gemini,
                        now + ChronoDuration::seconds(1),
                        None,
                    )
                    .await
                    .unwrap();
                (stats, started.elapsed().as_micros())
            },
            async {
                let mut delays = Vec::new();
                for _ in 0..100 {
                    let start_us = started.elapsed().as_micros();
                    dispatch(business, requests, true).await;
                    delays.push((start_us, started.elapsed().as_micros() - start_us));
                }
                delays
            }
        );
        assert_eq!(stats.deleted_keys, 256);
        assert!(!stats.pass_limit_reached);
        let mut overlap: Vec<_> = waiting
            .into_iter()
            .filter_map(|(start, delay)| (start < cleanup_us).then_some(delay))
            .collect();
        overlap.sort_unstable();
        let n = overlap.len();
        let p = |pct: usize| overlap[(n * pct).div_ceil(100) - 1];
        println!(
            "CONCURRENT_DISPATCH n={n} p50={} p95={} p99={} max={} cleanup_us={cleanup_us} deleted={} delete_cmds={}",
            p(50),
            p(95),
            p(99),
            overlap[n - 1],
            stats.deleted_keys,
            stats.delete_commands
        );
    });
    rt.block_on(store.invalidate_usage_derived_cache()).unwrap();
    measure("invalidated", store, rt, 100, |_| async move {
        assert!(
            store
                .usage_records_page(Default::default(), 1, 5)
                .await
                .unwrap()
                .is_none()
        );
    });
}

#[test]
#[ignore = "专用 Redis 实例采集 INFO 与 MEMORY USAGE"]
fn redis_storage_comparison() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let config = config().unwrap();
    let store = rt
        .block_on(RedisStore::connect_observability(&config.redis))
        .unwrap();
    let business = rt.block_on(RedisStore::connect(&config)).unwrap();
    let now = Utc::now();
    let reads = if std::env::var_os("REDIS_BENCH_WARMUP").is_some() {
        1
    } else {
        100
    };
    println!(
        "INPUT legacy={LEGACY} records=256 attempts=3 diag_bytes=16384 page=5 reads={reads} ttl_secs={USAGE_RECORDS_TTL_SECS} max_cached={USAGE_RECORDS_MAX_CACHED}"
    );
    usage_bench(&store, &rt, now, reads);
    rt.block_on(business.install_account_coordinator_guard("bench", StdDuration::ZERO))
        .unwrap();
    let requests = (1..=16)
        .map(|id| AccountCoordinatorSnapshotRequest {
            pool_id: id,
            cooldown_keys: vec![format!("account:{id}:cooldown"), format!("model:{id}")],
            transient_failure_key: format!("transient:{id}"),
            quality_key: Some(account_quality_key(id)),
        })
        .collect::<Vec<_>>();
    measure("dispatch_cold", &business, &rt, 128, |_| {
        dispatch(&business, &requests, false)
    });
    quality_bench(&business, &rt);
    measure("dispatch_hot", &business, &rt, 256, |_| {
        dispatch(&business, &requests, true)
    });
    cleanup_bench(&store, &business, &rt, now, &requests);
    rt.block_on(clean(&store));
}
