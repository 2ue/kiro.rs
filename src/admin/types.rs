//! Admin API 类型定义

use serde::{Deserialize, Deserializer, Serialize};

use crate::anthropic::pricing::ModelPricing;
use crate::anthropic::usage::UsageRecord;
use crate::kiro::token_manager::CredentialIdentitySnapshot;
use crate::model::config::{
    BodyConversionConfig, CachePolicyConfig, CompatProfile, CompressionConfig, ExternalPoolsConfig,
    ImageProcessingConfig, KiroAgentModeStrategy, MissingMaxTokensConfig, ModelMappingConfig,
    ModelResolutionMode, PayloadGuardMode, PayloadShapingConfig, PayloadShapingConfigPatch,
    PromptCacheCreationControlConfig, PromptInjectionConfig, ReportedUsageConfig,
    RequestAdmissionConfig, RouteFeaturesConfig, WeightedCapacityConfig,
};

// ============ 凭据状态 ============

/// 凭据账号信息的最后一次查询快照。
///
/// 额度和用量来自上游 getUsageLimits，属于会变化的外部状态；这里表示“最后一次查询结果”，
/// 前端应配合 checkedAt 展示，避免误解为实时值。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CredentialAccountInfo {
    /// 订阅类型
    pub subscription_title: Option<String>,
    /// 当前使用量
    pub current_usage: f64,
    /// 使用限额
    pub usage_limit: f64,
    /// 剩余额度
    pub remaining: f64,
    /// 使用百分比
    pub usage_percentage: f64,
    /// 总积分，取上游 usageLimit（含激活的试用和奖励额度）；上游未返回时按订阅档位估算。
    #[serde(default)]
    pub credit_limit: f64,
    /// 快照时的剩余积分 = 总积分 − 上游已用量。
    #[serde(default)]
    pub credit_remaining: f64,
    /// 总积分中扣除奖励额度后的部分。
    #[serde(default)]
    pub credit_base: f64,
    /// 上游激活的奖励额度。
    #[serde(default)]
    pub credit_bonus: f64,
    /// 上游 Overages 开关状态：ENABLED / DISABLED / UNKNOWN。
    #[serde(default)]
    pub overage_status: Option<String>,
    /// 上游 Overages 能力：OVERAGE_CAPABLE / NOT_OVERAGE_CAPABLE 等。
    #[serde(default)]
    pub overage_capability: Option<String>,
    /// Overage 上限（美元）。
    #[serde(default)]
    pub overage_cap: f64,
    /// Overage 单价（美元）。
    #[serde(default)]
    pub overage_rate: f64,
    /// 已产生的 Overage 用量（积分）。
    #[serde(default)]
    pub current_overages: f64,
    /// 下次重置时间（Unix 时间戳）
    pub next_reset_at: Option<f64>,
    /// 上次查询时间（RFC3339 格式）
    pub checked_at: String,
    /// 快照之后本地记录的该账号 Kiro 计量积分；读取时计算，不查上游。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metered_since_check: Option<f64>,
    /// 估算的当前剩余积分 = 快照剩余 − 快照之后的本地消耗，下限 0。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimated_remaining: Option<f64>,
}

/// 所有凭据状态响应
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CredentialsStatusResponse {
    /// 凭据总数
    pub total: usize,
    /// 可用凭据数量（未禁用）
    pub available: usize,
    /// 当前活跃凭据 ID
    pub current_id: u64,
    /// 全局正在处理的调度请求数量。
    pub global_in_flight_requests: u32,
    /// 全局等待调度容量的请求数量。
    pub queued_requests: u32,
    /// 全局最大并发限制。0 表示不限。
    pub global_max_concurrent_requests: u32,
    /// 全局等待队列上限。0 表示不限。
    pub max_queued_requests: u32,
    /// 各凭据状态列表
    pub credentials: Vec<CredentialStatusItem>,
}

