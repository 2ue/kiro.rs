#[allow(unused_imports)]
use super::*;

type UsageCoverageChecks = Arc<parking_lot::Mutex<Vec<(Option<DateTime<Utc>>, bool)>>>;
type UsageSnapshotCoverage = Arc<tokio::sync::OnceCell<(String, Platform, UsagePlatformCoverage)>>;

#[derive(Debug, Clone)]
pub struct PostgresUsageStore {
    pub(super) store: Arc<PostgresStore>,
    pub(super) platform: Option<Platform>,
    pub(super) read_snapshot: Option<String>,
    pub(super) snapshot_coverage: UsageSnapshotCoverage,
    pub(super) snapshot_gate: Arc<tokio::sync::Semaphore>,
    pub(super) coverage_checks: UsageCoverageChecks,
}

impl PostgresUsageStore {
    pub fn new(store: Arc<PostgresStore>) -> Self {
        Self {
            store,
            platform: None,
            read_snapshot: None,
            snapshot_coverage: Arc::new(tokio::sync::OnceCell::new()),
            snapshot_gate: Arc::new(tokio::sync::Semaphore::new(1)),
            coverage_checks: Arc::new(parking_lot::Mutex::new(Vec::new())),
        }
    }

    #[cfg(test)]
    pub async fn record(&self, record: UsageRecord) -> anyhow::Result<()> {
        self.record_batch(vec![record]).await
    }

