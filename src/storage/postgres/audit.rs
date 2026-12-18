#[allow(unused_imports)]
use super::*;

impl PostgresStore {
    pub async fn record_admin_audit_log(
        &self,
        actor: &str,
        action: &str,
        object_type: &str,
        object_id: Option<&str>,
        success: bool,
        error_message: Option<&str>,
        mut detail: serde_json::Value,
    ) -> anyhow::Result<()> {
        if matches!(object_type, "account" | "credential")
            && detail.get("platform").is_none()
            && let Some(id) = object_id.and_then(|id| id.parse::<i64>().ok())
        {
            let platform: Option<String> =
                sqlx::query_scalar("SELECT platform FROM accounts WHERE id = $1")
                    .bind(id)
                    .fetch_optional(&self.pool)
                    .await?;
            if let Some(platform) = platform
                && let Some(detail) = detail.as_object_mut()
            {
                detail.insert("platform".to_string(), platform.into());
            }
        }
        let account_event = detail
            .get("accountEvent")
            .and_then(|value| value.as_str())
            .map(str::to_owned);
        let account_source = detail
            .get("accountSource")
            .and_then(|value| value.as_str())
            .map(str::to_owned);
        let platform = detail
            .get("platform")
            .and_then(|value| value.as_str())
            .or_else(|| {
                (matches!(object_type, "account" | "credential") || account_event.is_some())
                    .then_some("claude")
            })
            .map(str::to_owned);
        let target_label = detail
            .get("targetLabel")
            .or_else(|| detail.get("accountLabel"))
            .and_then(|value| value.as_str())
            .map(str::to_owned);
        let credential_label = detail
            .get("credentialLabel")
            .and_then(|value| value.as_str())
            .map(str::to_owned);
        let resource_revision = detail.get("revision").and_then(serde_json::Value::as_i64);
        let config_generation = detail
            .get("configGeneration")
            .and_then(serde_json::Value::as_i64);
        sqlx::query(
            r#"
            INSERT INTO admin_audit_logs (
                actor, action, object_type, object_id, success, error_message, detail,
                account_event, account_source, platform, target_label, credential_label,
                resource_revision, config_generation, structured_version, created_at
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, 1, now())
            "#,
        )
        .bind(actor)
        .bind(action)
        .bind(object_type)
        .bind(object_id)
        .bind(success)
        .bind(error_message)
        .bind(detail)
        .bind(account_event)
        .bind(account_source)
        .bind(platform)
        .bind(target_label)
        .bind(credential_label)
        .bind(resource_revision)
        .bind(config_generation)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Audit page query. Every filter is optional and applied in SQL so paging stays exact.
    pub async fn query_admin_audit_logs_filtered(
        &self,
        page: usize,
        limit: usize,
        filter: &AdminAuditLogFilter,
    ) -> anyhow::Result<AdminAuditLogPage> {
        let page = page.max(1);
        let limit = if limit == 0 { 20 } else { limit.min(1000) };
        let offset = page.saturating_sub(1).saturating_mul(limit);
        let mut builder = QueryBuilder::<Postgres>::new(
            "SELECT id, created_at, actor, action, object_type, object_id, success, error_message, detail, account_event, account_source, platform, target_label, credential_label FROM admin_audit_logs WHERE TRUE",
        );
        push_admin_audit_log_filter(&mut builder, filter);
        builder.push(" ORDER BY created_at DESC, id DESC OFFSET ");
        builder.push_bind(usize_to_i64(offset));
        builder.push(" LIMIT ");
        builder.push_bind(usize_to_i64(limit.saturating_add(1)));
        let rows = builder.build().fetch_all(&self.pool).await?;
        let has_next = rows.len() > limit;
        let records = rows
            .into_iter()
            .take(limit)
            .map(|row| {
                let created_at: DateTime<Utc> = row.try_get("created_at")?;
                let object_type: String = row.try_get("object_type")?;
                let detail: serde_json::Value = row.try_get("detail")?;
                let platform: Option<String> = row.try_get("platform")?;
                let platform = platform.as_deref().and_then(Platform::parse).or_else(|| {
                    (platform.is_none()
                        && (matches!(object_type.as_str(), "account" | "credential")
                            || detail.get("accountEvent").is_some()))
                    .then_some(Platform::Claude)
                });
                Ok(AdminAuditLogRow {
                    platform,
                    id: row.try_get("id")?,
                    created_at: created_at.to_rfc3339(),
                    actor: row.try_get("actor")?,
                    action: row.try_get("action")?,
                    object_type: row.try_get("object_type")?,
                    object_id: row.try_get("object_id")?,
                    success: row.try_get("success")?,
                    error_message: row.try_get("error_message")?,
                    detail: row.try_get("detail")?,
                })
            })
            .collect::<anyhow::Result<Vec<_>>>()?;
        Ok(AdminAuditLogPage {
            page,
            limit,
            has_next,
            records,
        })
    }

    /// Account change counts per event kind since `since`, plus how many distinct accounts.
    /// 账号异动按类型计数：`[since, until)`（`until` 缺省不设上限），可按账号过滤。
    pub async fn summarize_account_events(
        &self,
        since: DateTime<Utc>,
        until: Option<DateTime<Utc>>,
        source: Option<&str>,
        account_id: Option<u64>,
    ) -> anyhow::Result<Vec<AccountEventSummaryRow>> {
        let rows = sqlx::query(
            r#"
            SELECT COALESCE(account_event, detail->>'accountEvent') AS event,
                   COUNT(*) AS events,
                   COUNT(DISTINCT (object_type, object_id)) AS accounts
            FROM admin_audit_logs
            WHERE COALESCE(account_event, detail->>'accountEvent') IS NOT NULL
              AND created_at >= $1
              AND ($3::timestamptz IS NULL OR created_at < $3)
              AND ($2::text IS NULL OR COALESCE(account_source, detail->>'accountSource') = $2)
              AND ($4::text IS NULL OR object_id = $4)
            GROUP BY COALESCE(account_event, detail->>'accountEvent')
            "#,
        )
        .bind(since)
        .bind(source)
        .bind(until)
        .bind(account_id.map(|id| id.to_string()))
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|row| {
                Ok(AccountEventSummaryRow {
                    event: row.try_get("event")?,
                    events: row.try_get::<i64, _>("events")?.max(0) as u64,
                    accounts: row.try_get::<i64, _>("accounts")?.max(0) as u64,
                })
            })
            .collect()
    }

