use super::*;
use crate::config::{RouteConfig, runtime::RuntimeConfigStore};
use crate::http_client::allocation_probe;
use crate::storage::postgres::ROUTE_COMPILES as COMPILES;
use serde_json::{Value, json};
use std::time::Instant;

const ROWS: usize = 256;
const BATCH: usize = 32;
const LEGACY: bool = false;

fn item(i: usize, now: DateTime<Utc>) -> UsageRecord {
    let mut value = serde_json::to_value(record(
        &format!("bench-{i:04}"),
        if i % 2 == 0 {
            Platform::Claude
        } else {
            Platform::Gemini
        },
        now - ChronoDuration::hours(2) - ChronoDuration::seconds(i as i64),
        100 + i as u64,
        1000,
    ))
    .unwrap();
    value["model"] = json!(format!("model-{}", i % 13));
    value["credentialId"] = json!(17);
    value["accountId"] = json!(93 + i % 16);
    value["firstTokenLatencyMs"] = json!(i % 90 + 1);
    value["errorMessage"] = json!("x".repeat(16384));
    value["externalAttempts"] = json!([
        {"attempt":1,"poolId":91,"poolName":"pool-91","status":429,"action":"retry","durationMs":9},
        {"attempt":2,"poolId":92,"poolName":"pool-92","status":503,"action":"retry","durationMs":8},
        {"attempt":3,"poolId":93,"poolName":"pool-93","status":200,"action":"success","durationMs":22}
    ]);
    let tokens = json!({"totalInputTokens":31,"inputTokens":30,"billableInputTokens":27,"outputTokens":7,
            "cacheReadInputTokens":0,"cacheCreationInputTokens":0,
            "cacheCreation5mInputTokens":0,"cacheCreation1hInputTokens":0});
    value["accountBilling"] = json!({
        "rawUsage":tokens,"rawCostUsage":tokens,"shapedUsage":tokens,"reportedUsage":tokens,
        "rawCostUsd":0.2,"shapedCostUsd":0.22,"upliftedCostUsd":0.25,"profitUsd":0.05,
        "reportedCostUsd":0.26,"billableCostUsd":0.27,"pricingAvailable":true,
        "pricingModel":"priced-model","usageProjectionMode":"reported","usageEstimated":false,
        "requestInputTokens":29,"streamResponseMode":"buffered","usageCandidatePath":"stream.usage"
    });
    serde_json::from_value(value).unwrap()
}

async fn counters(store: &PostgresStore) -> (i64, i64, i64, i64) {
    sqlx::query("SELECT pg_stat_force_next_flush()")
        .execute(store.pool())
        .await
        .unwrap();
    sqlx::query_as(
        "SELECT pg_wal_lsn_diff(pg_current_wal_insert_lsn(),'0/0')::bigint,
        COALESCE(sum(n_tup_ins+n_tup_upd+n_tup_del),0)::bigint,
        coalesce(sum(pg_total_relation_size(relid)),0)::bigint,
        (SELECT count(*) FROM pg_locks WHERE NOT granted)
        FROM pg_stat_user_tables WHERE schemaname=current_schema()",
    )
    .fetch_one(store.pool())
    .await
    .unwrap()
}

fn phase(
    rt: &tokio::runtime::Runtime,
    store: &PostgresStore,
    name: &str,
    n: usize,
    mut operation: impl FnMut(usize),
) {
    let before = rt.block_on(counters(store));
    COMPILES.store(0, std::sync::atomic::Ordering::Relaxed);
    println!("BEGIN {name}");
    let mut signal = String::new();
    assert!(std::io::stdin().read_line(&mut signal).unwrap() > 0);
    let mut times = Vec::with_capacity(n);
    let (_, a) = allocation_probe::measure(|| {
        for i in 0..n {
            let start = Instant::now();
            operation(i);
            times.push(start.elapsed().as_micros());
        }
    });
    println!("END {name}");
    assert!(std::io::stdin().read_line(&mut signal).unwrap() > 0);
    println!(
        "COMPILES {name} {}",
        COMPILES.load(std::sync::atomic::Ordering::Relaxed)
    );
    let after = rt.block_on(counters(store));
    let first = times[0];
    let elapsed = times.iter().sum::<u128>();
    times.sort_unstable();
    let pct = |p: usize| times[(n * p).div_ceil(100) - 1];
    println!(
        "METRIC {name} n={n} first_us={first} p50={} p95={} p99={} ops={:.2} wal={} rows={} bytes_delta={} locks_at_end={} alloc_n={} alloc_bytes={} errors=0",
        pct(50),
        pct(95),
        pct(99),
        n as f64 * 1e6 / elapsed as f64,
        after.0 - before.0,
        after.1 - before.1,
        after.2 - before.2,
        after.3,
        a.allocation_ops,
        a.allocated_bytes
    );
}

