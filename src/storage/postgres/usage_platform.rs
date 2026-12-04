use super::*;

pub(super) const USAGE_PLATFORM_TABLES: [&str; 5] = [
    "usage_rollup_totals",
    "usage_rollup_time_buckets",
    "usage_cache_read_totals",
    "usage_cache_read_rollup_time_buckets",
    "usage_duration_rollup_time_buckets",
];

#[derive(Debug, Clone, Copy, Default)]
pub(super) enum UsageRollupTarget {
    #[default]
    Global,
    Platform(Platform),
}

impl UsageRollupTarget {
    pub(super) fn table(self, name: &str) -> String {
        match self {
            Self::Global => name.to_owned(),
            Self::Platform(platform) => format!("{name}_p_{}", platform.as_str()),
        }
    }

    pub(super) fn sql(self, sql: &str) -> String {
        if matches!(self, Self::Global) {
            return sql.to_owned();
        }
        let mut result = sql.to_owned();
        for name in USAGE_PLATFORM_TABLES {
            result = replace_sql_identifier(&result, name, &self.table(name));
        }
        result
    }
}

pub(super) fn replace_sql_identifier(sql: &str, identifier: &str, replacement: &str) -> String {
    let mut output = String::with_capacity(sql.len());
    let mut cursor = 0;
    while let Some(offset) = sql[cursor..].find(identifier) {
        let start = cursor + offset;
        let end = start + identifier.len();
        let is_identifier_byte =
            |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'$');
        let left_boundary = start == 0 || !is_identifier_byte(sql.as_bytes()[start - 1]);
        let right_boundary = end == sql.len() || !is_identifier_byte(sql.as_bytes()[end]);
        output.push_str(&sql[cursor..start]);
        if left_boundary && right_boundary {
            output.push_str(replacement);
        } else {
            output.push_str(identifier);
        }
        cursor = end;
    }
    output.push_str(&sql[cursor..]);
    output
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UsagePlatformCoverage {
    pub platform: Platform,
    pub generation: i64,
    pub totals_exact: bool,
    pub exact_from: DateTime<Utc>,
    pub detail_available_from: DateTime<Utc>,
    pub r6_source_exact: bool,
    pub source: String,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlatformStatisticsHistoryIncomplete {
    pub code: &'static str,
    pub platform: Platform,
    pub available_from: Option<DateTime<Utc>>,
    pub sample_scope: &'static str,
}

impl std::fmt::Display for PlatformStatisticsHistoryIncomplete {
    fn fmt(&self, output: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            output,
            "{}",
            serde_json::to_string(self).map_err(|_| std::fmt::Error)?
        )
    }
}
impl std::error::Error for PlatformStatisticsHistoryIncomplete {}

impl PostgresUsageStore {
    pub(super) fn for_platform(&self, platform: Platform) -> Self {
        Self {
            store: self.store.clone(),
            platform: Some(platform),
            read_snapshot: self.read_snapshot.clone(),
            snapshot_coverage: Arc::new(tokio::sync::OnceCell::new()),
            snapshot_gate: self.snapshot_gate.clone(),
            coverage_checks: Arc::new(parking_lot::Mutex::new(Vec::new())),
        }
    }

    pub(super) fn scoped_sql(&self, sql: &str) -> String {
        let Some(platform) = self.platform else {
            return sql.to_owned();
        };
        let mut result = UsageRollupTarget::Platform(platform).sql(sql);
        result = replace_sql_identifier(
            &result,
            "usage_records",
            &format!("usage_records_p_{}", platform.as_str()),
        );
        result
    }

    pub async fn platform_coverage(
        &self,
        platform: Platform,
    ) -> anyhow::Result<UsagePlatformCoverage> {
        if let Some(snapshot) = self.read_snapshot.as_deref() {
            let (cached_snapshot, cached_platform, coverage) = self
                .snapshot_coverage
                .get_or_try_init(|| async {
                    let coverage = self.read_platform_coverage_uncached(platform).await?;
                    Ok::<_, anyhow::Error>((snapshot.to_owned(), platform, coverage))
                })
                .await?;
            if cached_snapshot == snapshot && *cached_platform == platform {
                return Ok(coverage.clone());
            }
        }
        self.read_platform_coverage_uncached(platform).await
    }