    pub async fn summarize_account_events_for_platform(
        &self,
        platform: Option<Platform>,
        since: DateTime<Utc>,
        until: Option<DateTime<Utc>>,
        source: Option<&str>,
        account_id: Option<u64>,
    ) -> anyhow::Result<Vec<AccountEventSummaryRow>> {
        let Some(platform) = platform else {
            return self
                .summarize_account_events(since, until, source, account_id)
                .await;
        };
        let rows = sqlx::query(
            "SELECT COALESCE(account_event, detail->>'accountEvent') AS event, COUNT(*) AS events, COUNT(DISTINCT (object_type, object_id)) AS accounts FROM admin_audit_logs WHERE COALESCE(account_event, detail->>'accountEvent') IS NOT NULL AND created_at >= $1 AND ($3::timestamptz IS NULL OR created_at < $3) AND ($2::text IS NULL OR COALESCE(account_source, detail->>'accountSource') = $2) AND ($4::text IS NULL OR object_id = $4) AND COALESCE(platform, detail->>'platform', CASE WHEN object_type IN ('account','credential') OR detail ? 'accountEvent' THEN 'claude' END) = $5 GROUP BY COALESCE(account_event, detail->>'accountEvent')"
        ).bind(since).bind(source).bind(until).bind(account_id.map(|id|id.to_string())).bind(platform.as_str())
            .fetch_all(&self.pool).await?;
        rows.into_iter()
            .map(|row| {
                Ok(AccountEventSummaryRow {
                    event: row.try_get("event")?,
                    events: row.try_get::<i64, _>("events")?.max(0) as u64,
                    accounts: row.try_get::<i64, _>("accounts")?.max(0) as u64,
                })
            })
            .collect()
    }

