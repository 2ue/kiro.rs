//! 按请求计算汇总净变更，在同一事务中更新总量和小时桶。
use super::*;

mod backfill;
mod dimensions;
mod persistence;

pub(super) use backfill::{UsageCompatInputBackfill, UsageOverviewTotalsBackfill};
pub(super) use dimensions::usage_rollup_attempt_entries;
use dimensions::{usage_rollup_dimensions, usage_rollup_dimensions_with_platform};
use persistence::*;

#[derive(Clone, Copy, Default)]
pub(super) struct UsageRollupMetrics {
    pub(super) requests: i64,
    pub(super) success_requests: i64,
    pub(super) error_requests: i64,
    pub(super) stream_requests: i64,
    pub(super) non_stream_requests: i64,
    pub(super) priced_requests: i64,
    pub(super) unpriced_requests: i64,
    pub(super) local_prompt_cache_requests: i64,
    pub(super) simulated_requests: i64,
    pub(super) upstream_metadata_requests: i64,

    pub(super) total_input_tokens: i64,
    pub(super) billable_input_tokens: i64,
    /// Uncached input as reported downstream (Anthropic `input_tokens`); the
    /// cache hit-rate denominator is this + cache read + cache creation.
    pub(super) total_compat_input_tokens: i64,
    pub(super) total_output_tokens: i64,
    pub(super) total_cache_read_input_tokens: i64,
    pub(super) total_cache_creation_input_tokens: i64,
    pub(super) local_prompt_cache_input_tokens: i64,
    pub(super) local_prompt_cache_read_input_tokens: i64,
    pub(super) local_prompt_cache_creation_input_tokens: i64,
    pub(super) total_estimated_cost_usd: f64,
    pub(super) total_original_cost_usd: f64,

    pub(super) account_requests: i64,
    pub(super) account_priced_requests: i64,
    pub(super) account_unpriced_requests: i64,
    pub(super) account_cost_floor_applied_requests: i64,
    pub(super) account_raw_cost_usd: f64,
    pub(super) account_shaped_cost_usd: f64,
    pub(super) account_uplifted_cost_usd: f64,
    pub(super) account_profit_usd: f64,
    pub(super) account_reported_cost_usd: f64,
    pub(super) account_billable_cost_usd: f64,
    pub(super) account_cost_floor_delta_usd: f64,
    pub(super) duration_ms_sum: i64,
    pub(super) duration_ms_count: i64,
    pub(super) duration_ms_max: i64,
    /// 账号成本：上游原始成本 × 账号倍率（`UsageRecord::account_cost_usd`）。
    pub(super) account_cost_usd: f64,
    /// 上游原始用量的输入 + 输出 token，总览用来和下游报告量做对照。
    pub(super) account_raw_tokens: i64,
}

