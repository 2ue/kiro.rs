use chrono::{DateTime, Utc};

use super::postgres::{PostgresStore, PostgresUsageStore};
use super::redis::RedisStore;
use crate::usage::key_limits::KeyUsageDelta;
use crate::usage::ports::{
    KeyUsageCounterStore, KeyUsageHistory, UsageDashboardAccountBillingData,
    UsageDashboardBreakdownData, UsageDashboardSeriesData, UsageDashboardTopData,
    UsageDashboardWindowsData, UsageFuture, UsageObservability, UsagePersistence,
};
use crate::usage::*;

impl UsagePersistence for PostgresUsageStore {
    fn platform_statistics<'a>(
        &'a self,
        platform: crate::common::contracts::platform::Platform,
        query: UsageStatisticsQuery,
    ) -> UsageFuture<'a, anyhow::Result<serde_json::Value>> {
        Box::pin(PostgresUsageStore::platform_statistics(
            self, platform, query,
        ))
    }

    fn record_batch<'a>(
        &'a self,
        records: Vec<UsageRecord>,
    ) -> UsageFuture<'a, anyhow::Result<()>> {
        Box::pin(PostgresUsageStore::record_batch(self, records))
    }

    fn soft_delete_cleanup_watermark<'a>(
        &'a self,
    ) -> UsageFuture<'a, anyhow::Result<Option<DateTime<Utc>>>> {
        Box::pin(PostgresUsageStore::soft_delete_cleanup_watermark(self))
    }

    fn platform_cleanup_watermark<'a>(
        &'a self,
        platform: crate::common::contracts::platform::Platform,
    ) -> UsageFuture<'a, anyhow::Result<Option<DateTime<Utc>>>> {
        Box::pin(PostgresUsageStore::platform_cleanup_watermark(
            self, platform,
        ))
    }
    fn query<'a>(
        &'a self,
        query: UsageRecordQuery,
    ) -> UsageFuture<'a, anyhow::Result<UsageRecordsResult>> {
        Box::pin(PostgresUsageStore::query(self, query))
    }

    fn query_page<'a>(
        &'a self,
        query: UsageRecordQuery,
        page: usize,
        limit: usize,
    ) -> UsageFuture<'a, anyhow::Result<UsageRecordsPageResult>> {
        Box::pin(PostgresUsageStore::query_page(self, query, page, limit))
    }

    fn summary<'a>(
        &'a self,
        high_cache_threshold: i32,
    ) -> UsageFuture<'a, anyhow::Result<UsageSummary>> {
        Box::pin(PostgresUsageStore::summary(self, high_cache_threshold))
    }

    fn dashboard<'a>(
        &'a self,
        timezone: Option<&'a str>,
        high_cache_threshold: i32,
    ) -> UsageFuture<'a, anyhow::Result<UsageDashboardResponse>> {
        Box::pin(PostgresUsageStore::dashboard(
            self,
            timezone,
            high_cache_threshold,
        ))
    }

    fn dashboard_windows_only<'a>(
        &'a self,
        timezone: Option<&'a str>,
        high_cache_threshold: i32,
    ) -> UsageFuture<'a, anyhow::Result<UsageDashboardWindowsData>> {
        Box::pin(PostgresUsageStore::dashboard_windows_only(
            self,
            timezone,
            high_cache_threshold,
        ))
    }

    fn dashboard_series_only<'a>(
        &'a self,
        timezone: Option<&'a str>,
    ) -> UsageFuture<'a, anyhow::Result<UsageDashboardSeriesData>> {
        Box::pin(PostgresUsageStore::dashboard_series_only(self, timezone))
    }

    fn dashboard_top_only<'a>(&'a self) -> UsageFuture<'a, anyhow::Result<UsageDashboardTopData>> {
        Box::pin(PostgresUsageStore::dashboard_top_only(self))
    }

    fn dashboard_top_for_window<'a>(
        &'a self,
        timezone: Option<&'a str>,
        window_key: &'a str,
    ) -> UsageFuture<'a, anyhow::Result<UsageDashboardTopData>> {
        Box::pin(PostgresUsageStore::dashboard_top_for_window(
            self, timezone, window_key,
        ))
    }

    fn dashboard_breakdown_only<'a>(
        &'a self,
        timezone: Option<&'a str>,
        window_key: &'a str,
    ) -> UsageFuture<'a, anyhow::Result<UsageDashboardBreakdownData>> {
        Box::pin(PostgresUsageStore::dashboard_breakdown_only(
            self, timezone, window_key,
        ))
    }

    fn dashboard_account_billing_only<'a>(
        &'a self,
        timezone: Option<&'a str>,
        window_key: &'a str,
    ) -> UsageFuture<'a, anyhow::Result<UsageDashboardAccountBillingData>> {
        Box::pin(PostgresUsageStore::dashboard_account_billing_only(
            self, timezone, window_key,
        ))
    }

    fn dashboard_overview<'a>(
        &'a self,
        spec: &'a UsageOverviewSpec,
    ) -> UsageFuture<'a, anyhow::Result<UsageOverviewResponse>> {
        Box::pin(PostgresUsageStore::dashboard_overview(self, spec))
    }

    fn account_latency<'a>(
        &'a self,
        spec: &'a UsageOverviewSpec,
        account_id: Option<u64>,
    ) -> UsageFuture<'a, anyhow::Result<UsageAccountLatencyResponse>> {
        Box::pin(PostgresUsageStore::account_latency(self, spec, account_id))
    }

    fn route_latency<'a>(
        &'a self,
        spec: &'a UsageOverviewSpec,
    ) -> UsageFuture<'a, anyhow::Result<UsageRouteLatencyResponse>> {
        Box::pin(PostgresUsageStore::route_latency(self, spec))
    }

    fn account_usage_risk<'a>(
        &'a self,
        query: UsageAccountRiskQuery,
        cost_config: UsageAccountRiskCostConfig,
    ) -> UsageFuture<'a, anyhow::Result<UsageAccountRiskResponse>> {
        Box::pin(PostgresUsageStore::account_usage_risk(
            self,
            query,
            cost_config,
        ))
    }
}