    /// Deletes up to `limit` audit rows older than `retention`, oldest first. Small batches with
    /// short lock and statement timeouts keep it from holding locks the request path needs;
    /// rows another session is touching are skipped and picked up next time.
    pub async fn delete_expired_admin_audit_logs(
        &self,
        retention: std::time::Duration,
        limit: usize,
    ) -> anyhow::Result<u64> {
        let limit = limit.clamp(1, ADMIN_AUDIT_CLEANUP_MAX_BATCH);
        let retention_secs = i64::try_from(retention.as_secs())
            .map_err(|_| anyhow::anyhow!("审计日志保留时长超出 PgSQL 范围"))?;
        let mut tx = self.pool.begin().await?;
        sqlx::query(&format!(
            "SET LOCAL lock_timeout = '{}ms'",
            ADMIN_AUDIT_CLEANUP_LOCK_TIMEOUT_MS
        ))
        .execute(&mut *tx)
        .await?;
        sqlx::query(&format!(
            "SET LOCAL statement_timeout = '{}ms'",
            ADMIN_AUDIT_CLEANUP_STATEMENT_TIMEOUT_MS
        ))
        .execute(&mut *tx)
        .await?;
        let removed = sqlx::query(
            r#"
            WITH expired AS (
                SELECT id
                FROM admin_audit_logs
                WHERE created_at < now() - ($1::bigint * interval '1 second')
                ORDER BY created_at ASC, id ASC
                LIMIT $2
                FOR UPDATE SKIP LOCKED
            )
            DELETE FROM admin_audit_logs logs
            USING expired
            WHERE logs.id = expired.id
            "#,
        )
        .bind(retention_secs)
        .bind(usize_to_i64(limit))
        .execute(&mut *tx)
        .await?
        .rows_affected();
        tx.commit().await?;
        Ok(removed)
    }

