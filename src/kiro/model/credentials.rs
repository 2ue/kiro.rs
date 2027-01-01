//! Kiro 凭证数据模型

use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fmt;

use base64::{
    Engine as _,
    engine::general_purpose::{URL_SAFE, URL_SAFE_NO_PAD},
};

use crate::http_client::ProxyConfig;
use crate::model::config::{
    Config, ExternalPoolRouteMode, SubscriptionModelLists, route_policy_allows,
};
use crate::model::model_support::{model_is_supported_by_list, normalize_supported_models};

/// Kiro API Key/headless 凭据默认应走 CLI runtime 协议。
///
/// `Config.defaultEndpoint` 默认为 `ide`，OAuth/IDE 登录账号继续使用该默认值；
/// 但 `ksk_...` API Key 是 Kiro CLI/headless 认证形态，默认走 `cli` 可以避免
/// 误带 IDE/profile 语义。
pub const KIRO_API_KEY_DEFAULT_ENDPOINT: &str = "cli-responses";
pub const MAX_CREDENTIAL_TAGS: usize = 32;
pub(crate) const API_PAYMENT_REQUIRED: &str = "api_payment_required";
pub(crate) const NO_CLAUDE_MODELS: &str = "NoClaudeModels";
pub const MAX_CREDENTIAL_TAG_LENGTH: usize = 64;
pub const MAX_CREDENTIAL_TAGS_TOTAL_CHARS: usize = 1024;

/// Kiro OAuth 凭证
#[derive(Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct KiroCredentials {
    /// 凭据唯一标识符（自增 ID）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<u64>,

    /// 凭据创建时间（由 PgSQL credentials.created_at 提供，仅用于运行时展示）
    #[serde(skip)]
    pub created_at: Option<String>,

    /// 凭据更新时间（由 PgSQL credentials.updated_at 提供，仅用于运行时展示）
    #[serde(skip)]
    pub updated_at: Option<String>,

    /// PgSQL credentials.revision，仅用于持久化层乐观并发控制。
    #[serde(skip)]
    pub storage_revision: u64,

    /// 访问令牌
    #[serde(skip_serializing_if = "Option::is_none", alias = "access_token")]
    pub access_token: Option<String>,

    /// 刷新令牌
    #[serde(skip_serializing_if = "Option::is_none", alias = "refresh_token")]
    pub refresh_token: Option<String>,

    /// Profile ARN
    #[serde(skip_serializing_if = "Option::is_none", alias = "profile_arn")]
    pub profile_arn: Option<String>,

    /// 过期时间 (RFC3339 格式)
    #[serde(
        skip_serializing_if = "Option::is_none",
        alias = "expires_at",
        alias = "expired"
    )]
    pub expires_at: Option<String>,

    /// 认证方式 (social / idc / external_idp / api_key)
    #[serde(skip_serializing_if = "Option::is_none", alias = "auth_method")]
    pub auth_method: Option<String>,

    /// 上游身份提供方（BuilderId / Enterprise / ExternalIdp / Github / Google 等）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,

    /// OIDC Client ID (IdC 认证需要)
    #[serde(skip_serializing_if = "Option::is_none", alias = "client_id")]
    pub client_id: Option<String>,

    /// OIDC Client Secret (IdC 认证需要)
    #[serde(skip_serializing_if = "Option::is_none", alias = "client_secret")]
    pub client_secret: Option<String>,

    /// 外部 IdP OAuth token endpoint（external_idp 认证需要）
    #[serde(skip_serializing_if = "Option::is_none", alias = "token_endpoint")]
    pub token_endpoint: Option<String>,

    /// 外部 IdP issuer URL（可选，主要用于导入留痕和排查）
    #[serde(skip_serializing_if = "Option::is_none", alias = "issuer_url")]
    pub issuer_url: Option<String>,

    /// 外部 IdP OAuth scopes（可选；存在时刷新时原样带给 token endpoint）
    #[serde(skip_serializing_if = "Option::is_none", alias = "scope")]
    pub scopes: Option<String>,

    /// 凭据优先级（数字越小优先级越高，默认为 0）
    #[serde(default)]
    #[serde(skip_serializing_if = "is_zero")]
    pub priority: u32,

    /// Fast 值（0 表示未开启，数字越大越优先，与 `priority` 方向相反）。
    ///
    /// 开启后，满足调度安全规则的请求先集中到 Fast 值最高的账号，并发打满后才溢出到
    /// 下一档，最后才是未开启的账号；同一档内仍按负载均衡模式和 `priority` 选择。
    #[serde(default)]
    #[serde(skip_serializing_if = "is_zero")]
    pub fast: u32,

    /// 路由调度规则，语义与外部池 `routeMode` 相同：`allow_all`（默认）、`allow_list`
    /// 只承接命中 `routeRules` 的入口、`deny_list` 不承接命中的入口。路由不允许的账号在本次
    /// 请求的候选集里直接排除，先于 Fast 和优先级生效。
    #[serde(default, skip_serializing_if = "is_allow_all_route_mode")]
    pub route_mode: ExternalPoolRouteMode,

    /// 路由规则（路径前缀，`*` 表示全部），由 `normalize_route_rules` 规范化。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub route_rules: Vec<String>,

    /// 凭据级最大并发请求数覆盖。
    ///
    /// `None` 表示继承全局 `credentialMaxConcurrentRequests`；
    /// `Some(0)` 表示该凭据不限制并发；
    /// `Some(n)` 表示该凭据最多同时处理 n 个请求。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_concurrent_requests: Option<u32>,

    /// 凭据级每分钟请求数覆盖。
    ///
    /// `None` 表示继承全局 `credentialRpm`；
    /// `Some(0)` 表示该凭据不做本地 RPM 限制；
    /// `Some(n)` 表示该凭据每分钟最多调度 n 次。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rpm: Option<u32>,

    /// 429 临时风控是否自动禁用账号。
    ///
    /// `None`/`Some(true)` 表示保持默认行为：429 suspicious activity/temporary limits
    /// 风控响应会禁用账号；`Some(false)` 表示仅进入 429 冷却，不自动禁用。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_limit_auto_disable_enabled: Option<bool>,

    /// 凭据级 Region 配置（用于 OIDC token 刷新）
    /// 未配置时回退到 config.json 的全局 region
    #[serde(skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,

    /// 凭据级 Auth Region（用于 Token 刷新）
    #[serde(skip_serializing_if = "Option::is_none", alias = "auth_region")]
    pub auth_region: Option<String>,

    /// 凭据级 API Region（用于 API 请求）
    #[serde(skip_serializing_if = "Option::is_none", alias = "api_region")]
    pub api_region: Option<String>,

    /// 凭据级 Machine ID 配置（可选）
    /// 未配置时回退到 config.json 的 machineId；都未配置时由 refreshToken 派生
    #[serde(skip_serializing_if = "Option::is_none", alias = "machine_id")]
    pub machine_id: Option<String>,

    /// machineId 的派生来源。用于证明账号身份不是全局配置覆盖。
    #[serde(skip_serializing_if = "Option::is_none", alias = "machine_id_source")]
    pub machine_id_source: Option<String>,

    /// 凭据级 Kiro IDE 客户端版本（可选）。
    ///
    /// `None`/空白表示继承全局配置（含自动同步与请求快照）；配置后该账号的
    /// User-Agent、x-amz-user-agent 与系统串统一使用这个版本，构成独立自洽的
    /// 客户端画像。
    #[serde(skip_serializing_if = "Option::is_none", alias = "kiro_version")]
    pub kiro_version: Option<String>,

    /// 凭据级系统版本串（可选，对应全局 `systemVersion`）。
    ///
    /// `None` 表示继承全局默认（按 OS 取默认值）。
    #[serde(skip_serializing_if = "Option::is_none", alias = "system_version")]
    pub system_version: Option<String>,

    /// 凭据级 Node 版本（可选，对应全局 `nodeVersion`）。
    ///
    /// `None` 表示继承全局默认。
    #[serde(skip_serializing_if = "Option::is_none", alias = "node_version")]
    pub node_version: Option<String>,

    /// 账号身份派生规则版本。
    #[serde(skip_serializing_if = "Option::is_none", alias = "fingerprint_version")]
    pub fingerprint_version: Option<String>,

    /// 用户邮箱（从 Anthropic API 获取）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,

    /// 订阅等级（KIRO PRO+ / KIRO FREE 等）
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(default)]
    pub subscription_title: Option<String>,

    /// 凭据支持的模型列表。空列表表示不限制模型调度。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub supported_models: Vec<String>,
    /// forced 路由中该账号的底层目标；未设置时继承全局映射。
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        alias = "forced_target_model"
    )]
    pub forced_target_model: Option<String>,
    /// 成功完成全部分页的上游目录；Some([]) 表示确认无模型，不等于未知。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified_model_catalog: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified_model_catalog_expires_at_ms: Option<i64>,
    #[serde(default)]
    pub model_filter_mode: crate::model::model_support::ModelFilterMode,

    /// 凭据级代理 URL（可选）
    /// 支持 http/https/socks5 协议
    /// 特殊值 "direct" 表示显式不使用代理（即使全局配置了代理）
    /// 未配置时回退到全局代理配置
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proxy_url: Option<String>,

    /// 凭据级代理认证用户名（可选）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proxy_username: Option<String>,

    /// 凭据级代理认证密码（可选）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proxy_password: Option<String>,

    /// 绑定的代理/家宽资源 ID（可选）
    ///
    /// 直接配置 proxyUrl 时优先使用凭据级代理；未配置 proxyUrl 时才使用该资源。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proxy_resource_id: Option<u64>,

    /// 凭据是否被禁用（默认为 false）
    #[serde(default)]
    pub disabled: bool,

    /// Kiro API Key（headless 模式）
    /// 格式: ksk_xxxxxxxx
    /// 设置后直接作为 Bearer Token 使用，无需 refreshToken
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kiro_api_key: Option<String>,

    /// 端点名称（可选）
    ///
    /// 决定该凭据走哪套 Kiro API。未配置时回退到 `config.defaultEndpoint`（默认 "ide"）。
    /// 端点名必须在启动时注册的端点 registry 中存在。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,

    /// 账号标签。标签是账号属性，不建立独立标签实体或表。
    #[serde(default, skip_serializing_if = "Vec::is_empty", alias = "labels")]
    pub tags: Vec<String>,

    /// 是否启用 VM 槽位（vmEnabled）。None 表示沿用旧行为（视为启用）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vm_enabled: Option<bool>,
}