fn routes(rt: &tokio::runtime::Runtime, store: &Arc<PostgresStore>) {
    for size in [8, 64, 512] {
        let mut config = Config::default();
        for i in 4..size {
            config
                .routes
                .routes
                .push(RouteConfig::new(format!("/claude/b{i}")));
        }
        config.routes = config.routes.assign_route_ids();
        rt.block_on(store.save_runtime_config(&config)).unwrap();
        let initial = rt.block_on(store.load_runtime_config()).unwrap().unwrap();
        let runtime = RuntimeConfigStore::new(initial, Some(store.clone()));
        for field in ["name", "retry"] {
            if LEGACY && field == "retry" {
                continue;
            }
            phase(rt, store, &format!("route_{field}_{size}"), 12, |i| {
                let old = runtime.snapshot();
                let mut routes = old.routes.clone();
                let route = &mut routes.routes[5];
                if field == "name" {
                    route.name = format!("b{i}");
                } else {
                    set_retry(route, i);
                }
                save(&runtime, &old, routes);
            });
            assert_eq!(
                rt.block_on(store.load_runtime_config())
                    .unwrap()
                    .unwrap()
                    .routes,
                runtime.snapshot().routes
            );
        }
    }
}

async fn plans(store: &PostgresStore) {
    for i in 0..32 {
        store
            .record_admin_audit_log(
                "bench",
                "sample",
                "account",
                Some("93"),
                true,
                None,
                json!({"platform":"claude","accountEvent":if i%2==0 {"reset"}else{"update"}}),
            )
            .await
            .unwrap();
    }
    for table in ["usage_records", "admin_audit_logs"] {
        sqlx::query(&format!("ANALYZE {table}"))
            .execute(store.pool())
            .await
            .unwrap();
    }
    let target = if LEGACY {
        "(data->>'accountId')::bigint"
    } else {
        "target_id"
    };
    let latency = if LEGACY {
        "(data->>'firstTokenLatencyMs')::bigint"
    } else {
        "first_token_latency_ms"
    };
    let event = if LEGACY {
        "detail->>'accountEvent'"
    } else {
        "account_event"
    };
    let cost = if LEGACY {
        "(data #>> '{accountBilling,rawCostUsd}')::double precision"
    } else {
        "b.raw_cost_usd"
    };
    let join = if LEGACY {
        ""
    } else {
        " JOIN usage_billing b ON r.id=b.request_id "
    };
    let queries=[
        ("latency",format!("SELECT count(*), percentile_cont(0.95) WITHIN GROUP(ORDER BY {latency}) FROM usage_records WHERE deleted_at IS NULL AND {target}=93")),
        ("billing",format!("SELECT count(*),sum({cost}) FROM usage_records r {join} WHERE deleted_at IS NULL")),
        ("audit",format!("SELECT count(*) FROM admin_audit_logs WHERE {event}='reset'")),
        ("page","SELECT id FROM usage_records WHERE deleted_at IS NULL AND platform='claude' ORDER BY created_at DESC,id DESC LIMIT 20".to_string()),
        ("exact","SELECT id FROM usage_records WHERE deleted_at IS NULL AND model='model-1' ORDER BY created_at DESC,id DESC LIMIT 20".to_string()),
        ("fuzzy","SELECT id FROM usage_records WHERE deleted_at IS NULL AND model ILIKE '%del-1%' ORDER BY created_at DESC,id DESC LIMIT 20".to_string())
    ];
    for (name, q) in queries {
        for state in ["first", "warm"] {
            let plan: Value =
                sqlx::query_scalar(&format!("EXPLAIN (ANALYZE,BUFFERS,FORMAT JSON) {q}"))
                    .fetch_one(store.pool())
                    .await
                    .unwrap();
            println!("PLAN {name} {state} {plan}");
        }
        let result: Value =
            sqlx::query_scalar(&format!("SELECT jsonb_agg(to_jsonb(t)) FROM ({q}) t"))
                .fetch_one(store.pool())
                .await
                .unwrap();
        println!("RESULT {name} {result}");
    }
}