    async fn read_platform_coverage_uncached(
        &self,
        platform: Platform,
    ) -> anyhow::Result<UsagePlatformCoverage> {
        let mut tx = self.store.pool().begin().await?;
        if let Some(snapshot) = &self.read_snapshot {
            sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
                .execute(&mut *tx)
                .await?;
            if !snapshot
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() || byte == b'-')
            {
                anyhow::bail!("invalid exported PostgreSQL snapshot")
            }
            sqlx::query(&format!("SET TRANSACTION SNAPSHOT '{snapshot}'"))
                .execute(&mut *tx)
                .await?;
        }
        let coverage = read_platform_coverage(&mut tx, platform).await?;
        tx.commit().await?;
        Ok(coverage)
    }

    pub(super) async fn validate_scoped_coverage(
        &self,
        from: Option<DateTime<Utc>>,
        detail: bool,
    ) -> anyhow::Result<()> {
        let Some(platform) = self.platform else {
            return Ok(());
        };
        {
            let mut checks = self.coverage_checks.lock();
            if !checks.contains(&(from, detail)) {
                checks.push((from, detail));
            }
        }
        let coverage = self.platform_coverage(platform).await?;
        ensure_platform_coverage(&coverage, from, detail)?;
        Ok(())
    }

    pub(super) async fn validate_scoped_windows_coverage(
        &self,
        specs: &[UsageDashboardWindowSpec],
    ) -> anyhow::Result<()> {
        for spec in specs {
            self.validate_scoped_coverage(Some(spec.from), false)
                .await?;
            let from_hour = usage_rollup_bucket_start(spec.from);
            let to_hour = usage_rollup_bucket_start(spec.to);
            if spec.from != from_hour {
                self.validate_scoped_coverage(Some(spec.from), true).await?;
            }
            if spec.to != to_hour {
                self.validate_scoped_coverage(Some(spec.from.max(to_hour)), true)
                    .await?;
            }
        }
        Ok(())
    }

    pub async fn validate_platform_summary_cleanup(
        &self,
        platform: Platform,
    ) -> anyhow::Result<()> {
        let mut tx = self.store.pool().begin().await?;
        validate_summary_cleanup_in_tx(&mut tx, platform).await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn reset_usage_rollups_for_platform(&self, platform: Platform) -> anyhow::Result<()> {
        let mut tx = self.store.pool().begin().await?;
        configure_usage_cleanup_transaction(&mut tx).await?;
        acquire_usage_cleanup_commit_guard(&mut tx).await?;
        validate_summary_cleanup_in_tx(&mut tx, platform).await?;
        rebuild_platform_rollups_in_tx(&mut tx, Some(platform)).await?;
        merge_platform_rollups_in_tx(&mut tx).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Explicit maintenance entry; `proof` identifies the reviewed pre-Gemini audit artifact.
    pub async fn initialize_platform_rollups_from_claude_baseline(
        &self,
        proof: &str,
    ) -> anyhow::Result<()> {
        if proof.trim().is_empty() {
            anyhow::bail!("reviewed Claude-only baseline proof is required")
        }
        let mut tx = self.store.pool().begin().await?;
        configure_usage_cleanup_transaction(&mut tx).await?;
        acquire_usage_cleanup_commit_guard(&mut tx).await?;
        let has_gemini: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM usage_records WHERE platform='gemini') OR EXISTS(SELECT 1 FROM usage_rollup_totals WHERE dimension='platform' AND dimension_key='gemini' AND requests>0)")
            .fetch_one(&mut *tx).await?;
        if has_gemini {
            anyhow::bail!("Claude-only baseline conflicts with existing Gemini contributions")
        }
        for name in USAGE_PLATFORM_TABLES {
            for platform in Platform::ALL {
                sqlx::query(&format!(
                    "DELETE FROM {}",
                    UsageRollupTarget::Platform(platform).table(name)
                ))
                .execute(&mut *tx)
                .await?;
            }
            sqlx::query(&format!(
                "INSERT INTO {} SELECT * FROM {name}",
                UsageRollupTarget::Platform(Platform::Claude).table(name)
            ))
            .execute(&mut *tx)
            .await?;
        }
        sqlx::query("UPDATE usage_records SET platform_rollup_generation=1 WHERE rollup_active")
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE usage_platform_coverage SET generation=generation+1, totals_exact=TRUE, r6_source_exact=TRUE, exact_from=LEAST(exact_from,now()), source='reviewed_claude_only_baseline', proof=$1, updated_at=now()")
            .bind(proof).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }
}

