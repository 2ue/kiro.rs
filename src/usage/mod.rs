//! 用量记录与统计（原 `anthropic/usage.rs`，按 docs/platform-refactor/03-模块设计.md 第 8 节拆分）。

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration as StdDuration, Instant};

use chrono::{
    DateTime, Datelike, Duration as ChronoDuration, FixedOffset, NaiveDate, TimeZone, Timelike, Utc,
};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tokio::runtime::{Runtime, RuntimeFlavor};
use tokio::sync::{Notify, Semaphore, mpsc};
use tokio::task::JoinHandle;

use self::key_limits::{KeyUsageDelta, RequestKeyLimiter};
use crate::common::upstream_error::RawUpstreamError;
#[cfg(test)]
use crate::storage::postgres::PostgresUsageStore;
#[cfg(test)]
use crate::storage::redis::RedisStore;

mod dashboard;
pub mod key_limits;
pub mod ports;
mod query;
mod record;
mod recorder;
mod statistics;
#[cfg(test)]
use ports::ignore_usage_record;
use ports::{UsageObservability, UsagePersistence, UsageRecordObserver};

#[allow(unused_imports)]
pub use dashboard::*;
#[allow(unused_imports)]
pub use query::*;
#[allow(unused_imports)]
pub use record::*;
#[allow(unused_imports)]
pub use recorder::*;
pub use statistics::*;

const DEFAULT_QUERY_LIMIT: usize = 100;
const DEFAULT_PAGE_QUERY_LIMIT: usize = 20;
const MAX_QUERY_LIMIT: usize = 1000;
const USAGE_WRITER_QUEUE_CAPACITY: usize = 4096;
const USAGE_WRITER_MAX_ATTEMPTS: u32 = 3;
const USAGE_WRITER_BATCH_MAX: usize = 512;
const USAGE_WRITER_BATCH_COALESCE_DELAY: StdDuration = StdDuration::from_millis(10);
const USAGE_WRITER_POSTGRES_TIMEOUT_SECS: u64 = 5;
const USAGE_REDIS_WRITER_QUEUE_CAPACITY: usize = 4096;
const USAGE_REDIS_WRITER_BATCH_MAX: usize = 64;
const USAGE_REDIS_WRITER_BATCH_COALESCE_DELAY: StdDuration = StdDuration::from_millis(10);
const USAGE_REDIS_WRITER_TIMEOUT_SECS: u64 = 2;
const USAGE_WRITER_ABORT_JOIN_TIMEOUT: StdDuration = StdDuration::from_millis(100);
const USAGE_DASHBOARD_POSTGRES_TIMEOUT_SECS: u64 = 120;