impl fmt::Debug for KiroCredentials {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("KiroCredentials")
            .field("id", &self.id)
            .field("created_at_present", &self.created_at.is_some())
            .field("updated_at_present", &self.updated_at.is_some())
            .field("storage_revision", &self.storage_revision)
            .field("access_token_present", &self.access_token.is_some())
            .field("refresh_token_present", &self.refresh_token.is_some())
            .field("profile_arn_present", &self.profile_arn.is_some())
            .field("expires_at_present", &self.expires_at.is_some())
            .field("auth_method_present", &self.auth_method.is_some())
            .field("provider_present", &self.provider.is_some())
            .field("client_id_present", &self.client_id.is_some())
            .field("client_secret_present", &self.client_secret.is_some())
            .field("token_endpoint_present", &self.token_endpoint.is_some())
            .field("issuer_url_present", &self.issuer_url.is_some())
            .field("scopes_present", &self.scopes.is_some())
            .field("priority", &self.priority)
            .field("fast", &self.fast)
            .field("route_mode", &self.route_mode)
            .field("route_rules", &self.route_rules)
            .field("max_concurrent_requests", &self.max_concurrent_requests)
            .field("rpm", &self.rpm)
            .field(
                "rate_limit_auto_disable_enabled",
                &self.rate_limit_auto_disable_enabled,
            )
            .field("region_present", &self.region.is_some())
            .field("auth_region_present", &self.auth_region.is_some())
            .field("api_region_present", &self.api_region.is_some())
            .field("machine_id_present", &self.machine_id.is_some())
            .field("machine_id_source", &self.machine_id_source)
            .field("fingerprint_version", &self.fingerprint_version)
            .field("kiro_version_present", &self.kiro_version.is_some())
            .field("system_version_present", &self.system_version.is_some())
            .field("node_version_present", &self.node_version.is_some())
            .field("email_present", &self.email.is_some())
            .field(
                "subscription_title_present",
                &self.subscription_title.is_some(),
            )
            .field("supported_model_count", &self.supported_models.len())
            .field("proxy_url_present", &self.proxy_url.is_some())
            .field("proxy_username_present", &self.proxy_username.is_some())
            .field("proxy_password_present", &self.proxy_password.is_some())
            .field("proxy_resource_id", &self.proxy_resource_id)
            .field("disabled", &self.disabled)
            .field("kiro_api_key_present", &self.kiro_api_key.is_some())
            .field("endpoint_present", &self.endpoint.is_some())
            .field("tag_count", &self.tags.len())
            .finish()
    }
}

/// 判断是否为零（用于跳过序列化）
fn is_zero(value: &u32) -> bool {
    *value == 0
}

fn is_allow_all_route_mode(mode: &ExternalPoolRouteMode) -> bool {
    *mode == ExternalPoolRouteMode::AllowAll
}

fn compact_protocol_value(value: &str) -> String {
    value
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .flat_map(|ch| ch.to_lowercase())
        .collect()
}

fn normalized_optional(value: Option<String>) -> Option<String> {
    value
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

/// 解析 Kiro API Key 便捷格式：`ksk_xxx|region`。
///
/// 返回 `(api_key, region)`。没有 `|region` 时只返回 key。
/// 该函数不打印、不记录原始 key，调用方负责继续按敏感字段处理。
pub fn split_kiro_api_key_and_region(raw: &str) -> Option<(String, Option<String>)> {
    validate_kiro_api_key_pipe_format(raw).ok()?;
    let trimmed = raw.trim();

    let Some((key, region)) = trimmed.split_once('|') else {
        return Some((trimmed.to_string(), None));
    };

    let key = key.trim();
    let region = region.trim();
    Some((
        key.to_string(),
        (!region.is_empty()).then(|| region.to_string()),
    ))
}

/// Validate only the `key|region` convenience envelope.
///
/// The API key itself is intentionally not restricted to a fixed prefix so future Kiro key
/// formats remain compatible. A supplied region becomes part of an HTTP Host label, so it must
/// not contain whitespace, controls, separators, or other host-unsafe characters.
pub(crate) fn validate_kiro_api_key_pipe_format(raw: &str) -> Result<(), &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("key is empty");
    }

    let mut parts = trimmed.split('|');
    let key = parts.next().unwrap_or_default().trim();
    let region = parts.next();
    if parts.next().is_some() {
        return Err("multiple pipe separators are not allowed");
    }
    if key.is_empty() {
        return Err("key before pipe is empty");
    }

    let Some(region) = region else {
        return Ok(());
    };
    validate_kiro_region_host_label(region)
}

pub(crate) fn validate_kiro_region_host_label(region: &str) -> Result<(), &'static str> {
    if region.is_empty() {
        return Ok(());
    }
    if region != region.trim() || region.len() > 63 {
        return Err("region is not a safe host label");
    }
    if region.starts_with('-')
        || region.ends_with('-')
        || !region
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-')
    {
        return Err("region is not a safe host label");
    }
    Ok(())
}

/// Authentication protocol named by an explicit `authMethod` value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DeclaredAuthKind {
    ApiKey,
    Idc,
    ExternalIdp,
    Social,
}

impl DeclaredAuthKind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::ApiKey => "api_key",
            Self::Idc => "idc",
            Self::ExternalIdp => "external_idp",
            Self::Social => "social",
        }
    }
}

fn auth_kind_of(value: &str) -> Option<DeclaredAuthKind> {
    match compact_protocol_value(value).as_str() {
        "apikey" => Some(DeclaredAuthKind::ApiKey),
        "builderid" | "iam" | "idc" => Some(DeclaredAuthKind::Idc),
        "externalidp" | "enterprise" | "iamsso" | "awsidc" | "internal" => {
            Some(DeclaredAuthKind::ExternalIdp)
        }
        "social" => Some(DeclaredAuthKind::Social),
        _ => None,
    }
}

/// Provider values that name an external identity provider. Only consulted when the
/// credential has no recognised `authMethod`.
pub(crate) fn is_external_idp_provider(value: &str) -> bool {
    matches!(
        compact_protocol_value(value).as_str(),
        "enterprise" | "externalidp" | "iamsso" | "awsidc" | "internal"
    )
}

