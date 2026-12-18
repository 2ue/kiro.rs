use super::*;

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