const USAGE_DASHBOARD_REDIS_TIMEOUT_SECS: u64 = 2;
const USAGE_DASHBOARD_MAX_CONCURRENT_QUERIES: usize = 2;
const USAGE_DASHBOARD_GATE_WAIT_MS: u64 = 30_000;
const USAGE_POSTGRES_FALLBACK_CACHE_TTL: StdDuration = StdDuration::from_secs(1);
const ERROR_DIAGNOSTIC_MAX_TEXT_BYTES: usize = 2048;
const ERROR_DIAGNOSTIC_MAX_METADATA_BYTES: usize = 8192;
const ERROR_DIAGNOSTIC_MAX_STRING_BYTES: usize = 512;
const ERROR_DIAGNOSTIC_MAX_ARRAY_ITEMS: usize = 20;
const REQUEST_REJECTION_ERROR_TYPE: &str = "request_rejection";
const REQUEST_REJECTION_ERROR_MESSAGE: &str = "request rejected before upstream dispatch";

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tokio::sync::{Notify, Semaphore};

    /// 路由前缀取最后一个 `/v1/` 之前的部分，也就是路由键；不带平台的入口路径（迁移前的历史记录）归到 `/`。
    #[test]
    fn route_prefix_comes_from_the_last_v1_segment() {
        for (endpoint, expected) in [
            ("/claude/v1/messages", "/claude"),
            ("/claude/v1/messages/count_tokens", "/claude"),
            ("/gemini/v1/models/x:generateContent", "/gemini"),
            ("/v1/messages", "/"),
            ("/v1/messages/count_tokens", "/"),
            ("/claude/cc/v1/messages", "/claude/cc"),
            ("/claude/cc/v1/messages/count_tokens", "/claude/cc"),
            ("/claude/team-a/v1/messages", "/claude/team-a"),
            ("/claude/v1/v1/messages", "/claude/v1"),
            ("/claude/cc/v1", "/claude/cc"),
            ("  /claude/ha/v1/messages  ", "/claude/ha"),
            ("", "unknown"),
            ("unknown", "unknown"),
            ("/healthz", "/healthz"),
        ] {
            assert_eq!(
                usage_route_prefix_for_endpoint(endpoint),
                expected,
                "{endpoint}"
            );
        }
        assert_eq!(normalize_usage_route_filter(" "), None);
        assert_eq!(normalize_usage_route_filter("/").as_deref(), Some("/"));
        assert_eq!(
            normalize_usage_route_filter("/claude/cc/").as_deref(),
            Some("/claude/cc")
        );
        assert_eq!(
            normalize_usage_route_filter("claude/cc").as_deref(),
            Some("/claude/cc")
        );
        assert_eq!(
            normalize_usage_route_filter("/claude").as_deref(),
            Some("/claude")
        );
    }

    /// 内存查询的路由筛选与 PgSQL 同一口径：按路由键精确匹配，默认路由不吞同平台的其它路由，
    /// 同名路由不跨平台。
    #[test]
    fn record_matches_route_filter_by_exact_prefix() {
        let mut default_route = record("default", 0, UsageSource::UpstreamMetadata);
        default_route.endpoint = "/claude/v1/messages".to_string();
        let mut cc = record("cc", 0, UsageSource::UpstreamMetadata);
        cc.endpoint = "/claude/cc/v1/messages".to_string();
        let mut gemini_cc = record("gemini-cc", 0, UsageSource::UpstreamMetadata);
        gemini_cc.endpoint = "/gemini/cc/v1beta/models/{model}:generateContent".to_string();
        // 迁移前的历史记录：入口路径不带平台，统计里归到 "/"。
        let mut legacy = record("legacy", 0, UsageSource::UpstreamMetadata);
        legacy.endpoint = "/v1/messages".to_string();
        let query = |route: &str| UsageRecordQuery {
            route: Some(route.to_string()),
            ..UsageRecordQuery::default()
        };
        assert!(record_matches(&default_route, &query("/claude")));
        assert!(!record_matches(&cc, &query("/claude")));
        assert!(!record_matches(&gemini_cc, &query("/claude")));
        assert!(record_matches(&cc, &query("/claude/cc")));
        assert!(!record_matches(&gemini_cc, &query("/claude/cc")));
        assert!(record_matches(&gemini_cc, &query("/gemini/cc/")));
        assert!(!record_matches(&cc, &query("/gemini/cc")));
        assert!(record_matches(&legacy, &query("/")));
        assert!(!record_matches(&default_route, &query("/")));
        assert!(!record_matches(&legacy, &query("/claude")));
        assert!(record_matches(&cc, &query("  ")));
    }

    /// 请求密钥的“积分”限额按账号成本（上游原始成本 × 账号倍率）计数，不再固定写 0。
    #[test]
    fn key_usage_delta_counts_credits_as_account_cost() {
        let mut record = record_with_time(
            "key-delta",
            30,
            UsageSource::UpstreamMetadata,
            Utc::now().to_rfc3339(),
        );
        record.estimated_cost_usd = 0.5;
        record.account_cost_usd = 0.125;
        record.compat_input_tokens = 10;
        record.output_tokens = 20;
        record.cache_read_input_tokens = 30;
        record.cache_creation_input_tokens = 5;
        let delta = key_usage_delta_for_record(&record);
        assert_eq!(delta.cost_usd, 0.5);
        assert_eq!(delta.credits, 0.125);
        assert_eq!(delta.tokens, 65.0);

        // 没有账号成本（本地/拒绝记录）时积分为 0，负数也不会倒扣。
        record.account_cost_usd = -1.0;
        assert_eq!(key_usage_delta_for_record(&record).credits, 0.0);
    }

    #[test]
    fn latency_trace_serializes_new_backlog_fields_in_camel_case_and_omits_absent_values() {
        let trace = UsageLatencyTrace {
            credential_dispatch_elapsed_ms: Some(40),
            upstream_header_wait_ms: Some(16),
            ..UsageLatencyTrace::default()
        };
        let value = serde_json::to_value(&trace).expect("latency trace JSON");
        assert_eq!(value["credentialDispatchElapsedMs"], 40);
        assert_eq!(value["upstreamHeaderWaitMs"], 16);
        assert!(value.get("upstreamHeaderMs").is_none());

        let empty = serde_json::to_value(UsageLatencyTrace::default()).expect("empty trace JSON");
        assert_eq!(empty, serde_json::json!({}));
    }

    #[test]
    fn usage_overview_range_rejects_unknown_preset_and_aligns_custom_range() {
        let now = DateTime::parse_from_rfc3339("2026-10-02T07:00:00Z")
            .unwrap()
            .with_timezone(&Utc);

        let unknown = resolve_usage_overview_spec(
            now,
            Some("Asia/Shanghai"),
            Some("not-a-range"),
            None,
            None,
            None,
            None,
        )
        .expect_err("unknown overview range must be rejected");
        assert!(unknown.to_string().contains("range 只支持"));

        let custom = resolve_usage_overview_spec(
            now,
            Some("Asia/Shanghai"),
            None,
            Some("2026-10-02T00:15:00+08:00"),
            Some("2026-10-02T02:20:00+08:00"),
            Some("hour"),
            Some(99),
        )
        .expect("custom overview range");
        assert_eq!(custom.from.to_rfc3339(), "2026-10-01T16:00:00+00:00");
        assert_eq!(custom.to.to_rfc3339(), "2026-10-01T19:00:00+00:00");
        assert_eq!(custom.granularity, "hour");
        assert_eq!(custom.top_n, 50);
    }

    #[test]
    fn usage_overview_hourly_granularity_is_capped_to_about_a_week() {
        let now = DateTime::parse_from_rfc3339("2026-10-02T07:20:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let week = resolve_usage_overview_spec(
            now,
            Some("Asia/Shanghai"),
            Some("last7d"),
            None,
            None,
            Some("hour"),
            None,
        )
        .expect("rolling last7d must allow hourly buckets");
        assert_eq!(week.granularity, "hour");

        let month = resolve_usage_overview_spec(
            now,
            Some("Asia/Shanghai"),
            Some("last30d"),
            None,
            None,
            Some("hour"),
            None,
        )
        .expect_err("30 days of hourly buckets must be rejected");
        assert!(month.to_string().contains("按小时聚合最多支持"));

        let month_default = resolve_usage_overview_spec(
            now,
            Some("Asia/Shanghai"),
            Some("last30d"),
            None,
            None,
            None,
            None,
        )
        .expect("default granularity for long ranges stays daily");
        assert_eq!(month_default.granularity, "day");
    }

    #[test]
    fn usage_overview_series_point_deserializes_without_breakdowns() {
        let point: UsageOverviewSeriesPoint = serde_json::from_value(serde_json::json!({
            "bucketStart": "2026-10-02T00:00:00Z",
            "label": "10-02 08:00",
            "all": series_metrics_json(),
            "local": series_metrics_json(),
            "external": series_metrics_json(),
        }))
        .expect("cached overview without breakdown fields stays readable");
        assert_eq!(point.external.raw_cost_usd, 0.0);
    }

    fn series_metrics_json() -> serde_json::Value {
        serde_json::json!({
            "requests": 1,
            "errorRequests": 0,
            "inputTokens": 1,
            "outputTokens": 1,
            "cacheReadInputTokens": 0,
            "cacheCreationInputTokens": 0,
            "estimatedCostUsd": 0.1,
            "originalCostUsd": 0.1,
            "upstreamMeteringUsage": 0.5,
        })
    }

    fn record_with_time(
        id: &str,
        cache_read: i32,
        source: UsageSource,
        created_at: String,
    ) -> UsageRecord {
        UsageRecord {
            route_id: None,
            config_generation: None,
            platform: crate::common::contracts::platform::Platform::Claude,
            account_cost_usd: 0.0,
            id: id.to_string(),
            created_at,
            endpoint: "/claude/v1/messages".to_string(),
            stream: true,
            model: "claude-sonnet-4-5".to_string(),
            requested_max_tokens: None,
            downstream_stop_reason: None,
            upstream_model: None,
            external_outbound_model: None,
            upstream_response_model: None,
            model_resolution_source: None,
            model_resolution_note: None,
            conversation_id: Some("session-a".to_string()),
            request_api_key_id: Some("request-key-a".to_string()),
            credential_id: Some(1),
            credential_label: Some("test@example.com".to_string()),
            status: UsageRecordStatus::Success,
            usage_source: source,
            raw_usage: None,
            raw_upstream_usage: None,
            total_input_tokens: 100,
            compat_input_tokens: 50,
            billable_input_tokens: 50,
            output_tokens: 10,
            cache_read_input_tokens: cache_read,
            cache_creation_input_tokens: 5,
            cache_creation_5m_input_tokens: 5,
            cache_creation_1h_input_tokens: 0,
            estimated_cost_usd: 0.001,
            original_cost_usd: 0.001,

            pricing_available: true,
            pricing_model: Some("claude-sonnet-4-5".to_string()),
            duration_ms: 10,
            first_token_latency_ms: None,
            response_latency_ms: Some(10),
            latency_trace: None,
            simulated: source.is_simulated(),

            route_kind: None,
            route_subtype: None,

            account_id: None,
            account_name: None,
            external_attempts: Vec::new(),
            usage_projection_applied: None,
            account_billing: None,
            error_type: None,
            error_message: None,
            error_detail: None,
            error_status_code: None,
            error_source: None,
            error_id: None,
            error_metadata: None,
            raw_upstream_error: None,
            public_error_status_code: None,
            public_error_type: None,
            public_error_message: None,
            payload_breakdown: None,
            payload_guard_report: None,
        }
    }

    pub(super) fn record(id: &str, cache_read: i32, source: UsageSource) -> UsageRecord {
        record_with_time(id, cache_read, source, Utc::now().to_rfc3339())
    }

    #[test]
    fn record_observer_receives_normalized_cleanup_rejections_but_not_shutdown_rejections() {
        static OBSERVED: std::sync::Mutex<Vec<UsageRecord>> = std::sync::Mutex::new(Vec::new());
        fn observe(record: &UsageRecord) {
            OBSERVED.lock().unwrap().push(record.clone());
        }

        let recorder = UsageRecorder::new_with_observer(2, observe);
        recorder.cleanup_watermark_micros.store(
            (Utc::now() + ChronoDuration::minutes(1)).timestamp_micros(),
            Ordering::Release,
        );
        let mut rejected = record("observed-cleanup-rejection", 0, UsageSource::None);
        rejected.status = UsageRecordStatus::Error;
        rejected.error_metadata = Some(json!({"requestId": "duplicate", "reason": "retained"}));
        assert_eq!(
            recorder.record(rejected),
            UsageRecordOutcome::RejectedCleanupWatermark
        );
        let observed = std::mem::take(&mut *OBSERVED.lock().unwrap());
        assert_eq!(observed.len(), 1);
        assert_eq!(observed[0].id, "observed-cleanup-rejection");
        let metadata = observed[0].error_metadata.as_ref().unwrap();
        assert!(metadata.get("requestId").is_none());
        assert_eq!(metadata["reason"], "retained");
        assert!(recorder.records_snapshot().is_empty());

        recorder.accepting.store(false, Ordering::Release);
        assert_eq!(
            recorder.record(record(
                "unobserved-shutdown-rejection",
                0,
                UsageSource::None
            )),
            UsageRecordOutcome::RejectedShuttingDown
        );
        assert!(OBSERVED.lock().unwrap().is_empty());
    }

    #[test]
    fn usage_record_limit_change_applies_immediately_and_trims_down() {
        let recorder = UsageRecorder::new(5);
        for index in 0..5 {
            recorder.record(record(
                &format!("limit-{index}"),
                0,
                UsageSource::UpstreamMetadata,
            ));
        }
        assert_eq!(recorder.records_snapshot().len(), 5);
        // 调小：当场裁掉最旧的，保留最新的。
        recorder.set_limit(2);
        let kept: Vec<String> = recorder
            .records_snapshot()
            .into_iter()
            .map(|r| r.id)
            .collect();
        assert_eq!(kept, vec!["limit-3".to_string(), "limit-4".to_string()]);
        assert_eq!(recorder.writer_stats().in_memory_limit, 2);
        // 调大：之后的写入按新上限保留。
        recorder.set_limit(4);
        for index in 5..8 {
            recorder.record(record(
                &format!("limit-{index}"),
                0,
                UsageSource::UpstreamMetadata,
            ));
        }
        assert_eq!(recorder.records_snapshot().len(), 4);
        // 0 视为 1，避免把内存列表关成空。
        recorder.set_limit(0);
        assert_eq!(recorder.records_snapshot().len(), 1);
    }

    #[test]
    fn sampled_request_rejection_factory_preserves_bounded_contract_for_five_rounds() {
        const CASES: [(&str, &str, http::StatusCode, u64); 5] = [
            (
                "rpm_limit",
                "request_admission",
                http::StatusCode::TOO_MANY_REQUESTS,
                1,
            ),
            (
                "concurrency_full",
                "request_admission",
                http::StatusCode::TOO_MANY_REQUESTS,
                2,
            ),
            (
                "body_too_large",
                "request_body",
                http::StatusCode::PAYLOAD_TOO_LARGE,
                4,
            ),
            (
                "provider_unavailable",
                "provider_preflight",
                http::StatusCode::SERVICE_UNAVAILABLE,
                8,
            ),
            (
                "payload_guard_rejected",
                "payload_guard",
                http::StatusCode::BAD_REQUEST,
                16,
            ),
        ];

        for (round, (reason, stage, status, observed_count)) in CASES.into_iter().enumerate() {
            let request_id = format!("sampled-rejection-{round}");
            let request_api_key_id = format!("request-key-digest-{round}");
            let usage = sampled_request_rejection_usage_record(
                &request_id,
                "/claude/v1/messages",
                Some(request_api_key_id.clone()),
                reason,
                stage,
                status,
                observed_count,
            );

            assert_eq!(usage.id, request_id, "round {round}");
            assert!(
                DateTime::parse_from_rfc3339(&usage.created_at).is_ok(),
                "round {round}"
            );
            assert_eq!(usage.endpoint, "/claude/v1/messages", "round {round}");
            assert!(!usage.stream, "round {round}");
            assert_eq!(usage.model, "unknown", "round {round}");
            assert_eq!(
                usage.request_api_key_id.as_deref(),
                Some(request_api_key_id.as_str()),
                "round {round}"
            );
            assert_eq!(usage.status, UsageRecordStatus::Error, "round {round}");
            assert_eq!(usage.usage_source, UsageSource::None, "round {round}");
            assert_eq!(usage.total_input_tokens, 0, "round {round}");
            assert_eq!(usage.compat_input_tokens, 0, "round {round}");
            assert_eq!(usage.billable_input_tokens, 0, "round {round}");
            assert_eq!(usage.output_tokens, 0, "round {round}");
            assert_eq!(usage.cache_read_input_tokens, 0, "round {round}");
            assert_eq!(usage.cache_creation_input_tokens, 0, "round {round}");
            assert_eq!(usage.cache_creation_5m_input_tokens, 0, "round {round}");
            assert_eq!(usage.cache_creation_1h_input_tokens, 0, "round {round}");
            assert_eq!(usage.estimated_cost_usd, 0.0, "round {round}");
            assert_eq!(usage.original_cost_usd, 0.0, "round {round}");
            assert!(!usage.pricing_available, "round {round}");
            assert_eq!(
                usage.error_type.as_deref(),
                Some(REQUEST_REJECTION_ERROR_TYPE),
                "round {round}"
            );
            assert_eq!(
                usage.error_source.as_deref(),
                Some(REQUEST_REJECTION_ERROR_TYPE),
                "round {round}"
            );
            assert_eq!(
                usage.error_message.as_deref(),
                Some(REQUEST_REJECTION_ERROR_MESSAGE),
                "round {round}"
            );
            assert_eq!(
                usage.error_detail,
                Some(format!(
                    "{REQUEST_REJECTION_ERROR_TYPE} stage={stage} reason={reason}"
                )),
                "round {round}"
            );
            assert_eq!(
                usage.error_status_code,
                Some(status.as_u16()),
                "round {round}"
            );
            assert_eq!(usage.error_id.as_deref(), Some(request_id.as_str()));
            assert_eq!(
                usage.error_metadata,
                Some(json!({
                    "sampled": true,
                    "observedCount": observed_count,
                    "observedCountIsExact": false,
                    "stage": stage,
                    "reason": reason,
                })),
                "round {round}"
            );
            assert!(usage.public_error_message.is_none(), "round {round}");
            assert!(usage.payload_breakdown.is_none(), "round {round}");
            assert!(usage.payload_guard_report.is_none(), "round {round}");
        }
    }

    #[test]
    fn rejection_error_detail_names_diagnostic_categories_without_free_text_for_five_rounds() {
        for round in 0..5 {
            let usage = sampled_request_rejection_usage_record_with_metadata_and_context(
                crate::common::contracts::platform::Platform::Claude,
                &format!("req_local_body_prepare_{round}"),
                "/claude/cc/v1/messages",
                None,
                "local_body_prepare",
                "local_body_prepare",
                http::StatusCode::BAD_REQUEST,
                1,
                Some(json!({
                    "localBodyPrepareKind": "conversion_error",
                    "localBodyPrepareCategory": "invalid_image_data",
                    "localBodyPrepareDiagnostic": "invalid image data for media_type: secret-user-text",
                    "entryReason": "has spaces and user text",
                })),
                None,
            );
            let detail = usage.error_detail.expect("rejection detail");
            assert_eq!(
                detail,
                "request_rejection stage=local_body_prepare reason=local_body_prepare kind=conversion_error category=invalid_image_data",
                "round {round}"
            );
            assert!(!detail.contains("secret-user-text"));
            assert!(!detail.contains("user text"));
        }
    }

    type TestWriterFixture = (
        Arc<UsageRecorder>,
        Arc<Mutex<Vec<String>>>,
        Arc<Notify>,
        Arc<Semaphore>,
    );

    struct ImmediateUsagePersistence {
        persisted: Arc<Mutex<Vec<String>>>,
        pause: Option<(Arc<Notify>, Arc<Semaphore>)>,
    }

    impl UsagePersistence for ImmediateUsagePersistence {
        fn record_batch<'a>(
            &'a self,
            records: Vec<UsageRecord>,
        ) -> ports::UsageFuture<'a, anyhow::Result<()>> {
            Box::pin(async move {
                if let Some((started, gate)) = &self.pause {
                    started.notify_one();
                    let _permit = gate.acquire().await.expect("persistence gate open");
                }
                self.persisted
                    .lock()
                    .extend(records.into_iter().map(|record| record.id));
                Ok(())
            })
        }

        fn soft_delete_cleanup_watermark<'a>(
            &'a self,
        ) -> ports::UsageFuture<'a, anyhow::Result<Option<DateTime<Utc>>>> {
            Box::pin(async { Ok(None) })
        }

        fn query<'a>(
            &'a self,
            _query: UsageRecordQuery,
        ) -> ports::UsageFuture<'a, anyhow::Result<UsageRecordsResult>> {
            Box::pin(async { anyhow::bail!("unused test query") })
        }

        fn query_page<'a>(
            &'a self,
            _query: UsageRecordQuery,
            _page: usize,
            _limit: usize,
        ) -> ports::UsageFuture<'a, anyhow::Result<UsageRecordsPageResult>> {
            Box::pin(async { anyhow::bail!("unused test page query") })
        }

        fn summary<'a>(
            &'a self,
            _high_cache_threshold: i32,
        ) -> ports::UsageFuture<'a, anyhow::Result<UsageSummary>> {
            Box::pin(async { anyhow::bail!("unused test summary query") })
        }

        fn dashboard<'a>(
            &'a self,
            _timezone: Option<&'a str>,
            _high_cache_threshold: i32,
        ) -> ports::UsageFuture<'a, anyhow::Result<UsageDashboardResponse>> {
            Box::pin(async { anyhow::bail!("unused test dashboard query") })
        }

        fn dashboard_windows_only<'a>(
            &'a self,
            _timezone: Option<&'a str>,
            _high_cache_threshold: i32,
        ) -> ports::UsageFuture<'a, anyhow::Result<ports::UsageDashboardWindowsData>> {
            Box::pin(async { anyhow::bail!("unused test dashboard query") })
        }

        fn dashboard_series_only<'a>(
            &'a self,
            _timezone: Option<&'a str>,
        ) -> ports::UsageFuture<'a, anyhow::Result<ports::UsageDashboardSeriesData>> {
            Box::pin(async { anyhow::bail!("unused test dashboard query") })
        }

        fn dashboard_top_only<'a>(
            &'a self,
        ) -> ports::UsageFuture<'a, anyhow::Result<ports::UsageDashboardTopData>> {
            Box::pin(async { anyhow::bail!("unused test dashboard query") })
        }

        fn dashboard_top_for_window<'a>(
            &'a self,
            _timezone: Option<&'a str>,
            _window_key: &'a str,
        ) -> ports::UsageFuture<'a, anyhow::Result<ports::UsageDashboardTopData>> {
            Box::pin(async { anyhow::bail!("unused test dashboard query") })
        }

        fn dashboard_breakdown_only<'a>(
            &'a self,
            _timezone: Option<&'a str>,
            _window_key: &'a str,
        ) -> ports::UsageFuture<'a, anyhow::Result<ports::UsageDashboardBreakdownData>> {
            Box::pin(async { anyhow::bail!("unused test dashboard query") })
        }

        fn dashboard_account_billing_only<'a>(
            &'a self,
            _timezone: Option<&'a str>,
            _window_key: &'a str,
        ) -> ports::UsageFuture<'a, anyhow::Result<ports::UsageDashboardAccountBillingData>>
        {
            Box::pin(async { anyhow::bail!("unused test dashboard query") })
        }

        fn dashboard_overview<'a>(
            &'a self,
            _spec: &'a UsageOverviewSpec,
        ) -> ports::UsageFuture<'a, anyhow::Result<UsageOverviewResponse>> {
            Box::pin(async { anyhow::bail!("unused test dashboard query") })
        }

        fn account_latency<'a>(
            &'a self,
            _spec: &'a UsageOverviewSpec,
            _account_id: Option<u64>,
        ) -> ports::UsageFuture<'a, anyhow::Result<UsageAccountLatencyResponse>> {
            Box::pin(async { anyhow::bail!("unused test dashboard query") })
        }

        fn route_latency<'a>(
            &'a self,
            _spec: &'a UsageOverviewSpec,
        ) -> ports::UsageFuture<'a, anyhow::Result<UsageRouteLatencyResponse>> {
            Box::pin(async { anyhow::bail!("unused test dashboard query") })
        }

        fn account_usage_risk<'a>(
            &'a self,
            _query: UsageAccountRiskQuery,
            _cost_config: UsageAccountRiskCostConfig,
        ) -> ports::UsageFuture<'a, anyhow::Result<UsageAccountRiskResponse>> {
            Box::pin(async { anyhow::bail!("unused test risk query") })
        }
    }

    fn recorder_with_test_writer(
        capacity: usize,
        pause_first: bool,
        independent_worker: bool,
    ) -> TestWriterFixture {
        let progress = Arc::new(UsageWriterProgress::default());
        let worker_progress = progress.clone();
        let persisted = Arc::new(Mutex::new(Vec::new()));
        let worker_persisted = persisted.clone();
        let started = Arc::new(Notify::new());
        let worker_started = started.clone();
        let gate = Arc::new(Semaphore::new(0));
        let worker_gate = gate.clone();
        let (sender, mut receiver) = mpsc::channel::<UsageRecord>(capacity.max(1));
        let worker = async move {
            let mut first = true;
            while let Some(record) = receiver.recv().await {
                if first && pause_first {
                    worker_started.notify_one();
                    let _permit = worker_gate.acquire().await.expect("test gate open");
                }
                first = false;
                worker_persisted.lock().push(record.id);
                worker_progress.mark_finished(1);
            }
        };
        let task = if independent_worker {
            usage_fallback_runtime().spawn(worker)
        } else {
            tokio::spawn(worker)
        };
        let recorder = Arc::new(UsageRecorder {
            records: Mutex::new(RecentUsageRecords::with_capacity(16)),
            limit: AtomicUsize::new(16),
            observer: ignore_usage_record,
            postgres_store: None,
            redis_store: None,
            writer: Some(Arc::new(UsageWriterControl::new(
                sender, task, progress, None,
            ))),
            redis_writer: None,
            dashboard_query_gate: Arc::new(Semaphore::new(USAGE_DASHBOARD_MAX_CONCURRENT_QUERIES)),
            postgres_summary_cache: Mutex::new(None),
            postgres_dashboard_cache: Mutex::new(None),
            lifecycle: Arc::new(tokio::sync::RwLock::new(())),
            accepting: Arc::new(AtomicBool::new(true)),
            shutdown: Arc::new(UsageShutdownState::default()),
            rejected_after_shutdown: AtomicU64::new(0),
            cleanup_watermark_micros: AtomicI64::new(0),
            platform_cleanup_watermarks: Mutex::new(HashMap::new()),
            rejected_by_cleanup_watermark: AtomicU64::new(0),
            backpressured_persist_records: AtomicU64::new(0),
            sampled_out_rejection_records: AtomicU64::new(0),
            rejection_persist_sampler: crate::common::log_throttle::LogThrottle::new(
                StdDuration::from_secs(1),
            ),
            backpressured_redis_records: AtomicU64::new(0),
            dropped_persist_records: Arc::new(AtomicU64::new(0)),
            dropped_redis_records: Arc::new(AtomicU64::new(0)),
            key_limits: OnceLock::new(),
        });
        (recorder, persisted, started, gate)
    }

    async fn wait_for_backpressure(recorder: &UsageRecorder, expected: u64) {
        tokio::time::timeout(StdDuration::from_secs(2), async {
            while recorder
                .writer
                .as_ref()
                .unwrap()
                .waiting_admissions
                .load(Ordering::Acquire)
                < expected
            {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("admission should register its FIFO waiter");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn synchronous_store_bridge_works_inside_current_thread_runtime() {
        let value = block_on_usage_store(async {
            tokio::time::sleep(StdDuration::from_millis(1)).await;
            Ok::<_, anyhow::Error>(42)
        })
        .unwrap();

        assert_eq!(value, 42);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn usage_store_bridge_does_not_drive_future_on_current_tokio_worker() {
        let caller_thread = std::thread::current().id();
        let future_thread = block_on_usage_runtime(async move { std::thread::current().id() })
            .expect("usage runtime bridge should run");

        assert_ne!(
            future_thread, caller_thread,
            "usage/dashboard storage futures must not be driven on the HTTP Tokio worker"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn dashboard_query_gate_bounds_non_core_usage_queries() {
        let recorder = Arc::new(UsageRecorder::new(16));
        let active = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let peak = Arc::new(std::sync::atomic::AtomicUsize::new(0));

        let mut holders = Vec::new();
        for index in 0..USAGE_DASHBOARD_MAX_CONCURRENT_QUERIES {
            let recorder = recorder.clone();
            let active = active.clone();
            let peak = peak.clone();
            holders.push(tokio::task::spawn_blocking(move || {
                recorder
                    .dashboard_query("test dashboard query", 1, async move {
                        let now_active = active.fetch_add(1, Ordering::SeqCst) + 1;
                        peak.fetch_max(now_active, Ordering::SeqCst);
                        tokio::time::sleep(StdDuration::from_millis(250)).await;
                        active.fetch_sub(1, Ordering::SeqCst);
                        Ok::<_, anyhow::Error>(index)
                    })
                    .unwrap()
            }));
        }

        let started = Instant::now();
        while active.load(Ordering::SeqCst) < USAGE_DASHBOARD_MAX_CONCURRENT_QUERIES {
            assert!(
                started.elapsed() < StdDuration::from_secs(1),
                "dashboard holder queries did not acquire the gate"
            );
            tokio::time::sleep(StdDuration::from_millis(5)).await;
        }

        let queued_recorder = recorder.clone();
        let queued_active = active.clone();
        let queued_peak = peak.clone();
        let queued = tokio::task::spawn_blocking(move || {
            queued_recorder
                .dashboard_query("test dashboard query", 1, async move {
                    let now_active = queued_active.fetch_add(1, Ordering::SeqCst) + 1;
                    queued_peak.fetch_max(now_active, Ordering::SeqCst);
                    queued_active.fetch_sub(1, Ordering::SeqCst);
                    Ok::<_, anyhow::Error>(999usize)
                })
                .unwrap()
        });
        tokio::time::sleep(StdDuration::from_millis(50)).await;
        assert!(
            !queued.is_finished(),
            "third dashboard query should wait behind the gate instead of bypassing it"
        );

        for holder in holders {
            holder.await.unwrap();
        }
        assert_eq!(queued.await.unwrap(), 999);
        assert_eq!(
            peak.load(Ordering::SeqCst),
            USAGE_DASHBOARD_MAX_CONCURRENT_QUERIES
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn dashboard_windows_uses_redis_observability_without_postgres_for_three_rounds() {
        let Some(redis_url) = crate::storage::integration_test_url("CLAUDE_POOL_TEST_REDIS_URL")
        else {
            eprintln!("跳过 Redis 集成测试：未设置 CLAUDE_POOL_TEST_REDIS_URL");
            return;
        };
        let mut config = crate::config::Config::default();
        config.redis.url = Some(redis_url);
        config.redis.key_prefix = format!(
            "claude_pool:test:recorder-dashboard-redis-first:{}",
            uuid::Uuid::new_v4()
        );
        let redis = Arc::new(RedisStore::connect(&config).await.unwrap());
        redis.clear_usage_summary().await.unwrap();

        for round in 0..3 {
            let mut usage = record(
                &format!("recorder-dashboard-redis-first-{round}"),
                1_000,
                UsageSource::UpstreamMetadata,
            );
            usage.total_input_tokens = 1_200;
            usage.billable_input_tokens = 1_200;
            redis.record_usage_summary(&usage).await.unwrap();

            let recorder = UsageRecorder {
                records: Mutex::new(RecentUsageRecords::with_capacity(16)),
                limit: AtomicUsize::new(16),
                observer: ignore_usage_record,
                postgres_store: None,
                redis_store: Some(redis.clone()),
                writer: None,
                redis_writer: None,
                dashboard_query_gate: Arc::new(Semaphore::new(
                    USAGE_DASHBOARD_MAX_CONCURRENT_QUERIES,
                )),
                postgres_summary_cache: Mutex::new(None),
                postgres_dashboard_cache: Mutex::new(None),
                lifecycle: Arc::new(tokio::sync::RwLock::new(())),
                accepting: Arc::new(AtomicBool::new(true)),
                shutdown: Arc::new(UsageShutdownState::default()),
                rejected_after_shutdown: AtomicU64::new(0),
                cleanup_watermark_micros: AtomicI64::new(0),
                platform_cleanup_watermarks: Mutex::new(HashMap::new()),
                rejected_by_cleanup_watermark: AtomicU64::new(0),
                backpressured_persist_records: AtomicU64::new(0),
                sampled_out_rejection_records: AtomicU64::new(0),
                rejection_persist_sampler: crate::common::log_throttle::LogThrottle::new(
                    StdDuration::from_secs(1),
                ),
                backpressured_redis_records: AtomicU64::new(0),
                dropped_persist_records: Arc::new(AtomicU64::new(0)),
                dropped_redis_records: Arc::new(AtomicU64::new(0)),
                key_limits: OnceLock::new(),
            };

            let windows = recorder.dashboard_windows(Some("UTC"), 500).unwrap();
            let last24h = windows
                .windows
                .iter()
                .find(|window| window.key == "last24h")
                .unwrap();
            assert_eq!(last24h.summary.total_requests, round + 1);
            assert_eq!(last24h.summary.high_cache_requests, round + 1);
            assert_eq!(
                last24h.summary.total_input_tokens,
                (round + 1) as i64 * 1_200
            );
        }

        redis.clear_usage_summary().await.unwrap();
    }

    #[tokio::test]
    async fn in_memory_usage_cleanup_watermark_rejects_replay_for_three_rounds() {
        let recorder = UsageRecorder::new(32);

        for round in 0..3 {
            let mut old = record(
                &format!("memory-cleanup-old-round-{round}"),
                0,
                UsageSource::None,
            );
            old.created_at = Utc::now().to_rfc3339();
            assert_eq!(recorder.record(old.clone()), UsageRecordOutcome::Accepted);
            tokio::time::sleep(StdDuration::from_millis(2)).await;
            let cutoff = Utc::now();
            assert_eq!(
                recorder.advance_cleanup_watermark(cutoff).await.unwrap(),
                1,
                "round {round}: the pre-cutoff memory record is removed"
            );
            assert_eq!(
                recorder.record(old),
                UsageRecordOutcome::RejectedCleanupWatermark,
                "round {round}: late memory replay is rejected"
            );

            let mut new = record(
                &format!("memory-cleanup-new-round-{round}"),
                0,
                UsageSource::None,
            );
            new.created_at = Utc::now().to_rfc3339();
            assert_eq!(recorder.record(new), UsageRecordOutcome::Accepted);
            assert_eq!(recorder.remove_memory_records_before(Utc::now()), 1);
        }

        assert_eq!(recorder.writer_stats().rejected_by_cleanup_watermark, 3);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "timing-sensitive: flakes on loaded CI runners; run by the non-blocking 'Timing-sensitive tests' CI job"]
    async fn production_postgres_only_usage_never_materializes_redis_for_five_rounds() {
        let Some(postgres_url) =
            crate::storage::integration_test_url("CLAUDE_POOL_TEST_POSTGRES_URL")
        else {
            eprintln!("跳过 PgSQL+Redis 集成测试：未设置 CLAUDE_POOL_TEST_POSTGRES_URL");
            return;
        };
        let Some(redis_url) = crate::storage::integration_test_url("CLAUDE_POOL_TEST_REDIS_URL")
        else {
            eprintln!("跳过 PgSQL+Redis 集成测试：未设置 CLAUDE_POOL_TEST_REDIS_URL");
            return;
        };
        let mut config = crate::config::Config::default();
        config.postgres.url = Some(postgres_url);
        config.postgres.max_connections = 2;
        config.redis.url = Some(redis_url);
        config.redis.key_prefix = format!(
            "claude_pool:test:usage-postgres-only:{}",
            uuid::Uuid::new_v4()
        );
        let postgres = Arc::new(
            crate::storage::postgres::PostgresStore::connect_test(&config)
                .await
                .unwrap(),
        );
        let postgres_usage = Arc::new(PostgresUsageStore::new(postgres.clone()));
        let redis = RedisStore::connect(&config).await.unwrap();
        assert_eq!(redis.clear_usage_summary().await.unwrap(), 0);

        let recorder = Arc::new(UsageRecorder::with_postgres(1024, postgres_usage));
        for round in 0..5 {
            for index in 0..128 {
                assert_eq!(
                    recorder.record(record(
                        &format!("postgres-only-round-{round}-record-{index}"),
                        600,
                        UsageSource::UpstreamMetadata,
                    )),
                    UsageRecordOutcome::Accepted,
                );
            }

            let drained = recorder.drain(StdDuration::from_secs(5)).await;
            assert!(drained.postgres.drained, "round {round}: PostgreSQL writer");
            assert_eq!(drained.redis, UsageWriterDrainStatus::default());
            let stats = recorder.writer_stats();
            assert!(!stats.redis_enabled, "round {round}");
            assert!(!stats.redis_queue_enabled, "round {round}");
            assert_eq!(stats.redis_writer_accepted, 0, "round {round}");
            assert_eq!(stats.redis_writer_finished, 0, "round {round}");
            assert_eq!(stats.dropped_redis_records, 0, "round {round}");
            assert_eq!(
                recorder.summary(500).total_requests,
                (round + 1) * 128,
                "round {round}: PostgreSQL is the usage authority",
            );
            assert_eq!(
                redis.clear_usage_summary().await.unwrap(),
                0,
                "round {round}: production usage must not create Redis usage keys",
            );
        }

        let shutdown = recorder.shutdown(StdDuration::from_secs(5)).await;
        assert!(shutdown.drained);
        assert!(!shutdown.stats.redis_enabled);
        assert_eq!(redis.clear_usage_summary().await.unwrap(), 0);
        postgres.drop_test_schema().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn unbound_test_writer_reports_full_queue_and_shutdown_drains_accepted_records() {
        let (recorder, persisted, started, gate) = recorder_with_test_writer(1, true, false);
        assert_eq!(
            recorder.record(record("queued-1", 0, UsageSource::None)),
            UsageRecordOutcome::Accepted
        );
        started.notified().await;
        assert_eq!(
            recorder.record(record("queued-2", 0, UsageSource::None)),
            UsageRecordOutcome::Accepted
        );

        let third_recorder = recorder.clone();
        let started_at = Instant::now();
        assert_eq!(
            third_recorder.record(record("queued-3", 0, UsageSource::None)),
            UsageRecordOutcome::Accepted
        );
        assert!(
            started_at.elapsed() < StdDuration::from_millis(50),
            "full usage writer should not block the request path"
        );

        gate.add_permits(1);
        let report = recorder.shutdown(StdDuration::from_secs(1)).await;
        assert!(report.drained);
        assert!(!report.timed_out);
        assert_eq!(report.stats.writer_accepted, 2);
        assert_eq!(report.stats.writer_finished, 2);
        assert_eq!(report.stats.backpressured_persist_records, 1);
        assert_eq!(report.stats.dropped_persist_records, 1);
        assert_eq!(persisted.lock().as_slice(), &["queued-1", "queued-2"]);

        assert_eq!(
            recorder.record(record("late", 0, UsageSource::None)),
            UsageRecordOutcome::RejectedShuttingDown
        );
        assert_eq!(recorder.writer_stats().rejected_after_shutdown, 1);
        assert!(
            recorder
                .query(UsageRecordQuery::default())
                .records
                .iter()
                .all(|record| record.id != "late")
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn saturated_postgres_writer_backpressures_critical_records_without_dropping_them() {
        let (mut recorder, queued, started, gate) = recorder_with_test_writer(1, true, false);
        let overflow_persisted = Arc::new(Mutex::new(Vec::new()));
        Arc::get_mut(&mut recorder).unwrap().postgres_store =
            Some(Arc::new(ImmediateUsagePersistence {
                persisted: overflow_persisted.clone(),
                pause: None,
            }));
        let recorder = Arc::new(recorder);

        recorder.record(record("busy", 0, UsageSource::None));
        started.notified().await;
        recorder.record(record("queued", 0, UsageSource::None));

        let mut billable = record("billable", 1, UsageSource::RequestEstimate);
        billable.estimated_cost_usd = 0.25;
        billable.original_cost_usd = 0.25;
        let pending_recorder = recorder.clone();
        let pending_async =
            tokio::spawn(async move { pending_recorder.record_async(billable).await });
        wait_for_backpressure(&recorder, 1).await;

        let mut sync_billable = record("sync-billable", 1, UsageSource::RequestEstimate);
        sync_billable.estimated_cost_usd = 0.5;
        sync_billable.original_cost_usd = 0.5;
        let pending_recorder = recorder.clone();
        let pending_sync = tokio::spawn(async move { pending_recorder.record(sync_billable) });
        wait_for_backpressure(&recorder, 2).await;

        assert!(
            !pending_async.is_finished() && !pending_sync.is_finished(),
            "billable record should wait for the FIFO writer queue"
        );
        assert!(overflow_persisted.lock().is_empty());
        let saturated_stats = recorder.writer_stats();
        assert_eq!(saturated_stats.writer_accepted, 2);
        assert_eq!(saturated_stats.writer_finished, 0);
        assert_eq!(saturated_stats.backpressured_persist_records, 2);
        assert_eq!(saturated_stats.dropped_persist_records, 0);

        gate.add_permits(1);
        assert_eq!(pending_async.await.unwrap(), UsageRecordOutcome::Accepted);
        assert_eq!(pending_sync.await.unwrap(), UsageRecordOutcome::Accepted);
        let shutdown = recorder.shutdown(StdDuration::from_secs(1)).await;
        assert!(shutdown.drained);
        assert_eq!(
            queued.lock().as_slice(),
            &["busy", "queued", "billable", "sync-billable"]
        );
        assert!(overflow_persisted.lock().is_empty());
        assert_eq!(shutdown.stats.writer_accepted, 4);
        assert_eq!(shutdown.stats.writer_finished, 4);
        assert_eq!(shutdown.stats.dropped_persist_records, 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cancelled_async_backpressure_keeps_persistence_admission_alive() {
        let (mut recorder, queued, started, gate) = recorder_with_test_writer(1, true, false);
        Arc::get_mut(&mut recorder).unwrap().postgres_store =
            Some(Arc::new(ImmediateUsagePersistence {
                persisted: Arc::new(Mutex::new(Vec::new())),
                pause: None,
            }));
        let recorder = Arc::new(recorder);

        recorder.record(record("busy", 0, UsageSource::None));
        started.notified().await;
        recorder.record(record("queued", 0, UsageSource::None));

        let pending_recorder = recorder.clone();
        let pending = tokio::spawn(async move {
            pending_recorder
                .record_async(record("cancelled-caller", 1, UsageSource::RequestEstimate))
                .await
        });
        wait_for_backpressure(&recorder, 1).await;
        assert_eq!(recorder.writer_stats().writer_accepted, 2);

        pending.abort();
        let _ = pending.await;
        gate.add_permits(1);

        let shutdown = tokio::time::timeout(
            StdDuration::from_secs(1),
            recorder.shutdown(StdDuration::from_secs(1)),
        )
        .await
        .expect("shutdown should wait for detached queue admission");
        assert!(shutdown.drained);
        assert_eq!(
            queued.lock().as_slice(),
            &["busy", "queued", "cancelled-caller"]
        );
        assert_eq!(shutdown.stats.writer_accepted, 3);
        assert_eq!(shutdown.stats.writer_finished, 3);
        assert_eq!(shutdown.stats.dropped_persist_records, 0);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn current_thread_sync_backpressure_preserves_postgres_fifo_order() {
        let (mut recorder, persisted, started, gate) = recorder_with_test_writer(1, true, true);
        Arc::get_mut(&mut recorder).unwrap().postgres_store =
            Some(Arc::new(ImmediateUsagePersistence {
                persisted: Arc::new(Mutex::new(Vec::new())),
                pause: None,
            }));
        recorder.record(record("busy", 0, UsageSource::None));
        started.notified().await;
        recorder.record(record("queued", 0, UsageSource::None));

        let release_gate = gate.clone();
        let release_thread = std::thread::spawn(move || {
            std::thread::sleep(StdDuration::from_millis(20));
            release_gate.add_permits(1);
        });
        let mut billable = record("sync-backpressured", 1, UsageSource::RequestEstimate);
        billable.estimated_cost_usd = 0.5;
        billable.original_cost_usd = 0.5;

        assert_eq!(recorder.record(billable), UsageRecordOutcome::Accepted);
        release_thread
            .join()
            .expect("writer release thread should finish");

        let shutdown = recorder.shutdown(StdDuration::from_secs(1)).await;
        assert!(shutdown.drained);
        assert_eq!(
            persisted.lock().as_slice(),
            &["busy", "queued", "sync-backpressured"]
        );
        assert_eq!(shutdown.stats.writer_accepted, 3);
        assert_eq!(shutdown.stats.writer_finished, 3);
        assert_eq!(shutdown.stats.backpressured_persist_records, 1);
        assert_eq!(shutdown.stats.dropped_persist_records, 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn drain_reports_timeout_without_closing_then_shutdown_finishes() {
        let (recorder, persisted, started, gate) = recorder_with_test_writer(1, true, false);
        recorder.record(record("slow", 0, UsageSource::None));
        started.notified().await;

        let drain = recorder.drain(StdDuration::from_millis(20)).await;
        assert!(drain.timed_out);
        assert!(!drain.postgres.drained);
        assert_eq!(drain.postgres.target, 1);
        assert!(recorder.writer_stats().accepting);

        gate.add_permits(1);
        let shutdown = recorder.shutdown(StdDuration::from_secs(1)).await;
        assert!(shutdown.drained);
        assert_eq!(persisted.lock().as_slice(), &["slow"]);

        let repeated = recorder.shutdown(StdDuration::from_secs(1)).await;
        assert!(repeated.already_started);
        assert!(repeated.drained);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn unbound_test_writer_reports_full_queue_without_persistence_store() {
        let (recorder, persisted, started, gate) = recorder_with_test_writer(1, true, false);
        recorder.record(record("busy", 0, UsageSource::None));
        started.notified().await;
        recorder.record(record("queued", 0, UsageSource::None));

        let started_at = Instant::now();
        assert_eq!(
            recorder.record(record("fallback", 0, UsageSource::None)),
            UsageRecordOutcome::Accepted
        );
        let elapsed = started_at.elapsed();
        assert!(
            elapsed < StdDuration::from_millis(50),
            "saturated usage writer should drop instead of synchronously persisting"
        );
        assert_eq!(recorder.writer_stats().writer_accepted, 2);
        assert_eq!(recorder.writer_stats().backpressured_persist_records, 1);
        assert_eq!(recorder.writer_stats().dropped_persist_records, 1);

        gate.add_permits(1);
        assert!(recorder.shutdown(StdDuration::from_secs(1)).await.drained);
        assert_eq!(persisted.lock().as_slice(), &["busy", "queued"]);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cancelled_shutdown_owner_does_not_strand_usage_recorder() {
        let (recorder, persisted, started, gate) = recorder_with_test_writer(1, true, false);
        recorder.record(record("slow", 0, UsageSource::None));
        started.notified().await;

        let shutdown_recorder = recorder.clone();
        let owner =
            tokio::spawn(
                async move { shutdown_recorder.shutdown(StdDuration::from_secs(1)).await },
            );
        tokio::time::timeout(StdDuration::from_millis(200), async {
            while recorder.writer_stats().accepting {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("shutdown should close admission promptly");
        owner.abort();
        let _ = owner.await;

        gate.add_permits(1);
        let report = recorder.shutdown(StdDuration::from_secs(1)).await;
        assert!(report.already_started);
        assert!(report.drained);
        assert!(!report.timed_out);
        assert_eq!(persisted.lock().as_slice(), &["slow"]);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn shutdown_timeout_aborts_writer_and_publishes_final_report() {
        let (recorder, persisted, started, _gate) = recorder_with_test_writer(1, true, false);
        recorder.record(record("stuck", 0, UsageSource::None));
        started.notified().await;

        let first = recorder.shutdown(StdDuration::from_millis(20)).await;
        assert!(first.timed_out);
        let repeated = recorder.shutdown(StdDuration::from_secs(1)).await;
        assert!(repeated.already_started);
        assert!(repeated.timed_out);
        assert!(!repeated.drained);
        assert_eq!(repeated.postgres_abandoned, 1);
        assert!(persisted.lock().is_empty());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn shutdown_deadline_counts_queued_and_waiting_records_once() {
        let (mut recorder, persisted, started, _gate) = recorder_with_test_writer(1, true, true);
        Arc::get_mut(&mut recorder).unwrap().postgres_store =
            Some(Arc::new(ImmediateUsagePersistence {
                persisted: Arc::new(Mutex::new(Vec::new())),
                pause: None,
            }));
        recorder.record(record("busy", 0, UsageSource::None));
        started.notified().await;
        recorder.record(record("queued", 0, UsageSource::None));
        let mut callers = Vec::new();
        for index in 0..4 {
            let recorder = recorder.clone();
            callers.push(tokio::spawn(async move {
                recorder
                    .record_async(record(
                        &format!("pending-{index}"),
                        1,
                        UsageSource::RequestEstimate,
                    ))
                    .await
            }));
        }
        wait_for_backpressure(&recorder, 4).await;
        recorder.shutdown(StdDuration::from_millis(20)).await;
        for caller in callers {
            assert_eq!(
                tokio::time::timeout(StdDuration::from_secs(1), caller)
                    .await
                    .unwrap()
                    .unwrap(),
                UsageRecordOutcome::Accepted
            );
        }
        let report = recorder.shutdown(StdDuration::from_secs(1)).await;
        assert!(report.timed_out);
        assert!(!report.drained);
        assert_eq!(report.postgres_abandoned, 6);
        assert_eq!(report.stats.pending_persist_records, 0);
        assert_eq!(report.stats.abandoned_persist_records, 4);
        assert!(persisted.lock().is_empty());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn shutdown_deadline_publishes_even_if_lifecycle_lock_stays_held() {
        let recorder = UsageRecorder::new(4);
        let _held = recorder.lifecycle.clone().read_owned().await;
        recorder.shutdown(StdDuration::from_millis(20)).await;
        tokio::time::timeout(StdDuration::from_secs(1), recorder.wait_for_shutdown())
            .await
            .unwrap();
        let report = recorder.shutdown(StdDuration::from_secs(1)).await;
        assert!(report.timed_out);
        assert!(!report.drained);
        assert_eq!(
            recorder.record(record("late", 0, UsageSource::None)),
            UsageRecordOutcome::RejectedShuttingDown
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn shutdown_cancels_unqueued_fallback_without_later_writes() {
        for closed_writer in [false, true] {
            let (mut recorder, _, _, _) = recorder_with_test_writer(1, false, true);
            let persisted = Arc::new(Mutex::new(Vec::new()));
            let started = Arc::new(Notify::new());
            let gate = Arc::new(Semaphore::new(0));
            let inner = Arc::get_mut(&mut recorder).unwrap();
            inner.postgres_store = Some(Arc::new(ImmediateUsagePersistence {
                persisted: persisted.clone(),
                pause: Some((started.clone(), gate.clone())),
            }));
            inner.writer.as_ref().unwrap().close();
            if !closed_writer {
                let writer = inner.writer.take().unwrap();
                writer.take_task().unwrap().await.unwrap();
            }
            let caller_recorder = recorder.clone();
            let caller = tokio::spawn(async move {
                caller_recorder
                    .record_async(record("fallback", 1, UsageSource::RequestEstimate))
                    .await
            });
            tokio::time::timeout(StdDuration::from_secs(1), started.notified())
                .await
                .unwrap();
            recorder.shutdown(StdDuration::from_millis(20)).await;
            assert_eq!(caller.await.unwrap(), UsageRecordOutcome::Accepted);
            let report = recorder.shutdown(StdDuration::from_secs(1)).await;
            assert!(report.timed_out);
            assert_eq!(report.postgres_abandoned, 1);
            assert_eq!(report.stats.abandoned_persist_records, 1);
            assert_eq!(report.stats.pending_persist_records, 0);
            gate.add_permits(1);
            assert!(persisted.lock().is_empty());
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn current_thread_sync_record_does_not_block_detached_async_admission() {
        let (mut recorder, persisted, started, gate) = recorder_with_test_writer(1, true, true);
        Arc::get_mut(&mut recorder).unwrap().postgres_store =
            Some(Arc::new(ImmediateUsagePersistence {
                persisted: Arc::new(Mutex::new(Vec::new())),
                pause: None,
            }));
        recorder.record(record("busy", 0, UsageSource::None));
        started.notified().await;
        recorder.record(record("queued", 0, UsageSource::None));
        let caller_recorder = recorder.clone();
        let caller = tokio::spawn(async move {
            caller_recorder
                .record_async(record("async", 1, UsageSource::RequestEstimate))
                .await
        });
        wait_for_backpressure(&recorder, 1).await;
        let release_recorder = recorder.clone();
        let release = std::thread::spawn(move || {
            let deadline = Instant::now() + StdDuration::from_secs(2);
            while release_recorder
                .writer
                .as_ref()
                .unwrap()
                .waiting_admissions
                .load(Ordering::Acquire)
                < 2
            {
                assert!(Instant::now() < deadline, "sync admission should register");
                std::thread::yield_now();
            }
            gate.add_permits(1);
        });
        assert_eq!(
            recorder.record(record("sync", 1, UsageSource::RequestEstimate)),
            UsageRecordOutcome::Accepted
        );
        release.join().unwrap();
        assert_eq!(caller.await.unwrap(), UsageRecordOutcome::Accepted);
        assert!(recorder.shutdown(StdDuration::from_secs(1)).await.drained);
        assert_eq!(
            persisted.lock().as_slice(),
            &["busy", "queued", "async", "sync"]
        );
    }

    #[tokio::test]
    async fn bounded_usage_batch_uses_one_shared_deadline_without_waiter_fanout() {
        use std::sync::atomic::AtomicUsize;

        for round in 1..=5 {
            let active = Arc::new(AtomicUsize::new(0));
            let max_active = Arc::new(AtomicUsize::new(0));
            let started_at = Instant::now();
            let results = run_bounded_usage_batch(
                (0..8).collect::<Vec<_>>(),
                StdDuration::from_millis(500),
                |_| {
                    let active = Arc::clone(&active);
                    let max_active = Arc::clone(&max_active);
                    async move {
                        let now_active = active.fetch_add(1, Ordering::SeqCst) + 1;
                        max_active.fetch_max(now_active, Ordering::SeqCst);
                        tokio::time::sleep(StdDuration::from_millis(20)).await;
                        active.fetch_sub(1, Ordering::SeqCst);
                        Ok(())
                    }
                },
            )
            .await;
            assert!(results.iter().all(Result::is_ok), "round {round}");
            assert_eq!(max_active.load(Ordering::SeqCst), 1, "round {round}");
            assert!(started_at.elapsed() < StdDuration::from_millis(500));

            let started_at = Instant::now();
            let results =
                run_bounded_usage_batch(vec![1, 2, 3], StdDuration::from_millis(20), |_| {
                    std::future::pending::<anyhow::Result<()>>()
                })
                .await;
            assert!(results.iter().all(Result::is_err), "round {round}");
            assert!(started_at.elapsed() < StdDuration::from_millis(200));
        }
    }

    #[test]
    fn usage_record_legacy_platform_defaults_without_model_inference() {
        let mut value =
            serde_json::to_value(record("historical-platform", 0, UsageSource::None)).unwrap();
        let object = value.as_object_mut().unwrap();
        object.remove("platform");
        object.insert("model".to_string(), json!("gemini-2.5-flash"));

        let decoded: UsageRecord = serde_json::from_value(value).unwrap();
        assert_eq!(
            decoded.platform,
            crate::common::contracts::platform::Platform::Claude
        );
        assert_eq!(decoded.model, "gemini-2.5-flash");
        let encoded = serde_json::to_value(decoded).unwrap();
        assert_eq!(encoded["platform"], "claude");
    }

    #[test]
    fn sampled_rejection_uses_the_explicit_ingress_platform() {
        let usage = sampled_request_rejection_usage_record_with_metadata_and_context(
            crate::common::contracts::platform::Platform::Claude,
            "rejection-platform",
            "/claude/cc/v1/messages",
            None,
            "provider_not_ready",
            "handler_preflight",
            http::StatusCode::SERVICE_UNAVAILABLE,
            1,
            None,
            Some(RequestRejectionUsageContext {
                model: Some("gemini-2.5-flash".to_string()),
                ..Default::default()
            }),
        );
        assert_eq!(
            usage.platform,
            crate::common::contracts::platform::Platform::Claude
        );
        assert_eq!(usage.model, "gemini-2.5-flash");
        assert_eq!(serde_json::to_value(usage).unwrap()["platform"], "claude");
    }

    #[test]
    fn usage_record_deserializes_historical_json_without_error_diagnostics() {
        let mut value = serde_json::to_value(record("historical", 0, UsageSource::None)).unwrap();
        let object = value.as_object_mut().unwrap();
        object.remove("requestedMaxTokens");
        object.remove("downstreamStopReason");
        object.remove("errorStatusCode");
        object.remove("errorSource");
        object.remove("errorId");
        object.remove("errorMetadata");
        object.remove("publicErrorStatusCode");
        object.remove("publicErrorType");
        object.remove("publicErrorMessage");

        let decoded: UsageRecord = serde_json::from_value(value).unwrap();

        assert_eq!(decoded.requested_max_tokens, None);
        assert_eq!(decoded.downstream_stop_reason, None);
        assert_eq!(decoded.error_status_code, None);
        assert_eq!(decoded.error_source, None);
        assert_eq!(decoded.error_id, None);
        assert_eq!(decoded.error_metadata, None);
        assert_eq!(decoded.public_error_status_code, None);
        assert_eq!(decoded.public_error_type, None);
        assert_eq!(decoded.public_error_message, None);
    }

    #[test]
    fn recorder_removes_duplicate_error_metadata_fields_recursively() {
        let recorder = UsageRecorder::new(10);
        let mut usage = record("diagnostic-duplicates", 0, UsageSource::None);
        usage.status = UsageRecordStatus::Error;
        usage.error_id = Some("req_01canonical".to_string());
        usage.error_status_code = Some(429);
        usage.error_source = Some("local_account".to_string());
        usage.error_metadata = Some(json!({
            "errorId": "req_01duplicate",
            "requestId": "req_duplicate",
            "statusCode": 429,
            "responseErrorType": "rate_limit_error",
            "selectionFailure": {
                "requestId": "req_duplicate_nested",
                "primaryReason": "rpm_limited",
                "sampledAccounts": [
                    {
                        "accountId": 7,
                        "statusCode": 429,
                        "reason": "rpm_limited"
                    }
                ]
            }
        }));

        recorder.record(usage);

        let records = recorder.query(UsageRecordQuery::default()).records;
        let metadata = records[0].error_metadata.as_ref().unwrap();
        assert!(metadata.get("errorId").is_none());
        assert!(metadata.get("requestId").is_none());
        assert!(metadata.get("statusCode").is_none());
        assert_eq!(metadata["responseErrorType"], "rate_limit_error");
        assert_eq!(
            metadata
                .pointer("/selectionFailure/primaryReason")
                .and_then(Value::as_str),
            Some("rpm_limited")
        );
        assert!(metadata.pointer("/selectionFailure/requestId").is_none());
        assert!(
            metadata
                .pointer("/selectionFailure/sampledAccounts/0/statusCode")
                .is_none()
        );
        assert_eq!(
            metadata
                .pointer("/selectionFailure/sampledAccounts/0/accountId")
                .and_then(Value::as_u64),
            Some(7)
        );
    }

    #[test]
    fn recorder_bounds_error_text_and_metadata_size() {
        let recorder = UsageRecorder::new(10);
        let mut usage = record("diagnostic-bounds", 0, UsageSource::None);
        usage.status = UsageRecordStatus::Error;
        usage.error_message = Some("x".repeat(ERROR_DIAGNOSTIC_MAX_TEXT_BYTES + 128));
        usage.error_detail = Some("y".repeat(ERROR_DIAGNOSTIC_MAX_TEXT_BYTES + 128));
        usage.public_error_message = Some("p".repeat(ERROR_DIAGNOSTIC_MAX_TEXT_BYTES + 128));
        usage.error_metadata = Some(json!({
            "large": "z".repeat(ERROR_DIAGNOSTIC_MAX_METADATA_BYTES + 1024),
            "items": (0..64).map(|idx| json!({
                "idx": idx,
                "message": format!("duplicate-message-{idx}")
            })).collect::<Vec<_>>()
        }));

        recorder.record(usage);

        let records = recorder.query(UsageRecordQuery::default()).records;
        let record = &records[0];
        assert!(
            record.error_message.as_ref().unwrap().len()
                <= ERROR_DIAGNOSTIC_MAX_TEXT_BYTES + "...".len()
        );
        assert!(
            record.error_detail.as_ref().unwrap().len()
                <= ERROR_DIAGNOSTIC_MAX_TEXT_BYTES + "...".len()
        );
        assert!(
            record.public_error_message.as_ref().unwrap().len()
                <= ERROR_DIAGNOSTIC_MAX_TEXT_BYTES + "...".len()
        );
        let metadata = record.error_metadata.as_ref().unwrap();
        let metadata_len = serde_json::to_vec(metadata).unwrap().len();
        assert!(metadata_len <= ERROR_DIAGNOSTIC_MAX_METADATA_BYTES);
        assert_eq!(metadata["messageTruncated"], true);
        assert_eq!(metadata["detailTruncated"], true);
        assert_eq!(metadata["publicMessageTruncated"], true);
        assert_eq!(metadata["metadataTruncated"], true);
        assert!(metadata.get("originalMetadataBytes").is_some());
        assert!(
            metadata
                .get("items")
                .and_then(Value::as_array)
                .is_none_or(|items| items.len() <= ERROR_DIAGNOSTIC_MAX_ARRAY_ITEMS)
        );
    }

    #[test]
    fn recorder_respects_limit_and_filters() {
        let recorder = UsageRecorder::new(2);
        recorder.record(record("1", 10, UsageSource::UpstreamMetadata));
        recorder.record(record("2", 20, UsageSource::LocalPromptCache));
        let mut slow_record = record("3", 30, UsageSource::LocalPromptCache);
        slow_record.first_token_latency_ms = Some(12_000);
        recorder.record(slow_record);

        let all = recorder.query(UsageRecordQuery::default());
        assert_eq!(all.total, 2);
        assert_eq!(all.records[0].id, "3");

        let query = UsageRecordQuery {
            source: Some(UsageSource::LocalPromptCache),
            min_cache_read: Some(25),
            ..Default::default()
        };
        let filtered = recorder.query(query);
        assert_eq!(filtered.total, 1);
        assert_eq!(filtered.records[0].id, "3");

        let slow = recorder.query(UsageRecordQuery {
            min_first_token_latency_ms: Some(10_000),
            ..Default::default()
        });
        assert_eq!(slow.total, 1);
        assert_eq!(slow.records[0].id, "3");
    }

    #[test]
    fn recorder_query_page_paginates_filtered_records() {
        let recorder = UsageRecorder::new(10);
        recorder.record(record("1", 10, UsageSource::LocalPromptCache));
        recorder.record(record("2", 20, UsageSource::LocalPromptCache));
        recorder.record(record("3", 30, UsageSource::LocalPromptCache));
        recorder.record(record("4", 40, UsageSource::UpstreamMetadata));

        let first_page = recorder.query_page(
            UsageRecordQuery {
                source: Some(UsageSource::LocalPromptCache),
                ..Default::default()
            },
            1,
            2,
        );

        assert_eq!(first_page.page, 1);
        assert_eq!(first_page.limit, 2);
        assert!(first_page.has_next);
        assert_eq!(first_page.records.len(), 2);
        assert_eq!(first_page.records[0].id, "3");
        assert_eq!(first_page.records[1].id, "2");

        let second_page = recorder.query_page(
            UsageRecordQuery {
                source: Some(UsageSource::LocalPromptCache),
                ..Default::default()
            },
            2,
            2,
        );

        assert_eq!(second_page.page, 2);
        assert_eq!(second_page.limit, 2);
        assert!(!second_page.has_next);
        assert_eq!(second_page.records.len(), 1);
        assert_eq!(second_page.records[0].id, "1");
    }

    #[test]
    fn recorder_query_supports_exact_request_id_and_model_aliases() {
        let recorder = UsageRecorder::new(10);
        let mut first = record("req_01alpha", 10, UsageSource::UpstreamMetadata);
        first.model = "claude-sonnet-4".to_string();
        first.upstream_model = Some("claude-sonnet-4-20250514".to_string());
        first.request_api_key_id = Some("request-key-alpha".to_string());
        recorder.record(first);

        let mut second = record("req_01beta", 20, UsageSource::UpstreamMetadata);
        second.model = "claude-sonnet-4.5".to_string();
        second.external_outbound_model = Some("claude-sonnet-4-5".to_string());
        second.request_api_key_id = Some("request-key-beta".to_string());
        recorder.record(second);

        let by_request_id = recorder.query(UsageRecordQuery {
            request_id: Some("req_01alpha".to_string()),
            ..Default::default()
        });
        assert_eq!(by_request_id.total, 1);
        assert_eq!(by_request_id.records[0].id, "req_01alpha");

        let by_request_api_key = recorder.query(UsageRecordQuery {
            request_api_key_id: Some("request-key-beta".to_string()),
            ..Default::default()
        });
        assert_eq!(by_request_api_key.total, 1);
        assert_eq!(by_request_api_key.records[0].id, "req_01beta");

        let by_request_api_key_search = recorder.query(UsageRecordQuery {
            q: Some("request-key-alpha".to_string()),
            ..Default::default()
        });
        assert_eq!(by_request_api_key_search.total, 1);
        assert_eq!(by_request_api_key_search.records[0].id, "req_01alpha");

        let by_upstream_model = recorder.query(UsageRecordQuery {
            model: Some("claude-sonnet-4-20250514".to_string()),
            ..Default::default()
        });
        assert_eq!(by_upstream_model.total, 1);
        assert_eq!(by_upstream_model.records[0].id, "req_01alpha");

        let by_external_outbound_model = recorder.query(UsageRecordQuery {
            model: Some("claude-sonnet-4-5".to_string()),
            ..Default::default()
        });
        assert_eq!(by_external_outbound_model.total, 1);
        assert_eq!(by_external_outbound_model.records[0].id, "req_01beta");
    }

    #[test]
    fn recorder_query_page_defaults_to_twenty_and_uses_has_next() {
        let recorder = UsageRecorder::new(25);
        for index in 1..=21 {
            recorder.record(record(
                &index.to_string(),
                index,
                UsageSource::LocalPromptCache,
            ));
        }

        let first_page = recorder.query_page(UsageRecordQuery::default(), 1, 0);

        assert_eq!(first_page.page, 1);
        assert_eq!(first_page.limit, 20);
        assert!(first_page.has_next);
        assert_eq!(first_page.records.len(), 20);
        assert_eq!(first_page.records[0].id, "21");
        assert_eq!(first_page.records[19].id, "2");

        let second_page = recorder.query_page(UsageRecordQuery::default(), 2, 0);

        assert_eq!(second_page.limit, 20);
        assert!(!second_page.has_next);
        assert_eq!(second_page.records.len(), 1);
        assert_eq!(second_page.records[0].id, "1");
    }

    #[test]
    fn summary_counts_high_cache_and_sources() {
        let recorder = UsageRecorder::new(10);
        recorder.record(record("1", 5, UsageSource::UpstreamMetadata));
        let mut second = record("2", 20_000, UsageSource::LocalPromptCache);
        second.original_cost_usd = 0.009;
        recorder.record(second);

        let summary = recorder.summary(10_000);
        assert_eq!(summary.total_requests, 2);
        assert_eq!(summary.success_requests, 2);
        assert_eq!(summary.high_cache_requests, 1);
        assert_eq!(summary.simulated_requests, 1);
        assert_eq!(summary.upstream_metadata_requests, 1);
        assert_eq!(summary.local_prompt_cache_requests, 1);
        assert_eq!(summary.local_prompt_cache_input_tokens, 100);
        assert_eq!(summary.local_prompt_cache_read_input_tokens, 20_000);
        assert_eq!(summary.local_prompt_cache_creation_input_tokens, 5);
        assert_eq!(summary.realtime.window_seconds, REALTIME_USAGE_WINDOW_SECS);
        assert_eq!(summary.realtime.requests, 2);
        assert_eq!(summary.realtime.success_requests, 2);
        assert_eq!(summary.realtime.error_requests, 0);
        assert_eq!(summary.realtime.rpm, 2.0);
        assert_eq!(summary.realtime.success_rpm, 2.0);
        assert_eq!(summary.realtime.error_rpm, 0.0);
        assert_eq!(summary.realtime.total_tpm, 220.0);
        assert_eq!(summary.realtime.billable_tpm, 120.0);
        assert!((summary.total_original_cost_usd - 0.010).abs() < f64::EPSILON);
        assert_eq!(summary.top_credentials[0].key, "1");
    }

    #[test]
    fn recorder_filters_by_time_window_and_invalid_times_do_not_match() {
        let recorder = UsageRecorder::new(10);
        recorder.record(record_with_time(
            "old",
            10,
            UsageSource::UpstreamMetadata,
            "2026-01-01T00:00:00Z".to_string(),
        ));
        recorder.record(record_with_time(
            "new",
            20,
            UsageSource::LocalPromptCache,
            "2026-01-02T00:00:00Z".to_string(),
        ));
        recorder.record(record_with_time(
            "bad-time",
            30,
            UsageSource::RequestEstimate,
            "not-a-time".to_string(),
        ));

        let since = DateTime::parse_from_rfc3339("2026-01-01T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let filtered = recorder.query(UsageRecordQuery {
            since: Some(since),
            ..Default::default()
        });

        assert_eq!(filtered.total, 1);
        assert_eq!(filtered.records[0].id, "new");
    }

    fn queue_full_rejection(id: &str) -> UsageRecord {
        let mut rejection = record(id, 0, UsageSource::RequestEstimate);
        rejection.credential_id = None;
        rejection.status = UsageRecordStatus::Error;
        rejection.total_input_tokens = 100;
        rejection.compat_input_tokens = 0;
        rejection.billable_input_tokens = 0;
        rejection.output_tokens = 0;
        rejection.cache_read_input_tokens = 0;
        rejection.cache_creation_input_tokens = 0;
        rejection.cache_creation_5m_input_tokens = 0;
        rejection.cache_creation_1h_input_tokens = 0;
        rejection.pricing_available = false;
        rejection.pricing_model = None;
        rejection.estimated_cost_usd = 0.0;
        rejection.original_cost_usd = 0.0;
        rejection.error_type = Some("account_queue_full".to_string());
        rejection.error_detail =
            Some("account_queue_full: Request dispatch queue is full".to_string());
        rejection
    }

    #[test]
    fn recent_usage_records_replace_by_id_and_evict_with_their_index() {
        let mut recent = RecentUsageRecords::with_capacity(4);
        for id in ["a", "b", "c"] {
            assert!(
                recent
                    .push_replacing(record(id, 0, UsageSource::RequestEstimate), 3)
                    .is_empty()
            );
        }
        let mut updated = record("b", 7, UsageSource::RequestEstimate);
        updated.model = "updated".to_string();
        let removed = recent.push_replacing(updated, 3);
        assert_eq!(
            removed.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            ["b"]
        );
        assert_eq!(
            recent.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            ["a", "c", "b"]
        );
        assert_eq!(recent.back().unwrap().model, "updated");

        let evicted = recent.push_replacing(record("d", 0, UsageSource::RequestEstimate), 3);
        assert_eq!(
            evicted.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            ["a"]
        );
        assert!(!recent.ids.contains("a"));
        // An evicted id recorded again is a new entry, not a replacement.
        assert!(
            recent
                .push_replacing(record("a", 0, UsageSource::RequestEstimate), 4)
                .is_empty()
        );
        assert_eq!(recent.len(), 4);

        recent.retain(|r| r.id != "c");
        assert!(!recent.ids.contains("c"));
        assert_eq!(recent.ids.len(), recent.len());
    }

    /// During an overload the persist queue fills with queue-full rejections multiplied by
    /// gateway retries. Past half full only one a second is kept; successes are never dropped.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn rejections_are_sampled_once_the_persist_queue_is_half_full() {
        let (recorder, persisted, started, gate) = recorder_with_test_writer(8, true, false);
        // Hold the writer on its first record so the queue fills up.
        recorder.record(record("first", 0, UsageSource::RequestEstimate));
        started.notified().await;
        for index in 0..4 {
            recorder.record(queue_full_rejection(&format!("early-{index}")));
        }
        // Queue now 4/8 used: more than half full is reached by the next records.
        recorder.record(queue_full_rejection("over-half-kept"));
        for index in 0..20 {
            recorder.record(queue_full_rejection(&format!("over-half-{index}")));
        }
        recorder.record(record("success-after", 0, UsageSource::RequestEstimate));
        gate.add_permits(1);
        let drained = recorder.drain(StdDuration::from_secs(2)).await;
        assert!(!drained.timed_out);

        let ids = persisted.lock().clone();
        assert!(
            ids.contains(&"success-after".to_string()),
            "successes are never sampled out"
        );
        let over_half_rejections = ids.iter().filter(|id| id.starts_with("over-half")).count();
        assert!(
            over_half_rejections <= 2,
            "at most one rejection per second once over half full, got {over_half_rejections}: {ids:?}"
        );
        assert!(
            recorder
                .sampled_out_rejection_records
                .load(Ordering::Relaxed)
                >= 19
        );
    }

    #[test]
    fn only_local_scheduler_rejections_are_sampled() {
        assert!(is_local_scheduler_rejection_record(&queue_full_rejection(
            "q"
        )));
        let mut billed = queue_full_rejection("billed");
        billed.credential_id = Some(3);
        assert!(!is_local_scheduler_rejection_record(&billed));
        let mut upstream = queue_full_rejection("upstream");
        upstream.error_type = Some("api_error".to_string());
        upstream.error_detail = Some("api_error: upstream_failure class=server_error".to_string());
        assert!(!is_local_scheduler_rejection_record(&upstream));
        let mut attempted = queue_full_rejection("attempted");
        attempted.external_attempts.push(AccountAttempt {
            attempt: 1,
            pool_id: 7,
            pool_name: "mock".to_string(),
            outbound_model: None,
            status: Some(500),
            action: "retry_next".to_string(),
            duration_ms: 1,
            error_type: Some("server_error".to_string()),
            error_message: Some("upstream failed".to_string()),
            raw_upstream_error: None,
        });
        assert!(!is_local_scheduler_rejection_record(&attempted));
        let mut priced = queue_full_rejection("priced");
        priced.original_cost_usd = 0.01;
        assert!(!is_local_scheduler_rejection_record(&priced));
        let mut unsupported_source = queue_full_rejection("unsupported-source");
        unsupported_source.usage_source = UsageSource::ContextEstimate;
        assert!(!is_local_scheduler_rejection_record(&unsupported_source));
        let mut success = queue_full_rejection("success");
        success.status = UsageRecordStatus::Success;
        assert!(!is_local_scheduler_rejection_record(&success));
    }

    #[test]
    fn g5_records_platform_filters_before_paging_and_historical_default_is_claude() {
        use crate::platform::Platform;
        let recorder = UsageRecorder::new(16);
        let mut old =
            serde_json::to_value(record("old", 1, UsageSource::UpstreamMetadata)).unwrap();
        old.as_object_mut().unwrap().remove("platform");
        let old: UsageRecord = serde_json::from_value(old).unwrap();
        assert_eq!(old.platform, Platform::Claude);
        assert!(old.raw_upstream_usage.is_none());
        assert!(
            serde_json::to_value(&old)
                .unwrap()
                .get("rawUpstreamUsage")
                .is_none()
        );
        recorder.record(old);
        for (id, platform) in [
            ("g1", Platform::Gemini),
            ("c1", Platform::Claude),
            ("g2", Platform::Gemini),
            ("c2", Platform::Claude),
        ] {
            let mut item = record(id, 1, UsageSource::UpstreamMetadata);
            item.platform = platform;
            item.model = "same-model".into();
            item.request_api_key_id = Some("same-key".into());
            item.endpoint = "/claude/v1/v1beta/models/same-model:generateContent".into();
            recorder.record(item);
        }
        let query = |platform| UsageRecordQuery {
            platform,
            model: Some("same-model".into()),
            request_api_key_id: Some("same-key".into()),
            route: Some("/claude/v1".into()),
            limit: 1,
            ..Default::default()
        };
        let all = recorder.query(query(None));
        assert_eq!(all.total, 4);
        for (platform, expected) in [
            (Platform::Gemini, ["g2", "g1"]),
            (Platform::Claude, ["c2", "c1"]),
        ] {
            let filtered = recorder.query(query(Some(platform)));
            assert_eq!(filtered.total, 2);
            assert_eq!(filtered.records.len(), 1);
            assert_eq!(filtered.records[0].id, expected[0]);
            let first = recorder.query_page(query(Some(platform)), 1, 1);
            assert!(first.has_next);
            assert_eq!(first.records[0].id, expected[0]);
            let second = recorder.query_page(query(Some(platform)), 2, 1);
            assert!(!second.has_next);
            assert_eq!(second.records[0].id, expected[1]);
        }
        assert_eq!(recorder.query(UsageRecordQuery::default()).total, 5);
    }

    #[test]
    fn g5_route_prefix_uses_last_v1_or_v1beta_segment() {
        for (endpoint, expected) in [
            ("/v1beta/models/x:generateContent", "/"),
            ("/claude/cc/v1beta", "/claude/cc"),
            ("/claude/cc/v1/models/v1beta", "/claude/cc/v1/models"),
            (
                "/claude/v1/v1beta/models/x:streamGenerateContent",
                "/claude/v1",
            ),
            ("/claude/v1beta/v1/messages", "/claude/v1beta"),
            ("/claude/v1/v1/messages", "/claude/v1"),
            (
                "/v1beta-not-version/models/x",
                "/v1beta-not-version/models/x",
            ),
        ] {
            assert_eq!(
                usage_route_prefix_for_endpoint(endpoint),
                expected,
                "{endpoint}"
            );
        }
    }
}

#[cfg(test)]
mod platform_cleanup_g5_tests {
    use super::*;
    use crate::common::contracts::platform::Platform;

    #[tokio::test]
    async fn platform_watermark_removes_only_target_and_global_cutoff_remains_independent() {
        let recorder = UsageRecorder::new(20);
        let cutoff = Utc::now() - ChronoDuration::hours(1);
        let make = |id: &str, platform, time: DateTime<Utc>| {
            let mut record = tests::record(id, 0, UsageSource::UpstreamMetadata);
            record.platform = platform;
            record.created_at = time.to_rfc3339();
            record
        };
        recorder.record(make(
            "old-claude",
            Platform::Claude,
            cutoff - ChronoDuration::minutes(1),
        ));
        recorder.record(make(
            "old-gemini",
            Platform::Gemini,
            cutoff - ChronoDuration::minutes(1),
        ));
        assert_eq!(
            recorder
                .advance_platform_cleanup_watermark(Platform::Gemini, cutoff)
                .await
                .unwrap(),
            1
        );
        assert_eq!(recorder.cleanup_watermark_micros.load(Ordering::Acquire), 0);
        let ids = recorder
            .query(UsageRecordQuery::default())
            .records
            .into_iter()
            .map(|record| record.id)
            .collect::<Vec<_>>();
        assert_eq!(ids, vec!["old-claude"]);
        assert_eq!(
            recorder.record(make(
                "late-gemini",
                Platform::Gemini,
                cutoff - ChronoDuration::seconds(1)
            )),
            UsageRecordOutcome::RejectedCleanupWatermark
        );
        assert_ne!(
            recorder.record(make(
                "late-claude",
                Platform::Claude,
                cutoff - ChronoDuration::seconds(1)
            )),
            UsageRecordOutcome::RejectedCleanupWatermark
        );
        recorder
            .advance_cleanup_watermark(cutoff + ChronoDuration::minutes(5))
            .await
            .unwrap();
        for platform in Platform::ALL {
            assert_eq!(
                recorder.record(make(platform.as_str(), platform, cutoff)),
                UsageRecordOutcome::RejectedCleanupWatermark
            );
        }
    }
}

#[cfg(test)]
mod platform_cleanup_recovery_g5_tests {
    use super::*;
    use crate::common::contracts::platform::Platform;

    #[tokio::test]
    async fn platform_cleanup_uses_monotonic_effective_cutoff_when_called_with_an_older_value() {
        let recorder = UsageRecorder::new(20);
        let cutoff = Utc::now() - ChronoDuration::hours(1);
        recorder
            .platform_cleanup_watermarks
            .lock()
            .insert(Platform::Gemini, cutoff.timestamp_micros());
        let mut gemini = tests::record("stale-memory-gemini", 0, UsageSource::UpstreamMetadata);
        gemini.platform = Platform::Gemini;
        gemini.created_at = (cutoff - ChronoDuration::seconds(1)).to_rfc3339();
        let mut claude = gemini.clone();
        claude.id = "preserved-memory-claude".to_string();
        claude.platform = Platform::Claude;
        drop(recorder.records.lock().push_replacing(gemini, 20));
        drop(recorder.records.lock().push_replacing(claude, 20));
        assert_eq!(
            recorder
                .advance_platform_cleanup_watermark(
                    Platform::Gemini,
                    cutoff - ChronoDuration::hours(1)
                )
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            recorder
                .records_snapshot()
                .iter()
                .map(|record| record.id.as_str())
                .collect::<Vec<_>>(),
            vec!["preserved-memory-claude"]
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn recorder_recovers_global_and_platform_watermarks_from_postgres_before_accepting_records()
     {
        let Some(url) = crate::storage::integration_test_url("CLAUDE_POOL_TEST_POSTGRES_URL")
        else {
            return;
        };
        let mut config = crate::config::Config::default();
        config.postgres.url = Some(url);
        let owner = Arc::new(
            crate::storage::postgres::PostgresStore::connect_test(&config)
                .await
                .unwrap(),
        );
        let persistence = Arc::new(crate::storage::postgres::PostgresUsageStore::new(
            owner.clone(),
        ));
        let global = DateTime::from_timestamp_micros(
            (Utc::now() - ChronoDuration::hours(2)).timestamp_micros(),
        )
        .unwrap();
        let target = global + ChronoDuration::hours(1);
        persistence
            .advance_soft_delete_cleanup_watermark(global)
            .await
            .unwrap();
        persistence
            .advance_platform_cleanup_watermark(Platform::Gemini, target)
            .await
            .unwrap();
        for round in 0..2 {
            let recorder = UsageRecorder::with_postgres(20, persistence.clone());
            let make = |id: &str, platform, time: DateTime<Utc>| {
                let mut record =
                    tests::record(&format!("{id}-{round}"), 0, UsageSource::UpstreamMetadata);
                record.platform = platform;
                record.created_at = time.to_rfc3339();
                record
            };
            assert_eq!(
                recorder.record(make(
                    "gemini-late",
                    Platform::Gemini,
                    target - ChronoDuration::seconds(1)
                )),
                UsageRecordOutcome::RejectedCleanupWatermark
            );
            assert_eq!(
                recorder.record(make(
                    "claude-late",
                    Platform::Claude,
                    global - ChronoDuration::seconds(1)
                )),
                UsageRecordOutcome::RejectedCleanupWatermark
            );
            assert_ne!(
                recorder.record(make(
                    "claude-between",
                    Platform::Claude,
                    global + ChronoDuration::seconds(1)
                )),
                UsageRecordOutcome::RejectedCleanupWatermark
            );
            assert_ne!(
                recorder.record(make("gemini-boundary", Platform::Gemini, target)),
                UsageRecordOutcome::RejectedCleanupWatermark
            );
            assert_eq!(
                recorder.cleanup_watermark_micros.load(Ordering::Acquire),
                global.timestamp_micros()
            );
            recorder.shutdown(StdDuration::from_secs(5)).await;
        }
        owner.drop_test_schema().await.unwrap();
    }
}