fn trimmed_non_empty(value: &Option<String>) -> Option<&str> {
    value
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

fn microsoft_token_endpoint_from_issuer(issuer: &str) -> Option<String> {
    let parsed = url::Url::parse(issuer.trim()).ok()?;
    if parsed.scheme() != "https" {
        return None;
    }

    let host = parsed.host_str()?.to_ascii_lowercase();
    if host != "login.microsoftonline.com" {
        return None;
    }

    let mut segments = parsed.path_segments()?;
    let tenant = segments.find(|segment| !segment.is_empty())?;
    if tenant.eq_ignore_ascii_case("oauth2") {
        return None;
    }

    Some(format!(
        "https://login.microsoftonline.com/{tenant}/oauth2/v2.0/token"
    ))
}

fn jwt_issuer(token: &str) -> Option<String> {
    let payload = token.split('.').nth(1)?;
    let decoded = URL_SAFE_NO_PAD
        .decode(payload)
        .or_else(|_| URL_SAFE.decode(payload))
        .ok()?;
    let value = serde_json::from_slice::<serde_json::Value>(&decoded).ok()?;
    value
        .get("iss")
        .and_then(|issuer| issuer.as_str())
        .map(str::to_string)
}

fn looks_like_microsoft_refresh_token(refresh_token: &str) -> bool {
    let trimmed = refresh_token.trim();
    trimmed.starts_with("1.") || trimmed.starts_with("0.")
}

fn default_external_idp_scopes(client_id: &str) -> String {
    format!(
        "api://{client_id}/codewhisperer:conversations api://{client_id}/codewhisperer:completions offline_access"
    )
}

pub(crate) fn profile_arn_region(profile_arn: &str) -> Option<&str> {
    let parts: Vec<&str> = profile_arn.trim().splitn(6, ':').collect();
    if parts.len() < 6 || parts[0] != "arn" || parts[2] != "codewhisperer" {
        return None;
    }
    let region = parts[3].trim();
    (!region.is_empty()).then_some(region)
}

impl KiroCredentials {
    /// 特殊值：显式不使用代理
    pub const PROXY_DIRECT: &'static str = "direct";

    /// 账号的路由规则是否允许 `endpoint` 调度到这个账号。
    pub fn allows_route(&self, endpoint: &str) -> bool {
        route_policy_allows(self.route_mode, &self.route_rules, endpoint)
    }

    /// 比较会影响认证、调度、代理解析和后台展示的持久化字段。
    pub fn same_dispatch_config(&self, other: &Self) -> bool {
        self.id == other.id
            && self.access_token == other.access_token
            && self.refresh_token == other.refresh_token
            && self.profile_arn == other.profile_arn
            && self.expires_at == other.expires_at
            && self.auth_method == other.auth_method
            && self.provider == other.provider
            && self.client_id == other.client_id
            && self.client_secret == other.client_secret
            && self.token_endpoint == other.token_endpoint
            && self.issuer_url == other.issuer_url
            && self.scopes == other.scopes
            && self.priority == other.priority
            && self.fast == other.fast
            && self.route_mode == other.route_mode
            && self.route_rules == other.route_rules
            && self.max_concurrent_requests == other.max_concurrent_requests
            && self.rpm == other.rpm
            && self.rate_limit_auto_disable_enabled == other.rate_limit_auto_disable_enabled
            && self.region == other.region
            && self.auth_region == other.auth_region
            && self.api_region == other.api_region
            && self.machine_id == other.machine_id
            && self.machine_id_source == other.machine_id_source
            && self.fingerprint_version == other.fingerprint_version
            && self.kiro_version == other.kiro_version
            && self.system_version == other.system_version
            && self.node_version == other.node_version
            && self.email == other.email
            && self.subscription_title == other.subscription_title
            && self.supported_models == other.supported_models
            && self.verified_model_catalog == other.verified_model_catalog
            && self.verified_model_catalog_expires_at_ms
                == other.verified_model_catalog_expires_at_ms
            && self.model_filter_mode == other.model_filter_mode
            && self.forced_target_model == other.forced_target_model
            && self.proxy_url == other.proxy_url
            && self.proxy_username == other.proxy_username
            && self.proxy_password == other.proxy_password
            && self.proxy_resource_id == other.proxy_resource_id
            && self.disabled == other.disabled
            && self.kiro_api_key == other.kiro_api_key
            && self.endpoint == other.endpoint
            && self.vm_enabled == other.vm_enabled
    }

    /// 是否启用 VM 槽位；旧凭据未写入该字段时保持启用，兼容既有行为。
    pub fn is_vm_enabled(&self) -> bool {
        self.vm_enabled.unwrap_or(true)
    }

    /// 规范化账号标签并校验持久化边界。
    ///
    /// 标签不是独立实体：保留首次出现顺序、按精确字符串去重，空白标签丢弃。
    pub fn normalize_tags(&mut self) -> Result<(), String> {
        normalize_credential_tags(&mut self.tags)
    }

    /// 429 临时风控是否自动禁用账号。未配置时默认启用，保持旧行为。
    pub fn rate_limit_auto_disable_enabled(&self) -> bool {
        self.rate_limit_auto_disable_enabled.unwrap_or(true)
    }

    /// 获取有效的 Auth Region（用于 Token 刷新）
    /// 优先级：凭据.auth_region > 凭据.region > config.auth_region > config.region
    pub fn effective_auth_region<'a>(&'a self, config: &'a Config) -> &'a str {
        self.auth_region
            .as_deref()
            .or(self.region.as_deref())
            .unwrap_or(config.effective_auth_region())
    }

    /// 获取有效的 API Region（用于 API 请求）
    /// 优先级：凭据.api_region > profileArn region > config.api_region > config.region
    pub fn effective_api_region<'a>(&'a self, config: &'a Config) -> &'a str {
        self.api_region
            .as_deref()
            .or_else(|| self.profile_arn.as_deref().and_then(profile_arn_region))
            .unwrap_or(config.effective_api_region())
    }

    /// 获取有效的 Kiro IDE 客户端版本（凭据覆盖 > 全局）。
    ///
    /// 凭据配置了 `kiro_version`（非空）时使用凭据值，构成独立客户端画像；
    /// 否则继承全局（含自动同步发现的候选版本与请求级快照）。
    /// 打开 `profileSelfConsistencyEnabled` 后，未通过自洽校验的凭据覆盖回退全局值并留痕。
    pub fn effective_kiro_version(&self, config: &Config) -> String {
        match normalized_optional(self.kiro_version.clone()) {
            Some(override_version) => {
                if config.profile_self_consistency_enabled
                    && let Err(reason) =
                        crate::kiro::profile_consistency::check_kiro_version_override(
                            &override_version,
                        )
                {
                    crate::kiro::profile_consistency::report_rejected_override(
                        self.id,
                        "kiroVersion",
                        &override_version,
                        &reason,
                    );
                    config.effective_kiro_version()
                } else {
                    override_version
                }
            }
            None => config.effective_kiro_version(),
        }
    }

    /// 获取有效的系统版本串（凭据覆盖 > 全局按 OS 默认）。
    ///
    /// 打开 `profileSelfConsistencyEnabled` 后，未通过 `<OS>#<OS 版本>` 形态校验的
    /// 凭据覆盖回退全局值并留痕。
    pub fn effective_system_version(&self, config: &Config) -> String {
        match normalized_optional(self.system_version.clone()) {
            Some(override_version) => {
                if config.profile_self_consistency_enabled
                    && let Err(reason) =
                        crate::kiro::profile_consistency::check_system_version_override(
                            &override_version,
                        )
                {
                    crate::kiro::profile_consistency::report_rejected_override(
                        self.id,
                        "systemVersion",
                        &override_version,
                        &reason,
                    );
                    config.system_version.clone()
                } else {
                    override_version
                }
            }
            None => config.system_version.clone(),
        }
    }

    /// 获取有效的 Node 版本（凭据覆盖 > 全局默认）。
    pub fn effective_node_version(&self, config: &Config) -> String {
        normalized_optional(self.node_version.clone())
            .unwrap_or_else(|| config.node_version.clone())
    }

    /// 凭据级客户端画像是否"字段齐全"（三项版本覆盖全部显式配置且非空）。
    ///
    /// P1-1 画像自洽校验落地前的替代判据：继承全局默认的账号不构成独立画像，
    /// 不参与依赖画像独立性的实验行为（如同账号端点轮换）。校验实现后应
    /// 替换为校验结果。
    pub fn explicit_client_profile_complete(&self) -> bool {
        normalized_optional(self.kiro_version.clone()).is_some()
            && normalized_optional(self.system_version.clone()).is_some()
            && normalized_optional(self.node_version.clone()).is_some()
    }

    /// 是否走这个账号自己的线路（凭据级代理或绑定的代理资源）。这类账号的网络/传输故障
    /// 可能出在它自己的代理上，属于账号线路问题；走全局代理或直连时与具体账号无关。
    pub fn uses_dedicated_proxy(&self) -> bool {
        match self.proxy_url.as_deref() {
            Some(url) => !url.eq_ignore_ascii_case(Self::PROXY_DIRECT),
            None => self.proxy_resource_id.is_some(),
        }
    }

    /// 获取有效的代理配置
    /// 优先级：凭据代理 > 全局代理 > 无代理
    /// 特殊值 "direct" 表示显式不使用代理（即使全局配置了代理）
    pub fn effective_proxy(&self, global_proxy: Option<&ProxyConfig>) -> Option<ProxyConfig> {
        match self.proxy_url.as_deref() {
            // "direct" 是显式直连：返回 direct 配置而不是 None，避免 build_client
            // 把 None 当作"未配置代理"而跟随系统/环境代理。
            Some(url) if url.eq_ignore_ascii_case(Self::PROXY_DIRECT) => {
                Some(ProxyConfig::new(Self::PROXY_DIRECT))
            }
            Some(url) => {
                let mut proxy = ProxyConfig::new(url);
                if let (Some(username), Some(password)) =
                    (&self.proxy_username, &self.proxy_password)
                {
                    proxy = proxy.with_auth(username, password);
                }
                Some(proxy)
            }
            None => global_proxy.cloned(),
        }
    }

    pub fn canonicalize_auth_method(&mut self) {
        if self.auth_method.is_some()
            && let Some(kind) = self.effective_auth_kind()
        {
            self.auth_method = Some(kind.as_str().to_string());
        }
    }

    pub(crate) fn validate_api_key_import_fields(&self) -> Result<(), &'static str> {
        if !self.is_api_key_credential() {
            return Ok(());
        }
        if let Some(api_key) = self.kiro_api_key.as_deref() {
            validate_kiro_api_key_pipe_format(api_key)?;
        }
        for region in [
            self.region.as_deref(),
            self.auth_region.as_deref(),
            self.api_region.as_deref(),
        ]
        .into_iter()
        .flatten()
        {
            validate_kiro_region_host_label(region)?;
        }
        Ok(())
    }

    /// 规范化 Kiro API Key/headless 凭据。
    ///
    /// 支持把 `kiroApiKey: "ksk_xxx|eu-central-1"` 拆成真实 key 和区域；
    /// API Key 凭据默认走 `cli` endpoint；如果只给了 `region`，同步补齐
    /// `authRegion/apiRegion`，避免 API 请求仍回退到全局区域。
    pub fn normalize_api_key_defaults(&mut self) {
        self.canonicalize_auth_method();
        if !self.is_api_key_credential() {
            return;
        }

        let Some(raw_key) = self.kiro_api_key.clone() else {
            return;
        };
        if raw_key.trim().is_empty() {
            return;
        }

        match split_kiro_api_key_and_region(&raw_key) {
            Some((api_key, parsed_region)) => {
                self.kiro_api_key = Some(api_key);
                if let Some(region) = parsed_region {
                    if self.region.as_deref().is_none_or(str::is_empty) {
                        self.region = Some(region.clone());
                    }
                    if self.auth_region.as_deref().is_none_or(str::is_empty) {
                        self.auth_region = Some(region.clone());
                    }
                    if self.api_region.as_deref().is_none_or(str::is_empty) {
                        self.api_region = Some(region);
                    }
                }
            }
            None => self.kiro_api_key = None,
        }

        self.auth_method = Some("api_key".to_string());
        self.refresh_token = None;
        self.provider = None;
        self.client_id = None;
        self.client_secret = None;
        self.token_endpoint = None;
        self.issuer_url = None;
        self.scopes = None;
        self.access_token = None;
        self.expires_at = None;
        self.profile_arn = None;

        if self.auth_region.as_deref().is_none_or(str::is_empty) {
            self.auth_region = self.region.clone();
        }
        if self.api_region.as_deref().is_none_or(str::is_empty) {
            self.api_region = self.region.clone();
        }
        if self.endpoint.as_deref().is_none_or(str::is_empty) {
            self.endpoint = Some(KIRO_API_KEY_DEFAULT_ENDPOINT.to_string());
        }

        self.kiro_api_key = normalized_optional(self.kiro_api_key.take());
        self.region = normalized_optional(self.region.take());
        self.auth_region = normalized_optional(self.auth_region.take());
        self.api_region = normalized_optional(self.api_region.take());
        self.endpoint = normalized_optional(self.endpoint.take());
    }

    /// 补齐 external_idp 账号的可推导字段。
    ///
    /// 企业 SSO 导出格式经常没有 AWS SSO device-flow 的 clientSecret。Microsoft
    /// Entra ID 这类 public-client refresh token 只需要 clientId、refreshToken
    /// 和 token endpoint；当导入 JSON 只带 issuerUrl 或 accessToken 时，可以安全
    /// 推导 token endpoint。缺 scopes 时按 Kiro 官方 CodeWhisperer scope 补齐。
    pub fn normalize_external_idp_defaults(&mut self) {
        self.canonicalize_auth_method();
        if !self.is_external_idp_refresh_credential() {
            return;
        }

        if self.token_endpoint.as_deref().is_none_or(str::is_empty) {
            if let Some(endpoint) =
                trimmed_non_empty(&self.issuer_url).and_then(microsoft_token_endpoint_from_issuer)
            {
                self.token_endpoint = Some(endpoint);
            } else if let Some(endpoint) = trimmed_non_empty(&self.access_token)
                .and_then(jwt_issuer)
                .as_deref()
                .and_then(microsoft_token_endpoint_from_issuer)
            {
                self.token_endpoint = Some(endpoint);
            } else if trimmed_non_empty(&self.refresh_token)
                .is_some_and(looks_like_microsoft_refresh_token)
            {
                self.token_endpoint =
                    Some("https://login.microsoftonline.com/common/oauth2/v2.0/token".to_string());
            }
        }

        if self.scopes.as_deref().is_none_or(str::is_empty) {
            if let Some(client_id) = trimmed_non_empty(&self.client_id) {
                self.scopes = Some(default_external_idp_scopes(client_id));
            }
        }
    }

    pub fn normalize_supported_models(&mut self) {
        self.forced_target_model = self
            .forced_target_model
            .take()
            .map(|value| crate::model::model_identity::canonical_model_id(&value))
            .filter(|value| !value.is_empty());
        self.supported_models =
            normalize_supported_models(std::mem::take(&mut self.supported_models));
    }

    fn verified_catalog_allows(&self, candidates: &[Option<&str>]) -> bool {
        let fresh = self
            .verified_model_catalog_expires_at_ms
            .is_some_and(|expires| expires > chrono::Utc::now().timestamp_millis());
        !fresh
            || self.verified_model_catalog.as_ref().is_none_or(|models| {
                !models.is_empty() && model_is_supported_by_list(models, candidates)
            })
    }

    pub fn supports_model(&self, candidates: &[Option<&str>]) -> bool {
        self.verified_catalog_allows(candidates)
            && self
                .model_filter_mode
                .allows(&self.supported_models, candidates)
    }

    /// Subscription tier of this account (`free`, `pro`, `power`, ...; `unknown` before the
    /// subscription has been fetched).
    pub fn subscription_tier(&self) -> &'static str {
        crate::model::model_support::subscription_tier_key(self.subscription_title.as_deref())
    }

    /// Whether this account may take `candidates`. Only model lists decide: the account's own
    /// list when it has one, otherwise its subscription tier's list; with neither, nothing is
    /// restricted. No tier is special-cased here.
    pub fn supports_model_with_tier_lists(
        &self,
        candidates: &[Option<&str>],
        tier_lists: &SubscriptionModelLists,
    ) -> bool {
        if !self.verified_catalog_allows(candidates) {
            return false;
        }
        if self.model_filter_mode == crate::model::model_support::ModelFilterMode::Denylist
            || !self.supported_models.is_empty()
        {
            return self.supports_model(candidates);
        }
        match self.tier_models(tier_lists) {
            Some(models) => model_is_supported_by_list(models, candidates),
            None => true,
        }
    }

    /// The tier list that applies to this account: only when the account has no list of its own.
    pub fn tier_models<'a>(&self, tier_lists: &'a SubscriptionModelLists) -> Option<&'a [String]> {
        if self.model_filter_mode == crate::model::model_support::ModelFilterMode::Denylist
            || !self.supported_models.is_empty()
        {
            return None;
        }
        tier_lists
            .get(self.subscription_tier())
            .map(|list| list.models.as_slice())
            .filter(|models| !models.is_empty())
    }

    /// 检查是否为 API Key 凭据
    ///
    /// API Key 凭据直接使用 kiro_api_key 作为 Bearer Token，无需 refreshToken
    pub fn is_api_key_credential(&self) -> bool {
        self.kiro_api_key.is_some() || self.declared_auth_kind() == Some(DeclaredAuthKind::ApiKey)
    }

    /// 显式 `authMethod` 声明的认证协议；值缺失或无法识别时为 `None`。
    pub(crate) fn declared_auth_kind(&self) -> Option<DeclaredAuthKind> {
        self.auth_method.as_deref().and_then(auth_kind_of)
    }

    /// Exporters may label AWS OIDC credentials as social or Enterprise. Correct
    /// only a complete AWS client tuple without external IdP configuration.
    pub(crate) fn effective_auth_kind(&self) -> Option<DeclaredAuthKind> {
        let declared = self.declared_auth_kind();
        if self.kiro_api_key.is_some() || declared == Some(DeclaredAuthKind::ApiKey) {
            return Some(DeclaredAuthKind::ApiKey);
        }
        let has_clients = trimmed_non_empty(&self.client_id).is_some()
            && trimmed_non_empty(&self.client_secret).is_some();
        let has_external_fields = trimmed_non_empty(&self.token_endpoint).is_some()
            || trimmed_non_empty(&self.issuer_url).is_some()
            || trimmed_non_empty(&self.scopes).is_some();
        let aws_provider = self.provider.as_deref().is_some_and(|provider| {
            matches!(
                compact_protocol_value(provider).as_str(),
                "builderid" | "enterprise" | "iamsso" | "awsidc" | "internal"
            )
        });
        if has_clients
            && aws_provider
            && !has_external_fields
            && declared == Some(DeclaredAuthKind::Social)
        {
            return Some(DeclaredAuthKind::Idc);
        }
        if declared.is_some() {
            return declared;
        }
        if has_external_fields
            || (!(has_clients && aws_provider)
                && self
                    .provider
                    .as_deref()
                    .is_some_and(is_external_idp_provider))
        {
            return Some(DeclaredAuthKind::ExternalIdp);
        }
        if has_clients {
            return Some(DeclaredAuthKind::Idc);
        }
        None
    }

    /// 检查是否应使用 AWS SSO OIDC refresh token 协议刷新。
    ///
    /// 使用与导入、持久化和协议头相同的有效认证类型。
    pub fn is_idc_refresh_credential(&self) -> bool {
        self.effective_auth_kind() == Some(DeclaredAuthKind::Idc)
    }

    /// 检查是否应使用外部 IdP 自带 token endpoint 刷新。
    ///
    /// 这类凭证来自企业 SSO，例如 Microsoft Entra ID，通常只有 public
    /// clientId、refreshToken、tokenEndpoint 和 scopes，不存在 AWS SSO
    /// OIDC device-flow 的 clientSecret。完整 AWS 凭证与旧标记冲突时纠正为 IdC。
    pub fn is_external_idp_refresh_credential(&self) -> bool {
        self.effective_auth_kind() == Some(DeclaredAuthKind::ExternalIdp)
    }
}