async fn read_platform_coverage(
    tx: &mut Transaction<'_, Postgres>,
    platform: Platform,
) -> anyhow::Result<UsagePlatformCoverage> {
    let row = sqlx::query("SELECT generation, totals_exact, exact_from, detail_available_from, r6_source_exact, source FROM usage_platform_coverage WHERE platform=$1")
        .bind(platform.as_str()).fetch_one(&mut **tx).await?;
    Ok(UsagePlatformCoverage {
        platform,
        generation: row.try_get("generation")?,
        totals_exact: row.try_get("totals_exact")?,
        exact_from: row.try_get("exact_from")?,
        detail_available_from: row.try_get("detail_available_from")?,
        r6_source_exact: row.try_get("r6_source_exact")?,
        source: row.try_get("source")?,
    })
}

pub(super) async fn validate_summary_cleanup_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    target: Platform,
) -> anyhow::Result<()> {
    for platform in Platform::ALL {
        let coverage = read_platform_coverage(tx, platform).await?;
        if !coverage.totals_exact || !coverage.r6_source_exact {
            return Err(PlatformStatisticsHistoryIncomplete {
                code: "platform_statistics_history_incomplete",
                platform: target,
                available_from: Some(coverage.exact_from),
                sample_scope: "platform_rollup",
            }
            .into());
        }
    }
    Ok(())
}

pub(super) async fn rebuild_platform_rollups_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    only: Option<Platform>,
) -> anyhow::Result<()> {
    for platform in Platform::ALL
        .into_iter()
        .filter(|platform| only.is_none_or(|only| *platform == only))
    {
        let target = UsageRollupTarget::Platform(platform);
        for name in USAGE_PLATFORM_TABLES {
            sqlx::query(&format!("DELETE FROM {}", target.table(name)))
                .execute(&mut **tx)
                .await?;
        }
        let mut last_id: Option<String> = None;
        loop {
            let rows=sqlx::query("SELECT id, platform, data FROM usage_records WHERE platform=$1 AND deleted_at IS NULL AND rollup_active AND ($2::text IS NULL OR id>$2) ORDER BY id LIMIT 500")
                .bind(platform.as_str()).bind(last_id.as_deref()).fetch_all(&mut **tx).await?;
            if rows.is_empty() {
                break;
            }
            let mut delta = UsageRollupBatchDelta::default();
            for row in rows {
                last_id = Some(row.try_get("id")?);
                let value: serde_json::Value = row.try_get("data")?;
                let include_platform = value.get("platform").is_some();
                let mut record: UsageRecord = serde_json::from_value(value)?;
                record.platform = platform;
                apply_usage_record_legacy_cost_compatibility(&mut record);
                delta.add_record_with_platform(&record, 1, include_platform);
            }
            delta.apply_target(tx, target).await?;
        }
        prune_replayed_conversations_in_tx(tx, target).await?;
        sqlx::query("UPDATE usage_records SET platform_rollup_generation=1 WHERE platform=$1 AND deleted_at IS NULL AND rollup_active")
            .bind(platform.as_str()).execute(&mut **tx).await?;
        sqlx::query("UPDATE usage_records SET platform_rollup_generation=0, rollup_active=FALSE WHERE platform=$1 AND (deleted_at IS NOT NULL OR NOT rollup_active)")
            .bind(platform.as_str()).execute(&mut **tx).await?;
        sqlx::query("UPDATE usage_platform_coverage SET generation=generation+1, totals_exact=TRUE, r6_source_exact=TRUE, source='explicit_summary_reset', updated_at=now() WHERE platform=$1")
            .bind(platform.as_str()).execute(&mut **tx).await?;
    }
    Ok(())
}

