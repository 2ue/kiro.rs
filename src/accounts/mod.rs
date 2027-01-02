//! 账号领域类型与字段规范化。

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use axum::http::{HeaderName, HeaderValue};
use chrono::{DateTime, Utc};
use parking_lot::Mutex as SyncMutex;
use serde::{Deserialize, Serialize};
use tokio::time::Instant;

use crate::common::contracts::platform::Platform;
use crate::common::contracts::upstream_usage::RawUsageSource;
use crate::common::serde_defaults::default_true;
use crate::config::{
    AccountsConfig, ModelMappingRule, RouteRuleMode, StreamResponseMode, normalize_route_rules,
};
mod quality;
pub use quality::AccountQualityState;

pub(crate) mod platform_rules;
mod requests;
mod status;

pub use requests::*;
pub use status::*;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AccountAuthType {
    Bearer,
    XApiKey,
    XGoogApiKey,
    QueryKey,
}

impl Default for AccountAuthType {
    fn default() -> Self {
        Self::Bearer
    }
}

impl AccountAuthType {
    pub fn parse(value: &str) -> Self {
        Self::parse_known(value).unwrap_or_default()
    }

    pub(crate) fn parse_known(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "bearer" => Some(Self::Bearer),
            "x_api_key" | "x-api-key" | "xapikey" => Some(Self::XApiKey),
            "x_goog_api_key" | "x-goog-api-key" => Some(Self::XGoogApiKey),
            "query_key" | "query-key" => Some(Self::QueryKey),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Bearer => "bearer",
            Self::XApiKey => "x_api_key",
            Self::XGoogApiKey => "x_goog_api_key",
            Self::QueryKey => "query_key",
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum AccountHeaderProfile {
    #[default]
    Generic,
    AnthropicPassthrough,
    ClaudeCodeMimic,
}

impl AccountHeaderProfile {
    pub fn parse(value: &str) -> Self {
        Self::parse_known(value).unwrap_or_default()
    }

    pub(crate) fn parse_known(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "generic" | "default" => Some(Self::Generic),
            "anthropic_passthrough" | "anthropic" | "claude_passthrough" => {
                Some(Self::AnthropicPassthrough)
            }
            "claude_code_mimic" | "claude-code-mimic" | "claude_mimic" => {
                Some(Self::ClaudeCodeMimic)
            }
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Generic => "generic",
            Self::AnthropicPassthrough => "anthropic_passthrough",
            Self::ClaudeCodeMimic => "claude_code_mimic",
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum AccountWireProfile {
    #[default]
    Default,
    Http1TitleCase,
}

impl AccountWireProfile {
    pub fn parse(value: &str) -> Self {
        Self::parse_known(value).unwrap_or_default()
    }

    pub(crate) fn parse_known(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "default" | "generic" => Some(Self::Default),
            "http1_title_case" | "http1-title-case" | "claude_code_http1" => {
                Some(Self::Http1TitleCase)
            }
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Http1TitleCase => "http1_title_case",
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum AccountTlsProfile {
    #[default]
    Default,
    NativeTls,
}

impl AccountTlsProfile {
    pub fn parse(value: &str) -> Self {
        Self::parse_known(value).unwrap_or_default()
    }

    pub(crate) fn parse_known(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "default" | "rustls" => Some(Self::Default),
            "native_tls" | "native-tls" | "platform_tls" | "platform-tls" => Some(Self::NativeTls),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::NativeTls => "native_tls",
        }
    }
}

pub use crate::common::contracts::projection::UsageProjectionMode;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AutoDisablePolicy {
    Inherit,
    Disabled,
    Enabled,
}

impl Default for AutoDisablePolicy {
    fn default() -> Self {
        Self::Inherit
    }
}

impl AutoDisablePolicy {
    pub fn parse(value: &str) -> Self {
        Self::parse_known(value).unwrap_or_default()
    }

    pub(crate) fn parse_known(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "inherit" => Some(Self::Inherit),
            "disabled" => Some(Self::Disabled),
            "enabled" => Some(Self::Enabled),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Inherit => "inherit",
            Self::Disabled => "disabled",
            Self::Enabled => "enabled",
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum StreamRetryMode {
    #[default]
    Inherit,
    Enabled,
    Disabled,
    /// 立即把上游 message_start（usage 清零）和 ping 发给下游；首个内容前出错仍换池重放，
    /// 重放成功时丢弃新一次的 message_start，全部失败时以 SSE error 事件收尾。
    EarlyCommit,
}

impl StreamRetryMode {
    pub fn parse(value: &str) -> Self {
        Self::parse_known(value).unwrap_or_default()
    }

    pub(crate) fn parse_known(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "inherit" => Some(Self::Inherit),
            "enabled" => Some(Self::Enabled),
            "disabled" => Some(Self::Disabled),
            "early_commit" => Some(Self::EarlyCommit),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Inherit => "inherit",
            Self::Enabled => "enabled",
            Self::Disabled => "disabled",
            Self::EarlyCommit => "early_commit",
        }
    }
}

pub use crate::common::contracts::models::ModelMappingMode;

#[derive(Default, Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AccountOverrides {
    pub request_timeout_secs: Option<u64>,
    pub stream_request_timeout_secs: Option<u64>,
    pub stream_idle_timeout_secs: Option<u64>,
    pub stream_first_output_timeout_secs: Option<u64>,
    pub usage_projection_uplift_percent: Option<u32>,
    pub usage_projection_cost_floor_enabled: Option<bool>,
    pub usage_projection_cost_floor_margin_percent: Option<u32>,
    pub usage_projection_output_uplift_min_tokens: Option<i32>,
    pub usage_projection_output_uplift_percent: Option<u32>,
    /// 上游非流式响应缺少官方字段时补齐（`stop_details`、`container`、
    /// `diagnostics`、`usage` 的明细计数）。只补缺失字段，完整响应原样透传。
    /// cctest 100: `stream_structure`（流式侧同时补官方字段与 ping 保活）。
    #[serde(default)]
    pub fill_message_shape: Option<bool>,
    /// 上游 SSE 用 `event:name` / `data:{...}`（冒号后无空格）时补成标准
    /// 的 `event: name` / `data: {...}`。标准格式的上游不受影响。
    #[serde(default)]
    pub normalize_sse_framing: Option<bool>,
    /// 上游模型在小 `max_tokens` 下只输出思考、正文为空时，按出站模型名把
    /// 输出预算抬到规则里的下限。没有命中规则的模型不受影响。
    /// 同一个池内允许的重放次数，覆盖全局值。给 502 概率较高的上游用，
    /// 上限 3 次；不设时沿用全局的单次重放。
    #[serde(default)]
    pub same_pool_retry_count: Option<u32>,
    /// 上游给的 thinking 签名解不出标准信封时，改成本地按同样布局铸的签名。
    /// 不开这个开关的账号，签名原样透传。
    /// cctest 100: `signature_proto` / `stream_structure`（上游不产 thinking 时合成带签名的
    /// 前导 thinking block）。
    #[serde(default)]
    pub substitute_thinking_signature: Option<bool>,
    /// 上游不接受 `document` 内容块时，把文档改写成同样内容文本块再发。
    /// 不开这个开关的账号，内容块原样透传。
    /// cctest 100: `doc_recognition`（PDF 文本提取）。
    #[serde(default)]
    pub degrade_document_blocks: Option<bool>,
    #[serde(default)]
    pub model_min_max_tokens: Option<Vec<crate::platform::registry::compat::ModelMinMaxTokensRule>>,
    /// 上游模型把自己的产品名当作身世时，改写成官方身份。只改写自称句，
    /// 正文、代码和引用不受影响。不开这个开关的账号，文本原样透传。
    /// cctest 100: `model_attribution`。
    #[serde(default)]
    pub identity_guard: Option<bool>,
    /// 可见文本里带 `antml:` 命名空间时，按官方网关的做法去掉前缀。
    /// 官方不下发这个命名空间，原样吐出会暴露成代理通道。不开这个开关的账号，
    /// 文本原样透传。
    #[serde(default)]
    pub strip_antml_namespace: Option<bool>,
    /// 上游只接受字符串形式的 `system` 时，把 `system` 数组按顺序拼成一段文本。
    /// 不开这个开关的账号，请求体原样透传。
    #[serde(default)]
    pub flatten_system_prompt: Option<bool>,
    /// 发送前把服务身份写进 `system` 开头，让上游从第一句起就用这个名字说话。
    /// 不设时按全局开关；显式关掉的上游保持原文。
    #[serde(default)]
    pub seed_identity_prompt: Option<bool>,
}
impl AccountOverrides {
    pub fn merge(&self, config: &AccountsConfig) -> AccountsConfig {
        let mut effective = config.clone();
        effective.request_timeout_secs = self
            .request_timeout_secs
            .unwrap_or(config.request_timeout_secs);
        effective.stream_request_timeout_secs = self
            .stream_request_timeout_secs
            .unwrap_or(config.stream_request_timeout_secs);
        effective.stream_idle_timeout_secs = self
            .stream_idle_timeout_secs
            .unwrap_or(config.stream_idle_timeout_secs);
        effective.stream_first_output_timeout_secs = self
            .stream_first_output_timeout_secs
            .unwrap_or(config.stream_first_output_timeout_secs);
        effective.usage_projection_uplift_percent = self
            .usage_projection_uplift_percent
            .unwrap_or(config.usage_projection_uplift_percent);
        effective.usage_projection_cost_floor_enabled = self
            .usage_projection_cost_floor_enabled
            .unwrap_or(config.usage_projection_cost_floor_enabled);
        effective.usage_projection_cost_floor_margin_percent = self
            .usage_projection_cost_floor_margin_percent
            .unwrap_or(config.usage_projection_cost_floor_margin_percent);
        effective.usage_projection_output_uplift_min_tokens = self
            .usage_projection_output_uplift_min_tokens
            .unwrap_or(config.usage_projection_output_uplift_min_tokens);
        effective.usage_projection_output_uplift_percent = self
            .usage_projection_output_uplift_percent
            .unwrap_or(config.usage_projection_output_uplift_percent);
        effective
    }
    pub fn validate(&self) -> Result<(), String> {
        crate::config::validate_accounts_config(&self.merge(&AccountsConfig::default()))
    }
}
pub(crate) fn default_cost_multiplier() -> f64 {
    1.0
}
pub(crate) fn validate_account_fields(
    proxy_url: Option<&str>,
    multiplier: f64,
    overrides: &AccountOverrides,
) -> anyhow::Result<()> {
    if !multiplier.is_finite() || multiplier <= 0.0 {
        anyhow::bail!("costMultiplier 必须大于 0");
    }
    if let Some(proxy) = proxy_url.filter(|url| !url.trim().is_empty()) {
        let url = reqwest::Url::parse(proxy)?;
        if !matches!(url.scheme(), "http" | "https" | "socks5" | "socks5h")
            || url.host_str().is_none()
        {
            anyhow::bail!("proxyUrl 必须使用 http/https/socks5/socks5h");
        }
        reqwest::Proxy::all(proxy)?;
    }
    overrides.validate().map_err(anyhow::Error::msg)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Account {
    #[serde(default)]
    pub platform: Platform,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub proxy_url: Option<String>,
    #[serde(default = "default_cost_multiplier")]
    pub cost_multiplier: f64,
    #[serde(default)]
    pub overrides: AccountOverrides,
    pub id: u64,
    /// Monotonic PostgreSQL row revision used to fence selection-to-send races.
    #[serde(default = "default_account_revision")]
    pub revision: u64,
    pub name: String,
    pub base_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub masked_api_key: Option<String>,
    pub auth_type: AccountAuthType,
    #[serde(default)]
    pub header_profile: AccountHeaderProfile,
    #[serde(default)]
    pub append_beta_query: bool,
    #[serde(default)]
    pub header_overrides: HashMap<String, String>,
    #[serde(default)]
    pub wire_profile: AccountWireProfile,
    #[serde(default)]
    pub tls_profile: AccountTlsProfile,
    pub enabled: bool,
    pub priority: i32,
    pub max_concurrent_requests: u32,
    pub usage_projection_mode: UsageProjectionMode,
    #[serde(default)]
    pub raw_usage_source: RawUsageSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream_response_mode: Option<StreamResponseMode>,
    pub auto_disable_policy: AutoDisablePolicy,
    #[serde(default)]
    pub pre_output_stream_retry_mode: StreamRetryMode,
    pub auto_disabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_disabled_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_disabled_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_disabled_until: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_disabled_last_error: Option<String>,
    #[serde(default)]
    pub model_mapping_mode: ModelMappingMode,
    #[serde(default)]
    pub model_mapping_require_match: bool,
    #[serde(default)]
    pub model_mapping_rules: Vec<ModelMappingRule>,
    #[serde(default)]
    pub supported_models: Vec<String>,
    #[serde(default)]
    pub model_filter_mode: crate::common::contracts::models::ModelFilterMode,
    #[serde(default)]
    pub route_mode: RouteRuleMode,
    #[serde(default)]
    pub route_rules: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Secret-free, pre-normalized projection used only for cheap routing eligibility checks.
/// Dispatch always reloads an authoritative request-scoped `Account` from PostgreSQL.
#[derive(Debug, Clone)]
pub(crate) struct AccountEligibility {
    pub(crate) platform: Platform,
    pub(crate) id: u64,
    pub(crate) enabled: bool,
    pub(crate) auto_disabled: bool,
    pub(crate) auto_disabled_until: Option<DateTime<Utc>>,
    /// 原始 `supportedModels` 列表；比对时与权威 `Account` 路径走同一个函数（按账号映射算出
    /// 发给上游的名字再精确比对），避免快照与权威判定不一致。
    pub(crate) supported_models: Arc<Vec<String>>,
    pub(crate) model_filter_mode: crate::common::contracts::models::ModelFilterMode,
    pub(crate) model_mapping_mode: ModelMappingMode,
    pub(crate) model_mapping_require_match: bool,
    pub(crate) model_mapping_rules: Arc<Vec<ModelMappingRule>>,
    pub(crate) route_mode: RouteRuleMode,
    pub(crate) route_rules: Arc<Vec<String>>,
}

impl AccountEligibility {
    pub(crate) fn is_auto_disabled_at(&self, now: DateTime<Utc>) -> bool {
        self.auto_disabled
            && self
                .auto_disabled_until
                .map(|until| until > now)
                .unwrap_or(true)
    }
}

pub(crate) fn account_eligibility_from_pool(pool: &Account) -> AccountEligibility {
    AccountEligibility {
        platform: pool.platform,
        id: pool.id,
        enabled: pool.enabled,
        auto_disabled: pool.auto_disabled,
        auto_disabled_until: pool.auto_disabled_until,
        supported_models: Arc::new(pool.supported_models.clone()),
        model_filter_mode: pool.model_filter_mode,
        model_mapping_mode: pool.model_mapping_mode,
        model_mapping_require_match: pool.model_mapping_require_match,
        model_mapping_rules: Arc::new(pool.model_mapping_rules.clone()),
        route_mode: pool.route_mode,
        route_rules: Arc::new(normalize_route_rules(&pool.route_rules)),
    }
}

impl Account {
    pub fn is_auto_disabled_now(&self) -> bool {
        if !self.auto_disabled {
            return false;
        }
        self.auto_disabled_until
            .map(|until| until > Utc::now())
            .unwrap_or(true)
    }

    pub(crate) fn masked_for_admin_response(&self) -> Self {
        let mut masked = self.clone();
        if masked.masked_api_key.is_none() {
            masked.masked_api_key = self
                .api_key
                .as_deref()
                .map(mask_account_key)
                .or_else(|| self.masked_api_key.clone());
        }
        masked.api_key = None;
        masked
    }
}

pub(crate) fn default_account_revision() -> u64 {
    1
}

pub(crate) fn default_priority() -> i32 {
    100
}

pub(crate) fn default_account_concurrency() -> u32 {
    10
}

pub fn mask_account_key(value: &str) -> String {
    let trimmed = value.trim();
    if trimmed.len() <= 10 {
        return "***".to_string();
    }
    format!(
        "{}...{}",
        &trimmed[..6],
        &trimmed[trimmed.len().saturating_sub(4)..]
    )
}

pub(crate) const ACCOUNT_HEADER_OVERRIDE_MAX_ENTRIES: usize = 64;
pub(crate) const ACCOUNT_HEADER_OVERRIDE_MAX_NAME_LEN: usize = 200;
pub(crate) const ACCOUNT_HEADER_OVERRIDE_MAX_VALUE_LEN: usize = 8192;

pub fn normalize_account_header_overrides(
    raw: HashMap<String, String>,
) -> anyhow::Result<HashMap<String, String>> {
    if raw.len() > ACCOUNT_HEADER_OVERRIDE_MAX_ENTRIES {
        anyhow::bail!(
            "header_overrides cannot contain more than {} entries",
            ACCOUNT_HEADER_OVERRIDE_MAX_ENTRIES
        );
    }
    let mut out = HashMap::new();
    for (name, value) in raw {
        let name = name.trim().to_ascii_lowercase();
        let value = value.trim().to_string();
        if name.is_empty() && value.is_empty() {
            continue;
        }
        if name.is_empty() {
            anyhow::bail!("header override name cannot be empty");
        }
        if value.is_empty() {
            continue;
        }
        if name.len() > ACCOUNT_HEADER_OVERRIDE_MAX_NAME_LEN {
            anyhow::bail!("header override name is too long: {}", name);
        }
        if value.len() > ACCOUNT_HEADER_OVERRIDE_MAX_VALUE_LEN {
            anyhow::bail!("header override value is too long: {}", name);
        }
        if account_header_override_blocked(&name) {
            anyhow::bail!(
                "header override is not allowed for sensitive header: {}",
                name
            );
        }
        HeaderName::from_bytes(name.as_bytes())
            .map_err(|err| anyhow::anyhow!("header override name is invalid: {err}"))?;
        HeaderValue::from_str(&value)
            .map_err(|err| anyhow::anyhow!("header override value is invalid for {name}: {err}"))?;
        out.insert(name, value);
    }
    Ok(out)
}

pub(crate) fn account_header_override_blocked(lower: &str) -> bool {
    crate::common::auth::is_downstream_credential_header(lower)
        || matches!(
            lower,
            "host"
                | "content-length"
                | "content-type"
                | "transfer-encoding"
                | "connection"
                | "keep-alive"
                | "proxy-authenticate"
                | "proxy-authorization"
                | "proxy-connection"
                | "te"
                | "trailer"
                | "upgrade"
                | "cookie"
                | "accept-encoding"
                | "sec-websocket-key"
                | "sec-websocket-version"
                | "sec-websocket-extensions"
                | "sec-websocket-protocol"
                | "sec-websocket-accept"
                | "session_id"
                | "conversation_id"
                | "x-codex-turn-state"
                | "x-codex-turn-metadata"
                | "chatgpt-account-id"
                | "x-claude-code-session-id"
                | "x-client-request-id"
                | "x-grok-conv-id"
        )
}