/// 规范化账号标签并校验持久化边界。
pub fn normalize_credential_tags(tags: &mut Vec<String>) -> Result<(), String> {
    let mut normalized = Vec::with_capacity(tags.len().min(MAX_CREDENTIAL_TAGS));
    let mut seen = HashSet::new();
    let mut total_chars = 0usize;
    let mut user_tags = 0;

    for raw in tags.drain(..) {
        let tag = raw.trim();
        if tag.is_empty() || !seen.insert(tag.to_string()) {
            continue;
        }
        let length = tag.chars().count();
        if length > MAX_CREDENTIAL_TAG_LENGTH {
            return Err(format!(
                "单个标签不能超过 {} 个字符",
                MAX_CREDENTIAL_TAG_LENGTH
            ));
        }
        // Reserve room for both system markers even on a fully tagged account.
        // Dropping an operator tag here would also lose it on the next reload.
        if !matches!(tag, NO_CLAUDE_MODELS | API_PAYMENT_REQUIRED) {
            user_tags += 1;
            total_chars = total_chars.saturating_add(length);
        }
        if user_tags > MAX_CREDENTIAL_TAGS {
            return Err(format!("单个账号最多保存 {} 个标签", MAX_CREDENTIAL_TAGS));
        }
        if total_chars > MAX_CREDENTIAL_TAGS_TOTAL_CHARS {
            return Err(format!(
                "账号标签总字符数不能超过 {}",
                MAX_CREDENTIAL_TAGS_TOTAL_CHARS
            ));
        }
        normalized.push(tag.to_string());
    }

    *tags = normalized;
    Ok(())
}

#[cfg(test)]
impl KiroCredentials {
    fn from_json(json_string: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(json_string)
    }

    fn to_pretty_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::config::Config;

    #[test]
    fn payment_required_markers_do_not_displace_or_duplicate_existing_tags() {
        let mut tags: Vec<_> = (0..MAX_CREDENTIAL_TAGS)
            .map(|i| format!("{i:032}"))
            .collect();
        let existing = tags.clone();
        for _ in 0..2 {
            tags.extend([NO_CLAUDE_MODELS.to_owned(), API_PAYMENT_REQUIRED.to_owned()]);
            normalize_credential_tags(&mut tags).unwrap();
        }
        assert_eq!(&tags[..MAX_CREDENTIAL_TAGS], &existing);
        assert_eq!(
            &tags[MAX_CREDENTIAL_TAGS..],
            ["NoClaudeModels", "api_payment_required"]
        );
    }