    pub async fn backfill_structured_admin_audit_logs(
        &self,
        batch_size: usize,
    ) -> anyhow::Result<u64> {
        let batch_size = batch_size.clamp(1, 1000);
        let mut total = 0_u64;
        loop {
            let updated = sqlx::query(
                r#"
                WITH batch AS (
                    SELECT id
                    FROM admin_audit_logs
                    WHERE structured_version = 0
                    ORDER BY id
                    LIMIT $1
                    FOR UPDATE SKIP LOCKED
                )
                UPDATE admin_audit_logs AS logs
                SET account_event = NULLIF(logs.detail->>'accountEvent', ''),
                    account_source = NULLIF(logs.detail->>'accountSource', ''),
                    platform = COALESCE(
                        NULLIF(logs.detail->>'platform', ''),
                        CASE
                            WHEN logs.object_type IN ('account', 'credential')
                              OR logs.detail ? 'accountEvent'
                            THEN 'claude'
                        END
                    ),
                    target_label = COALESCE(
                        NULLIF(logs.detail->>'targetLabel', ''),
                        NULLIF(logs.detail->>'accountLabel', '')
                    ),
                    credential_label = NULLIF(logs.detail->>'credentialLabel', ''),
                    resource_revision = CASE
                        WHEN logs.detail->>'revision' ~ '^[0-9]+$'
                        THEN (logs.detail->>'revision')::bigint
                    END,
                    config_generation = CASE
                        WHEN logs.detail->>'configGeneration' ~ '^[0-9]+$'
                        THEN (logs.detail->>'configGeneration')::bigint
                    END,
                    structured_version = 1
                FROM batch
                WHERE logs.id = batch.id
                "#,
            )
            .bind(usize_to_i64(batch_size))
            .execute(&self.pool)
            .await?
            .rows_affected();
            total = total.saturating_add(updated);
            if updated == 0 {
                break;
            }
        }
        let pending: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM admin_audit_logs WHERE structured_version = 0)",
        )
        .fetch_one(&self.pool)
        .await?;
        if pending {
            anyhow::bail!("部分审计记录仍被并发事务锁定，请再次运行结构化回填维护任务");
        }
        Ok(total)
    }

    /// Usage of one request API key from the usage rollups, in the units key limits use.
    /// `since = None` reads the lifetime totals. Rollups are written shortly after each request,
    /// so the most recent seconds may be missing.
    pub async fn request_key_usage_since(
        &self,
        key_id: &str,
        since: Option<DateTime<Utc>>,
    ) -> anyhow::Result<RequestKeyUsageTotals> {
        let row = match since {
            Some(since) => sqlx::query(
                r#"
                SELECT COALESCE(SUM(total_estimated_cost_usd), 0)::float8 AS cost_usd,
                       COALESCE(SUM(account_cost_usd), 0)::float8 AS credits,
                       COALESCE(SUM(billable_input_tokens + total_cache_read_input_tokens + total_output_tokens), 0)::float8 AS tokens
                FROM usage_rollup_time_buckets
                WHERE dimension = 'request_api_key' AND dimension_key = $1 AND bucket_start >= $2
                "#,
            )
            .bind(key_id)
            .bind(since)
            .fetch_one(&self.pool)
            .await?,
            None => sqlx::query(
                r#"
                SELECT COALESCE(SUM(total_estimated_cost_usd), 0)::float8 AS cost_usd,
                       COALESCE(SUM(account_cost_usd), 0)::float8 AS credits,
                       COALESCE(SUM(billable_input_tokens + total_cache_read_input_tokens + total_output_tokens), 0)::float8 AS tokens
                FROM usage_rollup_totals
                WHERE dimension = 'request_api_key' AND dimension_key = $1
                "#,
            )
            .bind(key_id)
            .fetch_one(&self.pool)
            .await?,
        };
        Ok(RequestKeyUsageTotals {
            cost_usd: row.try_get("cost_usd")?,
            credits: row.try_get("credits")?,
            tokens: row.try_get("tokens")?,
        })
    }

    /// 每个请求密钥在 `since` 之后被准入拒绝的次数（限额、并发等），来自
    /// `request_api_key_rejection` 维度的小时桶。返回 `key_id -> 次数`。
    pub async fn request_key_rejections_since(
        &self,
        since: DateTime<Utc>,
    ) -> anyhow::Result<HashMap<String, u64>> {
        let rows = sqlx::query(
            r#"
            SELECT dimension_key, COALESCE(SUM(error_requests), 0)::bigint AS rejected
            FROM usage_rollup_time_buckets
            WHERE dimension = $1 AND bucket_start >= $2
            GROUP BY dimension_key
            "#,
        )
        .bind(USAGE_ROLLUP_REQUEST_KEY_REJECTION_DIMENSION)
        .bind(usage_rollup_bucket_start(since))
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|row| {
                let key: String = row.try_get("dimension_key")?;
                let rejected: i64 = row.try_get("rejected")?;
                Ok((key, rejected.max(0) as u64))
            })
            .collect()
    }

    /// 写一条账号质量采样快照（EWMA 当前值）。调用方按账号每 60 秒节流一次。
    pub async fn record_account_quality_sample(
        &self,
        sample: &AccountQualitySampleRow,
    ) -> anyhow::Result<()> {
        sqlx::query(
            r#"
            INSERT INTO account_quality_samples (
                account_id, sampled_at, recent_error_rate, ttft_ewma_ms, latency_ewma_ms, sample_count
            )
            VALUES ($1, $2, $3, $4, $5, $6)
            ON CONFLICT (account_id, sampled_at) DO UPDATE SET
                recent_error_rate = EXCLUDED.recent_error_rate,
                ttft_ewma_ms = EXCLUDED.ttft_ewma_ms,
                latency_ewma_ms = EXCLUDED.latency_ewma_ms,
                sample_count = EXCLUDED.sample_count
            "#,
        )
        .bind(u64_to_i64(sample.account_id))
        .bind(sample.sampled_at)
        .bind(sample.recent_error_rate)
        .bind(sample.ttft_ewma_ms)
        .bind(sample.latency_ewma_ms)
        .bind(u64_to_i64(sample.sample_count))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// 一个账号最近 `since` 之后的质量采样点，按时间升序。
    /// 质量分历史：`[since, until)` 内按 `bucket_secs` 秒分桶取平均（多实例、每分钟一行的
    /// 原始点在长窗口里会有上万个），按时间升序。桶起点作为点的时间。
    pub async fn account_quality_history(
        &self,
        account_id: u64,
        since: DateTime<Utc>,
        until: DateTime<Utc>,
        bucket_secs: u32,
    ) -> anyhow::Result<Vec<AccountQualitySampleRow>> {
        let rows = sqlx::query(
            r#"
            SELECT
                account_id,
                to_timestamp(floor(extract(epoch FROM sampled_at) / $4) * $4) AS bucket_at,
                AVG(recent_error_rate)::double precision AS recent_error_rate,
                AVG(ttft_ewma_ms)::double precision AS ttft_ewma_ms,
                AVG(latency_ewma_ms)::double precision AS latency_ewma_ms,
                MAX(sample_count)::bigint AS sample_count
            FROM account_quality_samples
            WHERE account_id = $1 AND sampled_at >= $2 AND sampled_at < $3
            GROUP BY account_id, bucket_at
            ORDER BY bucket_at ASC
            LIMIT 5000
            "#,
        )
        .bind(u64_to_i64(account_id))
        .bind(since)
        .bind(until)
        .bind(f64::from(bucket_secs.max(1)))
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|row| {
                Ok(AccountQualitySampleRow {
                    account_id: row_i64_to_u64(&row, "account_id")?,
                    sampled_at: row.try_get("bucket_at")?,
                    recent_error_rate: row.try_get("recent_error_rate")?,
                    ttft_ewma_ms: row.try_get("ttft_ewma_ms")?,
                    latency_ewma_ms: row.try_get("latency_ewma_ms")?,
                    sample_count: row_i64_to_u64(&row, "sample_count")?,
                })
            })
            .collect()
    }

    /// 删除早于 `retention` 的质量采样点，最多 `limit` 行；返回删除行数。
    pub async fn delete_expired_account_quality_samples(
        &self,
        retention: std::time::Duration,
        limit: usize,
    ) -> anyhow::Result<u64> {
        let retention_secs = i64::try_from(retention.as_secs())
            .map_err(|_| anyhow::anyhow!("质量采样保留时长超出 PgSQL 范围"))?;
        let cutoff = Utc::now() - ChronoDuration::seconds(retention_secs);
        let result = sqlx::query(
            r#"
            DELETE FROM account_quality_samples
            WHERE (account_id, sampled_at) IN (
                SELECT account_id, sampled_at
                FROM account_quality_samples
                WHERE sampled_at < $1
                ORDER BY sampled_at ASC
                LIMIT $2
            )
            "#,
        )
        .bind(cutoff)
        .bind(usize_to_i64(limit.clamp(1, 10_000)))
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected())
    }
}