    pub async fn record_batch(&self, records: Vec<UsageRecord>) -> anyhow::Result<()> {
        if records.is_empty() {
            return Ok(());
        }
        let started_at = std::time::Instant::now();
        let input_count = records.len();
        let mut records_by_id: HashMap<String, UsageRecord> = HashMap::with_capacity(records.len());
        for record in records {
            records_by_id.insert(record.id.clone(), record);
        }
        let mut records: Vec<UsageRecord> = records_by_id.into_values().collect();
        records.sort_unstable_by(|left, right| left.id.cmp(&right.id));
        let ids: Vec<String> = records.iter().map(|record| record.id.clone()).collect();
        let mut tx = self.store.pool().begin().await?;
        acquire_usage_writer_commit_guard(&mut tx).await?;
        acquire_usage_record_commit_guards(&mut tx, &ids).await?;
        let old_rows = sqlx::query(
            r#"
            SELECT id, platform, data, platform_rollup_generation
            FROM usage_records
            WHERE id = ANY($1)
              AND deleted_at IS NULL
              AND rollup_active
            ORDER BY id
            FOR UPDATE
            "#,
        )
        .bind(&ids)
        .fetch_all(&mut *tx)
        .await?;
        let mut old_records: HashMap<String, (UsageRecord, bool, bool)> =
            HashMap::with_capacity(old_rows.len());
        for row in old_rows {
            let id: String = row.try_get("id")?;
            let value: serde_json::Value = row.try_get("data")?;
            let include_platform = value.get("platform").is_some();
            let mut record: UsageRecord = serde_json::from_value(value)?;
            record.platform = serde_json::from_value(row.try_get::<String, _>("platform")?.into())?;
            apply_usage_record_legacy_cost_compatibility(&mut record);
            let crossed: i64 = row.try_get("platform_rollup_generation")?;
            old_records.insert(id, (record, include_platform, crossed > 0));
        }

        let mut uncertain_platforms = std::collections::BTreeMap::<Platform, DateTime<Utc>>::new();
        let mut rollups = UsageRollupBatchDelta::default();
        let mut platform_rollups =
            std::collections::BTreeMap::<Platform, UsageRollupBatchDelta>::new();
        for record in &records {
            if upsert_usage_record_in_tx(&mut tx, record).await? {
                if let Some((old_record, include_platform, crossed)) = old_records.get(&record.id) {
                    rollups.add_record_with_platform(old_record, -1, *include_platform);
                    if !*crossed {
                        let boundary = Utc::now()
                            .max(
                                parse_usage_created_at(old_record)
                                    + ChronoDuration::microseconds(1),
                            )
                            .max(parse_usage_created_at(record) + ChronoDuration::microseconds(1));
                        uncertain_platforms
                            .entry(old_record.platform)
                            .and_modify(|value| *value = (*value).max(boundary))
                            .or_insert(boundary);
                    }
                    if *crossed {
                        platform_rollups
                            .entry(old_record.platform)
                            .or_default()
                            .add_record_with_platform(old_record, -1, *include_platform);
                    }
                }
                rollups.add_record(record, 1);
                platform_rollups
                    .entry(record.platform)
                    .or_default()
                    .add_record(record, 1);
            }
        }
        rollups.apply(&mut tx).await?;
        for (platform, delta) in platform_rollups {
            delta
                .apply_target(&mut tx, UsageRollupTarget::Platform(platform))
                .await?;
        }
        for (platform, boundary) in uncertain_platforms {
            sqlx::query("UPDATE usage_platform_coverage SET totals_exact=FALSE,r6_source_exact=FALSE,exact_from=GREATEST(exact_from,$2),source='untracked_legacy_update',generation=generation+1,updated_at=now() WHERE platform=$1")
                .bind(platform.as_str()).bind(boundary).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        let elapsed = started_at.elapsed();
        if elapsed >= std::time::Duration::from_millis(500)
            || (records.len() > 1 && elapsed >= std::time::Duration::from_millis(250))
        {
            tracing::warn!(
                input_count,
                persisted_count = records.len(),
                elapsed_ms = elapsed.as_millis() as u64,
                "PgSQL usage 批量写入耗时较长"
            );
        } else if elapsed >= std::time::Duration::from_millis(100) {
            tracing::debug!(
                input_count,
                persisted_count = records.len(),
                elapsed_ms = elapsed.as_millis() as u64,
                "PgSQL usage 批量写入耗时略高"
            );
        }
        Ok(())
    }
}

pub(super) fn apply_usage_record_legacy_cost_compatibility(record: &mut UsageRecord) {
    if record.original_cost_usd != 0.0 {
        return;
    }

    if let Some(account_billing) = record
        .account_billing
        .as_ref()
        .filter(|billing| billing.raw_cost_usd != 0.0)
    {
        record.original_cost_usd = account_billing.raw_cost_usd;
        return;
    }

    if record.estimated_cost_usd != 0.0 {
        record.original_cost_usd = record.estimated_cost_usd;
    }
}

pub(super) async fn upsert_usage_record_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    record: &UsageRecord,
) -> anyhow::Result<bool> {
    let value = serde_json::to_value(record)?;
    let created_at = chrono::DateTime::parse_from_rfc3339(&record.created_at)
        .map(|dt| dt.with_timezone(&Utc))
        .unwrap_or_else(|_| Utc::now());
    let applied = sqlx::query(
        r#"
        INSERT INTO usage_records (
            id, created_at, endpoint, stream, model, conversation_id, account_id,
            account_label, status, usage_source, total_input_tokens, compat_input_tokens,
            billable_input_tokens, output_tokens, cache_read_input_tokens,
            cache_creation_input_tokens, cache_creation_5m_input_tokens,
            cache_creation_1h_input_tokens, estimated_cost_usd, original_cost_usd,
            pricing_available, pricing_model, duration_ms, simulated,
            error_type, error_message, error_detail, data, account_cost_usd, platform, platform_rollup_generation
        )
        SELECT
            $1, $2, $3, $4, $5, $6, $7, $8, $9, $10,
            $11, $12, $13, $14, $15, $16, $17, $18,
            $19, $20, $21, $22, $23, $24, $25, $26, $27, $28, $29, $30, 1
        WHERE $2 >= COALESCE(
            (
                SELECT MAX(cutoff_at)
                FROM usage_cleanup_watermarks
                WHERE scope IN ('soft_delete_created_at', 'soft_delete_created_at:platform:' || $30)
            ),
            '-infinity'::timestamptz
        )
        ON CONFLICT (id) DO UPDATE
        SET platform = EXCLUDED.platform,
            platform_rollup_generation = EXCLUDED.platform_rollup_generation,
            created_at = EXCLUDED.created_at,
            endpoint = EXCLUDED.endpoint,
            stream = EXCLUDED.stream,
            model = EXCLUDED.model,
            conversation_id = EXCLUDED.conversation_id,
            account_id = EXCLUDED.account_id,
            account_label = EXCLUDED.account_label,
            status = EXCLUDED.status,
            usage_source = EXCLUDED.usage_source,
            total_input_tokens = EXCLUDED.total_input_tokens,
            compat_input_tokens = EXCLUDED.compat_input_tokens,
            billable_input_tokens = EXCLUDED.billable_input_tokens,
            output_tokens = EXCLUDED.output_tokens,
            cache_read_input_tokens = EXCLUDED.cache_read_input_tokens,
            cache_creation_input_tokens = EXCLUDED.cache_creation_input_tokens,
            cache_creation_5m_input_tokens = EXCLUDED.cache_creation_5m_input_tokens,
            cache_creation_1h_input_tokens = EXCLUDED.cache_creation_1h_input_tokens,
            estimated_cost_usd = EXCLUDED.estimated_cost_usd,
            original_cost_usd = EXCLUDED.original_cost_usd,

            pricing_available = EXCLUDED.pricing_available,
            pricing_model = EXCLUDED.pricing_model,
            duration_ms = EXCLUDED.duration_ms,
            simulated = EXCLUDED.simulated,


            error_type = EXCLUDED.error_type,
            error_message = EXCLUDED.error_message,
            error_detail = EXCLUDED.error_detail,
            data = EXCLUDED.data,
            account_cost_usd = EXCLUDED.account_cost_usd,
            updated_at = now()
        WHERE usage_records.deleted_at IS NULL
          AND usage_records.rollup_active
        RETURNING id
        "#,
    )
    .bind(&record.id)
    .bind(created_at)
    .bind(&record.endpoint)
    .bind(record.stream)
    .bind(&record.model)
    .bind(&record.conversation_id)
    .bind(record.credential_id.map(|id| id as i64))
    .bind(&record.credential_label)
    .bind(usage_status_value(record.status))
    .bind(usage_source_value(record.usage_source))
    .bind(record.total_input_tokens)
    .bind(record.compat_input_tokens)
    .bind(record.billable_input_tokens)
    .bind(record.output_tokens)
    .bind(record.cache_read_input_tokens)
    .bind(record.cache_creation_input_tokens)
    .bind(record.cache_creation_5m_input_tokens)
    .bind(record.cache_creation_1h_input_tokens)
    .bind(record.estimated_cost_usd)
    .bind(record.original_cost_usd)
    .bind(record.pricing_available)
    .bind(&record.pricing_model)
    .bind(u64_to_i64(record.duration_ms))
    .bind(record.simulated)
    .bind(&record.error_type)
    .bind(&record.error_message)
    .bind(&record.error_detail)
    .bind(value)
    .bind(record.account_cost_usd)
    .bind(record.platform.as_str())
    .fetch_optional(&mut **tx)
    .await?;
    Ok(applied.is_some())
}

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