pub(super) async fn merge_platform_rollups_in_tx(
    tx: &mut Transaction<'_, Postgres>,
) -> anyhow::Result<()> {
    for name in USAGE_PLATFORM_TABLES {
        let columns:Vec<String>=sqlx::query_scalar("SELECT column_name FROM information_schema.columns WHERE table_schema=current_schema() AND table_name=$1 ORDER BY ordinal_position")
            .bind(name).fetch_all(&mut **tx).await?;
        let keys: Vec<&str> = match name {
            "usage_rollup_totals" => vec!["dimension", "dimension_key"],
            "usage_rollup_time_buckets" => vec!["bucket_start", "dimension", "dimension_key"],
            "usage_cache_read_totals" => vec!["cache_read_input_tokens"],
            "usage_cache_read_rollup_time_buckets" => {
                vec!["bucket_start", "cache_read_input_tokens"]
            }
            _ => vec!["bucket_start", "duration_ms"],
        };
        let select=columns.iter().map(|column| {
            if keys.contains(&column.as_str()) { column.clone() }
            else if column=="dimension_label" { "(array_agg(dimension_label ORDER BY updated_at DESC) FILTER(WHERE dimension_label IS NOT NULL))[1]".into() }
            else if column=="updated_at" { "now()".into() }
            else if column=="duration_ms_max" { format!("MAX({column})") }
            else { format!("SUM({column})") }
        }).collect::<Vec<_>>().join(",");
        let claude = UsageRollupTarget::Platform(Platform::Claude).table(name);
        let gemini = UsageRollupTarget::Platform(Platform::Gemini).table(name);
        sqlx::query(&format!("DELETE FROM {name}"))
            .execute(&mut **tx)
            .await?;
        sqlx::query(&format!("INSERT INTO {name} ({}) SELECT {select} FROM (SELECT * FROM {claude} UNION ALL SELECT * FROM {gemini}) AS partitions GROUP BY {}",columns.join(","),keys.join(",")))
            .execute(&mut **tx).await?;
    }
    Ok(())
}