#[test]
#[ignore]
fn pg_storage_comparison() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let mut config = config().unwrap();
    config.postgres.max_connections = 1;
    let store = Arc::new(rt.block_on(PostgresStore::connect_test(&config)).unwrap());
    let usage = PostgresUsageStore::new(store.clone());
    let now = Utc::now();
    println!(
        "INPUT legacy={LEGACY} rows={ROWS} batch={BATCH} attempts=3 diagnostic_bytes=16384 concurrency=1"
    );
    let mut items = (0..ROWS).map(|i| item(i, now)).collect::<Vec<_>>();
    routes(&rt, &store);
    for name in ["write", "replay", "correct"] {
        if name == "correct" {
            for row in &mut items {
                row.account_id = Some(row.account_id.unwrap() + 32);
                row.duration_ms = 10;
            }
        }
        phase(&rt, &store, name, ROWS / BATCH, |i| {
            rt.block_on(usage.record_batch(items[i * BATCH..(i + 1) * BATCH].to_vec()))
                .unwrap();
        });
        assert_eq!(
            rt.block_on(usage.summary(500)).unwrap().total_requests as usize,
            ROWS
        );
        if name == "write" {
            rt.block_on(plans(&store));
        }
    }
    phase(&rt, &store, "rebuild", 2, |_| {
        rt.block_on(usage.reset_usage_rollups_from_active_records())
            .unwrap()
    });
    assert_eq!(
        rt.block_on(usage.summary(500)).unwrap().total_requests as usize,
        ROWS
    );
    let cutoff = now - ChronoDuration::hours(1);
    rt.block_on(usage.advance_platform_cleanup_watermark(Platform::Gemini, cutoff))
        .unwrap();
    phase(&rt, &store, "platform_soft", 4, |_| {
        assert_eq!(
            rt.block_on(usage.platform_cleanup_batch_preserving_summary(
                Platform::Gemini,
                cutoff,
                BATCH,
                false
            ))
            .unwrap()
            .processed_rows,
            BATCH as u64
        );
    });
    rt.block_on(usage.advance_soft_delete_cleanup_watermark(cutoff))
        .unwrap();
    phase(&rt, &store, "soft", 4, |_| {
        assert_eq!(
            rt.block_on(usage.soft_delete_cleanup_batch_preserving_summary(cutoff, BATCH))
                .unwrap()
                .processed_rows,
            BATCH as u64
        );
    });
    let hard = Utc::now() + ChronoDuration::seconds(1);
    phase(&rt, &store, "hard", 8, |_| {
        assert_eq!(
            rt.block_on(usage.hard_delete_cleanup_batch_preserving_summary(hard, BATCH))
                .unwrap()
                .processed_rows,
            BATCH as u64
        );
    });
    rt.block_on(usage.record_batch(items[..BATCH].to_vec()))
        .unwrap();
    let count: i64 = rt
        .block_on(sqlx::query_scalar("SELECT count(*) FROM usage_records").fetch_one(store.pool()))
        .unwrap();
    assert_eq!(count, 0);
    assert_eq!(
        rt.block_on(usage.summary(500)).unwrap().total_requests as usize,
        ROWS
    );
    println!("RETAINED {ROWS} late_rejected={BATCH}");
    rt.block_on(store.drop_test_schema()).unwrap();
    config.postgres.max_connections = 3;
    let concurrent = Arc::new(rt.block_on(PostgresStore::connect_test(&config)).unwrap());
    let writer = Arc::new(PostgresUsageStore::new(concurrent.clone()));
    for batch in items.chunks(BATCH) {
        rt.block_on(writer.record_batch(batch.to_vec())).unwrap();
    }
    let mut fresh = items;
    for row in &mut fresh {
        row.id = format!("fresh-{}", row.id);
        row.created_at = now.to_rfc3339();
    }
    phase(&rt, &concurrent, "queue_with_cleanup", 1, |_| {
        rt.block_on(async {
            let recorder = crate::usage::UsageRecorder::with_postgres(1024, writer.clone());
            let enqueue = async {
                let mut peak = 0;
                for row in &fresh {
                    let _ = recorder.record(row.clone());
                    let stats = recorder.writer_stats();
                    peak = peak.max(stats.writer_queue_capacity - stats.writer_queue_available);
                    tokio::task::yield_now().await;
                }
                let report = recorder.shutdown(std::time::Duration::from_secs(60)).await;
                assert!(report.drained);
                assert_eq!(report.stats.dropped_persist_records, 0);
                println!(
                    "QUEUE peak={peak} accepted={} finished={} dropped={} backpressure={}",
                    report.stats.writer_accepted,
                    report.stats.writer_finished,
                    report.stats.dropped_persist_records,
                    report.stats.backpressured_persist_records
                );
            };
            let clean = async {
                let mut removed = 0;
                let mut retries = 0;
                while removed < ROWS as u64 {
                    let rows = writer
                        .soft_delete_cleanup_batch_preserving_summary(cutoff, BATCH)
                        .await
                        .unwrap()
                        .processed_rows;
                    if rows == 0 {
                        retries += 1;
                        assert!(retries < 500);
                        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                    }
                    removed += rows;
                }
                println!("CLEAN removed={removed} retries={retries}");
            };
            tokio::join!(enqueue, clean);
        });
    });
    let active: i64 = rt
        .block_on(
            sqlx::query_scalar(
                "SELECT count(*) FROM usage_records WHERE deleted_at IS NULL AND id LIKE 'fresh-%'",
            )
            .fetch_one(concurrent.pool()),
        )
        .unwrap();
    assert_eq!(active, ROWS as i64);
    assert_eq!(
        rt.block_on(writer.summary(500)).unwrap().total_requests as usize,
        2 * ROWS
    );
    rt.block_on(concurrent.drop_test_schema()).unwrap();
}