    #[test]
    fn client_profile_overrides_take_precedence_and_blank_fields_inherit_global() {
        let mut pinned = Config::default();
        pinned.pin_kiro_version_for_request("1.4.999".to_string());

        // 缺失字段继承全局（含请求级快照）。
        let credential = KiroCredentials::default();
        assert_eq!(credential.effective_kiro_version(&pinned), "1.4.999");
        assert_eq!(
            credential.effective_system_version(&pinned),
            pinned.system_version
        );
        assert_eq!(
            credential.effective_node_version(&pinned),
            pinned.node_version
        );

        // 凭据级覆盖优先于全局（含快照），同一凭据内自洽。
        let credential: KiroCredentials = serde_json::from_str(
            r#"{"kiroVersion":"2.0.555","systemVersion":"win32#10.0.26100","nodeVersion":"20.18.1"}"#,
        )
        .unwrap();
        assert_eq!(credential.effective_kiro_version(&pinned), "2.0.555");
        assert_eq!(
            credential.effective_system_version(&pinned),
            "win32#10.0.26100"
        );
        assert_eq!(credential.effective_node_version(&pinned), "20.18.1");

        // 空白/None 等价于未配置。
        let blank: KiroCredentials =
            serde_json::from_str(r#"{"kiroVersion":"  ","systemVersion":"","nodeVersion":null}"#)
                .unwrap();
        assert_eq!(blank.effective_kiro_version(&pinned), "1.4.999");
        assert_eq!(
            blank.effective_system_version(&pinned),
            pinned.system_version
        );

        // snake_case alias 兼容旧导入格式。
        let snake: KiroCredentials = serde_json::from_str(r#"{"kiro_version":"2.0.777"}"#).unwrap();
        assert_eq!(snake.effective_kiro_version(&pinned), "2.0.777");

        // 未配置时序列化不输出这三个字段。
        let encoded = serde_json::to_value(KiroCredentials::default()).unwrap();
        assert!(encoded.get("kiroVersion").is_none());
        assert!(encoded.get("systemVersion").is_none());
        assert!(encoded.get("nodeVersion").is_none());
    }

    #[test]
    fn self_consistency_switch_off_keeps_overrides_byte_for_byte() {
        let mut config = Config::default();
        config.pin_kiro_version_for_request("1.4.121".to_string());
        assert!(!config.profile_self_consistency_enabled);

        // 开关关闭时，未核实配对的版本覆盖与畸形系统串都按原行为放行。
        let credential: KiroCredentials =
            serde_json::from_str(r#"{"kiroVersion":"2.0.555","systemVersion":"not-an-os"}"#)
                .unwrap();
        assert_eq!(credential.effective_kiro_version(&config), "2.0.555");
        assert_eq!(credential.effective_system_version(&config), "not-an-os");
    }

    #[test]
    fn self_consistency_switch_on_falls_back_to_global_for_inconsistent_overrides() {
        let mut config = Config::default();
        config.profile_self_consistency_enabled = true;
        config.pin_kiro_version_for_request("1.4.121".to_string());

        // 自洽覆盖正常生效。
        let consistent: KiroCredentials = serde_json::from_str(
            r#"{"kiroVersion":"1.4.154","systemVersion":"win32#10.0.26100","nodeVersion":"20.18.1"}"#,
        )
        .unwrap();
        assert_eq!(consistent.effective_kiro_version(&config), "1.4.154");
        assert_eq!(
            consistent.effective_system_version(&config),
            "win32#10.0.26100"
        );
        assert_eq!(consistent.effective_node_version(&config), "20.18.1");

        // 未核实配对的 kiroVersion 覆盖回退全局，且逐字段独立：systemVersion 覆盖仍生效。
        let inconsistent: KiroCredentials =
            serde_json::from_str(r#"{"kiroVersion":"2.0.555","systemVersion":"darwin#24.6.0"}"#)
                .unwrap();
        assert_eq!(inconsistent.effective_kiro_version(&config), "1.4.121");
        assert_eq!(
            inconsistent.effective_system_version(&config),
            "darwin#24.6.0"
        );

        // 畸形 systemVersion 覆盖回退全局默认串。
        let malformed: KiroCredentials =
            serde_json::from_str(r#"{"systemVersion":"wind32#10.0.1"}"#).unwrap();
        assert_eq!(
            malformed.effective_system_version(&config),
            config.system_version
        );

        // 无覆盖的凭据不受开关影响，仍继承全局。
        let inherited = KiroCredentials::default();
        assert_eq!(inherited.effective_kiro_version(&config), "1.4.121");
        assert_eq!(
            inherited.effective_system_version(&config),
            config.system_version
        );
    }

    #[test]
    fn forced_target_model_roundtrips_and_empty_override_inherits_global() {
        let mut credential: KiroCredentials =
            serde_json::from_str(r#"{"forcedTargetModel":" Qwen3-Coder-Next "}"#).unwrap();
        credential.normalize_supported_models();
        assert_eq!(
            credential.forced_target_model.as_deref(),
            Some("qwen3-coder-next")
        );
        let encoded = serde_json::to_value(&credential).unwrap();
        assert_eq!(encoded["forcedTargetModel"], "qwen3-coder-next");
        credential.forced_target_model = Some(" ".into());
        credential.normalize_supported_models();
        assert!(credential.forced_target_model.is_none());
        assert!(credential.supports_model(&[Some("arbitrary-model")]));
    }

    #[test]
    fn verified_catalog_expires_and_does_not_overwrite_manual_filters() {
        let now = chrono::Utc::now().timestamp_millis();
        let mut credential = KiroCredentials {
            supported_models: vec![
                "claude-opus-4.8".to_string(),
                "claude-sonnet-4.6".to_string(),
            ],
            verified_model_catalog: Some(vec!["claude-sonnet-4.6".to_string()]),
            verified_model_catalog_expires_at_ms: Some(now + 300_000),
            ..Default::default()
        };
        assert!(!credential.supports_model(&[Some("claude-opus-4.8")]));
        assert!(credential.supports_model(&[Some("claude-sonnet-4.6")]));
        assert_eq!(credential.supported_models.len(), 2);
        credential.verified_model_catalog_expires_at_ms = Some(now - 1);
        assert!(credential.supports_model(&[Some("claude-opus-4.8")]));
        credential.verified_model_catalog_expires_at_ms = Some(now + 300_000);
        credential.verified_model_catalog = Some(Vec::new());
        assert!(!credential.supports_model(&[Some("claude-sonnet-4.6")]));
        credential.verified_model_catalog = None;
        assert!(credential.supports_model(&[Some("claude-sonnet-4.6")]));
        credential.model_filter_mode = crate::model::model_support::ModelFilterMode::Denylist;
        assert!(!credential.supports_model(&[Some("claude-sonnet-4.6")]));
    }

    /// P1-3 画像自洽门（替代判据）：三项版本覆盖齐全才算独立画像。
    #[test]
    fn explicit_client_profile_complete_requires_all_three_overrides() {
        let base = KiroCredentials {
            kiro_version: Some(" 1.4.154 ".to_string()),
            system_version: Some("darwin#24.6.0".to_string()),
            node_version: Some("22.22.0".to_string()),
            ..Default::default()
        };
        assert!(base.explicit_client_profile_complete());

        let missing_node = KiroCredentials {
            node_version: Some("  ".to_string()),
            ..base.clone()
        };
        assert!(!missing_node.explicit_client_profile_complete());

        let missing_all = KiroCredentials::default();
        assert!(!missing_all.explicit_client_profile_complete());
    }

    #[test]
    fn credential_tags_round_trip_and_normalize() {
        let mut credentials = KiroCredentials {
            tags: vec![
                "  team-a ".to_string(),
                "team-a".to_string(),
                "".to_string(),
                " 中文 ".to_string(),
            ],
            ..Default::default()
        };

        credentials.normalize_tags().unwrap();
        assert_eq!(credentials.tags, vec!["team-a", "中文"]);

        let json = serde_json::to_value(&credentials).unwrap();
        assert_eq!(json["tags"], serde_json::json!(["team-a", "中文"]));
        let decoded: KiroCredentials = serde_json::from_value(json).unwrap();
        assert_eq!(decoded.tags, credentials.tags);

        let legacy: KiroCredentials = serde_json::from_value(serde_json::json!({
            "refreshToken": "legacy"
        }))
        .unwrap();
        assert!(legacy.tags.is_empty());
    }

    #[test]
    fn credential_tags_reject_length_and_count_limits() {
        let mut too_long = vec!["x".repeat(MAX_CREDENTIAL_TAG_LENGTH + 1)];
        assert!(normalize_credential_tags(&mut too_long).is_err());

        let mut too_many = (0..=MAX_CREDENTIAL_TAGS)
            .map(|index| format!("tag-{index}"))
            .collect::<Vec<_>>();
        assert!(normalize_credential_tags(&mut too_many).is_err());
    }

    #[test]
    fn credential_tags_do_not_change_dispatch_config() {
        let tagged = KiroCredentials {
            tags: vec!["team-a".to_string()],
            ..Default::default()
        };
        assert!(KiroCredentials::default().same_dispatch_config(&tagged));
    }

    #[test]
    fn credential_vm_enabled_defaults_true_and_roundtrips_false() {
        let legacy: KiroCredentials = serde_json::from_str("{}").unwrap();
        assert_eq!(legacy.vm_enabled, None);
        assert!(legacy.is_vm_enabled());

        let disabled: KiroCredentials = serde_json::from_str(r#"{"vmEnabled":false}"#).unwrap();
        assert_eq!(disabled.vm_enabled, Some(false));
        assert!(!disabled.is_vm_enabled());
        assert!(!KiroCredentials::default().same_dispatch_config(&disabled));

        let serialized = serde_json::to_value(&disabled).unwrap();
        assert_eq!(serialized["vmEnabled"], serde_json::json!(false));
        let default_serialized = serde_json::to_value(KiroCredentials::default()).unwrap();
        assert!(default_serialized.get("vmEnabled").is_none());
    }

    #[test]
    fn debug_output_redacts_all_credential_strings() {
        let credentials = KiroCredentials {
            id: Some(42),
            created_at: Some("created-at-sensitive-value".to_string()),
            updated_at: Some("updated-at-sensitive-value".to_string()),
            storage_revision: 7,
            access_token: Some("access-token-sensitive-value".to_string()),
            refresh_token: Some("refresh-token-sensitive-value".to_string()),
            profile_arn: Some("profile-arn-sensitive-value".to_string()),
            expires_at: Some("expires-at-sensitive-value".to_string()),
            auth_method: Some("auth-method-sensitive-value".to_string()),
            provider: Some("provider-sensitive-value".to_string()),
            client_id: Some("client-id-sensitive-value".to_string()),
            client_secret: Some("client-secret-sensitive-value".to_string()),
            token_endpoint: Some("token-endpoint-sensitive-value".to_string()),
            issuer_url: Some("issuer-url-sensitive-value".to_string()),
            scopes: Some("scopes-sensitive-value".to_string()),
            priority: 3,
            fast: 0,
            route_mode: ExternalPoolRouteMode::AllowAll,
            route_rules: Vec::new(),
            max_concurrent_requests: Some(4),
            rpm: Some(5),
            rate_limit_auto_disable_enabled: Some(false),
            region: Some("region-sensitive-value".to_string()),
            auth_region: Some("auth-region-sensitive-value".to_string()),
            api_region: Some("api-region-sensitive-value".to_string()),
            machine_id: Some("machine-id-sensitive-value".to_string()),
            machine_id_source: Some("stored_credential".to_string()),
            kiro_version: Some("kiro-version-sensitive-value".to_string()),
            system_version: Some("system-version-sensitive-value".to_string()),
            node_version: Some("node-version-sensitive-value".to_string()),
            fingerprint_version: Some("account-v2".to_string()),
            email: Some("email-sensitive-value@example.invalid".to_string()),
            subscription_title: Some("subscription-sensitive-value".to_string()),
            model_filter_mode: Default::default(),
            supported_models: vec!["model-sensitive-value".to_string()],
            forced_target_model: None,
            verified_model_catalog: None,
            verified_model_catalog_expires_at_ms: None,
            proxy_url: Some("http://proxy-user:proxy-pass@example.invalid".to_string()),
            proxy_username: Some("proxy-username-sensitive-value".to_string()),
            proxy_password: Some("proxy-password-sensitive-value".to_string()),
            proxy_resource_id: Some(6),
            disabled: true,
            kiro_api_key: Some("kiro-api-key-sensitive-value".to_string()),
            endpoint: Some("endpoint-sensitive-value".to_string()),
            tags: Vec::new(),
            vm_enabled: None,
        };

        let debug_output = format!("{credentials:?}");
        for sensitive_value in [
            credentials.created_at.as_deref().unwrap(),
            credentials.updated_at.as_deref().unwrap(),
            credentials.access_token.as_deref().unwrap(),
            credentials.refresh_token.as_deref().unwrap(),
            credentials.profile_arn.as_deref().unwrap(),
            credentials.expires_at.as_deref().unwrap(),
            credentials.auth_method.as_deref().unwrap(),
            credentials.provider.as_deref().unwrap(),
            credentials.client_id.as_deref().unwrap(),
            credentials.client_secret.as_deref().unwrap(),
            credentials.token_endpoint.as_deref().unwrap(),
            credentials.issuer_url.as_deref().unwrap(),
            credentials.scopes.as_deref().unwrap(),
            credentials.region.as_deref().unwrap(),
            credentials.auth_region.as_deref().unwrap(),
            credentials.api_region.as_deref().unwrap(),
            credentials.machine_id.as_deref().unwrap(),
            credentials.kiro_version.as_deref().unwrap(),
            credentials.system_version.as_deref().unwrap(),
            credentials.node_version.as_deref().unwrap(),
            credentials.email.as_deref().unwrap(),
            credentials.subscription_title.as_deref().unwrap(),
            credentials.supported_models[0].as_str(),
            credentials.proxy_url.as_deref().unwrap(),
            credentials.proxy_username.as_deref().unwrap(),
            credentials.proxy_password.as_deref().unwrap(),
            credentials.kiro_api_key.as_deref().unwrap(),
            credentials.endpoint.as_deref().unwrap(),
        ] {
            assert!(
                !debug_output.contains(sensitive_value),
                "Debug output leaked {sensitive_value:?}: {debug_output}"
            );
        }
        assert!(debug_output.contains("id: Some(42)"));
        assert!(debug_output.contains("access_token_present: true"));
        assert!(debug_output.contains("email_present: true"));
        assert!(debug_output.contains("kiro_version_present: true"));
        assert!(debug_output.contains("system_version_present: true"));
        assert!(debug_output.contains("node_version_present: true"));
    }

    #[test]
    fn test_from_json() {
        let json = r#"{
            "accessToken": "test_token",
            "refreshToken": "test_refresh",
            "profileArn": "arn:aws:test",
            "expiresAt": "2024-01-01T00:00:00Z",
            "authMethod": "social"
        }"#;

        let creds = KiroCredentials::from_json(json).unwrap();
        assert_eq!(creds.access_token, Some("test_token".to_string()));
        assert_eq!(creds.refresh_token, Some("test_refresh".to_string()));
        assert_eq!(creds.profile_arn, Some("arn:aws:test".to_string()));
        assert_eq!(creds.expires_at, Some("2024-01-01T00:00:00Z".to_string()));
        assert_eq!(creds.auth_method, Some("social".to_string()));
    }

    #[test]
    fn test_from_json_accepts_snake_case_import_fields() {
        let json = r#"{
            "access_token": "test_access",
            "refresh_token": "test_refresh",
            "profile_arn": "arn:aws:codewhisperer:us-east-1:123456789012:profile/FAKE",
            "expires_at": "2026-06-10T15:53:19.000Z",
            "auth_method": "idc",
            "provider": "Enterprise",
            "client_id": "fake-client-id",
            "client_secret": "fake-client-secret",
            "token_endpoint": "https://login.example.com/oauth2/v2.0/token",
            "issuer_url": "https://login.example.com/tenant/v2.0",
            "scopes": "offline_access codewhisperer:conversations",
            "region": "us-east-1",
            "auth_region": "us-west-2",
            "api_region": "eu-west-1",
            "machine_id": "fake-machine-id"
        }"#;

        let creds = KiroCredentials::from_json(json).unwrap();

        assert_eq!(creds.access_token.as_deref(), Some("test_access"));
        assert_eq!(creds.refresh_token.as_deref(), Some("test_refresh"));
        assert_eq!(
            creds.profile_arn.as_deref(),
            Some("arn:aws:codewhisperer:us-east-1:123456789012:profile/FAKE")
        );
        assert_eq!(
            creds.expires_at.as_deref(),
            Some("2026-06-10T15:53:19.000Z")
        );
        assert_eq!(creds.auth_method.as_deref(), Some("idc"));
        assert_eq!(creds.provider.as_deref(), Some("Enterprise"));
        assert_eq!(creds.client_id.as_deref(), Some("fake-client-id"));
        assert_eq!(creds.client_secret.as_deref(), Some("fake-client-secret"));
        assert_eq!(
            creds.token_endpoint.as_deref(),
            Some("https://login.example.com/oauth2/v2.0/token")
        );
        assert_eq!(
            creds.issuer_url.as_deref(),
            Some("https://login.example.com/tenant/v2.0")
        );
        assert_eq!(
            creds.scopes.as_deref(),
            Some("offline_access codewhisperer:conversations")
        );
        assert_eq!(creds.region.as_deref(), Some("us-east-1"));
        assert_eq!(creds.auth_region.as_deref(), Some("us-west-2"));
        assert_eq!(creds.api_region.as_deref(), Some("eu-west-1"));
        assert_eq!(creds.machine_id.as_deref(), Some("fake-machine-id"));
    }

    #[test]
    fn test_from_json_with_unknown_keys() {
        let json = r#"{
            "accessToken": "test_token",
            "unknownField": "should be ignored"
        }"#;

        let creds = KiroCredentials::from_json(json).unwrap();
        assert_eq!(creds.access_token, Some("test_token".to_string()));
    }

    #[test]
    fn supported_models_empty_allows_any_and_nonempty_filters_candidates() {
        let mut creds = KiroCredentials::default();
        assert!(creds.supports_model(&[Some("claude-sonnet-4")]));

        creds.supported_models = vec![
            " claude-sonnet-4 ".to_string(),
            "CLAUDE-SONNET-4".to_string(),
            "claude-haiku-4.5".to_string(),
        ];
        creds.normalize_supported_models();

        assert_eq!(
            creds.supported_models,
            vec![
                "claude-sonnet-4".to_string(),
                "claude-haiku-4-5".to_string()
            ]
        );
        assert!(creds.supports_model(&[Some("Claude-Sonnet-4")]));
        assert!(creds.supports_model(&[None, Some("claude-haiku-4.5")]));
        assert!(!creds.supports_model(&[Some("claude-opus-4.5")]));
        // 不带模型的辅助调用（WebSearch MCP）不受模型列表限制。
        assert!(creds.supports_model(&[None]));
    }

    #[test]
    fn test_to_json() {
        let creds = KiroCredentials {
            id: None,
            access_token: Some("token".to_string()),
            auth_method: Some("social".to_string()),
            provider: Some("Github".to_string()),
            ..Default::default()
        };

        let json = creds.to_pretty_json().unwrap();
        assert!(json.contains("accessToken"));
        assert!(json.contains("authMethod"));
        assert!(json.contains("provider"));
        assert!(!json.contains("refreshToken"));
        // priority 为 0 时不序列化
        assert!(!json.contains("priority"));
    }

    #[test]
    fn test_priority_default() {
        let json = r#"{"refreshToken": "test"}"#;
        let creds = KiroCredentials::from_json(json).unwrap();
        assert_eq!(creds.priority, 0);
    }

    #[test]
    fn route_policy_defaults_to_allow_all_and_matches_like_external_pools() {
        let creds = KiroCredentials::from_json(r#"{"refreshToken": "test"}"#).unwrap();
        assert_eq!(creds.route_mode, ExternalPoolRouteMode::AllowAll);
        let value = serde_json::to_value(&creds).unwrap();
        assert!(value.get("routeMode").is_none());
        assert!(value.get("routeRules").is_none());
        assert!(creds.allows_route("/cc/v1/messages"));

        let allow = KiroCredentials::from_json(
            r#"{"refreshToken": "t", "routeMode": "allow_list", "routeRules": ["/cc"]}"#,
        )
        .unwrap();
        assert!(allow.allows_route("/cc/v1/messages"));
        assert!(!allow.allows_route("/ccx/v1/messages"));
        assert!(!allow.allows_route("/v1/messages"));
        assert_eq!(
            serde_json::to_value(&allow).unwrap()["routeMode"],
            "allow_list"
        );

        let deny = KiroCredentials::from_json(
            r#"{"refreshToken": "t", "routeMode": "deny_list", "routeRules": ["/ha"]}"#,
        )
        .unwrap();
        assert!(!deny.allows_route("/ha/v1/messages"));
        assert!(deny.allows_route("/cc/v1/messages"));
    }

    #[test]
    fn fast_defaults_to_off_and_round_trips() {
        let creds = KiroCredentials::from_json(r#"{"refreshToken": "test"}"#).unwrap();
        assert_eq!(creds.fast, 0);
        assert!(serde_json::to_value(&creds).unwrap().get("fast").is_none());

        let creds = KiroCredentials::from_json(r#"{"refreshToken": "test", "fast": 2}"#).unwrap();
        assert_eq!(creds.fast, 2);
        assert_eq!(serde_json::to_value(&creds).unwrap()["fast"], 2);
    }

    #[test]
    fn test_priority_explicit() {
        let json = r#"{"refreshToken": "test", "priority": 5}"#;
        let creds = KiroCredentials::from_json(json).unwrap();
        assert_eq!(creds.priority, 5);
    }

    #[test]
    fn rate_limit_auto_disable_defaults_to_enabled() {
        let creds = KiroCredentials::default();
        assert!(creds.rate_limit_auto_disable_enabled());

        let parsed = KiroCredentials::from_json("{}").unwrap();
        assert!(parsed.rate_limit_auto_disable_enabled());
    }

    #[test]
    fn rate_limit_auto_disable_can_be_disabled() {
        let parsed =
            KiroCredentials::from_json(r#"{"rateLimitAutoDisableEnabled":false}"#).unwrap();
        assert!(!parsed.rate_limit_auto_disable_enabled());

        let serialized = serde_json::to_value(&parsed).unwrap();
        assert_eq!(serialized["rateLimitAutoDisableEnabled"], false);
    }

    #[test]
    fn test_external_idp_auth_method_is_preserved_for_protocol_headers() {
        let json = r#"{
            "refreshToken": "test_refresh",
            "authMethod": "Enterprise",
            "clientId": "client123",
            "clientSecret": "secret456",
            "provider": "Enterprise"
        }"#;
        let mut creds = KiroCredentials::from_json(json).unwrap();
        creds.canonicalize_auth_method();
        assert_eq!(creds.auth_method.as_deref(), Some("external_idp"));
        assert_eq!(creds.provider.as_deref(), Some("Enterprise"));
        assert!(creds.is_external_idp_refresh_credential());
        assert!(!creds.is_idc_refresh_credential());
    }

    #[test]
    fn explicit_idc_auth_method_keeps_idc_refresh_with_enterprise_provider() {
        // KAM / kiro-manager-lite / Kiro-Go organization IdC export.
        for (auth_method, provider) in [
            ("IdC", "Enterprise"),
            ("idc", "AWSIdC"),
            ("builder-id", "IAM_SSO"),
            ("iam", "Internal"),
        ] {
            let mut creds = KiroCredentials {
                auth_method: Some(auth_method.to_string()),
                provider: Some(provider.to_string()),
                refresh_token: Some("test_refresh".to_string()),
                client_id: Some("client123".to_string()),
                client_secret: Some("secret456".to_string()),
                ..Default::default()
            };
            creds.canonicalize_auth_method();
            creds.normalize_external_idp_defaults();
            assert_eq!(
                creds.auth_method.as_deref(),
                Some("idc"),
                "{auth_method}/{provider}"
            );
            assert!(
                creds.is_idc_refresh_credential(),
                "{auth_method}/{provider}"
            );
            assert!(
                !creds.is_external_idp_refresh_credential(),
                "{auth_method}/{provider}"
            );
            assert!(creds.token_endpoint.is_none(), "{auth_method}/{provider}");
            assert!(creds.scopes.is_none(), "{auth_method}/{provider}");
        }
    }

    #[test]
    fn missing_auth_method_infers_protocol_from_provider_and_client_fields() {
        let external = KiroCredentials {
            provider: Some("Enterprise".to_string()),
            refresh_token: Some("test_refresh".to_string()),
            client_id: Some("client123".to_string()),
            token_endpoint: Some("https://login.example.invalid/token".to_string()),
            ..Default::default()
        };
        assert!(external.is_external_idp_refresh_credential());
        assert!(!external.is_idc_refresh_credential());

        let idc = KiroCredentials {
            provider: Some("BuilderId".to_string()),
            refresh_token: Some("test_refresh".to_string()),
            client_id: Some("client123".to_string()),
            client_secret: Some("secret456".to_string()),
            ..Default::default()
        };
        assert!(idc.is_idc_refresh_credential());
        assert!(!idc.is_external_idp_refresh_credential());

        let social = KiroCredentials {
            auth_method: Some("social".to_string()),
            provider: Some("Enterprise".to_string()),
            refresh_token: Some("test_refresh".to_string()),
            ..Default::default()
        };
        assert!(!social.is_external_idp_refresh_credential());
        assert!(!social.is_idc_refresh_credential());
    }

    #[test]
    fn conflicting_social_builder_id_credentials_use_idc_protocol() {
        let mut credentials = KiroCredentials {
            auth_method: Some("social".to_string()),
            provider: Some("BuilderId".to_string()),
            refresh_token: Some("test_refresh".to_string()),
            client_id: Some("client123".to_string()),
            client_secret: Some("secret456".to_string()),
            ..Default::default()
        };

        credentials.canonicalize_auth_method();
        assert_eq!(credentials.auth_method.as_deref(), Some("idc"));
        assert!(credentials.is_idc_refresh_credential());
        assert!(!credentials.is_external_idp_refresh_credential());
    }

    #[test]
    fn enterprise_provider_with_client_secret_is_implicit_idc() {
        let idc = KiroCredentials {
            provider: Some("Enterprise".to_string()),
            refresh_token: Some("test_refresh".to_string()),
            client_id: Some("client123".to_string()),
            client_secret: Some("secret456".to_string()),
            ..Default::default()
        };

        assert!(idc.is_idc_refresh_credential());
        assert!(!idc.is_external_idp_refresh_credential());
    }

    #[test]
    fn enterprise_provider_with_external_endpoint_stays_external_idp() {
        let external = KiroCredentials {
            provider: Some("Enterprise".to_string()),
            refresh_token: Some("test_refresh".to_string()),
            client_id: Some("client123".to_string()),
            client_secret: Some("secret456".to_string()),
            token_endpoint: Some("https://login.example.invalid/token".to_string()),
            ..Default::default()
        };

        assert!(!external.is_idc_refresh_credential());
        assert!(external.is_external_idp_refresh_credential());
    }

    #[test]
    fn test_external_idp_alias_auth_methods_are_canonicalized() {
        for auth_method in [
            "external-idp",
            "external IDP",
            "externalidp",
            "iam_sso",
            "IAMSSO",
            "aws-idc",
            "AWS_IDC",
            "Internal",
        ] {
            let mut creds = KiroCredentials {
                auth_method: Some(auth_method.to_string()),
                refresh_token: Some("test_refresh".to_string()),
                client_id: Some("client123".to_string()),
                client_secret: Some("secret456".to_string()),
                ..Default::default()
            };

            creds.canonicalize_auth_method();
            assert_eq!(creds.auth_method.as_deref(), Some("external_idp"));
            assert!(creds.is_external_idp_refresh_credential());
            assert!(!creds.is_idc_refresh_credential());
        }
    }

    #[test]
    fn test_external_idp_import_fields_and_expired_alias() {
        let json = r#"{
            "access_token": "access",
            "refresh_token": "refresh",
            "auth_method": "external_idp",
            "client_id": "client123",
            "profile_arn": "arn:aws:codewhisperer:us-east-1:123456789012:profile/REAL",
            "expired": "2026-06-27T07:49:39Z",
            "token_endpoint": "https://login.example.com/oauth2/v2.0/token",
            "issuer_url": "https://login.example.com/tenant/v2.0",
            "scopes": "api://client123/codewhisperer:conversations offline_access"
        }"#;

        let mut creds = KiroCredentials::from_json(json).unwrap();
        creds.canonicalize_auth_method();

        assert_eq!(creds.auth_method.as_deref(), Some("external_idp"));
        assert_eq!(creds.expires_at.as_deref(), Some("2026-06-27T07:49:39Z"));
        assert_eq!(
            creds.token_endpoint.as_deref(),
            Some("https://login.example.com/oauth2/v2.0/token")
        );
        assert_eq!(
            creds.scopes.as_deref(),
            Some("api://client123/codewhisperer:conversations offline_access")
        );
        assert!(creds.is_external_idp_refresh_credential());
        assert!(!creds.is_idc_refresh_credential());
    }

    #[test]
    fn test_external_idp_defaults_are_derived_from_issuer_url_without_client_secret() {
        let mut creds = KiroCredentials {
            auth_method: Some("external_idp".to_string()),
            refresh_token: Some("1.example-refresh-token".to_string()),
            client_id: Some("client-123".to_string()),
            issuer_url: Some("https://login.microsoftonline.com/tenant-abc/v2.0".to_string()),
            ..Default::default()
        };

        creds.normalize_external_idp_defaults();

        assert_eq!(creds.auth_method.as_deref(), Some("external_idp"));
        assert_eq!(
            creds.token_endpoint.as_deref(),
            Some("https://login.microsoftonline.com/tenant-abc/oauth2/v2.0/token")
        );
        assert_eq!(
            creds.scopes.as_deref(),
            Some(
                "api://client-123/codewhisperer:conversations api://client-123/codewhisperer:completions offline_access"
            )
        );
        assert!(creds.client_secret.is_none());
        assert!(creds.is_external_idp_refresh_credential());
        assert!(!creds.is_idc_refresh_credential());
    }

    #[test]
    fn test_external_idp_defaults_are_derived_from_access_token_issuer() {
        let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"none","typ":"JWT"}"#);
        let payload = URL_SAFE_NO_PAD
            .encode(br#"{"iss":"https://login.microsoftonline.com/tenant-from-token/v2.0"}"#);
        let mut creds = KiroCredentials {
            auth_method: Some("external_idp".to_string()),
            access_token: Some(format!("{header}.{payload}.")),
            refresh_token: Some("1.example-refresh-token".to_string()),
            client_id: Some("client-456".to_string()),
            ..Default::default()
        };

        creds.normalize_external_idp_defaults();

        assert_eq!(
            creds.token_endpoint.as_deref(),
            Some("https://login.microsoftonline.com/tenant-from-token/oauth2/v2.0/token")
        );
        assert_eq!(
            creds.scopes.as_deref(),
            Some(
                "api://client-456/codewhisperer:conversations api://client-456/codewhisperer:completions offline_access"
            )
        );
        assert!(creds.client_secret.is_none());
    }

    #[test]
    fn test_external_idp_defaults_fall_back_to_microsoft_common_for_msal_refresh_token() {
        let mut creds = KiroCredentials {
            auth_method: Some("external_idp".to_string()),
            refresh_token: Some("1.msal-refresh-token-without-issuer".to_string()),
            client_id: Some("client-789".to_string()),
            ..Default::default()
        };

        creds.normalize_external_idp_defaults();

        assert_eq!(
            creds.token_endpoint.as_deref(),
            Some("https://login.microsoftonline.com/common/oauth2/v2.0/token")
        );
        assert_eq!(
            creds.scopes.as_deref(),
            Some(
                "api://client-789/codewhisperer:conversations api://client-789/codewhisperer:completions offline_access"
            )
        );
        assert!(creds.client_secret.is_none());
    }

    #[test]
    fn test_api_key_auth_method_canonicalization_does_not_trip_oidc_refresh() {
        let mut creds = KiroCredentials {
            auth_method: Some("API KEY".to_string()),
            kiro_api_key: Some("ksk_test_key".to_string()),
            provider: Some("Enterprise".to_string()),
            profile_arn: Some("arn:aws:codewhisperer:us-east-1:123:profile/STALE".to_string()),
            ..Default::default()
        };

        creds.canonicalize_auth_method();
        assert_eq!(creds.auth_method.as_deref(), Some("api_key"));
        assert!(creds.is_api_key_credential());
        assert!(!creds.is_idc_refresh_credential());
    }

    #[test]
    fn test_api_key_pipe_region_normalizes_to_cli_endpoint_and_regions() {
        let mut creds = KiroCredentials {
            auth_method: Some("API KEY".to_string()),
            kiro_api_key: Some("ksk_test_key|eu-central-1".to_string()),
            endpoint: None,
            ..Default::default()
        };

        creds.normalize_api_key_defaults();

        assert_eq!(creds.auth_method.as_deref(), Some("api_key"));
        assert_eq!(creds.kiro_api_key.as_deref(), Some("ksk_test_key"));
        assert_eq!(creds.region.as_deref(), Some("eu-central-1"));
        assert_eq!(creds.auth_region.as_deref(), Some("eu-central-1"));
        assert_eq!(creds.api_region.as_deref(), Some("eu-central-1"));
        assert_eq!(
            creds.endpoint.as_deref(),
            Some(KIRO_API_KEY_DEFAULT_ENDPOINT)
        );
        assert!(creds.refresh_token.is_none());
        assert!(creds.profile_arn.is_none());
        assert!(creds.client_id.is_none());
    }

    #[test]
    fn api_key_pipe_format_rejects_malformed_envelopes_for_three_rounds() {
        for _round in 0..3 {
            for malformed in [
                "|us-east-1",
                "ksk_fake|us-east-1|extra",
                "ksk_fake|us east-1",
                "ksk_fake|us-east-1\nextra",
                "ksk_fake|us-east-1.example",
                "ksk_fake|-us-east-1",
                "ksk_fake|us-east-1-",
            ] {
                assert!(
                    validate_kiro_api_key_pipe_format(malformed).is_err(),
                    "malformed={malformed:?}"
                );
                assert_eq!(split_kiro_api_key_and_region(malformed), None);
            }
        }
    }

    #[test]
    fn api_key_pipe_format_keeps_compatible_safe_forms_for_three_rounds() {
        for _round in 0..3 {
            for (input, expected) in [
                ("future_key_format", ("future_key_format", None)),
                (" ksk_fake ", ("ksk_fake", None)),
                ("ksk_fake|", ("ksk_fake", None)),
                ("ksk_fake|us-east-1", ("ksk_fake", Some("us-east-1"))),
                (
                    " ksk_fake|eu-central-1 ",
                    ("ksk_fake", Some("eu-central-1")),
                ),
                (
                    "ksk_fake|future-safe-region-9",
                    ("ksk_fake", Some("future-safe-region-9")),
                ),
            ] {
                let actual = split_kiro_api_key_and_region(input).unwrap();
                assert_eq!(actual.0, expected.0);
                assert_eq!(actual.1.as_deref(), expected.1);
            }
        }
    }

    #[test]
    fn explicit_api_key_regions_reject_host_unsafe_values_for_three_rounds() {
        for _round in 0..3 {
            for (field, value) in [
                ("region", "us east-1"),
                ("authRegion", "us-east-1\nextra"),
                ("apiRegion", "us-east-1.example"),
            ] {
                let mut credential = KiroCredentials {
                    auth_method: Some("api_key".to_string()),
                    kiro_api_key: Some("future_key_format".to_string()),
                    ..Default::default()
                };
                match field {
                    "region" => credential.region = Some(value.to_string()),
                    "authRegion" => credential.auth_region = Some(value.to_string()),
                    "apiRegion" => credential.api_region = Some(value.to_string()),
                    _ => unreachable!(),
                }
                assert!(credential.validate_api_key_import_fields().is_err());
            }

            let compatible = KiroCredentials {
                auth_method: Some("api_key".to_string()),
                kiro_api_key: Some("future_key_format".to_string()),
                region: Some("future-safe-region-9".to_string()),
                auth_region: Some("future-auth-9".to_string()),
                api_region: Some("future-api-9".to_string()),
                ..Default::default()
            };
            assert!(compatible.validate_api_key_import_fields().is_ok());
        }
    }

    #[test]
    fn test_api_key_normalization_preserves_explicit_endpoint_and_api_region() {
        let mut creds = KiroCredentials {
            auth_method: Some("api_key".to_string()),
            kiro_api_key: Some("ksk_test_key|eu-central-1".to_string()),
            region: Some("us-east-1".to_string()),
            api_region: Some("us-west-2".to_string()),
            endpoint: Some("ide".to_string()),
            ..Default::default()
        };

        creds.normalize_api_key_defaults();

        assert_eq!(creds.region.as_deref(), Some("us-east-1"));
        assert_eq!(creds.auth_region.as_deref(), Some("eu-central-1"));
        assert_eq!(creds.api_region.as_deref(), Some("us-west-2"));
        assert_eq!(creds.endpoint.as_deref(), Some("ide"));
    }

    #[test]
    fn test_region_field_parsing() {
        // 测试解析包含 region 字段的 JSON
        let json = r#"{
            "refreshToken": "test_refresh",
            "region": "us-east-1"
        }"#;

        let creds = KiroCredentials::from_json(json).unwrap();
        assert_eq!(creds.refresh_token, Some("test_refresh".to_string()));
        assert_eq!(creds.region, Some("us-east-1".to_string()));
    }

    #[test]
    fn test_region_field_missing_backward_compat() {
        // 测试向后兼容：不包含 region 字段的旧格式 JSON
        let json = r#"{
            "refreshToken": "test_refresh",
            "authMethod": "social"
        }"#;

        let creds = KiroCredentials::from_json(json).unwrap();
        assert_eq!(creds.refresh_token, Some("test_refresh".to_string()));
        assert_eq!(creds.region, None);
    }

    #[test]
    fn test_region_field_serialization() {
        let creds = KiroCredentials {
            id: None,
            refresh_token: Some("test".to_string()),
            region: Some("eu-west-1".to_string()),
            ..Default::default()
        };

        let json = creds.to_pretty_json().unwrap();
        assert!(json.contains("region"));
        assert!(json.contains("eu-west-1"));
    }

    #[test]
    fn test_region_field_none_not_serialized() {
        let creds = KiroCredentials {
            id: None,
            refresh_token: Some("test".to_string()),
            ..Default::default()
        };

        let json = creds.to_pretty_json().unwrap();
        assert!(!json.contains("region"));
    }

    // ============ MachineId 字段测试 ============

    #[test]
    fn test_machine_id_field_parsing() {
        let machine_id = "a".repeat(64);
        let json = format!(
            r#"{{
                "refreshToken": "test_refresh",
                "machineId": "{machine_id}"
            }}"#
        );

        let creds = KiroCredentials::from_json(&json).unwrap();
        assert_eq!(creds.refresh_token, Some("test_refresh".to_string()));
        assert_eq!(creds.machine_id, Some(machine_id));
    }

    #[test]
    fn test_machine_id_field_serialization() {
        let mut creds = KiroCredentials::default();
        creds.refresh_token = Some("test".to_string());
        creds.machine_id = Some("b".repeat(64));

        let json = creds.to_pretty_json().unwrap();
        assert!(json.contains("machineId"));
    }

    #[test]
    fn test_machine_id_field_none_not_serialized() {
        let mut creds = KiroCredentials::default();
        creds.refresh_token = Some("test".to_string());
        creds.machine_id = None;

        let json = creds.to_pretty_json().unwrap();
        assert!(!json.contains("machineId"));
    }

    #[test]
    fn test_region_field_with_all_fields() {
        // 测试包含所有字段的完整 JSON
        let json = r#"{
            "id": 1,
            "accessToken": "access",
            "refreshToken": "refresh",
            "profileArn": "arn:aws:test",
            "expiresAt": "2025-12-31T00:00:00Z",
            "authMethod": "idc",
            "clientId": "client123",
            "clientSecret": "secret456",
            "priority": 5,
            "region": "ap-northeast-1"
        }"#;

        let creds = KiroCredentials::from_json(json).unwrap();
        assert_eq!(creds.id, Some(1));
        assert_eq!(creds.access_token, Some("access".to_string()));
        assert_eq!(creds.refresh_token, Some("refresh".to_string()));
        assert_eq!(creds.profile_arn, Some("arn:aws:test".to_string()));
        assert_eq!(creds.expires_at, Some("2025-12-31T00:00:00Z".to_string()));
        assert_eq!(creds.auth_method, Some("idc".to_string()));
        assert_eq!(creds.client_id, Some("client123".to_string()));
        assert_eq!(creds.client_secret, Some("secret456".to_string()));
        assert_eq!(creds.priority, 5);
        assert_eq!(creds.region, Some("ap-northeast-1".to_string()));
    }

    #[test]
    fn test_region_roundtrip() {
        // 测试序列化和反序列化的往返一致性
        let original = KiroCredentials {
            id: Some(42),
            access_token: Some("token".to_string()),
            refresh_token: Some("refresh".to_string()),
            auth_method: Some("social".to_string()),
            priority: 3,
            region: Some("us-west-2".to_string()),
            machine_id: Some("c".repeat(64)),
            ..Default::default()
        };

        let json = original.to_pretty_json().unwrap();
        let parsed = KiroCredentials::from_json(&json).unwrap();

        assert_eq!(parsed.id, original.id);
        assert_eq!(parsed.access_token, original.access_token);
        assert_eq!(parsed.refresh_token, original.refresh_token);
        assert_eq!(parsed.priority, original.priority);
        assert_eq!(parsed.region, original.region);
        assert_eq!(parsed.machine_id, original.machine_id);
    }

    // ============ auth_region / api_region 字段测试 ============

    #[test]
    fn test_auth_region_field_parsing() {
        let json = r#"{
            "refreshToken": "test_refresh",
            "authRegion": "eu-central-1"
        }"#;
        let creds = KiroCredentials::from_json(json).unwrap();
        assert_eq!(creds.auth_region, Some("eu-central-1".to_string()));
        assert_eq!(creds.api_region, None);
    }

