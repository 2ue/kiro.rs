#[allow(unused_imports)]
use super::*;

impl PostgresUsageStore {
    /// Rollup-first overview split for the redesigned admin dashboard.
    ///
    /// The query intentionally reads only complete UTC hour buckets. Local usage
    /// is derived as global minus account rows so the response can expose
    /// an auditable all = local + external reconciliation without scanning the
    /// request-level table.
    pub async fn dashboard_overview(
        &self,
        spec: &UsageOverviewSpec,
    ) -> anyhow::Result<UsageOverviewResponse> {
        self.validate_scoped_coverage(Some(spec.from), false)
            .await?;
        let dimensions = vec![
            "global".to_string(),
            "account".to_string(),
            USAGE_ROLLUP_ACCOUNT_ATTEMPT_DIMENSION.to_string(),
            "model".to_string(),
            "endpoint".to_string(),
            "request_api_key".to_string(),
            "error".to_string(),
        ];
        let mut tx = self.store.pool().begin().await?;
        self.configure_statistics_read(&mut tx).await?;
        let rows = sqlx::query(&self.scoped_sql(
            r#"
            SELECT
                bucket_start,
                dimension,
                dimension_key,
                NULLIF(BTRIM(dimension_label), '') AS dimension_label,
                requests,
                success_requests,
                error_requests,
                total_input_tokens,
                total_compat_input_tokens,
                total_output_tokens,
                total_cache_read_input_tokens,
                total_cache_creation_input_tokens,
                total_estimated_cost_usd,
                CASE
                    WHEN COALESCE(total_original_cost_usd, 0) <> 0
                    THEN total_original_cost_usd
                    ELSE COALESCE(total_estimated_cost_usd, 0)
                END::double precision AS total_original_cost_usd,

                priced_requests,
                unpriced_requests,
                duration_ms_sum,
                duration_ms_count,
                account_cost_floor_applied_requests,
                account_raw_cost_usd,
                account_shaped_cost_usd,
                account_uplifted_cost_usd,
                account_reported_cost_usd,
                account_billable_cost_usd,
                account_profit_usd,
                account_cost_floor_delta_usd,
                account_cost_usd,
                account_raw_tokens
            FROM usage_rollup_time_buckets
            WHERE dimension = ANY($1::text[])
              AND bucket_start >= $2
              AND bucket_start < $3
            ORDER BY bucket_start, dimension, dimension_key
            "#,
        ))
        .bind(&dimensions)
        .bind(spec.from)
        .bind(spec.to)
        .fetch_all(&mut *tx)
        .await?;

        tx.commit().await?;

        let mut all = OverviewAccumulator::default();
        let mut external = OverviewAccumulator::default();
        let mut series = HashMap::<String, OverviewSeriesAccumulator>::new();
        let mut series_groups = OverviewSeriesGroupsAccumulator::default();
        let mut pools = HashMap::<String, OverviewPoolAccumulator>::new();
        let mut models = HashMap::<String, OverviewRankAccumulator>::new();
        let mut keys = HashMap::<String, OverviewRankAccumulator>::new();
        let mut paths = HashMap::<String, OverviewRankAccumulator>::new();
        let mut errors = HashMap::<String, OverviewRankAccumulator>::new();
        // 路由前缀 -> 指标与成本；入口集合单独记，给表格显示该路由下有哪些路径。
        let mut routes = HashMap::<String, OverviewPoolAccumulator>::new();
        let mut route_endpoints = HashMap::<String, BTreeSet<String>>::new();

        for row in rows {
            let bucket_start: DateTime<Utc> = row.try_get("bucket_start")?;
            let dimension: String = row.try_get("dimension")?;
            let dimension_key: String = row.try_get("dimension_key")?;
            let dimension_label: Option<String> = row.try_get("dimension_label")?;
            let metrics = OverviewAccumulator::from_row(&row)?;
            let series_key = overview_series_key(spec, bucket_start);

            match dimension.as_str() {
                "global" if dimension_key == "all" => {
                    all.add(metrics);
                    series
                        .entry(series_key)
                        .or_default()
                        .all
                        .add(metrics, OverviewExternalCosts::from_row(&row)?);
                }
                "account" => {
                    external.add(metrics);
                    let costs = OverviewExternalCosts::from_row(&row)?;
                    let bucket = series.entry(series_key.clone()).or_default();
                    bucket.external.add(metrics, costs);
                    bucket
                        .accounts
                        .entry(dimension_key.clone())
                        .or_default()
                        .add(metrics, costs);
                    series_groups.accounts.add(
                        &dimension_key,
                        dimension_label.as_deref(),
                        costs.raw_cost_usd,
                        metrics.requests,
                    );
                    let pool = pools.entry(dimension_key.clone()).or_default();
                    pool.metrics.add(metrics);
                    pool.account_cost_usd += row.try_get::<f64, _>("account_cost_usd")?;
                    pool.raw_cost_usd += row.try_get::<f64, _>("account_raw_cost_usd")?;
                    pool.shaped_cost_usd += row.try_get::<f64, _>("account_shaped_cost_usd")?;
                    pool.uplifted_cost_usd += row.try_get::<f64, _>("account_uplifted_cost_usd")?;
                    pool.reported_cost_usd += row.try_get::<f64, _>("account_reported_cost_usd")?;
                    pool.billable_cost_usd += row.try_get::<f64, _>("account_billable_cost_usd")?;
                    pool.profit_usd += row.try_get::<f64, _>("account_profit_usd")?;
                    pool.cost_floor_delta_usd +=
                        row.try_get::<f64, _>("account_cost_floor_delta_usd")?;
                    pool.cost_floor_applied_requests =
                        pool.cost_floor_applied_requests.saturating_add(
                            row.try_get::<i64, _>("account_cost_floor_applied_requests")?
                                .max(0) as usize,
                        );
                    if let Some(label) = dimension_label.as_deref().filter(|v| !v.is_empty()) {
                        pool.label = Some(label.to_string());
                    }
                }
                // 尝试口径：同一账号所有尝试（含被切走的失败），只用请求/错误/耗时三组列。
                USAGE_ROLLUP_ACCOUNT_ATTEMPT_DIMENSION => {
                    let pool = pools.entry(dimension_key.clone()).or_default();
                    pool.attempts.add(metrics);
                    if pool.label.is_none()
                        && let Some(label) = dimension_label.as_deref().filter(|v| !v.is_empty())
                    {
                        pool.label = Some(label.to_string());
                    }
                }

                "model" => {
                    let rank = models.entry(dimension_key.clone()).or_default();
                    rank.add(metrics);
                    if let Some(label) = dimension_label.as_deref().filter(|v| !v.is_empty()) {
                        rank.label = label.to_string();
                    }
                }
                "endpoint" => {
                    let rank = paths.entry(dimension_key.clone()).or_default();
                    rank.add(metrics);
                    if let Some(label) = dimension_label.as_deref().filter(|v| !v.is_empty()) {
                        rank.label = label.to_string();
                    }
                    // 每条记录都带完整计费列，所以入口维度按前缀合并就是路由口径，
                    // 不需要新维度，也不需要回填历史。
                    let route = usage_route_prefix_for_endpoint(&dimension_key);
                    let costs = OverviewExternalCosts::from_row(&row)?;
                    series
                        .entry(series_key)
                        .or_default()
                        .routes
                        .entry(route.clone())
                        .or_default()
                        .add(metrics, costs);
                    series_groups.routes.add(
                        &route,
                        None,
                        costs.billable_cost_usd,
                        metrics.requests,
                    );
                    route_endpoints
                        .entry(route.clone())
                        .or_default()
                        .insert(dimension_key.clone());
                    let entry = routes.entry(route).or_default();
                    entry.metrics.add(metrics);
                    entry.account_cost_usd += row.try_get::<f64, _>("account_cost_usd")?;
                    entry.raw_cost_usd += row.try_get::<f64, _>("account_raw_cost_usd")?;
                    entry.shaped_cost_usd += row.try_get::<f64, _>("account_shaped_cost_usd")?;
                    entry.uplifted_cost_usd +=
                        row.try_get::<f64, _>("account_uplifted_cost_usd")?;
                    entry.reported_cost_usd +=
                        row.try_get::<f64, _>("account_reported_cost_usd")?;
                    entry.billable_cost_usd +=
                        row.try_get::<f64, _>("account_billable_cost_usd")?;
                    entry.profit_usd += row.try_get::<f64, _>("account_profit_usd")?;
                    entry.cost_floor_delta_usd +=
                        row.try_get::<f64, _>("account_cost_floor_delta_usd")?;
                    entry.cost_floor_applied_requests =
                        entry.cost_floor_applied_requests.saturating_add(
                            row.try_get::<i64, _>("account_cost_floor_applied_requests")?
                                .max(0) as usize,
                        );
                }
                "request_api_key" => {
                    let rank = keys.entry(dimension_key.clone()).or_default();
                    rank.add(metrics);
                    if let Some(label) = dimension_label.as_deref().filter(|v| !v.is_empty()) {
                        rank.label = label.to_string();
                    }
                }
                "error" => {
                    let rank = errors.entry(dimension_key.clone()).or_default();
                    rank.add(metrics);
                    if let Some(label) = dimension_label.as_deref().filter(|v| !v.is_empty()) {
                        rank.label = label.to_string();
                    }
                }
                _ => {}
            }
        }

        let series_groups = series_groups.finish();
        let series_points = overview_series_points(spec, series, &series_groups);
        let external_metrics = external.to_metrics();

        let mut route_rows = routes
            .into_iter()
            .map(|(route, value)| UsageOverviewRouteRow {
                endpoints: route_endpoints
                    .remove(&route)
                    .map(|set| set.into_iter().collect())
                    .unwrap_or_default(),
                route,
                metrics: value.metrics.to_metrics(),
                raw_cost_usd: value.raw_cost_usd,
                shaped_cost_usd: value.shaped_cost_usd,
                uplifted_cost_usd: value.uplifted_cost_usd,
                reported_cost_usd: value.reported_cost_usd,
                billable_cost_usd: value.billable_cost_usd,
                profit_usd: value.profit_usd,
                cost_floor_delta_usd: value.cost_floor_delta_usd,
                cost_floor_applied_requests: value.cost_floor_applied_requests,
                account_cost_usd: value.account_cost_usd.max(0.0),
            })
            .collect::<Vec<_>>();
        route_rows.sort_by(|left, right| {
            right
                .billable_cost_usd
                .total_cmp(&left.billable_cost_usd)
                .then_with(|| right.metrics.requests.cmp(&left.metrics.requests))
                .then_with(|| left.route.cmp(&right.route))
        });

        let cost_floor_applied_requests = pools
            .values()
            .map(|pool| pool.cost_floor_applied_requests)
            .sum::<usize>();
        let mut pool_rows = pools
            .into_iter()
            .filter_map(|(pool_id, pool)| {
                let Ok(pool_id) = pool_id.parse::<u64>() else {
                    return None;
                };
                let attempts = pool.attempts.to_metrics();
                Some(UsageOverviewPoolRow {
                    pool_id,
                    pool_name: pool.label.unwrap_or_else(|| format!("#{}", pool_id)),
                    metrics: pool.metrics.to_metrics(),
                    raw_cost_usd: pool.raw_cost_usd,
                    shaped_cost_usd: pool.shaped_cost_usd,
                    uplifted_cost_usd: pool.uplifted_cost_usd,
                    reported_cost_usd: pool.reported_cost_usd,
                    billable_cost_usd: pool.billable_cost_usd,
                    profit_usd: pool.profit_usd,
                    cost_floor_delta_usd: pool.cost_floor_delta_usd,
                    cost_floor_applied_requests: pool.cost_floor_applied_requests,
                    account_cost_usd: pool.account_cost_usd.max(0.0),
                    attempt_requests: attempts.requests,
                    attempt_error_requests: attempts.error_requests,
                    attempt_error_rate: attempts.error_rate,
                    attempt_average_duration_ms: attempts.average_duration_ms,
                })
            })
            .collect::<Vec<_>>();
        pool_rows.sort_by(|left, right| {
            right
                .billable_cost_usd
                .total_cmp(&left.billable_cost_usd)
                .then_with(|| right.metrics.requests.cmp(&left.metrics.requests))
                .then_with(|| left.pool_id.cmp(&right.pool_id))
        });

        // 排行里的“账号”就是账号池本身：按下游估算计费排序，和其它维度口径一致。
        let mut top_accounts = pool_rows
            .iter()
            .filter(|pool| pool.metrics.requests > 0)
            .map(|pool| UsageOverviewRankRow {
                key: pool.pool_id.to_string(),
                label: pool.pool_name.clone(),
                requests: pool.metrics.requests,
                error_requests: pool.metrics.error_requests,
                estimated_cost_usd: pool.metrics.estimated_cost_usd,
                success_requests: pool.metrics.success_requests,
                cache_read_input_tokens: pool.metrics.cache_read_input_tokens,
                cache_creation_input_tokens: pool.metrics.cache_creation_input_tokens,
                uncached_input_tokens: pool.metrics.uncached_input_tokens,
                original_cost_usd: pool.metrics.original_cost_usd,
                account_cost_usd: pool.account_cost_usd.max(0.0),
                average_duration_ms: pool.metrics.average_duration_ms,
            })
            .collect::<Vec<_>>();
        top_accounts.sort_by(|left, right| {
            right
                .estimated_cost_usd
                .total_cmp(&left.estimated_cost_usd)
                .then_with(|| right.requests.cmp(&left.requests))
                .then_with(|| left.key.cmp(&right.key))
        });
        top_accounts.truncate(spec.top_n);

        let mut top_models = ranked_overview_rows(models);
        top_models.truncate(spec.top_n);
        let mut top_keys = ranked_overview_rows(keys);
        top_keys.truncate(spec.top_n);
        let mut top_paths = ranked_overview_rows(paths);
        top_paths.truncate(spec.top_n);
        let mut top_errors = ranked_overview_rows(errors);
        top_errors.sort_by(|left, right| {
            right
                .error_requests
                .cmp(&left.error_requests)
                .then_with(|| right.requests.cmp(&left.requests))
                .then_with(|| left.key.cmp(&right.key))
        });
        top_errors.truncate(spec.top_n);

        Ok(UsageOverviewResponse {
            generated_at: Utc::now().to_rfc3339(),
            timezone: spec.timezone.clone(),
            range: crate::usage::UsageOverviewRange {
                key: spec.range_key.clone(),
                requested_from: spec.requested_from.to_rfc3339(),
                requested_to: spec.requested_to.to_rfc3339(),
                from: spec.from.to_rfc3339(),
                to: spec.to.to_rfc3339(),
                data_through: spec.data_through.to_rfc3339(),
                granularity: spec.granularity.clone(),
            },
            totals: UsageOverviewTotals {
                all: all.to_metrics(),
                external: external_metrics,
            },
            external: UsageOverviewExternal {
                raw_cost_usd: pool_rows.iter().map(|pool| pool.raw_cost_usd).sum(),
                shaped_cost_usd: pool_rows.iter().map(|pool| pool.shaped_cost_usd).sum(),
                uplifted_cost_usd: pool_rows.iter().map(|pool| pool.uplifted_cost_usd).sum(),
                reported_cost_usd: pool_rows.iter().map(|pool| pool.reported_cost_usd).sum(),
                billable_cost_usd: pool_rows.iter().map(|pool| pool.billable_cost_usd).sum(),
                profit_usd: pool_rows.iter().map(|pool| pool.profit_usd).sum(),
                cost_floor_delta_usd: pool_rows.iter().map(|pool| pool.cost_floor_delta_usd).sum(),
                cost_floor_applied_requests,
                account_cost_usd: all.account_cost_usd.max(0.0),
                raw_tokens: all.account_raw_tokens.max(0),
                pools: pool_rows,
            },
            routes: route_rows,
            series: series_points,
            series_groups,
            top_models,
            top_accounts,
            top_keys,
            top_paths,
            top_errors,
        })
    }