impl UsageRollupMetrics {
    pub(super) fn from_record(record: &UsageRecord, direction: i64) -> Self {
        let sign = if direction < 0 { -1 } else { 1 };
        let success = record.status == UsageRecordStatus::Success;
        let local_prompt_cache = record.usage_source == UsageSource::LocalPromptCache;
        let upstream_metadata = record.usage_source == UsageSource::UpstreamMetadata;
        let account = record.route_kind == Some(UsageRouteKind::Account);
        let external_billing = record.account_billing.as_ref();
        let external_priced =
            account && external_billing.is_some_and(|billing| billing.pricing_available);
        Self {
            requests: sign,
            success_requests: signed_bool(success, sign),
            error_requests: signed_bool(!success, sign),
            stream_requests: signed_bool(record.stream, sign),
            non_stream_requests: signed_bool(!record.stream, sign),
            priced_requests: signed_bool(record.pricing_available, sign),
            unpriced_requests: signed_bool(!record.pricing_available, sign),
            local_prompt_cache_requests: signed_bool(local_prompt_cache, sign),
            simulated_requests: signed_bool(record.simulated, sign),
            upstream_metadata_requests: signed_bool(upstream_metadata, sign),

            total_input_tokens: signed_i32(record.total_input_tokens, sign),
            billable_input_tokens: signed_i32(record.billable_input_tokens, sign),
            total_compat_input_tokens: signed_i32(record.compat_input_tokens, sign),
            total_output_tokens: signed_i32(record.output_tokens, sign),
            total_cache_read_input_tokens: signed_i32(record.cache_read_input_tokens, sign),
            total_cache_creation_input_tokens: signed_i32(record.cache_creation_input_tokens, sign),
            local_prompt_cache_input_tokens: if local_prompt_cache {
                signed_i32(record.total_input_tokens, sign)
            } else {
                0
            },
            local_prompt_cache_read_input_tokens: if local_prompt_cache {
                signed_i32(record.cache_read_input_tokens, sign)
            } else {
                0
            },
            local_prompt_cache_creation_input_tokens: if local_prompt_cache {
                signed_i32(record.cache_creation_input_tokens, sign)
            } else {
                0
            },
            total_estimated_cost_usd: record.estimated_cost_usd * sign as f64,
            total_original_cost_usd: record.original_cost_usd * sign as f64,

            account_requests: signed_bool(account, sign),
            account_priced_requests: signed_bool(external_priced, sign),
            account_unpriced_requests: signed_bool(account && !external_priced, sign),
            account_cost_floor_applied_requests: signed_bool(
                external_billing.is_some_and(|billing| billing.cost_floor_applied),
                sign,
            ),
            account_raw_cost_usd: external_billing
                .map(|billing| billing.raw_cost_usd * sign as f64)
                .unwrap_or(0.0),
            account_shaped_cost_usd: external_billing
                .map(|billing| billing.effective_shaped_cost_usd() * sign as f64)
                .unwrap_or(0.0),
            account_uplifted_cost_usd: external_billing
                .map(|billing| billing.effective_uplifted_cost_usd() * sign as f64)
                .unwrap_or(0.0),
            account_profit_usd: external_billing
                .map(|billing| billing.effective_profit_usd() * sign as f64)
                .unwrap_or(0.0),
            account_reported_cost_usd: external_billing
                .map(|billing| billing.reported_cost_usd * sign as f64)
                .unwrap_or(0.0),
            account_billable_cost_usd: external_billing
                .map(|billing| billing.billable_cost_usd * sign as f64)
                .unwrap_or(0.0),
            account_cost_floor_delta_usd: external_billing
                .map(|billing| billing.cost_floor_delta_usd * sign as f64)
                .unwrap_or(0.0),
            duration_ms_sum: (record.duration_ms.min(i64::MAX as u64) as i64) * sign,
            duration_ms_count: sign,
            duration_ms_max: if sign > 0 {
                record.duration_ms.min(i64::MAX as u64) as i64
            } else {
                0
            },
            account_cost_usd: record.account_cost_usd * sign as f64,
            account_raw_tokens: usage_record_raw_tokens(record) * sign,
        }
    }

    pub(super) fn add(&mut self, other: Self) {
        self.requests += other.requests;
        self.success_requests += other.success_requests;
        self.error_requests += other.error_requests;
        self.stream_requests += other.stream_requests;
        self.non_stream_requests += other.non_stream_requests;
        self.priced_requests += other.priced_requests;
        self.unpriced_requests += other.unpriced_requests;
        self.local_prompt_cache_requests += other.local_prompt_cache_requests;
        self.simulated_requests += other.simulated_requests;
        self.upstream_metadata_requests += other.upstream_metadata_requests;
        self.total_input_tokens += other.total_input_tokens;
        self.billable_input_tokens += other.billable_input_tokens;
        self.total_compat_input_tokens += other.total_compat_input_tokens;
        self.total_output_tokens += other.total_output_tokens;
        self.total_cache_read_input_tokens += other.total_cache_read_input_tokens;
        self.total_cache_creation_input_tokens += other.total_cache_creation_input_tokens;
        self.local_prompt_cache_input_tokens += other.local_prompt_cache_input_tokens;
        self.local_prompt_cache_read_input_tokens += other.local_prompt_cache_read_input_tokens;
        self.local_prompt_cache_creation_input_tokens +=
            other.local_prompt_cache_creation_input_tokens;
        self.total_estimated_cost_usd += other.total_estimated_cost_usd;
        self.total_original_cost_usd += other.total_original_cost_usd;
        self.account_requests += other.account_requests;
        self.account_priced_requests += other.account_priced_requests;
        self.account_unpriced_requests += other.account_unpriced_requests;
        self.account_cost_floor_applied_requests += other.account_cost_floor_applied_requests;
        self.account_raw_cost_usd += other.account_raw_cost_usd;
        self.account_shaped_cost_usd += other.account_shaped_cost_usd;
        self.account_uplifted_cost_usd += other.account_uplifted_cost_usd;
        self.account_profit_usd += other.account_profit_usd;
        self.account_reported_cost_usd += other.account_reported_cost_usd;
        self.account_billable_cost_usd += other.account_billable_cost_usd;
        self.account_cost_floor_delta_usd += other.account_cost_floor_delta_usd;
        self.duration_ms_sum += other.duration_ms_sum;
        self.duration_ms_count += other.duration_ms_count;
        self.duration_ms_max = self.duration_ms_max.max(other.duration_ms_max);
        self.account_cost_usd += other.account_cost_usd;
        self.account_raw_tokens += other.account_raw_tokens;
    }
}

