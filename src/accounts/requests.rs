#[allow(unused_imports)]
use super::*;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", from = "CreateAccountInput")]
pub struct CreateAccountRequest {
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
    pub name: String,
    pub base_url: String,
    pub api_key: String,
    #[serde(default)]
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
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_priority")]
    pub priority: i32,
    #[serde(default = "default_account_concurrency")]
    pub max_concurrent_requests: u32,
    #[serde(default)]
    pub usage_projection_mode: UsageProjectionMode,
    #[serde(default)]
    pub raw_usage_source: RawUsageSource,
    #[serde(default)]
    pub stream_response_mode: Option<StreamResponseMode>,
    #[serde(default)]
    pub auto_disable_policy: AutoDisablePolicy,
    #[serde(default)]
    pub pre_output_stream_retry_mode: StreamRetryMode,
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
    #[serde(default)]
    pub notes: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateAccountInput {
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
    pub name: String,
    pub base_url: String,
    pub api_key: String,
    #[serde(default, deserialize_with = "deserialize_explicit_auth_type")]
    pub auth_type: Option<AccountAuthType>,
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
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_priority")]
    pub priority: i32,
    #[serde(default = "default_account_concurrency")]
    pub max_concurrent_requests: u32,
    #[serde(default)]
    pub usage_projection_mode: UsageProjectionMode,
    #[serde(default)]
    pub raw_usage_source: RawUsageSource,
    #[serde(default)]
    pub stream_response_mode: Option<StreamResponseMode>,
    #[serde(default)]
    pub auto_disable_policy: AutoDisablePolicy,
    #[serde(default)]
    pub pre_output_stream_retry_mode: StreamRetryMode,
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
    #[serde(default)]
    pub notes: Option<String>,
}

impl From<CreateAccountInput> for CreateAccountRequest {
    fn from(input: CreateAccountInput) -> Self {
        Self {
            platform: input.platform,
            tags: input.tags,
            proxy_url: input.proxy_url,
            cost_multiplier: input.cost_multiplier,
            overrides: input.overrides,
            name: input.name,
            base_url: input.base_url,
            api_key: input.api_key,
            auth_type: input
                .auth_type
                .unwrap_or_else(|| super::platform_rules::default_auth(input.platform)),
            header_profile: input.header_profile,
            append_beta_query: input.append_beta_query,
            header_overrides: input.header_overrides,
            wire_profile: input.wire_profile,
            tls_profile: input.tls_profile,
            enabled: input.enabled,
            priority: input.priority,
            max_concurrent_requests: input.max_concurrent_requests,
            usage_projection_mode: input.usage_projection_mode,
            raw_usage_source: input.raw_usage_source,
            stream_response_mode: input.stream_response_mode,
            auto_disable_policy: input.auto_disable_policy,
            pre_output_stream_retry_mode: input.pre_output_stream_retry_mode,
            model_mapping_mode: input.model_mapping_mode,
            model_mapping_require_match: input.model_mapping_require_match,
            model_mapping_rules: input.model_mapping_rules,
            supported_models: input.supported_models,
            model_filter_mode: input.model_filter_mode,
            route_mode: input.route_mode,
            route_rules: input.route_rules,
            notes: input.notes,
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateAccountRequest {
    #[serde(default)]
    pub platform: Option<Platform>,
    #[serde(default)]
    pub tags: Option<Vec<String>>,
    #[serde(default, deserialize_with = "deserialize_proxy_url_update")]
    pub proxy_url: Option<Option<String>>,
    #[serde(default)]
    pub cost_multiplier: Option<f64>,
    #[serde(default)]
    pub overrides: Option<AccountOverrides>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub auth_type: Option<AccountAuthType>,
    #[serde(default)]
    pub header_profile: Option<AccountHeaderProfile>,
    #[serde(default)]
    pub append_beta_query: Option<bool>,
    #[serde(default)]
    pub header_overrides: Option<HashMap<String, String>>,
    #[serde(default)]
    pub wire_profile: Option<AccountWireProfile>,
    #[serde(default)]
    pub tls_profile: Option<AccountTlsProfile>,
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub priority: Option<i32>,
    #[serde(default)]
    pub max_concurrent_requests: Option<u32>,
    #[serde(default)]
    pub usage_projection_mode: Option<UsageProjectionMode>,
    #[serde(default)]
    pub raw_usage_source: Option<RawUsageSource>,
    #[serde(
        default,
        deserialize_with = "deserialize_optional_stream_response_mode_update"
    )]
    pub stream_response_mode: Option<Option<StreamResponseMode>>,
    #[serde(default)]
    pub auto_disable_policy: Option<AutoDisablePolicy>,
    #[serde(default)]
    pub pre_output_stream_retry_mode: Option<StreamRetryMode>,
    #[serde(default)]
    pub model_mapping_mode: Option<ModelMappingMode>,
    #[serde(default)]
    pub model_mapping_require_match: Option<bool>,
    #[serde(default)]
    pub model_mapping_rules: Option<Vec<ModelMappingRule>>,
    #[serde(default)]
    pub supported_models: Option<Vec<String>>,
    #[serde(default)]
    pub model_filter_mode: Option<crate::common::contracts::models::ModelFilterMode>,
    #[serde(default)]
    pub route_mode: Option<RouteRuleMode>,
    #[serde(default)]
    pub route_rules: Option<Vec<String>>,
    #[serde(default)]
    pub notes: Option<String>,
}

pub(crate) fn deserialize_optional_stream_response_mode_update<'de, D>(
    deserializer: D,
) -> Result<Option<Option<StreamResponseMode>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<StreamResponseMode>::deserialize(deserializer).map(Some)
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetAccountEnabledRequest {
    pub enabled: bool,
}

pub(crate) fn deserialize_proxy_url_update<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Option<String>>, D::Error> {
    Option::<String>::deserialize(deserializer).map(Some)
}

fn deserialize_explicit_auth_type<'de, D>(
    deserializer: D,
) -> Result<Option<AccountAuthType>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    AccountAuthType::deserialize(deserializer).map(Some)
}
