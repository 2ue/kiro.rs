use serde::Serialize;

use std::collections::HashMap;
use std::time::{Duration as StdDuration, Instant};

use crate::http_client::ProxyConfig;
use crate::kiro::identity::{AccountIdentityProfile, hash_machine_id};
use crate::kiro::kiro_version::streaming_sdk_version_for_ide;
use crate::kiro::machine_id::{MACHINE_ID_DERIVATION_VERSION, resolve_from_credentials};
use crate::kiro::model::credentials::KiroCredentials;
use crate::kiro::profile_consistency::{
    check_kiro_version_override, check_system_version_override,
};
use crate::model::config::Config;

use super::account_state::{CredentialEntry, ProxyResourceRuntime};
use super::capacity::effective_max_concurrent_requests;
use super::cooldown::{entry_any_cooldown_remaining, entry_cooldown_snapshots};
use super::rpm::{effective_rpm, entry_rate_limit_remaining};
use super::strategy::{scheduler_score_with_config, selection_pressure_from_totals};

/// 凭据条目快照（用于 Admin API 读取）
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CredentialIdentitySnapshot {
    /// 仅用于审计和比对的 machineId 哈希，不返回原始 machineId。
    pub machine_id_hash: String,
    /// machineId 的来源。
    pub machine_id_source: String,
    /// 身份派生规则版本。
    pub fingerprint_version: String,
    /// 请求使用的上游协议标识。
    pub protocol: String,
    /// 请求使用的客户端身份模板。
    pub ua_profile: String,
    /// 请求使用的 TLS 后端模板。
    pub tls_profile: String,
}