    /// 按账号的总耗时与首字延迟 p50/p95/p99。直接扫 `usage_records` 明细
    /// （`percentile_cont`），所以调用方把范围限制在 `USAGE_OVERVIEW_HOURLY_MAX_DAYS` 内。
    /// 账号取 `data->>'accountId'`（明细表的 `account_id` 列沿用 main 存的是凭据 id），
    /// 与风控页同一口径，走 `idx_usage_records_account_json_created`。
    pub async fn account_latency(
        &self,
        spec: &UsageOverviewSpec,
        account_id: Option<u64>,
    ) -> anyhow::Result<UsageAccountLatencyResponse> {
        self.validate_scoped_coverage(Some(spec.from), true).await?;
        let mut tx = self.store.pool().begin().await?;
        self.configure_statistics_read(&mut tx).await?;
        let rows = sqlx::query(&self.scoped_sql(r#"
            WITH scoped AS (
                SELECT
                    (data->>'accountId')::bigint AS account_id,
                    NULLIF(BTRIM(data->>'accountName'), '') AS account_label,
                    duration_ms::double precision AS duration_ms,
                    CASE
                        WHEN data->>'firstTokenLatencyMs' ~ '^[0-9]+$'
                        THEN (data->>'firstTokenLatencyMs')::double precision
                        ELSE NULL
                    END AS first_token_latency_ms,
                    created_at
                FROM usage_records
                WHERE deleted_at IS NULL
                  AND data->>'accountId' ~ '^[0-9]+$'
                  AND created_at >= $1
                  AND created_at < $2
                  AND ($3::text IS NULL OR data->>'accountId' = $3)
            )
            SELECT
                account_id,
                (ARRAY_AGG(account_label ORDER BY created_at DESC) FILTER (WHERE account_label IS NOT NULL))[1]
                    AS account_label,
                COUNT(*)::bigint AS samples,
                COALESCE(percentile_cont(0.5) WITHIN GROUP (ORDER BY duration_ms), 0)::double precision AS p50_duration_ms,
                COALESCE(percentile_cont(0.95) WITHIN GROUP (ORDER BY duration_ms), 0)::double precision AS p95_duration_ms,
                COALESCE(percentile_cont(0.99) WITHIN GROUP (ORDER BY duration_ms), 0)::double precision AS p99_duration_ms,
                COUNT(first_token_latency_ms)::bigint AS first_token_samples,
                percentile_cont(0.5) WITHIN GROUP (ORDER BY first_token_latency_ms)::double precision AS p50_first_token_latency_ms,
                percentile_cont(0.95) WITHIN GROUP (ORDER BY first_token_latency_ms)::double precision AS p95_first_token_latency_ms,
                percentile_cont(0.99) WITHIN GROUP (ORDER BY first_token_latency_ms)::double precision AS p99_first_token_latency_ms
            FROM scoped
            GROUP BY account_id
            ORDER BY samples DESC, account_id ASC
            "#))
        .bind(spec.from)
        .bind(spec.to)
        .bind(account_id.map(|id| id.to_string()))
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;

        let accounts = rows
            .into_iter()
            .map(|row| {
                let account_id = row_i64_to_u64(&row, "account_id")?;
                let account_label: Option<String> = row.try_get("account_label")?;
                Ok(UsageAccountLatencyRow {
                    account_id,
                    account_name: account_label.unwrap_or_else(|| format!("#{account_id}")),
                    samples: row_i64_to_usize(&row, "samples")?,
                    p50_duration_ms: row.try_get("p50_duration_ms")?,
                    p95_duration_ms: row.try_get("p95_duration_ms")?,
                    p99_duration_ms: row.try_get("p99_duration_ms")?,
                    first_token_samples: row_i64_to_usize(&row, "first_token_samples")?,
                    p50_first_token_latency_ms: row.try_get("p50_first_token_latency_ms")?,
                    p95_first_token_latency_ms: row.try_get("p95_first_token_latency_ms")?,
                    p99_first_token_latency_ms: row.try_get("p99_first_token_latency_ms")?,
                })
            })
            .collect::<anyhow::Result<Vec<_>>>()?;

        Ok(UsageAccountLatencyResponse {
            generated_at: Utc::now().to_rfc3339(),
            timezone: spec.timezone.clone(),
            range: crate::usage::UsageOverviewRange {
                key: spec.range_key.clone(),
                requested_from: spec.requested_from.to_rfc3339(),
                requested_to: spec.requested_to.to_rfc3339(),
                from: spec.from.to_rfc3339(),
                to: spec.to.to_rfc3339(),
                data_through: spec.data_through.to_rfc3339(),
                granularity: spec.granularity.clone(),
            },
            accounts,
        })
    }

    /// 按路由前缀的总耗时与首字延迟 p50/p95/p99，扫 `usage_records` 明细，
    /// 调用方同样把范围限制在 `USAGE_OVERVIEW_HOURLY_MAX_DAYS` 内。路由前缀在 SQL 里用
    /// 贪婪匹配取最后一个 `/v1/` 之前的部分，与 `usage_route_prefix_for_endpoint` 同一口径。
    pub async fn route_latency(
        &self,
        spec: &UsageOverviewSpec,
    ) -> anyhow::Result<UsageRouteLatencyResponse> {
        self.validate_scoped_coverage(Some(spec.from), true).await?;
        let mut tx = self.store.pool().begin().await?;
        self.configure_statistics_read(&mut tx).await?;
        let rows = sqlx::query(&self.scoped_sql(r#"
            WITH scoped AS (
                SELECT
                    COALESCE(NULLIF(BTRIM(endpoint), ''), 'unknown') AS endpoint,
                    duration_ms::double precision AS duration_ms,
                    CASE
                        WHEN data->>'firstTokenLatencyMs' ~ '^[0-9]+$'
                        THEN (data->>'firstTokenLatencyMs')::double precision
                        ELSE NULL
                    END AS first_token_latency_ms
                FROM usage_records
                WHERE deleted_at IS NULL
                  AND created_at >= $1
                  AND created_at < $2
            ),
            routed AS (
                SELECT
                    CASE
                        WHEN endpoint ~ '/v1(beta)?(/|$)'
                        THEN regexp_replace(endpoint, '^(.*)/v1(beta)?(/.*)?$', '\1')
                        ELSE endpoint
                    END AS route,
                    duration_ms,
                    first_token_latency_ms
                FROM scoped
            )
            SELECT
                route,
                COUNT(*)::bigint AS samples,
                COALESCE(percentile_cont(0.5) WITHIN GROUP (ORDER BY duration_ms), 0)::double precision AS p50_duration_ms,
                COALESCE(percentile_cont(0.95) WITHIN GROUP (ORDER BY duration_ms), 0)::double precision AS p95_duration_ms,
                COALESCE(percentile_cont(0.99) WITHIN GROUP (ORDER BY duration_ms), 0)::double precision AS p99_duration_ms,
                COUNT(first_token_latency_ms)::bigint AS first_token_samples,
                percentile_cont(0.5) WITHIN GROUP (ORDER BY first_token_latency_ms)::double precision AS p50_first_token_latency_ms,
                percentile_cont(0.95) WITHIN GROUP (ORDER BY first_token_latency_ms)::double precision AS p95_first_token_latency_ms,
                percentile_cont(0.99) WITHIN GROUP (ORDER BY first_token_latency_ms)::double precision AS p99_first_token_latency_ms
            FROM routed
            GROUP BY route
            ORDER BY samples DESC, route ASC
            "#))
        .bind(spec.from)
        .bind(spec.to)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;

        let routes = rows
            .into_iter()
            .map(|row| {
                let route: String = row.try_get("route")?;
                let route = route.trim().trim_end_matches('/').to_string();
                Ok(UsageRouteLatencyRow {
                    route: if route.is_empty() {
                        USAGE_DEFAULT_ROUTE_KEY.to_string()
                    } else {
                        route
                    },
                    samples: row_i64_to_usize(&row, "samples")?,
                    p50_duration_ms: row.try_get("p50_duration_ms")?,
                    p95_duration_ms: row.try_get("p95_duration_ms")?,
                    p99_duration_ms: row.try_get("p99_duration_ms")?,
                    first_token_samples: row_i64_to_usize(&row, "first_token_samples")?,
                    p50_first_token_latency_ms: row.try_get("p50_first_token_latency_ms")?,
                    p95_first_token_latency_ms: row.try_get("p95_first_token_latency_ms")?,
                    p99_first_token_latency_ms: row.try_get("p99_first_token_latency_ms")?,
                })
            })
            .collect::<anyhow::Result<Vec<_>>>()?;

        Ok(UsageRouteLatencyResponse {
            generated_at: Utc::now().to_rfc3339(),
            timezone: spec.timezone.clone(),
            range: crate::usage::UsageOverviewRange {
                key: spec.range_key.clone(),
                requested_from: spec.requested_from.to_rfc3339(),
                requested_to: spec.requested_to.to_rfc3339(),
                from: spec.from.to_rfc3339(),
                to: spec.to.to_rfc3339(),
                data_through: spec.data_through.to_rfc3339(),
                granularity: spec.granularity.clone(),
            },
            routes,
        })
    }

    pub async fn query(&self, query: UsageRecordQuery) -> anyhow::Result<UsageRecordsResult> {
        let limit = normalize_query_limit(query.limit);
        let records = self
            .load_matching(query.clone(), 0, limit.saturating_add(1))
            .await?;
        let total = self.count_matching(query).await?;
        let mut records = records;
        records.truncate(limit);
        Ok(UsageRecordsResult { total, records })
    }

    pub async fn query_page(
        &self,
        query: UsageRecordQuery,
        page: usize,
        limit: usize,
    ) -> anyhow::Result<UsageRecordsPageResult> {
        let page = page.max(1);
        let limit = normalize_page_limit(limit);
        let offset = page.saturating_sub(1).saturating_mul(limit);
        let mut records = self
            .load_matching(query, offset, limit.saturating_add(1))
            .await?;
        let has_next = records.len() > limit;
        if has_next {
            records.truncate(limit);
        }
        Ok(UsageRecordsPageResult {
            page,
            limit,
            has_next,
            records,
        })
    }

    /// 重建上线后新增的汇总维度（账号尝试、密钥准入拒绝）并回填未缓存输入列。
    /// 离线维护命令：先删这些维度的全部行，再从活跃明细重算，重复执行结果一致。
    pub async fn rebuild_usage_route_dimensions(&self) -> anyhow::Result<u64> {
        let dimensions = USAGE_LATE_ADDED_ROLLUP_DIMENSIONS
            .iter()
            .map(|dimension| dimension.to_string())
            .collect::<Vec<_>>();
        let mut tx = self.store.pool().begin().await?;
        acquire_usage_cleanup_commit_guard(&mut tx).await?;
        if let Some((summarized, live)) = usage_rollups_exceed_live_records(&mut tx).await? {
            return Err(rebuild_refused_after_retention(
                "usage-route-dimension-backfill",
                summarized,
                live,
            ));
        }
        for table in ["usage_rollup_time_buckets", "usage_rollup_totals"] {
            sqlx::query(&format!(
                "DELETE FROM {table} WHERE dimension = ANY($1::text[])"
            ))
            .bind(&dimensions)
            .execute(&mut *tx)
            .await?;
        }
        // The uncached-input column was added after launch; recompute it for every
        // dimension from the same expansion the writer uses, leaving the other
        // columns untouched. Zeroing first keeps the command idempotent.
        for table in ["usage_rollup_time_buckets", "usage_rollup_totals"] {
            sqlx::query(&format!(
                "UPDATE {table} SET total_compat_input_tokens = 0 WHERE total_compat_input_tokens <> 0"
            ))
            .execute(&mut *tx)
            .await?;
        }
        let mut compat_input = UsageCompatInputBackfill::default();
        let mut scanned = 0_u64;
        let mut last_id: Option<String> = None;
        loop {
            let rows = sqlx::query(
                r#"
                SELECT id, platform, data
                FROM usage_records
                WHERE deleted_at IS NULL
                  AND rollup_active
                  AND ($1::text IS NULL OR id > $1)
                ORDER BY id ASC
                LIMIT 1000
                "#,
            )
            .bind(last_id.as_deref())
            .fetch_all(&mut *tx)
            .await?;
            if rows.is_empty() {
                break;
            }
            let mut rollups = UsageRollupBatchDelta::default();
            for row in rows {
                last_id = Some(row.try_get("id")?);
                let value: serde_json::Value = row.try_get("data")?;
                let include_platform = value.get("platform").is_some();
                let mut record: UsageRecord = serde_json::from_value(value)?;
                record.platform =
                    serde_json::from_value(row.try_get::<String, _>("platform")?.into())?;
                apply_usage_record_legacy_cost_compatibility(&mut record);
                rollups.add_record_dimensions(&record, &USAGE_LATE_ADDED_ROLLUP_DIMENSIONS);
                compat_input.add_record(&record, include_platform);
                scanned += 1;
            }
            rollups.apply(&mut tx).await?;
        }
        compat_input.apply(&mut tx).await?;
        invalidate_platform_rollup_coverage_in_tx(&mut tx, "route_dimensions_maintenance").await?;
        tx.commit().await?;
        Ok(scanned)
    }

    pub async fn reset_usage_rollups_from_active_records(&self) -> anyhow::Result<()> {
        let mut tx = self.store.pool().begin().await?;
        configure_usage_cleanup_transaction(&mut tx).await?;
        acquire_usage_cleanup_commit_guard(&mut tx).await?;
        for statement in [
            "TRUNCATE TABLE usage_duration_rollup_time_buckets",
            "TRUNCATE TABLE usage_cache_read_rollup_time_buckets",
            "TRUNCATE TABLE usage_cache_read_totals",
            "TRUNCATE TABLE usage_rollup_time_buckets",
            "TRUNCATE TABLE usage_rollup_totals",
        ] {
            sqlx::query(statement).execute(&mut *tx).await?;
        }
        let mut last_id: Option<String> = None;
        loop {
            let rows = sqlx::query(
                r#"
                SELECT id, platform, data
                FROM usage_records
                WHERE deleted_at IS NULL
                  AND rollup_active
                  AND ($1::text IS NULL OR id > $1)
                ORDER BY id ASC
                LIMIT 500
                "#,
            )
            .bind(last_id.as_deref())
            .fetch_all(&mut *tx)
            .await?;
            if rows.is_empty() {
                break;
            }

            let mut rollups = UsageRollupBatchDelta::default();
            for row in rows {
                last_id = Some(row.try_get("id")?);
                let value: serde_json::Value = row.try_get("data")?;
                let include_platform = value.get("platform").is_some();
                let mut record: UsageRecord = serde_json::from_value(value)?;
                record.platform =
                    serde_json::from_value(row.try_get::<String, _>("platform")?.into())?;
                apply_usage_record_legacy_cost_compatibility(&mut record);
                rollups.add_record_with_platform(&record, 1, include_platform);
            }
            rollups.apply(&mut tx).await?;
        }
        rebuild_platform_rollups_in_tx(&mut tx, None).await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn summary(&self, high_cache_threshold: i32) -> anyhow::Result<UsageSummary> {
        self.validate_scoped_coverage(None, false).await?;
        self.validate_scoped_coverage(Some(Utc::now() - ChronoDuration::seconds(60)), true)
            .await?;
        let mut tx = self.store.pool().begin().await?;
        self.configure_statistics_read(&mut tx).await?;
        let row = sqlx::query(&self.scoped_sql(r#"
            SELECT
                COALESCE(t.requests, 0)::bigint AS total_requests,
                COALESCE(t.success_requests, 0)::bigint AS success_requests,
                COALESCE(t.error_requests, 0)::bigint AS error_requests,
                COALESCE((
                    SELECT SUM(requests)
                    FROM usage_cache_read_totals
                    WHERE cache_read_input_tokens >= $1
                ), 0)::bigint AS high_cache_requests,
                COALESCE(t.total_input_tokens, 0)::bigint AS total_input_tokens,
                COALESCE(t.total_output_tokens, 0)::bigint AS total_output_tokens,
                COALESCE(t.total_cache_read_input_tokens, 0)::bigint AS total_cache_read_input_tokens,
                COALESCE(t.total_cache_creation_input_tokens, 0)::bigint AS total_cache_creation_input_tokens,
                COALESCE(t.total_estimated_cost_usd, 0)::double precision AS total_estimated_cost_usd,
                CASE
                    WHEN COALESCE(t.total_original_cost_usd, 0) <> 0
                    THEN t.total_original_cost_usd
                    ELSE COALESCE(t.total_estimated_cost_usd, 0)
                END::double precision AS total_original_cost_usd,


                COALESCE(t.priced_requests, 0)::bigint AS priced_requests,
                COALESCE(t.unpriced_requests, 0)::bigint AS unpriced_requests,
                COALESCE(t.local_prompt_cache_requests, 0)::bigint AS local_prompt_cache_requests,
                COALESCE(t.local_prompt_cache_input_tokens, 0)::bigint AS local_prompt_cache_input_tokens,
                COALESCE(t.local_prompt_cache_read_input_tokens, 0)::bigint AS local_prompt_cache_read_input_tokens,
                COALESCE(t.local_prompt_cache_creation_input_tokens, 0)::bigint AS local_prompt_cache_creation_input_tokens,
                COALESCE(t.simulated_requests, 0)::bigint AS simulated_requests,
                COALESCE(t.upstream_metadata_requests, 0)::bigint AS upstream_metadata_requests,
                COALESCE(t.account_requests, 0)::bigint AS account_requests,
                COALESCE(t.account_priced_requests, 0)::bigint AS account_priced_requests,
                COALESCE(t.account_unpriced_requests, 0)::bigint AS account_unpriced_requests,
                COALESCE(t.account_cost_floor_applied_requests, 0)::bigint AS account_cost_floor_applied_requests,
                COALESCE(t.account_raw_cost_usd, 0)::double precision AS account_raw_cost_usd,
                CASE
                    WHEN COALESCE(t.account_shaped_cost_usd, 0) <> 0
                    THEN t.account_shaped_cost_usd
                    ELSE COALESCE(t.account_reported_cost_usd, 0)
                END::double precision AS account_shaped_cost_usd,
                CASE
                    WHEN COALESCE(t.account_uplifted_cost_usd, 0) <> 0
                    THEN t.account_uplifted_cost_usd
                    ELSE COALESCE(t.account_reported_cost_usd, 0)
                END::double precision AS account_uplifted_cost_usd,
                CASE
                    WHEN COALESCE(t.account_profit_usd, 0) <> 0
                    THEN t.account_profit_usd
                    WHEN COALESCE(t.account_reported_cost_usd, 0) <> 0
                      OR COALESCE(t.account_raw_cost_usd, 0) <> 0
                    THEN COALESCE(t.account_reported_cost_usd, 0) - COALESCE(t.account_raw_cost_usd, 0)
                    ELSE 0
                END::double precision AS account_profit_usd,
                COALESCE(t.account_reported_cost_usd, 0)::double precision AS account_reported_cost_usd,
                COALESCE(t.account_billable_cost_usd, 0)::double precision AS account_billable_cost_usd,
                COALESCE(t.account_cost_floor_delta_usd, 0)::double precision AS account_cost_floor_delta_usd,
                COUNT(r.id) FILTER (WHERE r.created_at >= now() - interval '60 seconds')::bigint AS realtime_requests,
                COUNT(r.id) FILTER (WHERE r.created_at >= now() - interval '60 seconds' AND r.status = 'success')::bigint AS realtime_success_requests,
                COUNT(r.id) FILTER (WHERE r.created_at >= now() - interval '60 seconds' AND r.status <> 'success')::bigint AS realtime_error_requests,
                COALESCE(SUM(r.total_input_tokens) FILTER (WHERE r.created_at >= now() - interval '60 seconds'), 0)::bigint AS realtime_input_tokens,
                COALESCE(SUM(r.output_tokens) FILTER (WHERE r.created_at >= now() - interval '60 seconds'), 0)::bigint AS realtime_output_tokens,
                COALESCE(SUM(r.billable_input_tokens) FILTER (WHERE r.created_at >= now() - interval '60 seconds'), 0)::bigint AS realtime_billable_input_tokens
            FROM (SELECT 1) AS anchor
            LEFT JOIN usage_rollup_totals t
              ON t.dimension = 'global'
             AND t.dimension_key = 'all'
            LEFT JOIN usage_records r
              ON r.deleted_at IS NULL
             AND r.created_at >= now() - interval '60 seconds'
            GROUP BY t.requests, t.success_requests, t.error_requests,
                     t.total_input_tokens, t.total_output_tokens,
                     t.total_cache_read_input_tokens, t.total_cache_creation_input_tokens,
                     t.total_estimated_cost_usd, t.total_original_cost_usd,
                     t.priced_requests, t.unpriced_requests,
                     t.local_prompt_cache_requests, t.local_prompt_cache_input_tokens,
                     t.local_prompt_cache_read_input_tokens,
                     t.local_prompt_cache_creation_input_tokens,
                     t.simulated_requests, t.upstream_metadata_requests,
                     t.account_requests, t.account_priced_requests,
                     t.account_unpriced_requests,
                     t.account_cost_floor_applied_requests,
                     t.account_raw_cost_usd, t.account_shaped_cost_usd,
                     t.account_uplifted_cost_usd, t.account_profit_usd,
                     t.account_reported_cost_usd, t.account_billable_cost_usd,
                     t.account_cost_floor_delta_usd
            "#))
        .bind(high_cache_threshold)
        .fetch_one(&mut *tx)
        .await?;

        tx.commit().await?;
        Ok(UsageSummary {
            total_requests: row_i64_to_usize(&row, "total_requests")?,
            success_requests: row_i64_to_usize(&row, "success_requests")?,
            error_requests: row_i64_to_usize(&row, "error_requests")?,
            high_cache_requests: row_i64_to_usize(&row, "high_cache_requests")?,
            total_input_tokens: row.try_get("total_input_tokens")?,
            total_output_tokens: row.try_get("total_output_tokens")?,
            total_cache_read_input_tokens: row.try_get("total_cache_read_input_tokens")?,
            total_cache_creation_input_tokens: row.try_get("total_cache_creation_input_tokens")?,
            total_estimated_cost_usd: row.try_get("total_estimated_cost_usd")?,
            total_original_cost_usd: row.try_get("total_original_cost_usd")?,

            priced_requests: row_i64_to_usize(&row, "priced_requests")?,
            unpriced_requests: row_i64_to_usize(&row, "unpriced_requests")?,
            local_prompt_cache_requests: row_i64_to_usize(&row, "local_prompt_cache_requests")?,
            local_prompt_cache_input_tokens: row.try_get("local_prompt_cache_input_tokens")?,
            local_prompt_cache_read_input_tokens: row
                .try_get("local_prompt_cache_read_input_tokens")?,
            local_prompt_cache_creation_input_tokens: row
                .try_get("local_prompt_cache_creation_input_tokens")?,
            simulated_requests: row_i64_to_usize(&row, "simulated_requests")?,
            upstream_metadata_requests: row_i64_to_usize(&row, "upstream_metadata_requests")?,
            account_billing: UsageAccountBillingSummary {
                requests: row_i64_to_usize(&row, "account_requests")?,
                priced_requests: row_i64_to_usize(&row, "account_priced_requests")?,
                unpriced_requests: row_i64_to_usize(&row, "account_unpriced_requests")?,
                cost_floor_applied_requests: row_i64_to_usize(
                    &row,
                    "account_cost_floor_applied_requests",
                )?,
                raw_cost_usd: row.try_get("account_raw_cost_usd")?,
                shaped_cost_usd: row.try_get("account_shaped_cost_usd")?,
                uplifted_cost_usd: row.try_get("account_uplifted_cost_usd")?,
                profit_usd: row.try_get("account_profit_usd")?,
                reported_cost_usd: row.try_get("account_reported_cost_usd")?,
                billable_cost_usd: row.try_get("account_billable_cost_usd")?,
                cost_floor_delta_usd: row.try_get("account_cost_floor_delta_usd")?,
            },
            realtime: UsageRealtimeStats::from_totals_with_status(
                REALTIME_USAGE_WINDOW_SECS,
                row_i64_to_usize(&row, "realtime_requests")?,
                row_i64_to_usize(&row, "realtime_success_requests")?,
                row_i64_to_usize(&row, "realtime_error_requests")?,
                row.try_get("realtime_input_tokens")?,
                row.try_get("realtime_output_tokens")?,
                row.try_get("realtime_billable_input_tokens")?,
            ),
            top_credentials: Vec::new(),
            top_conversations: self.top_conversation_aggregates().await?,
        })
    }

    pub async fn dashboard(
        &self,
        timezone: Option<&str>,
        high_cache_threshold: i32,
    ) -> anyhow::Result<UsageDashboardResponse> {
        let now = Utc::now();
        let generated_at = now.to_rfc3339();
        let (timezone, offset) = usage_dashboard_timezone(timezone);
        let window_specs = usage_dashboard_windows(now, offset);
        let mut windows = self
            .dashboard_windows_with_basic_fallback(&window_specs, high_cache_threshold)
            .await?;
        if self.platform.is_some() {
            self.populate_dashboard_window_details(&window_specs, &mut windows)
                .await?;
        } else if let Err(err) = self
            .populate_dashboard_window_details(&window_specs, &mut windows)
            .await
        {
            tracing::warn!(
                error = %err,
                "usage dashboard 窗口明细聚合失败，保留基础窗口数据"
            );
        }
        let (_, _, series) = self.dashboard_series_only(Some(&timezone)).await?;
        let (_, top) = self.dashboard_top_only().await?;
        Ok(UsageDashboardResponse {
            generated_at,
            timezone,
            windows,
            series,
            top,
        })
    }

    pub async fn dashboard_windows_only(
        &self,
        timezone: Option<&str>,
        high_cache_threshold: i32,
    ) -> anyhow::Result<(String, String, Vec<UsageDashboardWindow>)> {
        let now = Utc::now();
        let (timezone, offset) = usage_dashboard_timezone(timezone);
        let window_specs = usage_dashboard_windows(now, offset);
        let windows = self
            .dashboard_windows_with_basic_fallback(&window_specs, high_cache_threshold)
            .await?;
        Ok((now.to_rfc3339(), timezone, windows))
    }

    pub async fn dashboard_series_only(
        &self,
        timezone: Option<&str>,
    ) -> anyhow::Result<(String, String, UsageDashboardSeries)> {
        let now = Utc::now();
        let (timezone, offset) = usage_dashboard_timezone(timezone);
        let hourly_specs = usage_dashboard_hourly_windows(now, offset);
        let daily_specs = usage_dashboard_daily_windows(now, offset);
        Ok((
            now.to_rfc3339(),
            timezone,
            UsageDashboardSeries {
                hourly_24h: self.dashboard_series(&hourly_specs).await?,
                daily_7d: self.dashboard_series(&daily_specs).await?,
            },
        ))
    }

    pub async fn dashboard_top_only(&self) -> anyhow::Result<(String, UsageDashboardTop)> {
        let now = Utc::now();
        let models = self
            .dashboard_top_aggregates(DashboardTopGroup::Model)
            .await?;
        let credentials = self
            .dashboard_top_aggregates(DashboardTopGroup::Credential)
            .await?;
        let endpoints = self
            .dashboard_top_aggregates(DashboardTopGroup::Endpoint)
            .await?;
        let errors = self
            .dashboard_top_aggregates(DashboardTopGroup::Error)
            .await?;
        let models_len = models.items.len();
        let credentials_len = credentials.items.len();
        let endpoints_len = endpoints.items.len();
        let errors_len = errors.items.len();
        Ok((
            now.to_rfc3339(),
            UsageDashboardTop {
                window_key: "lifetime".to_string(),
                models: models.items,
                credentials: credentials.items,
                endpoints: endpoints.items,
                errors: errors.items,
                models_total: models.total,
                credentials_total: credentials.total,
                endpoints_total: endpoints.total,
                errors_total: errors.total,
                models_truncated: models.total > models_len,
                credentials_truncated: credentials.total > credentials_len,
                endpoints_truncated: endpoints.total > endpoints_len,
                errors_truncated: errors.total > errors_len,
                order_by: "estimated_cost_usd".to_string(),
                errors_order_by: "error_requests".to_string(),
            },
        ))
    }

    pub async fn dashboard_top_for_window(
        &self,
        timezone: Option<&str>,
        window_key: &str,
    ) -> anyhow::Result<(String, UsageDashboardTop)> {
        let now = Utc::now();
        let (_timezone, offset) = usage_dashboard_timezone(timezone);
        let window_spec = usage_dashboard_window_spec_for_key(now, offset, window_key);
        let specs = [window_spec.clone()];
        let models = self
            .dashboard_top_aggregates_for_window(&specs, DashboardTopGroup::Model)
            .await?;
        let credentials = self
            .dashboard_top_aggregates_for_window(&specs, DashboardTopGroup::Credential)
            .await?;
        let endpoints = self
            .dashboard_top_aggregates_for_window(&specs, DashboardTopGroup::Endpoint)
            .await?;
        let errors = self
            .dashboard_top_aggregates_for_window(&specs, DashboardTopGroup::Error)
            .await?;
        let models_len = models.items.len();
        let credentials_len = credentials.items.len();
        let endpoints_len = endpoints.items.len();
        let errors_len = errors.items.len();
        Ok((
            now.to_rfc3339(),
            UsageDashboardTop {
                window_key: window_spec.key,
                models: models.items,
                credentials: credentials.items,
                endpoints: endpoints.items,
                errors: errors.items,
                models_total: models.total,
                credentials_total: credentials.total,
                endpoints_total: endpoints.total,
                errors_total: errors.total,
                models_truncated: models.total > models_len,
                credentials_truncated: credentials.total > credentials_len,
                endpoints_truncated: endpoints.total > endpoints_len,
                errors_truncated: errors.total > errors_len,
                order_by: "estimated_cost_usd".to_string(),
                errors_order_by: "error_requests".to_string(),
            },
        ))
    }

    pub async fn dashboard_breakdown_only(
        &self,
        timezone: Option<&str>,
        window_key: &str,
    ) -> anyhow::Result<(
        String,
        String,
        String,
        Vec<UsageBreakdownItem>,
        Vec<UsageBreakdownItem>,
    )> {
        let now = Utc::now();
        let (timezone, offset) = usage_dashboard_timezone(timezone);
        let window_spec = usage_dashboard_window_spec_for_key(now, offset, window_key);
        let specs = [window_spec.clone()];
        let mut status_breakdown = self
            .dashboard_breakdown(&specs, DashboardBreakdownColumn::Status)
            .await?;
        let mut usage_source_breakdown = self
            .dashboard_breakdown(&specs, DashboardBreakdownColumn::UsageSource)
            .await?;
        Ok((
            now.to_rfc3339(),
            timezone,
            window_spec.key.clone(),
            status_breakdown
                .remove(&window_spec.key)
                .unwrap_or_default(),
            usage_source_breakdown
                .remove(&window_spec.key)
                .unwrap_or_default(),
        ))
    }

    pub async fn dashboard_account_billing_only(
        &self,
        timezone: Option<&str>,
        window_key: &str,
    ) -> anyhow::Result<(String, String, String, Vec<UsageAccountBillingByPool>)> {
        let now = Utc::now();
        let (timezone, offset) = usage_dashboard_timezone(timezone);
        let window_spec = usage_dashboard_window_spec_for_key(now, offset, window_key);
        let specs = [window_spec.clone()];
        let mut billing = self.dashboard_account_billing_by_pool(&specs).await?;
        Ok((
            now.to_rfc3339(),
            timezone,
            window_spec.key.clone(),
            billing.remove(&window_spec.key).unwrap_or_default(),
        ))
    }

    pub async fn account_usage_risk(
        &self,
        query: UsageAccountRiskQuery,
        cost_config: UsageAccountRiskCostConfig,
    ) -> anyhow::Result<UsageAccountRiskResponse> {
        self.validate_scoped_coverage(Some(query.from), true)
            .await?;
        if query.from >= query.to {
            anyhow::bail!("账号 usage 风控查询时间范围无效");
        }

        let cost_target_multiplier = if cost_config.cost_floor_enabled {
            1.0 + (cost_config.cost_floor_margin_percent as f64 / 100.0)
        } else {
            1.0
        }
        .max(1.0);

        let mut tx = self.store.pool().begin().await?;
        self.configure_statistics_read(&mut tx).await?;

        let mut builder = account_usage_risk_summary_query(&query, cost_target_multiplier);
        let scoped_sql = self.scoped_sql(builder.sql());
        let arguments = sqlx::Execute::take_arguments(&mut builder.build())
            .map_err(|error| anyhow::anyhow!(error.to_string()))?
            .unwrap_or_default();
        let summary_row = sqlx::query_with::<Postgres, _>(&scoped_sql, arguments)
            .fetch_one(&mut *tx)
            .await?;
        let totals = account_usage_risk_totals_from_row(&summary_row)?;
        let raw_cache = account_usage_risk_cache_stats_from_row(&summary_row, "raw")?;
        let reported_cache = account_usage_risk_cache_stats_from_row(&summary_row, "reported")?;
        let cost = account_usage_risk_cost_stats_from_row(&summary_row)?;

        let mut builder = account_usage_risk_bucket_query(&query, cost_target_multiplier);
        let scoped_sql = self.scoped_sql(builder.sql());
        let arguments = sqlx::Execute::take_arguments(&mut builder.build())
            .map_err(|error| anyhow::anyhow!(error.to_string()))?
            .unwrap_or_default();
        let bucket_rows = sqlx::query_with::<Postgres, _>(&scoped_sql, arguments)
            .fetch_all(&mut *tx)
            .await?;
        let buckets = bucket_rows
            .into_iter()
            .map(account_usage_risk_bucket_from_row)
            .collect::<anyhow::Result<Vec<_>>>()?;

        let mut builder = account_usage_risk_group_query(&query, cost_target_multiplier);
        let scoped_sql = self.scoped_sql(builder.sql());
        let arguments = sqlx::Execute::take_arguments(&mut builder.build())
            .map_err(|error| anyhow::anyhow!(error.to_string()))?
            .unwrap_or_default();
        let group_rows = sqlx::query_with::<Postgres, _>(&scoped_sql, arguments)
            .fetch_all(&mut *tx)
            .await?;
        let mut by_pool = Vec::new();
        let mut by_path = Vec::new();
        let mut by_model = Vec::new();
        for row in group_rows {
            let group_kind: String = row.try_get("group_kind")?;
            let group = account_usage_risk_group_from_row(&row)?;
            match group_kind.as_str() {
                "pool" => by_pool.push(group),
                "path" => by_path.push(group),
                "model" => by_model.push(group),
                _ => {}
            }
        }

        let mut builder = account_usage_risk_sample_query(&query, cost_target_multiplier);
        let scoped_sql = self.scoped_sql(builder.sql());
        let arguments = sqlx::Execute::take_arguments(&mut builder.build())
            .map_err(|error| anyhow::anyhow!(error.to_string()))?
            .unwrap_or_default();
        let sample_rows = sqlx::query_with::<Postgres, _>(&scoped_sql, arguments)
            .fetch_all(&mut *tx)
            .await?;
        let samples = sample_rows
            .into_iter()
            .map(account_usage_risk_sample_from_row)
            .collect::<anyhow::Result<Vec<_>>>()?;

        tx.commit().await?;

        Ok(UsageAccountRiskResponse {
            generated_at: Utc::now().to_rfc3339(),
            timezone: query.timezone.clone(),
            window: UsageAccountRiskWindow {
                key: query.window_key.clone(),
                label: query.window_label.clone(),
                from: query.from.to_rfc3339(),
                to: query.to.to_rfc3339(),
            },
            thresholds: UsageAccountRiskThresholds {
                warning_tokens: query.warning_threshold_tokens,
                critical_tokens: query.critical_threshold_tokens,
                cost_floor_enabled: cost_config.cost_floor_enabled,
                cost_floor_margin_percent: cost_config.cost_floor_margin_percent,
                cost_target_multiplier,
            },
            filters: UsageAccountRiskFilters {
                pool_id: query.pool_id,
                endpoint: query.endpoint.clone(),
                model: query.model.clone(),
                stream: query.stream,
            },
            totals,
            raw_cache,
            reported_cache,
            cost,
            buckets,
            by_pool,
            by_path,
            by_model,
            samples,
        })
    }

    pub(super) async fn dashboard_windows(
        &self,
        specs: &[UsageDashboardWindowSpec],
        high_cache_threshold: i32,
    ) -> anyhow::Result<Vec<UsageDashboardWindow>> {
        self.validate_scoped_windows_coverage(specs).await?;
        if specs.is_empty() {
            return Ok(Vec::new());
        }

        let mut builder = QueryBuilder::<Postgres>::new("");
        push_dashboard_windows_cte(&mut builder, specs);
        push_dashboard_global_segments_cte(&mut builder);
        builder.push(
            r#"
            , rollup AS (
            SELECT
                w.key,
                w.label,
                w.from_at,
                w.to_at,
                COALESCE(SUM(s.requests), 0)::bigint AS total_requests,
                COALESCE(SUM(s.success_requests), 0)::bigint AS success_requests,
                COALESCE(SUM(s.error_requests), 0)::bigint AS error_requests,
                COALESCE(SUM(s.stream_requests), 0)::bigint AS stream_requests,
                COALESCE(SUM(s.non_stream_requests), 0)::bigint AS non_stream_requests,
                COALESCE(SUM(s.total_input_tokens), 0)::bigint AS total_input_tokens,
                COALESCE(SUM(s.billable_input_tokens), 0)::bigint AS billable_input_tokens,
                COALESCE(SUM(s.total_output_tokens), 0)::bigint AS total_output_tokens,
                COALESCE(SUM(s.total_cache_read_input_tokens), 0)::bigint AS total_cache_read_input_tokens,
                COALESCE(SUM(s.total_cache_creation_input_tokens), 0)::bigint AS total_cache_creation_input_tokens,
                COALESCE(SUM(s.total_estimated_cost_usd), 0)::double precision AS total_estimated_cost_usd,
                COALESCE(SUM(
                    CASE
                        WHEN COALESCE(s.total_original_cost_usd, 0) <> 0
                        THEN s.total_original_cost_usd
                        ELSE COALESCE(s.total_estimated_cost_usd, 0)
                    END
                ), 0)::double precision AS total_original_cost_usd,
                COALESCE(SUM(s.priced_requests), 0)::bigint AS priced_requests,
                COALESCE(SUM(s.unpriced_requests), 0)::bigint AS unpriced_requests,
                CASE
                    WHEN COALESCE(SUM(s.duration_ms_count), 0) > 0
                    THEN COALESCE(SUM(s.duration_ms_sum), 0)::double precision
                         / SUM(s.duration_ms_count)::double precision
                    ELSE 0
                END AS average_duration_ms,


                COALESCE(SUM(s.simulated_requests), 0)::bigint AS simulated_requests,
                COALESCE(SUM(s.upstream_metadata_requests), 0)::bigint AS upstream_metadata_requests,
                COALESCE(SUM(s.account_requests), 0)::bigint AS account_requests,
                COALESCE(SUM(s.account_priced_requests), 0)::bigint AS account_priced_requests,
                COALESCE(SUM(s.account_unpriced_requests), 0)::bigint AS account_unpriced_requests,
                COALESCE(SUM(s.account_cost_floor_applied_requests), 0)::bigint AS account_cost_floor_applied_requests,
                COALESCE(SUM(s.account_raw_cost_usd), 0)::double precision AS account_raw_cost_usd,
                COALESCE(SUM(
                    CASE
                        WHEN COALESCE(s.account_shaped_cost_usd, 0) <> 0
                        THEN s.account_shaped_cost_usd
                        ELSE COALESCE(s.account_reported_cost_usd, 0)
                    END
                ), 0)::double precision AS account_shaped_cost_usd,
                COALESCE(SUM(
                    CASE
                        WHEN COALESCE(s.account_uplifted_cost_usd, 0) <> 0
                        THEN s.account_uplifted_cost_usd
                        ELSE COALESCE(s.account_reported_cost_usd, 0)
                    END
                ), 0)::double precision AS account_uplifted_cost_usd,
                COALESCE(SUM(
                    CASE
                        WHEN COALESCE(s.account_profit_usd, 0) <> 0
                        THEN s.account_profit_usd
                        WHEN COALESCE(s.account_reported_cost_usd, 0) <> 0
                          OR COALESCE(s.account_raw_cost_usd, 0) <> 0
                        THEN COALESCE(s.account_reported_cost_usd, 0) - COALESCE(s.account_raw_cost_usd, 0)
                        ELSE 0
                    END
                ), 0)::double precision AS account_profit_usd,
                COALESCE(SUM(s.account_reported_cost_usd), 0)::double precision AS account_reported_cost_usd,
                COALESCE(SUM(s.account_billable_cost_usd), 0)::double precision AS account_billable_cost_usd,
                COALESCE(SUM(s.account_cost_floor_delta_usd), 0)::double precision AS account_cost_floor_delta_usd
            FROM window_bounds w
            LEFT JOIN dashboard_global_segments s ON s.window_key = w.key
            GROUP BY w.key, w.label, w.from_at, w.to_at, w.ord
            ), high_cache_segments AS (
            SELECT
                w.key AS window_key,
                c.requests
            FROM window_bounds w
            JOIN usage_cache_read_rollup_time_buckets c
              ON c.bucket_start >= w.full_from_at
             AND c.bucket_start < w.full_to_at
             AND c.cache_read_input_tokens >=
            "#,
        );
        builder.push_bind(high_cache_threshold);
        builder.push(
            r#"
            UNION ALL
            SELECT
                r.window_key,
                COUNT(*)::bigint AS requests
            FROM window_boundary_records r
            WHERE GREATEST(r.cache_read_input_tokens, 0) >=
            "#,
        );
        builder.push_bind(high_cache_threshold);
        builder.push(
            r#"
            GROUP BY r.window_key
            ), high_cache AS (
            SELECT
                window_key AS key,
                COALESCE(SUM(requests), 0)::bigint AS high_cache_requests
            FROM high_cache_segments
            GROUP BY window_key
            ), duration_count_segments AS (
            SELECT
                w.key AS window_key,
                d.duration_ms,
                d.requests
            FROM window_bounds w
            JOIN usage_duration_rollup_time_buckets d
              ON d.bucket_start >= w.full_from_at
             AND d.bucket_start < w.full_to_at
            UNION ALL
            SELECT
                r.window_key,
                LEAST(r.dashboard_duration_ms, 2147483647)::bigint AS duration_ms,
                COUNT(*)::bigint AS requests
            FROM window_boundary_records r
            GROUP BY r.window_key, LEAST(r.dashboard_duration_ms, 2147483647)
            ), duration_counts AS (
            SELECT
                window_key AS key,
                duration_ms,
                SUM(requests)::numeric AS requests
            FROM duration_count_segments
            GROUP BY window_key, duration_ms
            HAVING SUM(requests) > 0
            ), duration_ranked AS (
            SELECT
                key,
                duration_ms,
                SUM(requests) OVER (
                    PARTITION BY key
                    ORDER BY duration_ms
                    ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW
                ) AS cumulative_requests,
                SUM(requests) OVER (PARTITION BY key) AS total_requests
            FROM duration_counts
            ), duration_p95 AS (
            SELECT
                key,
                MIN(duration_ms)::bigint AS p95_duration_ms
            FROM duration_ranked
            WHERE cumulative_requests::numeric * 100::numeric
                >= total_requests::numeric * 95::numeric
            GROUP BY key
            )
            SELECT
                r.key,
                r.label,
                r.from_at,
                r.to_at,
                r.total_requests,
                r.success_requests,
                r.error_requests,
                r.stream_requests,
                r.non_stream_requests,
                COALESCE(h.high_cache_requests, 0)::bigint AS high_cache_requests,
                r.total_input_tokens,
                r.billable_input_tokens,
                r.total_output_tokens,
                r.total_cache_read_input_tokens,
                r.total_cache_creation_input_tokens,
                r.total_estimated_cost_usd,
                r.total_original_cost_usd,

                r.priced_requests,
                r.unpriced_requests,
                r.average_duration_ms,
                COALESCE(p.p95_duration_ms, 0)::bigint AS p95_duration_ms,


                r.simulated_requests,
                r.upstream_metadata_requests,
                r.account_requests,
                r.account_priced_requests,
                r.account_unpriced_requests,
                r.account_cost_floor_applied_requests,
                r.account_raw_cost_usd,
                r.account_shaped_cost_usd,
                r.account_uplifted_cost_usd,
                r.account_profit_usd,
                r.account_reported_cost_usd,
                r.account_billable_cost_usd,
                r.account_cost_floor_delta_usd
            FROM rollup r
            LEFT JOIN high_cache h ON h.key = r.key
            LEFT JOIN duration_p95 p ON p.key = r.key
            JOIN window_bounds w ON w.key = r.key
            ORDER BY w.ord
            "#,
        );

        let mut tx = self.store.pool().begin().await?;
        self.configure_statistics_read(&mut tx).await?;
        let scoped_sql = self.scoped_sql(builder.sql());
        let arguments = sqlx::Execute::take_arguments(&mut builder.build())
            .map_err(|error| anyhow::anyhow!(error.to_string()))?
            .unwrap_or_default();
        let rows = sqlx::query_with::<Postgres, _>(&scoped_sql, arguments)
            .fetch_all(&mut *tx)
            .await?;
        tx.commit().await?;
        rows.into_iter()
            .map(dashboard_window_from_row)
            .collect::<anyhow::Result<Vec<_>>>()
    }

    pub(super) async fn dashboard_windows_with_basic_fallback(
        &self,
        specs: &[UsageDashboardWindowSpec],
        high_cache_threshold: i32,
    ) -> anyhow::Result<Vec<UsageDashboardWindow>> {
        if self.platform.is_some() {
            return self.dashboard_windows(specs, high_cache_threshold).await;
        }
        match self.dashboard_windows(specs, high_cache_threshold).await {
            Ok(windows) => Ok(windows),
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "usage dashboard 精确窗口聚合失败，降级为基础窗口聚合"
                );
                self.dashboard_windows_basic_from_series(specs).await
            }
        }
    }

    pub(super) async fn dashboard_windows_basic_from_series(
        &self,
        specs: &[UsageDashboardWindowSpec],
    ) -> anyhow::Result<Vec<UsageDashboardWindow>> {
        let points = self.dashboard_series(specs).await?;
        Ok(points
            .into_iter()
            .map(usage_dashboard_window_from_series_point)
            .collect())
    }

    pub(super) async fn populate_dashboard_window_details(
        &self,
        specs: &[UsageDashboardWindowSpec],
        windows: &mut [UsageDashboardWindow],
    ) -> anyhow::Result<()> {
        if specs.is_empty() || windows.is_empty() {
            return Ok(());
        }

        let mut status_breakdown = self
            .dashboard_breakdown(specs, DashboardBreakdownColumn::Status)
            .await?;
        let mut usage_source_breakdown = self
            .dashboard_breakdown(specs, DashboardBreakdownColumn::UsageSource)
            .await?;
        let mut account_billing = self.dashboard_account_billing_by_pool(specs).await?;

        for window in windows {
            window.summary.status_breakdown =
                status_breakdown.remove(&window.key).unwrap_or_default();
            window.summary.usage_source_breakdown = usage_source_breakdown
                .remove(&window.key)
                .unwrap_or_default();
            window.summary.account_billing_by_pool =
                account_billing.remove(&window.key).unwrap_or_default();
        }
        Ok(())
    }

    pub(super) async fn dashboard_breakdown(
        &self,
        specs: &[UsageDashboardWindowSpec],
        column: DashboardBreakdownColumn,
    ) -> anyhow::Result<HashMap<String, Vec<UsageBreakdownItem>>> {
        self.validate_scoped_windows_coverage(specs).await?;
        if specs.is_empty() {
            return Ok(HashMap::new());
        }

        let item_dimension = column.rollup_dimension();
        let mut builder = QueryBuilder::<Postgres>::new("");
        push_dashboard_windows_cte(&mut builder, specs);
        builder.push(
            r#", breakdown_count_segments AS (
            SELECT
                   w.key AS window_key,
                   b.dimension_key AS item_key,
                   b.requests
            FROM window_bounds w
            JOIN usage_rollup_time_buckets b
              ON b.dimension = "#,
        );
        builder.push_bind(item_dimension);
        builder.push(
            r#"
             AND b.bucket_start >= w.full_from_at
             AND b.bucket_start < w.full_to_at
            UNION ALL
            SELECT
                r.window_key,
            "#,
        );
        builder.push(column.detail_column());
        builder.push(
            r#" AS item_key,
                COUNT(*)::bigint AS requests
            FROM window_boundary_records r
            GROUP BY r.window_key, "#,
        );
        builder.push(column.detail_column());
        builder.push(
            r#"
            ), breakdown_counts AS (
            SELECT
                window_key,
                item_key,
                SUM(requests)::bigint AS requests
            FROM breakdown_count_segments
            GROUP BY window_key, item_key
            ), breakdown_totals AS (
            SELECT
                window_key,
                SUM(requests)::bigint AS total_requests
            FROM breakdown_counts
            GROUP BY window_key
            )
            SELECT
                c.window_key,
                c.item_key,
                c.requests,
                COALESCE(t.total_requests, 0)::bigint AS total_requests
            FROM breakdown_counts c
            JOIN breakdown_totals t ON t.window_key = c.window_key
            JOIN window_bounds w ON w.key = c.window_key
            WHERE c.requests > 0
            ORDER BY w.ord, c.requests DESC, c.item_key
            "#,
        );

        let mut tx = self.store.pool().begin().await?;
        self.configure_statistics_read(&mut tx).await?;
        let scoped_sql = self.scoped_sql(builder.sql());
        let arguments = sqlx::Execute::take_arguments(&mut builder.build())
            .map_err(|error| anyhow::anyhow!(error.to_string()))?
            .unwrap_or_default();
        let rows = sqlx::query_with::<Postgres, _>(&scoped_sql, arguments)
            .fetch_all(&mut *tx)
            .await?;
        tx.commit().await?;
        let mut grouped: HashMap<String, Vec<UsageBreakdownItem>> = HashMap::new();
        for row in rows {
            let window_key: String = row.try_get("window_key")?;
            let item_key: String = row.try_get("item_key")?;
            let requests = row_i64_to_usize(&row, "requests")?;
            let total_requests = row_i64_to_usize(&row, "total_requests")?;
            grouped
                .entry(window_key)
                .or_default()
                .push(UsageBreakdownItem {
                    label: column.label(&item_key),
                    key: item_key,
                    requests,
                    ratio: usage_ratio(requests, total_requests),
                });
        }
        Ok(grouped)
    }

    pub(super) async fn dashboard_series(
        &self,
        specs: &[UsageDashboardWindowSpec],
    ) -> anyhow::Result<Vec<UsageSeriesPoint>> {
        self.validate_scoped_windows_coverage(specs).await?;
        if specs.is_empty() {
            return Ok(Vec::new());
        }

        let mut builder = QueryBuilder::<Postgres>::new("");
        push_dashboard_windows_cte(&mut builder, specs);
        push_dashboard_global_segments_cte(&mut builder);
        builder.push(
            r#"
            SELECT
                w.key,
                w.label,
                w.from_at,
                w.to_at,
                COALESCE(SUM(s.requests), 0)::bigint AS requests,
                COALESCE(SUM(s.success_requests), 0)::bigint AS success_requests,
                COALESCE(SUM(s.error_requests), 0)::bigint AS error_requests,
                COALESCE(SUM(s.total_input_tokens), 0)::bigint AS total_input_tokens,
                COALESCE(SUM(s.billable_input_tokens), 0)::bigint AS billable_input_tokens,
                COALESCE(SUM(s.total_output_tokens), 0)::bigint AS total_output_tokens,
                COALESCE(SUM(s.total_estimated_cost_usd), 0)::double precision AS total_estimated_cost_usd,
                COALESCE(SUM(
                    CASE
                        WHEN COALESCE(s.total_original_cost_usd, 0) <> 0
                        THEN s.total_original_cost_usd
                        ELSE COALESCE(s.total_estimated_cost_usd, 0)
                    END
                ), 0)::double precision AS total_original_cost_usd
            FROM window_bounds w
            LEFT JOIN dashboard_global_segments s ON s.window_key = w.key
            GROUP BY w.key, w.label, w.from_at, w.to_at, w.ord
            ORDER BY w.ord
            "#,
        );
        let mut tx = self.store.pool().begin().await?;
        self.configure_statistics_read(&mut tx).await?;
        let scoped_sql = self.scoped_sql(builder.sql());
        let arguments = sqlx::Execute::take_arguments(&mut builder.build())
            .map_err(|error| anyhow::anyhow!(error.to_string()))?
            .unwrap_or_default();
        let rows = sqlx::query_with::<Postgres, _>(&scoped_sql, arguments)
            .fetch_all(&mut *tx)
            .await?;
        tx.commit().await?;
        rows.into_iter()
            .map(series_point_from_row)
            .collect::<anyhow::Result<Vec<_>>>()
    }

    pub(super) async fn dashboard_account_billing_by_pool(
        &self,
        specs: &[UsageDashboardWindowSpec],
    ) -> anyhow::Result<HashMap<String, Vec<UsageAccountBillingByPool>>> {
        self.validate_scoped_windows_coverage(specs).await?;
        if specs.is_empty() {
            return Ok(HashMap::new());
        }

        let mut builder = QueryBuilder::<Postgres>::new("");
        push_dashboard_windows_cte(&mut builder, specs);
        push_dashboard_account_segments_cte(&mut builder);
        builder.push(
            r#"
            SELECT
                w.key AS window_key,
                s.pool_id,
                NULLIF(MAX(s.pool_name), '') AS pool_name,
                COALESCE(SUM(s.account_requests), 0)::bigint AS requests,
                COALESCE(SUM(s.account_priced_requests), 0)::bigint AS priced_requests,
                COALESCE(SUM(s.account_unpriced_requests), 0)::bigint AS unpriced_requests,
                COALESCE(SUM(s.account_cost_floor_applied_requests), 0)::bigint AS cost_floor_applied_requests,
                COALESCE(SUM(s.account_raw_cost_usd), 0)::double precision AS raw_cost_usd,
                COALESCE(SUM(
                    CASE
                        WHEN COALESCE(s.account_shaped_cost_usd, 0) <> 0
                        THEN s.account_shaped_cost_usd
                        ELSE COALESCE(s.account_reported_cost_usd, 0)
                    END
                ), 0)::double precision AS shaped_cost_usd,
                COALESCE(SUM(
                    CASE
                        WHEN COALESCE(s.account_uplifted_cost_usd, 0) <> 0
                        THEN s.account_uplifted_cost_usd
                        ELSE COALESCE(s.account_reported_cost_usd, 0)
                    END
                ), 0)::double precision AS uplifted_cost_usd,
                COALESCE(SUM(
                    CASE
                        WHEN COALESCE(s.account_profit_usd, 0) <> 0
                        THEN s.account_profit_usd
                        WHEN COALESCE(s.account_reported_cost_usd, 0) <> 0
                          OR COALESCE(s.account_raw_cost_usd, 0) <> 0
                        THEN COALESCE(s.account_reported_cost_usd, 0) - COALESCE(s.account_raw_cost_usd, 0)
                        ELSE 0
                    END
                ), 0)::double precision AS profit_usd,
                COALESCE(SUM(s.account_reported_cost_usd), 0)::double precision AS reported_cost_usd,
                COALESCE(SUM(s.account_billable_cost_usd), 0)::double precision AS billable_cost_usd,
                COALESCE(SUM(s.account_cost_floor_delta_usd), 0)::double precision AS cost_floor_delta_usd
            FROM window_bounds w
            JOIN dashboard_account_segments s ON s.window_key = w.key
            GROUP BY w.key, w.ord, s.pool_id
            HAVING COALESCE(SUM(s.account_requests), 0) > 0
            ORDER BY w.ord, uplifted_cost_usd DESC, requests DESC, pool_id
            "#,
        );

        let mut tx = self.store.pool().begin().await?;
        self.configure_statistics_read(&mut tx).await?;
        let scoped_sql = self.scoped_sql(builder.sql());
        let arguments = sqlx::Execute::take_arguments(&mut builder.build())
            .map_err(|error| anyhow::anyhow!(error.to_string()))?
            .unwrap_or_default();
        let rows = sqlx::query_with::<Postgres, _>(&scoped_sql, arguments)
            .fetch_all(&mut *tx)
            .await?;
        tx.commit().await?;
        let mut grouped: HashMap<String, Vec<UsageAccountBillingByPool>> = HashMap::new();
        for row in rows {
            let window_key: String = row.try_get("window_key")?;
            let pool_key: String = row.try_get("pool_id")?;
            let pool_name = row
                .try_get::<Option<String>, _>("pool_name")?
                .filter(|value| !value.trim().is_empty())
                .unwrap_or_else(|| format!("#{}", pool_key));
            grouped
                .entry(window_key)
                .or_default()
                .push(UsageAccountBillingByPool {
                    pool_id: pool_key.parse::<u64>().unwrap_or(0),
                    pool_name,
                    requests: row_i64_to_usize(&row, "requests")?,
                    priced_requests: row_i64_to_usize(&row, "priced_requests")?,
                    unpriced_requests: row_i64_to_usize(&row, "unpriced_requests")?,
                    cost_floor_applied_requests: row_i64_to_usize(
                        &row,
                        "cost_floor_applied_requests",
                    )?,
                    raw_cost_usd: row.try_get("raw_cost_usd")?,
                    shaped_cost_usd: row.try_get("shaped_cost_usd")?,
                    uplifted_cost_usd: row.try_get("uplifted_cost_usd")?,
                    profit_usd: row.try_get("profit_usd")?,
                    reported_cost_usd: row.try_get("reported_cost_usd")?,
                    billable_cost_usd: row.try_get("billable_cost_usd")?,
                    cost_floor_delta_usd: row.try_get("cost_floor_delta_usd")?,
                });
        }
        Ok(grouped)
    }

    pub(super) async fn dashboard_top_aggregates(
        &self,
        group: DashboardTopGroup,
    ) -> anyhow::Result<DashboardTopAggregateResult> {
        self.validate_scoped_coverage(None, false).await?;
        let mut builder = QueryBuilder::<Postgres>::new(
            r#"
            SELECT
                dimension_key AS key,
                NULLIF(dimension_label, '') AS label,
                requests::bigint AS requests,
                error_requests::bigint AS error_requests,
                total_input_tokens::bigint AS total_input_tokens,
                billable_input_tokens::bigint AS billable_input_tokens,
                total_output_tokens::bigint AS total_output_tokens,
                total_cache_read_input_tokens::bigint AS total_cache_read_input_tokens,
                total_cache_creation_input_tokens::bigint AS total_cache_creation_input_tokens,
                total_estimated_cost_usd::double precision AS total_estimated_cost_usd,
                CASE
                    WHEN COALESCE(total_original_cost_usd, 0) <> 0
                    THEN total_original_cost_usd
                    ELSE COALESCE(total_estimated_cost_usd, 0)
                END::double precision AS total_original_cost_usd,


                COUNT(*) OVER()::bigint AS total_dimension_count
            FROM usage_rollup_totals
            WHERE dimension = "#,
        );
        builder.push_bind(group.rollup_dimension());
        builder.push(group.rollup_extra_where());
        builder.push(" AND requests > 0 ");
        let order_by = if matches!(group, DashboardTopGroup::Error) {
            " ORDER BY error_requests DESC, requests DESC, total_estimated_cost_usd DESC, key LIMIT 10"
        } else {
            " ORDER BY total_estimated_cost_usd DESC, requests DESC, total_input_tokens DESC, key LIMIT 10"
        };
        builder.push(order_by);

        let mut tx = self.store.pool().begin().await?;
        self.configure_statistics_read(&mut tx).await?;
        let scoped_sql = self.scoped_sql(builder.sql());
        let arguments = sqlx::Execute::take_arguments(&mut builder.build())
            .map_err(|error| anyhow::anyhow!(error.to_string()))?
            .unwrap_or_default();
        let rows = sqlx::query_with::<Postgres, _>(&scoped_sql, arguments)
            .fetch_all(&mut *tx)
            .await?;
        tx.commit().await?;
        let total = rows
            .first()
            .map(|row| row_i64_to_usize(row, "total_dimension_count"))
            .transpose()?
            .unwrap_or(0);
        let items = rows
            .into_iter()
            .map(usage_top_aggregate_from_row)
            .collect::<anyhow::Result<Vec<_>>>()?;
        Ok(DashboardTopAggregateResult { items, total })
    }

    pub(super) async fn dashboard_top_aggregates_for_window(
        &self,
        specs: &[UsageDashboardWindowSpec],
        group: DashboardTopGroup,
    ) -> anyhow::Result<DashboardTopAggregateResult> {
        self.validate_scoped_windows_coverage(specs).await?;
        if specs.is_empty() {
            return Ok(DashboardTopAggregateResult {
                items: Vec::new(),
                total: 0,
            });
        }

        let item_dimension = group.rollup_dimension();
        let mut builder = QueryBuilder::<Postgres>::new("");
        push_dashboard_windows_cte(&mut builder, specs);
        builder.push(
            r#", top_metric_segments AS (
            SELECT
                w.key AS window_key,
                b.dimension_key AS item_key,
                NULLIF(BTRIM(b.dimension_label), '') AS item_label,
                b.requests,
                b.error_requests,
                b.total_input_tokens,
                b.billable_input_tokens,
                b.total_output_tokens,
                b.total_cache_read_input_tokens,
                b.total_cache_creation_input_tokens,
                b.total_estimated_cost_usd,
                CASE
                    WHEN COALESCE(b.total_original_cost_usd, 0) <> 0
                    THEN b.total_original_cost_usd
                    ELSE COALESCE(b.total_estimated_cost_usd, 0)
                END::double precision AS total_original_cost_usd
            FROM window_bounds w
            JOIN usage_rollup_time_buckets b
              ON b.dimension = "#,
        );
        builder.push_bind(item_dimension);
        builder.push(
            r#"
             AND b.bucket_start >= w.full_from_at
             AND b.bucket_start < w.full_to_at
            UNION ALL
            SELECT
                r.window_key,
            "#,
        );
        builder.push(group.detail_key_column());
        builder.push(
            r#" AS item_key,
            "#,
        );
        builder.push(group.detail_label_column());
        builder.push(
            r#" AS item_label,
                COUNT(*)::bigint AS requests,
                COUNT(*) FILTER (WHERE r.status <> 'success')::bigint AS error_requests,
                COALESCE(SUM(r.total_input_tokens), 0)::bigint AS total_input_tokens,
                COALESCE(SUM(r.billable_input_tokens), 0)::bigint AS billable_input_tokens,
                COALESCE(SUM(r.output_tokens), 0)::bigint AS total_output_tokens,
                COALESCE(SUM(r.cache_read_input_tokens), 0)::bigint AS total_cache_read_input_tokens,
                COALESCE(SUM(r.cache_creation_input_tokens), 0)::bigint AS total_cache_creation_input_tokens,
                COALESCE(SUM(r.estimated_cost_usd), 0)::double precision AS total_estimated_cost_usd,
                COALESCE(SUM(
                    CASE
                        WHEN COALESCE(r.original_cost_usd, 0) <> 0
                        THEN r.original_cost_usd
                        ELSE COALESCE(r.estimated_cost_usd, 0)
                    END
                ), 0)::double precision AS total_original_cost_usd
            FROM window_boundary_records r
            "#,
        );
        if let Some(filter) = group.detail_filter() {
            builder.push(" WHERE ");
            builder.push(filter);
        }
        builder.push(" GROUP BY r.window_key, ");
        builder.push(group.detail_key_column());
        builder.push(", ");
        builder.push(group.detail_label_column());
        builder.push(
            r#"
            ), top_metric_totals AS (
            SELECT
                item_key AS key,
                NULLIF(MAX(item_label), '') AS label,
                SUM(requests)::bigint AS requests,
                SUM(error_requests)::bigint AS error_requests,
                SUM(total_input_tokens)::bigint AS total_input_tokens,
                SUM(billable_input_tokens)::bigint AS billable_input_tokens,
                SUM(total_output_tokens)::bigint AS total_output_tokens,
                SUM(total_cache_read_input_tokens)::bigint AS total_cache_read_input_tokens,
                SUM(total_cache_creation_input_tokens)::bigint AS total_cache_creation_input_tokens,
                SUM(total_estimated_cost_usd)::double precision AS total_estimated_cost_usd,
                SUM(total_original_cost_usd)::double precision AS total_original_cost_usd
            FROM top_metric_segments
            GROUP BY item_key
            )
            SELECT
                key,
                label,
                requests,
                error_requests,
                total_input_tokens,
                billable_input_tokens,
                total_output_tokens,
                total_cache_read_input_tokens,
                total_cache_creation_input_tokens,
                total_estimated_cost_usd,
                total_original_cost_usd,

                COUNT(*) OVER()::bigint AS total_dimension_count
            FROM top_metric_totals
            WHERE requests > 0
            ORDER BY
                "#,
        );
        if matches!(group, DashboardTopGroup::Error) {
            builder.push(
                r#"error_requests DESC, requests DESC, total_estimated_cost_usd DESC, key
            LIMIT 10
            "#,
            );
        } else {
            builder.push(
                r#"total_estimated_cost_usd DESC, requests DESC, total_input_tokens DESC, key
            LIMIT 10
            "#,
            );
        }

        let mut tx = self.store.pool().begin().await?;
        self.configure_statistics_read(&mut tx).await?;
        let scoped_sql = self.scoped_sql(builder.sql());
        let arguments = sqlx::Execute::take_arguments(&mut builder.build())
            .map_err(|error| anyhow::anyhow!(error.to_string()))?
            .unwrap_or_default();
        let rows = sqlx::query_with::<Postgres, _>(&scoped_sql, arguments)
            .fetch_all(&mut *tx)
            .await?;
        tx.commit().await?;
        let total = rows
            .first()
            .map(|row| row_i64_to_usize(row, "total_dimension_count"))
            .transpose()?
            .unwrap_or(0);
        let items = rows
            .into_iter()
            .map(usage_top_aggregate_from_row)
            .collect::<anyhow::Result<Vec<_>>>()?;
        Ok(DashboardTopAggregateResult { items, total })
    }

    pub(super) async fn top_conversation_aggregates(&self) -> anyhow::Result<Vec<UsageAggregate>> {
        let mut tx = self.store.pool().begin().await?;
        self.configure_statistics_read(&mut tx).await?;
        let rows = sqlx::query(&self.scoped_sql(
            r#"
            SELECT
                dimension_key AS key,
                NULLIF(dimension_label, '') AS label,
                requests,
                total_cache_read_input_tokens AS cache_read_input_tokens,
                total_cache_creation_input_tokens AS cache_creation_input_tokens,
                total_estimated_cost_usd AS estimated_cost_usd,
                CASE
                    WHEN COALESCE(total_original_cost_usd, 0) <> 0
                    THEN total_original_cost_usd
                    ELSE COALESCE(total_estimated_cost_usd, 0)
                END AS original_cost_usd
            FROM usage_rollup_totals
            WHERE dimension = 'conversation' AND requests > 0
            ORDER BY estimated_cost_usd DESC, requests DESC, cache_read_input_tokens DESC
            LIMIT 10
            "#,
        ))
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        rows.into_iter().map(usage_aggregate_from_row).collect()
    }

    pub(super) async fn load_matching(
        &self,
        query: UsageRecordQuery,
        offset: usize,
        limit: usize,
    ) -> anyhow::Result<Vec<UsageRecord>> {
        let mut builder = QueryBuilder::<Postgres>::new("SELECT platform, data FROM usage_records");
        push_usage_filters(&mut builder, &query);
        builder.push(" ORDER BY created_at DESC, id DESC OFFSET ");
        builder.push_bind(usize_to_i64(offset));
        builder.push(" LIMIT ");
        builder.push_bind(usize_to_i64(limit));

        let rows = builder.build().fetch_all(self.store.pool()).await?;
        let mut records = Vec::with_capacity(rows.len());
        for row in rows {
            let value: serde_json::Value = row.try_get("data")?;
            let mut record: UsageRecord = serde_json::from_value(value)?;
            record.platform = serde_json::from_value(row.try_get::<String, _>("platform")?.into())?;
            apply_usage_record_legacy_cost_compatibility(&mut record);
            records.push(record);
        }
        Ok(records)
    }

    pub(super) async fn count_matching(&self, query: UsageRecordQuery) -> anyhow::Result<usize> {
        let mut builder =
            QueryBuilder::<Postgres>::new("SELECT COUNT(*)::bigint AS count FROM usage_records");
        push_usage_filters(&mut builder, &query);
        let row = builder.build().fetch_one(self.store.pool()).await?;
        row_i64_to_usize(&row, "count")
    }
}

pub(super) fn account_usage_risk_summary_query<'a>(
    query: &'a UsageAccountRiskQuery,
    cost_target_multiplier: f64,
) -> QueryBuilder<'a, Postgres> {
    let mut builder = QueryBuilder::<Postgres>::new("");
    push_account_usage_risk_scored_cte(&mut builder, query, cost_target_multiplier);
    builder.push(
        r#"
        SELECT
            COUNT(*)::bigint AS records,
            COUNT(*) FILTER (WHERE status = 'success')::bigint AS success_records,
            COUNT(*) FILTER (WHERE status <> 'success')::bigint AS error_records,
            COUNT(*) FILTER (WHERE stream)::bigint AS stream_records,
            COUNT(*) FILTER (WHERE NOT stream)::bigint AS non_stream_records,
            COUNT(*) FILTER (WHERE pricing_available)::bigint AS priced_records,
            COUNT(*) FILTER (WHERE NOT pricing_available)::bigint AS unpriced_records,
            COUNT(*) FILTER (WHERE raw_usage_present)::bigint AS raw_usage_records,
            COUNT(*) FILTER (WHERE reported_usage_present)::bigint AS reported_usage_records,
            COUNT(*) FILTER (WHERE NOT account_billing_present)::bigint
                AS missing_account_billing_records,
            COUNT(*) FILTER (WHERE reported_output_tokens = 0)::bigint AS output_zero_records,

            COALESCE(MIN(raw_cache_read_input_tokens), 0)::bigint AS raw_min_read_tokens,
            COALESCE(MAX(raw_cache_read_input_tokens), 0)::bigint AS raw_max_read_tokens,
            COALESCE(AVG(raw_cache_read_input_tokens), 0)::double precision
                AS raw_avg_read_tokens,
            COALESCE(SUM(raw_cache_read_input_tokens), 0)::bigint AS raw_total_read_tokens,
            COALESCE(MIN(raw_cache_creation_input_tokens), 0)::bigint AS raw_min_write_tokens,
            COALESCE(MAX(raw_cache_creation_input_tokens), 0)::bigint AS raw_max_write_tokens,
            COALESCE(AVG(raw_cache_creation_input_tokens), 0)::double precision
                AS raw_avg_write_tokens,
            COALESCE(SUM(raw_cache_creation_input_tokens), 0)::bigint
                AS raw_total_write_tokens,
            COUNT(*) FILTER (WHERE raw_cache_read_input_tokens >= warning_threshold)::bigint
                AS raw_read_warning_count,
            COUNT(*) FILTER (WHERE raw_cache_creation_input_tokens >= warning_threshold)::bigint
                AS raw_write_warning_count,
            COUNT(*) FILTER (
                WHERE raw_cache_read_input_tokens >= warning_threshold
                   OR raw_cache_creation_input_tokens >= warning_threshold
            )::bigint AS raw_either_warning_count,
            COUNT(*) FILTER (WHERE raw_cache_read_input_tokens >= critical_threshold)::bigint
                AS raw_read_critical_count,
            COUNT(*) FILTER (WHERE raw_cache_creation_input_tokens >= critical_threshold)::bigint
                AS raw_write_critical_count,
            COUNT(*) FILTER (
                WHERE raw_cache_read_input_tokens >= critical_threshold
                   OR raw_cache_creation_input_tokens >= critical_threshold
            )::bigint AS raw_either_critical_count,

            COALESCE(MIN(reported_cache_read_input_tokens), 0)::bigint
                AS reported_min_read_tokens,
            COALESCE(MAX(reported_cache_read_input_tokens), 0)::bigint
                AS reported_max_read_tokens,
            COALESCE(AVG(reported_cache_read_input_tokens), 0)::double precision
                AS reported_avg_read_tokens,
            COALESCE(SUM(reported_cache_read_input_tokens), 0)::bigint
                AS reported_total_read_tokens,
            COALESCE(MIN(reported_cache_creation_input_tokens), 0)::bigint
                AS reported_min_write_tokens,
            COALESCE(MAX(reported_cache_creation_input_tokens), 0)::bigint
                AS reported_max_write_tokens,
            COALESCE(AVG(reported_cache_creation_input_tokens), 0)::double precision
                AS reported_avg_write_tokens,
            COALESCE(SUM(reported_cache_creation_input_tokens), 0)::bigint
                AS reported_total_write_tokens,
            COUNT(*) FILTER (WHERE reported_cache_read_input_tokens >= warning_threshold)::bigint
                AS reported_read_warning_count,
            COUNT(*) FILTER (
                WHERE reported_cache_creation_input_tokens >= warning_threshold
            )::bigint AS reported_write_warning_count,
            COUNT(*) FILTER (
                WHERE reported_cache_read_input_tokens >= warning_threshold
                   OR reported_cache_creation_input_tokens >= warning_threshold
            )::bigint AS reported_either_warning_count,
            COUNT(*) FILTER (WHERE reported_cache_read_input_tokens >= critical_threshold)::bigint
                AS reported_read_critical_count,
            COUNT(*) FILTER (
                WHERE reported_cache_creation_input_tokens >= critical_threshold
            )::bigint AS reported_write_critical_count,
            COUNT(*) FILTER (
                WHERE reported_cache_read_input_tokens >= critical_threshold
                   OR reported_cache_creation_input_tokens >= critical_threshold
            )::bigint AS reported_either_critical_count,

            COALESCE(SUM(raw_cost_usd), 0)::double precision AS raw_cost_usd,
            COALESCE(SUM(reported_cost_usd), 0)::double precision AS reported_cost_usd,
            COALESCE(SUM(target_cost_usd), 0)::double precision AS target_cost_usd,
            COALESCE(SUM(reported_cost_usd - raw_cost_usd), 0)::double precision AS profit_usd,
            COALESCE(SUM(loss_usd), 0)::double precision AS total_loss_usd,
            COALESCE(SUM(target_gap_usd), 0)::double precision AS total_target_gap_usd,
            COALESCE(MAX(loss_usd), 0)::double precision AS max_loss_usd,
            COALESCE(MAX(target_gap_usd), 0)::double precision AS max_target_gap_usd,
            COALESCE(MAX(raw_cost_usd), 0)::double precision AS max_raw_cost_usd,
            COALESCE(MAX(reported_cost_usd), 0)::double precision AS max_reported_cost_usd,
            COUNT(*) FILTER (WHERE raw_cost_usd > 0 AND reported_cost_usd < raw_cost_usd)
                ::bigint AS below_raw_count,
            COUNT(*) FILTER (WHERE target_cost_usd > 0 AND reported_cost_usd < target_cost_usd)
                ::bigint AS below_target_count,
            COUNT(*) FILTER (WHERE cost_floor_applied)::bigint AS cost_floor_applied_records,
            MIN(cost_ratio) FILTER (WHERE cost_ratio IS NOT NULL) AS min_cost_ratio,
            AVG(cost_ratio) FILTER (WHERE cost_ratio IS NOT NULL) AS avg_cost_ratio,
            MAX(cost_ratio) FILTER (WHERE cost_ratio IS NOT NULL) AS max_cost_ratio
        FROM scored_records
        "#,
    );
    builder
}

pub(super) fn account_usage_risk_bucket_query<'a>(
    query: &'a UsageAccountRiskQuery,
    cost_target_multiplier: f64,
) -> QueryBuilder<'a, Postgres> {
    let mut builder = QueryBuilder::<Postgres>::new("");
    push_account_usage_risk_scored_cte(&mut builder, query, cost_target_multiplier);
    builder.push(
        r#"
        , buckets(key, label, min_tokens, max_tokens, ord) AS (
            VALUES
                ('zero', '0', 0::bigint, 0::bigint, 1),
                ('1_10k', '1-10K', 1::bigint, 10000::bigint, 2),
                ('10_100k', '10K-100K', 10001::bigint, 100000::bigint, 3),
                ('100_300k', '100K-300K', 100001::bigint, 300000::bigint, 4),
                ('300_600k', '300K-600K', 300001::bigint, 600000::bigint, 5),
                ('600_800k', '600K-800K', 600001::bigint, 799999::bigint, 6),
                ('800k_1m', '800K-1M', 800000::bigint, 999999::bigint, 7),
                ('gte_1m', '>=1M', 1000000::bigint, NULL::bigint, 8)
        )
        SELECT
            b.key,
            b.label,
            b.min_tokens,
            b.max_tokens,
            COUNT(*) FILTER (
                WHERE (b.max_tokens IS NULL AND raw_cache_read_input_tokens >= b.min_tokens)
                   OR (b.max_tokens IS NOT NULL
                       AND raw_cache_read_input_tokens >= b.min_tokens
                       AND raw_cache_read_input_tokens <= b.max_tokens)
            )::bigint AS raw_read_count,
            COUNT(*) FILTER (
                WHERE (b.max_tokens IS NULL AND raw_cache_creation_input_tokens >= b.min_tokens)
                   OR (b.max_tokens IS NOT NULL
                       AND raw_cache_creation_input_tokens >= b.min_tokens
                       AND raw_cache_creation_input_tokens <= b.max_tokens)
            )::bigint AS raw_write_count,
            COUNT(*) FILTER (
                WHERE (b.max_tokens IS NULL AND reported_cache_read_input_tokens >= b.min_tokens)
                   OR (b.max_tokens IS NOT NULL
                       AND reported_cache_read_input_tokens >= b.min_tokens
                       AND reported_cache_read_input_tokens <= b.max_tokens)
            )::bigint AS reported_read_count,
            COUNT(*) FILTER (
                WHERE (b.max_tokens IS NULL AND reported_cache_creation_input_tokens >= b.min_tokens)
                   OR (b.max_tokens IS NOT NULL
                       AND reported_cache_creation_input_tokens >= b.min_tokens
                       AND reported_cache_creation_input_tokens <= b.max_tokens)
            )::bigint AS reported_write_count
        FROM buckets b
        LEFT JOIN scored_records ON true
        GROUP BY b.key, b.label, b.min_tokens, b.max_tokens, b.ord
        ORDER BY b.ord
        "#,
    );
    builder
}

