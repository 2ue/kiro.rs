use std::{future::Future, pin::Pin};

use chrono::{DateTime, Utc};

use super::*;
use crate::common::contracts::key_limits::KeyUsageDelta;

pub type UsageFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;
pub type UsageRecordObserver = fn(&UsageRecord);

pub type UsageDashboardWindowsData = (String, String, Vec<UsageDashboardWindow>);
pub type UsageDashboardSeriesData = (String, String, UsageDashboardSeries);
pub type UsageDashboardTopData = (String, UsageDashboardTop);
pub type UsageDashboardBreakdownData = (
    String,
    String,
    String,
    Vec<UsageBreakdownItem>,
    Vec<UsageBreakdownItem>,
);
pub type UsageDashboardAccountBillingData =
    (String, String, String, Vec<UsageAccountBillingByPool>);

#[cfg(test)]
pub(crate) fn ignore_usage_record(_: &UsageRecord) {}

pub trait UsagePersistence: Send + Sync {
    fn platform_statistics<'a>(
        &'a self,
        _platform: crate::common::contracts::platform::Platform,
        _query: UsageStatisticsQuery,
    ) -> UsageFuture<'a, anyhow::Result<Value>> {
        Box::pin(async {
            anyhow::bail!("platform statistics is unsupported by this persistence authority")
        })
    }

    fn record_batch<'a>(&'a self, records: Vec<UsageRecord>)
    -> UsageFuture<'a, anyhow::Result<()>>;
    fn soft_delete_cleanup_watermark<'a>(
        &'a self,
    ) -> UsageFuture<'a, anyhow::Result<Option<DateTime<Utc>>>>;
    fn platform_cleanup_watermark<'a>(
        &'a self,
        _platform: crate::common::contracts::platform::Platform,
    ) -> UsageFuture<'a, anyhow::Result<Option<DateTime<Utc>>>> {
        Box::pin(async { Ok(None) })
    }
    fn query<'a>(
        &'a self,
        query: UsageRecordQuery,
    ) -> UsageFuture<'a, anyhow::Result<UsageRecordsResult>>;
    fn query_page<'a>(
        &'a self,
        query: UsageRecordQuery,
        page: usize,
        limit: usize,
    ) -> UsageFuture<'a, anyhow::Result<UsageRecordsPageResult>>;
    fn summary<'a>(
        &'a self,
        high_cache_threshold: i32,
    ) -> UsageFuture<'a, anyhow::Result<UsageSummary>>;
    fn dashboard<'a>(
        &'a self,
        timezone: Option<&'a str>,
        high_cache_threshold: i32,
    ) -> UsageFuture<'a, anyhow::Result<UsageDashboardResponse>>;
    fn dashboard_windows_only<'a>(
        &'a self,
        timezone: Option<&'a str>,
        high_cache_threshold: i32,
    ) -> UsageFuture<'a, anyhow::Result<UsageDashboardWindowsData>>;
    fn dashboard_series_only<'a>(
        &'a self,
        timezone: Option<&'a str>,
    ) -> UsageFuture<'a, anyhow::Result<UsageDashboardSeriesData>>;
    fn dashboard_top_only<'a>(&'a self) -> UsageFuture<'a, anyhow::Result<UsageDashboardTopData>>;
    fn dashboard_top_for_window<'a>(
        &'a self,
        timezone: Option<&'a str>,
        window_key: &'a str,
    ) -> UsageFuture<'a, anyhow::Result<UsageDashboardTopData>>;
    fn dashboard_breakdown_only<'a>(
        &'a self,
        timezone: Option<&'a str>,
        window_key: &'a str,
    ) -> UsageFuture<'a, anyhow::Result<UsageDashboardBreakdownData>>;
    fn dashboard_account_billing_only<'a>(
        &'a self,
        timezone: Option<&'a str>,
        window_key: &'a str,
    ) -> UsageFuture<'a, anyhow::Result<UsageDashboardAccountBillingData>>;
    fn dashboard_overview<'a>(
        &'a self,
        spec: &'a UsageOverviewSpec,
    ) -> UsageFuture<'a, anyhow::Result<UsageOverviewResponse>>;
    fn account_latency<'a>(
        &'a self,
        spec: &'a UsageOverviewSpec,
        account_id: Option<u64>,
    ) -> UsageFuture<'a, anyhow::Result<UsageAccountLatencyResponse>>;
    fn route_latency<'a>(
        &'a self,
        spec: &'a UsageOverviewSpec,
    ) -> UsageFuture<'a, anyhow::Result<UsageRouteLatencyResponse>>;
    fn account_usage_risk<'a>(
        &'a self,
        query: UsageAccountRiskQuery,
        cost_config: UsageAccountRiskCostConfig,
    ) -> UsageFuture<'a, anyhow::Result<UsageAccountRiskResponse>>;
}