/// 一条账号质量采样快照：Redis 里的 EWMA 在某一时刻的值。
#[derive(Debug, Clone, PartialEq)]
pub struct AccountQualitySampleRow {
    pub account_id: u64,
    pub sampled_at: DateTime<Utc>,
    pub recent_error_rate: f64,
    pub ttft_ewma_ms: Option<f64>,
    pub latency_ewma_ms: Option<f64>,
    pub sample_count: u64,
}

/// A request API key's usage in limit units, read from the usage rollups.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct RequestKeyUsageTotals {
    pub cost_usd: f64,
    pub credits: f64,
    pub tokens: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AdminAuditLogRow {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub platform: Option<Platform>,
    pub id: i64,
    pub created_at: String,
    pub actor: String,
    pub action: String,
    pub object_type: String,
    pub object_id: Option<String>,
    pub success: bool,
    pub error_message: Option<String>,
    pub detail: serde_json::Value,
}

/// Optional filters for the audit page. Empty strings are treated as absent.
#[derive(Debug, Clone, Default)]
pub struct AdminAuditLogFilter {
    pub platform: Option<Platform>,
    /// Only account change events (`detail.accountEvent` present).
    pub account_events_only: bool,
    /// One of the account event kinds, e.g. `quota_exhausted`.
    pub account_event: Option<String>,
    /// `local` or `external`.
    pub account_source: Option<String>,
    /// `credential` / `account` / ...
    pub object_type: Option<String>,
    /// Exact object id.
    pub object_id: Option<String>,
    /// Substring of the account label (email, pool name, ...), case-insensitive.
    pub account_query: Option<String>,
    pub action: Option<String>,
    /// Only these actions (the console maps its categories to action lists).
    pub actions: Option<Vec<String>>,
    /// `admin-api`, `system-scheduler`, ...
    pub actor: Option<String>,
    pub success: Option<bool>,
    pub since: Option<DateTime<Utc>>,
    pub until: Option<DateTime<Utc>>,
    /// Free text: case-insensitive substring of action, actor, object type, object id,
    /// error message or the account label inside `detail`. Runs server side so it covers
    /// every page, not just the one already loaded.
    pub text_query: Option<String>,
}