pub(super) fn account_usage_risk_group_query<'a>(
    query: &'a UsageAccountRiskQuery,
    cost_target_multiplier: f64,
) -> QueryBuilder<'a, Postgres> {
    let mut builder = QueryBuilder::<Postgres>::new("");
    push_account_usage_risk_scored_cte(&mut builder, query, cost_target_multiplier);
    builder.push(
        r#"
        , group_rows AS (
            SELECT
                'pool' AS group_kind,
                COALESCE(account_id_text, 'unknown') AS group_key,
                COALESCE(
                    account_name,
                    CASE
                        WHEN account_id_text IS NOT NULL THEN '#' || account_id_text
                        ELSE '未知账号'
                    END
                ) AS group_label,
                status,
                has_warning_risk,
                has_critical_risk,
                reported_output_tokens,
                raw_cache_read_input_tokens,
                raw_cache_creation_input_tokens,
                reported_cache_read_input_tokens,
                reported_cache_creation_input_tokens,
                raw_cost_usd,
                reported_cost_usd,
                target_cost_usd,
                loss_usd,
                target_gap_usd
            FROM scored_records

            UNION ALL

            SELECT
                'path' AS group_kind,
                endpoint AS group_key,
                endpoint AS group_label,
                status,
                has_warning_risk,
                has_critical_risk,
                reported_output_tokens,
                raw_cache_read_input_tokens,
                raw_cache_creation_input_tokens,
                reported_cache_read_input_tokens,
                reported_cache_creation_input_tokens,
                raw_cost_usd,
                reported_cost_usd,
                target_cost_usd,
                loss_usd,
                target_gap_usd
            FROM scored_records

            UNION ALL

            SELECT
                'model' AS group_kind,
                COALESCE(pricing_model, model, 'unknown') AS group_key,
                COALESCE(pricing_model, model, 'unknown') AS group_label,
                status,
                has_warning_risk,
                has_critical_risk,
                reported_output_tokens,
                raw_cache_read_input_tokens,
                raw_cache_creation_input_tokens,
                reported_cache_read_input_tokens,
                reported_cache_creation_input_tokens,
                raw_cost_usd,
                reported_cost_usd,
                target_cost_usd,
                loss_usd,
                target_gap_usd
            FROM scored_records
        ), grouped AS (
            SELECT
                group_kind,
                group_key,
                group_label,
                COUNT(*)::bigint AS records,
                COUNT(*) FILTER (WHERE status = 'success')::bigint AS success_records,
                COUNT(*) FILTER (WHERE has_warning_risk)::bigint AS warning_records,
                COUNT(*) FILTER (WHERE has_critical_risk)::bigint AS critical_records,
                COUNT(*) FILTER (WHERE reported_output_tokens = 0)::bigint AS output_zero_records,
                COALESCE(MAX(raw_cache_read_input_tokens), 0)::bigint AS raw_read_max,
                COALESCE(MAX(raw_cache_creation_input_tokens), 0)::bigint AS raw_write_max,
                COALESCE(MAX(reported_cache_read_input_tokens), 0)::bigint AS reported_read_max,
                COALESCE(MAX(reported_cache_creation_input_tokens), 0)::bigint AS reported_write_max,
                COALESCE(SUM(raw_cost_usd), 0)::double precision AS raw_cost_usd,
                COALESCE(SUM(reported_cost_usd), 0)::double precision AS reported_cost_usd,
                COALESCE(SUM(target_cost_usd), 0)::double precision AS target_cost_usd,
                COALESCE(SUM(reported_cost_usd - raw_cost_usd), 0)::double precision AS profit_usd,
                COALESCE(SUM(loss_usd), 0)::double precision AS total_loss_usd,
                COALESCE(SUM(target_gap_usd), 0)::double precision AS total_target_gap_usd,
                COUNT(*) FILTER (WHERE raw_cost_usd > 0 AND reported_cost_usd < raw_cost_usd)
                    ::bigint AS below_raw_count,
                COUNT(*) FILTER (
                    WHERE target_cost_usd > 0 AND reported_cost_usd < target_cost_usd
                )::bigint AS below_target_count
            FROM group_rows
            GROUP BY group_kind, group_key, group_label
        ), ranked AS (
            SELECT
                *,
                row_number() OVER (
                    PARTITION BY group_kind
                    ORDER BY critical_records DESC,
                             warning_records DESC,
                             total_target_gap_usd DESC,
                             GREATEST(raw_read_max, raw_write_max, reported_read_max, reported_write_max) DESC,
                             records DESC,
                             group_key ASC
                ) AS rn
            FROM grouped
        )
        SELECT *
        FROM ranked
        WHERE rn <= 20
        ORDER BY group_kind, rn
        "#,
    );
    builder
}