impl PostgresUsageStore {
    pub async fn platform_statistics(
        &self,
        platform: Platform,
        query: crate::usage::UsageStatisticsQuery,
    ) -> anyhow::Result<serde_json::Value> {
        use crate::usage::UsageStatisticsQuery as Q;
        let _snapshot_permit = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            self.snapshot_gate.acquire(),
        )
        .await
        .map_err(|_| anyhow::anyhow!("platform statistics snapshot is busy"))?
        .map_err(|_| anyhow::anyhow!("platform statistics snapshot gate is closed"))?;
        let search_path: String = sqlx::query_scalar("SHOW search_path")
            .fetch_one(self.store.pool())
            .await?;
        let options = self.store.pool().connect_options();
        let mut snapshot_connection = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            PgConnection::connect_with(options.as_ref()),
        )
        .await
        .map_err(|_| anyhow::anyhow!("platform statistics snapshot connection timed out"))??;
        sqlx::query("SELECT set_config('search_path',$1,false)")
            .bind(search_path)
            .execute(&mut snapshot_connection)
            .await?;
        sqlx::query(&format!(
            "SET idle_in_transaction_session_timeout = {}",
            USAGE_DASHBOARD_STATEMENT_TIMEOUT_MS * 2
        ))
        .execute(&mut snapshot_connection)
        .await?;
        let mut authority_snapshot = snapshot_connection.begin().await?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
            .execute(&mut *authority_snapshot)
            .await?;
        let snapshot: String = sqlx::query_scalar("SELECT pg_export_snapshot()")
            .fetch_one(&mut *authority_snapshot)
            .await?;
        let mut scoped = self.for_platform(platform);
        scoped.read_snapshot = Some(snapshot);
        let mut result = match query {
            Q::Summary {
                high_cache_threshold,
            } => serde_json::to_value(scoped.summary(high_cache_threshold).await?)?,
            Q::Dashboard {
                timezone,
                high_cache_threshold,
            } => serde_json::to_value(
                scoped
                    .dashboard(timezone.as_deref(), high_cache_threshold)
                    .await?,
            )?,
            Q::Windows {
                timezone,
                high_cache_threshold,
            } => {
                let (generated_at, timezone, windows) = scoped
                    .dashboard_windows_only(timezone.as_deref(), high_cache_threshold)
                    .await?;
                serde_json::json!({"generatedAt":generated_at,"timezone":timezone,"windows":windows})
            }
            Q::Series { timezone } => {
                let (generated_at, timezone, series) =
                    scoped.dashboard_series_only(timezone.as_deref()).await?;
                serde_json::json!({"generatedAt":generated_at,"timezone":timezone,"series":series})
            }
            Q::Top {
                timezone,
                window_key,
            } => {
                let (generated_at, top) = if let Some(window) =
                    window_key.as_deref().filter(|value| *value != "lifetime")
                {
                    scoped
                        .dashboard_top_for_window(timezone.as_deref(), window)
                        .await?
                } else {
                    scoped.dashboard_top_only().await?
                };
                serde_json::json!({"generatedAt":generated_at,"top":top})
            }
            Q::Breakdown {
                timezone,
                window_key,
            } => {
                let (generated_at, timezone, window_key, status_breakdown, usage_source_breakdown) =
                    scoped
                        .dashboard_breakdown_only(timezone.as_deref(), &window_key)
                        .await?;
                serde_json::json!({"generatedAt":generated_at,"timezone":timezone,"windowKey":window_key,"statusBreakdown":status_breakdown,"usageSourceBreakdown":usage_source_breakdown})
            }
            Q::AccountBilling {
                timezone,
                window_key,
            } => {
                let (generated_at, timezone, window_key, account_billing_by_pool) = scoped
                    .dashboard_account_billing_only(timezone.as_deref(), &window_key)
                    .await?;
                serde_json::json!({"generatedAt":generated_at,"timezone":timezone,"windowKey":window_key,"accountBillingByPool":account_billing_by_pool})
            }
            Q::Overview { spec } => serde_json::to_value(scoped.dashboard_overview(&spec).await?)?,
            Q::AccountLatency { spec, account_id } => {
                let mut result =
                    serde_json::to_value(scoped.account_latency(&spec, account_id).await?)?;
                result["sampleScope"] = serde_json::json!("retained_detail");
                result["detailAvailableFrom"] = serde_json::to_value(
                    scoped
                        .platform_coverage(platform)
                        .await?
                        .detail_available_from,
                )?;
                result
            }
            Q::RouteLatency { spec } => {
                let mut result = serde_json::to_value(scoped.route_latency(&spec).await?)?;
                result["sampleScope"] = serde_json::json!("retained_detail");
                result["detailAvailableFrom"] = serde_json::to_value(
                    scoped
                        .platform_coverage(platform)
                        .await?
                        .detail_available_from,
                )?;
                result
            }
            Q::AccountRisk { query, costs } => {
                let mut result =
                    serde_json::to_value(scoped.account_usage_risk(query, costs).await?)?;
                result["sampleScope"] = serde_json::json!("retained_detail");
                result["detailAvailableFrom"] = serde_json::to_value(
                    scoped
                        .platform_coverage(platform)
                        .await?
                        .detail_available_from,
                )?;
                result
            }
        };
        result["platform"] = serde_json::to_value(platform)?;
        result["coverage"] = serde_json::to_value(scoped.platform_coverage(platform).await?)?;
        authority_snapshot.commit().await?;
        snapshot_connection.close().await?;
        Ok(result)
    }
}