pub(super) fn push_admin_audit_log_filter(
    builder: &mut QueryBuilder<'_, Postgres>,
    filter: &AdminAuditLogFilter,
) {
    pub(super) fn present(value: &Option<String>) -> Option<String> {
        value
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    }
    if let Some(platform) = filter.platform {
        builder.push(" AND COALESCE(platform, detail->>'platform', CASE WHEN object_type IN ('account', 'credential') OR detail ? 'accountEvent' THEN 'claude' END) = ").push_bind(platform.as_str());
    }
    if filter.account_events_only {
        builder.push(" AND COALESCE(account_event, detail->>'accountEvent') IS NOT NULL");
    }
    if let Some(event) = present(&filter.account_event) {
        builder
            .push(" AND COALESCE(account_event, detail->>'accountEvent') = ")
            .push_bind(event);
    }
    if let Some(source) = present(&filter.account_source) {
        builder
            .push(" AND COALESCE(account_source, detail->>'accountSource') = ")
            .push_bind(source);
    }
    if let Some(object_type) = present(&filter.object_type) {
        builder.push(" AND object_type = ").push_bind(object_type);
    }
    if let Some(object_id) = present(&filter.object_id) {
        builder.push(" AND object_id = ").push_bind(object_id);
    }
    if let Some(query) = present(&filter.account_query) {
        let pattern = format!("%{}%", escape_like_pattern(&query));
        builder
            .push(" AND (COALESCE(target_label, detail->>'accountLabel', credential_label, detail->>'credentialLabel', '') ILIKE ")
            .push_bind(pattern.clone())
            .push(" ESCAPE '\\' OR object_id = ")
            .push_bind(query.trim_start_matches('#').to_string())
            .push(")");
    }
    if let Some(action) = present(&filter.action) {
        builder.push(" AND action = ").push_bind(action);
    }
    if let Some(actions) = filter
        .actions
        .as_ref()
        .map(|values| {
            values
                .iter()
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty())
                .collect::<Vec<_>>()
        })
        .filter(|values| !values.is_empty())
    {
        builder
            .push(" AND action = ANY(")
            .push_bind(actions)
            .push(")");
    }
    if let Some(text) = present(&filter.text_query) {
        let pattern = format!("%{}%", escape_like_pattern(&text));
        builder
            .push(" AND (action ILIKE ")
            .push_bind(pattern.clone())
            .push(" ESCAPE '\\' OR actor ILIKE ")
            .push_bind(pattern.clone())
            .push(" ESCAPE '\\' OR object_type ILIKE ")
            .push_bind(pattern.clone())
            .push(" ESCAPE '\\' OR COALESCE(object_id, '') ILIKE ")
            .push_bind(pattern.clone())
            .push(" ESCAPE '\\' OR COALESCE(error_message, '') ILIKE ")
            .push_bind(pattern.clone())
            .push(" ESCAPE '\\' OR COALESCE(target_label, detail->>'accountLabel', credential_label, detail->>'credentialLabel', '') ILIKE ")
            .push_bind(pattern)
            .push(" ESCAPE '\\')");
    }
    if let Some(actor) = present(&filter.actor) {
        builder.push(" AND actor = ").push_bind(actor);
    }
    if let Some(success) = filter.success {
        builder.push(" AND success = ").push_bind(success);
    }
    if let Some(since) = filter.since {
        builder.push(" AND created_at >= ").push_bind(since);
    }
    if let Some(until) = filter.until {
        builder.push(" AND created_at < ").push_bind(until);
    }
}

pub(super) fn escape_like_pattern(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for ch in value.chars() {
        if matches!(ch, '%' | '_' | '\\') {
            escaped.push('\\');
        }
        escaped.push(ch);
    }
    escaped
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountEventSummaryRow {
    pub event: String,
    pub events: u64,
    pub accounts: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountEventSummaryResponse {
    pub hours: u32,
    pub since: String,
    /// 窗口终点。
    pub until: String,
    pub account_source: Option<String>,
    pub items: Vec<AccountEventSummaryRow>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AdminAuditLogPage {
    pub page: usize,
    pub limit: usize,
    pub has_next: bool,
    pub records: Vec<AdminAuditLogRow>,
}