pub(super) fn account_usage_risk_sample_query<'a>(
    query: &'a UsageAccountRiskQuery,
    cost_target_multiplier: f64,
) -> QueryBuilder<'a, Postgres> {
    let mut builder = QueryBuilder::<Postgres>::new("");
    push_account_usage_risk_scored_cte(&mut builder, query, cost_target_multiplier);
    builder.push(
        r#"
        SELECT
            id,
            created_at,
            endpoint,
            stream,
            model,
            status,
            account_id_text,
            account_name,
            pricing_model,
            usage_projection_mode,
            account_billing_present,
            cost_floor_applied,
            raw_input_tokens,
            raw_output_tokens,
            raw_cache_read_input_tokens,
            raw_cache_creation_input_tokens,
            reported_input_tokens,
            reported_output_tokens,
            reported_cache_read_input_tokens,
            reported_cache_creation_input_tokens,
            raw_cost_usd,
            reported_cost_usd,
            target_cost_usd,
            loss_usd,
            target_gap_usd,
            cost_ratio,
            array_remove(ARRAY[
                CASE WHEN NOT account_billing_present THEN 'missing_account_billing' END,
                CASE WHEN reported_output_tokens = 0 THEN 'output_zero' END,
                CASE
                    WHEN raw_cache_read_input_tokens >= critical_threshold
                      OR raw_cache_creation_input_tokens >= critical_threshold
                    THEN 'raw_cache_critical'
                END,
                CASE
                    WHEN reported_cache_read_input_tokens >= critical_threshold
                      OR reported_cache_creation_input_tokens >= critical_threshold
                    THEN 'reported_cache_critical'
                END,
                CASE
                    WHEN raw_cache_read_input_tokens >= warning_threshold
                      OR raw_cache_creation_input_tokens >= warning_threshold
                    THEN 'raw_cache_warning'
                END,
                CASE
                    WHEN reported_cache_read_input_tokens >= warning_threshold
                      OR reported_cache_creation_input_tokens >= warning_threshold
                    THEN 'reported_cache_warning'
                END,
                CASE WHEN raw_cost_usd > 0 AND reported_cost_usd < raw_cost_usd THEN 'below_raw_cost' END,
                CASE
                    WHEN target_cost_usd > 0 AND reported_cost_usd < target_cost_usd
                    THEN 'below_target_cost'
                END
            ], NULL)::text[] AS risk_reasons
        FROM scored_records
        ORDER BY
            has_critical_risk DESC,
            has_warning_risk DESC,
            target_gap_usd DESC,
            loss_usd DESC,
            GREATEST(
                raw_cache_read_input_tokens,
                raw_cache_creation_input_tokens,
                reported_cache_read_input_tokens,
                reported_cache_creation_input_tokens
            ) DESC,
            created_at DESC,
            id DESC
        LIMIT "#,
    );
    builder.push_bind(usize_to_i64(query.limit));
    builder
}