pub trait UsageObservability: Send + Sync {
    fn is_observability(&self) -> bool;
    fn note_usage_cleanup_watermark(&self, cutoff: DateTime<Utc>) -> i64;
    fn advance_usage_cleanup_watermark<'a>(
        &'a self,
        cutoff: DateTime<Utc>,
    ) -> UsageFuture<'a, anyhow::Result<i64>>;
    fn note_platform_cleanup_watermark(
        &self,
        _platform: crate::common::contracts::platform::Platform,
        cutoff: DateTime<Utc>,
    ) -> i64 {
        cutoff.timestamp_micros().max(0)
    }
    fn advance_platform_cleanup_watermark<'a>(
        &'a self,
        _platform: crate::common::contracts::platform::Platform,
        _cutoff: DateTime<Utc>,
    ) -> UsageFuture<'a, anyhow::Result<i64>> {
        Box::pin(async { anyhow::bail!("platform cleanup watermark is unsupported") })
    }
    fn record_usage_summary<'a>(
        &'a self,
        record: &'a UsageRecord,
    ) -> UsageFuture<'a, anyhow::Result<bool>>;
    fn usage_records_page<'a>(
        &'a self,
        query: UsageRecordQuery,
        page: usize,
        limit: usize,
    ) -> UsageFuture<'a, anyhow::Result<Option<UsageRecordsPageResult>>>;
    fn usage_summary<'a>(
        &'a self,
        high_cache_threshold: i32,
    ) -> UsageFuture<'a, anyhow::Result<Option<UsageSummary>>>;
    fn usage_dashboard<'a>(
        &'a self,
        timezone: Option<&'a str>,
        high_cache_threshold: i32,
    ) -> UsageFuture<'a, anyhow::Result<Option<UsageDashboardResponse>>>;
    fn usage_dashboard_windows_only<'a>(
        &'a self,
        timezone: Option<&'a str>,
        high_cache_threshold: i32,
    ) -> UsageFuture<'a, anyhow::Result<Option<UsageDashboardWindowsData>>>;
    fn usage_dashboard_series_only<'a>(
        &'a self,
        timezone: Option<&'a str>,
    ) -> UsageFuture<'a, anyhow::Result<Option<UsageDashboardSeriesData>>>;
    fn usage_dashboard_top_only<'a>(
        &'a self,
    ) -> UsageFuture<'a, anyhow::Result<Option<UsageDashboardTopData>>>;
}

#[derive(Clone)]
pub struct KeyUsageUpdate {
    pub request_id: String,
    pub created_micros: i64,
    pub sequence: i64,
    pub windows: Vec<(String, Option<u64>)>,
    pub usage: KeyUsageDelta,
}

pub trait KeyUsageCounterStore: Send + Sync {
    fn hash_get_f64<'a>(
        &'a self,
        key: &'a str,
        field: &'a str,
    ) -> UsageFuture<'a, anyhow::Result<Option<f64>>>;
    fn apply_key_usage(&self, update: KeyUsageUpdate) -> UsageFuture<'_, anyhow::Result<()>>;
    fn hash_init_if_absent<'a>(
        &'a self,
        key: &'a str,
        marker: &'a str,
        fields: &'a [(&'a str, f64)],
        ttl_secs: Option<u64>,
    ) -> UsageFuture<'a, anyhow::Result<bool>>;
    fn hash_replace<'a>(
        &'a self,
        key: &'a str,
        marker: &'a str,
        fields: &'a [(&'a str, f64)],
        ttl_secs: Option<u64>,
    ) -> UsageFuture<'a, anyhow::Result<()>>;
}

pub trait KeyUsageHistory: Send + Sync {
    fn request_key_usage_since<'a>(
        &'a self,
        key_id: &'a str,
        since: Option<DateTime<Utc>>,
    ) -> UsageFuture<'a, anyhow::Result<KeyUsageDelta>>;
}