/// 分页凭据状态响应
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CredentialsPageResponse {
    /// 凭据总数
    pub total: usize,
    /// 可用凭据数量（未禁用）
    pub available: usize,
    /// 当前活跃凭据 ID
    pub current_id: u64,
    pub global_in_flight_requests: u32,
    pub queued_requests: u32,
    pub global_max_concurrent_requests: u32,
    pub max_queued_requests: u32,
    /// 当前页码（从 1 开始）
    pub page: usize,
    /// 每页数量
    pub limit: usize,
    /// 总页数
    pub total_pages: usize,
    /// 查询条件命中的凭据总数；无筛选时等于 total。
    pub filtered_total: usize,
    /// 查询条件命中的未禁用凭据数；无筛选时等于 available。
    pub filtered_available: usize,
    /// 当前页凭据状态列表
    pub credentials: Vec<CredentialStatusItem>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CredentialAccountInfoListResponse {
    pub items: Vec<CredentialAccountInfoItem>,
    pub updated_at: String,
    pub fresh: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CredentialAccountInfoItem {
    pub id: u64,
    pub subscription_title: Option<String>,
    pub current_usage: f64,
    pub usage_limit: f64,
    pub remaining: f64,
    pub usage_percentage: f64,
    pub credit_limit: f64,
    pub credit_remaining: f64,
    pub credit_base: f64,
    pub credit_bonus: f64,
    pub overage_status: Option<String>,
    pub overage_capability: Option<String>,
    pub overage_cap: f64,
    pub overage_rate: f64,
    pub current_overages: f64,
    pub next_reset_at: Option<f64>,
    pub checked_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metered_since_check: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub estimated_remaining: Option<f64>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CredentialRuntimeResponse {
    pub items: Vec<CredentialRuntimeItem>,
    pub updated_at: String,
    pub fresh: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CredentialDiagnosticsResponse {
    pub credential_id: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runtime: Option<CredentialRuntimeItem>,
    pub page: usize,
    pub limit: usize,
    pub has_next: bool,
    pub records: Vec<UsageRecord>,
    pub generated_at: String,
}

/// 高频变化的凭据运行态字段。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CredentialRuntimeItem {
    pub id: u64,
    pub is_current: bool,
    pub failure_count: u32,
    pub refresh_failure_count: u32,
    pub success_count: u64,
    pub last_used_at: Option<String>,
    pub expires_at: Option<String>,
    pub cooled_down: bool,
    pub cooldown_remaining_secs: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cooldown_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cooldowns: Vec<CredentialCooldown>,
    pub rate_limited: bool,
    pub rate_limit_remaining_secs: u64,
    pub in_flight_requests: u32,
    pub oldest_in_flight_age_secs: u64,
    pub newest_in_flight_idle_secs: u64,
    pub max_concurrent_requests: u32,
    pub in_flight_lease_max_secs: u64,
    pub rpm: u32,
    pub transient_failure_streak: u32,
    pub recent_error_rate: f64,
    pub latency_ewma_ms: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error_kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error_reason: Option<String>,
    pub last_error_at_ms: Option<i64>,
    pub in_probation: bool,
    pub probation_remaining_secs: u64,
    pub scheduler_selection_count: u64,
    pub recent_scheduler_selection_count_10s: u32,
    pub recent_scheduler_selection_count_60s: u32,
    pub recent_scheduler_selection_count_5m: u32,
    pub scheduler_selection_pressure: f64,
    pub scheduler_score: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forced_target_model: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub supported_models: Vec<String>,
    #[serde(default)]
    pub model_filter_mode: crate::model::model_support::ModelFilterMode,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CredentialUsageSummaryResponse {
    pub items: Vec<CredentialUsageSummaryItem>,
    pub updated_at: String,
    pub fresh: bool,
}

/// 全量账号 dashboard 统计响应。
///
/// 账号元数据和运行态来自当前内存快照，usage 指标来自只读 rollup 查询；
/// 两者在服务层按 ID 合并，避免前端逐账号请求。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageDashboardAccountsResponse {
    pub generated_at: String,
    pub timezone: String,
    pub window_key: String,
    pub page: usize,
    pub page_size: usize,
    pub total: usize,
    pub filtered_total: usize,
    pub total_pages: usize,
    pub configured_local_accounts: usize,
    pub window_active_local_accounts: usize,
    pub window_idle_local_accounts: usize,
    pub complete: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub items: Vec<UsageDashboardAccountItem>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageDashboardAccountItem {
    pub id: u64,
    pub email: Option<String>,
    pub label: String,
    pub auth_method: Option<String>,
    pub provider: Option<String>,
    pub endpoint: String,
    pub subscription_title: Option<String>,
    pub disabled: bool,
    pub is_current: bool,
    pub in_flight_requests: u32,
    pub rate_limited: bool,
    pub cooled_down: bool,
    pub rpm: u32,
    pub max_concurrent_requests: u32,
    /// 最近一次只读账号信息快照中的积分总额。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credit_limit: Option<f64>,
    /// 最近一次只读账号信息快照中的剩余积分。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credit_remaining: Option<f64>,
    /// 快照中上游记录的已用积分（含超额部分）；只读快照，不会触发刷新。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credit_used: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_info_checked_at: Option<String>,
    pub window_requests: usize,
    pub window_error_requests: usize,
    pub window_total_input_tokens: i64,
    pub window_total_output_tokens: i64,
    pub window_estimated_cost_usd: f64,
    pub window_original_cost_usd: f64,
    pub window_kiro_metering_usage: f64,
    pub window_priced_requests: usize,
    pub window_unpriced_requests: usize,
    pub lifetime_requests: usize,
    pub lifetime_error_requests: usize,
    pub lifetime_total_input_tokens: i64,
    pub lifetime_total_output_tokens: i64,
    pub lifetime_estimated_cost_usd: f64,
    pub lifetime_original_cost_usd: f64,
    pub lifetime_kiro_metering_usage: f64,
    pub lifetime_priced_requests: usize,
    pub lifetime_unpriced_requests: usize,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CredentialUsageSummaryItem {
    pub id: u64,
    pub estimated_cost_usd: f64,
    pub original_cost_usd: f64,
    pub kiro_metering_usage: f64,
    pub priced_requests: usize,
    pub unpriced_requests: usize,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BulkCredentialActionResponse {
    pub total_matched: usize,
    pub total_attempted: usize,
    pub success: usize,
    pub failed: usize,
    pub skipped: usize,
    pub errors: Vec<BulkCredentialActionError>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BulkCredentialActionError {
    pub id: u64,
    pub message: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchDeleteCredentialsRequest {
    pub ids: Vec<u64>,
    #[serde(default)]
    pub disable_first: bool,
}

/// 轻量凭据列表响应。
///
/// 该响应只包含列表首屏和筛选分页需要的基础字段，不携带运行态、账号额度或费用聚合。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CredentialListResponse {
    pub page: usize,
    pub limit: usize,
    pub total: usize,
    pub available: usize,
    pub filtered_total: usize,
    pub filtered_available: usize,
    pub total_pages: usize,
    pub items: Vec<CredentialListItem>,
}

/// 轻量凭据列表项。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CredentialListItem {
    pub id: u64,
    pub created_at: Option<String>,
    pub updated_at: Option<String>,
    pub priority: u32,
    /// Fast 值（0 表示未开启，数字越大越优先打满）
    pub fast: u32,
    /// 路由调度规则：allow_all / allow_list / deny_list
    pub route_mode: crate::model::config::ExternalPoolRouteMode,
    /// 路由规则（路径前缀）
    pub route_rules: Vec<String>,
    pub disabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disabled_reason: Option<String>,
    pub auth_method: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auth_region: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_region: Option<String>,
    pub effective_auth_region: String,
    pub effective_api_region: String,
    pub has_profile_arn: bool,
    /// 账号级身份画像摘要，不包含原始 token、machineId 或 profileArn。
    pub identity: CredentialIdentitySnapshot,
    pub refresh_token_hash: Option<String>,
    pub api_key_hash: Option<String>,
    pub masked_api_key: Option<String>,
    pub email: Option<String>,
    pub subscription_title: Option<String>,
    pub has_proxy: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proxy_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proxy_username: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proxy_password: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proxy_resource_id: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proxy_resource_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effective_proxy_url: Option<String>,
    pub effective_proxy_source: String,
    pub endpoint: String,
    /// 当前生效的单凭据最大并发请求数。0 表示不限制。
    pub max_concurrent_requests: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_concurrent_requests_override: Option<u32>,
    /// 当前生效的凭据每分钟请求数。0 表示不限制。
    pub rpm: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rpm_override: Option<u32>,
    /// 429 临时风控是否自动禁用账号。
    pub rate_limit_auto_disable_enabled: bool,
    pub warmup_remaining: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forced_target_model: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub supported_models: Vec<String>,
    #[serde(default)]
    pub model_filter_mode: crate::model::model_support::ModelFilterMode,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    pub vm_enabled: bool,
}

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CredentialFacetsResponse {
    pub enable_all: usize,
    pub enabled: usize,
    pub disabled: usize,
    pub health_all: usize,
    pub normal: usize,
    pub quota_exhausted: usize,
    pub account_error: usize,
    pub unknown: usize,
    pub health_by_id: std::collections::HashMap<u64, &'static str>,
    /// Exact structured disable reason counts under the other active filters.
    pub disabled_reason_counts: std::collections::HashMap<String, usize>,
    pub updated_at: String,
}

/// 凭据数量与全局调度容量概览。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CredentialSummaryResponse {
    pub total: usize,
    pub available: usize,
    pub disabled: usize,
    pub current_id: Option<u64>,
    pub global_in_flight_requests: u32,
    pub queued_requests: u32,
    pub global_max_concurrent_requests: u32,
    pub max_queued_requests: u32,
    pub updated_at: String,
    pub runtime_fresh: bool,
    /// Enabled accounts not in an account-wide cooldown.
    pub schedulable: usize,
    /// Enabled accounts with any active cooldown.
    pub cooling_down: usize,
    /// Enabled accounts serving at least one request right now.
    pub in_use: usize,
    /// Enabled accounts with recent call or token-refresh failures.
    pub failing: usize,
    pub normal: usize,
    pub cooling: usize,
    pub quota_exhausted: usize,
    pub account_error: usize,
    /// 不可用：已禁用、额度用尽或账号异常（去重计数）。
    pub unavailable: usize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CredentialCooldown {
    pub model: Option<String>,
    pub global: bool,
    pub remaining_secs: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// 单个凭据的状态信息
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CredentialStatusItem {
    /// 凭据唯一 ID
    pub id: u64,
    /// 凭据创建时间（RFC3339 格式）
    pub created_at: Option<String>,
    /// 凭据更新时间（RFC3339 格式）
    pub updated_at: Option<String>,
    /// 优先级（数字越小优先级越高）
    pub priority: u32,
    /// Fast 值（0 表示未开启，数字越大越优先打满）
    pub fast: u32,
    /// 路由调度规则：allow_all / allow_list / deny_list
    pub route_mode: crate::model::config::ExternalPoolRouteMode,
    /// 路由规则（路径前缀）
    pub route_rules: Vec<String>,
    /// 是否被禁用
    pub disabled: bool,
    /// 连续失败次数
    pub failure_count: u32,
    /// 是否为当前活跃凭据
    pub is_current: bool,
    /// Token 过期时间（RFC3339 格式）
    pub expires_at: Option<String>,
    /// 认证方式
    pub auth_method: Option<String>,
    /// 上游身份提供方
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// 凭据级兼容 Region（主要作为 Auth Region 的旧字段/回退字段）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
    /// 凭据级 Auth Region 覆盖值。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auth_region: Option<String>,
    /// 凭据级 API Region 覆盖值。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_region: Option<String>,
    /// 实际生效的 Auth Region。
    pub effective_auth_region: String,
    /// 实际生效的 API Region。
    pub effective_api_region: String,
    /// 是否有 Profile ARN
    pub has_profile_arn: bool,
    /// 账号级身份画像摘要，不包含原始 token、machineId 或 profileArn。
    pub identity: CredentialIdentitySnapshot,
    /// refreshToken 的 SHA-256 哈希（仅 OAuth 凭据，用于前端去重）
    pub refresh_token_hash: Option<String>,
    /// kiroApiKey 的 SHA-256 哈希（仅 API Key 凭据，用于前端去重）
    pub api_key_hash: Option<String>,
    /// kiroApiKey 的脱敏展示（仅 API Key 凭据，用于前端显示）
    pub masked_api_key: Option<String>,
    /// 用户邮箱（用于前端显示）
    pub email: Option<String>,
    /// 订阅等级（KIRO PRO+ / KIRO FREE 等）
    pub subscription_title: Option<String>,
    /// 上次查询到的账号信息快照。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_info: Option<CredentialAccountInfo>,
    /// API 调用成功次数
    pub success_count: u64,
    /// 最后一次 API 调用时间（RFC3339 格式）
    pub last_used_at: Option<String>,
    /// 是否配置了凭据级代理
    pub has_proxy: bool,
    /// 代理 URL（用于前端展示）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proxy_url: Option<String>,
    /// 凭据级直接代理账号。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proxy_username: Option<String>,
    /// 凭据级直接代理密码。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proxy_password: Option<String>,
    /// 绑定的代理/家宽资源 ID
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proxy_resource_id: Option<u64>,
    /// 绑定的代理/家宽资源名称
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proxy_resource_name: Option<String>,
    /// 实际生效代理 URL
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effective_proxy_url: Option<String>,
    /// 实际代理来源：credential / resource / global / direct / none
    pub effective_proxy_source: String,
    /// Token 刷新连续失败次数
    pub refresh_failure_count: u32,
    /// 禁用原因
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disabled_reason: Option<String>,
    /// 端点名称（决定该凭据走哪套 Kiro API，已回退到默认端点）
    pub endpoint: String,
    /// 是否处于临时冷却。
    pub cooled_down: bool,
    /// 临时冷却剩余秒数。
    pub cooldown_remaining_secs: u64,
    /// 临时冷却原因。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cooldown_reason: Option<String>,
    /// 是否因本地速率限制暂不可用。
    pub rate_limited: bool,
    /// 本地速率限制剩余秒数。
    pub rate_limit_remaining_secs: u64,
    /// 当前正在使用该凭据的请求数。
    pub in_flight_requests: u32,
    /// 最老并发占用已经持续的秒数。
    pub oldest_in_flight_age_secs: u64,
    /// 最近活跃并发占用距离现在的秒数。
    pub newest_in_flight_idle_secs: u64,
    /// 当前生效的单凭据最大并发请求数。0 表示不限制。
    pub max_concurrent_requests: u32,
    /// 凭据级最大并发覆盖值。None 表示继承全局；Some(0) 表示该账号不限并发。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_concurrent_requests_override: Option<u32>,
    /// 当前生效的凭据每分钟请求数。0 表示不限制。
    pub rpm: u32,
    /// 凭据级 RPM 覆盖值。None 表示继承全局；Some(0) 表示该账号不限 RPM。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rpm_override: Option<u32>,
    /// 429 临时风控是否自动禁用账号。
    pub rate_limit_auto_disable_enabled: bool,
    /// 并发占用自动回收阈值。0 表示关闭。
    pub in_flight_lease_max_secs: u64,
    /// 预热剩余请求数。
    pub warmup_remaining: u32,
    /// 凭据支持的模型列表。空列表表示不限制模型调度。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forced_target_model: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub supported_models: Vec<String>,
    #[serde(default)]
    pub model_filter_mode: crate::model::model_support::ModelFilterMode,
    /// 账号标签。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// 是否启用 VM 槽位。
    pub vm_enabled: bool,
    /// 连续瞬态失败次数。
    pub transient_failure_streak: u32,
    /// 近期错误率 EWMA，范围 0..=1。
    pub recent_error_rate: f64,
    /// 成功调用总耗时 EWMA（毫秒）。
    pub latency_ewma_ms: Option<f64>,
    /// 最近瞬态错误类型。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error_kind: Option<String>,
    /// 最近瞬态错误原因。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error_reason: Option<String>,
    /// 最近瞬态错误时间（Unix 毫秒）。
    pub last_error_at_ms: Option<i64>,
    /// 是否处于冷却结束后的降权观察窗口。
    pub in_probation: bool,
    /// 降权观察剩余秒数。
    pub probation_remaining_secs: u64,
    /// 调度选中次数。
    pub scheduler_selection_count: u64,
    /// 10 秒内调度选中次数。
    pub recent_scheduler_selection_count_10s: u32,
    /// 60 秒内调度选中次数。
    pub recent_scheduler_selection_count_60s: u32,
    /// 5 分钟内调度选中次数。
    pub recent_scheduler_selection_count_5m: u32,
    /// 近期调度压力，1 表示约等于平均份额，越高表示近期被选中过多。
    pub scheduler_selection_pressure: f64,
    /// 调度健康评分，越低越优先。
    pub scheduler_score: f64,
    /// 该凭据已记录的估算费用（USD）。
    pub estimated_cost_usd: f64,
    /// Kiro 上游 meteringEvent 累计上报的积分用量，仅用于和上游核对。
    pub kiro_metering_usage: f64,
    /// 有价格表命中的请求数。
    pub priced_requests: usize,
    /// 无价格表命中的请求数。
    pub unpriced_requests: usize,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportCredentialsQuery {
    pub format: Option<String>,
    /// Comma-separated credential ids to export. Empty or absent means export all credentials.
    pub ids: Option<String>,
    /// Export only disabled credentials when true. Same as `status=disabled`.
    pub disabled: Option<bool>,
    // The account list filters, with the same meaning as on `/credentials-paged`.
    pub q: Option<String>,
    #[serde(alias = "id")]
    pub credential_id: Option<u64>,
    #[serde(alias = "email")]
    pub account: Option<String>,
    pub region: Option<String>,
    pub model: Option<String>,
    pub endpoint: Option<String>,
    pub priority: Option<u32>,
    pub rpm: Option<u32>,
    pub concurrency: Option<u32>,
    pub status: Option<String>,
    /// Exact structured disable reason, e.g. `NoClaudeModels`.
    pub disabled_reason: Option<String>,
    pub enabled: Option<bool>,
    pub runtime_status: Option<String>,
    pub auth_method: Option<String>,
    pub subscription: Option<String>,
    pub proxy_resource_id: Option<u64>,
}

// ============ 操作请求 ============

/// 启用/禁用凭据请求
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetDisabledRequest {
    /// 是否禁用
    pub disabled: bool,
}

/// 修改优先级请求
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetPriorityRequest {
    /// 新优先级值
    pub priority: u32,
}

/// 修改 Fast 值请求（0 表示关闭）
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetCredentialFastRequest {
    pub fast: u32,
}

/// 修改账号路由调度规则请求，语义与外部池 routeMode/routeRules 相同
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetCredentialRoutePolicyRequest {
    #[serde(default, alias = "route_mode")]
    pub route_mode: crate::model::config::ExternalPoolRouteMode,
    #[serde(default, alias = "route_rules")]
    pub route_rules: Vec<String>,
}

/// 修改凭据预热状态请求
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetWarmupRequest {
    /// 预热剩余请求数；0 表示关闭预热。
    pub warmup_remaining: u32,
}

/// 修改凭据级最大并发请求数覆盖。
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetCredentialConcurrencyRequest {
    /// None 表示继承全局；Some(0) 表示该账号不限并发；Some(n) 表示该账号最多 n 并发。
    #[serde(default)]
    pub max_concurrent_requests: Option<u32>,
}

/// 修改凭据级 RPM 覆盖。
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetCredentialRpmRequest {
    /// None 表示继承全局；Some(0) 表示该账号不限 RPM；Some(n) 表示该账号最多 n RPM。
    #[serde(default)]
    pub rpm: Option<u32>,
}

/// 修改 429 临时风控自动禁用开关。
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetCredentialRateLimitAutoDisableRequest {
    pub enabled: bool,
}

/// 修改支持模型列表。空列表表示不限制模型调度。
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetSupportedModelsRequest {
    #[serde(default)]
    pub supported_models: Vec<String>,
    #[serde(default)]
    pub model_filter_mode: Option<crate::model::model_support::ModelFilterMode>,
}

/// 使用外部池兼容 /v1/models 接口发现支持模型。创建态需要传 baseUrl/apiKey；
/// 编辑态可只传覆盖项，空 key 表示使用已保存 key。
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoverExternalPoolSupportedModelsRequest {
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub auth_type: Option<crate::external_pool::ExternalPoolAuthType>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SupportedModelsResponse {
    pub supported_models: Vec<String>,
    #[serde(default)]
    pub model_filter_mode: crate::model::model_support::ModelFilterMode,
    pub count: usize,
}

/// 修改凭据 Region 覆盖值。
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetCredentialRegionsRequest {
    /// 凭据级兼容 Region；主要作为 Auth Region 回退字段。空字符串表示清空覆盖。
    #[serde(default, deserialize_with = "deserialize_optional_string_update")]
    pub region: Option<Option<String>>,
    /// 凭据级 Auth Region。空字符串表示清空覆盖。
    #[serde(default, deserialize_with = "deserialize_optional_string_update")]
    pub auth_region: Option<Option<String>>,
    /// 凭据级 API Region。空字符串表示清空覆盖。
    #[serde(default, deserialize_with = "deserialize_optional_string_update")]
    pub api_region: Option<Option<String>>,
}

fn deserialize_request_screening_update<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<crate::model::request_screening::RequestScreeningUpdate>, D::Error> {
    let value = serde_json::Value::deserialize(deserializer)?;
    if value.is_null() {
        return Err(serde::de::Error::custom("requestScreening不能为null"));
    }
    Ok(Some(
        crate::model::request_screening::RequestScreeningUpdate(value),
    ))
}

fn deserialize_optional_f64_update<'de, D>(deserializer: D) -> Result<Option<Option<f64>>, D::Error>
where
    D: Deserializer<'de>,
{
    Option::<f64>::deserialize(deserializer).map(Some)
}

fn deserialize_optional_string_update<'de, D>(
    deserializer: D,
) -> Result<Option<Option<String>>, D::Error>
where
    D: Deserializer<'de>,
{
    Option::<String>::deserialize(deserializer).map(Some)
}

/// 只更新凭据认证相关字段，不修改调度参数、代理、统计和运行态。
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateCredentialAuthRequest {
    #[serde(default, alias = "access_token")]
    pub access_token: Option<String>,
    #[serde(default, alias = "expires_at", alias = "expired")]
    pub expires_at: Option<String>,
    #[serde(default)]
    pub refresh_token: Option<String>,
    #[serde(default)]
    pub auth_method: Option<String>,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub client_id: Option<String>,
    #[serde(default)]
    pub client_secret: Option<String>,
    #[serde(default, alias = "token_endpoint")]
    pub token_endpoint: Option<String>,
    #[serde(default, alias = "issuer_url")]
    pub issuer_url: Option<String>,
    #[serde(default, alias = "scope")]
    pub scopes: Option<String>,
    #[serde(default)]
    pub kiro_api_key: Option<String>,
    #[serde(default)]
    pub region: Option<String>,
    #[serde(default)]
    pub auth_region: Option<String>,
    #[serde(default)]
    pub api_region: Option<String>,
    #[serde(default)]
    pub machine_id: Option<String>,
    /// 凭据级 Kiro IDE 客户端版本（可选；留空继承全局）
    #[serde(default, alias = "kiro_version")]
    pub kiro_version: Option<String>,
    /// 凭据级系统版本串（可选；留空继承全局）
    #[serde(default, alias = "system_version")]
    pub system_version: Option<String>,
    /// 凭据级 Node 版本（可选；留空继承全局）
    #[serde(default, alias = "node_version")]
    pub node_version: Option<String>,
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub endpoint: Option<String>,
    /// 更新认证材料后是否清理冷却、失败计数等运行态。默认 false，避免影响其他数据。
    #[serde(default)]
    pub reset_runtime_state: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClearInFlightRequest {
    /// 只清理超过该秒数未活跃的并发占用；不传表示清理该凭据全部占用。
    #[serde(default)]
    pub min_idle_secs: Option<u64>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum UsageCleanupMode {
    /// 软删除 created_at 早于 cutoff 的可见明细，页面和当前统计口径不再包含这些记录。
    SoftDelete,
    /// 硬删除 deleted_at 早于 cutoff 的已软删除明细，真正降低表体积。
    HardDelete,
}

impl Default for UsageCleanupMode {
    fn default() -> Self {
        Self::SoftDelete
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum UsageCleanupJobStatus {
    Idle,
    Queued,
    Running,
    Paused,
    Completed,
    Cancelled,
    Failed,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageCleanupRequest {
    /// 清理模式；默认 soft_delete。
    #[serde(default)]
    pub mode: UsageCleanupMode,
    /// 是否同时清理历史汇总。默认 false：只清理明细，保留汇总。
    #[serde(default)]
    pub include_summary: bool,
    /// 清理多少天之前的数据；soft_delete 按 created_at 匹配，hard_delete 对活跃明细按
    /// created_at 匹配、对已软删除明细按 deleted_at 匹配。
    /// 0 表示以任务启动时刻为 cutoff，清理当时之前全部匹配记录；未传默认 0；最大 3650。
    #[serde(default)]
    pub older_than_days: Option<u32>,
    /// 自定义 cutoff，优先级高于 older_than_days。
    #[serde(default)]
    pub cutoff_before: Option<String>,
    /// 每批处理行数，默认 10000。
    #[serde(default)]
    pub batch_size: Option<usize>,
    /// 兼容旧客户端的内部安全批次上限；页面不再暴露这个参数。
    #[serde(default)]
    pub max_batches: Option<usize>,
    /// 本轮最多清理多少条；不传或传 0 表示清理全部匹配明细。
    #[serde(default)]
    pub max_rows: Option<u64>,
    /// 批次之间暂停毫秒数，默认 10。
    #[serde(default)]
    pub pause_ms_between_batches: Option<u64>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageCleanupResumeRequest {
    pub job_id: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageCleanupPreviewResponse {
    pub mode: UsageCleanupMode,
    pub include_summary: bool,
    pub cutoff_at: String,
    pub matched_rows: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub oldest_created_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub newest_created_at: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageCleanupStatusResponse {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub job_id: Option<String>,
    pub status: UsageCleanupJobStatus,
    pub phase: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<UsageCleanupMode>,
    pub include_summary: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cutoff_at: Option<String>,
    pub batch_size: usize,
    pub max_batches: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_rows: Option<u64>,
    pub pause_ms_between_batches: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub matched_rows: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remaining_rows: Option<u64>,
    pub processed_rows: u64,
    pub last_batch_rows: u64,
    pub batches: usize,
    pub redis_deleted_keys: usize,
    pub redis_delete_commands: usize,
    pub redis_max_command_keys: usize,
    pub redis_scan_passes: usize,
    pub redis_used_del_fallback: bool,
    pub redis_pass_limit_reached: bool,
    pub cancel_requested: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop_reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

/// 添加凭据请求
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AddCredentialRequest {
    /// 访问令牌（可选；主要用于从 SSO JWT issuer 推导 token endpoint）
    #[serde(alias = "access_token")]
    pub access_token: Option<String>,

    /// 访问令牌过期时间（可选；新增时仍会刷新验证）
    #[serde(alias = "expires_at", alias = "expired")]
    pub expires_at: Option<String>,

    /// 刷新令牌（OAuth 凭据必填，API Key 凭据不需要）
    #[serde(alias = "refresh_token")]
    pub refresh_token: Option<String>,

    /// 认证方式（可选；缺省时由服务端根据凭据字段自动推断）
    #[serde(default = "default_auth_method", alias = "auth_method")]
    pub auth_method: String,

    /// 上游身份提供方（BuilderId / Enterprise / ExternalIdp / Github / Google 等）
    #[serde(default)]
    pub provider: Option<String>,

    /// OIDC Client ID（IdC 认证需要）
    #[serde(alias = "client_id")]
    pub client_id: Option<String>,

    /// OIDC Client Secret（IdC 认证需要）
    #[serde(alias = "client_secret")]
    pub client_secret: Option<String>,

    /// 外部 IdP OAuth token endpoint（external_idp 认证需要）
    #[serde(alias = "token_endpoint")]
    pub token_endpoint: Option<String>,

    /// 外部 IdP issuer URL（可选）
    #[serde(alias = "issuer_url")]
    pub issuer_url: Option<String>,

    /// 外部 IdP OAuth scopes（可选，存在时刷新会原样带给 token endpoint）
    #[serde(alias = "scope")]
    pub scopes: Option<String>,

    /// Profile ARN（IdC 凭据可选，用于 Amazon Q / CodeWhisperer profile）
    #[serde(alias = "profile_arn")]
    pub profile_arn: Option<String>,

    /// 优先级（可选，默认 0）
    #[serde(default)]
    pub priority: u32,

    /// Fast 值（可选，默认 0 表示未开启）
    #[serde(default)]
    pub fast: u32,

    /// 路由调度规则（可选，默认 allow_all）
    #[serde(default, alias = "route_mode")]
    pub route_mode: crate::model::config::ExternalPoolRouteMode,

    /// 路由规则（可选）
    #[serde(default, alias = "route_rules")]
    pub route_rules: Vec<String>,

    /// 凭据级最大并发覆盖。None 表示继承全局，0 表示该账号不限并发。
    #[serde(default, alias = "max_concurrent_requests")]
    pub max_concurrent_requests: Option<u32>,

    /// 凭据级 RPM 覆盖。None 表示继承全局，0 表示该账号不限 RPM。
    #[serde(default)]
    pub rpm: Option<u32>,

    /// 429 临时风控是否自动禁用账号。默认 true；false 表示仅进入 429 冷却。
    #[serde(default)]
    pub rate_limit_auto_disable_enabled: Option<bool>,

    /// 新增后是否禁用启动。默认 false。
    #[serde(default)]
    pub disabled: Option<bool>,

    /// 新增后预热剩余请求数；不传时使用运行配置 credentialWarmupRequests。
    #[serde(default)]
    pub warmup_remaining: Option<u32>,

    /// 新增后尝试开启上游 Overages。失败不会回滚账号导入，但会在响应中返回 warning。
    #[serde(default)]
    pub enable_overage_after_import: Option<bool>,

    /// 凭据支持的模型列表。空列表表示不限制模型调度。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forced_target_model: Option<String>,
    #[serde(default)]
    pub supported_models: Vec<String>,
    #[serde(default)]
    pub model_filter_mode: crate::model::model_support::ModelFilterMode,

    /// 新增账号时是否自动查询模型并写入空白准入列表。保留手动限制。
    ///
    /// None 表示使用调用入口的默认行为；单账号新增仅 API Key 默认自动发现，批量导入默认关闭。
    #[serde(default, alias = "auto_discover_supported_models")]
    pub auto_discover_supported_models: Option<bool>,

    /// 凭据级 Region 配置（用于 OIDC token 刷新）
    /// 未配置时回退到 config.json 的全局 region
    pub region: Option<String>,

    /// 凭据级 Auth Region（用于 Token 刷新）
    #[serde(alias = "auth_region")]
    pub auth_region: Option<String>,

    /// 凭据级 API Region（用于 API 请求）
    #[serde(alias = "api_region")]
    pub api_region: Option<String>,

    /// 凭据级 Machine ID（可选，64 位字符串）
    /// 未配置时回退到 config.json 的 machineId
    #[serde(alias = "machine_id")]
    pub machine_id: Option<String>,

    /// 凭据级 Kiro IDE 客户端版本（可选；留空继承全局）
    #[serde(default, alias = "kiro_version")]
    pub kiro_version: Option<String>,

    /// 凭据级系统版本串（可选；留空继承全局）
    #[serde(default, alias = "system_version")]
    pub system_version: Option<String>,

    /// 凭据级 Node 版本（可选；留空继承全局）
    #[serde(default, alias = "node_version")]
    pub node_version: Option<String>,

    /// 用户邮箱（可选，用于前端显示）
    pub email: Option<String>,

    /// 凭据级代理 URL（可选，特殊值 "direct" 表示不使用代理）
    #[serde(alias = "proxy_url")]
    pub proxy_url: Option<String>,

    /// 凭据级代理认证用户名（可选）
    #[serde(alias = "proxy_username")]
    pub proxy_username: Option<String>,

    /// 凭据级代理认证密码（可选）
    #[serde(alias = "proxy_password")]
    pub proxy_password: Option<String>,

    /// 绑定的代理/家宽资源 ID（可选）
    #[serde(alias = "proxy_resource_id")]
    pub proxy_resource_id: Option<u64>,

    /// Kiro API Key（API Key 凭据必填，格式: ksk_xxxxxxxx）
    /// 设置后直接作为 Bearer Token 使用，无需 refreshToken
    #[serde(skip_serializing_if = "Option::is_none", alias = "kiro_api_key")]
    pub kiro_api_key: Option<String>,

    /// 端点名称（可选，未配置时使用 config.defaultEndpoint）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,

    /// 账号标签；标签属于账号属性，不建立独立标签表。
    #[serde(default, alias = "labels")]
    pub tags: Vec<String>,

    /// 是否启用 VM 槽位；None 表示沿用默认（启用）。
    #[serde(default)]
    pub vm_enabled: Option<bool>,
}

fn default_auth_method() -> String {
    String::new()
}

/// 添加凭据成功响应
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AddCredentialResponse {
    pub success: bool,
    pub message: String,
    /// 新添加的凭据 ID
    pub credential_id: u64,
    /// 用户邮箱（如果获取成功）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

/// 为现有 OAuth 凭据创建一个 Kiro 官方 API Key。
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateKiroApiKeyRequest {
    pub credential_id: u64,
    pub label: String,
}

/// 批量创建 Kiro 官方 API Key。未传 ids 时使用全部账号；已有 API Key 的账号会跳过。
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchCreateKiroApiKeysRequest {
    #[serde(default)]
    pub credential_ids: Vec<u64>,
    #[serde(default)]
    pub label_prefix: Option<String>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateKiroApiKeyItem {
    #[serde(flatten)]
    pub key: crate::storage::kiro_api_keys::StoredKiroApiKey,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    pub persisted: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListKiroApiKeysRequest {
    #[serde(default)]
    pub credential_ids: Vec<u64>,
    #[serde(default)]
    pub offset: i64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteKiroApiKeyRequest {
    pub credential_id: u64,
    pub key_id: String,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchCreateKiroApiKeyItem {
    pub credential_id: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    pub ok: bool,
    pub skipped: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<CreateKiroApiKeyItem>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchCreateKiroApiKeysResponse {
    pub total: usize,
    pub success: usize,
    pub skipped: usize,
    pub failed: usize,
    pub items: Vec<BatchCreateKiroApiKeyItem>,
    pub keys: Vec<CreateKiroApiKeyItem>,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct BatchCredentialImportDefaults {
    #[serde(default)]
    pub disabled: Option<bool>,
    #[serde(default)]
    pub priority: Option<u32>,
    /// 导入后的 Fast 值；单条凭据自带非 0 的 fast 时不覆盖。
    #[serde(default)]
    pub fast: Option<u32>,
    #[serde(default)]
    pub max_concurrent_requests: Option<Option<u32>>,
    #[serde(default)]
    pub rpm: Option<Option<u32>>,
    #[serde(default)]
    pub rate_limit_auto_disable_enabled: Option<bool>,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub auth_region: Option<String>,
    #[serde(default)]
    pub api_region: Option<String>,
    #[serde(default)]
    pub proxy_url: Option<String>,
    #[serde(default)]
    pub proxy_username: Option<String>,
    #[serde(default)]
    pub proxy_password: Option<String>,
    #[serde(default)]
    pub proxy_resource_id: Option<Option<u64>>,
    /// 批量导入时按账号原始顺序循环绑定的代理资源 ID。
    ///
    /// 非空时优先于单个 `proxy_resource_id` 默认值；账号自身显式代理配置仍优先。
    #[serde(default, alias = "proxy_resource_ids")]
    pub proxy_resource_ids: Vec<u64>,
    #[serde(default)]
    pub endpoint: Option<String>,
    #[serde(default)]
    pub warmup_remaining: Option<u32>,
    #[serde(default)]
    pub enable_overage_after_import: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forced_target_model: Option<String>,
    #[serde(default)]
    pub supported_models: Option<Vec<String>>,
    #[serde(default)]
    pub model_filter_mode: Option<crate::model::model_support::ModelFilterMode>,
    /// 批量导入时为未显式设置标签的账号补充的账号属性标签。
    #[serde(default, alias = "labels")]
    pub tags: Vec<String>,
    /// 批量导入时未显式设置 VM 开关的账号默认值。
    #[serde(default)]
    pub vm_enabled: Option<bool>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum BatchCredentialImportDuplicateMode {
    Skip,
    Error,
}

impl Default for BatchCredentialImportDuplicateMode {
    fn default() -> Self {
        Self::Skip
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchCredentialImportRequest {
    #[serde(default)]
    pub defaults: BatchCredentialImportDefaults,
    #[serde(default)]
    pub duplicate_mode: BatchCredentialImportDuplicateMode,
    #[serde(default)]
    pub continue_on_error: bool,
    /// 批量导入时是否自动发现账号支持模型并写入模型白名单。默认关闭，避免导入后意外加模型限制。
    #[serde(default)]
    pub auto_discover_supported_models: bool,
    pub credentials: Vec<AddCredentialRequest>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchCredentialImportItem {
    pub index: usize,
    pub ok: bool,
    pub skipped: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credential_id: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchCredentialImportResponse {
    pub total: usize,
    pub success: usize,
    pub skipped: usize,
    pub failed: usize,
    pub items: Vec<BatchCredentialImportItem>,
}

// ============ 代理/家宽资源 ============

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyResourceResponse {
    pub id: u64,
    pub name: String,
    pub proxy_url: String,
    pub proxy_username: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proxy_password: Option<String>,
    pub has_password: bool,
    pub enabled: bool,
    pub notes: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub credential_count: u64,
    pub last_test_at: Option<String>,
    pub last_test_success: Option<bool>,
    pub last_test_status: Option<u16>,
    pub last_test_duration_ms: Option<u64>,
    pub last_test_message: Option<String>,
    pub last_test_url: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyResourcesResponse {
    pub resources: Vec<ProxyResourceResponse>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyResourceTestRequest {
    pub proxy_url: Option<String>,
    pub proxy_username: Option<String>,
    pub proxy_password: Option<String>,
    pub test_url: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyResourceTestResponse {
    pub success: bool,
    pub message: String,
    pub proxy_url: String,
    pub test_url: String,
    pub status: Option<u16>,
    pub duration_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response_preview: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyResourceBatchTestItem {
    pub resource_id: u64,
    pub name: String,
    pub success: bool,
    pub message: String,
    pub proxy_url: String,
    pub test_url: String,
    pub status: Option<u16>,
    pub duration_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response_preview: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyResourceBatchTestResponse {
    pub total: usize,
    pub success: usize,
    pub failed: usize,
    pub items: Vec<ProxyResourceBatchTestItem>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateProxyResourceRequest {
    pub name: String,
    pub proxy_url: String,
    pub proxy_username: Option<String>,
    pub proxy_password: Option<String>,
    #[serde(default = "default_proxy_resource_enabled")]
    pub enabled: bool,
    pub notes: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyResourceImportEntry {
    pub name: Option<String>,
    #[serde(alias = "url", alias = "proxy", alias = "address")]
    pub proxy_url: Option<String>,
    #[serde(alias = "username", alias = "user")]
    pub proxy_username: Option<String>,
    #[serde(alias = "password", alias = "pass")]
    pub proxy_password: Option<String>,
    pub enabled: Option<bool>,
    pub notes: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchProxyResourceImportRequest {
    /// 纯文本、JSON 数组或 JSONL。与 resources 二选一。
    pub content: Option<String>,
    /// 结构化导入项。与 content 二选一。
    pub resources: Option<Vec<ProxyResourceImportEntry>>,
    /// 缺少协议头时使用的默认协议。
    pub default_protocol: Option<String>,
    #[serde(default = "default_proxy_resource_enabled")]
    pub enabled: bool,
    pub name_prefix: Option<String>,
    #[serde(default = "default_proxy_resource_deduplicate")]
    pub deduplicate: bool,
    #[serde(default = "default_batch_import_continue_on_error")]
    pub continue_on_error: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchProxyResourceImportItem {
    pub index: usize,
    pub ok: bool,
    #[serde(default)]
    pub skipped: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resource_id: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proxy_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchProxyResourceImportResponse {
    pub total: usize,
    pub success: usize,
    pub skipped: usize,
    pub failed: usize,
    pub items: Vec<BatchProxyResourceImportItem>,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SyncModelCapabilitiesRequest {
    /// 留空时按现有策略观察多个账号/能力 cohort；指定后只使用这些账号。
    #[serde(default)]
    pub credential_ids: Vec<u64>,
    /// 兼容旧调用方的单账号字段。
    pub credential_id: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateProxyResourceRequest {
    pub name: Option<String>,
    pub proxy_url: Option<String>,
    pub proxy_username: Option<String>,
    pub proxy_password: Option<String>,
    #[serde(default)]
    pub clear_username: bool,
    #[serde(default)]
    pub clear_password: bool,
    pub enabled: Option<bool>,
    pub notes: Option<String>,
    #[serde(default)]
    pub clear_notes: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetCredentialProxyRequest {
    pub proxy_resource_id: Option<u64>,
    pub proxy_url: Option<String>,
    pub proxy_username: Option<String>,
    pub proxy_password: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchUpdateCredentialsRequest {
    pub ids: Vec<u64>,
    #[serde(default)]
    pub disabled: Option<bool>,
    #[serde(default)]
    pub priority: Option<SetPriorityRequest>,
    #[serde(default)]
    pub fast: Option<SetCredentialFastRequest>,
    #[serde(default)]
    pub route_policy: Option<SetCredentialRoutePolicyRequest>,
    #[serde(default)]
    pub regions: Option<SetCredentialRegionsRequest>,
    #[serde(default)]
    pub concurrency: Option<SetCredentialConcurrencyRequest>,
    #[serde(default)]
    pub rpm: Option<SetCredentialRpmRequest>,
    #[serde(default)]
    pub rate_limit_auto_disable: Option<SetCredentialRateLimitAutoDisableRequest>,
    #[serde(default)]
    pub proxy: Option<SetCredentialProxyRequest>,
    /// Proxy resources assigned round-robin in the order of `ids`; replaces `proxy` when non-empty.
    #[serde(default, alias = "proxy_resource_ids")]
    pub proxy_resource_ids: Vec<u64>,
    #[serde(default)]
    pub model_filter: Option<SetSupportedModelsRequest>,
    #[serde(default)]
    pub forced_target_model: Option<SetForcedTargetModelRequest>,
    #[serde(default)]
    pub vm_enabled: Option<bool>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetForcedTargetModelRequest {
    /// 空字符串或 null 清除覆盖，恢复继承全局。
    #[serde(default)]
    pub target: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchUpdateCredentialItem {
    pub id: u64,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchUpdateCredentialsResponse {
    pub total: usize,
    pub success: usize,
    pub failed: usize,
    pub items: Vec<BatchUpdateCredentialItem>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetCredentialVmEnabledRequest {
    #[serde(alias = "vmEnabled")]
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SetCredentialVmEnabledResponse {
    pub success: bool,
    pub credential_id: u64,
    pub vm_enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub slot: Option<crate::kiro::slots::storage::SlotRecord>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalPoolTestRequest {
    pub model: String,
    #[serde(default)]
    pub prompt: Option<String>,
}

fn default_proxy_resource_enabled() -> bool {
    true
}

fn default_proxy_resource_deduplicate() -> bool {
    true
}

fn default_batch_import_continue_on_error() -> bool {
    true
}

/// 测试凭据模型调用请求
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TestCredentialRequest {
    /// Anthropic 兼容模型名，例如 claude-opus-4-5-20251101
    pub model: String,
    /// 测试消息，默认 hi
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
}

/// 测试凭据模型调用响应
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TestCredentialResponse {
    pub success: bool,
    pub credential_id: u64,
    /// 前端选择的 Anthropic 兼容模型名
    pub model: String,
    /// 发送到 Kiro 上游的模型 ID
    pub model_id: String,
    pub prompt: String,
    pub response: String,
    pub duration_ms: u64,
}

// ============ 账号信息查询 ============

/// 账号信息查询响应。字段中的使用量和总额单位是 Kiro credits，不是美元。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BalanceResponse {
    /// 凭据 ID
    pub id: u64,
    /// 查询时间（RFC3339 格式）
    pub checked_at: String,
    /// 订阅类型
    pub subscription_title: Option<String>,
    /// 当前使用量
    pub current_usage: f64,
    /// 使用限额
    pub usage_limit: f64,
    /// 剩余额度
    pub remaining: f64,
    /// 使用百分比
    pub usage_percentage: f64,
    /// 总积分，取上游 usageLimit（含激活的试用和奖励额度）；上游未返回时按订阅档位估算。
    #[serde(default)]
    pub credit_limit: f64,
    /// 快照时的剩余积分 = 总积分 − 上游已用量。
    #[serde(default)]
    pub credit_remaining: f64,
    /// 总积分中扣除奖励额度后的部分。
    #[serde(default)]
    pub credit_base: f64,
    /// 上游激活的奖励额度。
    #[serde(default)]
    pub credit_bonus: f64,
    /// 上游 Overages 开关状态：ENABLED / DISABLED / UNKNOWN。
    #[serde(default)]
    pub overage_status: Option<String>,
    /// 上游 Overages 能力：OVERAGE_CAPABLE / NOT_OVERAGE_CAPABLE 等。
    #[serde(default)]
    pub overage_capability: Option<String>,
    /// Overage 上限（美元）。
    #[serde(default)]
    pub overage_cap: f64,
    /// Overage 单价（美元）。
    #[serde(default)]
    pub overage_rate: f64,
    /// 已产生 Overage 费用（美元）。
    #[serde(default)]
    pub current_overages: f64,
    /// 下次重置时间（Unix 时间戳）
    pub next_reset_at: Option<f64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetCredentialOverageRequest {
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CredentialCreditSummaryResponse {
    pub total_credentials: usize,
    pub enabled_credentials: usize,
    pub disabled_credentials: usize,
    pub total_credit_limit: f64,
    pub total_credit_remaining: f64,
    pub total_current_usage: f64,
    pub enabled_credit_limit: f64,
    pub enabled_credit_remaining: f64,
    pub disabled_credit_limit: f64,
    pub disabled_credit_remaining: f64,
    /// 各账号快照剩余减去快照之后本地计量消耗的合计，读取时计算，不查上游。
    #[serde(default)]
    pub total_estimated_credit_remaining: f64,
    #[serde(default)]
    pub enabled_estimated_credit_remaining: f64,
    /// Recorded estimated cost for all credentials in usage history.
    #[serde(default)]
    pub total_estimated_cost_usd: f64,
    /// Recorded original/upstream cost for all credentials in usage history.
    #[serde(default)]
    pub total_original_cost_usd: f64,
    /// Recorded estimated cost for currently enabled credentials in usage history.
    #[serde(default)]
    pub enabled_estimated_cost_usd: f64,
    /// Recorded original/upstream cost for currently enabled credentials in usage history.
    #[serde(default)]
    pub enabled_original_cost_usd: f64,
    /// Recorded estimated cost for currently disabled credentials in usage history.
    #[serde(default)]
    pub disabled_estimated_cost_usd: f64,
    /// Recorded original/upstream cost for currently disabled credentials in usage history.
    #[serde(default)]
    pub disabled_original_cost_usd: f64,
    pub last_checked_at: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RefreshCredentialInfoRequest {
    pub ids: Vec<u64>,
    #[serde(default)]
    pub force: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CredentialInfoRefreshItem {
    pub id: u64,
    pub email: Option<String>,
    pub disabled: bool,
    pub ok: bool,
    pub info: Option<BalanceResponse>,
    pub error: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CredentialInfoRefreshResponse {
    pub total: usize,
    pub success: usize,
    pub failed: usize,
    pub items: Vec<CredentialInfoRefreshItem>,
}
/// 批量同步 profileArn 的范围。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProfileArnSyncMode {
    /// 只处理还没有 profileArn 的 IdC / External IdP 账号。
    #[default]
    Fill,
    /// 丢弃已存值重新查询，用于已存值有误的情况。
    Rediscover,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncProfileArnRequest {
    pub ids: Vec<u64>,
    #[serde(default)]
    pub mode: ProfileArnSyncMode,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileArnSyncItem {
    pub id: u64,
    pub email: Option<String>,
    /// updated / unchanged / skipped / failed
    pub status: &'static str,
    /// 结果类型：organization / builder_id / none
    pub profile_kind: Option<&'static str>,
    pub error: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileArnSyncResponse {
    pub total: usize,
    pub updated: usize,
    pub unchanged: usize,
    pub skipped: usize,
    pub failed: usize,
    pub items: Vec<ProfileArnSyncItem>,
}

// ============ 负载均衡配置 ============

/// 负载均衡模式响应
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LoadBalancingModeResponse {
    /// 当前模式（"priority"、"balanced"、"health_balanced" 或 "weighted_least_inflight"）
    pub mode: String,
}

/// 满分配置的一行差异：当前值、目标值、以及它影响哪个检测面。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScoreProfileRow {
    pub path: &'static str,
    pub current: serde_json::Value,
    pub target: serde_json::Value,
    pub why: &'static str,
    pub changed: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScoreProfileResponse {
    pub rows: Vec<ScoreProfileRow>,
    pub pending: usize,
    pub backups: Vec<ScoreProfileBackup>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScoreProfileBackup {
    pub id: String,
    pub label: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScoreProfileApplyRequest {
    /// 备份用的备注，缺省时按时间生成。
    #[serde(default)]
    pub label: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScoreProfileApplyResponse {
    pub applied: usize,
    pub backup_id: String,
    pub backup_label: String,
    pub rows: Vec<ScoreProfileRow>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScoreProfileRestoreRequest {
    pub id: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScoreProfileRestoreResponse {
    pub restored_from: String,
    pub restored_label: Option<String>,
}

/// 系统版本响应
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SystemVersionResponse {
    /// 当前服务版本，来自 Cargo package version。
    pub version: &'static str,
    /// 发布构建烧录的 tag（如 `v0.0.344-4b3b7d7`）；本地/无标注构建为空。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub build_tag: Option<&'static str>,
}

/// 设置负载均衡模式请求
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetLoadBalancingModeRequest {
    /// 模式（"priority"、"balanced"、"health_balanced" 或 "weighted_least_inflight"）
    pub mode: String,
}

// ============ 访问密钥 ============

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccessKeysResponse {
    /// 下游客户端调用 /v1/messages 等接口时使用的请求 Key。
    pub request_api_key: String,
    pub masked_request_api_key: String,
    /// 下游客户端调用 API Key 列表。`requestApiKey` 为兼容旧前端保留，等于这里的第一项。
    pub request_api_keys: Vec<RequestApiKeyItem>,
    pub default_request_admission: RequestAdmissionConfig,
    /// 管理后台登录和 /api/admin 认证使用的 Key。
    pub admin_api_key: String,
    pub masked_admin_api_key: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestApiKeyItem {
    pub id: String,
    pub api_key: String,
    pub masked_api_key: String,
    pub primary: bool,
    pub name: String,
    pub enabled: bool,
    pub trusted_internal_probe: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_admission: Option<RequestAdmissionConfig>,
    pub usage_limits: Vec<crate::anthropic::request_key_limits::KeyUsageLimit>,
}

/// Usage against every limit of one request key.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestKeyUsageLimitItem {
    pub key_id: String,
    pub enabled: bool,
    pub statuses: Vec<crate::anthropic::request_key_limits::KeyLimitStatus>,
    /// Set when the counters could not be read (requests for this key are then rejected).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestKeyUsageLimitsResponse {
    /// Day and month windows reset at midnight in this timezone.
    pub timezone: String,
    pub items: Vec<RequestKeyUsageLimitItem>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResetRequestKeyUsageRequest {
    pub period: crate::anthropic::request_key_limits::KeyLimitPeriod,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateRequestApiKeyRequest {
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub request_admission: Option<RequestAdmissionConfig>,
    /// Replaces the key's usage limits; an empty list removes them.
    #[serde(default)]
    pub usage_limits: Option<Vec<crate::anthropic::request_key_limits::KeyUsageLimit>>,
    #[serde(default)]
    pub trusted_internal_probe: Option<bool>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateRequestApiKeyRequest {
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub request_admission: Option<RequestAdmissionConfig>,
    /// Replaces the key's usage limits; an empty list removes them.
    #[serde(default)]
    pub usage_limits: Option<Vec<crate::anthropic::request_key_limits::KeyUsageLimit>>,
    #[serde(default)]
    pub trusted_internal_probe: Option<bool>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateAdminApiKeyRequest {
    pub admin_api_key: String,
}

// ============ 运行时全局配置 ============

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AuxiliaryUpstreamRuntimeResponse {
    pub configured_limit: u32,
    pub in_flight: u32,
    pub peak_in_flight: u32,
    pub rejected: u64,
    pub refresh_client_cache_entries: usize,
    pub refresh_client_cache_max_entries: usize,
    pub refresh_client_builds: u64,
    pub refresh_client_hits: u64,
    pub refresh_client_misses: u64,
    pub refresh_client_cache_saturated: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenRefreshAdmissionRuntimeResponse {
    pub authority: String,
    pub breaker_state: String,
    pub next_probe_after_ms: u64,
    pub configured_rpm: u32,
    pub configured_burst: u32,
    pub admitted: u64,
    pub rate_limited: u64,
    pub coordination_rejected: u64,
    pub redis_errors: u64,
    pub last_retry_after_ms: u64,
    pub remaining_milli_tokens: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeConfigResponse {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proxy_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proxy_username: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proxy_password: Option<String>,
    pub credential_rpm: u32,
    /// 单实例、单个请求 API Key 的准入配置；不表示跨实例聚合上限。
    pub request_admission: RequestAdmissionConfig,
    pub credential_max_concurrent_requests: u32,
    pub credential_info_refresh_concurrency: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kiro_credit_unit_price_usd: Option<f64>,
    pub credential_transient_cooldown_secs: u64,
    pub credential_rate_limit_cooldown_secs: u64,
    pub credential_server_error_cooldown_secs: u64,
    pub credential_network_error_cooldown_secs: u64,
    pub credential_stream_error_cooldown_secs: u64,
    pub credential_empty_turn_cooldown_enabled: bool,
    pub refusal_protection: crate::kiro::token_manager::RefusalProtectionConfig,
    pub credential_upstream_failure_cooldown_enabled: bool,
    pub credential_degrade_enabled: bool,
    pub credential_degrade_suspend_score: f64,
    pub credential_degrade_resume_ratio: f64,
    pub credential_degrade_half_life_secs: u64,
    pub credential_degrade_success_decay: f64,
    pub credential_degrade_probe_percent: u32,
    pub credential_degrade_empty_turn_weight: f64,
    pub credential_degrade_stream_weight: f64,
    pub empty_turn_error_status_code: u16,
    pub empty_response_policy: crate::model::empty_response::EmptyResponsePolicy,
    pub empty_turn_retry_backoff_mode: String,
    pub empty_turn_retry_base_delay_ms: u64,
    pub empty_turn_retry_max_delay_ms: u64,
    pub empty_turn_retry_jitter_percent: u32,
    pub credential_auto_heal_min_interval_secs: u64,
    pub credential_auto_heal_max_consecutive_rounds: u32,
    pub kiro_version_auto_sync_enabled: bool,
    /// 最近一次自动同步读到的官方版本；未开启或尚未读到时为空。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kiro_version_latest: Option<String>,
    pub kiro_version_lifecycle: crate::kiro::kiro_version::LifecycleSnapshot,
    pub kiro_runtime_domain_enabled: bool,
    /// 凭据级客户端画像自洽校验（默认关闭）。
    pub profile_self_consistency_enabled: bool,
    pub credential_protocol_error_cooldown_secs: u64,
    pub credential_auth_error_cooldown_secs: u64,
    pub credential_cooldown_backoff_multiplier: f64,
    pub credential_cooldown_jitter_percent: u32,
    pub credential_probation_secs: u64,
    pub credential_max_cooldown_secs: u64,
    pub credential_dispatch_max_wait_secs: u64,
    pub credential_session_max_concurrent_requests: u32,
    pub kiro_upstream_response_timeout_secs: u64,
    pub kiro_upstream_stream_idle_timeout_secs: u64,
    pub kiro_upstream_stream_max_duration_secs: u64,
    pub stream_keepalive_interval_secs: u64,
    pub stream_pre_output_hold_secs: u64,
    pub stream_first_output_timeout_secs: u64,
    pub kiro_upstream_stream_retry_enabled: bool,
    pub kiro_upstream_stream_retry_max_attempts: u32,
    pub kiro_upstream_usage_only_retry_max_attempts: u32,
    pub inference_upstream_max_attempts: u32,
    pub inference_first_output_timeout_secs: u64,
    pub auxiliary_upstream_max_attempts: u32,
    pub auxiliary_upstream_max_concurrent_requests: u32,
    pub auxiliary_upstream_runtime: AuxiliaryUpstreamRuntimeResponse,
    pub token_refresh_max_rpm: u32,
    pub token_refresh_burst: u32,
    pub token_refresh_background_enabled: bool,
    pub token_refresh_background_interval_secs: u64,
    pub token_refresh_background_lead_secs: u64,
    pub inventory_renew_min_interval_secs: u64,
    pub inventory_renew_max_per_pass: u32,
    pub token_refresh_admission_runtime: TokenRefreshAdmissionRuntimeResponse,
    pub kiro_upstream_stream_retry_on_idle_timeout: bool,
    pub kiro_upstream_stream_retry_on_read_error: bool,
    pub kiro_upstream_stream_retry_on_status_error: bool,
    pub credential_retry_max_attempts: u32,
    pub credential_prompt_logic_retry_enabled: bool,
    pub credential_prompt_logic_retry_max_attempts: u32,
    pub kiro_upstream_region_rotation_enabled: bool,
    pub kiro_region_profile_arn_mismatch_allowed: bool,
    pub default_endpoint: String,
    pub cli_protocol_version: String,
    pub ide_protocol_version: String,
    pub kiro_endpoint_fallback_enabled: bool,
    pub kiro_endpoint_fallback_order: Vec<String>,
    pub local_berserk_mode_enabled: bool,
    pub local_berserk_max_rounds: u32,
    pub local_berserk_round_delay_ms: u64,
    pub account_protection_enabled: bool,
    pub account_protection_session_sticky_enabled: bool,
    pub account_protection_request_jitter_enabled: bool,
    pub account_protection_request_jitter_min_ms: u64,
    pub account_protection_request_jitter_max_ms: u64,
    pub strip_system_reminders_enabled: bool,
    pub credential_in_flight_lease_max_secs: u64,
    pub dispatch_global_max_concurrent_requests: u32,
    pub dispatch_max_queued_requests: u32,
    pub weighted_capacity: WeightedCapacityConfig,
    pub credential_warmup_requests: u32,
    pub credential_warmup_selection_percent: u32,
    pub credential_warmup_max_selection_percent: u32,
    pub scheduler_error_ewma_alpha: f64,
    pub scheduler_priority_weight: f64,
    pub scheduler_load_weight: f64,
    pub scheduler_error_weight: f64,
    pub scheduler_latency_weight: f64,
    pub scheduler_probation_weight: f64,
    pub scheduler_selection_pressure_weight: f64,
    pub scheduler_total_selection_weight: f64,
    pub scheduler_top_k: u32,
    pub selection_failure_sample_limit: usize,
    pub selection_failure_record_enabled: bool,
    pub compression_enabled: bool,
    pub whitespace_compression: bool,
    pub image_processing: ImageProcessingConfig,
    pub body_conversion: BodyConversionConfig,
    pub prompt_injection: PromptInjectionConfig,
    pub route_features: RouteFeaturesConfig,
    pub claude_models_only: bool,
    pub missing_max_tokens: MissingMaxTokensConfig,
    pub local_request_compat: crate::model::config::LocalRequestCompatConfig,
    pub request_capture: crate::model::config::RequestCaptureConfig,
    pub payload_guard_enabled: bool,
    pub payload_guard_mode: PayloadGuardMode,
    pub payload_guard_max_bytes: u64,
    pub payload_guard_kiro_max_weight: u64,
    pub payload_guard_safety_margin_bytes: u64,
    pub payload_guard_trim_history: bool,
    pub payload_guard_external_enabled: bool,
    pub kiro_cache_point_enabled: bool,
    pub kiro_cache_point_tools_only: bool,
    pub kiro_cache_point_record_plan: bool,
    pub payload_shaping: PayloadShapingConfig,
    pub prompt_cache_target_read_ratio: f64,
    pub prompt_cache_token_scale: f64,
    pub prompt_cache_max_simulated_input_tokens: i32,
    pub prompt_cache_cap_jitter_min_tokens: i32,
    pub prompt_cache_cap_jitter_max_tokens: i32,
    pub prompt_cache_scale_min_input_tokens: i32,
    pub prompt_cache_creation_control: PromptCacheCreationControlConfig,
    pub prompt_cache_max_entries_per_account: usize,
    pub prompt_cache_max_entries_global: usize,
    pub prompt_cache_entry_ttl_secs: u64,
    pub prompt_cache_estimated_bytes_limit: u64,
    pub reported_usage: ReportedUsageConfig,
    pub cache_policy: CachePolicyConfig,
    pub defined_cache_routes: Vec<String>,
    pub external_pools: ExternalPoolsConfig,
    pub high_cache_threshold: i32,
    pub compat_profile: CompatProfile,
    pub kiro_agent_mode_strategy: KiroAgentModeStrategy,
    pub model_resolution_mode: ModelResolutionMode,
    pub model_mapping: ModelMappingConfig,
    pub forced_model_mapping: crate::model::forced_model_mapping::ForcedModelMappingConfig,
    pub extract_thinking: bool,
    pub force_hide_thinking: bool,
    pub reasoning_extraction_guard: crate::model::config::ReasoningExtractionGuard,
    pub request_screening: crate::model::request_screening::RequestScreeningConfigResponse,
    pub screening_revision: String,
    pub thinking_policy: crate::model::thinking_policy::ThinkingPolicyConfig,
    pub expose_proxy_warnings: bool,
    pub audit_log_retention_enabled: bool,
    pub audit_log_retention_days: u32,
}

/// 预览请求：请求条件，加上可选的未保存草稿（只用于这次预览）。
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptInjectionPreviewBody {
    #[serde(flatten)]
    pub request: crate::anthropic::PromptInjectionPreviewRequest,
    #[serde(default)]
    pub draft: Option<PromptInjectionDraft>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PromptInjectionDraft {
    #[serde(default)]
    pub prompt_injection: Option<PromptInjectionConfig>,
    #[serde(default)]
    pub route_features: Option<RouteFeaturesConfig>,
}

/// 管理端目录接口的返回。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptInjectionCatalogResponse {
    pub items: Vec<crate::model::prompt_injection::catalog::CatalogEntry>,
    pub fixed: Vec<crate::model::prompt_injection::catalog::FixedInjection>,
    pub max_text_chars: usize,
    pub max_total_text_chars: usize,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateRuntimeConfigRequest {
    pub credential_rpm: u32,
    #[serde(default)]
    pub request_admission: Option<RequestAdmissionConfig>,
    #[serde(default)]
    pub credential_max_concurrent_requests: u32,
    #[serde(default)]
    pub credential_info_refresh_concurrency: Option<u32>,
    /// 缺省表示保持不变；`null` 表示清空；数值表示设置。
    #[serde(default, deserialize_with = "deserialize_optional_f64_update")]
    pub kiro_credit_unit_price_usd: Option<Option<f64>>,
    pub credential_transient_cooldown_secs: u64,
    #[serde(default)]
    pub credential_rate_limit_cooldown_secs: Option<u64>,
    #[serde(default)]
    pub credential_server_error_cooldown_secs: Option<u64>,
    #[serde(default)]
    pub credential_network_error_cooldown_secs: Option<u64>,
    #[serde(default)]
    pub credential_stream_error_cooldown_secs: Option<u64>,
    #[serde(default)]
    pub credential_empty_turn_cooldown_enabled: Option<bool>,
    #[serde(default)]
    pub refusal_protection: Option<crate::kiro::token_manager::RefusalProtectionConfig>,
    #[serde(default)]
    pub credential_upstream_failure_cooldown_enabled: Option<bool>,
    #[serde(default)]
    pub credential_degrade_enabled: Option<bool>,
    #[serde(default)]
    pub credential_degrade_suspend_score: Option<f64>,
    #[serde(default)]
    pub credential_degrade_resume_ratio: Option<f64>,
    #[serde(default)]
    pub credential_degrade_half_life_secs: Option<u64>,
    #[serde(default)]
    pub credential_degrade_success_decay: Option<f64>,
    #[serde(default)]
    pub credential_degrade_probe_percent: Option<u32>,
    #[serde(default)]
    pub credential_degrade_empty_turn_weight: Option<f64>,
    #[serde(default)]
    pub credential_degrade_stream_weight: Option<f64>,
    #[serde(default)]
    pub empty_turn_error_status_code: Option<u16>,
    #[serde(default)]
    pub empty_response_policy: Option<crate::model::empty_response::EmptyResponsePolicy>,
    #[serde(default)]
    pub empty_turn_retry_backoff_mode: Option<String>,
    #[serde(default)]
    pub empty_turn_retry_base_delay_ms: Option<u64>,
    #[serde(default)]
    pub empty_turn_retry_max_delay_ms: Option<u64>,
    #[serde(default)]
    pub empty_turn_retry_jitter_percent: Option<u32>,
    #[serde(default)]
    pub credential_auto_heal_min_interval_secs: Option<u64>,
    #[serde(default)]
    pub credential_auto_heal_max_consecutive_rounds: Option<u32>,
    #[serde(default)]
    pub kiro_version_auto_sync_enabled: Option<bool>,
    #[serde(default)]
    pub kiro_runtime_domain_enabled: Option<bool>,
    /// 凭据级客户端画像自洽校验开关；缺省表示保持现状。
    #[serde(default)]
    pub profile_self_consistency_enabled: Option<bool>,
    #[serde(default)]
    pub credential_protocol_error_cooldown_secs: Option<u64>,
    #[serde(default)]
    pub credential_auth_error_cooldown_secs: Option<u64>,
    #[serde(default)]
    pub credential_cooldown_backoff_multiplier: Option<f64>,
    #[serde(default)]
    pub credential_cooldown_jitter_percent: Option<u32>,
    #[serde(default)]
    pub credential_probation_secs: Option<u64>,
    pub credential_max_cooldown_secs: u64,
    #[serde(default)]
    pub credential_dispatch_max_wait_secs: Option<u64>,
    #[serde(default)]
    pub credential_session_max_concurrent_requests: Option<u32>,
    #[serde(default)]
    pub kiro_upstream_response_timeout_secs: Option<u64>,
    #[serde(default)]
    pub kiro_upstream_stream_idle_timeout_secs: Option<u64>,
    #[serde(default)]
    pub kiro_upstream_stream_max_duration_secs: Option<u64>,
    #[serde(default)]
    pub stream_keepalive_interval_secs: Option<u64>,
    #[serde(default)]
    pub stream_pre_output_hold_secs: Option<u64>,
    #[serde(default)]
    pub stream_first_output_timeout_secs: Option<u64>,
    #[serde(default)]
    pub kiro_upstream_stream_retry_enabled: Option<bool>,
    #[serde(default)]
    pub kiro_upstream_stream_retry_max_attempts: Option<u32>,
    #[serde(default)]
    pub kiro_upstream_usage_only_retry_max_attempts: Option<u32>,
    #[serde(default)]
    pub inference_upstream_max_attempts: Option<u32>,
    #[serde(default)]
    pub inference_first_output_timeout_secs: Option<u64>,
    #[serde(default)]
    pub auxiliary_upstream_max_attempts: Option<u32>,
    #[serde(default)]
    pub auxiliary_upstream_max_concurrent_requests: Option<u32>,
    #[serde(default)]
    pub token_refresh_max_rpm: Option<u32>,
    #[serde(default)]
    pub token_refresh_burst: Option<u32>,
    #[serde(default)]
    pub token_refresh_background_enabled: Option<bool>,
    #[serde(default)]
    pub token_refresh_background_interval_secs: Option<u64>,
    #[serde(default)]
    pub token_refresh_background_lead_secs: Option<u64>,
    #[serde(default)]
    pub inventory_renew_min_interval_secs: Option<u64>,
    #[serde(default)]
    pub inventory_renew_max_per_pass: Option<u32>,
    #[serde(default)]
    pub kiro_upstream_stream_retry_on_idle_timeout: Option<bool>,
    #[serde(default)]
    pub kiro_upstream_stream_retry_on_read_error: Option<bool>,
    #[serde(default)]
    pub kiro_upstream_stream_retry_on_status_error: Option<bool>,
    #[serde(default)]
    pub credential_retry_max_attempts: Option<u32>,
    #[serde(default)]
    pub credential_prompt_logic_retry_enabled: Option<bool>,
    #[serde(default)]
    pub credential_prompt_logic_retry_max_attempts: Option<u32>,
    #[serde(default)]
    pub kiro_upstream_region_rotation_enabled: Option<bool>,
    #[serde(default)]
    pub kiro_region_profile_arn_mismatch_allowed: Option<bool>,
    #[serde(default)]
    pub default_endpoint: Option<String>,
    #[serde(default)]
    pub cli_protocol_version: Option<String>,
    #[serde(default)]
    pub ide_protocol_version: Option<String>,
    #[serde(default)]
    pub kiro_endpoint_fallback_enabled: Option<bool>,
    #[serde(default)]
    pub kiro_endpoint_fallback_order: Option<Vec<String>>,
    #[serde(default)]
    pub local_berserk_mode_enabled: Option<bool>,
    #[serde(default)]
    pub local_berserk_max_rounds: Option<u32>,
    #[serde(default)]
    pub local_berserk_round_delay_ms: Option<u64>,
    #[serde(default)]
    pub account_protection_enabled: Option<bool>,
    #[serde(default)]
    pub account_protection_session_sticky_enabled: Option<bool>,
    #[serde(default)]
    pub account_protection_request_jitter_enabled: Option<bool>,
    #[serde(default)]
    pub account_protection_request_jitter_min_ms: Option<u64>,
    #[serde(default)]
    pub account_protection_request_jitter_max_ms: Option<u64>,
    #[serde(default)]
    pub strip_system_reminders_enabled: Option<bool>,
    #[serde(default)]
    pub credential_in_flight_lease_max_secs: Option<u64>,
    #[serde(default)]
    pub dispatch_global_max_concurrent_requests: Option<u32>,
    #[serde(default)]
    pub dispatch_max_queued_requests: Option<u32>,
    #[serde(default)]
    pub weighted_capacity: Option<WeightedCapacityConfig>,
    pub credential_warmup_requests: u32,
    #[serde(default)]
    pub credential_warmup_selection_percent: Option<u32>,
    #[serde(default)]
    pub credential_warmup_max_selection_percent: Option<u32>,
    #[serde(default)]
    pub scheduler_error_ewma_alpha: Option<f64>,
    #[serde(default)]
    pub scheduler_priority_weight: Option<f64>,
    #[serde(default)]
    pub scheduler_load_weight: Option<f64>,
    #[serde(default)]
    pub scheduler_error_weight: Option<f64>,
    #[serde(default)]
    pub scheduler_latency_weight: Option<f64>,
    #[serde(default)]
    pub scheduler_probation_weight: Option<f64>,
    #[serde(default)]
    pub scheduler_selection_pressure_weight: Option<f64>,
    #[serde(default)]
    pub scheduler_total_selection_weight: Option<f64>,
    #[serde(default)]
    pub scheduler_top_k: Option<u32>,
    #[serde(default)]
    pub selection_failure_sample_limit: Option<usize>,
    #[serde(default)]
    pub selection_failure_record_enabled: Option<bool>,
    pub compression_enabled: bool,
    #[serde(default = "default_true")]
    pub whitespace_compression: bool,
    #[serde(default)]
    pub image_processing: Option<ImageProcessingConfig>,
    #[serde(default)]
    pub body_conversion: Option<BodyConversionConfig>,
    #[serde(default)]
    pub prompt_injection: Option<PromptInjectionConfig>,
    #[serde(default)]
    pub route_features: Option<RouteFeaturesConfig>,
    #[serde(default)]
    pub claude_models_only: Option<bool>,
    /// 已停用的旧字段。收到时返回 400，避免旧版页面把旧结构写回去。
    #[serde(default)]
    pub prompt_steering: Option<serde_json::Value>,
    #[serde(default)]
    pub missing_max_tokens: Option<MissingMaxTokensConfig>,
    #[serde(default)]
    pub local_request_compat: Option<crate::model::config::LocalRequestCompatConfig>,
    #[serde(default)]
    pub request_capture: Option<crate::model::config::RequestCaptureConfig>,
    #[serde(default)]
    pub payload_guard_enabled: Option<bool>,
    #[serde(default)]
    pub payload_guard_mode: Option<PayloadGuardMode>,
    #[serde(default)]
    pub payload_guard_max_bytes: Option<u64>,
    #[serde(default)]
    pub payload_guard_kiro_max_weight: Option<u64>,
    #[serde(default)]
    pub payload_guard_safety_margin_bytes: Option<u64>,
    #[serde(default)]
    pub payload_guard_trim_history: Option<bool>,
    #[serde(default)]
    pub payload_guard_external_enabled: Option<bool>,
    #[serde(default)]
    pub kiro_cache_point_enabled: Option<bool>,
    #[serde(default)]
    pub kiro_cache_point_tools_only: Option<bool>,
    #[serde(default)]
    pub kiro_cache_point_record_plan: Option<bool>,
    #[serde(default)]
    pub payload_shaping: Option<PayloadShapingConfigPatch>,
    #[serde(default)]
    pub prompt_cache_target_read_ratio: Option<f64>,
    #[serde(default)]
    pub prompt_cache_token_scale: Option<f64>,
    #[serde(default)]
    pub prompt_cache_max_simulated_input_tokens: Option<i32>,
    #[serde(default)]
    pub prompt_cache_cap_jitter_min_tokens: Option<i32>,
    #[serde(default)]
    pub prompt_cache_cap_jitter_max_tokens: Option<i32>,
    #[serde(default)]
    pub prompt_cache_scale_min_input_tokens: Option<i32>,
    #[serde(default)]
    pub prompt_cache_creation_control: Option<PromptCacheCreationControlConfig>,
    #[serde(default)]
    pub prompt_cache_max_entries_per_account: Option<usize>,
    #[serde(default)]
    pub prompt_cache_max_entries_global: Option<usize>,
    #[serde(default)]
    pub prompt_cache_entry_ttl_secs: Option<u64>,
    #[serde(default)]
    pub prompt_cache_estimated_bytes_limit: Option<u64>,
    #[serde(default)]
    pub reported_usage: Option<ReportedUsageConfig>,
    #[serde(default)]
    pub cache_policy: Option<CachePolicyConfig>,
    #[serde(default)]
    pub defined_cache_routes: Option<Vec<String>>,
    #[serde(default)]
    pub external_pools: Option<ExternalPoolsConfig>,
    #[serde(default)]
    pub high_cache_threshold: Option<i32>,
    #[serde(default)]
    pub compat_profile: Option<CompatProfile>,
    #[serde(default)]
    pub kiro_agent_mode_strategy: Option<KiroAgentModeStrategy>,
    #[serde(default)]
    pub model_resolution_mode: Option<ModelResolutionMode>,
    #[serde(default)]
    pub model_mapping: Option<ModelMappingConfig>,
    #[serde(default)]
    pub forced_model_mapping: Option<crate::model::forced_model_mapping::ForcedModelMappingConfig>,
    #[serde(default)]
    pub extract_thinking: Option<bool>,
    #[serde(default)]
    pub force_hide_thinking: Option<bool>,
    #[serde(default)]
    pub reasoning_extraction_guard: Option<crate::model::config::ReasoningExtractionGuard>,
    #[serde(default, deserialize_with = "deserialize_request_screening_update")]
    pub request_screening: Option<crate::model::request_screening::RequestScreeningUpdate>,
    #[serde(default)]
    pub thinking_policy: Option<crate::model::thinking_policy::ThinkingPolicyConfig>,
    /// 已停用的旧字段，现在是 `routeFeatures.defaults.thinkingTrigger`。收到时返回 400。
    #[serde(default)]
    pub thinking_trigger_mode: Option<serde_json::Value>,
    #[serde(default)]
    pub expose_proxy_warnings: Option<bool>,
    #[serde(default)]
    pub audit_log_retention_enabled: Option<bool>,
    #[serde(default)]
    pub audit_log_retention_days: Option<u32>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct KiroVersionApplyRequest {
    #[serde(default)]
    pub version: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct KiroVersionPinRequest {
    pub version: String,
}

impl UpdateRuntimeConfigRequest {
    pub fn compression(&self) -> CompressionConfig {
        CompressionConfig {
            enabled: self.compression_enabled,
            whitespace_compression: self.whitespace_compression,
        }
    }
}

fn default_true() -> bool {
    true
}

// ============ 手动模型补充 ============

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManualModelPricingRequest {
    pub input_cost_per_million: f64,
    pub output_cost_per_million: f64,
    /// 5-minute cache write.
    #[serde(default)]
    pub cache_creation_input_cost_per_million: Option<f64>,
    /// 1-hour cache write; defaults to 2x input.
    #[serde(default)]
    pub cache_creation_1h_input_cost_per_million: Option<f64>,
    #[serde(default)]
    pub cache_read_input_cost_per_million: Option<f64>,
}

impl ManualModelPricingRequest {
    pub fn to_pricing(&self) -> Option<ModelPricing> {
        let input = cost_per_token(self.input_cost_per_million)?;
        let output = cost_per_token(self.output_cost_per_million)?;
        let cache_creation = match self.cache_creation_input_cost_per_million {
            Some(value) => cost_per_token(value)?,
            None => input * 1.25,
        };
        let cache_read = match self.cache_read_input_cost_per_million {
            Some(value) => cost_per_token(value)?,
            None => input * 0.1,
        };
        let cache_creation_1h = match self.cache_creation_1h_input_cost_per_million {
            Some(value) => cost_per_token(value)?,
            None => 0.0,
        };
        let pricing = ModelPricing {
            input_cost_per_token: input,
            output_cost_per_token: output,
            cache_creation_input_token_cost: cache_creation,
            cache_creation_1h_input_token_cost: cache_creation_1h,
            cache_read_input_token_cost: cache_read,
        }
        .with_derived_cache_creation_1h_cost();
        pricing.is_usable().then_some(pricing)
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpsertManualModelRequest {
    pub model: String,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub max_input_tokens: Option<i32>,
    #[serde(default)]
    pub max_output_tokens: Option<i32>,
    #[serde(default)]
    pub supports_prompt_caching: Option<bool>,
    #[serde(default)]
    pub supported_input_types: Vec<String>,
    #[serde(default)]
    pub pricing: Option<ManualModelPricingRequest>,
    #[serde(default)]
    pub clear_pricing: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpsertManualModelPriceRequest {
    pub model: String,
    pub pricing: ManualModelPricingRequest,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ManualModelResponse {
    pub success: bool,
    pub message: String,
    pub model: String,
}

impl ManualModelResponse {
    pub fn new(model: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            success: true,
            model: model.into(),
            message: message.into(),
        }
    }
}

fn cost_per_token(value: f64) -> Option<f64> {
    (value.is_finite() && value >= 0.0).then_some(value / 1_000_000.0)
}

// ============ 通用响应 ============

/// 操作成功响应
#[derive(Debug, Serialize)]
pub struct SuccessResponse {
    pub success: bool,
    pub message: String,
}

impl SuccessResponse {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            success: true,
            message: message.into(),
        }
    }
}

/// 错误响应
#[derive(Debug, Serialize)]
pub struct AdminErrorResponse {
    pub error: AdminError,
}

#[derive(Debug, Serialize)]
pub struct AdminError {
    #[serde(rename = "type")]
    pub error_type: String,
    pub message: String,
}

impl AdminErrorResponse {
    pub fn new(error_type: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            error: AdminError {
                error_type: error_type.into(),
                message: message.into(),
            },
        }
    }

    pub fn invalid_request(message: impl Into<String>) -> Self {
        Self::new("invalid_request", message)
    }

    pub fn authentication_error() -> Self {
        Self::new("authentication_error", "Invalid or missing admin API key")
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new("not_found", message)
    }

    pub fn api_error(message: impl Into<String>) -> Self {
        Self::new("api_error", message)
    }

    pub fn internal_error(message: impl Into<String>) -> Self {
        Self::new("internal_error", message)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manual_model_pricing_rejects_negative_or_non_finite_optional_rates() {
        let valid = ManualModelPricingRequest {
            input_cost_per_million: 1.0,
            output_cost_per_million: 2.0,
            cache_creation_input_cost_per_million: None,
            cache_creation_1h_input_cost_per_million: None,
            cache_read_input_cost_per_million: None,
        };
        assert!(valid.to_pricing().is_some());

        assert!(
            ManualModelPricingRequest {
                input_cost_per_million: 0.0,
                output_cost_per_million: 0.0,
                ..valid.clone()
            }
            .to_pricing()
            .is_none()
        );

        for invalid_rate in [-1.0, f64::NAN, f64::INFINITY] {
            assert!(
                ManualModelPricingRequest {
                    input_cost_per_million: invalid_rate,
                    ..valid.clone()
                }
                .to_pricing()
                .is_none()
            );
            assert!(
                ManualModelPricingRequest {
                    output_cost_per_million: invalid_rate,
                    ..valid.clone()
                }
                .to_pricing()
                .is_none()
            );
        }

        for invalid_rate in [-1.0, f64::NAN, f64::INFINITY] {
            for field in 0..3 {
                let request = ManualModelPricingRequest {
                    cache_creation_input_cost_per_million: (field == 0).then_some(invalid_rate),
                    cache_creation_1h_input_cost_per_million: (field == 1).then_some(invalid_rate),
                    cache_read_input_cost_per_million: (field == 2).then_some(invalid_rate),
                    ..valid.clone()
                };
                assert!(
                    request.to_pricing().is_none(),
                    "field={field}, rate={invalid_rate}"
                );
            }
        }

        let zero_one_hour = ManualModelPricingRequest {
            cache_creation_1h_input_cost_per_million: Some(0.0),
            ..valid
        }
        .to_pricing()
        .unwrap();
        assert_eq!(zero_one_hour.cache_creation_1h_input_token_cost, 0.000002);
    }

    #[test]
    fn add_credential_request_accepts_snake_case_import_fields() {
        let json = serde_json::json!({
            "refresh_token": "fake-refresh-token",
            "access_token": "fake-access-token",
            "expires_at": "2026-06-28T00:00:00Z",
            "auth_method": "idc",
            "client_id": "fake-client-id",
            "client_secret": "fake-client-secret",
            "token_endpoint": "https://login.example.com/oauth2/v2.0/token",
            "issuer_url": "https://login.example.com/tenant/v2.0",
            "scopes": "offline_access codewhisperer:conversations",
            "profile_arn": "arn:aws:codewhisperer:us-east-1:123456789012:profile/FAKE",
            "region": "us-east-1",
            "auth_region": "us-west-2",
            "api_region": "eu-west-1",
            "machine_id": "fake-machine-id",
            "kiro_version": "2.0.555",
            "max_concurrent_requests": 3
        });

        let req: AddCredentialRequest = serde_json::from_value(json).unwrap();

        assert_eq!(req.access_token.as_deref(), Some("fake-access-token"));
        assert_eq!(req.expires_at.as_deref(), Some("2026-06-28T00:00:00Z"));
        assert_eq!(req.refresh_token.as_deref(), Some("fake-refresh-token"));
        assert_eq!(req.auth_method, "idc");
        assert_eq!(req.client_id.as_deref(), Some("fake-client-id"));
        assert_eq!(req.client_secret.as_deref(), Some("fake-client-secret"));
        assert_eq!(
            req.token_endpoint.as_deref(),
            Some("https://login.example.com/oauth2/v2.0/token")
        );
        assert_eq!(
            req.issuer_url.as_deref(),
            Some("https://login.example.com/tenant/v2.0")
        );
        assert_eq!(
            req.scopes.as_deref(),
            Some("offline_access codewhisperer:conversations")
        );
        assert_eq!(
            req.profile_arn.as_deref(),
            Some("arn:aws:codewhisperer:us-east-1:123456789012:profile/FAKE")
        );
        assert_eq!(req.region.as_deref(), Some("us-east-1"));
        assert_eq!(req.auth_region.as_deref(), Some("us-west-2"));
        assert_eq!(req.api_region.as_deref(), Some("eu-west-1"));
        assert_eq!(req.machine_id.as_deref(), Some("fake-machine-id"));
        assert_eq!(req.kiro_version.as_deref(), Some("2.0.555"));
        assert_eq!(req.system_version, None);
        assert_eq!(req.node_version, None);
        assert_eq!(req.max_concurrent_requests, Some(3));
        assert_eq!(req.auto_discover_supported_models, None);
    }

    #[test]
    fn add_credential_request_accepts_camel_case_import_fields() {
        let json = serde_json::json!({
            "refreshToken": "fake-refresh-token",
            "accessToken": "fake-access-token",
            "expired": "2026-06-28T00:00:00Z",
            "authMethod": "idc",
            "clientId": "fake-client-id",
            "clientSecret": "fake-client-secret",
            "tokenEndpoint": "https://login.example.com/oauth2/v2.0/token",
            "issuerUrl": "https://login.example.com/tenant/v2.0",
            "scopes": "offline_access codewhisperer:completions",
            "profileArn": "arn:aws:codewhisperer:us-east-1:123456789012:profile/FAKE",
            "region": "us-east-1",
            "authRegion": "us-west-2",
            "apiRegion": "eu-west-1",
            "machineId": "fake-machine-id",
            "kiroVersion": "2.0.555",
            "systemVersion": "win32#10.0.26100",
            "nodeVersion": "20.18.1",
            "maxConcurrentRequests": 3
        });

        let req: AddCredentialRequest = serde_json::from_value(json).unwrap();

        assert_eq!(req.access_token.as_deref(), Some("fake-access-token"));
        assert_eq!(req.expires_at.as_deref(), Some("2026-06-28T00:00:00Z"));
        assert_eq!(req.refresh_token.as_deref(), Some("fake-refresh-token"));
        assert_eq!(req.auth_method, "idc");
        assert_eq!(req.client_id.as_deref(), Some("fake-client-id"));
        assert_eq!(req.client_secret.as_deref(), Some("fake-client-secret"));
        assert_eq!(
            req.token_endpoint.as_deref(),
            Some("https://login.example.com/oauth2/v2.0/token")
        );
        assert_eq!(
            req.issuer_url.as_deref(),
            Some("https://login.example.com/tenant/v2.0")
        );
        assert_eq!(
            req.scopes.as_deref(),
            Some("offline_access codewhisperer:completions")
        );
        assert_eq!(
            req.profile_arn.as_deref(),
            Some("arn:aws:codewhisperer:us-east-1:123456789012:profile/FAKE")
        );
        assert_eq!(req.region.as_deref(), Some("us-east-1"));
        assert_eq!(req.auth_region.as_deref(), Some("us-west-2"));
        assert_eq!(req.api_region.as_deref(), Some("eu-west-1"));
        assert_eq!(req.machine_id.as_deref(), Some("fake-machine-id"));
        assert_eq!(req.kiro_version.as_deref(), Some("2.0.555"));
        assert_eq!(req.system_version.as_deref(), Some("win32#10.0.26100"));
        assert_eq!(req.node_version.as_deref(), Some("20.18.1"));
        assert_eq!(req.max_concurrent_requests, Some(3));
        assert_eq!(req.auto_discover_supported_models, None);
    }

    #[test]
    fn add_and_batch_import_requests_accept_tags_and_labels() {
        let camel: AddCredentialRequest = serde_json::from_value(serde_json::json!({
            "kiroApiKey": "ksk_fake",
            "tags": ["team-a", "生产"]
        }))
        .unwrap();
        assert_eq!(camel.tags, vec!["team-a", "生产"]);

        let snake: AddCredentialRequest = serde_json::from_value(serde_json::json!({
            "kiro_api_key": "ksk_fake",
            "labels": ["legacy"]
        }))
        .unwrap();
        assert_eq!(snake.tags, vec!["legacy"]);

        let batch: BatchCredentialImportRequest = serde_json::from_value(serde_json::json!({
            "defaults": {
                "labels": ["team-a"]
            },
            "credentials": [{
                "kiroApiKey": "ksk_fake",
                "tags": ["team-b"]
            }]
        }))
        .unwrap();
        assert_eq!(batch.defaults.tags, vec!["team-a"]);
        assert_eq!(batch.credentials[0].tags, vec!["team-b"]);
    }

    #[test]
    fn import_requests_default_model_autodiscovery_off_but_accept_override() {
        let add_req: AddCredentialRequest = serde_json::from_value(serde_json::json!({
            "kiroApiKey": "ksk_fake",
            "autoDiscoverSupportedModels": true
        }))
        .unwrap();
        assert_eq!(add_req.auto_discover_supported_models, Some(true));

        let batch_req: BatchCredentialImportRequest = serde_json::from_value(serde_json::json!({
            "credentials": [{ "kiroApiKey": "ksk_fake" }]
        }))
        .unwrap();
        assert!(!batch_req.auto_discover_supported_models);

        let batch_override: BatchCredentialImportRequest =
            serde_json::from_value(serde_json::json!({
                    "autoDiscoverSupportedModels": true,
                    "credentials": [{ "kiroApiKey": "ksk_fake" }]
            }))
            .unwrap();
        assert!(batch_override.auto_discover_supported_models);
    }

    #[test]
    fn batch_import_accepts_round_robin_proxy_resource_ids() {
        let request: BatchCredentialImportRequest = serde_json::from_value(serde_json::json!({
            "defaults": {
                "proxyResourceIds": [1, 3, 5]
            },
            "credentials": [{ "kiroApiKey": "ksk_fake" }]
        }))
        .unwrap();

        assert_eq!(request.defaults.proxy_resource_ids, vec![1, 3, 5]);
        assert!(request.defaults.proxy_resource_id.is_none());
    }

    #[test]
    fn add_credential_request_leaves_missing_auth_method_for_server_inference() {
        let json = serde_json::json!({
            "refreshToken": "fake-refresh-token",
            "accessToken": "fake-access-token",
            "clientId": "fake-client-id",
            "clientSecret": "fake-client-secret",
            "profileArn": "arn:aws:codewhisperer:us-east-1:123456789012:profile/FAKE"
        });

        let req: AddCredentialRequest = serde_json::from_value(json).unwrap();

        assert_eq!(req.auth_method, "");
        assert_eq!(req.client_id.as_deref(), Some("fake-client-id"));
        assert_eq!(req.client_secret.as_deref(), Some("fake-client-secret"));
    }

    #[test]
    fn batch_update_credentials_request_accepts_priority_and_clear_overrides() {
        let json = serde_json::json!({
            "ids": [1, 2, 2],
            "priority": { "priority": 0 },
            "concurrency": { "maxConcurrentRequests": null },
            "rpm": { "rpm": null }
        });

        let req: BatchUpdateCredentialsRequest = serde_json::from_value(json).unwrap();

        assert_eq!(req.ids, vec![1, 2, 2]);
        assert_eq!(req.priority.unwrap().priority, 0);
        assert_eq!(req.concurrency.unwrap().max_concurrent_requests, None);
        assert_eq!(req.rpm.unwrap().rpm, None);
        assert!(req.regions.is_none());
        assert!(req.proxy.is_none());
        assert!(req.proxy_resource_ids.is_empty());
    }

    #[test]
    fn batch_update_accepts_enabled_and_disabled_states_independently() {
        for disabled in [true, false] {
            let req: BatchUpdateCredentialsRequest =
                serde_json::from_value(serde_json::json!({"ids":[1,2],"disabled":disabled}))
                    .unwrap();
            assert_eq!(req.disabled, Some(disabled));
            assert!(req.priority.is_none());
        }
    }

    #[test]
    fn batch_update_credentials_request_accepts_round_robin_proxy_resource_ids() {
        let req: BatchUpdateCredentialsRequest = serde_json::from_value(serde_json::json!({
            "ids": [4, 5, 6],
            "proxyResourceIds": [9, 3]
        }))
        .unwrap();

        assert_eq!(req.proxy_resource_ids, vec![9, 3]);
        assert!(req.proxy.is_none());
    }

    #[test]
    fn batch_delete_credentials_request_accepts_camel_case_ids() {
        let req: BatchDeleteCredentialsRequest = serde_json::from_value(serde_json::json!({
            "ids": [7, 3, 7],
            "disableFirst": true
        }))
        .unwrap();

        assert_eq!(req.ids, vec![7, 3, 7]);
        assert!(req.disable_first);
    }

    #[test]
    fn batch_delete_credentials_request_defaults_disable_first_to_false() {
        let req: BatchDeleteCredentialsRequest = serde_json::from_value(serde_json::json!({
            "ids": [7, 3, 7]
        }))
        .unwrap();

        assert_eq!(req.ids, vec![7, 3, 7]);
        assert!(!req.disable_first);
    }
}

// ============ 订阅等级模型列表 ============

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SubscriptionModelCredential {
    pub id: u64,
    pub disabled: bool,
}

/// 一个订阅等级的模型列表与账号统计。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SubscriptionModelListItem {
    pub metadata:
        std::collections::BTreeMap<String, crate::model::config::SubscriptionModelMetadata>,
    pub credentials: Vec<SubscriptionModelCredential>,
    pub tier: String,
    pub label: String,
    /// 未设置列表时为空。
    pub models: Vec<String>,
    pub source: Option<String>,
    pub updated_at: Option<String>,
    pub source_credential_id: Option<u64>,
    /// 该等级的账号数。
    pub credential_count: usize,
    /// 其中没有设置自身支持模型、因而按等级列表限制的账号数。
    pub tier_limited_count: usize,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SubscriptionModelListsResponse {
    pub items: Vec<SubscriptionModelListItem>,
}

/// 手动设置一个等级的列表；`models` 为空表示删除（不限制）。
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetSubscriptionModelListRequest {
    pub models: Vec<String>,
    #[serde(default)]
    pub metadata:
        std::collections::BTreeMap<String, crate::model::config::SubscriptionModelMetadata>,
}

/// 从该等级的一个账号重新获取模型列表；不指定账号时自动选一个可用账号。
#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SyncSubscriptionModelListRequest {
    #[serde(default)]
    pub credential_id: Option<u64>,
}