impl PostgresUsageStore {
    pub async fn initialize_platform_rollups_from_retained_history(&self) -> anyhow::Result<()> {
        let mut tx = self.store.pool().begin().await?;
        configure_usage_cleanup_transaction(&mut tx).await?;
        acquire_usage_cleanup_commit_guard(&mut tx).await?;
        for platform in Platform::ALL {
            for name in USAGE_PLATFORM_TABLES {
                sqlx::query(&format!(
                    "DELETE FROM {}",
                    UsageRollupTarget::Platform(platform).table(name)
                ))
                .execute(&mut *tx)
                .await?;
            }
        }
        let mut last_id: Option<String> = None;
        loop {
            let rows=sqlx::query("SELECT id,platform,data FROM usage_records WHERE rollup_active AND ($1::text IS NULL OR id>$1) ORDER BY id LIMIT 500")
                .bind(last_id.as_deref()).fetch_all(&mut *tx).await?;
            if rows.is_empty() {
                break;
            }
            let mut deltas = std::collections::BTreeMap::<Platform, UsageRollupBatchDelta>::new();
            for row in rows {
                last_id = Some(row.try_get("id")?);
                let value: serde_json::Value = row.try_get("data")?;
                let include_platform = value.get("platform").is_some();
                let mut record: UsageRecord = serde_json::from_value(value)?;
                record.platform =
                    serde_json::from_value(row.try_get::<String, _>("platform")?.into())?;
                apply_usage_record_legacy_cost_compatibility(&mut record);
                deltas
                    .entry(record.platform)
                    .or_default()
                    .add_record_with_platform(&record, 1, include_platform);
            }
            for (platform, delta) in deltas {
                delta
                    .apply_target(&mut tx, UsageRollupTarget::Platform(platform))
                    .await?;
            }
        }
        for platform in Platform::ALL {
            prune_replayed_conversations_in_tx(&mut tx, UsageRollupTarget::Platform(platform))
                .await?;
        }
        reconcile_platform_authorities_in_tx(&mut tx).await?;
        sqlx::query("UPDATE usage_records SET platform_rollup_generation=1 WHERE rollup_active")
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE usage_platform_coverage SET totals_exact=TRUE,r6_source_exact=TRUE,exact_from=LEAST(exact_from,now()),generation=generation+1,source='retained_history_reconciled',proof='all five authorities reconciled per key, bucket and metric',updated_at=now()")
            .execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }
}

async fn prune_replayed_conversations_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    target: UsageRollupTarget,
) -> anyhow::Result<()> {
    sqlx::query(&format!(
        "DELETE FROM {} AS replayed WHERE replayed.dimension='conversation' AND NOT EXISTS (SELECT 1 FROM usage_rollup_totals legacy WHERE legacy.dimension='conversation' AND legacy.dimension_key=replayed.dimension_key)",
        target.table("usage_rollup_totals")
    ))
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn reconcile_platform_authorities_in_tx(
    tx: &mut Transaction<'_, Postgres>,
) -> anyhow::Result<()> {
    for name in USAGE_PLATFORM_TABLES {
        let columns:Vec<String>=sqlx::query_scalar("SELECT column_name FROM information_schema.columns WHERE table_schema=current_schema() AND table_name=$1 ORDER BY ordinal_position")
            .bind(name).fetch_all(&mut **tx).await?;
        let keys: Vec<&str> = match name {
            "usage_rollup_totals" => vec!["dimension", "dimension_key"],
            "usage_rollup_time_buckets" => vec!["bucket_start", "dimension", "dimension_key"],
            "usage_cache_read_totals" => vec!["cache_read_input_tokens"],
            "usage_cache_read_rollup_time_buckets" => {
                vec!["bucket_start", "cache_read_input_tokens"]
            }
            _ => vec!["bucket_start", "duration_ms"],
        };
        let metrics = columns
            .iter()
            .filter(|column| {
                !keys.contains(&column.as_str())
                    && !matches!(column.as_str(), "updated_at" | "dimension_label")
            })
            .collect::<Vec<_>>();
        let aggregates = metrics
            .iter()
            .map(|column| {
                format!(
                    "{}({column}) AS {column}",
                    if column.as_str() == "duration_ms_max" {
                        "MAX"
                    } else {
                        "SUM"
                    }
                )
            })
            .collect::<Vec<_>>()
            .join(",");
        let differences=metrics.iter().map(|column|format!("ABS(COALESCE(legacy.{column},0)::numeric-COALESCE(crossed.{column},0)::numeric)>0.000000001")).collect::<Vec<_>>().join(" OR ");
        let claude = UsageRollupTarget::Platform(Platform::Claude).table(name);
        let gemini = UsageRollupTarget::Platform(Platform::Gemini).table(name);
        let sql = format!(
            "WITH crossed AS (SELECT {},{aggregates} FROM (SELECT * FROM {claude} UNION ALL SELECT * FROM {gemini}) x GROUP BY {}) SELECT EXISTS(SELECT 1 FROM {name} legacy FULL JOIN crossed USING({}) WHERE legacy.requests IS NULL OR crossed.requests IS NULL OR {differences})",
            keys.join(","),
            keys.join(","),
            keys.join(",")
        );
        let mismatch: bool = sqlx::query_scalar(&sql).fetch_one(&mut **tx).await?;
        if mismatch {
            anyhow::bail!(
                "platform_statistics_history_incomplete: authority reconciliation failed for {name}"
            )
        }
    }
    Ok(())
}

impl PostgresUsageStore {
    pub(super) async fn configure_statistics_read(
        &self,
        tx: &mut Transaction<'_, Postgres>,
    ) -> anyhow::Result<()> {
        if let Some(platform) = self.platform {
            sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
                .execute(&mut **tx)
                .await?;
            if let Some(snapshot) = &self.read_snapshot {
                if !snapshot
                    .bytes()
                    .all(|byte| byte.is_ascii_hexdigit() || byte == b'-')
                {
                    anyhow::bail!("invalid exported PostgreSQL snapshot")
                }
                sqlx::query(&format!("SET TRANSACTION SNAPSHOT '{snapshot}'"))
                    .execute(&mut **tx)
                    .await?;
            }
            configure_usage_dashboard_read_transaction(tx).await?;
            acquire_usage_writer_commit_guard(tx).await?;
            let checks = self.coverage_checks.lock().clone();
            let coverage = read_platform_coverage(tx, platform).await?;
            for (from, detail) in checks {
                ensure_platform_coverage(&coverage, from, detail)?;
            }

            sqlx::query("SELECT platform FROM usage_platform_coverage WHERE platform=$1")
                .bind(platform.as_str())
                .fetch_one(&mut **tx)
                .await?;
        } else {
            configure_usage_dashboard_read_transaction(tx).await?;
        }
        Ok(())
    }
}

pub(super) async fn note_platform_detail_cleanup_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    platform: Option<Platform>,
    cutoff: DateTime<Utc>,
) -> anyhow::Result<()> {
    sqlx::query("UPDATE usage_platform_coverage SET detail_available_from=GREATEST(detail_available_from,$2),generation=generation+1,updated_at=now() WHERE ($1::text IS NULL OR platform=$1)")
        .bind(platform.map(|platform|platform.as_str())).bind(cutoff).execute(&mut **tx).await?;
    Ok(())
}