/// Accumulates the overview totals (`account_cost_usd`, raw tokens) per rollup row for the
/// targeted backfill of the two columns added after launch.
#[derive(Default)]
pub(super) struct UsageOverviewTotalsBackfill {
    pub(super) totals: HashMap<(&'static str, String), (f64, i64)>,
    pub(super) time_buckets: HashMap<(DateTime<Utc>, &'static str, String), (f64, i64)>,
}

impl UsageOverviewTotalsBackfill {
    pub(super) fn add_record(&mut self, record: &UsageRecord, include_platform: bool) {
        let cost = record.account_cost_usd;
        let raw_tokens = usage_record_raw_tokens(record);
        if cost == 0.0 && raw_tokens == 0 {
            return;
        }
        let bucket_start = usage_rollup_bucket_start(parse_usage_created_at(record));
        for dimension in usage_rollup_dimensions_with_platform(record, include_platform) {
            let total = self
                .totals
                .entry((dimension.dimension, dimension.key.clone()))
                .or_default();
            total.0 += cost;
            total.1 += raw_tokens;
            if dimension.include_time_bucket {
                let bucket = self
                    .time_buckets
                    .entry((bucket_start, dimension.dimension, dimension.key))
                    .or_default();
                bucket.0 += cost;
                bucket.1 += raw_tokens;
            }
        }
    }

    pub(super) async fn apply(self, tx: &mut Transaction<'_, Postgres>) -> anyhow::Result<()> {
        const CHUNK: usize = 5_000;
        let totals = self.totals.into_iter().collect::<Vec<_>>();
        for chunk in totals.chunks(CHUNK) {
            let dimensions = chunk
                .iter()
                .map(|((d, _), _)| d.to_string())
                .collect::<Vec<_>>();
            let keys = chunk
                .iter()
                .map(|((_, k), _)| k.clone())
                .collect::<Vec<_>>();
            let costs = chunk.iter().map(|(_, v)| v.0).collect::<Vec<_>>();
            let tokens = chunk.iter().map(|(_, v)| v.1).collect::<Vec<_>>();
            sqlx::query(
                r#"
                UPDATE usage_rollup_totals AS rollup
                SET account_cost_usd = source.cost,
                    account_raw_tokens = source.tokens
                FROM unnest($1::text[], $2::text[], $3::double precision[], $4::bigint[])
                    AS source(dimension, dimension_key, cost, tokens)
                WHERE rollup.dimension = source.dimension
                  AND rollup.dimension_key = source.dimension_key
                "#,
            )
            .bind(&dimensions)
            .bind(&keys)
            .bind(&costs)
            .bind(&tokens)
            .execute(&mut **tx)
            .await?;
        }
        let buckets = self.time_buckets.into_iter().collect::<Vec<_>>();
        for chunk in buckets.chunks(CHUNK) {
            let starts = chunk.iter().map(|((b, _, _), _)| *b).collect::<Vec<_>>();
            let dimensions = chunk
                .iter()
                .map(|((_, d, _), _)| d.to_string())
                .collect::<Vec<_>>();
            let keys = chunk
                .iter()
                .map(|((_, _, k), _)| k.clone())
                .collect::<Vec<_>>();
            let costs = chunk.iter().map(|(_, v)| v.0).collect::<Vec<_>>();
            let tokens = chunk.iter().map(|(_, v)| v.1).collect::<Vec<_>>();
            sqlx::query(
                r#"
                UPDATE usage_rollup_time_buckets AS rollup
                SET account_cost_usd = source.cost,
                    account_raw_tokens = source.tokens
                FROM unnest($1::timestamptz[], $2::text[], $3::text[], $4::double precision[], $5::bigint[])
                    AS source(bucket_start, dimension, dimension_key, cost, tokens)
                WHERE rollup.bucket_start = source.bucket_start
                  AND rollup.dimension = source.dimension
                  AND rollup.dimension_key = source.dimension_key
                "#,
            )
            .bind(&starts)
            .bind(&dimensions)
            .bind(&keys)
            .bind(&costs)
            .bind(&tokens)
            .execute(&mut **tx)
            .await?;
        }
        Ok(())
    }
}

/// Accumulates `compat_input_tokens` per rollup row for the targeted backfill.
#[derive(Default)]
pub(super) struct UsageCompatInputBackfill {
    pub(super) totals: HashMap<(&'static str, String), i64>,
    pub(super) time_buckets: HashMap<(DateTime<Utc>, &'static str, String), i64>,
}

impl UsageCompatInputBackfill {
    pub(super) fn add_record(&mut self, record: &UsageRecord, include_platform: bool) {
        let value = i64::from(record.compat_input_tokens);
        if value == 0 {
            return;
        }
        let bucket_start = usage_rollup_bucket_start(parse_usage_created_at(record));
        for dimension in usage_rollup_dimensions_with_platform(record, include_platform) {
            *self
                .totals
                .entry((dimension.dimension, dimension.key.clone()))
                .or_default() += value;
            if dimension.include_time_bucket {
                *self
                    .time_buckets
                    .entry((bucket_start, dimension.dimension, dimension.key))
                    .or_default() += value;
            }
        }
    }

    pub(super) async fn apply(self, tx: &mut Transaction<'_, Postgres>) -> anyhow::Result<()> {
        const CHUNK: usize = 5_000;
        let totals = self.totals.into_iter().collect::<Vec<_>>();
        for chunk in totals.chunks(CHUNK) {
            let dimensions = chunk
                .iter()
                .map(|((d, _), _)| d.to_string())
                .collect::<Vec<_>>();
            let keys = chunk
                .iter()
                .map(|((_, k), _)| k.clone())
                .collect::<Vec<_>>();
            let values = chunk.iter().map(|(_, v)| *v).collect::<Vec<_>>();
            sqlx::query(
                r#"
                UPDATE usage_rollup_totals AS rollup
                SET total_compat_input_tokens = source.value
                FROM unnest($1::text[], $2::text[], $3::bigint[])
                    AS source(dimension, dimension_key, value)
                WHERE rollup.dimension = source.dimension
                  AND rollup.dimension_key = source.dimension_key
                "#,
            )
            .bind(&dimensions)
            .bind(&keys)
            .bind(&values)
            .execute(&mut **tx)
            .await?;
        }
        let buckets = self.time_buckets.into_iter().collect::<Vec<_>>();
        for chunk in buckets.chunks(CHUNK) {
            let starts = chunk.iter().map(|((b, _, _), _)| *b).collect::<Vec<_>>();
            let dimensions = chunk
                .iter()
                .map(|((_, d, _), _)| d.to_string())
                .collect::<Vec<_>>();
            let keys = chunk
                .iter()
                .map(|((_, _, k), _)| k.clone())
                .collect::<Vec<_>>();
            let values = chunk.iter().map(|(_, v)| *v).collect::<Vec<_>>();
            sqlx::query(
                r#"
                UPDATE usage_rollup_time_buckets AS rollup
                SET total_compat_input_tokens = source.value
                FROM unnest($1::timestamptz[], $2::text[], $3::text[], $4::bigint[])
                    AS source(bucket_start, dimension, dimension_key, value)
                WHERE rollup.bucket_start = source.bucket_start
                  AND rollup.dimension = source.dimension
                  AND rollup.dimension_key = source.dimension_key
                "#,
            )
            .bind(&starts)
            .bind(&dimensions)
            .bind(&keys)
            .bind(&values)
            .execute(&mut **tx)
            .await?;
        }
        Ok(())
    }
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

/// 一条记录里每次账号尝试各自的汇总增量：每个尝试贡献一次 `requests`，
/// `action == "success"` 计成功、否则计错误；耗时取尝试自己的耗时，token/成本列为 0。
/// 最终成功的那次尝试也在内，所以 `account_attempt.requests >= account.requests`。
pub(super) fn usage_rollup_attempt_entries(
    record: &UsageRecord,
    direction: i64,
) -> Vec<(UsageRollupDimension, UsageRollupMetrics)> {
    let sign = if direction < 0 { -1 } else { 1 };
    let last_index = record.external_attempts.len().saturating_sub(1);
    let earlier_duration_ms: u64 = record
        .external_attempts
        .iter()
        .take(last_index)
        .map(|attempt| attempt.duration_ms)
        .sum();
    record
        .external_attempts
        .iter()
        .enumerate()
        .map(|(index, attempt)| {
            // 拿到响应头时最后一次尝试就记成了 success；之后流中途出错或客户端断开，
            // 记录状态不再是 Success，这次尝试也要按失败计，和账号维度同一口径。
            // 它的耗时取整个请求耗时减去前面几次尝试，而不是只到响应头。
            let dispatched = index == last_index && attempt.action == "success";
            let success = if dispatched {
                record.status == UsageRecordStatus::Success
            } else {
                attempt.action == "success"
            };
            let duration_ms = if dispatched {
                record
                    .duration_ms
                    .saturating_sub(earlier_duration_ms)
                    .max(attempt.duration_ms)
            } else {
                attempt.duration_ms
            };
            let duration = duration_ms.min(i64::MAX as u64) as i64;
            let metrics = UsageRollupMetrics {
                requests: sign,
                success_requests: signed_bool(success, sign),
                error_requests: signed_bool(!success, sign),
                duration_ms_sum: duration * sign,
                duration_ms_count: sign,
                duration_ms_max: if sign > 0 { duration } else { 0 },
                ..UsageRollupMetrics::default()
            };
            let dimension = UsageRollupDimension {
                dimension: USAGE_ROLLUP_ACCOUNT_ATTEMPT_DIMENSION,
                key: attempt.pool_id.to_string(),
                label: Some(attempt.pool_name.trim())
                    .filter(|value| !value.is_empty())
                    .map(str::to_string),
                include_time_bucket: true,
            };
            (dimension, metrics)
        })
        .collect()
}

pub(super) fn usage_rollup_dimensions(record: &UsageRecord) -> Vec<UsageRollupDimension> {
    usage_rollup_dimensions_with_platform(record, true)
}

fn usage_rollup_dimensions_with_platform(
    record: &UsageRecord,
    include_platform: bool,
) -> Vec<UsageRollupDimension> {
    let status = usage_status_value(record.status).to_string();
    let source = usage_source_value(record.usage_source).to_string();
    let model = non_empty_or_unknown(&record.model);
    let endpoint = non_empty_or_unknown(&record.endpoint);
    let mut dimensions = vec![
        UsageRollupDimension {
            dimension: "global",
            key: "all".to_string(),
            label: None,
            include_time_bucket: true,
        },
        UsageRollupDimension {
            dimension: "status",
            key: status,
            label: None,
            include_time_bucket: true,
        },
        UsageRollupDimension {
            dimension: "usage_source",
            key: source,
            label: None,
            include_time_bucket: true,
        },
        UsageRollupDimension {
            dimension: "model",
            key: model,
            label: None,
            include_time_bucket: true,
        },
        UsageRollupDimension {
            dimension: "endpoint",
            key: endpoint,
            label: None,
            include_time_bucket: true,
        },
    ];

    if include_platform {
        dimensions.push(UsageRollupDimension {
            dimension: "platform",
            key: record.platform.as_str().to_string(),
            label: None,
            include_time_bucket: true,
        });
    }

    let request_api_key = non_empty_or_unknown(record.request_api_key_id.as_deref().unwrap_or(""));
    dimensions.push(UsageRollupDimension {
        dimension: "request_api_key",
        key: request_api_key,
        label: None,
        include_time_bucket: true,
    });

    if let Some(credential_id) = record.credential_id {
        dimensions.push(UsageRollupDimension {
            dimension: "credential",
            key: credential_id.to_string(),
            label: record
                .credential_label
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string),
            include_time_bucket: true,
        });
    }

    if let Some(account_id) = record.account_id {
        dimensions.push(UsageRollupDimension {
            dimension: "account",
            key: account_id.to_string(),
            label: record
                .account_name
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string),
            include_time_bucket: true,
        });
    }

    if let Some(conversation_id) = record
        .conversation_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        dimensions.push(UsageRollupDimension {
            dimension: "conversation",
            key: conversation_id.to_string(),
            label: None,
            include_time_bucket: false,
        });
    }

    if record.status != UsageRecordStatus::Success {
        dimensions.push(UsageRollupDimension {
            dimension: "error",
            key: record
                .error_type
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .unwrap_or(usage_status_value(record.status))
                .to_string(),
            label: record
                .error_message
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string),
            include_time_bucket: true,
        });
        // 准入拒绝（限额、并发等）单独按请求密钥计数，安全页用它显示“24h 拒绝 N 次”。
        if record.error_type.as_deref() == Some(USAGE_REQUEST_REJECTION_ERROR_TYPE)
            && let Some(key_id) = record
                .request_api_key_id
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
        {
            dimensions.push(UsageRollupDimension {
                dimension: USAGE_ROLLUP_REQUEST_KEY_REJECTION_DIMENSION,
                key: key_id.to_string(),
                label: None,
                include_time_bucket: true,
            });
        }
    }

    dimensions
}

pub(super) async fn upsert_usage_rollup_total_target(
    tx: &mut Transaction<'_, Postgres>,
    target: UsageRollupTarget,
    dimension: &UsageRollupDimension,
    metrics: UsageRollupMetrics,
) -> anyhow::Result<()> {
    sqlx::query(&target.sql(r#"
        INSERT INTO usage_rollup_totals (
            dimension, dimension_key, dimension_label, requests, success_requests,
            error_requests, stream_requests, non_stream_requests, priced_requests,
            unpriced_requests, local_prompt_cache_requests, simulated_requests,
            upstream_metadata_requests,
            total_input_tokens, billable_input_tokens, total_output_tokens,
            total_cache_read_input_tokens, total_cache_creation_input_tokens,
            local_prompt_cache_input_tokens, local_prompt_cache_read_input_tokens,
            local_prompt_cache_creation_input_tokens, total_estimated_cost_usd,
            total_original_cost_usd,
            account_requests, account_priced_requests, account_unpriced_requests,
            account_cost_floor_applied_requests, account_raw_cost_usd,
            account_shaped_cost_usd, account_uplifted_cost_usd,
            account_profit_usd, account_reported_cost_usd,
            account_billable_cost_usd, account_cost_floor_delta_usd,
            duration_ms_sum, duration_ms_count, duration_ms_max, total_compat_input_tokens,
            account_cost_usd, account_raw_tokens, updated_at
        )
        VALUES (
            $1, $2, $3, $4, $5, $6, $7, $8, $9, $10,
            $11, $12, $13, $14, $15, $16,
            $17, $18, $19, $20, $21, $22, $23,
            $24, $25, $26, $27, $28, $29, $30, $31,
            $32, $33, $34, $35, $36, $37, $38, $39, $40, now()
        )
        ON CONFLICT (dimension, dimension_key) DO UPDATE
        SET dimension_label = COALESCE(EXCLUDED.dimension_label, usage_rollup_totals.dimension_label),
            requests = usage_rollup_totals.requests + EXCLUDED.requests,
            success_requests = usage_rollup_totals.success_requests + EXCLUDED.success_requests,
            error_requests = usage_rollup_totals.error_requests + EXCLUDED.error_requests,
            stream_requests = usage_rollup_totals.stream_requests + EXCLUDED.stream_requests,
            non_stream_requests = usage_rollup_totals.non_stream_requests + EXCLUDED.non_stream_requests,
            priced_requests = usage_rollup_totals.priced_requests + EXCLUDED.priced_requests,
            unpriced_requests = usage_rollup_totals.unpriced_requests + EXCLUDED.unpriced_requests,
            local_prompt_cache_requests = usage_rollup_totals.local_prompt_cache_requests + EXCLUDED.local_prompt_cache_requests,
            simulated_requests = usage_rollup_totals.simulated_requests + EXCLUDED.simulated_requests,
            upstream_metadata_requests = usage_rollup_totals.upstream_metadata_requests + EXCLUDED.upstream_metadata_requests,


            total_input_tokens = usage_rollup_totals.total_input_tokens + EXCLUDED.total_input_tokens,
            billable_input_tokens = usage_rollup_totals.billable_input_tokens + EXCLUDED.billable_input_tokens,
            total_compat_input_tokens = usage_rollup_totals.total_compat_input_tokens + EXCLUDED.total_compat_input_tokens,
            total_output_tokens = usage_rollup_totals.total_output_tokens + EXCLUDED.total_output_tokens,
            total_cache_read_input_tokens = usage_rollup_totals.total_cache_read_input_tokens + EXCLUDED.total_cache_read_input_tokens,
            total_cache_creation_input_tokens = usage_rollup_totals.total_cache_creation_input_tokens + EXCLUDED.total_cache_creation_input_tokens,
            local_prompt_cache_input_tokens = usage_rollup_totals.local_prompt_cache_input_tokens + EXCLUDED.local_prompt_cache_input_tokens,
            local_prompt_cache_read_input_tokens = usage_rollup_totals.local_prompt_cache_read_input_tokens + EXCLUDED.local_prompt_cache_read_input_tokens,
            local_prompt_cache_creation_input_tokens = usage_rollup_totals.local_prompt_cache_creation_input_tokens + EXCLUDED.local_prompt_cache_creation_input_tokens,
            total_estimated_cost_usd = usage_rollup_totals.total_estimated_cost_usd + EXCLUDED.total_estimated_cost_usd,
            total_original_cost_usd = usage_rollup_totals.total_original_cost_usd + EXCLUDED.total_original_cost_usd,

            account_requests = usage_rollup_totals.account_requests + EXCLUDED.account_requests,
            account_priced_requests = usage_rollup_totals.account_priced_requests + EXCLUDED.account_priced_requests,
            account_unpriced_requests = usage_rollup_totals.account_unpriced_requests + EXCLUDED.account_unpriced_requests,
            account_cost_floor_applied_requests = usage_rollup_totals.account_cost_floor_applied_requests + EXCLUDED.account_cost_floor_applied_requests,
            account_raw_cost_usd = usage_rollup_totals.account_raw_cost_usd + EXCLUDED.account_raw_cost_usd,
            account_shaped_cost_usd = usage_rollup_totals.account_shaped_cost_usd + EXCLUDED.account_shaped_cost_usd,
            account_uplifted_cost_usd = usage_rollup_totals.account_uplifted_cost_usd + EXCLUDED.account_uplifted_cost_usd,
            account_profit_usd = usage_rollup_totals.account_profit_usd + EXCLUDED.account_profit_usd,
            account_reported_cost_usd = usage_rollup_totals.account_reported_cost_usd + EXCLUDED.account_reported_cost_usd,
            account_billable_cost_usd = usage_rollup_totals.account_billable_cost_usd + EXCLUDED.account_billable_cost_usd,
            account_cost_floor_delta_usd = usage_rollup_totals.account_cost_floor_delta_usd + EXCLUDED.account_cost_floor_delta_usd,
            duration_ms_sum = usage_rollup_totals.duration_ms_sum + EXCLUDED.duration_ms_sum,
            duration_ms_count = usage_rollup_totals.duration_ms_count + EXCLUDED.duration_ms_count,
            duration_ms_max = CASE
                WHEN usage_rollup_totals.duration_ms_count + EXCLUDED.duration_ms_count <= 0 THEN 0
                ELSE GREATEST(usage_rollup_totals.duration_ms_max, EXCLUDED.duration_ms_max)
            END,
            account_cost_usd = usage_rollup_totals.account_cost_usd + EXCLUDED.account_cost_usd,
            account_raw_tokens = usage_rollup_totals.account_raw_tokens + EXCLUDED.account_raw_tokens,
            updated_at = now()
        "#))
    .bind(dimension.dimension)
    .bind(&dimension.key)
    .bind(&dimension.label)
    .bind(metrics.requests)
    .bind(metrics.success_requests)
    .bind(metrics.error_requests)
    .bind(metrics.stream_requests)
    .bind(metrics.non_stream_requests)
    .bind(metrics.priced_requests)
    .bind(metrics.unpriced_requests)
    .bind(metrics.local_prompt_cache_requests)
    .bind(metrics.simulated_requests)
    .bind(metrics.upstream_metadata_requests)


    .bind(metrics.total_input_tokens)
    .bind(metrics.billable_input_tokens)
    .bind(metrics.total_output_tokens)
    .bind(metrics.total_cache_read_input_tokens)
    .bind(metrics.total_cache_creation_input_tokens)
    .bind(metrics.local_prompt_cache_input_tokens)
    .bind(metrics.local_prompt_cache_read_input_tokens)
    .bind(metrics.local_prompt_cache_creation_input_tokens)
    .bind(metrics.total_estimated_cost_usd)
    .bind(metrics.total_original_cost_usd)

    .bind(metrics.account_requests)
    .bind(metrics.account_priced_requests)
    .bind(metrics.account_unpriced_requests)
    .bind(metrics.account_cost_floor_applied_requests)
    .bind(metrics.account_raw_cost_usd)
    .bind(metrics.account_shaped_cost_usd)
    .bind(metrics.account_uplifted_cost_usd)
    .bind(metrics.account_profit_usd)
    .bind(metrics.account_reported_cost_usd)
    .bind(metrics.account_billable_cost_usd)
    .bind(metrics.account_cost_floor_delta_usd)
    .bind(metrics.duration_ms_sum)
    .bind(metrics.duration_ms_count)
    .bind(metrics.duration_ms_max)
    .bind(metrics.total_compat_input_tokens)
    .bind(metrics.account_cost_usd)
    .bind(metrics.account_raw_tokens)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub(super) async fn upsert_usage_rollup_time_bucket_target(
    tx: &mut Transaction<'_, Postgres>,
    target: UsageRollupTarget,
    bucket_start: DateTime<Utc>,
    dimension: &UsageRollupDimension,
    metrics: UsageRollupMetrics,
) -> anyhow::Result<()> {
    sqlx::query(&target.sql(r#"
        INSERT INTO usage_rollup_time_buckets (
            bucket_start, dimension, dimension_key, dimension_label, requests,
            success_requests, error_requests, stream_requests, non_stream_requests,
            priced_requests, unpriced_requests, local_prompt_cache_requests,
            simulated_requests, upstream_metadata_requests, total_input_tokens, billable_input_tokens,
            total_output_tokens, total_cache_read_input_tokens,
            total_cache_creation_input_tokens, local_prompt_cache_input_tokens,
            local_prompt_cache_read_input_tokens, local_prompt_cache_creation_input_tokens,
            total_estimated_cost_usd, total_original_cost_usd,
            account_requests, account_priced_requests,
            account_unpriced_requests, account_cost_floor_applied_requests,
            account_raw_cost_usd, account_shaped_cost_usd,
            account_uplifted_cost_usd, account_profit_usd, account_reported_cost_usd,
            account_billable_cost_usd, account_cost_floor_delta_usd,
            duration_ms_sum, duration_ms_count,
            duration_ms_max, total_compat_input_tokens, account_cost_usd, account_raw_tokens,
            updated_at
        )
        VALUES (
            $1, $2, $3, $4, $5, $6, $7, $8, $9, $10,
            $11, $12, $13, $14, $15, $16,
            $17, $18, $19, $20, $21, $22, $23, $24, $25, $26, $27, $28, $29, $30, $31,
            $32, $33, $34, $35, $36, $37, $38, $39, $40, $41, now()
        )
        ON CONFLICT (bucket_start, dimension, dimension_key) DO UPDATE
        SET dimension_label = COALESCE(EXCLUDED.dimension_label, usage_rollup_time_buckets.dimension_label),
            requests = usage_rollup_time_buckets.requests + EXCLUDED.requests,
            success_requests = usage_rollup_time_buckets.success_requests + EXCLUDED.success_requests,
            error_requests = usage_rollup_time_buckets.error_requests + EXCLUDED.error_requests,
            stream_requests = usage_rollup_time_buckets.stream_requests + EXCLUDED.stream_requests,
            non_stream_requests = usage_rollup_time_buckets.non_stream_requests + EXCLUDED.non_stream_requests,
            priced_requests = usage_rollup_time_buckets.priced_requests + EXCLUDED.priced_requests,
            unpriced_requests = usage_rollup_time_buckets.unpriced_requests + EXCLUDED.unpriced_requests,
            local_prompt_cache_requests = usage_rollup_time_buckets.local_prompt_cache_requests + EXCLUDED.local_prompt_cache_requests,
            simulated_requests = usage_rollup_time_buckets.simulated_requests + EXCLUDED.simulated_requests,
            upstream_metadata_requests = usage_rollup_time_buckets.upstream_metadata_requests + EXCLUDED.upstream_metadata_requests,


            total_input_tokens = usage_rollup_time_buckets.total_input_tokens + EXCLUDED.total_input_tokens,
            billable_input_tokens = usage_rollup_time_buckets.billable_input_tokens + EXCLUDED.billable_input_tokens,
            total_compat_input_tokens = usage_rollup_time_buckets.total_compat_input_tokens + EXCLUDED.total_compat_input_tokens,
            total_output_tokens = usage_rollup_time_buckets.total_output_tokens + EXCLUDED.total_output_tokens,
            total_cache_read_input_tokens = usage_rollup_time_buckets.total_cache_read_input_tokens + EXCLUDED.total_cache_read_input_tokens,
            total_cache_creation_input_tokens = usage_rollup_time_buckets.total_cache_creation_input_tokens + EXCLUDED.total_cache_creation_input_tokens,
            local_prompt_cache_input_tokens = usage_rollup_time_buckets.local_prompt_cache_input_tokens + EXCLUDED.local_prompt_cache_input_tokens,
            local_prompt_cache_read_input_tokens = usage_rollup_time_buckets.local_prompt_cache_read_input_tokens + EXCLUDED.local_prompt_cache_read_input_tokens,
            local_prompt_cache_creation_input_tokens = usage_rollup_time_buckets.local_prompt_cache_creation_input_tokens + EXCLUDED.local_prompt_cache_creation_input_tokens,
            total_estimated_cost_usd = usage_rollup_time_buckets.total_estimated_cost_usd + EXCLUDED.total_estimated_cost_usd,
            total_original_cost_usd = usage_rollup_time_buckets.total_original_cost_usd + EXCLUDED.total_original_cost_usd,

            account_requests = usage_rollup_time_buckets.account_requests + EXCLUDED.account_requests,
            account_priced_requests = usage_rollup_time_buckets.account_priced_requests + EXCLUDED.account_priced_requests,
            account_unpriced_requests = usage_rollup_time_buckets.account_unpriced_requests + EXCLUDED.account_unpriced_requests,
            account_cost_floor_applied_requests = usage_rollup_time_buckets.account_cost_floor_applied_requests + EXCLUDED.account_cost_floor_applied_requests,
            account_raw_cost_usd = usage_rollup_time_buckets.account_raw_cost_usd + EXCLUDED.account_raw_cost_usd,
            account_shaped_cost_usd = usage_rollup_time_buckets.account_shaped_cost_usd + EXCLUDED.account_shaped_cost_usd,
            account_uplifted_cost_usd = usage_rollup_time_buckets.account_uplifted_cost_usd + EXCLUDED.account_uplifted_cost_usd,
            account_profit_usd = usage_rollup_time_buckets.account_profit_usd + EXCLUDED.account_profit_usd,
            account_reported_cost_usd = usage_rollup_time_buckets.account_reported_cost_usd + EXCLUDED.account_reported_cost_usd,
            account_billable_cost_usd = usage_rollup_time_buckets.account_billable_cost_usd + EXCLUDED.account_billable_cost_usd,
            account_cost_floor_delta_usd = usage_rollup_time_buckets.account_cost_floor_delta_usd + EXCLUDED.account_cost_floor_delta_usd,
            duration_ms_sum = usage_rollup_time_buckets.duration_ms_sum + EXCLUDED.duration_ms_sum,
            duration_ms_count = usage_rollup_time_buckets.duration_ms_count + EXCLUDED.duration_ms_count,
            duration_ms_max = CASE
                WHEN usage_rollup_time_buckets.duration_ms_count + EXCLUDED.duration_ms_count <= 0 THEN 0
                ELSE GREATEST(usage_rollup_time_buckets.duration_ms_max, EXCLUDED.duration_ms_max)
            END,
            account_cost_usd = usage_rollup_time_buckets.account_cost_usd + EXCLUDED.account_cost_usd,
            account_raw_tokens = usage_rollup_time_buckets.account_raw_tokens + EXCLUDED.account_raw_tokens,
            updated_at = now()
        "#))
    .bind(bucket_start)
    .bind(dimension.dimension)
    .bind(&dimension.key)
    .bind(&dimension.label)
    .bind(metrics.requests)
    .bind(metrics.success_requests)
    .bind(metrics.error_requests)
    .bind(metrics.stream_requests)
    .bind(metrics.non_stream_requests)
    .bind(metrics.priced_requests)
    .bind(metrics.unpriced_requests)
    .bind(metrics.local_prompt_cache_requests)
    .bind(metrics.simulated_requests)
    .bind(metrics.upstream_metadata_requests)


    .bind(metrics.total_input_tokens)
    .bind(metrics.billable_input_tokens)
    .bind(metrics.total_output_tokens)
    .bind(metrics.total_cache_read_input_tokens)
    .bind(metrics.total_cache_creation_input_tokens)
    .bind(metrics.local_prompt_cache_input_tokens)
    .bind(metrics.local_prompt_cache_read_input_tokens)
    .bind(metrics.local_prompt_cache_creation_input_tokens)
    .bind(metrics.total_estimated_cost_usd)
    .bind(metrics.total_original_cost_usd)

    .bind(metrics.account_requests)
    .bind(metrics.account_priced_requests)
    .bind(metrics.account_unpriced_requests)
    .bind(metrics.account_cost_floor_applied_requests)
    .bind(metrics.account_raw_cost_usd)
    .bind(metrics.account_shaped_cost_usd)
    .bind(metrics.account_uplifted_cost_usd)
    .bind(metrics.account_profit_usd)
    .bind(metrics.account_reported_cost_usd)
    .bind(metrics.account_billable_cost_usd)
    .bind(metrics.account_cost_floor_delta_usd)
    .bind(metrics.duration_ms_sum)
    .bind(metrics.duration_ms_count)
    .bind(metrics.duration_ms_max)
    .bind(metrics.total_compat_input_tokens)
    .bind(metrics.account_cost_usd)
    .bind(metrics.account_raw_tokens)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub(super) async fn upsert_usage_cache_read_total_target(
    tx: &mut Transaction<'_, Postgres>,
    target: UsageRollupTarget,
    cache_read_input_tokens: i32,
    direction: i64,
) -> anyhow::Result<()> {
    sqlx::query(&target.sql(
        r#"
        INSERT INTO usage_cache_read_totals (cache_read_input_tokens, requests, updated_at)
        VALUES ($1, $2, now())
        ON CONFLICT (cache_read_input_tokens) DO UPDATE
        SET requests = usage_cache_read_totals.requests + EXCLUDED.requests,
            updated_at = now()
        "#,
    ))
    .bind(cache_read_input_tokens)
    .bind(direction)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub(super) async fn upsert_usage_cache_read_time_bucket_target(
    tx: &mut Transaction<'_, Postgres>,
    target: UsageRollupTarget,
    bucket_start: DateTime<Utc>,
    cache_read_input_tokens: i32,
    direction: i64,
) -> anyhow::Result<()> {
    sqlx::query(&target.sql(
        r#"
        INSERT INTO usage_cache_read_rollup_time_buckets (
            bucket_start, cache_read_input_tokens, requests, updated_at
        )
        VALUES ($1, $2, $3, now())
        ON CONFLICT (bucket_start, cache_read_input_tokens) DO UPDATE
        SET requests = usage_cache_read_rollup_time_buckets.requests + EXCLUDED.requests,
            updated_at = now()
        "#,
    ))
    .bind(bucket_start)
    .bind(cache_read_input_tokens)
    .bind(direction)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub(super) async fn upsert_usage_duration_time_bucket_target(
    tx: &mut Transaction<'_, Postgres>,
    target: UsageRollupTarget,
    bucket_start: DateTime<Utc>,
    duration_ms: i32,
    direction: i64,
) -> anyhow::Result<()> {
    sqlx::query(&target.sql(
        r#"
        INSERT INTO usage_duration_rollup_time_buckets (
            bucket_start, duration_ms, requests, updated_at
        )
        VALUES ($1, $2, $3, now())
        ON CONFLICT (bucket_start, duration_ms) DO UPDATE
        SET requests = usage_duration_rollup_time_buckets.requests + EXCLUDED.requests,
            updated_at = now()
        "#,
    ))
    .bind(bucket_start)
    .bind(duration_ms)
    .bind(direction)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub(super) async fn reconcile_usage_rollups_after_negative_delta_target(
    tx: &mut Transaction<'_, Postgres>,
    target: UsageRollupTarget,
    affected_total_dimensions: &[String],
    affected_total_keys: &[String],
    affected_time_buckets: &[DateTime<Utc>],
    affected_time_dimensions: &[String],
    affected_time_keys: &[String],
    affected_cache_reads: &[i32],
    affected_cache_buckets: &[DateTime<Utc>],
    affected_duration_buckets: &[DateTime<Utc>],
) -> anyhow::Result<()> {
    if !affected_total_dimensions.is_empty() {
        sqlx::query(&target.sql(
            r#"
            DELETE FROM usage_rollup_totals AS rollup
            USING unnest($1::text[], $2::text[]) AS affected(dimension, dimension_key)
            WHERE rollup.dimension = affected.dimension
              AND rollup.dimension_key = affected.dimension_key
              AND rollup.requests <= 0
            "#,
        ))
        .bind(affected_total_dimensions)
        .bind(affected_total_keys)
        .execute(&mut **tx)
        .await?;
    }
    if !affected_time_buckets.is_empty() {
        sqlx::query(&target.sql(
            r#"
            DELETE FROM usage_rollup_time_buckets AS rollup
            USING unnest($1::timestamptz[], $2::text[], $3::text[])
                AS affected(bucket_start, dimension, dimension_key)
            WHERE rollup.bucket_start = affected.bucket_start
              AND rollup.dimension = affected.dimension
              AND rollup.dimension_key = affected.dimension_key
              AND rollup.requests <= 0
            "#,
        ))
        .bind(affected_time_buckets)
        .bind(affected_time_dimensions)
        .bind(affected_time_keys)
        .execute(&mut **tx)
        .await?;
    }

    if !affected_cache_reads.is_empty() {
        sqlx::query(&target.sql(
            r#"
            DELETE FROM usage_cache_read_totals
            WHERE cache_read_input_tokens = ANY($1)
              AND requests <= 0
            "#,
        ))
        .bind(affected_cache_reads)
        .execute(&mut **tx)
        .await?;
    }
    if !affected_cache_buckets.is_empty() {
        sqlx::query(&target.sql(
            r#"
            DELETE FROM usage_cache_read_rollup_time_buckets
            WHERE bucket_start = ANY($1)
              AND requests <= 0
            "#,
        ))
        .bind(affected_cache_buckets)
        .execute(&mut **tx)
        .await?;
    }
    if affected_duration_buckets.is_empty() {
        return Ok(());
    }

    sqlx::query(&target.sql(
        r#"
        DELETE FROM usage_duration_rollup_time_buckets
        WHERE bucket_start = ANY($1)
          AND requests <= 0
        "#,
    ))
    .bind(affected_duration_buckets)
    .execute(&mut **tx)
    .await?;
    sqlx::query(&target.sql(
        r#"
        WITH affected AS (
            SELECT unnest($1::timestamptz[]) AS bucket_start
        ), maxima AS (
            SELECT
                affected.bucket_start,
                COALESCE(MAX(duration.duration_ms), 0)::bigint AS duration_ms_max
            FROM affected
            LEFT JOIN usage_duration_rollup_time_buckets AS duration
              ON duration.bucket_start = affected.bucket_start
             AND duration.requests > 0
            GROUP BY affected.bucket_start
        )
        UPDATE usage_rollup_time_buckets AS rollup
        SET duration_ms_max = maxima.duration_ms_max,
            updated_at = now()
        FROM maxima
        WHERE rollup.bucket_start = maxima.bucket_start
          AND rollup.dimension = 'global'
          AND rollup.dimension_key = 'all'
        "#,
    ))
    .bind(affected_duration_buckets)
    .execute(&mut **tx)
    .await?;
    sqlx::query(&target.sql(
        r#"
        UPDATE usage_rollup_totals
        SET duration_ms_max = COALESCE((
                SELECT duration_ms::bigint
                FROM usage_duration_rollup_time_buckets
                WHERE requests > 0
                ORDER BY duration_ms DESC
                LIMIT 1
            ), 0),
            updated_at = now()
        WHERE dimension = 'global'
          AND dimension_key = 'all'
        "#,
    ))
    .execute(&mut **tx)
    .await?;
    Ok(())
}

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