fn identity_snapshot_from_credentials(
    credentials: &KiroCredentials,
    config: &Config,
) -> CredentialIdentitySnapshot {
    let profile = AccountIdentityProfile::from_credentials(credentials, config);
    CredentialIdentitySnapshot {
        machine_id_hash: profile.machine_id_hash,
        machine_id_source: profile.machine_id_source.as_str().to_string(),
        fingerprint_version: profile.fingerprint_version.to_string(),
        protocol: profile.protocol.to_string(),
        ua_profile: profile.ua_profile.to_string(),
        tls_profile: profile.tls_profile.to_string(),
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CredentialEntrySnapshot {
    /// 凭据唯一 ID
    pub id: u64,
    /// 凭据创建时间（RFC3339 格式）
    pub created_at: Option<String>,
    /// 凭据更新时间（RFC3339 格式）
    pub updated_at: Option<String>,
    /// 优先级
    pub priority: u32,
    pub fast: u32,
    pub route_mode: crate::model::config::ExternalPoolRouteMode,
    pub route_rules: Vec<String>,
    /// 是否被禁用
    pub disabled: bool,
    /// 连续失败次数
    pub failure_count: u32,
    /// 认证方式
    pub auth_method: Option<String>,
    /// 上游身份提供方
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
    /// 账号级身份画像摘要。
    pub identity: CredentialIdentitySnapshot,
    /// Token 过期时间
    pub expires_at: Option<String>,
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
    /// 凭据支持的模型列表。空列表表示不限制模型调度。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forced_target_model: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub supported_models: Vec<String>,
    pub model_filter_mode: crate::model::model_support::ModelFilterMode,
    /// 账号标签。标签属于账号属性，不参与调度。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// 是否启用 VM 槽位。
    pub vm_enabled: bool,
    /// API 调用成功次数
    pub success_count: u64,
    /// 调度器实际选中该凭据的总次数。
    pub total_selection_count: u64,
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
    /// 绑定的代理/家宽资源 ID。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proxy_resource_id: Option<u64>,
    /// 绑定的代理/家宽资源名称。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proxy_resource_name: Option<String>,
    /// 实际生效的代理 URL（直接代理、绑定资源或全局代理）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effective_proxy_url: Option<String>,
    /// 实际代理来源：direct / resource / global / none。
    pub effective_proxy_source: String,
    /// Token 刷新连续失败次数
    pub refresh_failure_count: u32,
    /// 禁用原因
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disabled_reason: Option<String>,
    /// 端点名称（未显式配置时返回 None，由 Admin 层回退到默认值）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    /// 是否处于临时冷却。
    pub cooled_down: bool,
    /// 临时冷却剩余秒数。
    pub cooldown_remaining_secs: u64,
    /// 临时冷却原因。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cooldown_reason: Option<String>,
    /// 当前所有活动冷却项，包含全局冷却和模型专属冷却。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cooldowns: Vec<CredentialCooldownSnapshot>,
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
    /// 凭据级最大并发覆盖值。None 表示继承全局；Some(0) 表示该凭据不限并发。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_concurrent_requests_override: Option<u32>,
    /// 当前生效的凭据每分钟请求数。0 表示不限制。
    pub rpm: u32,
    /// 凭据级 RPM 覆盖值。None 表示继承全局；Some(0) 表示该凭据不限 RPM。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rpm_override: Option<u32>,
    /// 429 临时风控是否自动禁用账号。
    pub rate_limit_auto_disable_enabled: bool,
    /// 并发占用 lease 自动回收阈值。0 表示关闭自动回收。
    pub in_flight_lease_max_secs: u64,
    /// 预热剩余请求数。
    pub warmup_remaining: u32,
    /// 连续瞬态错误次数。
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
    /// 当前劣化分（按调度实际使用的模型维度，未指定模型时取该账号全局值）。
    ///
    /// 达到 `credential_degrade_suspend_score` 时该账号在调度中被暂时摘除；
    /// 成功会衰减、静置会按半衰期衰减，恢复后自动回到候选集。
    pub degrade_score: f64,
    /// 是否因劣化分达到阈值被暂时摘除。
    pub degraded: bool,
    /// 降权观察窗口剩余秒数。
    pub probation_remaining_secs: u64,
    /// 调度选中该凭据次数。
    pub scheduler_selection_count: u64,
    /// 10 秒内调度选中次数。
    pub recent_scheduler_selection_count_10s: u32,
    /// 60 秒内调度选中次数。
    pub recent_scheduler_selection_count_60s: u32,
    /// 5 分钟内调度选中次数。
    pub recent_scheduler_selection_count_5m: u32,
    /// 近期调度压力，1 表示约等于平均份额，越高表示近期被选中过多。
    pub scheduler_selection_pressure: f64,
    /// 当前健康评分；越低越优先，仅健康均衡模式有实际决策意义。
    pub scheduler_score: f64,
}

/// 凭据基础字段快照（用于 Admin 轻量列表）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CredentialBaseSnapshot {
    pub id: u64,
    pub created_at: Option<String>,
    pub updated_at: Option<String>,
    pub priority: u32,
    pub fast: u32,
    pub route_mode: crate::model::config::ExternalPoolRouteMode,
    pub route_rules: Vec<String>,
    pub disabled: bool,
    pub disabled_reason: Option<String>,
    pub auth_method: Option<String>,
    pub provider: Option<String>,
    pub region: Option<String>,
    pub auth_region: Option<String>,
    pub api_region: Option<String>,
    pub effective_auth_region: String,
    pub effective_api_region: String,
    pub has_profile_arn: bool,
    /// 账号级身份画像摘要。
    pub identity: CredentialIdentitySnapshot,
    pub refresh_token_hash: Option<String>,
    pub api_key_hash: Option<String>,
    pub masked_api_key: Option<String>,
    pub email: Option<String>,
    pub subscription_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forced_target_model: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub supported_models: Vec<String>,
    pub model_filter_mode: crate::model::model_support::ModelFilterMode,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    pub vm_enabled: bool,
    pub has_proxy: bool,
    pub proxy_url: Option<String>,
    pub proxy_username: Option<String>,
    pub proxy_password: Option<String>,
    pub proxy_resource_id: Option<u64>,
    pub proxy_resource_name: Option<String>,
    pub effective_proxy_url: Option<String>,
    pub effective_proxy_source: String,
    pub endpoint: Option<String>,
    pub max_concurrent_requests: u32,
    pub max_concurrent_requests_override: Option<u32>,
    pub rpm: u32,
    pub rpm_override: Option<u32>,
    pub rate_limit_auto_disable_enabled: bool,
    pub warmup_remaining: u32,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ManagerBaseSnapshot {
    pub entries: Vec<CredentialBaseSnapshot>,
    pub current_id: u64,
    pub total: usize,
    pub available: usize,
    pub global_in_flight_requests: u32,
    pub queued_requests: u32,
    pub global_max_concurrent_requests: u32,
    pub max_queued_requests: u32,
    pub runtime_fresh: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ManagerSummarySnapshot {
    pub current_id: u64,
    pub total: usize,
    pub available: usize,
    pub global_in_flight_requests: u32,
    pub queued_requests: u32,
    pub global_max_concurrent_requests: u32,
    pub max_queued_requests: u32,
    pub runtime_fresh: bool,
    pub account_states: ManagerAccountStateCounts,
}

/// Counts over enabled accounts for the admin overview.
#[derive(Debug, Clone, Copy, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ManagerAccountStateCounts {
    /// Enabled and not in an account-wide cooldown right now.
    pub schedulable: usize,
    /// Enabled with any active cooldown (account-wide or for some model).
    pub cooling_down: usize,
    /// Enabled with at least one request in flight on this instance.
    pub in_use: usize,
    /// Enabled with recent call or token-refresh failures.
    pub failing: usize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ManagerRuntimeSnapshot {
    pub entries: Vec<CredentialEntrySnapshot>,
    pub current_id: u64,
    pub total: usize,
    pub available: usize,
    pub runtime_fresh: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CredentialCooldownSnapshot {
    pub model: Option<String>,
    pub global: bool,
    pub remaining_secs: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// 凭据管理器状态快照
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ManagerSnapshot {
    /// 凭据条目列表
    pub entries: Vec<CredentialEntrySnapshot>,
    /// 当前活跃凭据 ID
    pub current_id: u64,
    /// 总凭据数量
    pub total: usize,
    /// 可用凭据数量
    pub available: usize,
    /// 全局正在处理的调度请求数量。
    pub global_in_flight_requests: u32,
    /// 全局等待调度容量的请求数量。
    pub queued_requests: u32,
    /// 全局最大并发限制。0 表示不限。
    pub global_max_concurrent_requests: u32,
    /// 全局等待队列上限。0 表示不限。
    pub max_queued_requests: u32,
}

fn effective_proxy_display_with_resources(
    creds: &KiroCredentials,
    resources: &HashMap<u64, ProxyResourceRuntime>,
    global_proxy: Option<&ProxyConfig>,
) -> (Option<String>, String) {
    match creds.proxy_url.as_deref() {
        Some(url) if url.eq_ignore_ascii_case(KiroCredentials::PROXY_DIRECT) => {
            (None, "direct".to_string())
        }
        Some(url) => (Some(url.to_string()), "credential".to_string()),
        None => {
            if let Some(resource_id) = creds.proxy_resource_id {
                if let Some(resource) = resources.get(&resource_id) {
                    if resource.enabled {
                        return (Some(resource.proxy_url.clone()), "resource".to_string());
                    }
                    return (None, "resource_disabled".to_string());
                }
                return (None, "resource_missing".to_string());
            }
            match global_proxy {
                Some(proxy) => (Some(proxy.url.clone()), "global".to_string()),
                None => (None, "none".to_string()),
            }
        }
    }
}

fn proxy_resource_name_from_resources(
    resources: &HashMap<u64, ProxyResourceRuntime>,
    resource_id: Option<u64>,
) -> Option<String> {
    let resource_id = resource_id?;
    resources
        .get(&resource_id)
        .map(|resource| resource.name.clone())
}

fn normalized_auth_method(credentials: &KiroCredentials) -> Option<String> {
    credentials
        .effective_auth_kind()
        .map(|kind| kind.as_str().to_string())
        .or_else(|| credentials.auth_method.clone())
}

pub(super) fn base_snapshot_from_entry(
    entry: &CredentialEntry,
    config: &Config,
    resources: &HashMap<u64, ProxyResourceRuntime>,
    global_proxy: Option<&ProxyConfig>,
    hash_secret: fn(&str) -> String,
    mask_secret: fn(&str) -> String,
) -> CredentialBaseSnapshot {
    let (effective_proxy_url, effective_proxy_source) =
        effective_proxy_display_with_resources(&entry.credentials, resources, global_proxy);
    let proxy_resource_id = entry.credentials.proxy_resource_id;
    CredentialBaseSnapshot {
        id: entry.id,
        created_at: entry.credentials.created_at.clone(),
        updated_at: entry.credentials.updated_at.clone(),
        priority: entry.credentials.priority,
        fast: entry.credentials.fast,
        route_mode: entry.credentials.route_mode,
        route_rules: entry.credentials.route_rules.clone(),
        disabled: entry.disabled,
        disabled_reason: entry.disabled_reason.map(|r| r.as_str().to_string()),
        auth_method: normalized_auth_method(&entry.credentials),
        provider: entry.credentials.provider.clone(),
        region: entry.credentials.region.clone(),
        auth_region: entry.credentials.auth_region.clone(),
        api_region: entry.credentials.api_region.clone(),
        effective_auth_region: entry.credentials.effective_auth_region(config).to_string(),
        effective_api_region: entry.credentials.effective_api_region(config).to_string(),
        has_profile_arn: entry.credentials.profile_arn.is_some(),
        identity: identity_snapshot_from_credentials(&entry.credentials, config),
        refresh_token_hash: if entry.credentials.is_api_key_credential() {
            None
        } else {
            entry.credentials.refresh_token.as_deref().map(hash_secret)
        },
        api_key_hash: if entry.credentials.is_api_key_credential() {
            entry.credentials.kiro_api_key.as_deref().map(hash_secret)
        } else {
            None
        },
        masked_api_key: if entry.credentials.is_api_key_credential() {
            entry.credentials.kiro_api_key.as_deref().map(mask_secret)
        } else {
            None
        },
        email: entry.credentials.email.clone(),
        subscription_title: entry.credentials.subscription_title.clone(),
        supported_models: entry.credentials.supported_models.clone(),
        model_filter_mode: entry.credentials.model_filter_mode,
        forced_target_model: entry.credentials.forced_target_model.clone(),
        tags: entry.credentials.tags.clone(),
        vm_enabled: entry.credentials.is_vm_enabled(),
        has_proxy: effective_proxy_url.is_some(),
        proxy_url: entry.credentials.proxy_url.clone(),
        proxy_username: entry.credentials.proxy_username.clone(),
        proxy_password: entry.credentials.proxy_password.clone(),
        proxy_resource_id,
        proxy_resource_name: proxy_resource_name_from_resources(resources, proxy_resource_id),
        effective_proxy_url,
        effective_proxy_source,
        endpoint: entry.credentials.endpoint.clone(),
        max_concurrent_requests: effective_max_concurrent_requests(
            entry,
            config.credential_max_concurrent_requests,
            config.scheduling_jitter.band(),
        ),
        max_concurrent_requests_override: entry.credentials.max_concurrent_requests,
        rpm: effective_rpm(
            entry,
            config.credential_rpm.unwrap_or(0),
            config.scheduling_jitter.band(),
        ),
        rpm_override: entry.credentials.rpm,
        rate_limit_auto_disable_enabled: entry.credentials.rate_limit_auto_disable_enabled(),
        warmup_remaining: entry.warmup_remaining,
    }
}

pub(super) fn runtime_snapshot_from_entry(
    entry: &CredentialEntry,
    config: &Config,
    resources: &HashMap<u64, ProxyResourceRuntime>,
    global_proxy: Option<&ProxyConfig>,
    max_concurrent_requests: u32,
    lease_max_age: Option<StdDuration>,
    now: Instant,
    now_ms: i64,
    score_total_recent: u64,
    score_candidate_count: usize,
    hash_secret: fn(&str) -> String,
    mask_secret: fn(&str) -> String,
) -> CredentialEntrySnapshot {
    let (effective_proxy_url, effective_proxy_source) =
        effective_proxy_display_with_resources(&entry.credentials, resources, global_proxy);
    let proxy_resource_id = entry.credentials.proxy_resource_id;
    let oldest_in_flight_age_secs = entry
        .in_flight_leases
        .iter()
        .map(|lease| now.saturating_duration_since(lease.acquired_at).as_secs())
        .max()
        .unwrap_or(0);
    let newest_in_flight_idle_secs = entry
        .in_flight_leases
        .iter()
        .map(|lease| now.saturating_duration_since(lease.last_seen_at).as_secs())
        .min()
        .unwrap_or(0);
    let cooldowns = entry_cooldown_snapshots(entry, now);
    let cooldown_reason = cooldowns
        .iter()
        .find_map(|cooldown| cooldown.reason.clone());
    let selection_pressure =
        selection_pressure_from_totals(entry, score_total_recent, score_candidate_count);

    CredentialEntrySnapshot {
        id: entry.id,
        created_at: entry.credentials.created_at.clone(),
        updated_at: entry.credentials.updated_at.clone(),
        priority: entry.credentials.priority,
        fast: entry.credentials.fast,
        route_mode: entry.credentials.route_mode,
        route_rules: entry.credentials.route_rules.clone(),
        disabled: entry.disabled,
        failure_count: entry.failure_count,
        auth_method: normalized_auth_method(&entry.credentials),
        provider: entry.credentials.provider.clone(),
        region: entry.credentials.region.clone(),
        auth_region: entry.credentials.auth_region.clone(),
        api_region: entry.credentials.api_region.clone(),
        effective_auth_region: entry.credentials.effective_auth_region(config).to_string(),
        effective_api_region: entry.credentials.effective_api_region(config).to_string(),
        has_profile_arn: entry.credentials.profile_arn.is_some(),
        identity: identity_snapshot_from_credentials(&entry.credentials, config),
        expires_at: if entry.credentials.is_api_key_credential() {
            None
        } else {
            entry.credentials.expires_at.clone()
        },
        refresh_token_hash: if entry.credentials.is_api_key_credential() {
            None
        } else {
            entry.credentials.refresh_token.as_deref().map(hash_secret)
        },
        api_key_hash: if entry.credentials.is_api_key_credential() {
            entry.credentials.kiro_api_key.as_deref().map(hash_secret)
        } else {
            None
        },
        masked_api_key: if entry.credentials.is_api_key_credential() {
            entry.credentials.kiro_api_key.as_deref().map(mask_secret)
        } else {
            None
        },
        email: entry.credentials.email.clone(),
        subscription_title: entry.credentials.subscription_title.clone(),
        supported_models: entry.credentials.supported_models.clone(),
        model_filter_mode: entry.credentials.model_filter_mode,
        forced_target_model: entry.credentials.forced_target_model.clone(),
        tags: entry.credentials.tags.clone(),
        vm_enabled: entry.credentials.is_vm_enabled(),
        success_count: entry.success_count,
        total_selection_count: entry.total_selection_count,
        last_used_at: entry.last_used_at.clone(),
        has_proxy: effective_proxy_url.is_some(),
        proxy_url: entry.credentials.proxy_url.clone(),
        proxy_username: entry.credentials.proxy_username.clone(),
        proxy_password: entry.credentials.proxy_password.clone(),
        proxy_resource_id,
        proxy_resource_name: proxy_resource_name_from_resources(resources, proxy_resource_id),
        effective_proxy_url,
        effective_proxy_source,
        refresh_failure_count: entry.refresh_failure_count,
        disabled_reason: entry.disabled_reason.map(|r| r.as_str().to_string()),
        endpoint: entry.credentials.endpoint.clone(),
        cooled_down: entry_any_cooldown_remaining(entry, now).is_some(),
        cooldown_remaining_secs: entry_any_cooldown_remaining(entry, now)
            .map(|duration| duration.as_secs().saturating_add(1))
            .unwrap_or(0),
        cooldown_reason,
        cooldowns,
        rate_limited: entry_rate_limit_remaining(
            entry,
            config.credential_rpm.unwrap_or(0),
            now,
            config.scheduling_jitter.band(),
        )
        .is_some(),
        rate_limit_remaining_secs: entry_rate_limit_remaining(
            entry,
            config.credential_rpm.unwrap_or(0),
            now,
            config.scheduling_jitter.band(),
        )
        .map(|duration| duration.as_secs().saturating_add(1))
        .unwrap_or(0),
        in_flight_requests: entry.in_flight_requests,
        oldest_in_flight_age_secs,
        newest_in_flight_idle_secs,
        max_concurrent_requests: effective_max_concurrent_requests(
            entry,
            max_concurrent_requests,
            config.scheduling_jitter.band(),
        ),
        max_concurrent_requests_override: entry.credentials.max_concurrent_requests,
        rpm: effective_rpm(
            entry,
            config.credential_rpm.unwrap_or(0),
            config.scheduling_jitter.band(),
        ),
        rpm_override: entry.credentials.rpm,
        rate_limit_auto_disable_enabled: entry.credentials.rate_limit_auto_disable_enabled(),
        in_flight_lease_max_secs: lease_max_age
            .map(|duration| duration.as_secs())
            .unwrap_or(0),
        warmup_remaining: entry.warmup_remaining,
        transient_failure_streak: entry.health.transient_failure_streak,
        recent_error_rate: entry.health.recent_error_rate,
        latency_ewma_ms: entry.health.latency_ewma_ms,
        last_error_kind: entry.health.last_error_kind.clone(),
        last_error_reason: entry.health.last_error_reason.clone(),
        last_error_at_ms: entry.health.last_error_at_ms,
        in_probation: entry
            .health
            .probation_until_ms
            .is_some_and(|until_ms| until_ms > now_ms),
        degrade_score: {
            let half_life_ms = (config.credential_degrade_half_life_secs.max(1) as f64) * 1000.0;
            super::degrade::effective_score(&entry.degrade_scores, None, now_ms, half_life_ms)
        },
        degraded: {
            let half_life_ms = (config.credential_degrade_half_life_secs.max(1) as f64) * 1000.0;
            let resume_score = (config.credential_degrade_suspend_score
                * config.credential_degrade_resume_ratio.clamp(0.0, 1.0))
            .max(0.0);
            config.credential_degrade_enabled
                && resume_score > 0.0
                && super::degrade::is_suspended(
                    &entry.degrade_scores,
                    None,
                    now_ms,
                    half_life_ms,
                    resume_score,
                )
        },
        probation_remaining_secs: entry
            .health
            .probation_until_ms
            .filter(|until_ms| *until_ms > now_ms)
            .map(|until_ms| ((until_ms - now_ms) as u64).div_ceil(1000))
            .unwrap_or(0),
        scheduler_selection_count: entry.total_selection_count,
        recent_scheduler_selection_count_10s: entry.health.recent_selection_count_10s,
        recent_scheduler_selection_count_60s: entry.health.recent_selection_count_60s,
        recent_scheduler_selection_count_5m: entry.health.recent_selection_count_5m,
        scheduler_selection_pressure: selection_pressure,
        scheduler_score: scheduler_score_with_config(
            entry,
            None,
            now_ms,
            selection_pressure,
            config,
        ),
    }
}

/// 账号画像快照：该账号此刻对外呈现的完整客户端画像（只读聚合，不落库）。
///
/// 回答"这个账号现在看起来是哪台机器"：版本串、machineId、端点、区域、代理与
/// 身份派生来源全部按请求组装的同一套 `effective_*` / 派生函数取值，因此快照里的
/// 每一项都与真实上游请求一致；`profileSelfConsistencyEnabled` 触发的覆盖回退也会
/// 如实体现在取值与 `rejectedOverrides` 里。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CredentialProfileSnapshot {
    pub credential_id: u64,
    pub generated_at: String,
    /// 最终生效的端点名（凭据显式端点优先，否则全局默认路线；VM 模式强制 CLI）。
    pub endpoint: String,
    /// 最终生效的上游协议标识（cli-legacy / cli-responses / ide-legacy / ide-responses）。
    pub protocol: String,
    /// 上游协议身份对应的 UA 模板摘要。
    pub ua_profile: String,
    /// 最终生效的 Kiro IDE 客户端版本串。
    pub kiro_version: String,
    /// `credential` = 凭据覆盖生效；`global` = 继承全局（含自洽校验回退）。
    pub kiro_version_source: String,
    /// 按协议解析出的 streaming SDK / 客户端版本。
    pub streaming_sdk_version: String,
    /// 最终生效的系统版本串（UA 的 `os/` 值）。
    pub system_version: String,
    pub system_version_source: String,
    /// 最终生效的 Node 版本串。
    pub node_version: String,
    pub node_version_source: String,
    /// 上游 UA 实际携带的 machineId。
    pub machine_id: String,
    /// machineId 的观测哈希（与列表页 identity 摘要同一算法）。
    pub machine_id_hash: String,
    /// machineId 的派生来源。
    pub machine_id_source: String,
    /// 身份派生规则版本。
    pub fingerprint_version: String,
    pub auth_region: String,
    pub api_region: String,
    /// 生效代理来源，取值与列表页 `effectiveProxySource` 一致。
    pub proxy_source: String,
    /// 生效代理 URL；直连/未绑定时为空。
    pub proxy_url: Option<String>,
    pub proxy_resource_id: Option<u64>,
    /// 画像自洽校验是否开启。
    pub self_consistency_enabled: bool,
    /// 开启后被回退到全局的凭据覆盖字段（如 `kiroVersion`）。
    pub rejected_overrides: Vec<String>,
}

/// 版本覆盖的来源标记：凭据覆盖生效为 `credential`，继承（含校验回退）为 `global`。
fn version_override_source(
    raw: Option<&str>,
    config: &Config,
    field: &str,
    check: fn(&str) -> Result<(), String>,
    rejected_overrides: &mut Vec<String>,
) -> String {
    let Some(raw) = raw.map(str::trim).filter(|value| !value.is_empty()) else {
        return "global".to_string();
    };
    if config.profile_self_consistency_enabled && check(raw).is_err() {
        rejected_overrides.push(field.to_string());
        return "global".to_string();
    }
    "credential".to_string()
}

pub(super) fn profile_snapshot_from_entry(
    entry: &CredentialEntry,
    config: &Config,
    resources: &HashMap<u64, ProxyResourceRuntime>,
    global_proxy: Option<&ProxyConfig>,
) -> CredentialProfileSnapshot {
    let credentials = &entry.credentials;
    let (effective_proxy_url, effective_proxy_source) =
        effective_proxy_display_with_resources(credentials, resources, global_proxy);
    let mut rejected_overrides = Vec::new();
    let kiro_version = credentials.effective_kiro_version(config);
    let kiro_version_source = version_override_source(
        credentials.kiro_version.as_deref(),
        config,
        "kiroVersion",
        check_kiro_version_override,
        &mut rejected_overrides,
    );
    let system_version = credentials.effective_system_version(config);
    let system_version_source = version_override_source(
        credentials.system_version.as_deref(),
        config,
        "systemVersion",
        check_system_version_override,
        &mut rejected_overrides,
    );
    let node_version_source = if credentials
        .node_version
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .is_none()
    {
        "global"
    } else {
        "credential"
    };
    let resolution = resolve_from_credentials(credentials, config);
    let machine_id_hash = hash_machine_id(&resolution.machine_id);
    let protocol = config.resolve_protocol_for_credentials(credentials);
    let streaming_sdk_version = match protocol {
        crate::kiro::endpoint::KiroProtocol::CliLegacy => "aws-sdk-rust/1.6.0".to_string(),
        crate::kiro::endpoint::KiroProtocol::CliResponses => "kiro-cli/3.14.0".to_string(),
        crate::kiro::endpoint::KiroProtocol::IdeLegacy
        | crate::kiro::endpoint::KiroProtocol::IdeResponses => {
            streaming_sdk_version_for_ide(&kiro_version).to_string()
        }
    };
    CredentialProfileSnapshot {
        credential_id: entry.id,
        generated_at: chrono::Utc::now().to_rfc3339(),
        endpoint: config.resolve_endpoint_for_credentials(credentials),
        protocol: protocol.label().to_string(),
        ua_profile: protocol.ua_profile().to_string(),
        kiro_version,
        kiro_version_source: kiro_version_source.to_string(),
        streaming_sdk_version,
        system_version,
        system_version_source: system_version_source.to_string(),
        node_version: credentials.effective_node_version(config),
        node_version_source: node_version_source.to_string(),
        machine_id: resolution.machine_id,
        machine_id_hash,
        machine_id_source: resolution.source.as_str().to_string(),
        fingerprint_version: MACHINE_ID_DERIVATION_VERSION.to_string(),
        auth_region: credentials.effective_auth_region(config).to_string(),
        api_region: credentials.effective_api_region(config).to_string(),
        proxy_source: effective_proxy_source,
        proxy_url: effective_proxy_url,
        proxy_resource_id: credentials.proxy_resource_id,
        self_consistency_enabled: config.profile_self_consistency_enabled,
        rejected_overrides,
    }
}

#[cfg(test)]
mod profile_snapshot_tests {
    use super::*;

    fn entry_with(credentials: KiroCredentials) -> CredentialEntry {
        CredentialEntry {
            id: credentials.id.unwrap_or(1),
            credentials,
            failure_count: 0,
            refresh_failure_count: 0,
            runtime_revision: 0,
            runtime_generation: 0,
            runtime_persistence_degraded: false,
            runtime_persistence_quarantined: false,
            removal_in_progress: false,
            disabled: false,
            disabled_reason: None,
            account_quota_block_until: None,
            success_count: 0,
            total_selection_count: 0,
            last_used_at: None,
            cooldown_until: None,
            refresh_block: None,
            cooldown_reason: None,
            model_cooldowns: HashMap::new(),
            rate_limit_available_at: None,
            in_flight_requests: 0,
            in_flight_leases: Vec::new(),
            warmup_remaining: 0,
            health: crate::storage::redis_cache::SchedulerHealthState::default(),
            model_health: HashMap::new(),
            selection_events: std::collections::VecDeque::new(),
            last_auto_heal_at: None,
            auto_heal_consecutive_rounds: 0,
            upstream_fault_streak: 0,
            upstream_fault_seq: 0,
            redis_full_until: None,
            last_upstream_fault_concentrated: false,
            degrade_scores: HashMap::new(),
        }
    }

    #[test]
    fn snapshot_aggregates_effective_profile_values() {
        let mut credentials = KiroCredentials {
            id: Some(42),
            refresh_token: Some("refresh-secret".to_string()),
            endpoint: Some("ide-responses".to_string()),
            api_region: Some("eu-central-1".to_string()),
            proxy_url: Some("http://proxy.example.invalid:8080".to_string()),
            ..Default::default()
        };
        crate::kiro::machine_id::ensure_identity_fields(&mut credentials, &Config::default());
        let entry = entry_with(credentials);
        let config = Config::default();

        let snapshot = profile_snapshot_from_entry(&entry, &config, &HashMap::new(), None);

        assert_eq!(snapshot.credential_id, 42);
        assert_eq!(snapshot.endpoint, "ide-responses");
        assert_eq!(snapshot.protocol, "ide-responses");
        assert_eq!(snapshot.ua_profile, "kiro-ide-1.6.8-responses");
        assert_eq!(snapshot.kiro_version, config.effective_kiro_version());
        assert_eq!(snapshot.kiro_version_source, "global");
        assert_eq!(
            snapshot.streaming_sdk_version,
            streaming_sdk_version_for_ide(&snapshot.kiro_version)
        );
        assert_eq!(snapshot.system_version, config.system_version);
        assert_eq!(snapshot.system_version_source, "global");
        assert_eq!(snapshot.node_version_source, "global");
        assert_eq!(snapshot.machine_id_source, "derived_refresh_token");
        assert_eq!(snapshot.machine_id.len(), 64);
        assert_eq!(
            snapshot.machine_id_hash,
            hash_machine_id(&snapshot.machine_id)
        );
        assert_eq!(snapshot.fingerprint_version, "account-v2");
        assert_eq!(snapshot.auth_region, config.effective_auth_region());
        assert_eq!(snapshot.api_region, "eu-central-1");
        assert_eq!(snapshot.proxy_source, "credential");
        assert_eq!(
            snapshot.proxy_url.as_deref(),
            Some("http://proxy.example.invalid:8080")
        );
        assert!(!snapshot.self_consistency_enabled);
        assert!(snapshot.rejected_overrides.is_empty());
    }

    #[test]
    fn snapshot_reports_protocol_identity_and_vm_override() {
        let config = Config::default();
        let mut credentials = KiroCredentials {
            id: Some(43),
            refresh_token: Some("refresh-secret".to_string()),
            auth_method: Some("social".to_string()),
            endpoint: Some("ide-responses".to_string()),
            vm_enabled: Some(false),
            ..Default::default()
        };
        crate::kiro::machine_id::ensure_identity_fields(&mut credentials, &Config::default());
        let snapshot =
            profile_snapshot_from_entry(&entry_with(credentials), &config, &HashMap::new(), None);
        assert_eq!(snapshot.endpoint, "ide-responses");
        assert_eq!(snapshot.protocol, "ide-responses");
        assert_eq!(snapshot.ua_profile, "kiro-ide-1.6.8-responses");

        let mut vm_config = Config::default();
        vm_config.slots.enabled = true;
        vm_config.default_endpoint = "ide".to_string();
        vm_config.ide_protocol_version = "responses".to_string();
        let mut vm_credentials = KiroCredentials {
            id: Some(44),
            refresh_token: Some("refresh-secret".to_string()),
            auth_method: Some("social".to_string()),
            endpoint: Some("ide-responses".to_string()),
            vm_enabled: Some(true),
            ..Default::default()
        };
        crate::kiro::machine_id::ensure_identity_fields(&mut vm_credentials, &vm_config);
        let vm_snapshot = profile_snapshot_from_entry(
            &entry_with(vm_credentials),
            &vm_config,
            &HashMap::new(),
            None,
        );
        assert_eq!(vm_snapshot.endpoint, "cli-responses");
        assert_eq!(vm_snapshot.protocol, "cli-responses");
        assert_eq!(vm_snapshot.ua_profile, "kiro-cli-3.14.0-responses");
        assert_eq!(vm_snapshot.streaming_sdk_version, "kiro-cli/3.14.0");
    }

    #[test]
    fn snapshot_marks_overrides_and_self_consistency_fallback() {
        let mut config = Config::default();
        config.profile_self_consistency_enabled = true;
        config.pin_kiro_version_for_request("1.4.121".to_string());

        // 开关开启：未核实配对的 kiroVersion 覆盖被回退并留痕，合法 systemVersion 覆盖保留。
        let credentials = KiroCredentials {
            id: Some(7),
            kiro_version: Some("2.0.555".to_string()),
            system_version: Some("win32#10.0.26100".to_string()),
            node_version: Some("20.18.1".to_string()),
            ..Default::default()
        };
        let entry = entry_with(credentials);
        let snapshot = profile_snapshot_from_entry(&entry, &config, &HashMap::new(), None);
        assert_eq!(snapshot.kiro_version, "1.4.121");
        assert_eq!(snapshot.kiro_version_source, "global");
        assert_eq!(snapshot.system_version, "win32#10.0.26100");
        assert_eq!(snapshot.system_version_source, "credential");
        assert_eq!(snapshot.node_version, "20.18.1");
        assert_eq!(snapshot.node_version_source, "credential");
        assert_eq!(snapshot.rejected_overrides, vec!["kiroVersion".to_string()]);
        assert!(snapshot.self_consistency_enabled);

        // 开关关闭：同一份覆盖全部按凭据级生效，无回退留痕。
        let mut config_off = config.clone();
        config_off.profile_self_consistency_enabled = false;
        let snapshot_off = profile_snapshot_from_entry(&entry, &config_off, &HashMap::new(), None);
        assert_eq!(snapshot_off.kiro_version, "2.0.555");
        assert_eq!(snapshot_off.kiro_version_source, "credential");
        assert_eq!(snapshot_off.system_version_source, "credential");
        assert!(snapshot_off.rejected_overrides.is_empty());
        assert!(!snapshot_off.self_consistency_enabled);
    }

    #[test]
    fn snapshot_reports_resource_proxy_and_global_fallbacks() {
        let credentials = KiroCredentials {
            id: Some(9),
            proxy_resource_id: Some(3),
            ..Default::default()
        };
        let entry = entry_with(credentials);
        let mut resources = HashMap::new();
        resources.insert(
            3u64,
            ProxyResourceRuntime {
                id: 3,
                name: "home-line".to_string(),
                proxy_url: "socks5://10.0.0.8:1080".to_string(),
                proxy_username: None,
                proxy_password: None,
                enabled: true,
            },
        );
        let config = Config::default();
        let snapshot = profile_snapshot_from_entry(&entry, &config, &resources, None);
        assert_eq!(snapshot.proxy_source, "resource");
        assert_eq!(
            snapshot.proxy_url.as_deref(),
            Some("socks5://10.0.0.8:1080")
        );
        assert_eq!(snapshot.proxy_resource_id, Some(3));

        // 未绑定代理资源时回退全局代理；都没有则 none。
        let bare = entry_with(KiroCredentials {
            id: Some(10),
            ..Default::default()
        });
        let global = ProxyConfig::new("http://global.example.invalid:3128");
        let with_global =
            profile_snapshot_from_entry(&bare, &config, &HashMap::new(), Some(&global));
        assert_eq!(with_global.proxy_source, "global");
        let without_global = profile_snapshot_from_entry(&bare, &config, &HashMap::new(), None);
        assert_eq!(without_global.proxy_source, "none");
        assert_eq!(without_global.proxy_url, None);
    }
}