fn ensure_platform_coverage(
    coverage: &UsagePlatformCoverage,
    from: Option<DateTime<Utc>>,
    detail: bool,
) -> anyhow::Result<()> {
    let available = if detail {
        coverage.detail_available_from
    } else {
        coverage.exact_from
    };
    let exact = if detail {
        from.is_some_and(|from| from >= available)
    } else {
        coverage.totals_exact
            || (!matches!(
                coverage.source.as_str(),
                "route_dimensions_maintenance"
                    | "overview_totals_maintenance"
                    | "usage-legacy-cost-field-backfill-v1"
                    | "usage-rollup-hour-bucket-compression-v3"
            ) && from.is_some_and(|from| from >= available))
    };
    if !exact {
        return Err(PlatformStatisticsHistoryIncomplete {
            code: "platform_statistics_history_incomplete",
            platform: coverage.platform,
            available_from: Some(available),
            sample_scope: if detail {
                "retained_detail"
            } else {
                "platform_rollup"
            },
        }
        .into());
    }
    Ok(())
}

pub(super) async fn invalidate_platform_rollup_coverage_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    source: &str,
) -> anyhow::Result<()> {
    let present: bool =
        sqlx::query_scalar("SELECT to_regclass('usage_platform_coverage') IS NOT NULL")
            .fetch_one(&mut **tx)
            .await?;
    if !present {
        return Ok(());
    }
    sqlx::query("UPDATE usage_platform_coverage SET totals_exact=FALSE,r6_source_exact=FALSE,exact_from='9999-12-31 00:00:00+00'::timestamptz,generation=generation+1,source=$1,proof=NULL,updated_at=now()")
        .bind(source).execute(&mut **tx).await?;
    Ok(())
}
