#[allow(unused_imports)]
use super::*;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageAggregate {
    pub key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub requests: usize,
    pub cache_read_input_tokens: i64,
    pub cache_creation_input_tokens: i64,
    pub estimated_cost_usd: f64,
    #[serde(default)]
    pub original_cost_usd: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageRealtimeStats {
    pub window_seconds: u32,
    pub requests: usize,
    #[serde(default)]
    pub success_requests: usize,
    #[serde(default)]
    pub error_requests: usize,
    pub rpm: f64,
    #[serde(default)]
    pub success_rpm: f64,
    #[serde(default)]
    pub error_rpm: f64,
    pub input_tpm: f64,
    pub output_tpm: f64,
    pub total_tpm: f64,
    pub billable_tpm: f64,
}

impl UsageRealtimeStats {
    pub fn empty(window_seconds: u32) -> Self {
        Self {
            window_seconds,
            requests: 0,
            success_requests: 0,
            error_requests: 0,
            rpm: 0.0,
            success_rpm: 0.0,
            error_rpm: 0.0,
            input_tpm: 0.0,
            output_tpm: 0.0,
            total_tpm: 0.0,
            billable_tpm: 0.0,
        }
    }

    pub fn from_totals_with_status(
        window_seconds: u32,
        requests: usize,
        success_requests: usize,
        error_requests: usize,
        input_tokens: i64,
        output_tokens: i64,
        billable_input_tokens: i64,
    ) -> Self {
        let scale = if window_seconds == 0 {
            0.0
        } else {
            60.0 / window_seconds as f64
        };
        let input_tpm = input_tokens.max(0) as f64 * scale;
        let output_tpm = output_tokens.max(0) as f64 * scale;
        Self {
            window_seconds,
            requests,
            success_requests,
            error_requests,
            rpm: requests as f64 * scale,
            success_rpm: success_requests as f64 * scale,
            error_rpm: error_requests as f64 * scale,
            input_tpm,
            output_tpm,
            total_tpm: input_tpm + output_tpm,
            billable_tpm: (billable_input_tokens.max(0) + output_tokens.max(0)) as f64 * scale,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageSummary {
    pub total_requests: usize,
    pub success_requests: usize,
    pub error_requests: usize,
    pub high_cache_requests: usize,
    pub total_input_tokens: i64,
    pub total_output_tokens: i64,
    pub total_cache_read_input_tokens: i64,
    pub total_cache_creation_input_tokens: i64,
    pub total_estimated_cost_usd: f64,
    #[serde(default)]
    pub total_original_cost_usd: f64,
    #[serde(default)]
    pub priced_requests: usize,
    pub unpriced_requests: usize,
    pub local_prompt_cache_requests: usize,
    pub local_prompt_cache_input_tokens: i64,
    pub local_prompt_cache_read_input_tokens: i64,
    pub local_prompt_cache_creation_input_tokens: i64,
    pub simulated_requests: usize,
    pub upstream_metadata_requests: usize,
    pub account_billing: UsageAccountBillingSummary,
    pub realtime: UsageRealtimeStats,
    pub top_credentials: Vec<UsageAggregate>,
    pub top_conversations: Vec<UsageAggregate>,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageAccountBillingSummary {
    pub requests: usize,
    pub priced_requests: usize,
    pub unpriced_requests: usize,
    pub cost_floor_applied_requests: usize,
    pub raw_cost_usd: f64,
    pub shaped_cost_usd: f64,
    pub uplifted_cost_usd: f64,
    pub profit_usd: f64,
    pub reported_cost_usd: f64,
    pub billable_cost_usd: f64,
    pub cost_floor_delta_usd: f64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageAccountBillingByPool {
    pub pool_id: u64,
    pub pool_name: String,
    pub requests: usize,
    pub priced_requests: usize,
    pub unpriced_requests: usize,
    pub cost_floor_applied_requests: usize,
    pub raw_cost_usd: f64,
    pub shaped_cost_usd: f64,
    pub uplifted_cost_usd: f64,
    pub profit_usd: f64,
    pub reported_cost_usd: f64,
    pub billable_cost_usd: f64,
    pub cost_floor_delta_usd: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageDashboardResponse {
    pub generated_at: String,
    pub timezone: String,
    pub windows: Vec<UsageDashboardWindow>,
    pub series: UsageDashboardSeries,
    pub top: UsageDashboardTop,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageDashboardWindowsResponse {
    pub generated_at: String,
    pub timezone: String,
    pub windows: Vec<UsageDashboardWindow>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageDashboardSeriesResponse {
    pub generated_at: String,
    pub timezone: String,
    pub series: UsageDashboardSeries,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageDashboardTopResponse {
    pub generated_at: String,
    pub top: UsageDashboardTop,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageDashboardBreakdownResponse {
    pub generated_at: String,
    pub timezone: String,
    pub window_key: String,
    pub status_breakdown: Vec<UsageBreakdownItem>,
    pub usage_source_breakdown: Vec<UsageBreakdownItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageDashboardAccountBillingResponse {
    pub generated_at: String,
    pub timezone: String,
    pub window_key: String,
    pub account_billing_by_pool: Vec<UsageAccountBillingByPool>,
}

#[derive(Debug, Clone)]
pub struct UsageAccountRiskQuery {
    pub timezone: String,
    pub window_key: String,
    pub window_label: String,
    pub from: DateTime<Utc>,
    pub to: DateTime<Utc>,
    pub warning_threshold_tokens: i64,
    pub critical_threshold_tokens: i64,
    pub pool_id: Option<u64>,
    pub endpoint: Option<String>,
    pub model: Option<String>,
    pub stream: Option<bool>,
    pub limit: usize,
}

#[derive(Debug, Clone, Copy)]
pub struct UsageAccountRiskCostConfig {
    pub cost_floor_enabled: bool,
    pub cost_floor_margin_percent: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageAccountRiskResponse {
    pub generated_at: String,
    pub timezone: String,
    pub window: UsageAccountRiskWindow,
    pub thresholds: UsageAccountRiskThresholds,
    pub filters: UsageAccountRiskFilters,
    pub totals: UsageAccountRiskTotals,
    pub raw_cache: UsageAccountRiskCacheStats,
    pub reported_cache: UsageAccountRiskCacheStats,
    pub cost: UsageAccountRiskCostStats,
    pub buckets: Vec<UsageAccountRiskBucket>,
    pub by_pool: Vec<UsageAccountRiskGroup>,
    pub by_path: Vec<UsageAccountRiskGroup>,
    pub by_model: Vec<UsageAccountRiskGroup>,
    pub samples: Vec<UsageAccountRiskSample>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageAccountRiskWindow {
    pub key: String,
    pub label: String,
    pub from: String,
    pub to: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageAccountRiskThresholds {
    pub warning_tokens: i64,
    pub critical_tokens: i64,
    pub cost_floor_enabled: bool,
    pub cost_floor_margin_percent: u32,
    pub cost_target_multiplier: f64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageAccountRiskFilters {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pool_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream: Option<bool>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageAccountRiskTotals {
    pub records: usize,
    pub success_records: usize,
    pub error_records: usize,
    pub stream_records: usize,
    pub non_stream_records: usize,
    pub priced_records: usize,
    pub unpriced_records: usize,
    pub raw_usage_records: usize,
    pub reported_usage_records: usize,
    pub missing_account_billing_records: usize,
    pub output_zero_records: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageAccountRiskCacheStats {
    pub min_read_tokens: i64,
    pub max_read_tokens: i64,
    pub avg_read_tokens: f64,
    pub total_read_tokens: i64,
    pub min_write_tokens: i64,
    pub max_write_tokens: i64,
    pub avg_write_tokens: f64,
    pub total_write_tokens: i64,
    pub read_warning_count: usize,
    pub write_warning_count: usize,
    pub either_warning_count: usize,
    pub read_critical_count: usize,
    pub write_critical_count: usize,
    pub either_critical_count: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageAccountRiskCostStats {
    pub raw_cost_usd: f64,
    pub reported_cost_usd: f64,
    pub target_cost_usd: f64,
    pub profit_usd: f64,
    pub total_loss_usd: f64,
    pub total_target_gap_usd: f64,
    pub max_loss_usd: f64,
    pub max_target_gap_usd: f64,
    pub max_raw_cost_usd: f64,
    pub max_reported_cost_usd: f64,
    pub below_raw_count: usize,
    pub below_target_count: usize,
    pub cost_floor_applied_records: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_cost_ratio: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avg_cost_ratio: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_cost_ratio: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageAccountRiskBucket {
    pub key: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_tokens: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<i64>,
    pub raw_read_count: usize,
    pub raw_write_count: usize,
    pub reported_read_count: usize,
    pub reported_write_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageAccountRiskGroup {
    pub key: String,
    pub label: String,
    pub records: usize,
    pub success_records: usize,
    pub warning_records: usize,
    pub critical_records: usize,
    pub output_zero_records: usize,
    pub raw_read_max: i64,
    pub raw_write_max: i64,
    pub reported_read_max: i64,
    pub reported_write_max: i64,
    pub raw_cost_usd: f64,
    pub reported_cost_usd: f64,
    pub target_cost_usd: f64,
    pub profit_usd: f64,
    pub total_loss_usd: f64,
    pub total_target_gap_usd: f64,
    pub below_raw_count: usize,
    pub below_target_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageAccountRiskSample {
    pub id: String,
    pub created_at: String,
    pub endpoint: String,
    pub stream: bool,
    pub model: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pricing_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_projection_mode: Option<String>,
    pub account_billing_present: bool,
    pub cost_floor_applied: bool,
    pub raw_input_tokens: i64,
    pub raw_output_tokens: i64,
    pub raw_cache_read_input_tokens: i64,
    pub raw_cache_creation_input_tokens: i64,
    pub reported_input_tokens: i64,
    pub reported_output_tokens: i64,
    pub reported_cache_read_input_tokens: i64,
    pub reported_cache_creation_input_tokens: i64,
    pub raw_cost_usd: f64,
    pub reported_cost_usd: f64,
    pub target_cost_usd: f64,
    pub loss_usd: f64,
    pub target_gap_usd: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_ratio: Option<f64>,
    pub risk_reasons: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageDashboardWindow {
    pub key: String,
    pub label: String,
    pub from: String,
    pub to: String,
    pub summary: UsageDashboardSummary,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageDashboardSummary {
    pub total_requests: usize,
    pub success_requests: usize,
    pub error_requests: usize,
    pub error_rate: f64,
    pub stream_requests: usize,
    pub non_stream_requests: usize,
    pub high_cache_requests: usize,
    pub total_input_tokens: i64,
    pub billable_input_tokens: i64,
    pub total_output_tokens: i64,
    pub total_cache_read_input_tokens: i64,
    pub total_cache_creation_input_tokens: i64,
    pub cache_read_ratio: f64,
    pub total_estimated_cost_usd: f64,
    #[serde(default)]
    pub total_original_cost_usd: f64,
    #[serde(default)]
    pub priced_requests: usize,
    pub unpriced_requests: usize,
    pub average_duration_ms: f64,
    pub p95_duration_ms: u64,

    pub simulated_requests: usize,
    pub upstream_metadata_requests: usize,
    pub account_billing: UsageAccountBillingSummary,
    #[serde(default)]
    pub account_billing_by_pool: Vec<UsageAccountBillingByPool>,
    pub status_breakdown: Vec<UsageBreakdownItem>,
    pub usage_source_breakdown: Vec<UsageBreakdownItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageBreakdownItem {
    pub key: String,
    pub label: String,
    pub requests: usize,
    pub ratio: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageDashboardSeries {
    pub hourly_24h: Vec<UsageSeriesPoint>,
    pub daily_7d: Vec<UsageSeriesPoint>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageSeriesPoint {
    pub key: String,
    pub label: String,
    pub from: String,
    pub to: String,
    pub requests: usize,
    pub success_requests: usize,
    pub error_requests: usize,
    pub total_input_tokens: i64,
    pub billable_input_tokens: i64,
    pub total_output_tokens: i64,
    pub total_estimated_cost_usd: f64,
    #[serde(default)]
    pub total_original_cost_usd: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageDashboardTop {
    pub window_key: String,
    pub models: Vec<UsageTopAggregate>,
    pub credentials: Vec<UsageTopAggregate>,
    pub endpoints: Vec<UsageTopAggregate>,
    pub errors: Vec<UsageTopAggregate>,
    /// 每个榜单维度的覆盖元数据。榜单只返回 Top N，不能被当成全量。
    #[serde(default)]
    pub models_total: usize,
    #[serde(default)]
    pub credentials_total: usize,
    #[serde(default)]
    pub endpoints_total: usize,
    #[serde(default)]
    pub errors_total: usize,
    #[serde(default)]
    pub models_truncated: bool,
    #[serde(default)]
    pub credentials_truncated: bool,
    #[serde(default)]
    pub endpoints_truncated: bool,
    #[serde(default)]
    pub errors_truncated: bool,
    #[serde(default = "default_dashboard_top_order_by")]
    pub order_by: String,
    #[serde(default = "default_dashboard_top_error_order_by")]
    pub errors_order_by: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageOverviewMetrics {
    pub requests: usize,
    pub success_requests: usize,
    pub error_requests: usize,
    pub error_rate: f64,
    pub input_tokens: i64,
    /// Uncached input reported downstream. Cache hit rate (sub2api 口径) is
    /// `cache_read / (uncached_input + cache_read + cache_creation)`.
    #[serde(default)]
    pub uncached_input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_input_tokens: i64,
    pub cache_creation_input_tokens: i64,
    pub estimated_cost_usd: f64,
    pub original_cost_usd: f64,

    pub priced_requests: usize,
    pub unpriced_requests: usize,
    pub average_duration_ms: f64,
}

impl Default for UsageOverviewMetrics {
    fn default() -> Self {
        Self {
            requests: 0,
            success_requests: 0,
            error_requests: 0,
            error_rate: 0.0,
            input_tokens: 0,
            uncached_input_tokens: 0,
            output_tokens: 0,
            cache_read_input_tokens: 0,
            cache_creation_input_tokens: 0,
            estimated_cost_usd: 0.0,
            original_cost_usd: 0.0,

            priced_requests: 0,
            unpriced_requests: 0,
            average_duration_ms: 0.0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageOverviewSeriesMetrics {
    pub requests: usize,
    /// 成功请求数；老缓存里没有该字段时按 0 处理。
    #[serde(default)]
    pub success_requests: usize,
    pub error_requests: usize,
    /// 该时段请求的平均总耗时（毫秒），没有请求时为 0。
    #[serde(default)]
    pub average_duration_ms: f64,
    pub input_tokens: i64,
    #[serde(default)]
    pub uncached_input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_input_tokens: i64,
    pub cache_creation_input_tokens: i64,
    pub estimated_cost_usd: f64,
    pub original_cost_usd: f64,

    /// External-pool upstream cost. Only account rows contribute, so the
    /// value is zero for local-route breakdowns.
    #[serde(default)]
    pub raw_cost_usd: f64,
    /// External-pool final billable amount (downstream revenue).
    #[serde(default)]
    pub billable_cost_usd: f64,
    /// External-pool uplifted cost minus upstream raw cost.
    #[serde(default)]
    pub profit_usd: f64,
}

/// One breakdown member (local route, account or external reason) in a
/// single series bucket. Labels live once in `UsageOverviewSeriesGroups`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageOverviewSeriesBreakdown {
    pub key: String,
    pub metrics: UsageOverviewSeriesMetrics,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageOverviewSeriesPoint {
    pub bucket_start: String,
    pub label: String,
    pub all: UsageOverviewSeriesMetrics,
    pub external: UsageOverviewSeriesMetrics,
    #[serde(default)]
    pub accounts: Vec<UsageOverviewSeriesBreakdown>,
    /// 按路由前缀拆分（键同 `UsageOverviewRouteRow::route`）。
    #[serde(default)]
    pub routes: Vec<UsageOverviewSeriesBreakdown>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageOverviewSeriesGroup {
    pub key: String,
    pub label: String,
}

/// Breakdown members present in the range, ordered by business weight:
/// local routes by credits, accounts by upstream cost, reasons by requests.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageOverviewSeriesGroups {
    #[serde(default)]
    pub accounts: Vec<UsageOverviewSeriesGroup>,
    /// 范围内有流量的路由前缀，按可计费金额降序；label 是前缀，显示名由前端按路由配置替换。
    #[serde(default)]
    pub routes: Vec<UsageOverviewSeriesGroup>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageOverviewPoolRow {
    pub pool_id: u64,
    pub pool_name: String,
    pub metrics: UsageOverviewMetrics,
    pub raw_cost_usd: f64,
    pub shaped_cost_usd: f64,
    pub uplifted_cost_usd: f64,
    pub reported_cost_usd: f64,
    pub billable_cost_usd: f64,
    pub profit_usd: f64,
    pub cost_floor_delta_usd: f64,
    pub cost_floor_applied_requests: usize,
    /// 账号成本：上游原始成本 × 账号倍率，按账号汇总。
    #[serde(default)]
    pub account_cost_usd: f64,
    /// 落到该账号的全部尝试次数（含中途失败被切走的），来自 `account_attempt` 维度。
    #[serde(default)]
    pub attempt_requests: usize,
    /// 尝试里失败的次数（`action != success`）。
    #[serde(default)]
    pub attempt_error_requests: usize,
    /// 尝试口径错误率：失败尝试 ÷ 全部尝试。
    #[serde(default)]
    pub attempt_error_rate: f64,
    /// 尝试口径平均耗时（毫秒）。
    #[serde(default)]
    pub attempt_average_duration_ms: f64,
}

/// 一个路由前缀在范围内的完整指标，从汇总表的 `endpoint` 维度按前缀合并得到。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageOverviewRouteRow {
    /// 路由前缀；默认路由为 `/`，入口无法解析时为 `unknown`。
    pub route: String,
    /// 该路由下出现过的入口路径（升序）。
    pub endpoints: Vec<String>,
    pub metrics: UsageOverviewMetrics,
    pub raw_cost_usd: f64,
    pub shaped_cost_usd: f64,
    pub uplifted_cost_usd: f64,
    pub reported_cost_usd: f64,
    pub billable_cost_usd: f64,
    pub profit_usd: f64,
    pub cost_floor_delta_usd: f64,
    pub cost_floor_applied_requests: usize,
    /// 账号成本：上游原始成本 × 各账号成本倍率。
    pub account_cost_usd: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageOverviewRankRow {
    pub key: String,
    pub label: String,
    pub requests: usize,
    pub error_requests: usize,
    pub estimated_cost_usd: f64,
    #[serde(default)]
    pub success_requests: usize,
    /// 缓存命中率分子分母：缓存读 ÷（未缓存输入 + 缓存读 + 缓存写）。
    #[serde(default)]
    pub cache_read_input_tokens: i64,
    #[serde(default)]
    pub cache_creation_input_tokens: i64,
    #[serde(default)]
    pub uncached_input_tokens: i64,
    /// 原始计费：按上游原始 usage 计价。
    #[serde(default)]
    pub original_cost_usd: f64,
    /// 账号成本：上游原始成本 × 各账号成本倍率，即这一项实际花出去的钱。
    #[serde(default)]
    pub account_cost_usd: f64,
    #[serde(default)]
    pub average_duration_ms: f64,
}

/// 一个账号在时间范围内的总耗时与首字延迟分位数，直接扫明细算出。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageAccountLatencyRow {
    pub account_id: u64,
    pub account_name: String,
    /// 参与总耗时分位数的请求数。
    pub samples: usize,
    pub p50_duration_ms: f64,
    pub p95_duration_ms: f64,
    pub p99_duration_ms: f64,
    /// 有首字延迟的请求数（只有流式请求记录首字）。
    pub first_token_samples: usize,
    pub p50_first_token_latency_ms: Option<f64>,
    pub p95_first_token_latency_ms: Option<f64>,
    pub p99_first_token_latency_ms: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageAccountLatencyResponse {
    pub generated_at: String,
    pub timezone: String,
    pub range: UsageOverviewRange,
    pub accounts: Vec<UsageAccountLatencyRow>,
}

/// 一个路由前缀在时间范围内的总耗时与首字延迟分位数，直接扫明细算出。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageRouteLatencyRow {
    /// 路由前缀，口径同 `UsageOverviewRouteRow::route`。
    pub route: String,
    pub samples: usize,
    pub p50_duration_ms: f64,
    pub p95_duration_ms: f64,
    pub p99_duration_ms: f64,
    pub first_token_samples: usize,
    pub p50_first_token_latency_ms: Option<f64>,
    pub p95_first_token_latency_ms: Option<f64>,
    pub p99_first_token_latency_ms: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageRouteLatencyResponse {
    pub generated_at: String,
    pub timezone: String,
    pub range: UsageOverviewRange,
    pub routes: Vec<UsageRouteLatencyRow>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageOverviewRange {
    pub key: Option<String>,
    pub requested_from: String,
    pub requested_to: String,
    pub from: String,
    pub to: String,
    pub data_through: String,
    pub granularity: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageOverviewResponse {
    pub generated_at: String,
    pub timezone: String,
    pub range: UsageOverviewRange,
    pub totals: UsageOverviewTotals,
    pub external: UsageOverviewExternal,
    /// 按路由前缀的完整指标（成本口径同账号表）。
    #[serde(default)]
    pub routes: Vec<UsageOverviewRouteRow>,
    pub series: Vec<UsageOverviewSeriesPoint>,
    #[serde(default)]
    pub series_groups: UsageOverviewSeriesGroups,
    pub top_models: Vec<UsageOverviewRankRow>,
    pub top_accounts: Vec<UsageOverviewRankRow>,
    pub top_keys: Vec<UsageOverviewRankRow>,
    pub top_paths: Vec<UsageOverviewRankRow>,
    pub top_errors: Vec<UsageOverviewRankRow>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageOverviewSummaryResponse {
    pub generated_at: String,
    pub timezone: String,
    pub range: UsageOverviewRange,
    pub totals: UsageOverviewTotals,
    pub external: UsageOverviewExternalSummary,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageOverviewSeriesResponse {
    pub generated_at: String,
    pub timezone: String,
    pub range: UsageOverviewRange,
    pub series: Vec<UsageOverviewSeriesPoint>,
    pub series_groups: UsageOverviewSeriesGroups,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageOverviewRankingsResponse {
    pub generated_at: String,
    pub timezone: String,
    pub range: UsageOverviewRange,
    pub total_requests: usize,
    pub total_errors: usize,
    pub top_models: Vec<UsageOverviewRankRow>,
    pub top_accounts: Vec<UsageOverviewRankRow>,
    pub top_keys: Vec<UsageOverviewRankRow>,
    pub top_paths: Vec<UsageOverviewRankRow>,
    pub top_errors: Vec<UsageOverviewRankRow>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageOverviewExternalSummary {
    pub raw_cost_usd: f64,
    pub shaped_cost_usd: f64,
    pub uplifted_cost_usd: f64,
    pub reported_cost_usd: f64,
    pub billable_cost_usd: f64,
    pub profit_usd: f64,
    pub cost_floor_delta_usd: f64,
    pub cost_floor_applied_requests: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageOverviewTotals {
    pub all: UsageOverviewMetrics,
    pub external: UsageOverviewMetrics,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageOverviewExternal {
    pub raw_cost_usd: f64,
    pub shaped_cost_usd: f64,
    pub uplifted_cost_usd: f64,
    pub reported_cost_usd: f64,
    pub billable_cost_usd: f64,
    pub profit_usd: f64,
    pub cost_floor_delta_usd: f64,
    pub cost_floor_applied_requests: usize,
    /// 账号成本合计（原始成本 × 账号倍率），来自汇总表，不再扫明细。
    #[serde(default)]
    pub account_cost_usd: f64,
    /// 上游原始输入 + 输出 token 合计。
    #[serde(default)]
    pub raw_tokens: i64,
    pub pools: Vec<UsageOverviewPoolRow>,
}

#[derive(Debug, Clone)]
pub struct UsageOverviewSpec {
    pub timezone: String,
    pub offset: FixedOffset,
    pub range_key: Option<String>,
    pub requested_from: DateTime<Utc>,
    pub requested_to: DateTime<Utc>,
    pub from: DateTime<Utc>,
    pub to: DateTime<Utc>,
    pub data_through: DateTime<Utc>,
    pub granularity: String,
    pub top_n: usize,
}

/// Hourly overview series stay readable (and cheap) up to one week plus the
/// partial hours a rolling `last7d` window adds after hour alignment.
pub const USAGE_OVERVIEW_HOURLY_MAX_DAYS: i64 = 8;

pub fn resolve_usage_overview_spec(
    now: DateTime<Utc>,
    timezone: Option<&str>,
    range: Option<&str>,
    from: Option<&str>,
    to: Option<&str>,
    granularity: Option<&str>,
    top_n: Option<usize>,
) -> anyhow::Result<UsageOverviewSpec> {
    let (timezone_name, offset) = usage_dashboard_timezone(timezone);
    let (range_key, requested_from, requested_to) = match (from, to) {
        (Some(from), Some(to)) => (
            None,
            parse_usage_overview_datetime(from, "from")?,
            parse_usage_overview_datetime(to, "to")?,
        ),
        (Some(_), None) | (None, Some(_)) => {
            anyhow::bail!("自定义时间范围必须同时提供 from 和 to")
        }
        (None, None) => {
            let key = range
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .unwrap_or("today");
            let known = matches!(
                key,
                "today" | "yesterday" | "last24h" | "last7d" | "last30d" | "thisMonth"
            );
            if !known {
                anyhow::bail!(
                    "range 只支持 today、yesterday、last24h、last7d、last30d、thisMonth（收到 {}）",
                    key
                );
            }
            let window = usage_dashboard_window_spec_for_key(now, offset, key);
            (Some(key.to_string()), window.from, window.to)
        }
    };
    if requested_from >= requested_to {
        anyhow::bail!("时间范围要求 from 小于 to")
    }
    if requested_to - requested_from > ChronoDuration::days(90) {
        anyhow::bail!("时间范围不能超过 90 天")
    }

    let aligned_from = floor_to_hour(requested_from);
    let aligned_to = ceil_to_hour(requested_to);
    let span = aligned_to - aligned_from;
    let granularity = match granularity.map(str::trim).filter(|value| !value.is_empty()) {
        Some("hour") => "hour",
        Some("day") => "day",
        Some(other) => anyhow::bail!("granularity 只支持 hour 或 day（收到 {}）", other),
        None if span <= ChronoDuration::hours(48) => "hour",
        None => "day",
    }
    .to_string();
    if granularity == "hour" && span > ChronoDuration::days(USAGE_OVERVIEW_HOURLY_MAX_DAYS) {
        anyhow::bail!(
            "按小时聚合最多支持 {} 天，请缩小范围或改用按天",
            USAGE_OVERVIEW_HOURLY_MAX_DAYS
        )
    }

    Ok(UsageOverviewSpec {
        timezone: timezone_name,
        offset,
        range_key,
        requested_from,
        requested_to,
        from: aligned_from,
        to: aligned_to,
        data_through: aligned_to.min(now),
        granularity,
        top_n: top_n.unwrap_or(10).clamp(1, 50),
    })
}

pub(super) fn parse_usage_overview_datetime(
    value: &str,
    field: &str,
) -> anyhow::Result<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value)
        .map(|value| value.with_timezone(&Utc))
        .map_err(|error| anyhow::anyhow!("{} 必须是 RFC 3339 时间: {}", field, error))
}

pub(super) fn floor_to_hour(value: DateTime<Utc>) -> DateTime<Utc> {
    value
        .with_minute(0)
        .and_then(|value| value.with_second(0))
        .and_then(|value| value.with_nanosecond(0))
        .unwrap_or(value)
}

pub(super) fn ceil_to_hour(value: DateTime<Utc>) -> DateTime<Utc> {
    let floor = floor_to_hour(value);
    if floor == value {
        floor
    } else {
        floor + ChronoDuration::hours(1)
    }
}

pub(super) fn default_dashboard_top_order_by() -> String {
    "estimated_cost_usd".to_string()
}

pub(super) fn default_dashboard_top_error_order_by() -> String {
    "error_requests".to_string()
}

impl UsageDashboardTop {
    pub fn empty(window_key: impl Into<String>) -> Self {
        Self {
            window_key: window_key.into(),
            models: Vec::new(),
            credentials: Vec::new(),
            endpoints: Vec::new(),
            errors: Vec::new(),
            models_total: 0,
            credentials_total: 0,
            endpoints_total: 0,
            errors_total: 0,
            models_truncated: false,
            credentials_truncated: false,
            endpoints_truncated: false,
            errors_truncated: false,
            order_by: default_dashboard_top_order_by(),
            errors_order_by: default_dashboard_top_error_order_by(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageTopAggregate {
    pub key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub requests: usize,
    pub error_requests: usize,
    pub total_input_tokens: i64,
    pub billable_input_tokens: i64,
    pub total_output_tokens: i64,
    pub total_cache_read_input_tokens: i64,
    pub total_cache_creation_input_tokens: i64,
    pub total_estimated_cost_usd: f64,
    #[serde(default)]
    pub total_original_cost_usd: f64,
}

#[derive(Debug, Clone)]
pub struct UsageDashboardWindowSpec {
    pub key: String,
    pub label: String,
    pub from: DateTime<Utc>,
    pub to: DateTime<Utc>,
}

pub fn usage_dashboard_timezone(value: Option<&str>) -> (String, FixedOffset) {
    let raw = value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(DEFAULT_USAGE_DASHBOARD_TIMEZONE);

    match raw {
        DEFAULT_USAGE_DASHBOARD_TIMEZONE | "Asia/Beijing" | "Asia/Chongqing" | "CST" => (
            DEFAULT_USAGE_DASHBOARD_TIMEZONE.to_string(),
            east_offset(8 * 3600),
        ),
        "UTC" | "Etc/UTC" | "Z" => ("UTC".to_string(), east_offset(0)),
        _ => parse_fixed_offset(raw)
            .map(|offset| (raw.to_string(), offset))
            .unwrap_or_else(|| {
                tracing::warn!(
                    timezone = raw,
                    fallback = DEFAULT_USAGE_DASHBOARD_TIMEZONE,
                    "未知 usage dashboard 时区，回退到默认时区"
                );
                (
                    DEFAULT_USAGE_DASHBOARD_TIMEZONE.to_string(),
                    east_offset(8 * 3600),
                )
            }),
    }
}

pub fn usage_dashboard_windows(
    now: DateTime<Utc>,
    offset: FixedOffset,
) -> Vec<UsageDashboardWindowSpec> {
    let local_now = now.with_timezone(&offset);
    let today_start = local_midnight_utc(offset, local_now.date_naive());
    let yesterday_start = today_start - ChronoDuration::days(1);
    let month_start = local_month_start_utc(offset, local_now.date_naive());

    vec![
        dashboard_window("today", "今天", today_start, now),
        dashboard_window(
            "last24h",
            "最近24小时",
            now - ChronoDuration::hours(24),
            now,
        ),
        dashboard_window("yesterday", "昨天", yesterday_start, today_start),
        dashboard_window("last7d", "最近7天", now - ChronoDuration::days(7), now),
        dashboard_window("last30d", "最近30天", now - ChronoDuration::days(30), now),
        dashboard_window("thisMonth", "本月", month_start, now),
    ]
}

pub fn usage_dashboard_window_spec_for_key(
    now: DateTime<Utc>,
    offset: FixedOffset,
    key: &str,
) -> UsageDashboardWindowSpec {
    let requested_key = key.trim();
    let windows = usage_dashboard_windows(now, offset);
    windows
        .iter()
        .find(|window| window.key == requested_key)
        .or_else(|| windows.iter().find(|window| window.key == "today"))
        .or_else(|| windows.first())
        .cloned()
        .expect("usage dashboard always has at least one window")
}

pub fn usage_dashboard_hourly_windows(
    now: DateTime<Utc>,
    offset: FixedOffset,
) -> Vec<UsageDashboardWindowSpec> {
    let local_now = now.with_timezone(&offset);
    let current_hour = offset
        .with_ymd_and_hms(
            local_now.year(),
            local_now.month(),
            local_now.day(),
            local_now.hour(),
            0,
            0,
        )
        .single()
        .unwrap_or(local_now)
        .with_timezone(&Utc);
    let first_hour = current_hour - ChronoDuration::hours(23);

    (0..24)
        .map(|idx| {
            let from = first_hour + ChronoDuration::hours(idx);
            let natural_to = from + ChronoDuration::hours(1);
            let to = natural_to.min(now);
            let local_from = from.with_timezone(&offset);
            dashboard_window(
                format!("h{}", idx + 1),
                local_from.format("%m-%d %H:00").to_string(),
                from,
                to,
            )
        })
        .collect()
}

pub fn usage_dashboard_daily_windows(
    now: DateTime<Utc>,
    offset: FixedOffset,
) -> Vec<UsageDashboardWindowSpec> {
    let local_now = now.with_timezone(&offset);
    let today_start = local_midnight_utc(offset, local_now.date_naive());
    let first_day = today_start - ChronoDuration::days(6);

    (0..7)
        .map(|idx| {
            let from = first_day + ChronoDuration::days(idx);
            let natural_to = from + ChronoDuration::days(1);
            let to = natural_to.min(now);
            let local_from = from.with_timezone(&offset);
            dashboard_window(
                format!("d{}", idx + 1),
                local_from.format("%m-%d").to_string(),
                from,
                to,
            )
        })
        .collect()
}

pub(super) fn dashboard_window(
    key: impl Into<String>,
    label: impl Into<String>,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
) -> UsageDashboardWindowSpec {
    UsageDashboardWindowSpec {
        key: key.into(),
        label: label.into(),
        from,
        to,
    }
}

pub(super) fn east_offset(seconds: i32) -> FixedOffset {
    FixedOffset::east_opt(seconds).expect("valid fixed offset")
}

pub(super) fn local_midnight_utc(offset: FixedOffset, date: NaiveDate) -> DateTime<Utc> {
    offset
        .with_ymd_and_hms(date.year(), date.month(), date.day(), 0, 0, 0)
        .single()
        .expect("fixed offset local midnight")
        .with_timezone(&Utc)
}

pub(super) fn local_month_start_utc(offset: FixedOffset, date: NaiveDate) -> DateTime<Utc> {
    let first_day =
        NaiveDate::from_ymd_opt(date.year(), date.month(), 1).expect("valid month start date");
    local_midnight_utc(offset, first_day)
}

pub(super) fn parse_fixed_offset(value: &str) -> Option<FixedOffset> {
    let value = value
        .strip_prefix("UTC")
        .or_else(|| value.strip_prefix("GMT"))
        .unwrap_or(value);
    if value.is_empty() {
        return Some(east_offset(0));
    }

    let (sign, rest) = match value.as_bytes().first().copied() {
        Some(b'+') => (1, &value[1..]),
        Some(b'-') => (-1, &value[1..]),
        _ => return None,
    };
    let mut parts = rest.split(':');
    let hours: i32 = parts.next()?.parse().ok()?;
    let minutes: i32 = parts.next().unwrap_or("0").parse().ok()?;
    if parts.next().is_some() || hours > 23 || minutes > 59 {
        return None;
    }
    FixedOffset::east_opt(sign * (hours * 3600 + minutes * 60))
}

pub(super) fn top_aggregates(map: HashMap<String, UsageAggregate>) -> Vec<UsageAggregate> {
    let mut values: Vec<_> = map.into_values().collect();
    values.sort_by_key(|item| {
        (
            std::cmp::Reverse((item.estimated_cost_usd * 1_000_000.0).round() as i64),
            std::cmp::Reverse(item.requests),
            std::cmp::Reverse(item.cache_read_input_tokens),
        )
    });
    values.truncate(10);
    values
}