/// 上游原始用量的输入 + 输出 token。优先取账号计费里的原始快照，老记录退回顶层 `raw_usage`。
pub(super) fn usage_record_raw_tokens(record: &UsageRecord) -> i64 {
    let raw = record
        .account_billing
        .as_ref()
        .map(|billing| billing.raw_usage)
        .or(record.raw_usage);
    raw.map(|usage| i64::from(usage.total_input_tokens) + i64::from(usage.output_tokens))
        .unwrap_or(0)
}

pub(super) struct UsageRollupDimension {
    pub(super) dimension: &'static str,
    pub(super) key: String,
    pub(super) label: Option<String>,
    pub(super) include_time_bucket: bool,
}

#[derive(Default)]
pub(super) struct UsageRollupAggregate {
    pub(super) label: Option<String>,
    pub(super) metrics: UsageRollupMetrics,
}

impl UsageRollupAggregate {
    pub(super) fn add(&mut self, label: Option<String>, metrics: UsageRollupMetrics) {
        if label.is_some() {
            self.label = label;
        }
        self.metrics.add(metrics);
    }
}

#[derive(Default)]
pub(super) struct UsageRollupBatchDelta {
    pub(super) totals: HashMap<(&'static str, String), UsageRollupAggregate>,
    pub(super) time_buckets: HashMap<(DateTime<Utc>, &'static str, String), UsageRollupAggregate>,
    pub(super) cache_read_totals: HashMap<i32, i64>,
    pub(super) cache_read_time_buckets: HashMap<(DateTime<Utc>, i32), i64>,
    pub(super) duration_time_buckets: HashMap<(DateTime<Utc>, i32), i64>,
    pub(super) has_negative: bool,
}

/// 上线后新增、历史记录需要显式重建才有数据的汇总维度。
/// `rebuild_usage_route_dimensions` 维护命令会删掉这些维度的旧行再从明细重算。
pub(super) const USAGE_LATE_ADDED_ROLLUP_DIMENSIONS: [&str; 2] = [
    USAGE_ROLLUP_ACCOUNT_ATTEMPT_DIMENSION,
    USAGE_ROLLUP_REQUEST_KEY_REJECTION_DIMENSION,
];

impl UsageRollupBatchDelta {
    /// Adds only the named dimensions (totals and hour buckets). Used by the
    /// targeted backfill so the other rollup tables are left untouched.
    pub(super) fn add_record_dimensions(&mut self, record: &UsageRecord, only: &[&str]) {
        let metrics = UsageRollupMetrics::from_record(record, 1);
        let bucket_start = usage_rollup_bucket_start(parse_usage_created_at(record));
        let regular = usage_rollup_dimensions(record)
            .into_iter()
            .map(|dimension| (dimension, metrics));
        let attempts = usage_rollup_attempt_entries(record, 1).into_iter();
        for (dimension, metrics) in regular
            .chain(attempts)
            .filter(|(dimension, _)| only.contains(&dimension.dimension))
        {
            self.totals
                .entry((dimension.dimension, dimension.key.clone()))
                .or_default()
                .add(dimension.label.clone(), metrics);
            if dimension.include_time_bucket {
                self.time_buckets
                    .entry((bucket_start, dimension.dimension, dimension.key))
                    .or_default()
                    .add(dimension.label, metrics);
            }
        }
    }

    pub(super) fn add_record(&mut self, record: &UsageRecord, direction: i64) {
        self.add_record_with_platform(record, direction, true);
    }

    pub(super) fn add_record_with_platform(
        &mut self,
        record: &UsageRecord,
        direction: i64,
        include_platform: bool,
    ) {
        let direction = if direction < 0 { -1 } else { 1 };
        self.has_negative |= direction < 0;
        let metrics = UsageRollupMetrics::from_record(record, direction);
        let created_at = parse_usage_created_at(record);
        let bucket_start = usage_rollup_bucket_start(created_at);
        for dimension in usage_rollup_dimensions_with_platform(record, include_platform) {
            self.totals
                .entry((dimension.dimension, dimension.key.clone()))
                .or_default()
                .add(dimension.label.clone(), metrics);
            if dimension.include_time_bucket {
                self.time_buckets
                    .entry((bucket_start, dimension.dimension, dimension.key))
                    .or_default()
                    .add(dimension.label, metrics);
            }
        }
        // 尝试维度每个尝试一份自己的指标，与整条记录的指标无关；清理抵消走同一条路。
        for (dimension, attempt_metrics) in usage_rollup_attempt_entries(record, direction) {
            self.totals
                .entry((dimension.dimension, dimension.key.clone()))
                .or_default()
                .add(dimension.label.clone(), attempt_metrics);
            if dimension.include_time_bucket {
                self.time_buckets
                    .entry((bucket_start, dimension.dimension, dimension.key))
                    .or_default()
                    .add(dimension.label, attempt_metrics);
            }
        }

        let cache_read = record.cache_read_input_tokens.max(0);
        *self.cache_read_totals.entry(cache_read).or_default() += direction;
        *self
            .cache_read_time_buckets
            .entry((bucket_start, cache_read))
            .or_default() += direction;
        *self
            .duration_time_buckets
            .entry((bucket_start, record.duration_ms.min(i32::MAX as u64) as i32))
            .or_default() += direction;
    }

    pub(super) async fn apply(self, tx: &mut Transaction<'_, Postgres>) -> anyhow::Result<()> {
        self.apply_target(tx, UsageRollupTarget::Global).await
    }

    pub(super) async fn apply_target(
        self,
        tx: &mut Transaction<'_, Postgres>,
        target: UsageRollupTarget,
    ) -> anyhow::Result<()> {
        let UsageRollupBatchDelta {
            totals,
            time_buckets,
            cache_read_totals,
            cache_read_time_buckets,
            duration_time_buckets,
            has_negative,
        } = self;

        // Every writer touches shared global/status/model rollup rows. HashMap
        // iteration order differs across processes, so using it directly creates
        // a cross-instance row-lock inversion even for one-record batches.
        let mut totals = totals.into_iter().collect::<Vec<_>>();
        totals.sort_unstable_by(|(left, _), (right, _)| left.cmp(right));
        let mut time_buckets = time_buckets.into_iter().collect::<Vec<_>>();
        time_buckets.sort_unstable_by(|(left, _), (right, _)| left.cmp(right));
        let mut cache_read_totals = cache_read_totals.into_iter().collect::<Vec<_>>();
        cache_read_totals.sort_unstable_by_key(|(cache_read, _)| *cache_read);
        let mut cache_read_time_buckets = cache_read_time_buckets.into_iter().collect::<Vec<_>>();
        cache_read_time_buckets.sort_unstable_by_key(|(key, _)| *key);
        let mut duration_time_buckets = duration_time_buckets.into_iter().collect::<Vec<_>>();
        duration_time_buckets.sort_unstable_by_key(|(key, _)| *key);

        let (affected_total_dimensions, affected_total_keys): (Vec<_>, Vec<_>) = totals
            .iter()
            .map(|((dimension, key), _)| ((*dimension).to_string(), key.clone()))
            .unzip();
        let (affected_time_buckets, affected_time_dimensions, affected_time_keys) = time_buckets
            .iter()
            .fold((Vec::new(), Vec::new(), Vec::new()), |mut out, entry| {
                out.0.push((entry.0).0);
                out.1.push((entry.0).1.to_string());
                out.2.push((entry.0).2.clone());
                out
            });
        let affected_cache_reads = cache_read_totals
            .iter()
            .map(|(cache_read, _)| *cache_read)
            .collect::<Vec<_>>();
        let mut affected_cache_buckets = cache_read_time_buckets
            .iter()
            .map(|((bucket_start, _), _)| *bucket_start)
            .collect::<Vec<_>>();
        affected_cache_buckets.sort_unstable();
        affected_cache_buckets.dedup();
        let mut affected_duration_buckets = duration_time_buckets
            .iter()
            .map(|((bucket_start, _), _)| *bucket_start)
            .collect::<Vec<_>>();
        affected_duration_buckets.sort_unstable();
        affected_duration_buckets.dedup();
        for ((dimension, key), aggregate) in totals {
            let dimension = UsageRollupDimension {
                dimension,
                key,
                label: aggregate.label,
                include_time_bucket: false,
            };
            upsert_usage_rollup_total_target(tx, target, &dimension, aggregate.metrics).await?;
        }
        for ((bucket_start, dimension, key), aggregate) in time_buckets {
            let dimension = UsageRollupDimension {
                dimension,
                key,
                label: aggregate.label,
                include_time_bucket: true,
            };
            upsert_usage_rollup_time_bucket_target(
                tx,
                target,
                bucket_start,
                &dimension,
                aggregate.metrics,
            )
            .await?;
        }
        for (cache_read, requests) in cache_read_totals {
            upsert_usage_cache_read_total_target(tx, target, cache_read, requests).await?;
        }
        for ((bucket_start, cache_read), requests) in cache_read_time_buckets {
            upsert_usage_cache_read_time_bucket_target(
                tx,
                target,
                bucket_start,
                cache_read,
                requests,
            )
            .await?;
        }
        for ((bucket_start, duration_ms), requests) in duration_time_buckets {
            upsert_usage_duration_time_bucket_target(
                tx,
                target,
                bucket_start,
                duration_ms,
                requests,
            )
            .await?;
        }
        if has_negative {
            reconcile_usage_rollups_after_negative_delta_target(
                tx,
                target,
                &affected_total_dimensions,
                &affected_total_keys,
                &affected_time_buckets,
                &affected_time_dimensions,
                &affected_time_keys,
                &affected_cache_reads,
                &affected_cache_buckets,
                &affected_duration_buckets,
            )
            .await?;
        }
        Ok(())
    }
}

/// 汇总维度名：按账号的每次尝试（含中途失败被切走的）。
pub(super) const USAGE_ROLLUP_ACCOUNT_ATTEMPT_DIMENSION: &str = "account_attempt";
/// 汇总维度名：请求密钥的准入拒绝（限额、并发等 `request_rejection`）。
pub(super) const USAGE_ROLLUP_REQUEST_KEY_REJECTION_DIMENSION: &str = "request_api_key_rejection";
/// 准入拒绝记录的 `error_type`，与 `usage.rs` 的 `REQUEST_REJECTION_ERROR_TYPE` 一致。
pub(super) const USAGE_REQUEST_REJECTION_ERROR_TYPE: &str = "request_rejection";

pub(super) fn parse_usage_created_at(record: &UsageRecord) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(&record.created_at)
        .map(|created_at| created_at.with_timezone(&Utc))
        .unwrap_or_else(|_| Utc::now())
}

pub(super) fn usage_rollup_bucket_start(created_at: DateTime<Utc>) -> DateTime<Utc> {
    created_at
        .with_minute(0)
        .expect("valid minute truncation")
        .with_second(0)
        .expect("valid second truncation")
        .with_nanosecond(0)
        .expect("valid nanosecond truncation")
}

pub(super) fn non_empty_or_unknown(value: &str) -> String {
    let value = value.trim();
    if value.is_empty() {
        "unknown".to_string()
    } else {
        value.to_string()
    }
}

pub(super) fn signed_bool(value: bool, sign: i64) -> i64 {
    if value { sign } else { 0 }
}

pub(super) fn signed_i32(value: i32, sign: i64) -> i64 {
    value as i64 * sign
}