    #[test]
    fn test_api_region_field_parsing() {
        let json = r#"{
            "refreshToken": "test_refresh",
            "apiRegion": "ap-southeast-1"
        }"#;
        let creds = KiroCredentials::from_json(json).unwrap();
        assert_eq!(creds.api_region, Some("ap-southeast-1".to_string()));
        assert_eq!(creds.auth_region, None);
    }

    #[test]
    fn test_auth_api_region_serialization() {
        let mut creds = KiroCredentials::default();
        creds.refresh_token = Some("test".to_string());
        creds.auth_region = Some("eu-west-1".to_string());
        creds.api_region = Some("us-west-2".to_string());

        let json = creds.to_pretty_json().unwrap();
        assert!(json.contains("authRegion"));
        assert!(json.contains("eu-west-1"));
        assert!(json.contains("apiRegion"));
        assert!(json.contains("us-west-2"));
    }

    #[test]
    fn test_auth_api_region_none_not_serialized() {
        let mut creds = KiroCredentials::default();
        creds.refresh_token = Some("test".to_string());
        creds.auth_region = None;
        creds.api_region = None;

        let json = creds.to_pretty_json().unwrap();
        assert!(!json.contains("authRegion"));
        assert!(!json.contains("apiRegion"));
    }

    #[test]
    fn test_auth_api_region_roundtrip() {
        let mut original = KiroCredentials::default();
        original.refresh_token = Some("refresh".to_string());
        original.region = Some("us-east-1".to_string());
        original.auth_region = Some("eu-west-1".to_string());
        original.api_region = Some("ap-northeast-1".to_string());

        let json = original.to_pretty_json().unwrap();
        let parsed = KiroCredentials::from_json(&json).unwrap();

        assert_eq!(parsed.region, original.region);
        assert_eq!(parsed.auth_region, original.auth_region);
        assert_eq!(parsed.api_region, original.api_region);
    }

    #[test]
    fn test_backward_compat_no_auth_api_region() {
        // 旧格式 JSON 不包含 authRegion/apiRegion，应正常解析
        let json = r#"{
            "refreshToken": "test_refresh",
            "region": "us-east-1"
        }"#;
        let creds = KiroCredentials::from_json(json).unwrap();
        assert_eq!(creds.region, Some("us-east-1".to_string()));
        assert_eq!(creds.auth_region, None);
        assert_eq!(creds.api_region, None);
    }

    // ============ effective_auth_region / effective_api_region 优先级测试 ============

    #[test]
    fn test_effective_auth_region_credential_auth_region_highest() {
        // 凭据.auth_region > 凭据.region > config.auth_region > config.region
        let mut config = Config::default();
        config.region = "config-region".to_string();
        config.auth_region = Some("config-auth-region".to_string());

        let mut creds = KiroCredentials::default();
        creds.region = Some("cred-region".to_string());
        creds.auth_region = Some("cred-auth-region".to_string());

        assert_eq!(creds.effective_auth_region(&config), "cred-auth-region");
    }

    #[test]
    fn test_effective_auth_region_fallback_to_credential_region() {
        let mut config = Config::default();
        config.region = "config-region".to_string();
        config.auth_region = Some("config-auth-region".to_string());

        let mut creds = KiroCredentials::default();
        creds.region = Some("cred-region".to_string());
        // auth_region 未设置

        assert_eq!(creds.effective_auth_region(&config), "cred-region");
    }

    #[test]
    fn test_effective_auth_region_fallback_to_config_auth_region() {
        let mut config = Config::default();
        config.region = "config-region".to_string();
        config.auth_region = Some("config-auth-region".to_string());

        let creds = KiroCredentials::default();
        // auth_region 和 region 均未设置

        assert_eq!(creds.effective_auth_region(&config), "config-auth-region");
    }

    #[test]
    fn test_effective_auth_region_fallback_to_config_region() {
        let mut config = Config::default();
        config.region = "config-region".to_string();
        // config.auth_region 未设置

        let creds = KiroCredentials::default();

        assert_eq!(creds.effective_auth_region(&config), "config-region");
    }

    #[test]
    fn test_effective_api_region_credential_api_region_highest() {
        // 凭据.api_region > profileArn region > config.api_region > config.region
        let mut config = Config::default();
        config.region = "config-region".to_string();
        config.api_region = Some("config-api-region".to_string());

        let mut creds = KiroCredentials::default();
        creds.api_region = Some("cred-api-region".to_string());
        creds.profile_arn =
            Some("arn:aws:codewhisperer:eu-central-1:123456789012:profile/FAKE".to_string());

        assert_eq!(creds.effective_api_region(&config), "cred-api-region");
    }

    #[test]
    fn test_effective_api_region_fallback_to_profile_arn_region() {
        let mut config = Config::default();
        config.region = "config-region".to_string();
        config.api_region = Some("config-api-region".to_string());

        let mut creds = KiroCredentials::default();
        creds.profile_arn =
            Some("arn:aws:codewhisperer:eu-central-1:123456789012:profile/FAKE".to_string());

        assert_eq!(creds.effective_api_region(&config), "eu-central-1");
    }

    #[test]
    fn test_effective_api_region_fallback_to_config_api_region() {
        let mut config = Config::default();
        config.region = "config-region".to_string();
        config.api_region = Some("config-api-region".to_string());

        let creds = KiroCredentials::default();

        assert_eq!(creds.effective_api_region(&config), "config-api-region");
    }

    #[test]
    fn test_effective_api_region_fallback_to_config_region() {
        let mut config = Config::default();
        config.region = "config-region".to_string();

        let creds = KiroCredentials::default();

        assert_eq!(creds.effective_api_region(&config), "config-region");
    }

    #[test]
    fn test_effective_api_region_ignores_credential_region() {
        // 凭据.region 不参与 api_region 的回退链
        let mut config = Config::default();
        config.region = "config-region".to_string();

        let mut creds = KiroCredentials::default();
        creds.region = Some("cred-region".to_string());

        assert_eq!(creds.effective_api_region(&config), "config-region");
    }

    #[test]
    fn test_auth_and_api_region_independent() {
        // auth_region 和 api_region 互不影响
        let mut config = Config::default();
        config.region = "default".to_string();

        let mut creds = KiroCredentials::default();
        creds.auth_region = Some("auth-only".to_string());
        creds.api_region = Some("api-only".to_string());

        assert_eq!(creds.effective_auth_region(&config), "auth-only");
        assert_eq!(creds.effective_api_region(&config), "api-only");
    }

    // ============ 凭据级代理优先级测试 ============

    #[test]
    fn test_effective_proxy_credential_overrides_global() {
        let global = ProxyConfig::new("http://global:8080");
        let mut creds = KiroCredentials::default();
        creds.proxy_url = Some("socks5://cred:1080".to_string());

        let result = creds.effective_proxy(Some(&global));
        assert_eq!(result, Some(ProxyConfig::new("socks5://cred:1080")));
    }

    #[test]
    fn test_effective_proxy_credential_with_auth() {
        let global = ProxyConfig::new("http://global:8080");
        let mut creds = KiroCredentials::default();
        creds.proxy_url = Some("http://proxy:3128".to_string());
        creds.proxy_username = Some("user".to_string());
        creds.proxy_password = Some("pass".to_string());

        let result = creds.effective_proxy(Some(&global));
        let expected = ProxyConfig::new("http://proxy:3128").with_auth("user", "pass");
        assert_eq!(result, Some(expected));
    }

    #[test]
    fn test_effective_proxy_direct_bypasses_global() {
        let global = ProxyConfig::new("http://global:8080");
        let mut creds = KiroCredentials::default();
        creds.proxy_url = Some("direct".to_string());

        // "direct" 是显式直连：返回 direct 配置（build_client 会据此 no_proxy），
        // 而不是 None——None 会被 build_client 当作"未配置代理"而跟随系统代理。
        let result = creds.effective_proxy(Some(&global));
        assert_eq!(result, Some(ProxyConfig::new("direct")));
    }

    #[test]
    fn test_effective_proxy_direct_case_insensitive() {
        let global = ProxyConfig::new("http://global:8080");
        let mut creds = KiroCredentials::default();
        creds.proxy_url = Some("DIRECT".to_string());

        let result = creds.effective_proxy(Some(&global));
        assert_eq!(result, Some(ProxyConfig::new("direct")));
    }

    #[test]
    fn test_effective_proxy_fallback_to_global() {
        let global = ProxyConfig::new("http://global:8080");
        let creds = KiroCredentials::default();

        let result = creds.effective_proxy(Some(&global));
        assert_eq!(result, Some(ProxyConfig::new("http://global:8080")));
    }

    #[test]
    fn test_effective_proxy_none_when_no_proxy() {
        let creds = KiroCredentials::default();
        let result = creds.effective_proxy(None);
        assert_eq!(result, None);
    }
}
