use super::*;

/// Accumulates the overview totals (`account_cost_usd`, raw tokens) per rollup row for the
/// targeted backfill of the two columns added after launch.
#[derive(Default)]
pub(in crate::storage::postgres) struct UsageOverviewTotalsBackfill {
    pub(in crate::storage::postgres) totals: HashMap<(&'static str, String), (f64, i64)>,
    pub(in crate::storage::postgres) time_buckets:
        HashMap<(DateTime<Utc>, &'static str, String), (f64, i64)>,
}

impl UsageOverviewTotalsBackfill {
    pub(in crate::storage::postgres) fn add_record(
        &mut self,
        record: &UsageRecord,
        include_platform: bool,
    ) {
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

    pub(in crate::storage::postgres) async fn apply(
        self,
        tx: &mut Transaction<'_, Postgres>,
    ) -> anyhow::Result<()> {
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
pub(in crate::storage::postgres) struct UsageCompatInputBackfill {
    pub(in crate::storage::postgres) totals: HashMap<(&'static str, String), i64>,
    pub(in crate::storage::postgres) time_buckets:
        HashMap<(DateTime<Utc>, &'static str, String), i64>,
}

impl UsageCompatInputBackfill {
    pub(in crate::storage::postgres) fn add_record(
        &mut self,
        record: &UsageRecord,
        include_platform: bool,
    ) {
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

    pub(in crate::storage::postgres) async fn apply(
        self,
        tx: &mut Transaction<'_, Postgres>,
    ) -> anyhow::Result<()> {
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