pub(super) fn push_account_usage_risk_scored_cte<'a>(
    builder: &mut QueryBuilder<'a, Postgres>,
    query: &'a UsageAccountRiskQuery,
    cost_target_multiplier: f64,
) {
    builder.push(
        r#"
        WITH risk_records AS (
            SELECT
                records.id,
                records.created_at,
                records.endpoint,
                records.stream,
                records.model,
                records.status,
                records.pricing_available,
                NULLIF(records.data->>'accountId', '') AS account_id_text,
                NULLIF(BTRIM(records.data->>'accountName'), '') AS account_name,
                COALESCE(
                    NULLIF(BTRIM(records.data #>> '{accountBilling,pricingModel}'), ''),
                    NULLIF(BTRIM(records.pricing_model), '')
                ) AS pricing_model,
                NULLIF(BTRIM(records.data #>> '{accountBilling,usageProjectionMode}'), '')
                    AS usage_projection_mode,
                COALESCE(jsonb_typeof(records.data->'accountBilling') = 'object', false)
                    AS account_billing_present,
                COALESCE(
                    jsonb_typeof(records.data #> '{accountBilling,rawUsage}') = 'object',
                    false
                )
                    AS raw_usage_present,
                COALESCE(
                    jsonb_typeof(records.data #> '{accountBilling,reportedUsage}') = 'object',
                    false
                )
                    AS reported_usage_present,
                COALESCE(records.data #> '{accountBilling,costFloorApplied}' = 'true'::jsonb, false)
                    AS cost_floor_applied,
                CASE
                    WHEN jsonb_typeof(records.data #> '{accountBilling,rawUsage,inputTokens}') = 'number'
                    THEN GREATEST(
                        LEAST(
                            (records.data #>> '{accountBilling,rawUsage,inputTokens}')::numeric,
                            9223372036854775807::numeric
                        ),
                        0::numeric
                    )::bigint
                    ELSE 0::bigint
                END AS raw_input_tokens,
                CASE
                    WHEN jsonb_typeof(records.data #> '{accountBilling,rawUsage,outputTokens}') = 'number'
                    THEN GREATEST(
                        LEAST(
                            (records.data #>> '{accountBilling,rawUsage,outputTokens}')::numeric,
                            9223372036854775807::numeric
                        ),
                        0::numeric
                    )::bigint
                    ELSE 0::bigint
                END AS raw_output_tokens,
                CASE
                    WHEN jsonb_typeof(records.data #> '{accountBilling,rawUsage,cacheReadInputTokens}') = 'number'
                    THEN GREATEST(
                        LEAST(
                            (records.data #>> '{accountBilling,rawUsage,cacheReadInputTokens}')::numeric,
                            9223372036854775807::numeric
                        ),
                        0::numeric
                    )::bigint
                    ELSE 0::bigint
                END AS raw_cache_read_input_tokens,
                CASE
                    WHEN jsonb_typeof(records.data #> '{accountBilling,rawUsage,cacheCreationInputTokens}') = 'number'
                    THEN GREATEST(
                        LEAST(
                            (records.data #>> '{accountBilling,rawUsage,cacheCreationInputTokens}')::numeric,
                            9223372036854775807::numeric
                        ),
                        0::numeric
                    )::bigint
                    ELSE 0::bigint
                END AS raw_cache_creation_input_tokens,
                CASE
                    WHEN jsonb_typeof(records.data #> '{accountBilling,reportedUsage,inputTokens}') = 'number'
                    THEN GREATEST(
                        LEAST(
                            (records.data #>> '{accountBilling,reportedUsage,inputTokens}')::numeric,
                            9223372036854775807::numeric
                        ),
                        0::numeric
                    )::bigint
                    ELSE GREATEST(records.compat_input_tokens, 0)::bigint
                END AS reported_input_tokens,
                CASE
                    WHEN jsonb_typeof(records.data #> '{accountBilling,reportedUsage,outputTokens}') = 'number'
                    THEN GREATEST(
                        LEAST(
                            (records.data #>> '{accountBilling,reportedUsage,outputTokens}')::numeric,
                            9223372036854775807::numeric
                        ),
                        0::numeric
                    )::bigint
                    ELSE GREATEST(records.output_tokens, 0)::bigint
                END AS reported_output_tokens,
                CASE
                    WHEN jsonb_typeof(records.data #> '{accountBilling,reportedUsage,cacheReadInputTokens}') = 'number'
                    THEN GREATEST(
                        LEAST(
                            (records.data #>> '{accountBilling,reportedUsage,cacheReadInputTokens}')::numeric,
                            9223372036854775807::numeric
                        ),
                        0::numeric
                    )::bigint
                    ELSE GREATEST(records.cache_read_input_tokens, 0)::bigint
                END AS reported_cache_read_input_tokens,
                CASE
                    WHEN jsonb_typeof(records.data #> '{accountBilling,reportedUsage,cacheCreationInputTokens}') = 'number'
                    THEN GREATEST(
                        LEAST(
                            (records.data #>> '{accountBilling,reportedUsage,cacheCreationInputTokens}')::numeric,
                            9223372036854775807::numeric
                        ),
                        0::numeric
                    )::bigint
                    ELSE GREATEST(records.cache_creation_input_tokens, 0)::bigint
                END AS reported_cache_creation_input_tokens,
                CASE
                    WHEN jsonb_typeof(records.data #> '{accountBilling,rawCostUsd}') = 'number'
                    THEN (records.data #>> '{accountBilling,rawCostUsd}')::double precision
                    WHEN COALESCE(records.original_cost_usd, 0) <> 0
                    THEN records.original_cost_usd
                    ELSE 0::double precision
                END AS raw_cost_usd,
                CASE
                    WHEN jsonb_typeof(records.data #> '{accountBilling,reportedCostUsd}') = 'number'
                    THEN (records.data #>> '{accountBilling,reportedCostUsd}')::double precision
                    WHEN COALESCE(records.estimated_cost_usd, 0) <> 0
                    THEN records.estimated_cost_usd
                    ELSE 0::double precision
                END AS reported_cost_usd
            FROM usage_records records
            WHERE records.deleted_at IS NULL
              AND records.rollup_active
              AND records.created_at >= "#,
    );
    builder.push_bind(query.from);
    builder.push(" AND records.created_at < ");
    builder.push_bind(query.to);
    builder.push(
        r#"
              AND (
                  records.data->>'routeKind' = 'account'
                  OR jsonb_typeof(records.data->'accountBilling') = 'object'
              )
        "#,
    );

    if let Some(pool_id) = query.pool_id {
        builder.push(" AND records.data->>'accountId' = ");
        builder.push_bind(pool_id.to_string());
    }
    if let Some(endpoint) = query.endpoint.as_deref() {
        builder.push(" AND records.endpoint = ");
        builder.push_bind(endpoint);
    }
    if let Some(model) = query.model.as_deref() {
        builder.push(
            r#"
              AND (
                  records.model = "#,
        );
        builder.push_bind(model);
        builder.push(" OR records.data->>'externalOutboundModel' = ");
        builder.push_bind(model);
        builder.push(" OR records.data #>> '{accountBilling,pricingModel}' = ");
        builder.push_bind(model);
        builder.push(")");
    }
    if let Some(stream) = query.stream {
        builder.push(" AND records.stream = ");
        builder.push_bind(stream);
    }

    builder.push(
        r#"
        ), scored_records AS (
            SELECT
                risk_records.*,
        "#,
    );
    builder.push_bind(query.warning_threshold_tokens);
    builder.push("::bigint AS warning_threshold, ");
    builder.push_bind(query.critical_threshold_tokens);
    builder.push("::bigint AS critical_threshold, ");
    builder.push_bind(cost_target_multiplier);
    builder.push(
        r#"::double precision AS cost_target_multiplier,
                GREATEST(raw_cost_usd, 0::double precision)
                    * "#,
    );
    builder.push_bind(cost_target_multiplier);
    builder.push(
        r#"::double precision AS target_cost_usd,
                GREATEST(raw_cost_usd - reported_cost_usd, 0::double precision) AS loss_usd,
                GREATEST(
                    GREATEST(raw_cost_usd, 0::double precision)
                        * "#,
    );
    builder.push_bind(cost_target_multiplier);
    builder.push(
        r#"::double precision - reported_cost_usd,
                    0::double precision
                ) AS target_gap_usd,
                CASE
                    WHEN raw_cost_usd > 0 THEN reported_cost_usd / raw_cost_usd
                    ELSE NULL
                END AS cost_ratio,
                (
                    raw_cache_read_input_tokens >= "#,
    );
    builder.push_bind(query.warning_threshold_tokens);
    builder.push(" OR raw_cache_creation_input_tokens >= ");
    builder.push_bind(query.warning_threshold_tokens);
    builder.push(" OR reported_cache_read_input_tokens >= ");
    builder.push_bind(query.warning_threshold_tokens);
    builder.push(" OR reported_cache_creation_input_tokens >= ");
    builder.push_bind(query.warning_threshold_tokens);
    builder.push(
        r#"
                    OR (GREATEST(raw_cost_usd, 0::double precision) * "#,
    );
    builder.push_bind(cost_target_multiplier);
    builder.push(
        r#"::double precision) > reported_cost_usd
                    OR reported_output_tokens = 0
                    OR NOT account_billing_present
                ) AS has_warning_risk,
                (
                    raw_cache_read_input_tokens >= "#,
    );
    builder.push_bind(query.critical_threshold_tokens);
    builder.push(" OR raw_cache_creation_input_tokens >= ");
    builder.push_bind(query.critical_threshold_tokens);
    builder.push(" OR reported_cache_read_input_tokens >= ");
    builder.push_bind(query.critical_threshold_tokens);
    builder.push(" OR reported_cache_creation_input_tokens >= ");
    builder.push_bind(query.critical_threshold_tokens);
    builder.push(
        r#"
                    OR (raw_cost_usd > 0 AND reported_cost_usd < raw_cost_usd)
                ) AS has_critical_risk
            FROM risk_records
        ) "#,
    );
}

pub(super) fn account_usage_risk_totals_from_row(
    row: &PgRow,
) -> anyhow::Result<UsageAccountRiskTotals> {
    Ok(UsageAccountRiskTotals {
        records: row_i64_to_usize(row, "records")?,
        success_records: row_i64_to_usize(row, "success_records")?,
        error_records: row_i64_to_usize(row, "error_records")?,
        stream_records: row_i64_to_usize(row, "stream_records")?,
        non_stream_records: row_i64_to_usize(row, "non_stream_records")?,
        priced_records: row_i64_to_usize(row, "priced_records")?,
        unpriced_records: row_i64_to_usize(row, "unpriced_records")?,
        raw_usage_records: row_i64_to_usize(row, "raw_usage_records")?,
        reported_usage_records: row_i64_to_usize(row, "reported_usage_records")?,
        missing_account_billing_records: row_i64_to_usize(row, "missing_account_billing_records")?,
        output_zero_records: row_i64_to_usize(row, "output_zero_records")?,
    })
}

pub(super) fn account_usage_risk_cache_stats_from_row(
    row: &PgRow,
    prefix: &str,
) -> anyhow::Result<UsageAccountRiskCacheStats> {
    Ok(UsageAccountRiskCacheStats {
        min_read_tokens: row.try_get(format!("{}_min_read_tokens", prefix).as_str())?,
        max_read_tokens: row.try_get(format!("{}_max_read_tokens", prefix).as_str())?,
        avg_read_tokens: row.try_get(format!("{}_avg_read_tokens", prefix).as_str())?,
        total_read_tokens: row.try_get(format!("{}_total_read_tokens", prefix).as_str())?,
        min_write_tokens: row.try_get(format!("{}_min_write_tokens", prefix).as_str())?,
        max_write_tokens: row.try_get(format!("{}_max_write_tokens", prefix).as_str())?,
        avg_write_tokens: row.try_get(format!("{}_avg_write_tokens", prefix).as_str())?,
        total_write_tokens: row.try_get(format!("{}_total_write_tokens", prefix).as_str())?,
        read_warning_count: row_i64_to_usize(row, &format!("{}_read_warning_count", prefix))?,
        write_warning_count: row_i64_to_usize(row, &format!("{}_write_warning_count", prefix))?,
        either_warning_count: row_i64_to_usize(row, &format!("{}_either_warning_count", prefix))?,
        read_critical_count: row_i64_to_usize(row, &format!("{}_read_critical_count", prefix))?,
        write_critical_count: row_i64_to_usize(row, &format!("{}_write_critical_count", prefix))?,
        either_critical_count: row_i64_to_usize(row, &format!("{}_either_critical_count", prefix))?,
    })
}

pub(super) fn account_usage_risk_cost_stats_from_row(
    row: &PgRow,
) -> anyhow::Result<UsageAccountRiskCostStats> {
    Ok(UsageAccountRiskCostStats {
        raw_cost_usd: row.try_get("raw_cost_usd")?,
        reported_cost_usd: row.try_get("reported_cost_usd")?,
        target_cost_usd: row.try_get("target_cost_usd")?,
        profit_usd: row.try_get("profit_usd")?,
        total_loss_usd: row.try_get("total_loss_usd")?,
        total_target_gap_usd: row.try_get("total_target_gap_usd")?,
        max_loss_usd: row.try_get("max_loss_usd")?,
        max_target_gap_usd: row.try_get("max_target_gap_usd")?,
        max_raw_cost_usd: row.try_get("max_raw_cost_usd")?,
        max_reported_cost_usd: row.try_get("max_reported_cost_usd")?,
        below_raw_count: row_i64_to_usize(row, "below_raw_count")?,
        below_target_count: row_i64_to_usize(row, "below_target_count")?,
        cost_floor_applied_records: row_i64_to_usize(row, "cost_floor_applied_records")?,
        min_cost_ratio: row.try_get("min_cost_ratio")?,
        avg_cost_ratio: row.try_get("avg_cost_ratio")?,
        max_cost_ratio: row.try_get("max_cost_ratio")?,
    })
}

pub(super) fn account_usage_risk_bucket_from_row(
    row: PgRow,
) -> anyhow::Result<UsageAccountRiskBucket> {
    Ok(UsageAccountRiskBucket {
        key: row.try_get("key")?,
        label: row.try_get("label")?,
        min_tokens: row.try_get("min_tokens")?,
        max_tokens: row.try_get("max_tokens")?,
        raw_read_count: row_i64_to_usize(&row, "raw_read_count")?,
        raw_write_count: row_i64_to_usize(&row, "raw_write_count")?,
        reported_read_count: row_i64_to_usize(&row, "reported_read_count")?,
        reported_write_count: row_i64_to_usize(&row, "reported_write_count")?,
    })
}

pub(super) fn account_usage_risk_group_from_row(
    row: &PgRow,
) -> anyhow::Result<UsageAccountRiskGroup> {
    Ok(UsageAccountRiskGroup {
        key: row.try_get("group_key")?,
        label: row.try_get("group_label")?,
        records: row_i64_to_usize(row, "records")?,
        success_records: row_i64_to_usize(row, "success_records")?,
        warning_records: row_i64_to_usize(row, "warning_records")?,
        critical_records: row_i64_to_usize(row, "critical_records")?,
        output_zero_records: row_i64_to_usize(row, "output_zero_records")?,
        raw_read_max: row.try_get("raw_read_max")?,
        raw_write_max: row.try_get("raw_write_max")?,
        reported_read_max: row.try_get("reported_read_max")?,
        reported_write_max: row.try_get("reported_write_max")?,
        raw_cost_usd: row.try_get("raw_cost_usd")?,
        reported_cost_usd: row.try_get("reported_cost_usd")?,
        target_cost_usd: row.try_get("target_cost_usd")?,
        profit_usd: row.try_get("profit_usd")?,
        total_loss_usd: row.try_get("total_loss_usd")?,
        total_target_gap_usd: row.try_get("total_target_gap_usd")?,
        below_raw_count: row_i64_to_usize(row, "below_raw_count")?,
        below_target_count: row_i64_to_usize(row, "below_target_count")?,
    })
}

pub(super) fn account_usage_risk_sample_from_row(
    row: PgRow,
) -> anyhow::Result<UsageAccountRiskSample> {
    let created_at: DateTime<Utc> = row.try_get("created_at")?;
    Ok(UsageAccountRiskSample {
        id: row.try_get("id")?,
        created_at: created_at.to_rfc3339(),
        endpoint: row.try_get("endpoint")?,
        stream: row.try_get("stream")?,
        model: row.try_get("model")?,
        status: row.try_get("status")?,
        account_id: row
            .try_get::<Option<String>, _>("account_id_text")?
            .and_then(|value| value.parse::<u64>().ok()),
        account_name: row.try_get("account_name")?,
        pricing_model: row.try_get("pricing_model")?,
        usage_projection_mode: row.try_get("usage_projection_mode")?,
        account_billing_present: row.try_get("account_billing_present")?,
        cost_floor_applied: row.try_get("cost_floor_applied")?,
        raw_input_tokens: row.try_get("raw_input_tokens")?,
        raw_output_tokens: row.try_get("raw_output_tokens")?,
        raw_cache_read_input_tokens: row.try_get("raw_cache_read_input_tokens")?,
        raw_cache_creation_input_tokens: row.try_get("raw_cache_creation_input_tokens")?,
        reported_input_tokens: row.try_get("reported_input_tokens")?,
        reported_output_tokens: row.try_get("reported_output_tokens")?,
        reported_cache_read_input_tokens: row.try_get("reported_cache_read_input_tokens")?,
        reported_cache_creation_input_tokens: row
            .try_get("reported_cache_creation_input_tokens")?,
        raw_cost_usd: row.try_get("raw_cost_usd")?,
        reported_cost_usd: row.try_get("reported_cost_usd")?,
        target_cost_usd: row.try_get("target_cost_usd")?,
        loss_usd: row.try_get("loss_usd")?,
        target_gap_usd: row.try_get("target_gap_usd")?,
        cost_ratio: row.try_get("cost_ratio")?,
        risk_reasons: row.try_get("risk_reasons")?,
    })
}

#[derive(Clone, Copy)]
pub(super) enum DashboardBreakdownColumn {
    Status,
    UsageSource,
}

impl DashboardBreakdownColumn {
    pub(super) fn rollup_dimension(self) -> &'static str {
        match self {
            Self::Status => "status",
            Self::UsageSource => "usage_source",
        }
    }

    pub(super) fn label(self, value: &str) -> String {
        match self {
            Self::Status => usage_status_label(value),
            Self::UsageSource => usage_source_label(value),
        }
    }

    pub(super) fn detail_column(self) -> &'static str {
        match self {
            Self::Status => "r.status",
            Self::UsageSource => "r.usage_source",
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum DashboardTopGroup {
    Model,
    Credential,
    Endpoint,
    Error,
}

pub(super) struct DashboardTopAggregateResult {
    pub(super) items: Vec<UsageTopAggregate>,
    pub(super) total: usize,
}

impl DashboardTopGroup {
    pub(super) fn rollup_dimension(self) -> &'static str {
        match self {
            Self::Model => "model",
            Self::Credential => "credential",
            Self::Endpoint => "endpoint",
            Self::Error => "error",
        }
    }

    pub(super) fn rollup_extra_where(self) -> &'static str {
        match self {
            _ => "",
        }
    }

    pub(super) fn detail_key_column(self) -> &'static str {
        match self {
            Self::Model => "COALESCE(NULLIF(BTRIM(r.model), ''), 'unknown')",
            Self::Credential => "r.account_id::text",
            Self::Endpoint => "COALESCE(NULLIF(BTRIM(r.endpoint), ''), 'unknown')",
            Self::Error => "COALESCE(NULLIF(BTRIM(r.error_type), ''), r.status)",
        }
    }

    pub(super) fn detail_label_column(self) -> &'static str {
        match self {
            Self::Credential => "NULLIF(BTRIM(r.account_label), '')",
            Self::Error => "NULLIF(BTRIM(r.error_message), '')",
            _ => "NULL::text",
        }
    }

    pub(super) fn detail_filter(self) -> Option<&'static str> {
        match self {
            Self::Credential => Some("r.account_id IS NOT NULL"),
            Self::Error => Some("r.status <> 'success'"),
            _ => None,
        }
    }
}

pub(super) fn normalize_query_limit(limit: usize) -> usize {
    if limit == 0 { 100 } else { limit.min(1000) }
}

pub(super) fn normalize_page_limit(limit: usize) -> usize {
    if limit == 0 { 20 } else { limit.min(1000) }
}

pub(super) fn push_usage_filters(
    builder: &mut QueryBuilder<'_, Postgres>,
    query: &UsageRecordQuery,
) {
    builder.push(" WHERE deleted_at IS NULL");

    if let Some(platform) = query.platform {
        builder
            .push(" AND platform = ")
            .push_bind(platform.as_str());
    }
    if let Some(request_id) = query
        .request_id
        .as_deref()
        .map(str::trim)
        .filter(|request_id| !request_id.is_empty())
    {
        builder.push(" AND id = ");
        builder.push_bind(request_id.to_string());
    }

    if let Some(q) = query.q.as_deref().map(str::trim).filter(|q| !q.is_empty()) {
        let pattern = format!("%{}%", q);
        builder.push(" AND (");
        let fields = [
            "id",
            "created_at::text",
            "endpoint",
            "model",
            "conversation_id",
            "data->>'requestApiKeyId'",
            "account_label",
            "status",
            "usage_source",
            "error_type",
            "error_message",
            "error_detail",
            "pricing_model",
            "account_id::text",
            "data->>'upstreamModel'",
            "data->>'externalOutboundModel'",
            "data->>'accountId'",
            "data->>'accountName'",
            "data->>'routeKind'",
            "data->>'routeSubtype'",
            "data->>'modelResolutionSource'",
            "estimated_cost_usd::text",
        ];
        for (index, field) in fields.iter().enumerate() {
            if index > 0 {
                builder.push(" OR ");
            }
            builder.push(*field).push(" ILIKE ");
            builder.push_bind(pattern.clone());
        }
        builder.push(")");
    }
    if let Some(endpoint) = query
        .endpoint
        .as_deref()
        .map(str::trim)
        .filter(|endpoint| !endpoint.is_empty())
    {
        builder.push(" AND endpoint ILIKE ");
        builder.push_bind(format!("%{}%", endpoint));
    }
    if let Some(route) = query
        .route
        .as_deref()
        .and_then(normalize_usage_route_filter)
    {
        // `/` 表示版本段之前没有前缀的入口；最后一个平台版本段决定实际路由。
        let prefix = if route == USAGE_DEFAULT_ROUTE_KEY {
            ""
        } else {
            route.as_str()
        };
        builder.push(" AND (endpoint LIKE ");
        builder.push_bind(format!("{}/v1/%", escape_like_pattern(prefix)));
        builder.push(" ESCAPE '\\' OR endpoint LIKE ");
        builder.push_bind(format!("{}/v1beta/%", escape_like_pattern(prefix)));
        builder.push(" ESCAPE '\\' OR endpoint = ");
        builder.push_bind(format!("{prefix}/v1"));
        builder.push(" OR endpoint = ");
        builder.push_bind(format!("{prefix}/v1beta"));
        builder.push(")");
        // LIKE 只是粗筛（能走前缀匹配）；再按最后一个平台版本段之前的前缀精确比较，
        // 与总览分组、延迟分位、内存筛选同一口径（如 /claude/cc/v1/messages 归 /claude/cc，不归 /claude）。
        builder.push(
            " AND COALESCE(NULLIF(rtrim(regexp_replace(endpoint, '^(.*)/v1(beta)?(/.*)?$', '\\1'), '/'), ''), '/') = ",
        );
        builder.push_bind(route.clone());
    }
    if let Some(conversation_id) = &query.conversation_id {
        builder.push(" AND conversation_id = ");
        builder.push_bind(conversation_id.clone());
    }
    if let Some(request_api_key_id) = query
        .request_api_key_id
        .as_deref()
        .map(str::trim)
        .filter(|request_api_key_id| !request_api_key_id.is_empty())
    {
        builder.push(" AND data->>'requestApiKeyId' = ");
        builder.push_bind(request_api_key_id.to_string());
    }
    if let Some(credential_id) = query.credential_id {
        builder.push(" AND account_id = ");
        builder.push_bind(credential_id as i64);
    }
    if let Some(account_id) = query.account_id {
        builder.push(" AND data->>'accountId' = ");
        builder.push_bind(account_id.to_string());
    }
    if let Some(route_kind) = query.route_kind {
        builder.push(" AND data->>'routeKind' = ");
        builder.push_bind(usage_route_kind_value(route_kind));
    }
    if let Some(model) = &query.model {
        builder.push(" AND (model = ");
        builder.push_bind(model.clone());
        builder.push(" OR data->>'upstreamModel' = ");
        builder.push_bind(model.clone());
        builder.push(" OR data->>'externalOutboundModel' = ");
        builder.push_bind(model.clone());
        builder.push(")");
    }
    if let Some(status) = query.status {
        builder.push(" AND status = ");
        builder.push_bind(usage_status_value(status));
    }
    if let Some(source) = query.source {
        builder.push(" AND usage_source = ");
        builder.push_bind(usage_source_value(source));
    }
    if let Some(stream) = query.stream {
        builder.push(" AND stream = ");
        builder.push_bind(stream);
    }
    if let Some(min_cache_read) = query.min_cache_read {
        builder.push(" AND cache_read_input_tokens >= ");
        builder.push_bind(min_cache_read);
    }
    if let Some(min_first_token_latency_ms) = query.min_first_token_latency_ms {
        let min_first_token_latency_ms = min_first_token_latency_ms.min(i64::MAX as u64) as i64;
        builder.push(" AND duration_ms >= ");
        builder.push_bind(min_first_token_latency_ms);
        builder.push(" AND data ? 'firstTokenLatencyMs'");
        builder.push(" AND data->>'firstTokenLatencyMs' ~ '^[0-9]+$'");
        builder.push(" AND (data->>'firstTokenLatencyMs')::bigint >= ");
        builder.push_bind(min_first_token_latency_ms);
    }
    if let Some(since) = query.since {
        builder.push(" AND created_at >= ");
        builder.push_bind(since);
    }
    if let Some(until) = query.until {
        builder.push(" AND created_at <= ");
        builder.push_bind(until);
    }
}

pub(super) fn push_dashboard_windows_cte(
    builder: &mut QueryBuilder<'_, Postgres>,
    specs: &[UsageDashboardWindowSpec],
) {
    builder.push("WITH windows(key, label, from_at, to_at, ord) AS (VALUES ");
    for (index, spec) in specs.iter().enumerate() {
        if index > 0 {
            builder.push(", ");
        }
        builder.push("(");
        builder.push_bind(spec.key.clone());
        builder.push("::text, ");
        builder.push_bind(spec.label.clone());
        builder.push("::text, ");
        builder.push_bind(spec.from);
        builder.push("::timestamptz, ");
        builder.push_bind(spec.to);
        builder.push("::timestamptz, ");
        builder.push_bind(usize_to_i64(index));
        builder.push("::bigint)");
    }
    builder.push(
        r#"), window_utc_hours AS (
        SELECT
            w.*,
            date_trunc('hour', w.from_at AT TIME ZONE 'UTC') AT TIME ZONE 'UTC'
                AS from_hour_utc,
            date_trunc('hour', w.to_at AT TIME ZONE 'UTC') AT TIME ZONE 'UTC'
                AS to_hour_utc
        FROM windows w
        ), window_bounds AS (
        SELECT
            h.*,
            CASE
                WHEN h.from_at = h.from_hour_utc THEN h.from_at
                ELSE h.from_hour_utc + interval '1 hour'
            END AS full_from_at,
            h.to_hour_utc AS full_to_at
        FROM window_utc_hours h
        ), window_boundary_ranges AS (
        SELECT
            w.key,
            w.ord,
            w.from_hour_utc AS boundary_hour,
            w.from_at AS boundary_from_at,
            LEAST(w.to_at, w.full_from_at) AS boundary_to_at
        FROM window_bounds w
        WHERE w.from_at < LEAST(w.to_at, w.full_from_at)

        UNION ALL

        SELECT
            w.key,
            w.ord,
            w.to_hour_utc AS boundary_hour,
            GREATEST(w.from_at, w.full_to_at) AS boundary_from_at,
            w.to_at AS boundary_to_at
        FROM window_bounds w
        WHERE GREATEST(w.from_at, w.full_to_at) < w.to_at
          AND GREATEST(w.from_at, w.full_to_at)
              >= LEAST(w.to_at, w.full_from_at)
        ), window_boundary_record_values AS (
        SELECT
            ranges.key AS window_key,
            ranges.ord AS window_ord,
            ranges.boundary_hour,
            records.status,
            records.usage_source,
            records.model,
            records.endpoint,
            records.account_id,
            records.account_label,
            records.error_type,
            records.error_message,
            records.stream,
            records.total_input_tokens,
            records.billable_input_tokens,
            records.output_tokens,
            records.cache_read_input_tokens,
            records.cache_creation_input_tokens,
            records.estimated_cost_usd,
            records.original_cost_usd,

            records.pricing_available,
            records.simulated,


            records.data->>'accountId' AS dashboard_account_id,
            NULLIF(BTRIM(records.data->>'accountName'), '')
                AS dashboard_account_name,
            CASE
                WHEN jsonb_typeof(records.data->'durationMs') = 'number'
                 AND records.data->>'durationMs' ~ '^[0-9]+$'
                THEN LEAST(
                    (records.data->>'durationMs')::numeric,
                    9223372036854775807::numeric
                )::bigint
                ELSE GREATEST(records.duration_ms, 0)
            END AS dashboard_duration_ms,
            records.data->>'routeKind' = 'account' AS dashboard_account,
            jsonb_typeof(records.data->'accountBilling') = 'object'
                AS dashboard_external_billing_present,
            COALESCE(
                records.data #> '{accountBilling,pricingAvailable}' = 'true'::jsonb,
                false
            ) AS dashboard_external_pricing_available,
            COALESCE(
                records.data #> '{accountBilling,costFloorApplied}' = 'true'::jsonb,
                false
            ) AS dashboard_external_cost_floor_applied,
            CASE
                WHEN jsonb_typeof(records.data #> '{accountBilling,rawCostUsd}') = 'number'
                THEN (records.data #>> '{accountBilling,rawCostUsd}')::double precision
                ELSE 0::double precision
            END AS dashboard_external_raw_cost_usd,
            CASE
                WHEN jsonb_typeof(records.data #> '{accountBilling,shapedCostUsd}') = 'number'
                THEN (records.data #>> '{accountBilling,shapedCostUsd}')::double precision
                ELSE 0::double precision
            END AS dashboard_external_shaped_cost_usd,
            CASE
                WHEN jsonb_typeof(records.data #> '{accountBilling,upliftedCostUsd}') = 'number'
                THEN (records.data #>> '{accountBilling,upliftedCostUsd}')::double precision
                ELSE 0::double precision
            END AS dashboard_external_uplifted_cost_usd,
            CASE
                WHEN jsonb_typeof(records.data #> '{accountBilling,reportedCostUsd}') = 'number'
                THEN (records.data #>> '{accountBilling,reportedCostUsd}')::double precision
                ELSE 0::double precision
            END AS dashboard_external_reported_cost_usd,
            CASE
                WHEN jsonb_typeof(records.data #> '{accountBilling,billableCostUsd}') = 'number'
                THEN (records.data #>> '{accountBilling,billableCostUsd}')::double precision
                ELSE 0::double precision
            END AS dashboard_external_billable_cost_usd,
            CASE
                WHEN jsonb_typeof(records.data #> '{accountBilling,costFloorDeltaUsd}') = 'number'
                THEN (records.data #>> '{accountBilling,costFloorDeltaUsd}')::double precision
                ELSE 0::double precision
            END AS dashboard_external_cost_floor_delta_usd
        FROM window_boundary_ranges ranges
        JOIN usage_records records
          ON records.created_at >= ranges.boundary_from_at
         AND records.created_at < ranges.boundary_to_at
         AND records.deleted_at IS NULL
         AND records.rollup_active
        ), window_boundary_records AS (
        SELECT
            detail_values.*,
            CASE
                WHEN detail_values.dashboard_external_pricing_available
                 AND detail_values.dashboard_external_shaped_cost_usd = 0
                 AND detail_values.dashboard_external_reported_cost_usd > 0
                THEN detail_values.dashboard_external_reported_cost_usd
                ELSE detail_values.dashboard_external_shaped_cost_usd
            END AS dashboard_external_effective_shaped_cost_usd,
            CASE
                WHEN detail_values.dashboard_external_pricing_available
                 AND detail_values.dashboard_external_uplifted_cost_usd = 0
                 AND detail_values.dashboard_external_reported_cost_usd > 0
                THEN detail_values.dashboard_external_reported_cost_usd
                ELSE detail_values.dashboard_external_uplifted_cost_usd
            END AS dashboard_external_effective_uplifted_cost_usd
        FROM window_boundary_record_values detail_values
        ) "#,
    );
}

pub(super) fn push_dashboard_global_segments_cte(builder: &mut QueryBuilder<'_, Postgres>) {
    builder.push(
        r#", dashboard_global_segment_rows AS (
        SELECT
            w.key AS window_key,
            date_trunc('hour', buckets.bucket_start AT TIME ZONE 'UTC') AT TIME ZONE 'UTC'
                AS segment_hour,
            buckets.requests,
            buckets.success_requests,
            buckets.error_requests,
            buckets.stream_requests,
            buckets.non_stream_requests,
            buckets.total_input_tokens,
            buckets.billable_input_tokens,
            buckets.total_output_tokens,
            buckets.total_cache_read_input_tokens,
            buckets.total_cache_creation_input_tokens,
            buckets.total_estimated_cost_usd,
            buckets.total_original_cost_usd,

            buckets.priced_requests,
            buckets.unpriced_requests,


            buckets.simulated_requests,
            buckets.upstream_metadata_requests,
            buckets.account_requests,
            buckets.account_priced_requests,
            buckets.account_unpriced_requests,
            buckets.account_cost_floor_applied_requests,
            buckets.account_raw_cost_usd,
            buckets.account_shaped_cost_usd,
            buckets.account_uplifted_cost_usd,
            buckets.account_profit_usd,
            buckets.account_reported_cost_usd,
            buckets.account_billable_cost_usd,
            buckets.account_cost_floor_delta_usd,
            buckets.duration_ms_sum::numeric AS duration_ms_sum,
            buckets.duration_ms_count
        FROM window_bounds w
        JOIN usage_rollup_time_buckets buckets
          ON buckets.dimension = 'global'
         AND buckets.dimension_key = 'all'
         AND buckets.bucket_start >= w.full_from_at
         AND buckets.bucket_start < w.full_to_at

        UNION ALL

        SELECT
            records.window_key,
            records.boundary_hour AS segment_hour,
            COUNT(*)::bigint AS requests,
            COUNT(*) FILTER (WHERE records.status = 'success')::bigint AS success_requests,
            COUNT(*) FILTER (WHERE records.status <> 'success')::bigint AS error_requests,
            COUNT(*) FILTER (WHERE records.stream)::bigint AS stream_requests,
            COUNT(*) FILTER (WHERE NOT records.stream)::bigint AS non_stream_requests,
            COALESCE(SUM(records.total_input_tokens), 0)::bigint AS total_input_tokens,
            COALESCE(SUM(records.billable_input_tokens), 0)::bigint AS billable_input_tokens,
            COALESCE(SUM(records.output_tokens), 0)::bigint AS total_output_tokens,
            COALESCE(SUM(records.cache_read_input_tokens), 0)::bigint AS total_cache_read_input_tokens,
            COALESCE(SUM(records.cache_creation_input_tokens), 0)::bigint AS total_cache_creation_input_tokens,
            COALESCE(SUM(records.estimated_cost_usd), 0)::double precision AS total_estimated_cost_usd,
            COALESCE(SUM(records.original_cost_usd), 0)::double precision AS total_original_cost_usd,
            COUNT(*) FILTER (WHERE records.pricing_available)::bigint AS priced_requests,
            COUNT(*) FILTER (WHERE NOT records.pricing_available)::bigint AS unpriced_requests,


            COUNT(*) FILTER (WHERE records.simulated)::bigint AS simulated_requests,
            COUNT(*) FILTER (WHERE records.usage_source = 'upstream_metadata')::bigint
                AS upstream_metadata_requests,
            COUNT(*) FILTER (WHERE records.dashboard_account)::bigint
                AS account_requests,
            COUNT(*) FILTER (
                WHERE records.dashboard_account
                  AND records.dashboard_external_billing_present
                  AND records.dashboard_external_pricing_available
            )::bigint AS account_priced_requests,
            COUNT(*) FILTER (
                WHERE records.dashboard_account
                  AND NOT (
                      records.dashboard_external_billing_present
                      AND records.dashboard_external_pricing_available
                  )
            )::bigint AS account_unpriced_requests,
            COUNT(*) FILTER (
                WHERE records.dashboard_external_billing_present
                  AND records.dashboard_external_cost_floor_applied
            )::bigint AS account_cost_floor_applied_requests,
            COALESCE(SUM(records.dashboard_external_raw_cost_usd), 0)::double precision
                AS account_raw_cost_usd,
            COALESCE(SUM(records.dashboard_external_effective_shaped_cost_usd), 0)::double precision
                AS account_shaped_cost_usd,
            COALESCE(SUM(records.dashboard_external_effective_uplifted_cost_usd), 0)::double precision
                AS account_uplifted_cost_usd,
            COALESCE(SUM(
                records.dashboard_external_effective_uplifted_cost_usd
                - records.dashboard_external_raw_cost_usd
            ), 0)::double precision AS account_profit_usd,
            COALESCE(SUM(records.dashboard_external_reported_cost_usd), 0)::double precision
                AS account_reported_cost_usd,
            COALESCE(SUM(records.dashboard_external_billable_cost_usd), 0)::double precision
                AS account_billable_cost_usd,
            COALESCE(SUM(records.dashboard_external_cost_floor_delta_usd), 0)::double precision
                AS account_cost_floor_delta_usd,
            COALESCE(SUM(records.dashboard_duration_ms::numeric), 0)::numeric AS duration_ms_sum,
            COUNT(*)::bigint AS duration_ms_count
        FROM window_boundary_records records
        GROUP BY records.window_key, records.boundary_hour
        ), dashboard_global_segments AS (
        SELECT
            segment_rows.window_key,
            segment_rows.segment_hour,
            SUM(segment_rows.requests)::bigint AS requests,
            SUM(segment_rows.success_requests)::bigint AS success_requests,
            SUM(segment_rows.error_requests)::bigint AS error_requests,
            SUM(segment_rows.stream_requests)::bigint AS stream_requests,
            SUM(segment_rows.non_stream_requests)::bigint AS non_stream_requests,
            SUM(segment_rows.total_input_tokens)::bigint AS total_input_tokens,
            SUM(segment_rows.billable_input_tokens)::bigint AS billable_input_tokens,
            SUM(segment_rows.total_output_tokens)::bigint AS total_output_tokens,
            SUM(segment_rows.total_cache_read_input_tokens)::bigint AS total_cache_read_input_tokens,
            SUM(segment_rows.total_cache_creation_input_tokens)::bigint
                AS total_cache_creation_input_tokens,
            SUM(segment_rows.total_estimated_cost_usd)::double precision
                AS total_estimated_cost_usd,
            SUM(segment_rows.total_original_cost_usd)::double precision
                AS total_original_cost_usd,
            SUM(segment_rows.priced_requests)::bigint AS priced_requests,
            SUM(segment_rows.unpriced_requests)::bigint AS unpriced_requests,

            SUM(segment_rows.simulated_requests)::bigint AS simulated_requests,
            SUM(segment_rows.upstream_metadata_requests)::bigint AS upstream_metadata_requests,
            SUM(segment_rows.account_requests)::bigint AS account_requests,
            SUM(segment_rows.account_priced_requests)::bigint
                AS account_priced_requests,
            SUM(segment_rows.account_unpriced_requests)::bigint
                AS account_unpriced_requests,
            SUM(segment_rows.account_cost_floor_applied_requests)::bigint
                AS account_cost_floor_applied_requests,
            SUM(segment_rows.account_raw_cost_usd)::double precision
                AS account_raw_cost_usd,
            SUM(segment_rows.account_shaped_cost_usd)::double precision
                AS account_shaped_cost_usd,
            SUM(segment_rows.account_uplifted_cost_usd)::double precision
                AS account_uplifted_cost_usd,
            SUM(segment_rows.account_profit_usd)::double precision
                AS account_profit_usd,
            SUM(segment_rows.account_reported_cost_usd)::double precision
                AS account_reported_cost_usd,
            SUM(segment_rows.account_billable_cost_usd)::double precision
                AS account_billable_cost_usd,
            SUM(segment_rows.account_cost_floor_delta_usd)::double precision
                AS account_cost_floor_delta_usd,
            SUM(segment_rows.duration_ms_sum)::numeric AS duration_ms_sum,
            SUM(segment_rows.duration_ms_count)::bigint AS duration_ms_count
        FROM dashboard_global_segment_rows segment_rows
        GROUP BY segment_rows.window_key, segment_rows.segment_hour
        ) "#,
    );
}

pub(super) fn push_dashboard_account_segments_cte(builder: &mut QueryBuilder<'_, Postgres>) {
    builder.push(
        r#", dashboard_account_segment_rows AS (
        SELECT
            w.key AS window_key,
            date_trunc('hour', buckets.bucket_start AT TIME ZONE 'UTC') AT TIME ZONE 'UTC'
                AS segment_hour,
            buckets.dimension_key AS pool_id,
            buckets.dimension_label AS pool_name,
            buckets.account_requests,
            buckets.account_priced_requests,
            buckets.account_unpriced_requests,
            buckets.account_cost_floor_applied_requests,
            buckets.account_raw_cost_usd,
            buckets.account_shaped_cost_usd,
            buckets.account_uplifted_cost_usd,
            buckets.account_profit_usd,
            buckets.account_reported_cost_usd,
            buckets.account_billable_cost_usd,
            buckets.account_cost_floor_delta_usd
        FROM window_bounds w
        JOIN usage_rollup_time_buckets buckets
          ON buckets.dimension = 'account'
         AND buckets.bucket_start >= w.full_from_at
         AND buckets.bucket_start < w.full_to_at

        UNION ALL

        SELECT
            records.window_key,
            records.boundary_hour AS segment_hour,
            records.dashboard_account_id AS pool_id,
            MAX(records.dashboard_account_name) AS pool_name,
            COUNT(*) FILTER (WHERE records.dashboard_account)::bigint
                AS account_requests,
            COUNT(*) FILTER (
                WHERE records.dashboard_account
                  AND records.dashboard_external_billing_present
                  AND records.dashboard_external_pricing_available
            )::bigint AS account_priced_requests,
            COUNT(*) FILTER (
                WHERE records.dashboard_account
                  AND NOT (
                      records.dashboard_external_billing_present
                      AND records.dashboard_external_pricing_available
                  )
            )::bigint AS account_unpriced_requests,
            COUNT(*) FILTER (
                WHERE records.dashboard_external_billing_present
                  AND records.dashboard_external_cost_floor_applied
            )::bigint AS account_cost_floor_applied_requests,
            COALESCE(SUM(records.dashboard_external_raw_cost_usd), 0)::double precision
                AS account_raw_cost_usd,
            COALESCE(SUM(records.dashboard_external_effective_shaped_cost_usd), 0)::double precision
                AS account_shaped_cost_usd,
            COALESCE(SUM(records.dashboard_external_effective_uplifted_cost_usd), 0)::double precision
                AS account_uplifted_cost_usd,
            COALESCE(SUM(
                records.dashboard_external_effective_uplifted_cost_usd
                - records.dashboard_external_raw_cost_usd
            ), 0)::double precision AS account_profit_usd,
            COALESCE(SUM(records.dashboard_external_reported_cost_usd), 0)::double precision
                AS account_reported_cost_usd,
            COALESCE(SUM(records.dashboard_external_billable_cost_usd), 0)::double precision
                AS account_billable_cost_usd,
            COALESCE(SUM(records.dashboard_external_cost_floor_delta_usd), 0)::double precision
                AS account_cost_floor_delta_usd
        FROM window_boundary_records records
        WHERE records.dashboard_account_id ~ '^[0-9]+$'
        GROUP BY
            records.window_key,
            records.boundary_hour,
            records.dashboard_account_id
        ), dashboard_account_segments AS (
        SELECT
            segment_rows.window_key,
            segment_rows.segment_hour,
            segment_rows.pool_id,
            MAX(segment_rows.pool_name) AS pool_name,
            SUM(segment_rows.account_requests)::bigint AS account_requests,
            SUM(segment_rows.account_priced_requests)::bigint
                AS account_priced_requests,
            SUM(segment_rows.account_unpriced_requests)::bigint
                AS account_unpriced_requests,
            SUM(segment_rows.account_cost_floor_applied_requests)::bigint
                AS account_cost_floor_applied_requests,
            SUM(segment_rows.account_raw_cost_usd)::double precision
                AS account_raw_cost_usd,
            SUM(segment_rows.account_shaped_cost_usd)::double precision
                AS account_shaped_cost_usd,
            SUM(segment_rows.account_uplifted_cost_usd)::double precision
                AS account_uplifted_cost_usd,
            SUM(segment_rows.account_profit_usd)::double precision
                AS account_profit_usd,
            SUM(segment_rows.account_reported_cost_usd)::double precision
                AS account_reported_cost_usd,
            SUM(segment_rows.account_billable_cost_usd)::double precision
                AS account_billable_cost_usd,
            SUM(segment_rows.account_cost_floor_delta_usd)::double precision
                AS account_cost_floor_delta_usd
        FROM dashboard_account_segment_rows segment_rows
        GROUP BY segment_rows.window_key, segment_rows.segment_hour, segment_rows.pool_id
        ) "#,
    );
}

pub(super) fn row_i64_to_usize(row: &PgRow, column: &str) -> anyhow::Result<usize> {
    let value: i64 = row.try_get(column)?;
    Ok(value.max(0) as usize)
}

#[derive(Debug, Clone, Copy, Default)]
pub(super) struct OverviewAccumulator {
    pub(super) requests: i64,
    pub(super) success_requests: i64,
    pub(super) error_requests: i64,
    pub(super) input_tokens: i64,
    pub(super) uncached_input_tokens: i64,
    pub(super) output_tokens: i64,
    pub(super) cache_read_input_tokens: i64,
    pub(super) cache_creation_input_tokens: i64,
    pub(super) estimated_cost_usd: f64,
    pub(super) original_cost_usd: f64,

    pub(super) priced_requests: i64,
    pub(super) unpriced_requests: i64,
    pub(super) duration_ms_sum: i64,
    pub(super) duration_ms_count: i64,
    pub(super) account_cost_floor_applied_requests: i64,
    pub(super) account_cost_usd: f64,
    pub(super) account_raw_tokens: i64,
}

impl OverviewAccumulator {
    pub(super) fn from_row(row: &PgRow) -> anyhow::Result<Self> {
        Ok(Self {
            requests: row.try_get("requests")?,
            success_requests: row.try_get("success_requests")?,
            error_requests: row.try_get("error_requests")?,
            input_tokens: row.try_get("total_input_tokens")?,
            uncached_input_tokens: row.try_get("total_compat_input_tokens")?,
            output_tokens: row.try_get("total_output_tokens")?,
            cache_read_input_tokens: row.try_get("total_cache_read_input_tokens")?,
            cache_creation_input_tokens: row.try_get("total_cache_creation_input_tokens")?,
            estimated_cost_usd: row.try_get("total_estimated_cost_usd")?,
            original_cost_usd: row.try_get("total_original_cost_usd")?,

            priced_requests: row.try_get("priced_requests")?,
            unpriced_requests: row.try_get("unpriced_requests")?,
            duration_ms_sum: row.try_get("duration_ms_sum")?,
            duration_ms_count: row.try_get("duration_ms_count")?,
            account_cost_floor_applied_requests: row
                .try_get("account_cost_floor_applied_requests")?,
            account_cost_usd: row.try_get("account_cost_usd")?,
            account_raw_tokens: row.try_get("account_raw_tokens")?,
        })
    }

    pub(super) fn add(&mut self, other: Self) {
        self.requests += other.requests;
        self.success_requests += other.success_requests;
        self.error_requests += other.error_requests;
        self.input_tokens += other.input_tokens;
        self.uncached_input_tokens += other.uncached_input_tokens;
        self.output_tokens += other.output_tokens;
        self.cache_read_input_tokens += other.cache_read_input_tokens;
        self.cache_creation_input_tokens += other.cache_creation_input_tokens;
        self.estimated_cost_usd += other.estimated_cost_usd;
        self.original_cost_usd += other.original_cost_usd;
        self.priced_requests += other.priced_requests;
        self.unpriced_requests += other.unpriced_requests;
        self.duration_ms_sum += other.duration_ms_sum;
        self.duration_ms_count += other.duration_ms_count;
        self.account_cost_floor_applied_requests += other.account_cost_floor_applied_requests;
        self.account_cost_usd += other.account_cost_usd;
        self.account_raw_tokens += other.account_raw_tokens;
    }

    pub(super) fn to_metrics(self) -> UsageOverviewMetrics {
        let requests = self.requests.max(0) as usize;
        let error_requests = self.error_requests.max(0) as usize;
        UsageOverviewMetrics {
            requests,
            success_requests: self.success_requests.max(0) as usize,
            error_requests,
            error_rate: usage_ratio(error_requests, requests),
            input_tokens: self.input_tokens.max(0),
            uncached_input_tokens: self.uncached_input_tokens.max(0),
            output_tokens: self.output_tokens.max(0),
            cache_read_input_tokens: self.cache_read_input_tokens.max(0),
            cache_creation_input_tokens: self.cache_creation_input_tokens.max(0),
            estimated_cost_usd: self.estimated_cost_usd.max(0.0),
            original_cost_usd: self.original_cost_usd.max(0.0),

            priced_requests: self.priced_requests.max(0) as usize,
            unpriced_requests: self.unpriced_requests.max(0) as usize,
            average_duration_ms: if self.duration_ms_count > 0 {
                self.duration_ms_sum.max(0) as f64 / self.duration_ms_count as f64
            } else {
                0.0
            },
        }
    }

    pub(super) fn to_series_metrics(self) -> UsageOverviewSeriesMetrics {
        let metrics = self.to_metrics();
        UsageOverviewSeriesMetrics {
            requests: metrics.requests,
            success_requests: metrics.success_requests,
            error_requests: metrics.error_requests,
            average_duration_ms: metrics.average_duration_ms,
            input_tokens: metrics.input_tokens,
            uncached_input_tokens: metrics.uncached_input_tokens,
            output_tokens: metrics.output_tokens,
            cache_read_input_tokens: metrics.cache_read_input_tokens,
            cache_creation_input_tokens: metrics.cache_creation_input_tokens,
            estimated_cost_usd: metrics.estimated_cost_usd,
            original_cost_usd: metrics.original_cost_usd,

            raw_cost_usd: 0.0,
            billable_cost_usd: 0.0,
            profit_usd: 0.0,
        }
    }
}

/// External-pool cost columns carried by every rollup row. Only account
/// records contribute non-zero values, so local-route cells stay at zero.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct OverviewExternalCosts {
    pub(super) raw_cost_usd: f64,
    pub(super) billable_cost_usd: f64,
    pub(super) profit_usd: f64,
}

impl OverviewExternalCosts {
    pub(super) fn from_row(row: &PgRow) -> anyhow::Result<Self> {
        Ok(Self {
            raw_cost_usd: row.try_get("account_raw_cost_usd")?,
            billable_cost_usd: row.try_get("account_billable_cost_usd")?,
            profit_usd: row.try_get("account_profit_usd")?,
        })
    }

    pub(super) fn add(&mut self, other: Self) {
        self.raw_cost_usd += other.raw_cost_usd;
        self.billable_cost_usd += other.billable_cost_usd;
        self.profit_usd += other.profit_usd;
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub(super) struct OverviewSeriesCell {
    pub(super) metrics: OverviewAccumulator,
    pub(super) costs: OverviewExternalCosts,
}

impl OverviewSeriesCell {
    pub(super) fn add(&mut self, metrics: OverviewAccumulator, costs: OverviewExternalCosts) {
        self.metrics.add(metrics);
        self.costs.add(costs);
    }

    pub(super) fn to_series_metrics(self) -> UsageOverviewSeriesMetrics {
        UsageOverviewSeriesMetrics {
            raw_cost_usd: self.costs.raw_cost_usd.max(0.0),
            billable_cost_usd: self.costs.billable_cost_usd.max(0.0),
            profit_usd: self.costs.profit_usd,
            ..self.metrics.to_series_metrics()
        }
    }
}

#[derive(Debug, Clone, Default)]
pub(super) struct OverviewSeriesAccumulator {
    pub(super) all: OverviewSeriesCell,
    pub(super) external: OverviewSeriesCell,
    pub(super) accounts: HashMap<String, OverviewSeriesCell>,
    pub(super) routes: HashMap<String, OverviewSeriesCell>,
}

#[derive(Debug, Default)]
pub(super) struct OverviewSeriesGroupMember {
    pub(super) label: Option<String>,
    pub(super) weight: f64,
    pub(super) requests: i64,
}

/// Collects the members of one breakdown across the whole range so every
/// bucket can be emitted in the same order and labels are sent once.
#[derive(Debug, Default)]
pub(super) struct OverviewSeriesGroupAccumulator {
    pub(super) members: HashMap<String, OverviewSeriesGroupMember>,
}

impl OverviewSeriesGroupAccumulator {
    pub(super) fn add(&mut self, key: &str, label: Option<&str>, weight: f64, requests: i64) {
        let member = self.members.entry(key.to_string()).or_default();
        if let Some(label) = label.map(str::trim).filter(|value| !value.is_empty()) {
            member.label = Some(label.to_string());
        }
        member.weight += weight;
        member.requests += requests;
    }

    pub(super) fn finish(
        self,
        default_label: impl Fn(&str) -> String,
    ) -> Vec<UsageOverviewSeriesGroup> {
        let mut members = self
            .members
            .into_iter()
            .filter(|(_, member)| member.requests > 0)
            .collect::<Vec<_>>();
        members.sort_by(|(left_key, left), (right_key, right)| {
            right
                .weight
                .total_cmp(&left.weight)
                .then_with(|| right.requests.cmp(&left.requests))
                .then_with(|| left_key.cmp(right_key))
        });
        members
            .into_iter()
            .map(|(key, member)| UsageOverviewSeriesGroup {
                label: member.label.unwrap_or_else(|| default_label(&key)),
                key,
            })
            .collect()
    }
}

#[derive(Debug, Default)]
pub(super) struct OverviewSeriesGroupsAccumulator {
    pub(super) accounts: OverviewSeriesGroupAccumulator,
    pub(super) routes: OverviewSeriesGroupAccumulator,
}

impl OverviewSeriesGroupsAccumulator {
    pub(super) fn finish(self) -> UsageOverviewSeriesGroups {
        UsageOverviewSeriesGroups {
            accounts: self.accounts.finish(|key| format!("#{key}")),
            routes: self.routes.finish(str::to_string),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub(super) struct OverviewPoolAccumulator {
    pub(super) metrics: OverviewAccumulator,
    /// `account_attempt` 维度：该账号的每次尝试（含被切走的失败）。
    pub(super) attempts: OverviewAccumulator,
    pub(super) label: Option<String>,
    /// 账号成本（上游原始成本 × 账号倍率）。
    pub(super) account_cost_usd: f64,
    pub(super) raw_cost_usd: f64,
    pub(super) shaped_cost_usd: f64,
    pub(super) uplifted_cost_usd: f64,
    pub(super) reported_cost_usd: f64,
    pub(super) billable_cost_usd: f64,
    pub(super) profit_usd: f64,
    pub(super) cost_floor_delta_usd: f64,
    pub(super) cost_floor_applied_requests: usize,
}

#[derive(Debug, Clone, Default)]
pub(super) struct OverviewRankAccumulator {
    pub(super) label: String,
    pub(super) requests: usize,
    pub(super) success_requests: usize,
    pub(super) error_requests: usize,
    pub(super) estimated_cost_usd: f64,
    pub(super) original_cost_usd: f64,
    pub(super) account_cost_usd: f64,
    pub(super) cache_read_input_tokens: i64,
    pub(super) cache_creation_input_tokens: i64,
    pub(super) uncached_input_tokens: i64,
    pub(super) duration_ms_sum: i64,
    pub(super) duration_ms_count: i64,
}

impl OverviewRankAccumulator {
    pub(super) fn add(&mut self, metrics: OverviewAccumulator) {
        self.requests = self
            .requests
            .saturating_add(metrics.requests.max(0) as usize);
        self.success_requests = self
            .success_requests
            .saturating_add(metrics.success_requests.max(0) as usize);
        self.error_requests = self
            .error_requests
            .saturating_add(metrics.error_requests.max(0) as usize);
        self.estimated_cost_usd += metrics.estimated_cost_usd.max(0.0);
        self.original_cost_usd += metrics.original_cost_usd.max(0.0);
        self.account_cost_usd += metrics.account_cost_usd.max(0.0);
        self.cache_read_input_tokens += metrics.cache_read_input_tokens.max(0);
        self.cache_creation_input_tokens += metrics.cache_creation_input_tokens.max(0);
        self.uncached_input_tokens += metrics.uncached_input_tokens.max(0);
        self.duration_ms_sum += metrics.duration_ms_sum.max(0);
        self.duration_ms_count += metrics.duration_ms_count.max(0);
    }

    pub(super) fn average_duration_ms(&self) -> f64 {
        if self.duration_ms_count > 0 {
            self.duration_ms_sum as f64 / self.duration_ms_count as f64
        } else {
            0.0
        }
    }
}

pub(super) fn overview_series_key(spec: &UsageOverviewSpec, bucket_start: DateTime<Utc>) -> String {
    if spec.granularity == "hour" {
        format!("hour:{}", bucket_start.to_rfc3339())
    } else {
        format!(
            "day:{}",
            bucket_start.with_timezone(&spec.offset).date_naive()
        )
    }
}

pub(super) fn overview_series_slots(
    spec: &UsageOverviewSpec,
) -> Vec<(String, DateTime<Utc>, String)> {
    if spec.granularity == "hour" {
        let mut slots = Vec::new();
        let mut cursor = spec.from;
        while cursor < spec.to {
            slots.push((
                overview_series_key(spec, cursor),
                cursor,
                cursor
                    .with_timezone(&spec.offset)
                    .format("%m-%d %H:00")
                    .to_string(),
            ));
            cursor += ChronoDuration::hours(1);
        }
        return slots;
    }

    let start = spec.from.with_timezone(&spec.offset).date_naive();
    let end = (spec.to - ChronoDuration::seconds(1))
        .with_timezone(&spec.offset)
        .date_naive();
    let mut date = start;
    let mut slots = Vec::new();
    while date <= end {
        let local_midnight = spec
            .offset
            .with_ymd_and_hms(date.year(), date.month(), date.day(), 0, 0, 0)
            .single()
            .expect("fixed offset local midnight")
            .with_timezone(&Utc);
        slots.push((
            format!("day:{}", date),
            local_midnight,
            date.format("%m-%d").to_string(),
        ));
        date += ChronoDuration::days(1);
    }
    slots
}

pub(super) fn overview_series_breakdown(
    order: &[UsageOverviewSeriesGroup],
    cells: &HashMap<String, OverviewSeriesCell>,
) -> Vec<UsageOverviewSeriesBreakdown> {
    // Absent members are omitted; the client treats a missing key as zero.
    order
        .iter()
        .filter_map(|group| {
            cells
                .get(&group.key)
                .map(|cell| UsageOverviewSeriesBreakdown {
                    key: group.key.clone(),
                    metrics: cell.to_series_metrics(),
                })
        })
        .collect()
}

pub(super) fn overview_series_points(
    spec: &UsageOverviewSpec,
    mut series: HashMap<String, OverviewSeriesAccumulator>,
    groups: &UsageOverviewSeriesGroups,
) -> Vec<UsageOverviewSeriesPoint> {
    overview_series_slots(spec)
        .into_iter()
        .map(|(key, bucket_start, label)| {
            let values = series.remove(&key).unwrap_or_default();
            UsageOverviewSeriesPoint {
                bucket_start: bucket_start.to_rfc3339(),
                label,
                all: values.all.to_series_metrics(),
                external: values.external.to_series_metrics(),
                accounts: overview_series_breakdown(&groups.accounts, &values.accounts),
                routes: overview_series_breakdown(&groups.routes, &values.routes),
            }
        })
        .collect()
}

pub(super) fn ranked_overview_rows(
    values: HashMap<String, OverviewRankAccumulator>,
) -> Vec<UsageOverviewRankRow> {
    let mut rows = values
        .into_iter()
        .map(|(key, value)| UsageOverviewRankRow {
            label: if value.label.is_empty() {
                key.clone()
            } else {
                value.label.clone()
            },
            key,
            requests: value.requests,
            error_requests: value.error_requests,
            estimated_cost_usd: value.estimated_cost_usd,
            success_requests: value.success_requests,
            cache_read_input_tokens: value.cache_read_input_tokens,
            cache_creation_input_tokens: value.cache_creation_input_tokens,
            uncached_input_tokens: value.uncached_input_tokens,
            original_cost_usd: value.original_cost_usd,
            account_cost_usd: value.account_cost_usd,
            average_duration_ms: value.average_duration_ms(),
        })
        .collect::<Vec<_>>();
    rows.sort_by(|left, right| {
        right
            .requests
            .cmp(&left.requests)
            .then_with(|| right.estimated_cost_usd.total_cmp(&left.estimated_cost_usd))
            .then_with(|| left.key.cmp(&right.key))
    });
    rows
}

pub(super) fn row_i64_to_u64(row: &PgRow, column: &str) -> anyhow::Result<u64> {
    let value: i64 = row.try_get(column)?;
    Ok(value.max(0) as u64)
}

pub(super) fn dashboard_window_from_row(row: PgRow) -> anyhow::Result<UsageDashboardWindow> {
    let from: DateTime<Utc> = row.try_get("from_at")?;
    let to: DateTime<Utc> = row.try_get("to_at")?;
    let total_requests = row_i64_to_usize(&row, "total_requests")?;
    let error_requests = row_i64_to_usize(&row, "error_requests")?;
    let total_input_tokens: i64 = row.try_get("total_input_tokens")?;
    let total_cache_read_input_tokens: i64 = row.try_get("total_cache_read_input_tokens")?;
    let p95_duration_ms: i64 = row.try_get("p95_duration_ms")?;

    Ok(UsageDashboardWindow {
        key: row.try_get("key")?,
        label: row.try_get("label")?,
        from: from.to_rfc3339(),
        to: to.to_rfc3339(),
        summary: UsageDashboardSummary {
            total_requests,
            success_requests: row_i64_to_usize(&row, "success_requests")?,
            error_requests,
            error_rate: usage_ratio(error_requests, total_requests),
            stream_requests: row_i64_to_usize(&row, "stream_requests")?,
            non_stream_requests: row_i64_to_usize(&row, "non_stream_requests")?,
            high_cache_requests: row_i64_to_usize(&row, "high_cache_requests")?,
            total_input_tokens,
            billable_input_tokens: row.try_get("billable_input_tokens")?,
            total_output_tokens: row.try_get("total_output_tokens")?,
            total_cache_read_input_tokens,
            total_cache_creation_input_tokens: row.try_get("total_cache_creation_input_tokens")?,
            cache_read_ratio: token_ratio(total_cache_read_input_tokens, total_input_tokens),
            total_estimated_cost_usd: row.try_get("total_estimated_cost_usd")?,
            total_original_cost_usd: row.try_get("total_original_cost_usd")?,

            priced_requests: row_i64_to_usize(&row, "priced_requests")?,
            unpriced_requests: row_i64_to_usize(&row, "unpriced_requests")?,
            average_duration_ms: row.try_get("average_duration_ms")?,
            p95_duration_ms: p95_duration_ms.max(0) as u64,

            simulated_requests: row_i64_to_usize(&row, "simulated_requests")?,
            upstream_metadata_requests: row_i64_to_usize(&row, "upstream_metadata_requests")?,
            account_billing: UsageAccountBillingSummary {
                requests: row_i64_to_usize(&row, "account_requests")?,
                priced_requests: row_i64_to_usize(&row, "account_priced_requests")?,
                unpriced_requests: row_i64_to_usize(&row, "account_unpriced_requests")?,
                cost_floor_applied_requests: row_i64_to_usize(
                    &row,
                    "account_cost_floor_applied_requests",
                )?,
                raw_cost_usd: row.try_get("account_raw_cost_usd")?,
                shaped_cost_usd: row.try_get("account_shaped_cost_usd")?,
                uplifted_cost_usd: row.try_get("account_uplifted_cost_usd")?,
                profit_usd: row.try_get("account_profit_usd")?,
                reported_cost_usd: row.try_get("account_reported_cost_usd")?,
                billable_cost_usd: row.try_get("account_billable_cost_usd")?,
                cost_floor_delta_usd: row.try_get("account_cost_floor_delta_usd")?,
            },
            account_billing_by_pool: Vec::new(),
            status_breakdown: Vec::new(),
            usage_source_breakdown: Vec::new(),
        },
    })
}

pub(super) fn usage_dashboard_window_from_series_point(
    point: UsageSeriesPoint,
) -> UsageDashboardWindow {
    let total_requests = point.requests;
    let error_requests = point.error_requests;
    UsageDashboardWindow {
        key: point.key,
        label: point.label,
        from: point.from,
        to: point.to,
        summary: UsageDashboardSummary {
            total_requests,
            success_requests: point.success_requests,
            error_requests,
            error_rate: usage_ratio(error_requests, total_requests),
            stream_requests: 0,
            non_stream_requests: 0,
            high_cache_requests: 0,
            total_input_tokens: point.total_input_tokens,
            billable_input_tokens: point.billable_input_tokens,
            total_output_tokens: point.total_output_tokens,
            total_cache_read_input_tokens: 0,
            total_cache_creation_input_tokens: 0,
            cache_read_ratio: 0.0,
            total_estimated_cost_usd: point.total_estimated_cost_usd,
            total_original_cost_usd: point.total_original_cost_usd,

            priced_requests: 0,
            unpriced_requests: 0,
            average_duration_ms: 0.0,
            p95_duration_ms: 0,

            simulated_requests: 0,
            upstream_metadata_requests: 0,
            account_billing: UsageAccountBillingSummary::default(),
            account_billing_by_pool: Vec::new(),
            status_breakdown: Vec::new(),
            usage_source_breakdown: Vec::new(),
        },
    }
}

pub(super) fn series_point_from_row(row: PgRow) -> anyhow::Result<UsageSeriesPoint> {
    let from: DateTime<Utc> = row.try_get("from_at")?;
    let to: DateTime<Utc> = row.try_get("to_at")?;
    Ok(UsageSeriesPoint {
        key: row.try_get("key")?,
        label: row.try_get("label")?,
        from: from.to_rfc3339(),
        to: to.to_rfc3339(),
        requests: row_i64_to_usize(&row, "requests")?,
        success_requests: row_i64_to_usize(&row, "success_requests")?,
        error_requests: row_i64_to_usize(&row, "error_requests")?,
        total_input_tokens: row.try_get("total_input_tokens")?,
        billable_input_tokens: row.try_get("billable_input_tokens")?,
        total_output_tokens: row.try_get("total_output_tokens")?,
        total_estimated_cost_usd: row.try_get("total_estimated_cost_usd")?,
        total_original_cost_usd: row.try_get("total_original_cost_usd")?,
    })
}

pub(super) fn usage_aggregate_from_row(row: PgRow) -> anyhow::Result<UsageAggregate> {
    Ok(UsageAggregate {
        key: row.try_get("key")?,
        label: row.try_get("label")?,
        requests: row_i64_to_usize(&row, "requests")?,
        cache_read_input_tokens: row.try_get("cache_read_input_tokens")?,
        cache_creation_input_tokens: row.try_get("cache_creation_input_tokens")?,
        estimated_cost_usd: row.try_get("estimated_cost_usd")?,
        original_cost_usd: row.try_get("original_cost_usd")?,
    })
}

pub(super) fn usage_top_aggregate_from_row(row: PgRow) -> anyhow::Result<UsageTopAggregate> {
    Ok(UsageTopAggregate {
        key: row.try_get("key")?,
        label: row.try_get("label")?,
        requests: row_i64_to_usize(&row, "requests")?,
        error_requests: row_i64_to_usize(&row, "error_requests")?,
        total_input_tokens: row.try_get("total_input_tokens")?,
        billable_input_tokens: row.try_get("billable_input_tokens")?,
        total_output_tokens: row.try_get("total_output_tokens")?,
        total_cache_read_input_tokens: row.try_get("total_cache_read_input_tokens")?,
        total_cache_creation_input_tokens: row.try_get("total_cache_creation_input_tokens")?,
        total_estimated_cost_usd: row.try_get("total_estimated_cost_usd")?,
        total_original_cost_usd: row.try_get("total_original_cost_usd")?,
    })
}

pub(super) fn usage_ratio(part: usize, total: usize) -> f64 {
    if total == 0 {
        0.0
    } else {
        part as f64 / total as f64
    }
}

pub(super) fn token_ratio(part: i64, total: i64) -> f64 {
    if total <= 0 {
        0.0
    } else {
        part.max(0) as f64 / total as f64
    }
}

pub(super) fn usage_status_label(value: &str) -> String {
    match value {
        "success" => "成功",
        "error" => "错误",
        "stream_error" => "流错误",
        "upstream_timeout" => "上游超时",
        "client_dropped" => "客户端断开",
        _ => value,
    }
    .to_string()
}

pub(super) fn usage_source_label(value: &str) -> String {
    match value {
        "upstream_metadata" => "上游 metadata",
        "local_prompt_cache" => "本地 prompt cache",
        "context_estimate" => "上下文估算",
        "request_estimate" => "请求估算",
        "none" => "无缓存",
        _ => value,
    }
    .to_string()
}