impl UsageObservability for RedisStore {
    fn is_observability(&self) -> bool {
        RedisStore::is_observability(self)
    }

    fn note_usage_cleanup_watermark(&self, cutoff: DateTime<Utc>) -> i64 {
        RedisStore::note_usage_cleanup_watermark(self, cutoff)
    }

    fn advance_usage_cleanup_watermark<'a>(
        &'a self,
        cutoff: DateTime<Utc>,
    ) -> UsageFuture<'a, anyhow::Result<i64>> {
        Box::pin(RedisStore::advance_usage_cleanup_watermark(self, cutoff))
    }

    fn note_platform_cleanup_watermark(
        &self,
        platform: crate::common::contracts::platform::Platform,
        cutoff: DateTime<Utc>,
    ) -> i64 {
        RedisStore::note_platform_cleanup_watermark(self, platform, cutoff)
    }
    fn advance_platform_cleanup_watermark<'a>(
        &'a self,
        platform: crate::common::contracts::platform::Platform,
        cutoff: DateTime<Utc>,
    ) -> UsageFuture<'a, anyhow::Result<i64>> {
        Box::pin(RedisStore::advance_platform_cleanup_watermark(
            self, platform, cutoff,
        ))
    }
    fn record_usage_summary<'a>(
        &'a self,
        record: &'a UsageRecord,
    ) -> UsageFuture<'a, anyhow::Result<bool>> {
        Box::pin(RedisStore::record_usage_summary(self, record))
    }

    fn usage_records_page<'a>(
        &'a self,
        query: UsageRecordQuery,
        page: usize,
        limit: usize,
    ) -> UsageFuture<'a, anyhow::Result<Option<UsageRecordsPageResult>>> {
        Box::pin(RedisStore::usage_records_page(self, query, page, limit))
    }

    fn usage_summary<'a>(
        &'a self,
        high_cache_threshold: i32,
    ) -> UsageFuture<'a, anyhow::Result<Option<UsageSummary>>> {
        Box::pin(RedisStore::usage_summary(self, high_cache_threshold))
    }

    fn usage_dashboard<'a>(
        &'a self,
        timezone: Option<&'a str>,
        high_cache_threshold: i32,
    ) -> UsageFuture<'a, anyhow::Result<Option<UsageDashboardResponse>>> {
        Box::pin(RedisStore::usage_dashboard(
            self,
            timezone,
            high_cache_threshold,
        ))
    }

    fn usage_dashboard_windows_only<'a>(
        &'a self,
        timezone: Option<&'a str>,
        high_cache_threshold: i32,
    ) -> UsageFuture<'a, anyhow::Result<Option<UsageDashboardWindowsData>>> {
        Box::pin(RedisStore::usage_dashboard_windows_only(
            self,
            timezone,
            high_cache_threshold,
        ))
    }

    fn usage_dashboard_series_only<'a>(
        &'a self,
        timezone: Option<&'a str>,
    ) -> UsageFuture<'a, anyhow::Result<Option<UsageDashboardSeriesData>>> {
        Box::pin(RedisStore::usage_dashboard_series_only(self, timezone))
    }

    fn usage_dashboard_top_only<'a>(
        &'a self,
    ) -> UsageFuture<'a, anyhow::Result<Option<UsageDashboardTopData>>> {
        Box::pin(RedisStore::usage_dashboard_top_only(self))
    }
}

impl KeyUsageCounterStore for RedisStore {
    fn hash_get_f64<'a>(
        &'a self,
        key: &'a str,
        field: &'a str,
    ) -> UsageFuture<'a, anyhow::Result<Option<f64>>> {
        Box::pin(RedisStore::hash_get_f64(self, key, field))
    }
    fn hash_incr_by_float<'a>(
        &'a self,
        key: &'a str,
        marker: &'a str,
        fields: &'a [(&'a str, f64)],
        ttl_secs: Option<u64>,
    ) -> UsageFuture<'a, anyhow::Result<()>> {
        Box::pin(RedisStore::hash_incr_by_float(
            self, key, marker, fields, ttl_secs,
        ))
    }
    fn hash_init_if_absent<'a>(
        &'a self,
        key: &'a str,
        marker: &'a str,
        fields: &'a [(&'a str, f64)],
        ttl_secs: Option<u64>,
    ) -> UsageFuture<'a, anyhow::Result<bool>> {
        Box::pin(RedisStore::hash_init_if_absent(
            self, key, marker, fields, ttl_secs,
        ))
    }
    fn hash_replace<'a>(
        &'a self,
        key: &'a str,
        marker: &'a str,
        fields: &'a [(&'a str, f64)],
        ttl_secs: Option<u64>,
    ) -> UsageFuture<'a, anyhow::Result<()>> {
        Box::pin(RedisStore::hash_replace(
            self, key, marker, fields, ttl_secs,
        ))
    }
}

impl KeyUsageHistory for PostgresStore {
    fn request_key_usage_since<'a>(
        &'a self,
        key_id: &'a str,
        since: Option<DateTime<Utc>>,
    ) -> UsageFuture<'a, anyhow::Result<KeyUsageDelta>> {
        Box::pin(async move {
            let totals = PostgresStore::request_key_usage_since(self, key_id, since).await?;
            Ok(KeyUsageDelta {
                cost_usd: totals.cost_usd,
                credits: totals.credits,
                tokens: totals.tokens,
            })
        })
    }
}
